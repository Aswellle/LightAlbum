// src-tauri/src/thumbnail/pipeline.rs
//
// 缩略图生成调度器
//
// 架构（对应架构文档 §4.1 Phase 3）：
//
//   前端 thumbnail_request / thumbnail_get_path IPC
//       ↓
//   PipelineTask（优先级 + photo_id + 路径）
//       ↓
//   三条独立队列（常规 / RAW / Sidecar）
//       ↓
//   常规：rayon 线程池；RAW：少量并行 worker（rawler 显影仍串行）；
//   Sidecar：单线程串行队列
//       ↓
//   写入磁盘 → 更新 DB → 发送 thumb:ready / thumb:failed 事件
//
// 为什么分三条队列：
//   RAW 解码（rawler）和 HEIC/AVIF 解码（Sharp sidecar）是慢操作，
//   而且 RAW 的显影路径需要串行以避免大内存峰值。如果把它们和普通 JPEG
//   共用一个 4 线程池，4 个 worker 会全部阻塞在慢格式上，导致网格里
//   本来几十毫秒就能完成的 JPEG 缩略图也长时间不出现。
//
// 优先级策略：
//   High   — 视口中心区域（用户当前在看）
//   Normal — overscan 区域（即将滚入）
//   Low    — 后台批量补全
//
// 优先级提升：
//   后台补全以 Low 入队后，如果用户滚动到该照片，前端会以 High 再次请求。
//   队列会从 Low 队列中取出同一个任务并放到 High 队列，而不是因为
//   “已在队列中”直接丢弃——否则可见区域会被后台任务堵住。
//
// 并发控制：
//   - 同一 photo_id 入队去重（pending map）
//   - 每条格式队列最多 10000 个任务；后台补全遇到队列满时把任务留着，等队列
//     腾出位置再喂（backfill.rs），不会丢。队列满了又来了可见区域的请求时，
//     会挤掉一个后台 Low 任务：它这一轮不再补，留到下一轮补全或用户滚到时生成
//   - L 尺寸请求如果在 S/M 任务运行期间到达，会延迟到当前任务结束后补生成
//
// 生命周期：
//   start_workers 起线程，start_backfill 开始一轮后台补全，stop 在应用退出时
//   让 worker 与补全线程结束循环。

use crate::db;
use crate::error::{AppError, Result};
use crate::thumbnail::{
    self,
    backfill::{self, Backfill},
    cache::SharedCache,
    encoder, raw_preview,
    sidecar::SidecarHandle,
    ThumbSize,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

// ─────────────────────────────────────────────────────────
//  优先级 & 任务类型
// ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    High,   // 视口中心
    Normal, // overscan
    Low,    // 后台补全
}

/// 原子写入缩略图：先写同目录临时文件，再 rename 到最终路径。
///
/// 直接 `fs::write` 到最终路径时，崩溃/退出/磁盘写满会留下一个被截断的
/// `.webp`；而读取侧只检查 `path.exists()`，于是这个坏文件会被永远当成
/// 有效缩略图。同目录 rename 在同一文件系统内是原子的，读者要么看到旧
/// 文件，要么看到完整的新文件。
fn write_thumbnail_atomic(path: &std::path::Path, bytes: Vec<u8>) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Err(AppError::Other("thumbnail path has no parent".into()));
    };
    std::fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "thumb.webp".into());
    // 临时文件名必须对每次写入唯一：缩略图按 file_hash 命名，两份字节完全相同
    // 的照片（不同 photo_id）可能在同一时刻由不同 worker 写入同一最终路径；
    // 只用 pid 会使两个线程共用同一个临时文件（交错写入/互相删除/rename 失败）。
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = parent.join(format!(".{file_name}.{}.{}.tmp", std::process::id(), seq));
    std::fs::write(&tmp, bytes)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

impl Priority {
    fn rank(self) -> u8 {
        match self {
            Priority::High => 0,
            Priority::Normal => 1,
            Priority::Low => 2,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PipelineTask {
    pub photo_id: String,
    pub file_path: String,
    pub file_hash: String,
    pub priority: Priority,
    /// 是否需要生成 L 尺寸（大图预览请求时才需要）
    pub need_large: bool,
    /// 是否需要生成 XL 尺寸（用户放大预览时才需要）
    pub need_xl: bool,
}

/// 缩略图 worker 对外的事件出口。
///
/// 生产环境由 [`TauriThumbnailSink`] 转发为 Tauri 事件；基准与集成测试提供内存实现，
/// 使 worker 循环可以在没有 Tauri 运行时的情况下运行。
pub trait ThumbnailSink: Send + Sync {
    fn ready(&self, photo_id: &str, size: &str);
    fn failed(&self, photo_id: &str, size: &str, error: &str);
}

/// 把缩略图事件转发为 Tauri 事件，载荷字段与此前逐处 `app.emit` 的写法一致。
pub struct TauriThumbnailSink(pub AppHandle);

impl ThumbnailSink for TauriThumbnailSink {
    fn ready(&self, photo_id: &str, size: &str) {
        let _ = self.0.emit(
            "thumb:ready",
            serde_json::json!({
                "photoId": photo_id,
                "size":    size,
            }),
        );
    }

    fn failed(&self, photo_id: &str, size: &str, error: &str) {
        let _ = self.0.emit(
            "thumb:failed",
            serde_json::json!({
                "photoId": photo_id,
                "size":    size,
                "error":   error,
            }),
        );
    }
}

// ─────────────────────────────────────────────────────────
//  单条优先级队列
// ─────────────────────────────────────────────────────────

const QUEUE_CAP: usize = 10_000;
const WEBP_QUALITY: u8 = 85;

#[derive(Debug, Clone, Copy)]
struct PendingTask {
    priority: Priority,
    /// false = 已出队，正在 worker 中执行
    queued: bool,
    need_large: bool,
    need_xl: bool,
}

#[derive(Default)]
struct LaneInner {
    high: VecDeque<PipelineTask>,
    normal: VecDeque<PipelineTask>,
    low: VecDeque<PipelineTask>,
    pending: HashMap<String, PendingTask>,
    /// S/M 任务运行期间收到 L 请求时暂存，任务结束后自动补生成
    deferred_large: HashMap<String, PipelineTask>,
}

impl LaneInner {
    fn queue_mut(&mut self, priority: Priority) -> &mut VecDeque<PipelineTask> {
        match priority {
            Priority::High => &mut self.high,
            Priority::Normal => &mut self.normal,
            Priority::Low => &mut self.low,
        }
    }

    fn pop(&mut self) -> Option<PipelineTask> {
        if let Some(task) = self.high.pop_front() {
            return Some(task);
        }
        if let Some(task) = self.normal.pop_front() {
            return Some(task);
        }
        self.low.pop_front()
    }
}

/// 入队结果。
///
/// `Full` 与 `Duplicate` 必须在同一次加锁里分清。入队失败后再回头查“队列是不是
/// 还满”，中间 worker 可能刚好取走了一个任务，被拒绝的任务就会被误当成重复而
/// 永久跳过（后台补全因此漏掉照片）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Enqueued {
    /// 已加入队列，或者提升了已有任务的优先级。
    Added,
    /// 没有加入：这张照片已经在队列里或正在生成。
    Duplicate,
    /// 没有加入：队列满了，稍后可以重试。
    Full,
}

struct TaskLane {
    inner: Mutex<LaneInner>,
    ready: Condvar,
    /// 队列里最多同时有多少个任务（含正在执行的）。
    capacity: usize,
}

impl TaskLane {
    #[cfg(test)]
    fn new() -> Self {
        Self::with_capacity(QUEUE_CAP)
    }

    fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(LaneInner::default()),
            ready: Condvar::new(),
            capacity: capacity.max(1),
        }
    }

    /// 入队或提升优先级，并在同一次加锁里说明结果。
    fn try_enqueue(&self, task: PipelineTask) -> Enqueued {
        let mut inner = self.inner.lock().unwrap();

        if let Some(existing) = inner.pending.get(&task.photo_id).copied() {
            if !existing.queued {
                // 正在执行：如果当前任务缺少 L/XL，而这次请求需要，记下来等它结束。
                if (task.need_large && !existing.need_large) || (task.need_xl && !existing.need_xl)
                {
                    let entry = inner
                        .deferred_large
                        .entry(task.photo_id.clone())
                        .or_insert_with(|| task.clone());
                    entry.need_large |= task.need_large;
                    entry.need_xl |= task.need_xl;
                    if task.priority.rank() < entry.priority.rank() {
                        entry.priority = task.priority;
                    }
                }
                return Enqueued::Duplicate;
            }

            let higher_priority = task.priority.rank() < existing.priority.rank();
            let needs_large = task.need_large && !existing.need_large;
            let needs_xl = task.need_xl && !existing.need_xl;
            if !higher_priority && !needs_large && !needs_xl {
                return Enqueued::Duplicate;
            }

            // 从旧队列中取出同一个任务，合并优先级 / L·XL 需求后放回对应队列。
            let old_queue = inner.queue_mut(existing.priority);
            let Some(position) = old_queue
                .iter()
                .position(|queued| queued.photo_id == task.photo_id)
            else {
                // 状态不一致（理论上不会发生）：当成正在执行，等待本轮完成。
                return Enqueued::Duplicate;
            };
            let mut queued = old_queue.remove(position).expect("position checked");
            if higher_priority {
                queued.priority = task.priority;
            }
            queued.need_large |= task.need_large;
            queued.need_xl |= task.need_xl;
            let new_priority = queued.priority;
            let new_need_large = queued.need_large;
            let new_need_xl = queued.need_xl;
            inner.queue_mut(new_priority).push_back(queued);

            if let Some(entry) = inner.pending.get_mut(&task.photo_id) {
                entry.priority = new_priority;
                entry.need_large = new_need_large;
                entry.need_xl = new_need_xl;
            }

            drop(inner);
            self.ready.notify_one();
            return Enqueued::Added;
        }

        if inner.pending.len() >= self.capacity {
            // 新任务进不来时，优先为可见区域（High/Normal）腾出位置：
            // 丢弃一个后台 Low 任务；只有连 Low 都没有时才拒绝新任务。
            if task.priority == Priority::Low {
                tracing::debug!("Thumbnail lane full, low task dropped: {}", task.photo_id);
                return Enqueued::Full;
            }
            if let Some(evicted) = inner.low.pop_front() {
                inner.pending.remove(&evicted.photo_id);
            } else {
                tracing::debug!("Thumbnail lane full, task dropped: {}", task.photo_id);
                return Enqueued::Full;
            }
        }

        inner.pending.insert(
            task.photo_id.clone(),
            PendingTask {
                priority: task.priority,
                queued: true,
                need_large: task.need_large,
                need_xl: task.need_xl,
            },
        );
        inner.queue_mut(task.priority).push_back(task);

        drop(inner);
        self.ready.notify_one();
        Enqueued::Added
    }

    /// 入队或提升优先级。返回 true 表示任务被加入/重新排序。
    fn enqueue(&self, task: PipelineTask) -> bool {
        matches!(self.try_enqueue(task), Enqueued::Added)
    }

    /// 阻塞等待下一个任务，按 High → Normal → Low 顺序取。
    fn next(&self, timeout: Duration) -> Option<PipelineTask> {
        let deadline = Instant::now() + timeout;
        let mut inner = self.inner.lock().unwrap();

        loop {
            if let Some(task) = inner.pop() {
                if let Some(entry) = inner.pending.get_mut(&task.photo_id) {
                    entry.queued = false;
                }
                return Some(task);
            }

            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (guard, _) = self
                .ready
                .wait_timeout(inner, deadline.saturating_duration_since(now))
                .ok()?;
            inner = guard;
        }
    }

    /// 任务结束（成功或失败）后清理去重状态；必要时补生成延迟的 L。
    fn done(&self, photo_id: &str) {
        let deferred = {
            let mut inner = self.inner.lock().unwrap();
            inner.pending.remove(photo_id);
            inner.deferred_large.remove(photo_id)
        };

        if let Some(task) = deferred {
            let _ = self.enqueue(task);
        }
    }

    fn len(&self) -> usize {
        let inner = self.inner.lock().unwrap();
        inner.high.len() + inner.normal.len() + inner.low.len()
    }
}

// ─────────────────────────────────────────────────────────
//  ThumbnailPipeline
// ─────────────────────────────────────────────────────────

pub struct ThumbnailPipeline {
    /// JPEG / PNG / WebP / BMP 等原生格式
    fast: TaskLane,
    /// 相机 RAW（rawler）
    raw: TaskLane,
    /// HEIC / HEIF / AVIF（Sharp sidecar）
    sidecar: TaskLane,
    /// 应用退出时置位：worker 与后台补全线程看到后结束循环。
    stopping: AtomicBool,
    /// 后台补全的进度、失败记录与线程状态。
    backfill: Backfill,
}

impl Default for ThumbnailPipeline {
    fn default() -> Self {
        Self::new()
    }
}

impl ThumbnailPipeline {
    pub fn new() -> Self {
        Self::with_capacity(QUEUE_CAP)
    }

    /// 队列容量可调的构造：测试里用很小的容量验证“队列满了不丢任务”。
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            fast: TaskLane::with_capacity(capacity),
            raw: TaskLane::with_capacity(capacity),
            sidecar: TaskLane::with_capacity(capacity),
            stopping: AtomicBool::new(false),
            backfill: Backfill::new(),
        }
    }

    /// 将任务加入对应格式的优先级队列（去重 + 可提升优先级）
    pub fn enqueue(&self, task: PipelineTask) -> bool {
        matches!(self.try_enqueue(task), Enqueued::Added)
    }

    /// 同 [`Self::enqueue`]，但把“队列满了”和“这张照片已经在队列里”分开告诉调用方：
    /// 队列满的任务要留着重试，已在队列里的不用。
    pub(crate) fn try_enqueue(&self, task: PipelineTask) -> Enqueued {
        // 空 hash 会把缩略图写到 {thumb_dir}/.s.webp，且无法按 hash 定位/清理。
        // 哈希失败的图片直接跳过，避免污染缓存目录。
        if task.file_hash.is_empty() {
            tracing::warn!("Skipping thumbnail for {}: empty file_hash", task.photo_id);
            return Enqueued::Duplicate;
        }
        let path = std::path::Path::new(&task.file_path);
        if thumbnail::is_raw_format(path) {
            self.raw.try_enqueue(task)
        } else if thumbnail::needs_sidecar(path) {
            self.sidecar.try_enqueue(task)
        } else {
            self.fast.try_enqueue(task)
        }
    }

    /// 批量入队（thumbnail_request IPC 调用）
    pub fn enqueue_batch(
        &self,
        photo_ids: &[String],
        priority: Priority,
        db: &crate::state::DbPool,
    ) {
        let conn = match db.get() {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("enqueue_batch: DB pool: {e}");
                return;
            }
        };
        for id in photo_ids {
            if let Ok(Some(p)) = db::photo::get_by_id(&conn, id) {
                // 检查是否已有缩略图
                if p.thumbnail_s.is_some() && p.thumbnail_m.is_some() {
                    continue; // 已生成，跳过
                }
                self.enqueue(PipelineTask {
                    photo_id: id.clone(),
                    file_path: p.file_path,
                    file_hash: p.file_hash,
                    priority,
                    need_large: false,
                    need_xl: false,
                });
            }
        }
    }

    /// 队列中待处理任务总数（近似值）
    pub fn queue_len(&self) -> usize {
        self.fast.len() + self.raw.len() + self.sidecar.len()
    }

    /// 应用退出：worker 与后台补全线程结束循环。已经在生成的缩略图照常写完。
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
    }

    pub(crate) fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    pub(crate) fn backfill(&self) -> &Backfill {
        &self.backfill
    }

    /// 一张照片的缩略图没能生成：这一轮后台补全不再重复入队它。
    pub(crate) fn note_failure(&self, photo_id: &str) {
        self.backfill.note_failure(photo_id);
    }

    /// 开始一轮后台补全，或者让正在跑的那一轮从头再来（扫描结束、启动时调用）。
    /// 按页把还没有缩略图的照片喂给 Low 队列，队列快满时等着，见 [`backfill`]。
    pub fn start_backfill(self: &Arc<Self>, db: &crate::state::DbPool) {
        backfill::start(self, db)
    }

    /// 后台补全线程是否还在跑。
    pub fn backfill_running(&self) -> bool {
        self.backfill.is_running()
    }

    /// 测试用：把三条队列里排着的任务全部取出（不等待），返回 photo_id。
    #[cfg(test)]
    pub(crate) fn drain_for_test(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for lane in [&self.fast, &self.raw, &self.sidecar] {
            while let Some(task) = lane.next(Duration::ZERO) {
                lane.done(&task.photo_id);
                ids.push(task.photo_id);
            }
        }
        ids
    }
}

// ─────────────────────────────────────────────────────────
//  Worker 启动（后台循环）
//
//  设计：常规格式使用独立 rayon 池；RAW / Sidecar 各一条串行线程。
//  这样慢格式不会占满共享线程池，也不会互相嵌套 rayon 造成死锁。
// ─────────────────────────────────────────────────────────

/// 启动缩略图生成工作线程（应用启动时调用一次）
///
/// - `worker_count`：常规格式工作线程数（建议 min(cpu_count, 4)）
/// - `sink`：缩略图事件出口；返回的 `Arc<ThumbnailPipeline>` 由调用方持有用于入队
pub fn start_workers(
    pipeline: Arc<ThumbnailPipeline>,
    db: crate::state::DbPool,
    thumb_dir: PathBuf,
    cache: SharedCache,
    sidecar: Arc<Mutex<SidecarHandle>>,
    sink: Arc<dyn ThumbnailSink>,
    worker_count: usize,
) {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(worker_count)
        .thread_name(|i| format!("thumb-worker-{i}"))
        .build()
        .expect("Failed to build thumbnail thread pool");

    // ── 常规格式：dispatcher + rayon 池 ──
    {
        let pipeline_c = Arc::clone(&pipeline);
        let db_c = db.clone();
        let thumb_c = thumb_dir.clone();
        let cache_c = Arc::clone(&cache);
        let sidecar_c = Arc::clone(&sidecar);
        let sink_c = Arc::clone(&sink);

        // 在途任务配额：rayon 的队列是无界的，若 dispatcher 把所有排队任务
        // 一次性 spawn 进去，后到的 High 任务只能排在整批 Low 任务之后，
        // 优先级提升与取消都会失效。这里只允许 worker_count 个任务同时在途，
        // 队列里剩下的任务仍可被提升优先级。
        let (slots_tx, slots_rx) = crossbeam_channel::bounded::<()>(worker_count);
        for _ in 0..worker_count {
            let _ = slots_tx.send(());
        }
        let slots_tx_worker = slots_tx.clone();

        std::thread::Builder::new()
            .name("thumb-dispatcher".into())
            .spawn(move || {
                tracing::info!("Thumbnail dispatcher started ({worker_count} workers)");

                loop {
                    let Some(task) = pipeline_c.fast.next(Duration::from_secs(5)) else {
                        if pipeline_c.is_stopping() {
                            break;
                        }
                        continue;
                    };

                    // 等一个空闲槽位；worker 完成后归还。
                    if slots_rx.recv().is_err() {
                        break;
                    }

                    let photo_id = task.photo_id.clone();
                    let db_t = db_c.clone();
                    let thumb_t = thumb_c.clone();
                    let cache_t = Arc::clone(&cache_c);
                    let sidecar_t = Arc::clone(&sidecar_c);
                    let sink_t = Arc::clone(&sink_c);
                    let pipeline_t = Arc::clone(&pipeline_c);
                    let slots_tx_t = slots_tx_worker.clone();

                    pool.spawn(move || {
                        if let Err(e) = process_task(
                            &task,
                            &db_t,
                            &thumb_t,
                            &cache_t,
                            &sidecar_t,
                            sink_t.as_ref(),
                        ) {
                            tracing::warn!("Thumbnail task failed for {}: {e}", task.photo_id);
                            emit_task_failed(sink_t.as_ref(), &task, &e);
                            pipeline_t.note_failure(&task.photo_id);
                        }
                        pipeline_t.fast.done(&photo_id);
                        let _ = slots_tx_t.send(());
                    });
                }
            })
            .expect("Failed to spawn thumb-dispatcher thread");
    }

    let lane_context = WorkerContext {
        db,
        thumb_dir,
        cache,
        sidecar,
        sink,
    };

    // ── RAW：网格预览主要是内嵌 JPEG 扫描，可以并行；rawler 显影本身
    //    由 decode_lock 串行，保证不会同时做多个高内存显影。 ──
    let raw_workers = std::thread::available_parallelism()
        .map(|n| (n.get() / 2).clamp(1, 3))
        .unwrap_or(2);
    start_lane_workers(
        "thumb-raw-worker",
        raw_workers,
        LaneSelector::Raw,
        Arc::clone(&pipeline),
        lane_context.clone(),
    );

    // ── Sidecar：Sharp 进程本身串行，单独一条队列避免阻塞常规格式 ──
    start_lane_workers(
        "thumb-sidecar-worker",
        1,
        LaneSelector::Sidecar,
        pipeline,
        lane_context,
    );
}

#[derive(Clone)]
struct WorkerContext {
    db: crate::state::DbPool,
    thumb_dir: PathBuf,
    cache: SharedCache,
    sidecar: Arc<Mutex<SidecarHandle>>,
    sink: Arc<dyn ThumbnailSink>,
}

#[derive(Clone, Copy)]
enum LaneSelector {
    Raw,
    Sidecar,
}

fn lane_for(pipeline: &ThumbnailPipeline, selector: LaneSelector) -> &TaskLane {
    match selector {
        LaneSelector::Raw => &pipeline.raw,
        LaneSelector::Sidecar => &pipeline.sidecar,
    }
}

fn start_lane_workers(
    name: &str,
    count: usize,
    selector: LaneSelector,
    pipeline: Arc<ThumbnailPipeline>,
    context: WorkerContext,
) {
    for index in 0..count.max(1) {
        let pipeline = Arc::clone(&pipeline);
        let context = context.clone();
        let thread_name = if count > 1 {
            format!("{name}-{index}")
        } else {
            name.to_string()
        };

        std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || loop {
                let Some(task) = lane_for(&pipeline, selector).next(Duration::from_secs(5)) else {
                    if pipeline.is_stopping() {
                        break;
                    }
                    continue;
                };
                let photo_id = task.photo_id.clone();
                if let Err(e) = process_task(
                    &task,
                    &context.db,
                    &context.thumb_dir,
                    &context.cache,
                    &context.sidecar,
                    context.sink.as_ref(),
                ) {
                    tracing::warn!("Thumbnail task failed for {}: {e}", task.photo_id);
                    emit_task_failed(context.sink.as_ref(), &task, &e);
                    pipeline.note_failure(&task.photo_id);
                }
                lane_for(&pipeline, selector).done(&photo_id);
            })
            .expect("Failed to spawn thumbnail lane thread");
    }
}

fn emit_task_failed(sink: &dyn ThumbnailSink, task: &PipelineTask, error: &AppError) {
    let size = if task.need_xl {
        "xl"
    } else if task.need_large {
        "l"
    } else {
        "s"
    };
    sink.failed(&task.photo_id, size, &error.to_string());
}

// ─────────────────────────────────────────────────────────
//  process_task — 单张图片缩略图生成
// ─────────────────────────────────────────────────────────

fn process_task(
    task: &PipelineTask,
    db: &crate::state::DbPool,
    thumb_dir: &std::path::Path,
    cache: &SharedCache,
    sidecar: &Arc<Mutex<SidecarHandle>>,
    sink: &dyn ThumbnailSink,
) -> Result<()> {
    let source = std::path::Path::new(&task.file_path);

    // BUGFIX: photos_purge / photos_purge_data / trash auto-purge can remove a photo
    // while its thumbnail task is still queued. Without this check the worker would
    // recreate the just-deleted .webp files as orphans — the exact leak we fixed.
    // A DB lookup failure (e.g., pool exhaustion) must NOT skip; that would permanently
    // lose legitimate thumbnails. Only a missing (purged) or trashed row is skipped.
    let photo_active = match db.get() {
        Ok(conn) => match crate::db::photo::get_by_id(&conn, &task.photo_id) {
            Ok(Some(p)) => !p.is_deleted,
            Ok(None) => false,
            Err(_) => true,
        },
        Err(_) => true,
    };
    if !photo_active {
        tracing::debug!(
            "Thumbnail: photo {} no longer active, skipping",
            task.photo_id
        );
        return Ok(());
    }

    // ── 构建输出路径 ──
    let _bucket = thumbnail::ensure_bucket_dir(thumb_dir, &task.file_hash)?;
    let path_s = thumbnail::thumb_path(thumb_dir, &task.file_hash, ThumbSize::S);
    let path_m = thumbnail::thumb_path(thumb_dir, &task.file_hash, ThumbSize::M);
    let path_l = thumbnail::thumb_path(thumb_dir, &task.file_hash, ThumbSize::L);
    let path_xl = thumbnail::thumb_path(thumb_dir, &task.file_hash, ThumbSize::Xl);

    // ── 检查缓存（已存在则更新 DB 后直接返回）──
    let s_exists = path_s.exists();
    let m_exists = path_m.exists();

    if s_exists && m_exists && !task.need_large && !task.need_xl {
        // 缩略图已在磁盘，只需确保 DB 记录同步
        update_db_thumbnails(db, &task.photo_id, &path_s, &path_m, None)?;
        return Ok(());
    }

    // ── 生成缩略图 ──
    let needs_raw = thumbnail::is_raw_format(source);
    let needs_sidecar = thumbnail::needs_sidecar(source);
    let needs_large = task.need_large;
    let needs_xl = task.need_xl;
    let mut large_error: Option<String> = None;
    let mut xl_error: Option<String> = None;

    if needs_raw {
        // S/M 先走容器内的 JPEG 预览扫描（通常是毫秒级），L/XL 再按需用
        // rawler 解析。这样导入后网格不会因为等待 RAW 解析而整片空白。
        if !s_exists || !m_exists {
            let grid_image = raw_preview::extract_grid_preview(source)?;
            let (bytes_s, bytes_m) =
                encoder::generate_thumbnails_pair_from_image(&grid_image, WEBP_QUALITY)?;
            write_thumbnail_atomic(&path_s, bytes_s)?;
            write_thumbnail_atomic(&path_m, bytes_m)?;
        }

        if (needs_large && !path_l.exists()) || (needs_xl && !path_xl.exists()) {
            let full_image = raw_preview::extract_preview(source)?;
            if needs_large && !path_l.exists() {
                match encoder::generate_thumbnail_from_image(
                    &full_image,
                    ThumbSize::L,
                    WEBP_QUALITY,
                ) {
                    Ok(bytes_l) => write_thumbnail_atomic(&path_l, bytes_l)?,
                    Err(e) => {
                        tracing::warn!("RAW L thumbnail failed for {}: {e}", task.photo_id);
                        large_error = Some(e.to_string());
                    }
                }
            }
            if needs_xl && !path_xl.exists() {
                match encoder::generate_thumbnail_from_image(
                    &full_image,
                    ThumbSize::Xl,
                    WEBP_QUALITY,
                ) {
                    Ok(bytes_xl) => write_thumbnail_atomic(&path_xl, bytes_xl)?,
                    Err(e) => {
                        tracing::warn!("RAW XL thumbnail failed for {}: {e}", task.photo_id);
                        xl_error = Some(e.to_string());
                    }
                }
            }
        }
    } else if needs_sidecar {
        // HEIC / AVIF → Sharp sidecar
        let mut sizes = vec![ThumbSize::S, ThumbSize::M];
        let mut outputs = vec![path_s.clone(), path_m.clone()];

        if needs_large {
            sizes.push(ThumbSize::L);
            outputs.push(path_l.clone());
        }
        if needs_xl {
            sizes.push(ThumbSize::Xl);
            outputs.push(path_xl.clone());
        }

        let mut sc = sidecar.lock().unwrap();
        let resp = sc.request_thumbnails(source, &sizes, &outputs, WEBP_QUALITY)?;

        if !resp.ok {
            return Err(AppError::Sidecar(
                resp.error.unwrap_or_else(|| "Unknown sidecar error".into()),
            ));
        }
    } else {
        // 常规格式 → image crate（一次解码，两次 resize）
        if !s_exists || !m_exists {
            let (bytes_s, bytes_m) = encoder::generate_thumbnails_pair(source, WEBP_QUALITY)?;
            write_thumbnail_atomic(&path_s, bytes_s)?;
            write_thumbnail_atomic(&path_m, bytes_m)?;
        }

        if needs_large && !path_l.exists() {
            match encoder::generate_thumbnail(source, ThumbSize::L, WEBP_QUALITY) {
                Ok(bytes_l) => write_thumbnail_atomic(&path_l, bytes_l)?,
                Err(e) => {
                    tracing::warn!("L thumbnail failed for {}: {e}", task.photo_id);
                    large_error = Some(e.to_string());
                }
            }
        }

        if needs_xl && !path_xl.exists() {
            match encoder::generate_thumbnail(source, ThumbSize::Xl, WEBP_QUALITY) {
                Ok(bytes_xl) => write_thumbnail_atomic(&path_xl, bytes_xl)?,
                Err(e) => {
                    tracing::warn!("XL thumbnail failed for {}: {e}", task.photo_id);
                    xl_error = Some(e.to_string());
                }
            }
        }
    }

    // ── 更新 DB ──
    // ✅ 修复 E0308（mismatched types Option<&PathBuf> vs Option<&Path>）：
    //    原代码 Some(&path_l) 类型为 Option<&PathBuf>，
    //    但 update_db_thumbnails 参数期望 Option<&std::path::Path>。
    //    修复：用 .as_path() 显式转换，并加类型标注消除歧义。
    let large_path: Option<&std::path::Path> = if needs_large && path_l.exists() {
        Some(path_l.as_path())
    } else {
        None
    };
    update_db_thumbnails(db, &task.photo_id, &path_s, &path_m, large_path)?;

    // ── 更新缓存索引 ──
    // 一次加锁记下这几档；超限时的逐出（包括扫描磁盘）由 cache 模块在锁外完成。
    {
        let mut sizes = vec![
            (ThumbSize::S.file_suffix(), path_s.clone()),
            (ThumbSize::M.file_suffix(), path_m.clone()),
        ];
        if needs_large && path_l.exists() {
            sizes.push((ThumbSize::L.file_suffix(), path_l.clone()));
        }
        if needs_xl && path_xl.exists() {
            sizes.push((ThumbSize::Xl.file_suffix(), path_xl.clone()));
        }
        crate::thumbnail::cache::insert_sizes(cache, &task.photo_id, &sizes);
    }

    // ── 发送 thumb:ready 事件 ──
    sink.ready(&task.photo_id, "s");
    sink.ready(&task.photo_id, "m");
    if needs_large && path_l.exists() {
        sink.ready(&task.photo_id, "l");
    }
    if needs_xl && path_xl.exists() {
        sink.ready(&task.photo_id, "xl");
    }
    if let Some(error) = large_error {
        sink.failed(&task.photo_id, "l", &error);
    }
    if let Some(error) = xl_error {
        sink.failed(&task.photo_id, "xl", &error);
    }

    tracing::debug!("Thumbnail done: {}", task.photo_id);
    Ok(())
}

// ─────────────────────────────────────────────────────────
//  DB 更新
// ─────────────────────────────────────────────────────────

fn update_db_thumbnails(
    db: &crate::state::DbPool,
    photo_id: &str,
    path_s: &std::path::Path,
    path_m: &std::path::Path,
    path_l: Option<&std::path::Path>,
) -> Result<()> {
    let conn = db
        .get()
        .map_err(|e| AppError::Other(format!("DB pool: {e}")))?;
    // ✅ 修复 E0515（cannot return value referencing temporary value）：
    //    原代码 path_l.map(|p| p.to_string_lossy().as_ref()).as_deref() 中，
    //    to_string_lossy() 返回 Cow<str>，.as_ref() 借用了该临时值，
    //    临时值在语句结束后被 drop，导致悬垂引用。
    //    修复：改用 .into_owned() 将 Cow 转为 String（拥有所有权），
    //    再 .as_deref() 得到 &str，生命周期由局部变量 path_l_str 控制，安全。
    let path_l_str: Option<String> = path_l.map(|p| p.to_string_lossy().into_owned());
    db::photo::update_thumbnails(
        &conn,
        photo_id,
        Some(path_s.to_string_lossy().as_ref()),
        Some(path_m.to_string_lossy().as_ref()),
        path_l_str.as_deref(),
    )?;
    Ok(())
}

// ─────────────────────────────────────────────────────────
//  后台补全：见 backfill.rs（ThumbnailPipeline::start_backfill）
// ─────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, priority: Priority, need_large: bool) -> PipelineTask {
        PipelineTask {
            photo_id: id.to_string(),
            file_path: format!("/tmp/{id}.jpg"),
            file_hash: id.to_string(),
            priority,
            need_large,
            need_xl: false,
        }
    }

    #[test]
    fn lane_serves_high_before_low() {
        let lane = TaskLane::new();
        assert!(lane.enqueue(task("low", Priority::Low, false)));
        assert!(lane.enqueue(task("high", Priority::High, false)));

        let first = lane.next(Duration::ZERO).expect("high task");
        assert_eq!(first.photo_id, "high");
        let second = lane.next(Duration::ZERO).expect("low task");
        assert_eq!(second.photo_id, "low");
    }

    #[test]
    fn lane_promotes_queued_task() {
        let lane = TaskLane::new();
        assert!(lane.enqueue(task("photo", Priority::Low, false)));
        assert!(lane.enqueue(task("photo", Priority::High, false)));

        let promoted = lane.next(Duration::ZERO).expect("promoted task");
        assert_eq!(promoted.priority, Priority::High);
        assert_eq!(lane.len(), 0);
    }

    #[test]
    fn atomic_write_leaves_no_partial_file_on_success() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aa").join("aa11.s.webp");

        write_thumbnail_atomic(&path, b"webp-bytes".to_vec()).unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"webp-bytes");
        // 临时文件必须被 rename 掉，不能留在 bucket 目录里。
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files left behind: {leftovers:?}"
        );
    }

    #[test]
    fn atomic_write_is_safe_for_concurrent_writers_to_the_same_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab").join("ab12.s.webp");
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let p = path.clone();
                std::thread::spawn(move || {
                    write_thumbnail_atomic(&p, vec![i as u8; 4096]).unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 4096, "final thumbnail must be complete");
        assert!(
            bytes.iter().all(|b| *b == bytes[0]),
            "concurrent writers must not interleave bytes"
        );
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "no temp files should remain");
    }

    #[test]
    fn atomic_write_replaces_existing_thumbnail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thumb.webp");
        std::fs::write(&path, b"old").unwrap();

        write_thumbnail_atomic(&path, b"new".to_vec()).unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn lane_defers_large_until_running_task_finishes() {
        let lane = TaskLane::new();
        assert!(lane.enqueue(task("photo", Priority::Normal, false)));

        let running = lane.next(Duration::ZERO).expect("running task");
        assert!(!running.need_large);
        assert!(!lane.enqueue(task("photo", Priority::High, true)));

        lane.done("photo");
        let deferred = lane.next(Duration::ZERO).expect("deferred L task");
        assert!(deferred.need_large);
        assert_eq!(deferred.priority, Priority::High);
    }
}
