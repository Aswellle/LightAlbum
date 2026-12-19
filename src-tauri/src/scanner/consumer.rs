// src-tauri/src/scanner/consumer.rs
//
// watcher 提示的消费循环，以及提示丢失之后的对账。
//
// 消费线程逐组处理入口通道里的提示：同一路径只留最后一条，等文件稳定
// （settle.rs）之后核对（sync.rs）——文件读取在读取预算里并行（budget.rs），
// 写库留在消费线程上按提示的顺序做——一组结束统一推进 revision、发一次
// library:changed。各阶段的用时累计在 `ConsumerStats` 里，基准与诊断读取。提示只说明“这个路径可能变了”，事实以处理时的 stat 与文件
// 内容为准：提示说“没了”但文件还在，照样按“还在”核对，反过来也一样。
// 出现与消失的提示对任何路径都会发：一个新出现的目录里可能有整棵照片树，
// 而里面的文件不会再有各自的事件。
//
// 这一轮处理不了的路径（还在写、读不了）进重试队列，按退避间隔再试，直到
// 成功或者它不属于任何监听根；队列有容量上限，放不下的转成对账。
//
// 对账：提示丢失（通道满、监听出错、后端要求重新扫描）、新目录出现、重试队列
// 放不下——这些情况下丢掉的变化无法重放，只能重新扫描受影响的监听根，把数据库
// 与磁盘对齐。对账在独立线程上运行，同一时刻只有一个，两次开始之间至少间隔
// `reconcile_interval`；消费循环退出时取消正在跑的对账。`run_scan` 只在磁盘与
// 库不一致时才发 `library:changed`，所以对账本身对前端是静默的。

use crate::commands::scan::{run_scan, LibraryChange, ScanOutcome, ScanProgress, ScanSink};
use crate::metadata::exif::ExifData;
use crate::ocr::scheduler::OcrRuntime;
use crate::scanner::budget::ReadBudget;
use crate::scanner::settle::{self, Stamp};
use crate::scanner::sync::{
    self, apply_present, confirm_removed, SyncDelta, SyncOutcome, WatchedRoots,
};
use crate::scanner::watcher::{FsChange, ReconcileScope, WatchIngress};
use crate::state::{store_revision, DbPool, ScanControl, ScanStatus};
use crate::thumbnail::pipeline::ThumbnailPipeline;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// 消费循环的时间参数与容量。生产环境用默认值，测试用更短的值。
#[derive(Debug, Clone, Copy)]
pub struct Tuning {
    /// 第一次重试前等多久；之后逐次翻倍，最长 `retry_max`。
    pub retry_first: Duration,
    pub retry_max: Duration,
    /// 重试队列最多记多少个路径。放不下的路径不重试，转成对账。
    pub retry_cap: usize,
    /// 两次对账开始之间至少间隔多久。持续丢提示时靠它把对账压成低频。
    pub reconcile_interval: Duration,
    /// 有对账在跑时，消费循环多久看一次它结束没有。
    pub reconcile_poll: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            retry_first: Duration::from_secs(1),
            retry_max: Duration::from_secs(30),
            retry_cap: 10_000,
            reconcile_interval: Duration::from_secs(30),
            reconcile_poll: Duration::from_millis(500),
        }
    }
}

/// 消费线程依赖的句柄。
pub struct WatchContext {
    pub db: DbPool,
    pub pipeline: Option<Arc<ThumbnailPipeline>>,
    pub ocr: Arc<OcrRuntime>,
    pub sink: Arc<dyn ScanSink>,
    pub revision: Arc<AtomicU64>,
    pub ingress: Arc<WatchIngress>,
    /// 消费线程把时间花在了哪里（累计值）。
    pub stats: Arc<ConsumerStats>,
}

/// 消费线程各阶段的累计用时（微秒）与计数。并行读取的阶段是各线程用时之和。
#[derive(Debug, Default)]
pub struct ConsumerStats {
    /// 给提示分类：逐个 stat、判断是不是支持的格式。
    pub classify_us: AtomicU64,
    /// 等文件稳定。
    pub settle_us: AtomicU64,
    /// 打开文件，含被拒绝的尝试（有人开着它写）。
    pub open_us: AtomicU64,
    /// 读 EXIF、尺寸、哈希，以及读完后的复查。
    pub read_us: AtomicU64,
    /// 和库里的行比较、落盘。
    pub db_us: AtomicU64,
    /// 确认消失的路径。
    pub removed_us: AtomicU64,
    /// 走过“打开 + 读取”的路径数。
    pub read: AtomicU64,
    /// 写过库的路径数。
    pub applied: AtomicU64,
}

/// 把从 `started` 到现在的用时记到统计里。
fn add_us(total: &AtomicU64, started: Instant) {
    total.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// 一个等过稳定的路径读取之后的结果。
struct ReadDone {
    path: PathBuf,
    /// 归属的监听根（入库用的原始写法）。
    folder: String,
    outcome: sync::Stable<(ExifData, String)>,
}

/// 后台线程：消费入口通道里的提示，直到通道关闭（watcher 被丢弃）。
pub fn run(rx: mpsc::Receiver<Vec<FsChange>>, ctx: WatchContext) {
    run_with(rx, ctx, Tuning::default());
}

/// [`run`]，时间参数由调用方给。
pub fn run_with(rx: mpsc::Receiver<Vec<FsChange>>, ctx: WatchContext, tuning: Tuning) {
    Consumer::new(ctx, tuning).drive(rx);
}

struct Consumer {
    ctx: WatchContext,
    tuning: Tuning,
    roots: WatchedRoots,
    retry: RetryQueue,
    reconcile: Reconciler,
}

impl Consumer {
    fn new(ctx: WatchContext, tuning: Tuning) -> Self {
        let roots = WatchedRoots::new(ctx.db.clone());
        Self {
            ctx,
            tuning,
            roots,
            retry: RetryQueue::default(),
            reconcile: Reconciler::default(),
        }
    }

    fn drive(&mut self, rx: mpsc::Receiver<Vec<FsChange>>) {
        // 已经从通道取出、还没处理的一批。
        let mut waiting: Option<Vec<FsChange>> = None;
        loop {
            // 这一轮的提示：通道里已经等着的全部。
            let mut fresh: Vec<FsChange> = waiting.take().unwrap_or_default();
            let mut taken = fresh.len();
            for batch in rx.try_iter() {
                taken += batch.len();
                fresh.extend(batch);
            }
            // 取走即算处理：这之后到达的同一路径提示必须还能进通道。
            self.ctx.ingress.release(taken);
            // 到期的重试也在这一轮处理，哪怕通道里没有新提示。
            if !fresh.is_empty() || self.retry.has_due(Instant::now()) {
                self.handle(fresh);
            }

            // 对账的推进，以及下一个需要醒来的时间点。
            let now = Instant::now();
            let wake = self
                .reconcile
                .pump(&self.ctx, &mut self.roots, now, self.tuning)
                .or_else(|| self.retry.next_due());

            waiting = match wake {
                Some(at) if at > now => match rx.recv_timeout(at - now) {
                    Ok(batch) => Some(batch),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                },
                // 时间点已经到了：马上进入下一轮。让出一毫秒，万一有到期却一直
                // 处理不掉的条目，循环也不会变成满负荷空转。
                Some(_) => {
                    std::thread::sleep(Duration::from_millis(1));
                    None
                }
                None => match rx.recv() {
                    Ok(batch) => Some(batch),
                    Err(_) => break,
                },
            };
        }
        self.reconcile.stop();
        tracing::info!("Filesystem watcher event loop exited");
    }

    /// 处理从通道取到的一组提示，加上到期的重试（每个路径至多一条），结束时把
    /// 这一组造成的变化一次发出。
    fn handle(&mut self, fresh: Vec<FsChange>) {
        // 新的提示到了：之前为这个路径排的重试作废。要么这次就处理掉，
        // 要么从这一次的失败重新计时。
        for change in &fresh {
            self.retry.forget(change.path());
        }
        let mut hints = fresh;
        hints.extend(
            self.retry
                .due(Instant::now())
                .into_iter()
                .map(FsChange::Modified),
        );
        let latest = latest_hint_per_path(hints);

        let mut delta = SyncDelta::default();
        let mut to_settle: Vec<PathBuf> = Vec::new();
        let mut gone: Vec<PathBuf> = Vec::new();
        let mut dirs: Vec<PathBuf> = Vec::new();
        let classify_started = Instant::now();
        for change in &latest {
            let path = change.path();
            if let FsChange::Removed(_) = change {
                if settle::is_gone(path) {
                    gone.push(path.to_path_buf());
                    continue;
                }
                // 提示说没了、文件其实还在（删掉又建回来、改名后改回）：按“还在”核对。
            }
            match Stamp::of(path) {
                // 成了目录（文件删掉之后在原地建了同名目录）：交给对账，不再重试。
                Ok(stamp) if stamp.is_dir => {
                    self.retry.forget(path);
                    dirs.push(path.to_path_buf());
                }
                Ok(_) if crate::scanner::is_supported(path) => to_settle.push(path.to_path_buf()),
                // 出现的提示对任何路径都会发（它可能是个装着照片的目录）；
                // 普通文件只索引图片格式，别的不用管。
                Ok(_) => self.retry.forget(path),
                Err(e) if e.kind() == io::ErrorKind::NotFound => gone.push(path.to_path_buf()),
                Err(e) => {
                    // 读不出状态（权限、卷不可达）：当作还在，稍后再试。
                    tracing::debug!("Watcher: cannot stat {}: {e}", path.display());
                    self.defer(path);
                }
            }
        }

        add_us(&self.ctx.stats.classify_us, classify_started);

        // 新出现的目录：里面的文件不会再有各自的事件（整棵树移入、解压），交给对账。
        if !dirs.is_empty() {
            self.reconcile
                .request(ReconcileScope::Under(dirs), &mut self.roots);
        }

        let settled = {
            let started = Instant::now();
            let settled =
                settle::wait_stable(&to_settle, settle::SETTLE_INTERVAL, settle::SETTLE_MAX_WAIT);
            add_us(&self.ctx.stats.settle_us, started);
            settled
        };

        // 已经稳定的路径：先在消费线程上确认归属的监听根（查缓存，不做文件 I/O），
        // 再把文件读取并行放出去。写库留在消费线程上按提示的顺序做。
        let mut due: Vec<(PathBuf, Stamp, String)> = Vec::new();
        for path in &to_settle {
            // 到上限还在写：这一轮不读，稍后再试。
            if settled.is_unstable(path) {
                self.defer(path);
                continue;
            }
            // 等待期间消失的路径不在采样里：按“没了”确认。
            let Some(stamp) = settled.stamps.get(path).copied() else {
                gone.push(path.to_path_buf());
                continue;
            };
            // 不在任何监听根之下：读都不读。
            let Some(folder) = self.roots.folder_for(path) else {
                delta.note_ignored(&path.to_string_lossy());
                self.retry.forget(path);
                continue;
            };
            due.push((path.clone(), stamp, folder));
        }

        for read in self.read_files(due) {
            let path = read.path;
            match read.outcome {
                sync::Stable::Read(content, stamp) => {
                    let started = Instant::now();
                    let outcome = apply_present(
                        &self.ctx.db,
                        &path,
                        &read.folder,
                        stamp,
                        content,
                        self.ctx.pipeline.as_deref(),
                        &mut delta,
                    );
                    add_us(&self.ctx.stats.db_us, started);
                    match outcome {
                        Ok(SyncOutcome::Applied) => {
                            self.ctx.stats.applied.fetch_add(1, Ordering::Relaxed);
                            self.retry.forget(&path);
                        }
                        Ok(SyncOutcome::Outside) => self.retry.forget(&path),
                        Ok(SyncOutcome::Unstable) => self.defer(&path),
                        Ok(SyncOutcome::Vanished) => gone.push(path),
                        Err(e) => {
                            // 写库出错。路径已经没了：按“没了”确认。
                            if settle::is_gone(&path) {
                                gone.push(path);
                            } else {
                                tracing::debug!(
                                    "Watcher: {} could not be written: {e}",
                                    path.display()
                                );
                                self.defer(&path);
                            }
                        }
                    }
                }
                sync::Stable::Unstable => self.defer(&path),
                sync::Stable::Vanished => gone.push(path),
                sync::Stable::Failed(error) => {
                    // 读不了。读的时候文件没了：按“没了”确认。
                    if settle::is_gone(&path) {
                        gone.push(path);
                    } else {
                        tracing::debug!("Watcher: {} could not be read: {error}", path.display());
                        self.defer(&path);
                    }
                }
            }
        }

        let removed_started = Instant::now();
        for path in &gone {
            match confirm_removed(&self.ctx.db, path, &mut delta) {
                Ok(_) => self.retry.forget(path),
                Err(e) => {
                    tracing::debug!("Watcher: {} could not be checked: {e}", path.display());
                    self.defer(path);
                }
            }
        }

        add_us(&self.ctx.stats.removed_us, removed_started);

        let waiting = self.retry.len();
        if waiting > 0 {
            tracing::debug!("Watcher: {waiting} path(s) are still being written or unreadable");
        }
        self.publish(delta);
    }

    /// 这一轮处理不了：排进重试队列；队列放不下就转成对账。
    fn defer(&mut self, path: &Path) {
        if !self.retry.schedule(path, Instant::now(), self.tuning) {
            tracing::warn!(
                "Watcher: retry queue is full; {} will be picked up by a reconcile",
                path.display()
            );
            self.reconcile.request(
                ReconcileScope::Under(vec![path.to_path_buf()]),
                &mut self.roots,
            );
        }
    }

    /// 在读取预算里并行打开、读取一批已经稳定的路径，结果与输入顺序一致。
    ///
    /// 每个路径占一个读取槽位，罩住打开、读取、关闭与读完后的复查。内存有界：
    /// 结果里每个路径只有元数据与哈希，一批的大小受入口容量的限制。
    fn read_files(&self, due: Vec<(PathBuf, Stamp, String)>) -> Vec<ReadDone> {
        let budget = ReadBudget::shared();
        let stats = Arc::clone(&self.ctx.stats);
        budget.map(due, move |(path, before, folder)| {
            let _slot = budget.read_slot();
            let started = Instant::now();
            let opened = sync::open_stable(&path, before);
            add_us(&stats.open_us, started);
            let started = Instant::now();
            let outcome = sync::read_opened(&path, opened, sync::inspect);
            add_us(&stats.read_us, started);
            stats.read.fetch_add(1, Ordering::Relaxed);
            ReadDone {
                path,
                folder,
                outcome,
            }
        })
    }

    fn publish(&self, delta: SyncDelta) {
        if !delta.ignored.is_empty() {
            tracing::debug!(
                "Watcher: hints outside the watched folders, e.g. {}",
                delta.ignored.join(", ")
            );
        }

        // OCR：只为新增 / 内容变化的照片入队（启用时），与扫描路径同一份队列逻辑。
        if !delta.touched.is_empty() && self.ctx.ocr.is_enabled() {
            match self.ctx.db.get() {
                Ok(conn) => {
                    if let Err(e) = crate::ocr::queue::enqueue_paths(&conn, &delta.touched) {
                        tracing::warn!("Watcher: OCR enqueue failed: {e}");
                    }
                }
                Err(e) => tracing::error!("Watcher: DB pool during OCR enqueue: {e}"),
            }
        }

        if !delta.change.is_empty() {
            let next = self.ctx.revision.fetch_add(1, Ordering::SeqCst) + 1;
            store_revision(&self.ctx.db, next);
            self.ctx.sink.library_changed(&delta.change, next);
        }
    }
}

/// 同一组里一个路径可能有多条提示（删除后重建、先改再改名）：最后一条说了算，
/// 位置留在它第一次出现的地方。
fn latest_hint_per_path(changes: Vec<FsChange>) -> Vec<FsChange> {
    let mut position: HashMap<PathBuf, usize> = HashMap::new();
    let mut latest: Vec<FsChange> = Vec::with_capacity(changes.len());
    for change in changes {
        match position.get(change.path()) {
            Some(index) => latest[*index] = change,
            None => {
                position.insert(change.path().to_path_buf(), latest.len());
                latest.push(change);
            }
        }
    }
    latest
}

// ─────────────────────────────────────────────────────────
//  重试队列
// ─────────────────────────────────────────────────────────

/// 一个还没处理完的路径。
#[derive(Debug, Clone, Copy)]
struct Retry {
    due: Instant,
    /// 已经重试过几次。
    attempts: u32,
}

/// 这一轮处理不了、稍后要再试的路径。按路径去重，容量见 [`Tuning::retry_cap`]。
#[derive(Debug, Default)]
struct RetryQueue {
    entries: HashMap<PathBuf, Retry>,
}

impl RetryQueue {
    fn forget(&mut self, path: &Path) {
        self.entries.remove(path);
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    /// 安排稍后重试。同一个路径连续失败时，等待时间逐次翻倍，最长 `retry_max`。
    /// 队列已满、而这是新路径时返回 false：调用方应转成对账。
    fn schedule(&mut self, path: &Path, now: Instant, tuning: Tuning) -> bool {
        let known = self.entries.contains_key(path);
        if !known && self.entries.len() >= tuning.retry_cap {
            return false;
        }
        let attempts = self.entries.get(path).map_or(0, |retry| retry.attempts + 1);
        let backoff = tuning
            .retry_first
            .saturating_mul(1_u32 << attempts.min(20))
            .min(tuning.retry_max);
        self.entries.insert(
            path.to_path_buf(),
            Retry {
                due: now + backoff,
                attempts,
            },
        );
        true
    }

    /// 到期的路径。不移除：条目记着已经重试过几次，再次失败时要接着退避。
    /// 处理得了的路径由调用方 `forget`，处理不了的再次 `schedule`。
    fn due(&self, now: Instant) -> Vec<PathBuf> {
        self.entries
            .iter()
            .filter(|(_, retry)| retry.due <= now)
            .map(|(path, _)| path.clone())
            .collect()
    }

    fn has_due(&self, now: Instant) -> bool {
        self.entries.values().any(|retry| retry.due <= now)
    }

    fn next_due(&self) -> Option<Instant> {
        self.entries.values().map(|retry| retry.due).min()
    }
}

// ─────────────────────────────────────────────────────────
//  对账
// ─────────────────────────────────────────────────────────

/// 一次对账要扫描的监听根。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// 全部监听根。
    All,
    /// 这些监听根。
    Roots(Vec<String>),
}

impl Target {
    fn merge(self, other: Target) -> Target {
        match (self, other) {
            (Target::All, _) | (_, Target::All) => Target::All,
            (Target::Roots(mut mine), Target::Roots(theirs)) => {
                for root in theirs {
                    if !mine.contains(&root) {
                        mine.push(root);
                    }
                }
                Target::Roots(mine)
            }
        }
    }
}

/// 对账的调度状态。只有消费线程读写它。
#[derive(Default)]
struct Reconciler {
    /// 正在跑的对账线程。
    running: Option<std::thread::JoinHandle<()>>,
    /// 它的取消句柄。
    control: Option<ScanControl>,
    /// 等待中的对账范围（多次请求合并成一个）。
    pending: Option<Target>,
    /// 上一次对账开始的时间。
    last_started: Option<Instant>,
}

impl Reconciler {
    /// 请求一次对账，与等待中的请求合并。
    fn request(&mut self, scope: ReconcileScope, roots: &mut WatchedRoots) {
        if let Some(target) = resolve_scope(scope, roots) {
            self.pending = Some(match self.pending.take() {
                Some(waiting) => waiting.merge(target),
                None => target,
            });
        }
    }

    /// 取走入口那边登记的请求。
    fn absorb(&mut self, ctx: &WatchContext, roots: &mut WatchedRoots) {
        if let Some(scope) = ctx.ingress.take_reconcile_request() {
            self.request(scope, roots);
        }
    }

    /// 推进一步：收掉已经结束的线程，该启动时启动。
    ///
    /// 返回需要再次推进的时间点：对账在跑（等它结束），或者请求被限频压着。
    fn pump(
        &mut self,
        ctx: &WatchContext,
        roots: &mut WatchedRoots,
        now: Instant,
        tuning: Tuning,
    ) -> Option<Instant> {
        if let Some(thread) = self.running.take_if(|thread| thread.is_finished()) {
            let _ = thread.join();
            self.control = None;
        }
        self.absorb(ctx, roots);

        if self.running.is_none() {
            if let Some(target) = self.pending.take() {
                let opens_at = self
                    .last_started
                    .map_or(now, |at| at + tuning.reconcile_interval);
                if now >= opens_at {
                    self.start(ctx, target, now);
                } else {
                    self.pending = Some(target);
                    return Some(opens_at);
                }
            }
        }
        // 有对账在跑：隔一小会儿再看它结束没有，等它的请求才能接上。
        self.running.as_ref().map(|_| now + tuning.reconcile_poll)
    }

    fn start(&mut self, ctx: &WatchContext, target: Target, now: Instant) {
        let control = ScanControl::default();
        let spawned = std::thread::Builder::new()
            .name("watch-reconcile".into())
            .spawn({
                let control = control.clone();
                let db = ctx.db.clone();
                let ocr = Arc::clone(&ctx.ocr);
                let sink = Arc::clone(&ctx.sink);
                let revision = Arc::clone(&ctx.revision);
                let ingress = Arc::clone(&ctx.ingress);
                let job = target.clone();
                move || reconcile(db, ocr, sink, revision, ingress, job, control)
            });
        // 不管线程有没有起来，都从现在开始限频：起不来时请求留着，到下一个间隔再试。
        self.last_started = Some(now);
        match spawned {
            Ok(thread) => {
                self.running = Some(thread);
                self.control = Some(control);
            }
            Err(e) => {
                tracing::error!("Watcher: failed to start reconcile thread: {e}");
                self.pending = Some(target);
            }
        }
    }

    /// 消费循环退出：取消正在跑的对账（它在当前批次之后停下）。
    fn stop(&mut self) {
        if let Some(control) = &self.control {
            control.cancel();
        }
    }
}

/// 把“这些路径之下的监听根”解析成根的列表；一个都对不上时不需要对账。
fn resolve_scope(scope: ReconcileScope, roots: &mut WatchedRoots) -> Option<Target> {
    match scope {
        ReconcileScope::All => Some(Target::All),
        ReconcileScope::Under(paths) => {
            let mut targets: Vec<String> = Vec::new();
            for path in &paths {
                if let Some(root) = roots.folder_for(path) {
                    if !targets.contains(&root) {
                        targets.push(root);
                    }
                }
            }
            (!targets.is_empty()).then_some(Target::Roots(targets))
        }
    }
}

/// 对账线程：对每个受影响的监听根做一次目录扫描。
fn reconcile(
    db: DbPool,
    ocr: Arc<OcrRuntime>,
    sink: Arc<dyn ScanSink>,
    revision: Arc<AtomicU64>,
    ingress: Arc<WatchIngress>,
    target: Target,
    control: ScanControl,
) {
    let folders = match target {
        Target::All => WatchedRoots::new(db.clone()).all(),
        Target::Roots(roots) => roots,
    };
    let quiet = QuietSink(sink.as_ref());
    let mut offline: Vec<PathBuf> = Vec::new();
    for folder in folders {
        if control.is_cancelled() {
            break;
        }
        // 离线的卷不是“文件都没了”：这次跳过，请求留着，等它重新可达再来。
        if !Path::new(&folder).exists() {
            offline.push(PathBuf::from(&folder));
            continue;
        }
        tracing::info!("Watcher: reconciling {folder}");
        run_scan(
            db.clone(),
            Arc::new(Mutex::new(ScanStatus::default())),
            Arc::clone(&revision),
            Arc::clone(&ocr),
            &quiet,
            folder,
            control.clone(),
        );
    }
    if !offline.is_empty() {
        tracing::debug!(
            "Watcher: {} watched folder(s) are offline; the reconcile stays pending",
            offline.len()
        );
        ingress.request_reconcile(ReconcileScope::Under(offline));
    }
}

/// 对账用的事件出口：只转发图库变化与读取错误，不向前端报告扫描进度。
struct QuietSink<'a>(&'a dyn ScanSink);

impl ScanSink for QuietSink<'_> {
    fn progress(&self, _progress: &ScanProgress) {}

    fn walk_error(&self, path: &str, error: &str) {
        self.0.walk_error(path, error);
    }

    fn completed(&self, _outcome: &ScanOutcome, _revision: u64) {}

    fn library_changed(&self, change: &LibraryChange, revision: u64) {
        self.0.library_changed(change, revision);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::hasher;
    use std::io::Write;

    /// 等图库变化的上限。正常情况下一二百毫秒就到，这里只防止测试挂死。
    const WAIT: Duration = Duration::from_secs(15);

    fn hint(kind: u8, path: &str) -> FsChange {
        match kind {
            0 => FsChange::Created(PathBuf::from(path)),
            1 => FsChange::Modified(PathBuf::from(path)),
            _ => FsChange::Removed(PathBuf::from(path)),
        }
    }

    fn created(path: &Path) -> FsChange {
        FsChange::Created(path.to_path_buf())
    }

    fn modified(path: &Path) -> FsChange {
        FsChange::Modified(path.to_path_buf())
    }

    fn removed(path: &Path) -> FsChange {
        FsChange::Removed(path.to_path_buf())
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    // ─────────────────────────────────────────────────────
    //  提示合并
    // ─────────────────────────────────────────────────────

    #[test]
    fn last_hint_per_path_wins_and_order_is_kept() {
        let changes = vec![
            hint(2, "/p/a.jpg"),
            hint(0, "/p/a.jpg"),
            hint(1, "/p/b.jpg"),
            hint(1, "/p/a.jpg"),
        ];

        assert_eq!(
            latest_hint_per_path(changes),
            vec![hint(1, "/p/a.jpg"), hint(1, "/p/b.jpg")]
        );
    }

    #[test]
    fn a_group_without_repeats_is_kept_as_is() {
        let changes = vec![hint(0, "/p/a.jpg"), hint(2, "/p/b.jpg")];
        assert_eq!(latest_hint_per_path(changes.clone()), changes);
    }

    // ─────────────────────────────────────────────────────
    //  重试队列
    // ─────────────────────────────────────────────────────

    #[test]
    fn retries_back_off_and_cap_out() {
        let mut queue = RetryQueue::default();
        let tuning = Tuning {
            retry_first: Duration::from_secs(1),
            retry_max: Duration::from_secs(3),
            ..Tuning::default()
        };
        let start = Instant::now();
        let a = Path::new("/p/a.jpg");
        let b = Path::new("/p/b.jpg");

        assert!(queue.schedule(a, start, tuning));
        assert_eq!(queue.next_due(), Some(start + Duration::from_secs(1)));
        // 没到期：什么都不报。
        assert!(queue.due(start).is_empty());

        // 连续失败：1 s → 2 s → 3 s（封顶）→ 3 s。
        let second = start + Duration::from_secs(1);
        assert_eq!(queue.due(second), vec![a.to_path_buf()]);
        assert!(queue.schedule(a, second, tuning));
        assert_eq!(queue.next_due(), Some(second + Duration::from_secs(2)));

        let third = second + Duration::from_secs(2);
        assert_eq!(queue.due(third), vec![a.to_path_buf()]);
        assert!(queue.schedule(a, third, tuning));
        assert_eq!(queue.next_due(), Some(third + Duration::from_secs(3)));

        let fourth = third + Duration::from_secs(3);
        assert_eq!(queue.due(fourth), vec![a.to_path_buf()]);
        assert!(queue.schedule(a, fourth, tuning));
        assert_eq!(queue.next_due(), Some(fourth + Duration::from_secs(3)));

        // 另一个路径各自计时；只报到期的那一个。
        assert!(queue.schedule(b, fourth, tuning));
        assert_eq!(
            queue.due(fourth + Duration::from_secs(1)),
            vec![b.to_path_buf()]
        );
        assert_eq!(queue.len(), 2);

        // 处理成功：移出队列。
        queue.forget(a);
        assert_eq!(queue.next_due(), Some(fourth + Duration::from_secs(1)));
    }

    #[test]
    fn a_fresh_hint_cancels_the_pending_retry() {
        let mut queue = RetryQueue::default();
        let start = Instant::now();
        let a = Path::new("/p/a.jpg");
        let tuning = Tuning::default();
        assert!(queue.schedule(a, start, tuning));
        assert!(queue.schedule(a, start, tuning));
        assert_eq!(queue.next_due(), Some(start + Duration::from_secs(2)));

        // 新提示到了：旧的排队作废，再失败从第一次重新计时。
        queue.forget(a);
        assert_eq!(queue.next_due(), None);
        assert!(queue.schedule(a, start, tuning));
        assert_eq!(queue.next_due(), Some(start + tuning.retry_first));
    }

    #[test]
    fn a_full_queue_refuses_new_paths_but_keeps_renewing_its_own() {
        let mut queue = RetryQueue::default();
        let tuning = Tuning {
            retry_cap: 1,
            ..Tuning::default()
        };
        let start = Instant::now();
        let a = Path::new("/p/a.jpg");

        assert!(queue.schedule(a, start, tuning));
        assert!(!queue.schedule(Path::new("/p/b.jpg"), start, tuning));
        // 已在队列里的路径仍然可以续期。
        assert!(queue.schedule(a, start, tuning));
        assert_eq!(queue.len(), 1);
    }

    // ─────────────────────────────────────────────────────
    //  对账范围
    // ─────────────────────────────────────────────────────

    #[test]
    fn reconcile_targets_merge_by_union() {
        let all = Target::All;
        let roots = Target::Roots(vec!["/p/a".into(), "/p/b".into()]);

        assert_eq!(
            roots.clone().merge(Target::Roots(vec!["/p/b".into()])),
            roots
        );
        assert_eq!(
            roots.clone().merge(Target::Roots(vec!["/p/c".into()])),
            Target::Roots(vec!["/p/a".into(), "/p/b".into(), "/p/c".into()])
        );
        assert_eq!(roots.clone().merge(all.clone()), all);
        assert_eq!(all.merge(Target::Roots(vec!["/p/a".into()])), Target::All);
    }

    // ─────────────────────────────────────────────────────
    //  带真实文件与数据库的消费循环
    // ─────────────────────────────────────────────────────

    /// 测试用的时间参数：重试与对账轮询都压到几十毫秒。
    fn fast() -> Tuning {
        Tuning {
            retry_first: Duration::from_millis(40),
            retry_max: Duration::from_millis(160),
            retry_cap: 10_000,
            reconcile_interval: Duration::from_secs(30),
            reconcile_poll: Duration::from_millis(20),
        }
    }

    /// 记录消费循环发出的图库变化。
    #[derive(Default)]
    struct Probe {
        changes: Mutex<Vec<(LibraryChange, u64)>>,
    }

    impl ScanSink for Probe {
        fn progress(&self, _progress: &ScanProgress) {}

        fn walk_error(&self, _path: &str, _error: &str) {}

        fn completed(&self, _outcome: &ScanOutcome, _revision: u64) {}

        fn library_changed(&self, change: &LibraryChange, revision: u64) {
            self.changes
                .lock()
                .unwrap()
                .push((change.clone(), revision));
        }
    }

    /// 一个在跑的消费循环、它监听的图库目录和临时数据库。
    struct Running {
        tx: Option<mpsc::SyncSender<Vec<FsChange>>>,
        db: DbPool,
        root: PathBuf,
        probe: Arc<Probe>,
        ingress: Arc<WatchIngress>,
        stats: Arc<ConsumerStats>,
        thread: Option<std::thread::JoinHandle<()>>,
        // 目录必须比连接池活得久。
        _dir: tempfile::TempDir,
    }

    impl Running {
        /// 一个监听根（`root`），数据库放在临时目录里。
        fn start(root: PathBuf, dir: tempfile::TempDir, tuning: Tuning) -> Self {
            let db_path = dir.path().join("library.db");
            let db = r2d2::Pool::builder()
                .max_size(3)
                .build(r2d2_sqlite::SqliteConnectionManager::file(&db_path))
                .unwrap();
            crate::db::schema::run_migrations(&db.get().unwrap(), &db_path).unwrap();
            Self::start_with(db, root, dir, tuning)
        }

        /// 临时目录下的 `library/` 作为监听根。
        fn start_library(tuning: Tuning) -> Self {
            let dir = tempfile::tempdir().unwrap();
            // 名字不能以点开头：临时目录本身是隐藏的。
            let root = dir.path().join("library");
            std::fs::create_dir(&root).unwrap();
            Self::start(root, dir, tuning)
        }

        fn start_with(db: DbPool, root: PathBuf, dir: tempfile::TempDir, tuning: Tuning) -> Self {
            watch(&db, &text(&root));
            let (tx, rx) = mpsc::sync_channel(64);
            let probe = Arc::new(Probe::default());
            let ingress = Arc::new(WatchIngress::new(tx.clone()));
            let stats = Arc::new(ConsumerStats::default());
            let ctx = WatchContext {
                db: db.clone(),
                pipeline: None,
                ocr: Arc::new(OcrRuntime::new(false)),
                sink: probe.clone(),
                revision: Arc::new(AtomicU64::new(0)),
                ingress: Arc::clone(&ingress),
                stats: Arc::clone(&stats),
            };
            let thread = std::thread::spawn(move || run_with(rx, ctx, tuning));
            Self {
                tx: Some(tx),
                db,
                root,
                probe,
                ingress,
                stats,
                thread: Some(thread),
                _dir: dir,
            }
        }

        /// 监听根之下的一个路径。相对路径用 `/` 分隔，逐段拼接得到原生分隔符
        /// （`file_path` 入库用的就是这种写法）。
        fn path(&self, relative: &str) -> PathBuf {
            relative
                .split('/')
                .filter(|part| !part.is_empty())
                .fold(self.root.clone(), |path, part| path.join(part))
        }

        fn write(&self, relative: &str, bytes: &[u8]) -> PathBuf {
            let path = self.path(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, bytes).unwrap();
            path
        }

        fn send(&self, changes: Vec<FsChange>) {
            self.tx.as_ref().unwrap().send(changes).unwrap();
        }

        fn changes(&self) -> Vec<(LibraryChange, u64)> {
            self.probe.changes.lock().unwrap().clone()
        }

        /// 等到第 `index` 次图库变化（从 0 计）。
        fn change(&self, index: usize) -> (LibraryChange, u64) {
            self.until(
                || self.changes().len() > index,
                &format!("no library change #{index}"),
            );
            self.changes()[index].clone()
        }

        fn until(&self, condition: impl Fn() -> bool, message: &str) {
            let deadline = Instant::now() + WAIT;
            while !condition() {
                assert!(Instant::now() < deadline, "{message}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        /// 等一小会儿，确认没有第 `index` 次图库变化。
        fn assert_no_more_changes(&self, index: usize) {
            std::thread::sleep(Duration::from_millis(700));
            let changes = self.changes();
            assert!(
                changes.len() <= index,
                "unexpected library change: {:?}",
                changes.get(index)
            );
        }

        /// 一行的 (哈希, 是否可见)。没有这一行时为 None。
        fn row(&self, path: &Path) -> Option<(String, bool)> {
            self.db
                .get()
                .unwrap()
                .query_row(
                    "SELECT file_hash, is_deleted FROM photos WHERE file_path = ?1",
                    [text(path)],
                    |row| Ok((row.get(0)?, row.get::<_, i64>(1)? == 0)),
                )
                .ok()
        }

        fn visible_rows(&self) -> u64 {
            self.db
                .get()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM photos WHERE is_deleted = 0",
                    [],
                    |row| row.get::<_, i64>(0).map(|count| count as u64),
                )
                .unwrap()
        }

        /// 停止消费循环，等它退出。返回等了多久。
        fn stop(mut self) -> Duration {
            let started = Instant::now();
            // 入口也持有通道的发送端，先放开它。
            self.ingress.close();
            drop(self.tx.take());
            self.thread.take().unwrap().join().unwrap();
            started.elapsed()
        }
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

    #[test]
    fn a_new_file_is_indexed_and_announced() {
        let app = Running::start_library(Tuning::default());
        let path = app.write("2024/a.jpg", b"one photo");

        app.send(vec![created(&path)]);

        let (change, revision) = app.change(0);
        assert_eq!(change.added, [text(&path)]);
        assert_eq!(revision, 1);
        assert_eq!(
            app.row(&path),
            Some((hasher::hash_file(&path).unwrap(), true))
        );
        app.stop();
    }

    #[test]
    fn a_replaced_file_is_updated_whichever_way_it_was_written() {
        let app = Running::start_library(Tuning::default());
        let path = app.write("a.jpg", b"first");
        app.send(vec![created(&path)]);
        app.change(0);

        // 编辑器“写临时文件再改名覆盖”：到达的提示是先移除、再出现。
        let tmp = app.path("a.jpg.savetmp");
        std::fs::write(&tmp, b"second, longer").unwrap();
        std::fs::rename(&tmp, &path).unwrap();
        app.send(vec![removed(&path), created(&path)]);
        let (change, _) = app.change(1);
        assert_eq!(change.modified, [text(&path)]);
        assert!(change.added.is_empty() && change.removed.is_empty());
        assert_eq!(
            app.row(&path),
            Some((hasher::hash_file(&path).unwrap(), true))
        );

        // 原地改写。
        std::fs::write(&path, b"third").unwrap();
        app.send(vec![modified(&path)]);
        let (change, _) = app.change(2);
        assert_eq!(change.modified, [text(&path)]);
        assert_eq!(app.row(&path).unwrap().0, hasher::hash_file(&path).unwrap());

        // 只被 touch、内容没变：不打扰前端。
        let later = std::time::SystemTime::now() + Duration::from_secs(10);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        app.send(vec![modified(&path)]);
        app.assert_no_more_changes(3);
        app.stop();
    }

    #[test]
    fn a_batch_of_new_files_is_indexed_in_hint_order() {
        // 读取是并行的，图库变化的顺序仍要和提示一致。
        let app = Running::start_library(Tuning::default());
        let paths: Vec<PathBuf> = (0..40)
            .map(|i| {
                let name = format!("p{i:02}.jpg");
                app.write(&name, format!("photo {i}").as_bytes())
            })
            .collect();
        app.send(paths.iter().map(|path| created(path)).collect());

        let (change, revision) = app.change(0);
        assert_eq!(revision, 1);
        assert_eq!(
            change.added,
            paths.iter().map(|path| text(path)).collect::<Vec<_>>()
        );
        assert!(change.modified.is_empty() && change.removed.is_empty());
        app.until(|| app.visible_rows() == 40, "forty photos");
        app.stop();
    }

    #[test]
    fn time_spent_in_each_phase_is_recorded() {
        let app = Running::start_library(Tuning::default());
        for i in 0..4 {
            let path = app.write(&format!("p{i}.jpg"), format!("photo {i}").as_bytes());
            app.send(vec![created(&path)]);
        }
        app.until(|| app.visible_rows() == 4, "four photos");

        let stats = &app.stats;
        assert_eq!(
            stats.read.load(Ordering::Relaxed),
            4,
            "one open + read per path"
        );
        assert_eq!(stats.applied.load(Ordering::Relaxed), 4);
        for phase in [
            &stats.classify_us,
            &stats.settle_us,
            &stats.open_us,
            &stats.read_us,
            &stats.db_us,
        ] {
            assert!(phase.load(Ordering::Relaxed) > 0, "every phase takes time");
        }
        app.stop();
    }

    #[test]
    fn a_removed_file_is_hidden_exactly_once() {
        let app = Running::start_library(Tuning::default());
        let path = app.write("a.jpg", b"content");
        app.send(vec![created(&path)]);
        app.change(0);

        std::fs::remove_file(&path).unwrap();
        app.send(vec![removed(&path)]);
        let (change, _) = app.change(1);
        assert_eq!(change.removed, [text(&path)]);
        assert_eq!(app.row(&path).map(|(_, visible)| visible), Some(false));

        // 重复的删除提示、从未入库的路径：不推进 revision，不发事件。
        app.send(vec![
            removed(&path),
            removed(&app.path("never-indexed.jpg")),
        ]);
        app.assert_no_more_changes(2);
        app.stop();
    }

    #[test]
    fn a_removal_hint_for_a_file_that_is_still_there_rechecks_it() {
        let app = Running::start_library(Tuning::default());
        let path = app.write("a.jpg", b"first");
        app.send(vec![created(&path)]);
        app.change(0);

        // 删掉又立刻建回来（同步工具的写法），只有“没了”的提示到达。
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"recreated with other content").unwrap();
        app.send(vec![removed(&path)]);

        let (change, _) = app.change(1);
        assert_eq!(change.modified, [text(&path)]);
        assert_eq!(
            app.row(&path),
            Some((hasher::hash_file(&path).unwrap(), true))
        );
        app.stop();
    }

    #[test]
    fn a_file_that_is_not_an_image_is_never_indexed() {
        let app = Running::start_library(Tuning::default());
        // 出现的提示对任何路径都会发；编辑器的附属文件、系统缓存都不是照片。
        let sidecar = app.write("IMG_001.xmp", b"<xmp/>");
        app.send(vec![created(&sidecar), modified(&sidecar)]);

        app.assert_no_more_changes(0);
        assert_eq!(app.row(&sidecar), None);
        app.stop();
    }

    #[test]
    fn a_present_hint_for_a_path_that_vanished_hides_it() {
        let app = Running::start_library(Tuning::default());
        let path = app.write("a.jpg", b"content");
        app.send(vec![created(&path)]);
        app.change(0);

        // 文件在这条提示被处理之前就没了。
        std::fs::remove_file(&path).unwrap();
        app.send(vec![modified(&path)]);

        let (change, _) = app.change(1);
        assert_eq!(change.removed, [text(&path)]);
        app.stop();
    }

    #[test]
    fn a_removed_directory_takes_its_photos_with_it() {
        let app = Running::start_library(Tuning::default());
        let names = [
            "album/one.jpg",
            "album/two.jpg",
            "album/inner/three.jpg",
            "outside.jpg",
        ];
        let paths: Vec<PathBuf> = names.iter().map(|name| app.write(name, b"x")).collect();
        app.send(paths.iter().map(|path| created(path)).collect());
        assert_eq!(app.change(0).0.added_total, 4);

        // 删除整个目录时，文件系统只为目录本身发一个事件。
        std::fs::remove_dir_all(app.path("album")).unwrap();
        app.send(vec![removed(&app.path("album"))]);

        let (change, _) = app.change(1);
        assert_eq!(change.removed_total, 3);
        assert!(!change.removed.contains(&text(&app.path("outside.jpg"))));
        assert_eq!(app.visible_rows(), 1);
        app.stop();
    }

    #[test]
    fn hints_outside_the_watched_folders_are_ignored() {
        let app = Running::start_library(fast());
        let outside = app._dir.path().join("elsewhere.jpg");
        std::fs::write(&outside, b"not watched").unwrap();

        app.send(vec![created(&outside), modified(&outside)]);

        app.assert_no_more_changes(0);
        assert_eq!(app.row(&outside), None);
        app.stop();
    }

    #[test]
    fn repeated_hints_for_one_path_end_in_one_visible_row_and_no_removal() {
        let app = Running::start_library(Tuning::default());
        let a = app.write("a.jpg", b"a");
        let b = app.write("b.jpg", b"b");
        // 三批提示接连到达：消费线程还在等第一批稳定，后两批已经排在通道里。
        app.send(vec![created(&a)]);
        app.send(vec![modified(&a), created(&b)]);
        app.send(vec![removed(&b), created(&b)]);

        app.until(
            || {
                app.changes()
                    .iter()
                    .any(|(change, _)| change.added.contains(&text(&b)))
            },
            "b is never announced",
        );
        app.assert_no_more_changes(app.changes().len());
        let changes = app.changes();
        assert!(
            changes
                .iter()
                .all(|(change, _)| change.removed_total == 0 && change.modified_total == 0),
            "{changes:?}"
        );
        let added: Vec<&String> = changes
            .iter()
            .flat_map(|(change, _)| change.added.iter())
            .collect();
        assert_eq!(added, [&text(&a), &text(&b)]);
        assert_eq!(app.row(&b).map(|(_, visible)| visible), Some(true));
        app.stop();
    }

    /// 以不共享任何访问的方式打开一个文件并保持打开：别的句柄读它会失败，
    /// 直到这个句柄释放。相当于“有人正开着它写”。
    #[cfg(windows)]
    fn locked(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::write(path, b"locked").unwrap();
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn a_file_someone_is_still_writing_is_indexed_once_it_settles() {
        let app = Running::start_library(fast());
        let path = app.path("a.jpg");
        let mut writer = std::fs::File::create(&path).unwrap();
        writer.write_all(b"half").unwrap();
        writer.flush().unwrap();

        app.send(vec![created(&path)]);
        // 写的人还开着句柄：跨过几次重试也不入库、不发事件、不惊动对账。
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(app.row(&path), None);
        assert!(app.changes().is_empty());
        assert_eq!(app.ingress.reconcile_requests(), 0);

        // 写完关掉句柄：下一次重试把它入库，哈希对应完整内容。
        writer.write_all(b" and the other half").unwrap();
        writer.flush().unwrap();
        drop(writer);

        let (change, _) = app.change(0);
        assert_eq!(change.added, [text(&path)]);
        assert_eq!(
            app.row(&path),
            Some((hasher::hash_file(&path).unwrap(), true))
        );
        app.stop();
    }

    #[cfg(windows)]
    #[test]
    fn paths_the_retry_queue_cannot_hold_are_left_to_a_reconcile() {
        let app = Running::start_library(Tuning {
            retry_cap: 1,
            ..fast()
        });
        // 一个没有任何提示覆盖的文件：只有对账才会索引它。
        let unhinted = app.write("unhinted.jpg", b"found by the reconcile");
        let first = app.path("first.jpg");
        let second = app.path("second.jpg");
        let _first_lock = locked(&first);
        let _second_lock = locked(&second);

        app.send(vec![created(&first), created(&second)]);

        // 第二个路径挤不进容量为 1 的重试队列：转成对账。这是本用例里唯一的对账
        // 来源，所以 unhinted 被索引就说明对账确实跑了。
        let (change, _) = app.change(0);
        assert!(change.added.contains(&text(&unhinted)), "{change:?}");
        assert_eq!(app.row(&unhinted).map(|(_, visible)| visible), Some(true));
        app.stop();
    }

    #[test]
    fn a_new_directory_is_reconciled_within_its_own_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("library");
        std::fs::create_dir(&root).unwrap();
        let app = Running::start(root.clone(), dir, fast());
        // 第二个监听根里也有一个没被提示覆盖的文件：对账不能波及它。
        let other = app._dir.path().join("other");
        std::fs::create_dir(&other).unwrap();
        watch(&app.db, &text(&other));
        let stray = other.join("stray.jpg");
        std::fs::write(&stray, b"in the other root").unwrap();
        // 整棵树移入：只有目录本身有事件。
        let moved = app.path("moved");
        for name in ["moved/one.jpg", "moved/sub/two.jpg"] {
            app.write(name, name.as_bytes());
        }

        app.send(vec![created(&moved)]);

        let (change, _) = app.change(0);
        assert_eq!(change.added_total, 2);
        for name in ["moved/one.jpg", "moved/sub/two.jpg"] {
            let path = app.path(name);
            assert_eq!(app.row(&path).map(|(_, visible)| visible), Some(true));
            // 归属的是监听根，不是这个新目录。
            let folder: String = app
                .db
                .get()
                .unwrap()
                .query_row(
                    "SELECT folder_path FROM photos WHERE file_path = ?1",
                    [text(&path)],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(folder, text(&root));
        }
        app.assert_no_more_changes(1);
        assert_eq!(app.row(&stray), None);
        assert_eq!(moved, app.path("moved"));
        app.stop();
    }

    #[test]
    fn reconcile_requests_from_the_watcher_callback_are_served() {
        let app = Running::start_library(fast());
        let unhinted = app.write("unhinted.jpg", b"found by the reconcile");

        app.ingress.request_reconcile(ReconcileScope::All);

        let (change, _) = app.change(0);
        assert_eq!(change.added, [text(&unhinted)]);
        app.stop();
    }

    #[cfg(windows)]
    #[test]
    fn closing_the_channel_ends_the_loop_even_with_a_retry_pending() {
        let app = Running::start_library(fast());
        let path = app.path("a.jpg");
        let _lock = locked(&path);
        app.send(vec![created(&path)]);
        std::thread::sleep(Duration::from_millis(300));

        // 通道关闭：循环退出，最多等完手上这一轮的稳定性检测。
        let db = app.db.clone();
        let waited = app.stop();
        assert!(waited < WAIT, "loop took {waited:?} to exit");
        let conn = db.get().unwrap();
        let mut statement = conn.prepare("SELECT COUNT(*) FROM photos").unwrap();
        assert_eq!(
            statement.query_row([], |row| row.get::<_, i64>(0)).unwrap(),
            0
        );
    }
}
