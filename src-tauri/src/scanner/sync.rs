// src-tauri/src/scanner/sync.rs
//
// 单个路径的同步：watcher 提示的消费端，也是扫描与 watcher 共用的“一行照片
// 长什么样”的定义（photo_record）。
//
// 提示只说明“这个路径可能变了”。这里对每条提示重新以磁盘为准：
//   - 路径还在：等它稳定（见 settle.rs）、读 EXIF / 尺寸 / 哈希，再和库里的行比较；
//     内容没变只刷新 stat 列，内容变了才更新元数据并清空缩略图列。
//   - 路径确实消失：才把在库的行标记为缺失。
//   - 还在写、读不了、不在任何监听根之下：什么都不写，交给调用方决定稍后再试。
//
// 两条硬规则：
//   1. 读文件期间不持有数据库连接（连接池只有 5 个，后台任务不能占着它做 I/O）。
//   2. 读完再 stat 一次，和读之前对不上就不写库——不把写到一半的状态落盘。

use crate::commands::scan::LibraryChange;
use crate::db::photo::{self, NewPhoto};
use crate::error::{AppError, Result};
use crate::metadata::exif::{self as exif_meta, ExifData};
use crate::scanner::differ;
use crate::scanner::settle::{self, Stamp};
use crate::scanner::source::{OpenError, Source};
use crate::state::{DbConn, DbPool};
use crate::thumbnail::pipeline::{PipelineTask, Priority, ThumbnailPipeline};
use std::borrow::Cow;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

/// 监听根列表的刷新间隔。用户导入新文件夹后最多这么久，它的路径才会被
/// 认定为监听范围内（找不到时也会立即刷新一次）。
const RELOAD_AFTER: Duration = Duration::from_secs(5);

/// 一轮同步最多记下多少个被忽略的路径（只用于日志）。
const IGNORED_SAMPLES: usize = 8;

/// 一轮同步对图库造成的变化，结束后据此推进 revision、发事件、排 OCR。
#[derive(Debug, Default)]
pub struct SyncDelta {
    /// 路径明细有上限，数量完整（见 [`LibraryChange`]）。
    pub change: LibraryChange,
    /// 新增或内容变化的全部路径，供 OCR 入队；不受上面明细上限的影响。
    pub touched: Vec<String>,
    /// 不在监听范围内、直接忽略的路径。只留前几条做日志。
    pub ignored: Vec<String>,
}

impl SyncDelta {
    fn added(&mut self, path: &str) {
        self.change.push_added(path.to_string());
        self.touched.push(path.to_string());
    }

    fn modified(&mut self, path: &str) {
        self.change.push_modified(path.to_string());
        self.touched.push(path.to_string());
    }

    /// 私密照片的变化：只记 hidden 计数，不把路径交给事件。
    fn hidden(&mut self) {
        self.change.push_hidden();
    }

    pub(crate) fn note_ignored(&mut self, path: &str) {
        if self.ignored.len() < IGNORED_SAMPLES {
            self.ignored.push(path.to_string());
        }
    }
}

/// 核对一个“可能变了”的路径之后，它的下场。
#[derive(Debug, PartialEq, Eq)]
pub enum SyncOutcome {
    /// 已经和磁盘对齐（包括本来就不需要改）。
    Applied,
    /// 文件还在变：这一轮什么都没写，稍后再试。
    Unstable,
    /// 不在任何监听根之下：忽略。
    Outside,
    /// 读之前或者读的过程中文件没了：什么都没写，按“消失”处理。
    Vanished,
}

/// 确认消失之后，这个路径是什么。
#[derive(Debug, PartialEq, Eq)]
pub enum Removed {
    /// 一个已索引的文件。
    Photo,
    /// 一个目录：它下面 `n` 行照片已经标记为缺失。
    Subtree(usize),
}

/// `watched_folders` 的内存缓存。
///
/// 监听循环里每条提示都要找出所属的监听根。原来每条都查库并做字符串前缀
/// 比较，`/Photos/A` 会匹配 `/Photos/AB/x.jpg`。这里按路径组件匹配，列表最多
/// 每 [`RELOAD_AFTER`] 重新加载一次；路径不属于任何已知根时立即重载
/// （用户刚导入的新文件夹），仍然找不到才认定为不在监听范围内。
pub struct WatchedRoots {
    db: DbPool,
    /// (路径组件, 入库用的原始写法)
    roots: Vec<(Vec<String>, String)>,
    loaded_at: Option<Instant>,
}

impl WatchedRoots {
    pub fn new(db: DbPool) -> Self {
        Self {
            db,
            roots: Vec::new(),
            loaded_at: None,
        }
    }

    /// 找出包含 `path` 的最深监听根，返回它在 `watched_folders` 里的原始写法。
    pub fn folder_for(&mut self, path: &Path) -> Option<String> {
        let found = self.lookup(path);
        let stale = self.loaded_at.is_none_or(|at| at.elapsed() >= RELOAD_AFTER);
        if found.is_some() && !stale {
            return found;
        }
        // 缓存过期，或者这个路径还不在任何已知根之下：重新加载后再找一次。
        // 加载失败时退回已有的结果，不让一次数据库抖动变成“不在监听范围内”。
        if self.reload().is_err() {
            return found;
        }
        self.lookup(path)
    }

    /// 当前缓存里的全部监听根（入库用的原始写法）。缓存为空时先加载一次。
    pub fn all(&mut self) -> Vec<String> {
        if self.roots.is_empty() && self.reload().is_err() {
            return Vec::new();
        }
        self.roots
            .iter()
            .map(|(_, folder)| folder.clone())
            .collect()
    }

    fn lookup(&self, path: &Path) -> Option<String> {
        let components = components_of(path);
        self.roots
            .iter()
            .filter(|(root, _)| components.starts_with(root.as_slice()))
            .max_by_key(|(root, _)| root.len())
            .map(|(_, folder)| folder.clone())
    }

    fn reload(&mut self) -> Result<()> {
        let conn = checkout(&self.db)?;
        let mut stmt = conn.prepare("SELECT path FROM watched_folders")?;
        let folders = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        self.roots = folders
            .into_iter()
            .map(|folder| (components_of(Path::new(&folder)), folder))
            .collect();
        self.loaded_at = Some(Instant::now());
        Ok(())
    }
}

/// 从连接池取一个连接；取不到按错误处理，不 panic。
fn checkout(db: &DbPool) -> Result<DbConn> {
    db.get()
        .map_err(|e| AppError::Other(format!("DB pool: {e}")))
}

/// 路径的各个组件，统一成可以互相比较的形式。
///
/// - 去掉 `\\?\` 前缀：规范化路径带它，用户输入和部分 API 返回的不带。
/// - Windows 和 macOS 默认大小写不敏感，比较前折叠大小写；Linux 保持原样，
///   否则 `/Photos` 和 `/photos` 两个不同的目录会被当成同一个。
fn components_of(path: &Path) -> Vec<String> {
    let text = path.to_string_lossy().into_owned();
    let normalized: Cow<'_, str> = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        Cow::Owned(format!(r"\\{rest}"))
    } else {
        Cow::Borrowed(text.strip_prefix(r"\\?\").unwrap_or(&text))
    };
    Path::new(normalized.as_ref())
        .components()
        .map(|component| {
            let text = component.as_os_str().to_string_lossy();
            if cfg!(any(windows, target_os = "macos")) {
                text.to_lowercase()
            } else {
                text.into_owned()
            }
        })
        .collect()
}

/// 由文件的事实构造一行照片记录。
///
/// 扫描与 watcher 共用这一个构造函数，两边写进库的字段才不会走样。
/// `folder_path` 是这张照片归属的监听根（不是文件自己的路径）。
pub fn photo_record(
    path: &Path,
    file_size: u64,
    modified_at: chrono::DateTime<chrono::Utc>,
    exif: &ExifData,
    hash: String,
    folder_path: String,
) -> NewPhoto {
    let modified_text = modified_at.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("unknown");
    NewPhoto {
        file_path: path.to_string_lossy().into_owned(),
        file_name: path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string(),
        file_size: file_size as i64,
        file_hash: hash,
        width: exif.width.unwrap_or(0) as i32,
        height: exif.height.unwrap_or(0) as i32,
        orientation: exif.orientation,
        format: exif_meta::normalize_format(ext).to_string(),
        created_at: exif
            .created_at
            .clone()
            .unwrap_or_else(|| modified_text.clone()),
        modified_at: modified_text,
        folder_path,
        gps_lat: exif.gps_lat,
        gps_lng: exif.gps_lng,
        camera_make: exif.camera_make.clone(),
        camera_model: exif.camera_model.clone(),
        lens_model: exif.lens_model.clone(),
        focal_length: exif.focal_length,
        aperture: exif.aperture,
        shutter_speed: exif.shutter_speed.clone(),
        iso: exif.iso,
        exposure_comp: exif.exposure_comp,
    }
}

/// 读一个已经打开的文件：EXIF、尺寸、哈希，都从同一个句柄（[`Source`]）。读不了
/// 就返回错误，由调用方决定这一轮怎么处理；不把空哈希当作成功。
///
/// EXIF 解析不出来不算读失败：那种文件照常入库，只是元数据为空。真正读不了
/// （权限、I/O 错误）才会返回错误。
pub fn inspect(source: &mut Source) -> Result<(ExifData, String)> {
    source.inspect()
}

/// [`read_stable`] 的结果。
#[derive(Debug, PartialEq, Eq)]
pub enum Stable<T> {
    /// 读到了，附带读之前（稳定下来之后）的采样。库里的 stat 列应该记它，
    /// 而不是更早的采样。
    Read(T, Stamp),
    /// 还在写，或者有人开着它写：这次不读，稍后再试。
    Unstable,
    /// 路径已经不在了。
    Vanished,
    /// 读不了。
    Failed(String),
}

/// 读一个文件之前与之后的固定步骤，扫描与 watcher 共用这一段，两边都不会把
/// 写到一半的状态写进库：
///
/// 1. 先等它稳定（见 [`settle::wait_stable`]）；
/// 2. 打开句柄（见 [`source`]）：有人开着它写就打不开；打开时的采样与等待结束时
///    的不一致，说明这中间又变了，同样不算稳定；
/// 3. `read` 从这个句柄读。句柄开着期间内容不会变（Windows 上别的进程写不了它）；
/// 4. 关掉句柄之后再按路径采样一次，和读之前对不上说明它被替换或删除了。
///
/// 一个路径一次走完用 [`read_stable`]。一批路径一起等稳定、再在读取预算里并行打开
/// 读取时，调用方依次用 [`settle::wait_stable`]、[`open_settled`]、[`read_opened`]
/// （等待留在调用线程上，不占读取线程）。
pub fn read_stable<T>(path: &Path, read: impl FnOnce(&mut Source) -> Result<T>) -> Stable<T> {
    read_opened(path, settle_and_open(path), read)
}

/// 步骤 1–2：等一个路径稳定，再打开它。成功时得到打开了的句柄与它的采样。
pub fn settle_and_open(path: &Path) -> Stable<Source> {
    let settled = settle::wait_stable(
        std::slice::from_ref(&path.to_path_buf()),
        settle::SETTLE_INTERVAL,
        settle::SETTLE_MAX_WAIT,
    );
    open_settled(path, &settled)
}

/// 步骤 2：这一批路径已经一起等过稳定（`settled` 来自一次 [`settle::wait_stable`]），
/// 现在打开其中一个。等待期间消失的路径是 [`Stable::Vanished`]。
pub fn open_settled(path: &Path, settled: &settle::Settled) -> Stable<Source> {
    let Some(before) = settled.stamps.get(path).copied() else {
        return if settled.is_unstable(path) {
            Stable::Unstable
        } else {
            Stable::Vanished
        };
    };
    open_stable(path, before)
}

/// 步骤 2：`before` 是等待稳定时记下的采样。句柄以“不允许别人写”的方式打开：有人
/// 开着它写就打不开；打开时的采样与 `before` 对不上，说明这中间又变了。
pub fn open_stable(path: &Path, before: Stamp) -> Stable<Source> {
    let source = match Source::open(path) {
        Ok(source) => source,
        Err(OpenError::Unstable) => return Stable::Unstable,
        Err(OpenError::Failed(e)) => return Stable::Failed(e.to_string()),
    };
    if source.stamp != before {
        return Stable::Unstable;
    }
    let stamp = source.stamp;
    Stable::Read(source, stamp)
}

/// 步骤 3–4（见 [`read_stable`]）：从打开的句柄读，关掉句柄，再按路径复查。
pub fn finish<T>(
    path: &Path,
    mut source: Source,
    stamp: Stamp,
    read: impl FnOnce(&mut Source) -> Result<T>,
) -> Stable<T> {
    let value = read(&mut source);
    // 先放手柄再复查：Windows 上读取期间被删除的文件，要等最后一个句柄关掉
    // 才真正消失。
    drop(source);
    match value {
        Ok(value) => {
            if Stamp::of(path).is_ok_and(|after| after == stamp) {
                Stable::Read(value, stamp)
            } else if settle::is_gone(path) {
                Stable::Vanished
            } else {
                Stable::Unstable
            }
        }
        Err(e) => Stable::Failed(e.to_string()),
    }
}

/// 步骤 2 没有打开句柄时原样传达原因，打开了才读。
pub fn read_opened<T>(
    path: &Path,
    opened: Stable<Source>,
    read: impl FnOnce(&mut Source) -> Result<T>,
) -> Stable<T> {
    match opened {
        Stable::Read(source, stamp) => finish(path, source, stamp, read),
        Stable::Unstable => Stable::Unstable,
        Stable::Vanished => Stable::Vanished,
        Stable::Failed(error) => Stable::Failed(error),
    }
}

/// 采样里的修改时间。取不到时用当前时间，与扫描原先的写法一致。
pub fn stamp_modified(stamp: Stamp) -> chrono::DateTime<chrono::Utc> {
    stamp
        .modified
        .map(SystemTime::into)
        .unwrap_or_else(chrono::Utc::now)
}

/// 核对一个“可能变了”的路径：确认它在监听范围内，读文件，再和库里的行比较。
/// `before` 是等待稳定时记下的采样。
///
/// 一个路径一次走完用这个。消费线程把一批路径的读取并行放出去时，分别调用
/// [`read_present`] 与 [`apply_present`]：读并行，写库仍在一条线程上按顺序做。
///
/// 返回 [`SyncOutcome::Unstable`] 表示文件在读写期间又变了（或者还有人开着它
/// 写），这一轮什么都没写；读文件出错同样返回 [`Err`]，调用方稍后再试。
pub fn sync_present(
    db: &DbPool,
    roots: &mut WatchedRoots,
    path: &Path,
    before: Stamp,
    pipeline: Option<&ThumbnailPipeline>,
    delta: &mut SyncDelta,
) -> Result<SyncOutcome> {
    // 先确认它在监听范围内，再做昂贵的读取。查缓存偶尔用一下连接，读完就还。
    let Some(folder) = roots.folder_for(path) else {
        delta.note_ignored(&path.to_string_lossy());
        return Ok(SyncOutcome::Outside);
    };
    match read_present(path, before) {
        Stable::Read(content, stamp) => {
            apply_present(db, path, &folder, stamp, content, pipeline, delta)
        }
        Stable::Unstable => Ok(SyncOutcome::Unstable),
        Stable::Vanished => Ok(SyncOutcome::Vanished),
        Stable::Failed(error) => Err(AppError::Other(error)),
    }
}

/// 读半个同步：打开并读一个已经等稳定的路径，读完复查。此期间不持有数据库连接。
///
/// 结果里的采样取自句柄，写进 stat 列的应该是它。
pub fn read_present(path: &Path, before: Stamp) -> Stable<(ExifData, String)> {
    read_opened(path, open_stable(path, before), inspect)
}

/// 写半个同步：把读到的内容和库里的行比较、落盘，这里才取数据库连接。
/// `folder` 是这个路径归属的监听根，`stamp` 是读之前在句柄上取的采样。
#[allow(clippy::too_many_arguments)]
pub fn apply_present(
    db: &DbPool,
    path: &Path,
    folder: &str,
    stamp: Stamp,
    (exif, hash): (ExifData, String),
    pipeline: Option<&ThumbnailPipeline>,
    delta: &mut SyncDelta,
) -> Result<SyncOutcome> {
    let file_path = path.to_string_lossy().to_string();
    // 下面写进 stat 列的就是读之前在句柄上取的采样。
    let before = stamp;

    let conn = checkout(db)?;
    // 库里按秒存 mtime，比较时也按秒格式化，和扫描写进去的写法一致。
    let modified = stamp_time(before.modified);
    let modified_at = stamp_modified(before);
    match photo::get_by_path(&conn, &file_path)? {
        None => {
            let record = photo_record(
                path,
                before.len,
                modified_at,
                &exif,
                hash.clone(),
                folder.to_owned(),
            );
            // INSERT OR IGNORE：并发的扫描 / 对账可能刚好插入了这一行，那一边会报告它。
            if photo::insert_batch(&conn, std::slice::from_ref(&record))? > 0 {
                delta.added(&file_path);
                if let Some(pipeline) = pipeline {
                    enqueue_new(pipeline, &conn, &file_path, &hash);
                }
            }
        }
        Some(photo) if photo.file_hash == hash => {
            // 内容没变。
            if photo.is_deleted && photo.deleted_at.is_none() {
                // 之前被标记为缺失（不是用户删除）的文件重新出现：对图库是新增。
                if photo::reactivate_missing(&conn, &file_path)? {
                    if crate::auth::access::photo_path_in_private_album(&conn, &file_path) {
                        delta.hidden();
                    } else {
                        delta.added(&file_path);
                    }
                    if let Some(pipeline) = pipeline {
                        enqueue_new(pipeline, &conn, &file_path, &hash);
                    }
                }
            } else if !photo.is_deleted
                && (photo.file_size != before.len as i64 || photo.modified_at != modified)
            {
                // 只被 touch 过，或者只是属性变了：只刷新 stat 列，不打扰前端。
                photo::refresh_file_stats(
                    &conn,
                    &[(file_path.clone(), before.len as i64, modified)],
                )?;
            }
        }
        Some(photo) => {
            // 内容变了（或者这一行此前哈希为空）：元数据以新文件为准，缩略图列
            // 随之清空（update_metadata 内）。行仍归属原来的监听根。
            let was_missing = photo.is_deleted && photo.deleted_at.is_none();
            let record = photo_record(
                path,
                before.len,
                modified_at,
                &exif,
                hash.clone(),
                photo.folder_path.clone(),
            );
            if photo::update_metadata(&conn, &file_path, &record)? {
                if crate::auth::access::photo_path_in_private_album(&conn, &file_path) {
                    delta.hidden();
                } else if was_missing {
                    delta.added(&file_path);
                } else {
                    delta.modified(&file_path);
                }
                if let Some(pipeline) = pipeline {
                    pipeline.enqueue(PipelineTask {
                        photo_id: photo.id,
                        file_path: file_path.clone(),
                        file_hash: hash,
                        priority: Priority::Normal,
                        need_large: false,
                        need_xl: false,
                    });
                }
            }
        }
    }
    Ok(SyncOutcome::Applied)
}

/// 确认一个路径确实消失了，才更新库。
///
/// - 它自己是一行可见的照片：标记为缺失，返回 [`Removed::Photo`]。
/// - 它不是照片行，但可能是一个被改名或删除的**目录**（目录名没有图片扩展名）：
///   它下面的照片逐个核对，确实不在了的标记为缺失，返回 [`Removed::Subtree`]。
/// - 文件又出现了（改名后改回、删除后重建）：什么都不做——之后会有它的
///   Created / Modified 提示。
///
/// 未索引的普通路径（带图片扩展名的临时文件等）也什么都不做：对不存在的行
/// “标记缺失”只会推进 revision，让前端空刷新一轮。
pub fn confirm_removed(db: &DbPool, path: &Path, delta: &mut SyncDelta) -> Result<Option<Removed>> {
    if !settle::is_gone(path) {
        return Ok(None);
    }
    let file_path = path.to_string_lossy().to_string();
    {
        let conn = checkout(db)?;
        if let Some(photo) = photo::get_by_path(&conn, &file_path)? {
            if !photo.is_deleted && photo.deleted_at.is_none() {
                photo::mark_missing(&conn, &file_path)?;
                if crate::auth::access::photo_path_in_private_album(&conn, &file_path) {
                    delta.hidden();
                } else {
                    delta.change.push_removed(file_path);
                }
                return Ok(Some(Removed::Photo));
            }
            return Ok(None);
        }
    }
    let marked = mark_subtree_gone(db, path, delta)?;
    Ok((marked > 0).then_some(Removed::Subtree(marked)))
}

/// 一个消失的目录之下已经不存在的照片行，标记为缺失，返回标记的行数。
///
/// 和扫描的缺失检测走同一条分页路径（见 `differ::MissingScan`），只是根换成
/// 这个目录：绝大多数情况下（被删掉的临时文件）第一页就是空的，一次索引
/// 范围查询就结束。
fn mark_subtree_gone(db: &DbPool, root: &Path, delta: &mut SyncDelta) -> Result<usize> {
    let mut scan = differ::MissingScan::new(root);
    let mut marked = 0;
    loop {
        let page = {
            let conn = checkout(db)?;
            scan.page(&conn)?
        };
        if page.is_empty() {
            return Ok(marked);
        }
        let gone = differ::gone_from_disk(page, &[]);
        if gone.is_empty() {
            continue;
        }
        let paths: Vec<String> = gone.into_iter().map(|(_, path)| path).collect();
        let conn = checkout(db)?;
        marked += photo::mark_missing_batch(&conn, &paths)?;
        for path in &paths {
            if crate::auth::access::photo_path_in_private_album(&conn, path) {
                delta.hidden();
            } else {
                delta.change.push_removed(path.clone());
            }
        }
    }
}

/// 新入库或恢复可见的照片：还没有缩略图时排入生成队列。
fn enqueue_new(
    pipeline: &ThumbnailPipeline,
    conn: &rusqlite::Connection,
    file_path: &str,
    hash: &str,
) {
    let Ok(Some(photo)) = photo::get_by_path(conn, file_path) else {
        return;
    };
    if photo.thumbnail_s.is_some() && photo.thumbnail_m.is_some() {
        return;
    }
    pipeline.enqueue(PipelineTask {
        photo_id: photo.id,
        file_path: file_path.to_string(),
        file_hash: hash.to_string(),
        priority: Priority::Low,
        need_large: false,
        need_xl: false,
    });
}

/// 库里的 mtime 写法（UTC、秒级）。取不到 mtime 时为空串。
pub fn stamp_time(time: Option<SystemTime>) -> String {
    time.map(|t| {
        let dt: chrono::DateTime<chrono::Utc> = t.into();
        dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::hasher;
    use std::path::PathBuf;

    /// 迁移好的临时数据库和它的目录（目录必须比连接池活得久）。
    fn temp_pool() -> (DbPool, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("library.db");
        let pool = r2d2::Pool::builder()
            .max_size(2)
            .build(r2d2_sqlite::SqliteConnectionManager::file(&db_path))
            .unwrap();
        let conn = pool.get().unwrap();
        crate::db::schema::run_migrations(&conn, &db_path).unwrap();
        (pool, dir)
    }

    fn watch(db: &DbPool, folder: &str) {
        db.get()
            .unwrap()
            .execute(
                "INSERT OR IGNORE INTO watched_folders (path) VALUES (?1)",
                [folder],
            )
            .unwrap();
    }

    /// 一个受监听的图库目录。名字不能以点开头（临时目录本身是隐藏的）。
    fn library(dir: &Path) -> PathBuf {
        let root = dir.join("library");
        std::fs::create_dir(&root).unwrap();
        root
    }

    /// 一行的 (哈希, 是否可见)。没有这一行时为 None。
    fn row(db: &DbPool, path: &str) -> Option<(String, bool)> {
        db.get()
            .unwrap()
            .query_row(
                "SELECT file_hash, is_deleted FROM photos WHERE file_path = ?1",
                [path],
                |row| Ok((row.get(0)?, row.get::<_, i64>(1)? == 0)),
            )
            .ok()
    }

    fn row_folder(db: &DbPool, path: &str) -> String {
        db.get()
            .unwrap()
            .query_row(
                "SELECT folder_path FROM photos WHERE file_path = ?1",
                [path],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// 对一个磁盘上现成的文件跑一次同步（以它当前的状态作为读之前的采样）。
    fn sync(db: &DbPool, roots: &mut WatchedRoots, path: &Path) -> (SyncOutcome, SyncDelta) {
        let mut delta = SyncDelta::default();
        let outcome =
            sync_present(db, roots, path, Stamp::of(path).unwrap(), None, &mut delta).unwrap();
        (outcome, delta)
    }

    /// 把文件的 mtime 推后，避免改动落在同一秒里。
    fn touch_later(path: &Path) {
        let later = SystemTime::now() + Duration::from_secs(10);
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(later)
            .unwrap();
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn reading_a_stable_file_returns_it_with_the_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        std::fs::write(&path, b"content").unwrap();

        let outcome = read_stable(&path, inspect);

        let Stable::Read((_, hash), stamp) = outcome else {
            panic!("expected a successful read, got {outcome:?}");
        };
        assert_eq!(hash, hasher::hash_file(&path).unwrap());
        assert_eq!(stamp, Stamp::of(&path).unwrap());
    }

    #[test]
    fn a_failed_read_is_reported_not_replaced_by_an_empty_hash() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("gone.jpg");

        let outcome = read_stable(&missing, inspect);

        // 采样时就没了：连读都不读。
        assert!(matches!(outcome, Stable::Vanished), "{outcome:?}");

        // 读的时候出错：原样报告。
        let present = dir.path().join("a.jpg");
        std::fs::write(&present, b"content").unwrap();
        let failing =
            |_: &mut Source| -> Result<String> { Err(AppError::Other("disk on fire".into())) };
        assert!(matches!(
            read_stable(&present, failing),
            Stable::Failed(message) if message == "disk on fire"
        ));
    }

    #[test]
    fn a_file_removed_while_being_read_is_reported_as_vanished() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        std::fs::write(&path, b"content").unwrap();

        let target = path.clone();
        let outcome = read_stable(&path, move |_| {
            std::fs::remove_file(&target).unwrap();
            Ok(())
        });

        assert!(matches!(outcome, Stable::Vanished), "{outcome:?}");
    }

    #[cfg(not(windows))]
    #[test]
    fn a_file_rewritten_while_being_read_is_left_for_later() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        std::fs::write(&path, b"content").unwrap();

        let target = path.clone();
        let outcome = read_stable(&path, move |_| {
            std::fs::write(&target, b"content rewritten, longer").unwrap();
            Ok(())
        });

        assert!(matches!(outcome, Stable::Unstable), "{outcome:?}");
    }

    #[cfg(windows)]
    #[test]
    fn a_file_cannot_be_rewritten_while_it_is_being_read() {
        // 这里的句柄不允许别人写：读到的一半内容不会被改掉，读之后也就不用再查
        // “读的过程中有没有人在写”。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        std::fs::write(&path, b"content").unwrap();

        let target = path.clone();
        let outcome = read_stable(&path, move |_| {
            let refused = std::fs::write(&target, b"content rewritten, longer");
            assert_eq!(
                refused.err().map(|e| e.raw_os_error()),
                Some(Some(32)),
                "a writer must be refused while the file is being read"
            );
            Ok(())
        });

        assert!(matches!(outcome, Stable::Read((), _)), "{outcome:?}");
    }

    #[cfg(windows)]
    #[test]
    fn a_file_replaced_while_being_read_is_left_for_later() {
        // 编辑器保存的方式（写临时文件再改名覆盖）不会被挡住：读到的仍是旧文件，
        // 但路径已经指向新文件，这一轮读到的内容不采用。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        std::fs::write(&path, b"content").unwrap();
        let replacement = dir.path().join("a.jpg.tmp");

        let outcome = read_stable(&path, |_| {
            std::fs::write(&replacement, b"new content, longer").unwrap();
            std::fs::rename(&replacement, &path).unwrap();
            Ok(())
        });

        assert!(matches!(outcome, Stable::Unstable), "{outcome:?}");
    }

    #[cfg(windows)]
    #[test]
    fn a_file_with_an_old_timestamp_someone_still_writes_is_not_read() {
        // 同步工具、相机导入工具会在写的时候就把 mtime 设成很久以前：时间戳说明
        // 不了什么，要看有没有人开着它写。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        let writer = std::fs::File::create(&path).unwrap();
        writer
            .set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();

        let outcome = read_stable(&path, inspect);

        assert!(matches!(outcome, Stable::Unstable), "{outcome:?}");
    }

    #[cfg(windows)]
    #[test]
    fn a_file_someone_still_writes_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        let mut writer = std::fs::File::create(&path).unwrap();
        std::io::Write::write_all(&mut writer, b"content").unwrap();
        std::io::Write::flush(&mut writer).unwrap();

        let read = std::cell::Cell::new(false);
        let outcome = read_stable(&path, |_| {
            read.set(true);
            Ok(())
        });

        assert!(matches!(outcome, Stable::Unstable), "{outcome:?}");
        assert!(
            !read.get(),
            "the file must not be read while someone writes it"
        );
    }

    #[test]
    fn roots_match_by_path_component() {
        let (db, _dir) = temp_pool();
        watch(&db, "/photos/A");
        watch(&db, "/photos/AB");
        let mut roots = WatchedRoots::new(db);

        assert_eq!(
            roots.folder_for(Path::new("/photos/AB/x.jpg")).as_deref(),
            Some("/photos/AB")
        );
        assert_eq!(
            roots.folder_for(Path::new("/photos/A/y.jpg")).as_deref(),
            Some("/photos/A")
        );
        // 字符串前缀会把它算进 /photos/A，路径组件不会。
        assert_eq!(roots.folder_for(Path::new("/photos/Axx/y.jpg")), None);
    }

    #[test]
    fn roots_reload_for_unknown_paths() {
        let (db, _dir) = temp_pool();
        let mut roots = WatchedRoots::new(db.clone());
        assert_eq!(roots.folder_for(Path::new("/photos/new/a.jpg")), None);

        // 用户刚导入的新文件夹：下一次查询就要能认出来。
        watch(&db, "/photos/new");
        assert_eq!(
            roots.folder_for(Path::new("/photos/new/a.jpg")).as_deref(),
            Some("/photos/new")
        );
        assert_eq!(roots.all(), ["/photos/new"]);
    }

    #[test]
    fn verbatim_prefix_and_case_do_not_hide_a_match() {
        // 规范化路径带 `\\?\` 前缀，用户输入的不带；两者必须指向同一个根。
        let plain = components_of(Path::new(r"D:\Photos\a.jpg"));
        let verbatim = components_of(Path::new(r"\\?\D:\Photos\a.jpg"));
        assert_eq!(plain, verbatim);

        let lower = components_of(Path::new(r"D:\photos\A.jpg"));
        // 大小写是否折叠取决于平台是否默认大小写不敏感。
        assert_eq!(plain == lower, cfg!(any(windows, target_os = "macos")));
    }

    #[test]
    fn present_file_is_inserted_then_left_alone_while_unchanged() {
        let (db, dir) = temp_pool();
        let root = library(dir.path());
        watch(&db, &root.to_string_lossy());
        let mut roots = WatchedRoots::new(db.clone());
        let path = root.join("a.jpg");
        std::fs::write(&path, b"first").unwrap();

        let (outcome, inserted) = sync(&db, &mut roots, &path);
        assert_eq!(outcome, SyncOutcome::Applied);
        assert_eq!(inserted.change.added, [text(&path)]);
        assert_eq!(inserted.touched, [text(&path)]);
        assert!(inserted.change.modified.is_empty() && inserted.change.removed.is_empty());
        assert!(inserted.ignored.is_empty());
        let hash = hasher::hash_file(&path).unwrap();
        assert_eq!(row(&db, &text(&path)), Some((hash.clone(), true)));
        // 归属的是监听根，不是文件自己的路径。
        assert_eq!(row_folder(&db, &text(&path)), root.to_string_lossy());

        // 文件没变：不发事件、不写库。
        let (outcome, again) = sync(&db, &mut roots, &path);
        assert_eq!(outcome, SyncOutcome::Applied);
        assert!(again.change.is_empty() && again.touched.is_empty());
        assert_eq!(row(&db, &text(&path)), Some((hash, true)));
    }

    #[test]
    fn changed_content_updates_the_row_and_keeps_its_folder() {
        let (db, dir) = temp_pool();
        let root = library(dir.path());
        watch(&db, &root.to_string_lossy());
        let mut roots = WatchedRoots::new(db.clone());
        let path = root.join("a.jpg");
        std::fs::write(&path, b"first").unwrap();
        let _ = sync(&db, &mut roots, &path);

        std::fs::write(&path, b"second, longer").unwrap();
        touch_later(&path);

        let (outcome, changed) = sync(&db, &mut roots, &path);
        assert_eq!(outcome, SyncOutcome::Applied);
        assert_eq!(changed.change.modified, [text(&path)]);
        assert!(changed.change.added.is_empty());
        assert_eq!(
            row(&db, &text(&path)).unwrap().0,
            hasher::hash_file(&path).unwrap()
        );
        assert_eq!(row_folder(&db, &text(&path)), root.to_string_lossy());
    }

    #[test]
    fn touched_file_only_gets_its_stat_refreshed() {
        let (db, dir) = temp_pool();
        let root = library(dir.path());
        watch(&db, &root.to_string_lossy());
        let mut roots = WatchedRoots::new(db.clone());
        let path = root.join("a.jpg");
        std::fs::write(&path, b"same bytes").unwrap();
        let _ = sync(&db, &mut roots, &path);

        // 内容不变，只改 mtime：不发事件，但库里的 mtime 跟上，下次比较不再重读。
        touch_later(&path);
        let (outcome, touched) = sync(&db, &mut roots, &path);
        assert_eq!(outcome, SyncOutcome::Applied);
        assert!(touched.change.is_empty() && touched.touched.is_empty());
        let stored: String = db
            .get()
            .unwrap()
            .query_row(
                "SELECT modified_at FROM photos WHERE file_path = ?1",
                [text(&path)],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, stamp_time(Stamp::of(&path).unwrap().modified));
    }

    #[test]
    fn row_without_a_hash_gets_it_on_the_next_hint() {
        // 扫描时读不了的文件会以空哈希入库；之后扫描只比较 stat，不会再看它。
        let (db, dir) = temp_pool();
        let root = library(dir.path());
        watch(&db, &root.to_string_lossy());
        let path = root.join("a.jpg");
        std::fs::write(&path, b"content").unwrap();
        photo::insert_batch(
            &db.get().unwrap(),
            &[photo_record(
                &path,
                7,
                chrono::Utc::now(),
                &ExifData::default(),
                String::new(),
                root.to_string_lossy().into_owned(),
            )],
        )
        .unwrap();
        let mut roots = WatchedRoots::new(db.clone());

        let (outcome, delta) = sync(&db, &mut roots, &path);

        assert_eq!(outcome, SyncOutcome::Applied);
        assert_eq!(delta.change.modified, [text(&path)]);
        assert_eq!(
            row(&db, &text(&path)).unwrap().0,
            hasher::hash_file(&path).unwrap()
        );
    }

    #[test]
    fn reappearing_file_is_reactivated_but_trashed_rows_stay_trashed() {
        let (db, dir) = temp_pool();
        let root = library(dir.path());
        watch(&db, &root.to_string_lossy());
        let mut roots = WatchedRoots::new(db.clone());
        let path = root.join("a.jpg");
        std::fs::write(&path, b"same").unwrap();
        let _ = sync(&db, &mut roots, &path);

        // 被标记为缺失（不是用户删除）的文件重新出现：恢复可见，报告为新增。
        photo::mark_missing(&db.get().unwrap(), &text(&path)).unwrap();
        let (outcome, back) = sync(&db, &mut roots, &path);
        assert_eq!(outcome, SyncOutcome::Applied);
        assert_eq!(back.change.added, [text(&path)]);
        assert!(back.change.modified.is_empty());
        assert_eq!(
            row(&db, &text(&path)),
            Some((hasher::hash_file(&path).unwrap(), true))
        );

        // 缺失期间内容也变了：更新元数据并恢复可见，对前端同样是新增。
        photo::mark_missing(&db.get().unwrap(), &text(&path)).unwrap();
        std::fs::write(&path, b"other content").unwrap();
        touch_later(&path);
        let (outcome, changed) = sync(&db, &mut roots, &path);
        assert_eq!(outcome, SyncOutcome::Applied);
        assert_eq!(changed.change.added, [text(&path)]);
        assert!(changed.change.modified.is_empty());
        assert_eq!(
            row(&db, &text(&path)),
            Some((hasher::hash_file(&path).unwrap(), true))
        );

        // 用户主动删除的行：文件变了也不复活。
        db.get()
            .unwrap()
            .execute(
                "UPDATE photos SET is_deleted = 1, deleted_at = '2024-01-01T00:00:00Z' WHERE file_path = ?1",
                [text(&path)],
            )
            .unwrap();
        std::fs::write(&path, b"yet another content").unwrap();
        touch_later(&path);
        let (outcome, trashed) = sync(&db, &mut roots, &path);
        assert_eq!(outcome, SyncOutcome::Applied);
        assert!(trashed.change.is_empty());
        assert!(!row(&db, &text(&path)).unwrap().1);
    }

    #[test]
    fn file_that_changed_while_being_read_is_left_for_later() {
        let (db, dir) = temp_pool();
        let root = library(dir.path());
        watch(&db, &root.to_string_lossy());
        let mut roots = WatchedRoots::new(db.clone());
        let path = root.join("a.jpg");
        std::fs::write(&path, b"content").unwrap();

        // 读之前的采样与现在的文件不一致：相当于读的过程中文件又变了。
        let mut delta = SyncDelta::default();
        let outcome = sync_present(
            &db,
            &mut roots,
            &path,
            Stamp {
                len: 1,
                modified: None,
                created: None,
                is_dir: false,
            },
            None,
            &mut delta,
        )
        .unwrap();
        assert_eq!(outcome, SyncOutcome::Unstable);
        assert!(delta.change.is_empty());
        assert_eq!(row(&db, &text(&path)), None);

        // 读的过程中文件消失了：读取失败，同样什么都不写。
        std::fs::remove_file(&path).unwrap();
        let mut delta = SyncDelta::default();
        assert!(sync_present(
            &db,
            &mut roots,
            &path,
            Stamp::of(&root).unwrap(),
            None,
            &mut delta
        )
        .is_err());
        assert_eq!(row(&db, &text(&path)), None);
    }

    #[cfg(windows)]
    #[test]
    fn file_someone_still_writes_is_left_for_later() {
        let (db, dir) = temp_pool();
        let root = library(dir.path());
        watch(&db, &root.to_string_lossy());
        let mut roots = WatchedRoots::new(db.clone());
        let path = root.join("a.jpg");
        let mut writer = std::fs::File::create(&path).unwrap();
        std::io::Write::write_all(&mut writer, b"content").unwrap();
        std::io::Write::flush(&mut writer).unwrap();

        // 内容暂时没变，但写的人还开着句柄：不落盘。
        let (outcome, delta) = sync(&db, &mut roots, &path);
        assert_eq!(outcome, SyncOutcome::Unstable);
        assert!(delta.change.is_empty());
        assert_eq!(row(&db, &text(&path)), None);

        drop(writer);
        let (outcome, delta) = sync(&db, &mut roots, &path);
        assert_eq!(outcome, SyncOutcome::Applied);
        assert_eq!(delta.change.added, [text(&path)]);
    }

    #[test]
    fn removed_is_only_reported_for_visible_indexed_paths() {
        let (db, dir) = temp_pool();
        let root = library(dir.path());
        let path = root.join("gone.jpg");
        let mut delta = SyncDelta::default();

        // 未索引的路径（带图片扩展名的临时文件）：什么都不做。
        assert_eq!(confirm_removed(&db, &path, &mut delta).unwrap(), None);
        assert!(delta.change.is_empty());

        photo::insert_batch(
            &db.get().unwrap(),
            &[photo_record(
                &path,
                3,
                chrono::Utc::now(),
                &ExifData::default(),
                "abc".into(),
                root.to_string_lossy().into_owned(),
            )],
        )
        .unwrap();
        assert_eq!(
            confirm_removed(&db, &path, &mut delta).unwrap(),
            Some(Removed::Photo)
        );
        assert_eq!(delta.change.removed, [text(&path)]);
        assert_eq!(row(&db, &text(&path)), Some(("abc".into(), false)));

        // 已经是缺失的行：不重复发事件。
        let mut again = SyncDelta::default();
        assert_eq!(confirm_removed(&db, &path, &mut again).unwrap(), None);
        assert!(again.change.is_empty());

        // 文件其实还在（改名后又改回来）：什么都不做。
        let present = root.join("still-here.jpg");
        std::fs::write(&present, b"here").unwrap();
        photo::insert_batch(
            &db.get().unwrap(),
            &[photo_record(
                &present,
                4,
                chrono::Utc::now(),
                &ExifData::default(),
                "def".into(),
                root.to_string_lossy().into_owned(),
            )],
        )
        .unwrap();
        let mut still = SyncDelta::default();
        assert_eq!(confirm_removed(&db, &present, &mut still).unwrap(), None);
        assert!(still.change.is_empty());
        assert_eq!(row(&db, &text(&present)), Some(("def".into(), true)));
    }

    /// `root` 之下的一个路径；相对路径用 `/` 分隔，逐段拼接得到原生分隔符
    /// （`file_path` 入库用的就是这种写法）。
    fn under(root: &Path, relative: &str) -> PathBuf {
        relative
            .split('/')
            .filter(|part| !part.is_empty())
            .fold(root.to_path_buf(), |path, part| path.join(part))
    }

    #[test]
    fn removed_directory_takes_only_its_own_missing_photos() {
        let (db, dir) = temp_pool();
        let root = library(dir.path());
        std::fs::create_dir(root.join("trip")).unwrap();
        std::fs::create_dir(root.join("trip-old")).unwrap();
        watch(&db, &root.to_string_lossy());
        let mut roots = WatchedRoots::new(db.clone());
        for (name, bytes) in [
            ("trip/one.jpg", &b"1"[..]),
            ("trip/two.jpg", &b"2"[..]),
            ("trip-old/three.jpg", &b"3"[..]),
            ("keep.jpg", &b"4"[..]),
        ] {
            let path = under(&root, name);
            std::fs::write(&path, bytes).unwrap();
            let (outcome, delta) = sync(&db, &mut roots, &path);
            assert_eq!(outcome, SyncOutcome::Applied, "{name}");
            assert_eq!(delta.change.added, [text(&path)], "{name}");
        }

        // 目录被改名或删除：目录自己不是照片行，它下面的照片逐个核对。
        std::fs::remove_dir_all(root.join("trip")).unwrap();
        let mut delta = SyncDelta::default();
        assert_eq!(
            confirm_removed(&db, &root.join("trip"), &mut delta).unwrap(),
            Some(Removed::Subtree(2))
        );

        let mut removed = delta.change.removed;
        removed.sort();
        let mut expected = vec![
            text(&under(&root, "trip/one.jpg")),
            text(&under(&root, "trip/two.jpg")),
        ];
        expected.sort();
        assert_eq!(removed, expected);
        // 名字以它开头的兄弟目录、目录外的照片都不受影响。
        assert!(
            row(&db, &text(&under(&root, "trip-old/three.jpg")))
                .unwrap()
                .1
        );
        assert!(row(&db, &text(&root.join("keep.jpg"))).unwrap().1);

        // 目录还在：不是“消失”，什么都不做。
        let mut still = SyncDelta::default();
        assert_eq!(
            confirm_removed(&db, &root.join("trip-old"), &mut still).unwrap(),
            None
        );
        assert!(still.change.is_empty());
    }

    #[test]
    fn paths_outside_every_watched_root_are_ignored_without_reading() {
        let (db, dir) = temp_pool();
        let root = library(dir.path());
        watch(&db, "/somewhere/else");
        let path = root.join("a.jpg");
        std::fs::write(&path, b"content").unwrap();
        let mut roots = WatchedRoots::new(db.clone());

        let (outcome, delta) = sync(&db, &mut roots, &path);
        assert_eq!(outcome, SyncOutcome::Outside);
        assert!(delta.change.is_empty());
        assert_eq!(delta.ignored, [text(&path)]);
        assert!(row(&db, &text(&path)).is_none());
    }

    #[test]
    fn thumbnails_are_enqueued_only_when_missing() {
        let (db, dir) = temp_pool();
        let root = library(dir.path());
        watch(&db, &root.to_string_lossy());
        let path = root.join("a.jpg");
        std::fs::write(&path, b"content").unwrap();
        let mut roots = WatchedRoots::new(db.clone());
        let pipeline = ThumbnailPipeline::new();
        let mut delta = SyncDelta::default();

        // 首次入库：还没有缩略图，入队。
        sync_present(
            &db,
            &mut roots,
            &path,
            Stamp::of(&path).unwrap(),
            Some(&pipeline),
            &mut delta,
        )
        .unwrap();
        assert_eq!(pipeline.queue_len(), 1);

        // 文件消失后又回来：恢复可见，缩略图文件还在，不重复生成。
        photo::mark_missing(&db.get().unwrap(), &text(&path)).unwrap();
        db.get()
            .unwrap()
            .execute(
                "UPDATE photos SET thumbnail_s = 's.webp', thumbnail_m = 'm.webp' WHERE file_path = ?1",
                [text(&path)],
            )
            .unwrap();
        let mut back = SyncDelta::default();
        sync_present(
            &db,
            &mut roots,
            &path,
            Stamp::of(&path).unwrap(),
            Some(&pipeline),
            &mut back,
        )
        .unwrap();
        assert_eq!(back.change.added, [text(&path)]);
        assert_eq!(pipeline.queue_len(), 1);
    }
}
