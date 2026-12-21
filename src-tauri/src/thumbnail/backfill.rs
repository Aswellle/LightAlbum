// src-tauri/src/thumbnail/backfill.rs
//
// 缩略图后台补全的分页驱动。
//
// 原来每次只取最近导入的 5000 张（`LIMIT 5000`，没有续页）：图库更大时，其余照片的
// 缩略图永远不会在后台生成；队列满了被丢掉的 Low 任务也没有人再补回来。
//
// 现在按 (imported_at, id) 续页：一次只把一页（[`PAGE`] 行）放进内存，喂给 Low
// 队列；队列满了就把这一页剩下的留在手里，等队列腾出位置再喂，游标不前进。全部
// 喂完或者应用退出时线程结束。队列本身仍然有上限，内存不随图库规模增长。
//
// 这一轮里失败过的照片不再由补全重复入队（以前每次补全都再失败一次）；用户在视口
// 里明确请求时照常重试。新的一轮开始时清空失败记录。

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use super::pipeline::{Enqueued, PipelineTask, Priority, ThumbnailPipeline};
use crate::state::DbPool;

/// 一页的行数。
pub const PAGE: usize = 500;
/// 队列满时隔多久再喂一次。补全线程不盯着队列等位置：全是 JPEG 时只有常规队列
/// 会满，盯着“还有没有队列空着”会原地空转。每次重试前先看应用是否在退出。
const POLL: Duration = Duration::from_millis(100);
/// 最多记住多少个失败的照片；超过后不再记录，最坏情况是这一轮里多试一次。
const MAX_REMEMBERED_FAILURES: usize = 10_000;

/// 喂一页的结果。
#[derive(Debug, PartialEq, Eq)]
pub enum Feed {
    /// 喂进去了多少个任务。
    Fed(usize),
    /// 队列满了：剩下的任务留着，下一次接着喂。
    Full,
    /// 这一行走完了。
    Exhausted,
    /// 应用正在退出。
    Stopped,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum Stage {
    /// 新的一轮，还没有取过行。
    #[default]
    Fresh,
    /// 上一页最后一行的 (imported_at, id)，下一页从它之后开始。
    Paging { imported_at: String, id: String },
    /// 走完了。
    Done,
}

#[derive(Debug, Default)]
struct Progress {
    stage: Stage,
    /// 被队列拒绝、还没喂进去的任务（最多一页）。
    deferred: VecDeque<PipelineTask>,
}

enum Pushed {
    Yes,
    Full,
    Skipped,
}

struct Row {
    id: String,
    file_path: String,
    file_hash: String,
    imported_at: String,
}

impl Row {
    fn task(&self) -> PipelineTask {
        PipelineTask {
            photo_id: self.id.clone(),
            file_path: self.file_path.clone(),
            file_hash: self.file_hash.clone(),
            priority: Priority::Low,
            need_large: false,
            need_xl: false,
        }
    }
}

/// 后台补全的状态：走到哪里了、哪些照片这一轮不再重试、线程是否在跑。
pub struct Backfill {
    progress: Mutex<Progress>,
    failures: Mutex<HashSet<String>>,
    running: Mutex<bool>,
}

impl Default for Backfill {
    fn default() -> Self {
        Self::new()
    }
}

impl Backfill {
    pub fn new() -> Self {
        Backfill {
            progress: Mutex::new(Progress::default()),
            failures: Mutex::new(HashSet::new()),
            running: Mutex::new(false),
        }
    }

    fn lock<T>(slot: &Mutex<T>) -> MutexGuard<'_, T> {
        slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 一张照片的缩略图没能生成：这一轮补全不再重复入队它。
    pub(super) fn note_failure(&self, photo_id: &str) {
        let mut failures = Self::lock(&self.failures);
        if failures.len() < MAX_REMEMBERED_FAILURES {
            failures.insert(photo_id.to_owned());
        }
    }

    /// 补全线程是否还在跑。
    pub(super) fn is_running(&self) -> bool {
        *Self::lock(&self.running)
    }

    /// 新的一轮从头开始：之前失败过的照片再给一次机会。线程正在跑时它会接着走。
    #[cfg(test)]
    pub(super) fn restart(&self) {
        *Self::lock(&self.progress) = Progress::default();
        Self::lock(&self.failures).clear();
    }
}

/// 启动一轮后台补全，或者让正在跑的那一轮从头再来。
///
/// 同一时刻只有一个补全线程。已经在跑的时候只把进度重置到开头，线程自己会接着走；
/// 重置与“线程决定退出”在同一次加锁里完成，请求不会被丢下。线程起不来时记一条
/// 错误日志，缩略图仍会在用户滚动到时按需生成。
pub fn start(pipeline: &Arc<ThumbnailPipeline>, db: &DbPool) {
    let spawn = {
        let backfill = pipeline.backfill();
        let mut progress = Backfill::lock(&backfill.progress);
        let mut running = Backfill::lock(&backfill.running);
        // 新的一轮：从头开始，之前失败过的照片再给一次机会。
        *progress = Progress::default();
        Backfill::lock(&backfill.failures).clear();
        if *running {
            false
        } else {
            *running = true;
            true
        }
    };
    if !spawn {
        return;
    }
    let thread_pipeline = Arc::clone(pipeline);
    let thread_db = db.clone();
    let spawned = std::thread::Builder::new()
        .name("thumb-backfill".into())
        .spawn(move || run(thread_pipeline, thread_db));
    if let Err(e) = spawned {
        *Backfill::lock(&pipeline.backfill().running) = false;
        tracing::error!("Cannot start the thumbnail backfill thread: {e}");
    }
}

fn run(pipeline: Arc<ThumbnailPipeline>, db: DbPool) {
    loop {
        match feed(&pipeline, &db, PAGE) {
            Feed::Fed(_) => {}
            // 队列满了：隔一会儿再喂，被拒的任务还在手里，下一次先补它。
            Feed::Full => std::thread::sleep(POLL),
            Feed::Exhausted => {
                // 决定退出的这一刻必须与新请求互斥：请求如果先重置了进度，这里
                // 能看到这一轮还没走完，于是继续跑而不是退出。
                let backfill = pipeline.backfill();
                let progress = Backfill::lock(&backfill.progress);
                let mut running = Backfill::lock(&backfill.running);
                if progress.stage == Stage::Done {
                    *running = false;
                    return;
                }
            }
            Feed::Stopped => break,
        }
    }
    *Backfill::lock(&pipeline.backfill().running) = false;
}

/// 喂一页：先把上一页被拒的任务补进去，再取下一页。数据库连接只在查询时占用。
pub fn feed(pipeline: &ThumbnailPipeline, db: &DbPool, page: usize) -> Feed {
    if pipeline.is_stopping() {
        return Feed::Stopped;
    }
    let mut fed = 0usize;
    let mut progress = Backfill::lock(&pipeline.backfill().progress);

    while let Some(task) = progress.deferred.pop_front() {
        match push(pipeline, &task) {
            Pushed::Yes => fed += 1,
            Pushed::Full => {
                progress.deferred.push_front(task);
                return Feed::Full;
            }
            Pushed::Skipped => {}
        }
    }

    if progress.stage == Stage::Done {
        return settle(fed);
    }

    let rows = {
        let Ok(conn) = db.get() else {
            return give_up(&mut progress, fed, "DB pool exhausted");
        };
        match query(&conn, &progress.stage, page) {
            Ok(rows) => rows,
            Err(e) => return give_up(&mut progress, fed, &format!("query failed: {e}")),
        }
    };
    let Some(last) = rows.last() else {
        progress.stage = Stage::Done;
        return settle(fed);
    };
    progress.stage = Stage::Paging {
        imported_at: last.imported_at.clone(),
        id: last.id.clone(),
    };

    let failures = Backfill::lock(&pipeline.backfill().failures);
    for position in 0..rows.len() {
        let row = &rows[position];
        if failures.contains(&row.id) {
            continue;
        }
        match push(pipeline, &row.task()) {
            Pushed::Yes => fed += 1,
            Pushed::Full => {
                // 这一行连同它后面的都留到下一次，顺序不变。
                for row in rows[position..].iter().rev() {
                    progress.deferred.push_front(row.task());
                }
                return Feed::Full;
            }
            Pushed::Skipped => {}
        }
    }
    Feed::Fed(fed)
}

/// 这一轮提前结束（数据库出错了）。缩略图不会丢：下一次补全从头再来，
/// 视口里看到的照片也会按需生成。
fn give_up(progress: &mut Progress, fed: usize, why: &str) -> Feed {
    progress.stage = Stage::Done;
    tracing::error!("Thumbnail backfill stopped this pass: {why}");
    settle(fed)
}

fn settle(fed: usize) -> Feed {
    if fed > 0 {
        Feed::Fed(fed)
    } else {
        Feed::Exhausted
    }
}

fn push(pipeline: &ThumbnailPipeline, task: &PipelineTask) -> Pushed {
    if task.file_hash.is_empty() {
        // 没有哈希的行生成不了缩略图（旧版本留下的），跳过。
        return Pushed::Skipped;
    }
    // 没进去时是队列满了（留到下一次）还是这张照片已经在队列里或正在处理（跳过），
    // 由队列在同一次加锁里回答。先入队、再回头查队列是否还满是不行的：中间 worker
    // 可能刚好取走一个任务，被拒绝的这一行就会被误当成重复而永远漏掉。
    match pipeline.try_enqueue(task.clone()) {
        Enqueued::Added => Pushed::Yes,
        Enqueued::Full => Pushed::Full,
        Enqueued::Duplicate => Pushed::Skipped,
    }
}

fn query(conn: &rusqlite::Connection, stage: &Stage, page: usize) -> rusqlite::Result<Vec<Row>> {
    let (after, imported_at, id) = match stage {
        Stage::Paging { imported_at, id } => (true, imported_at.as_str(), id.as_str()),
        _ => (false, "", ""),
    };
    let mut stmt = conn.prepare(
        "SELECT id, file_path, file_hash, imported_at FROM photos \
         WHERE is_deleted = 0 AND (thumbnail_s IS NULL OR thumbnail_m IS NULL) \
           AND (?1 = 0 OR (imported_at, id) < (?2, ?3)) \
         ORDER BY imported_at DESC, id DESC \
         LIMIT ?4",
    )?;
    let rows = stmt.query_map(
        rusqlite::params![after, imported_at, id, page as i64],
        |row| {
            Ok(Row {
                id: row.get(0)?,
                file_path: row.get(1)?,
                file_hash: row.get(2)?,
                imported_at: row.get(3)?,
            })
        },
    )?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::photo::{insert_batch, NewPhoto};
    use std::path::Path;

    fn test_db(dir: &Path) -> DbPool {
        let db_path = dir.join("library.db");
        let db = r2d2::Pool::builder()
            .max_size(2)
            .build(r2d2_sqlite::SqliteConnectionManager::file(&db_path))
            .unwrap();
        crate::db::schema::run_migrations(&db.get().unwrap(), &db_path).unwrap();
        db
    }

    /// 插入 `n` 张没有缩略图的照片，`imported_at` 逐张变新。`hash` 为假时留下
    /// 旧版本那样的空哈希行。
    fn add_photos(db: &DbPool, from: usize, n: usize, hash: bool) {
        let conn = db.get().unwrap();
        let photos: Vec<NewPhoto> = (from..from + n)
            .map(|i| NewPhoto {
                file_path: format!("/photos/{i:04}.jpg"),
                file_name: format!("{i:04}.jpg"),
                file_size: 100,
                file_hash: if hash {
                    format!("h{i:04}")
                } else {
                    String::new()
                },
                width: 0,
                height: 0,
                orientation: 1,
                format: "jpeg".into(),
                created_at: "2026-01-01T00:00:00Z".into(),
                modified_at: "2026-01-01T00:00:00Z".into(),
                folder_path: "/photos".into(),
                gps_lat: None,
                gps_lng: None,
                camera_make: None,
                camera_model: None,
                lens_model: None,
                focal_length: None,
                aperture: None,
                shutter_speed: None,
                iso: None,
                exposure_comp: None,
            })
            .collect();
        insert_batch(&conn, &photos).unwrap();
    }

    /// 数据库里按“新 → 旧”排好的照片 id。
    fn ids_newest_first(db: &DbPool) -> Vec<String> {
        let conn = db.get().unwrap();
        let mut stmt = conn
            .prepare("SELECT id FROM photos ORDER BY imported_at DESC, id DESC")
            .unwrap();
        let ids = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .flatten()
            .collect();
        ids
    }

    /// 替 worker 把队列取空。
    fn drain(pipeline: &ThumbnailPipeline) -> Vec<String> {
        pipeline.drain_for_test()
    }

    /// 喂到走完为止，队列满了就取空队列；返回所有入过队的 id。
    fn feed_all(pipeline: &ThumbnailPipeline, db: &DbPool, page: usize) -> Vec<String> {
        let mut seen = Vec::new();
        for round in 0..10_000 {
            match feed(pipeline, db, page) {
                Feed::Fed(_) => {}
                Feed::Full => seen.extend(drain(pipeline)),
                Feed::Exhausted => break,
                Feed::Stopped => panic!("the pipeline is not stopping"),
            }
            assert!(round < 9_999, "the backfill never finishes");
        }
        seen.extend(drain(pipeline));
        seen
    }

    fn unique(mut ids: Vec<String>) -> Vec<String> {
        ids.sort();
        ids.dedup();
        ids
    }

    #[test]
    fn feeds_every_photo_once_from_newest_to_oldest() {
        let dir = tempfile::tempdir().unwrap();
        let db = test_db(dir.path());
        add_photos(&db, 0, 30, true);
        let pipeline = ThumbnailPipeline::with_capacity(100);

        let seen = feed_all(&pipeline, &db, 7);

        assert_eq!(seen, ids_newest_first(&db));
    }

    #[test]
    fn a_full_queue_keeps_the_rest_until_there_is_room() {
        let dir = tempfile::tempdir().unwrap();
        let db = test_db(dir.path());
        add_photos(&db, 0, 25, true);
        // 队列只装得下 10 个：以前的实现会丢掉后 15 个。
        let pipeline = ThumbnailPipeline::with_capacity(10);

        let seen = feed_all(&pipeline, &db, 5);

        assert_eq!(unique(seen), {
            let mut all = ids_newest_first(&db);
            all.sort();
            all
        });
    }

    #[test]
    fn photos_that_failed_this_pass_are_not_fed_again_until_the_next_pass() {
        let dir = tempfile::tempdir().unwrap();
        let db = test_db(dir.path());
        add_photos(&db, 0, 5, true);
        let pipeline = ThumbnailPipeline::with_capacity(100);
        let ids = ids_newest_first(&db);

        pipeline.note_failure(&ids[2]);
        let seen = feed_all(&pipeline, &db, 2);
        assert_eq!(
            unique(seen),
            unique(vec![
                ids[0].clone(),
                ids[1].clone(),
                ids[3].clone(),
                ids[4].clone()
            ])
        );

        // 新的一轮：失败记录清空，这张照片再得到一次机会。
        pipeline.backfill().restart();
        let seen = feed_all(&pipeline, &db, 2);
        assert_eq!(unique(seen), unique(ids));
    }

    #[test]
    fn rows_without_a_hash_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let db = test_db(dir.path());
        add_photos(&db, 0, 5, false);
        let pipeline = ThumbnailPipeline::with_capacity(100);

        assert!(feed_all(&pipeline, &db, 2).is_empty());
    }

    #[test]
    fn the_thread_feeds_a_library_larger_than_the_queue_and_exits_when_done() {
        let dir = tempfile::tempdir().unwrap();
        let db = test_db(dir.path());
        add_photos(&db, 0, 60, true);
        let pipeline = Arc::new(ThumbnailPipeline::with_capacity(20));

        pipeline.start_backfill(&db);
        assert!(pipeline.backfill_running());

        // worker 不在跑：替它们把队列取空，补全线程在队列满了的时候等着。
        let mut seen = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while unique(seen.clone()).len() < 60 && std::time::Instant::now() < deadline {
            seen.extend(drain(&pipeline));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(unique(seen).len(), 60);

        // 没有更多行了：线程自己退出。
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while pipeline.backfill_running() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!pipeline.backfill_running());
    }

    #[test]
    fn stop_ends_a_backfill_that_is_waiting_for_room() {
        let dir = tempfile::tempdir().unwrap();
        let db = test_db(dir.path());
        add_photos(&db, 0, 200, true);
        let pipeline = Arc::new(ThumbnailPipeline::with_capacity(10));

        pipeline.start_backfill(&db);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while pipeline.queue_len() < 10 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            pipeline.queue_len(),
            10,
            "the queue is full and the thread is waiting"
        );

        pipeline.stop();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while pipeline.backfill_running() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !pipeline.backfill_running(),
            "stop() ends the backfill thread"
        );
        assert!(pipeline.queue_len() <= 10);
    }

    #[test]
    fn a_second_start_while_running_begins_a_new_pass() {
        let dir = tempfile::tempdir().unwrap();
        let db = test_db(dir.path());
        add_photos(&db, 0, 200, true);
        let pipeline = Arc::new(ThumbnailPipeline::with_capacity(10));

        pipeline.start_backfill(&db);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while pipeline.queue_len() < 10 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = drain(&pipeline);
        // 线程还在等位置；这时再触发一轮，只是从头再来，不会再起第二个线程。
        pipeline.start_backfill(&db);

        let mut seen = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while unique(seen.clone()).len() < 200 && std::time::Instant::now() < deadline {
            seen.extend(drain(&pipeline));
            std::thread::sleep(Duration::from_millis(20));
        }
        pipeline.stop();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while pipeline.backfill_running() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(unique(seen).len(), 200);
    }

    #[test]
    fn feeding_while_workers_drain_the_lane_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = test_db(dir.path());
        add_photos(&db, 0, 400, true);
        let pipeline = Arc::new(ThumbnailPipeline::with_capacity(4));

        // 一个不停取任务的“worker”。入队被拒与它取走任务交错发生时，
        // 被拒的行必须按“队列满”留着重试，不能被当成“已在队列里”丢掉。
        let worker = {
            let pipeline = Arc::clone(&pipeline);
            std::thread::spawn(move || {
                let mut seen = Vec::new();
                while !pipeline.is_stopping() {
                    seen.extend(pipeline.drain_for_test());
                }
                seen
            })
        };

        let mut seen = feed_all(&pipeline, &db, 50);
        pipeline.stop();
        seen.extend(worker.join().unwrap());

        assert_eq!(unique(seen).len(), 400);
    }
}
