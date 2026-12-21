// src-tauri/src/commands/scan.rs
//
// 扫描相关 Tauri IPC 命令
//
// Round-4（F-01）：DbPool 替代 Arc<Mutex<Connection>>
// Round-5（F-03）：import_scan 动态注册 watcher；folders_remove 动态注销
// Bugfix-A（DB_ERROR Toast）：
//   所有 state.db.lock().unwrap() / db.lock().unwrap() 旧写法已移除。
//   state 端使用 state.conn()?，spawn_blocking 内部使用 db.get().unwrap()
//   (r2d2 连接池的正确取用方式)。
//
// Bugfix-B（扫描进度不显示）：
//   原来 progress emit 代码块被包裹在 `if !new_photos.is_empty()` 内部，
//   导致以下场景进度事件永远不发出：
//     - 批次内所有文件都已在 DB 中（to_add 为空，to_update 也为空）
//     - 批次内只有 to_update 没有 to_add
//   修复：将 progress 计算和 emit 移到 `if !new_photos.is_empty()` 外部，
//   无论批次是否有新增文件，每 300ms 发出一次进度事件。
//   同时增加 `current_file` 从 to_update/to_add 合并取值，
//   让进度条在"全部已索引仅更新"场景下也能正常推进。
//
// Bugfix-C（future not Send 编译错误）：
//   run_scan 为纯同步函数，通过 spawn_blocking 调用，避免 BatchIterator
//   (Box<dyn Iterator> 非 Send) 跨 .await 导致 E0277。
//
// Phase-A（library:changed 格式统一）：
//   原 run_scan 末尾 emit 使用数字格式（added: u64），与 state.rs watcher
//   发送的数组格式（added: string[]）不一致，导致前端 eventBus.ts 需要
//   `any` workaround。
//   修复：收集新增/更新/缺失文件的路径字符串，改为数组格式 emit，
//   与 watcher 路径保持一致，消除双格式分歧。
//   同时 folders_remove 的 library:changed 也统一为空数组格式。
//
// 事件载荷（LibraryChange / ScanOutcome）：
//   library:changed 的路径明细有上限，首次导入十万张照片不再把 13 MB 的路径
//   塞进一个事件；真实数量放在 addedCount / modifiedCount / removedCount 里，
//   前端据此决定局部更新还是整体刷新。scan:completed 带 errors / cancelled，
//   不完整的扫描不会在前端显示成成功。

use crate::db::photo as photo_db;
use crate::db::photo::NewPhoto;
use crate::error::AppError;
use crate::metadata::exif::ExifData;
use crate::scanner::budget::ReadBudget;
use crate::scanner::settle::{self, Stamp};
use crate::scanner::source::Source;
use crate::scanner::sync::{self, photo_record, stamp_modified, stamp_time, Stable};
use crate::scanner::{
    differ,
    walker::{FileEntry, FileWalker},
};
use crate::state::{AppState, DbPool, ScanControl, ScanGuard, ScanStatus};
use serde::Serialize;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tauri::{AppHandle, Emitter, State};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanProgress {
    pub task_id: String,
    pub folder: String,
    pub phase: ScanPhase,
    pub discovered: u64,
    pub indexed: u64,
    pub thumbnails_done: u64,
    pub errors: u64,
    pub current_file: Option<String>,
    pub speed_per_sec: f64,
    pub eta_seconds: Option<f64>,
    pub percent: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ScanPhase {
    Discovering,
    Indexing,
    GeneratingThumbnails,
    Completed,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedFolder {
    pub path: String,
    pub added_at: String,
    pub last_scan_at: Option<String>,
    pub photo_count: i64,
}

// ─────────────────────────────────────────────────────────
//  扫描结果类型
// ─────────────────────────────────────────────────────────

/// `library:changed` 里路径明细的上限（三类合计）。
///
/// 前端收到超过 2000 条路径就整体刷新照片视图，不再逐条解析，所以明细带到这里
/// 为止就够用；首次导入十万张照片时全部带上约 13 MB。真实数量由 `*_total` 给出。
pub const LIBRARY_EVENT_PATH_CAP: usize = 2000;

/// 一批图库变化：路径明细有上限，`*_total` 始终是真实数量。
///
/// 私密相册里的照片不进入路径明细、也不计入 `*_total`：事件会广播给渲染
/// 进程，不能借 `library:changed` 泄漏私密照片的文件名或数量。只要本批里
/// 有这类变化，`hidden_total` 就非零，事件仍会发出（带 `refresh: true`），
/// 前端据此刷新当前打开的视图。
#[derive(Debug, Default, Clone)]
pub struct LibraryChange {
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub removed: Vec<String>,
    pub added_total: u64,
    pub modified_total: u64,
    pub removed_total: u64,
    pub hidden_total: u64,
}

impl LibraryChange {
    pub fn push_added(&mut self, path: String) {
        self.added_total += 1;
        if self.detail_len() < LIBRARY_EVENT_PATH_CAP {
            self.added.push(path);
        }
    }

    pub fn push_modified(&mut self, path: String) {
        self.modified_total += 1;
        if self.detail_len() < LIBRARY_EVENT_PATH_CAP {
            self.modified.push(path);
        }
    }

    pub fn push_removed(&mut self, path: String) {
        self.removed_total += 1;
        if self.detail_len() < LIBRARY_EVENT_PATH_CAP {
            self.removed.push(path);
        }
    }

    /// 记录一条不能公开明细的变化（私密相册照片）。
    pub fn push_hidden(&mut self) {
        self.hidden_total += 1;
    }

    fn detail_len(&self) -> usize {
        self.added.len() + self.modified.len() + self.removed.len()
    }

    /// 三类变化的总数。
    pub fn total(&self) -> u64 {
        self.added_total + self.modified_total + self.removed_total
    }

    pub fn has_hidden(&self) -> bool {
        self.hidden_total > 0
    }

    pub fn is_empty(&self) -> bool {
        self.total() == 0 && self.hidden_total == 0
    }

    /// 明细是否完整（没有被上限截断）。
    pub fn is_complete(&self) -> bool {
        self.detail_len() as u64 == self.total()
    }
}

enum ChangeKind {
    Added,
    Modified,
    Removed,
}

/// 把一条变化写进事件：私密相册照片只记一个 hidden 计数，不暴露路径。
fn push_change(
    change: &mut LibraryChange,
    conn: &rusqlite::Connection,
    path: &str,
    kind: ChangeKind,
) {
    if crate::auth::access::photo_path_in_private_album(conn, path) {
        change.push_hidden();
        return;
    }
    match kind {
        ChangeKind::Added => change.push_added(path.to_string()),
        ChangeKind::Modified => change.push_modified(path.to_string()),
        ChangeKind::Removed => change.push_removed(path.to_string()),
    }
}

/// 错误事件里的路径：私密相册照片只显示占位文本，不泄漏路径或文件名。
fn public_error_path(db: &DbPool, path: &str) -> String {
    match db.get() {
        Ok(conn) if !crate::auth::access::photo_path_in_private_album(&conn, path) => {
            path.to_string()
        }
        _ => "[hidden]".to_string(),
    }
}

/// 进度事件里显示的当前文件名：如果它是私密照片，就不显示。
fn public_current_file(
    db: &DbPool,
    new_photos: &[NewPhoto],
    updated_photos: &[NewPhoto],
    entries: &[FileEntry],
) -> Option<String> {
    let (path, name) = if let Some(p) = new_photos.last() {
        (p.file_path.clone(), p.file_name.clone())
    } else if let Some(p) = updated_photos.last() {
        (p.file_path.clone(), p.file_name.clone())
    } else {
        let e = entries.last()?;
        (e.path.to_string_lossy().into_owned(), e.file_name.clone())
    };
    let conn = db.get().ok()?;
    (!crate::auth::access::photo_path_in_private_album(&conn, &path)).then_some(name)
}

/// 一次扫描的收尾信息，即 `scan:completed` 的载荷。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanOutcome {
    pub folder: String,
    pub total_new: u64,
    pub total_updated: u64,
    /// 没能处理的目录或文件数：读不了的，以及还在写入、这次没读的。
    /// 大于 0 表示这次扫描不完整：没读到的目录之下的照片不会被标记为缺失。
    pub errors: u64,
    pub duration_ms: u64,
    /// 扫描被取消：`total_*` 只统计到取消为止。
    pub cancelled: bool,
}

// ─────────────────────────────────────────────────────────
//  扫描事件出口
// ─────────────────────────────────────────────────────────

/// 扫描核心对外的事件出口。
///
/// 生产环境由 [`TauriScanSink`] 转发为 Tauri 事件；基准与集成测试提供内存实现，
/// 这样 `run_scan` 与 watcher 事件循环可以在没有 Tauri 运行时的情况下被执行和度量。
pub trait ScanSink: Send + Sync {
    fn progress(&self, progress: &ScanProgress);
    fn walk_error(&self, path: &str, error: &str);
    fn completed(&self, outcome: &ScanOutcome, revision: u64);
    fn library_changed(&self, change: &LibraryChange, revision: u64);
}

/// `scan:completed` 的载荷。
pub fn completed_payload(outcome: &ScanOutcome, revision: u64) -> serde_json::Value {
    serde_json::json!({
        "folder":       outcome.folder,
        "totalNew":     outcome.total_new,
        "totalUpdated": outcome.total_updated,
        "errors":       outcome.errors,
        "durationMs":   outcome.duration_ms,
        "cancelled":    outcome.cancelled,
        "revision":     revision,
    })
}

/// `library:changed` 的载荷。`*Count` 是真实数量；对应的数组可能只带了一部分路径。
pub fn library_change_payload(change: &LibraryChange, revision: u64) -> serde_json::Value {
    let mut payload = serde_json::json!({
        "added":        change.added,
        "modified":     change.modified,
        "removed":      change.removed,
        "addedCount":   change.added_total,
        "modifiedCount": change.modified_total,
        "removedCount": change.removed_total,
        "revision":     revision,
    });
    if change.has_hidden() {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("refresh".into(), serde_json::Value::Bool(true));
        }
    }
    payload
}

/// 把扫描事件转发为 Tauri 事件。
pub struct TauriScanSink(pub AppHandle);

impl ScanSink for TauriScanSink {
    fn progress(&self, progress: &ScanProgress) {
        let _ = self.0.emit("scan:progress", progress);
    }

    fn walk_error(&self, path: &str, error: &str) {
        let _ = self.0.emit(
            "scan:error",
            serde_json::json!({
                "path": path,
                "error": error,
            }),
        );
    }

    fn completed(&self, outcome: &ScanOutcome, revision: u64) {
        let _ = self
            .0
            .emit("scan:completed", completed_payload(outcome, revision));
    }

    fn library_changed(&self, change: &LibraryChange, revision: u64) {
        let _ = self
            .0
            .emit("library:changed", library_change_payload(change, revision));
    }
}

// ─────────────────────────────────────────────────────────
//  import_scan
// ─────────────────────────────────────────────────────────

/// 弹出原生目录选择框，返回用户选中的目录（取消时返回 null）。
///
/// S-02：选择动作在 Rust 侧完成，前端拿不到「随便传个路径」的能力。
/// 选中后立即规范化并签发一次性授权凭证，`import_scan` 必须携带它。
#[tauri::command]
pub async fn import_pick_folder(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<PickFolderResult>, AppError> {
    use tauri_plugin_dialog::DialogExt;

    let picked = app.dialog().file().blocking_pick_folder();
    let Some(picked) = picked else {
        // 用户取消：不建记录、不签发凭证。
        return Ok(None);
    };
    let path = picked
        .into_path()
        .map_err(|e| AppError::InvalidArgument(format!("Invalid folder selection: {e}")))?;
    let canonical = crate::folder_grant::canonicalize_folder(&path)?;
    let grant = state.folder_grants.issue(&canonical);
    Ok(Some(PickFolderResult {
        path: canonical.to_string_lossy().to_string(),
        grant,
    }))
}

/// `import_pick_folder` 的返回值：规范化路径 + 一次性授权凭证。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickFolderResult {
    pub path: String,
    pub grant: String,
}

/// Scan a folder recursively, indexing new and updated photos into the library.
///
/// Registers `path` in `watched_folders` if not already present, then spawns a
/// background scan thread. Returns an initial `ScanProgress` immediately; the
/// actual scan emits `scan:started`, `scan:progress`, `scan:completed`, and
/// `library:changed` events asynchronously.
///
/// S-02：**新**路径必须携带 `import_pick_folder` 签发的一次性 `grant`；
/// 已经在 `watched_folders` 里的路径允许免凭证重扫（增量扫描）。
///
/// Errors: `SCAN_IN_PROGRESS` if another scan is active; `INVALID_PARAMS` if
/// `path` does not exist, is not a directory, or lacks a valid grant.
#[tauri::command]
pub async fn import_scan(
    path: String,
    grant: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<ScanProgress, AppError> {
    // S-02：先取出已监听的路径；无论是否已监听都重新规范化目录，并复核
    // 已监听路径是否仍解析到原目录 / 新路径的一次性凭证是否匹配。
    let watched: Vec<String> = {
        let conn = state.conn()?;
        let mut stmt = conn.prepare("SELECT path FROM watched_folders")?;
        let paths = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        paths
    };
    let (folder, path) = crate::folder_grant::authorize_import_folder(
        &state.folder_grants,
        &PathBuf::from(&path),
        grant.as_deref(),
        &watched,
    )?;

    // D-02：检查与置位必须在同一临界区完成。原实现先检查、放锁、写库、
    // 再重新加锁置位，两个并发请求都能通过检查并各自启动一个后台扫描。
    // ScanGuard 持有占用权，析构时自动复位，异常退出也不会卡住扫描状态。
    // 同一个临界区里登记本次扫描的取消句柄。
    let task_id = Uuid::new_v4().to_string();
    let control = ScanControl::new(path.clone()).with_task_id(task_id.clone());
    let scan_guard =
        ScanGuard::try_acquire(&state.scan_status, &state.scan_control, control.clone())
            .ok_or(AppError::ScanInProgress)?;

    {
        let conn = state.conn()?;
        conn.execute(
            "INSERT OR IGNORE INTO watched_folders (path) VALUES (?1)",
            rusqlite::params![path],
        )?;
    }

    // F-03：向 watcher 动态注册新文件夹
    state.register_watch(&folder);

    // S-01：不再为图库根目录做 asset 协议授权——照片走 la-photo:// 的
    // 资源能力 URL，与文件系统路径无关。

    let _ = app.emit(
        "scan:started",
        serde_json::json!({
            "folder": path,
            "taskId": task_id,
        }),
    );

    let initial_progress = ScanProgress {
        task_id: task_id.clone(),
        folder: path.clone(),
        phase: ScanPhase::Discovering,
        discovered: 0,
        indexed: 0,
        thumbnails_done: 0,
        errors: 0,
        current_file: None,
        speed_per_sec: 0.0,
        eta_seconds: None,
        percent: 0.0,
    };

    let db = state.db.clone();
    // 扫描完成后统一补排缩略图：扫描本身只索引 DB，不会为屏幕外的照片
    // 触发 thumbnail_get_path，因此必须在扫描结束后主动入队，否则新增照片
    // 要等到用户滚动到它时才开始生成缩略图。
    let pipeline = state.pipeline.lock().unwrap().clone();
    let scan_status = Arc::clone(&state.scan_status);
    let revision = Arc::clone(&state.revision);
    let ocr = Arc::clone(&state.ocr);
    let sink = TauriScanSink(app.clone());
    let path_clone = path.clone();

    // Bugfix-C：run_scan 是纯同步函数（BatchIterator 非 Send，不能跨 .await）
    // 通过 spawn_blocking 在独立线程池执行，不阻塞 tokio 工作线程
    tokio::task::spawn_blocking(move || {
        // 占用权随任务一起移动：扫描线程存活期间 is_scanning 恒为 true，
        // 任务结束（正常 / 出错 / panic）时由 Drop 复位。
        let _scan_guard = scan_guard;
        run_scan(
            db.clone(),
            scan_status,
            revision,
            ocr,
            &sink,
            path_clone,
            control,
        );
        if let Some(pipeline) = pipeline {
            pipeline.start_backfill(&db);
        }
    });

    Ok(initial_progress)
}

/// 请求取消正在进行的扫描。
///
/// 取消是协作式的：扫描线程在当前批次（最多 200 个文件）处理完之后停下，
/// 随后照常发出 `scan:completed`（`cancelled = true`）和已入库部分的
/// `library:changed`。已经入库的照片保留；没读到的部分不会被当成“已消失”。
/// 返回是否确有扫描被取消。
#[tauri::command]
pub async fn import_scan_cancel(state: State<'_, AppState>) -> Result<bool, AppError> {
    let cancelled = state.cancel_scan(None);
    if cancelled {
        tracing::info!("[Scan] Cancellation requested");
    }
    Ok(cancelled)
}

// ─────────────────────────────────────────────────────────
//  run_scan — 同步扫描核心（在 spawn_blocking 线程中运行）
// ─────────────────────────────────────────────────────────

/// 一次扫描里最多记下多少个读不了的位置，供缺失检测跳过它们下面的行。
const MAX_TRACKED_UNREADABLE: usize = 1000;

/// 扫描时一个没能读取的文件，以及原因。
enum Skipped {
    /// 还在写，或者有人开着它写。
    Unstable,
    /// 读之前或者读的过程中消失了。
    Vanished,
    /// 读不了。
    Failed(String),
}

impl Skipped {
    fn message(&self) -> String {
        match self {
            Skipped::Unstable => "still being written; it will be indexed on the next scan".into(),
            Skipped::Vanished => "gone before it could be read".into(),
            Skipped::Failed(error) => format!("cannot be read: {error}"),
        }
    }
}

/// 读取一批文件。这一批先一起等稳定（一次采样、一起等），再在读取预算内并行
/// 打开、读取；每个文件的固定步骤见 `scanner::sync::read_stable`。
///
/// 等待发生在调用线程上，不占读取线程。`budget` 限制线程数与同时读取的文件数：
/// 拿不到槽位的文件等着轮到自己，不会因此漏掉。`read` 从这个文件唯一的那一个
/// 句柄里读（见 [`Source`]），`build` 用读到的内容和读之前的采样构造要写进库的
/// 东西；两个都返回 [`Err`] 表示读不了。没能读取的文件连同原因追加到 `skipped`，
/// 不进入结果。
fn read_all<R, T>(
    budget: &ReadBudget,
    entries: &[FileEntry],
    skipped: &mut Vec<(String, Skipped)>,
    read: impl Fn(&FileEntry, &mut Source) -> crate::error::Result<R> + Sync,
    build: impl Fn(&FileEntry, R, Stamp) -> crate::error::Result<T> + Sync,
) -> Vec<T>
where
    R: Send,
    T: Send,
{
    let paths: Vec<PathBuf> = entries.iter().map(|entry| entry.path.clone()).collect();
    let settled = settle::wait_stable(&paths, settle::SETTLE_INTERVAL, settle::SETTLE_MAX_WAIT);

    let outcomes = budget.map_ref(entries, |entry| {
        let outcome = {
            // 槽位罩住打开、读取、关闭与读完后的复查。
            let _slot = budget.read_slot();
            sync::read_opened(
                &entry.path,
                sync::open_settled(&entry.path, &settled),
                |source| read(entry, source),
            )
        };
        match outcome {
            Stable::Read(value, stamp) => {
                build(entry, value, stamp).map_err(|e| Skipped::Failed(e.to_string()))
            }
            Stable::Unstable => Err(Skipped::Unstable),
            Stable::Vanished => Err(Skipped::Vanished),
            Stable::Failed(error) => Err(Skipped::Failed(error)),
        }
    });
    let mut built = Vec::with_capacity(outcomes.len());
    for (entry, outcome) in entries.iter().zip(outcomes) {
        match outcome {
            Ok(value) => built.push(value),
            Err(why) => skipped.push((entry.path.to_string_lossy().into_owned(), why)),
        }
    }
    built
}

/// 同步扫描核心。事件通过 `sink` 发出，不依赖 Tauri 运行时，可直接在基准与
/// 集成测试中调用。
///
/// `control` 是本次扫描的取消句柄（也带着对外报告进度用的任务 id）：每个批次
/// 之间检查一次。取消后不再读新的批次，也不做缺失检测——没看完整个目录，
/// 不能判定任何文件消失。
pub fn run_scan(
    db: DbPool,
    scan_status: Arc<std::sync::Mutex<ScanStatus>>,
    revision: Arc<AtomicU64>,
    ocr: Arc<crate::ocr::scheduler::OcrRuntime>,
    sink: &dyn ScanSink,
    path: String,
    control: ScanControl,
) {
    run_scan_with(
        db,
        scan_status,
        revision,
        ocr,
        sink,
        path,
        control,
        ReadBudget::shared(),
    );
}

/// [`run_scan`]，读取并发由调用方给。生产环境与 watcher 的对账共用一份预算
/// （[`ReadBudget::shared`]）；基准用它对比不同的线程数与读取并发。
// 参数与 `run_scan` 一一对应，只多一个预算。
#[allow(clippy::too_many_arguments)]
pub fn run_scan_with(
    db: DbPool,
    scan_status: Arc<std::sync::Mutex<ScanStatus>>,
    revision: Arc<AtomicU64>,
    ocr: Arc<crate::ocr::scheduler::OcrRuntime>,
    sink: &dyn ScanSink,
    path: String,
    control: ScanControl,
    budget: &ReadBudget,
) {
    let start = Instant::now();
    let folder = PathBuf::from(&path);
    let walker = FileWalker::default();
    let mut total_new: u64 = 0;
    let mut total_updated: u64 = 0;
    let mut total_errors: u64 = 0;
    let mut total_indexed: u64 = 0;
    let mut total_discovered: u64 = 0;
    let mut last_emit = start; // 初始化为 start，首批 force_emit 判断用
                               // 读不了的位置：报告给前端，并且不在它们之下判定“文件已消失”。
                               // 只记下前一批；多到记不下时缺失检测整体跳过。
    let mut unreadable: Vec<PathBuf> = Vec::new();
    let mut unreadable_count: u64 = 0;
    // 还在写入或者读不了、这次没有入库的文件数。
    let mut skipped_count: u64 = 0;

    // 本扫描造成的图库变化：明细有上限，数量完整（见 LibraryChange）。
    let mut change = LibraryChange::default();

    // 流式遍历：不再为了精确总数先完整遍历一次目录树。
    // 进度显示「已发现 / 已索引」，扫描结束后再报告最终总数。
    tracing::info!("[Scan] {path}: streaming discovery started");

    // walker.walk() 返回同步迭代器，整个循环无 .await，无 Send 问题
    let mut cancelled = false;
    for batch_result in walker.walk(std::slice::from_ref(&folder)) {
        // 协作式取消：每个批次之间检查一次，当前批次（最多 200 个文件）处理完才停。
        if control.is_cancelled() {
            cancelled = true;
            tracing::info!("[Scan] {path}: cancelled after {total_indexed} file(s)");
            break;
        }
        let entries = match batch_result {
            Ok(e) => e,
            Err(e) => {
                // 读不了的目录或文件。它之下的照片这次没被看到，不能当成已消失：
                // 记下这个位置，缺失检测时跳过它下面的行。
                let failed = e.path.clone().unwrap_or_else(|| folder.clone());
                tracing::warn!("[Scan] Cannot read {}: {e}", failed.display());
                unreadable_count += 1;
                if unreadable.len() < MAX_TRACKED_UNREADABLE {
                    unreadable.push(failed.clone());
                }
                sink.walk_error(&failed.to_string_lossy(), &e.message);
                total_errors += 1;
                continue;
            }
        };

        let batch_len = entries.len() as u64;
        total_discovered += batch_len;

        let diff = {
            let conn = match db.get() {
                Ok(c) => c,
                Err(e) => {
                    tracing::error!("[Scan] DB pool during diff: {e}");
                    total_errors += batch_len;
                    continue;
                }
            };
            match differ::diff_batch(&conn, &entries) {
                Ok(d) => d,
                Err(e) => {
                    tracing::error!("[Scan] Diff error: {e}");
                    total_errors += batch_len;
                    continue;
                }
            }
        };

        // 之前被标记为缺失的行这次重新出现：它们在图库里本来不可见，恢复后要
        // 作为“新增”通知前端，哪怕内容没变。
        let reappeared_rows: HashSet<String> = diff.reappeared.into_iter().collect();
        let to_add = diff.to_add;
        let to_update = diff.to_update;

        // ── 新文件：等稳定，并行提取 EXIF + 哈希，批量 INSERT ──
        //
        // 行的字段由 scanner::sync::photo_record 构造，与 watcher 的同步走同一个定义。
        // 读之前先等文件稳定、读完复查（固定步骤见 scanner::sync::read_stable）：写到一半的文件
        // 这次不入库，读不出来的也不入库——空哈希的行生成不了缩略图，只会让前端
        // 一直等。两种都记下来，这一批结束后报告，留给之后的提示或者下一次扫描。
        // 绝不能伪造哈希：那会生成永远无法命中、也无法清理的缩略图键。
        let mut skipped: Vec<(String, Skipped)> = Vec::new();
        let new_photos: Vec<NewPhoto> = read_all(
            budget,
            &to_add,
            &mut skipped,
            |_, source| sync::inspect(source),
            |entry, (exif, hash), stamp| {
                Ok(photo_record(
                    &entry.path,
                    stamp.len,
                    stamp_modified(stamp),
                    &exif,
                    hash,
                    path.clone(),
                ))
            },
        );

        if !new_photos.is_empty() {
            let inserted = match db.get() {
                Err(e) => {
                    tracing::error!("[Scan] DB pool during insert: {e}");
                    total_errors += new_photos.len() as u64;
                    0u64
                }
                Ok(conn) => match photo_db::insert_batch(&conn, &new_photos) {
                    Ok(n) => n as u64,
                    Err(e) => {
                        tracing::error!("[Scan] Insert batch error: {e}");
                        total_errors += new_photos.len() as u64;
                        0
                    }
                },
            };
            total_new += inserted;
            total_indexed += inserted;
            for p in &new_photos {
                change.push_added(p.file_path.clone());
            }
        }

        // ── 已有文件：先确认内容是否真的变化，再决定是否重新提取元数据 ──
        //
        // hash-on-uncertainty：size / mtime 只是「可能变了」的信号。被 touch
        // 过的文件、或同步工具改写了 mtime 的文件，字节往往完全相同；此时
        // 重新解析 EXIF / 尺寸并写回毫无意义。这里一次查询取回旧哈希，只有
        // 哈希不同才进入元数据更新；哈希相同则只刷新 stat 列，不下发
        // modified 事件，也不重建缩略图。
        let update_paths: Vec<String> = to_update
            .iter()
            .map(|entry| entry.path.to_string_lossy().to_string())
            .collect();
        let existing_hashes = match db.get() {
            Ok(conn) => photo_db::load_file_hashes(&conn, &update_paths).unwrap_or_else(|e| {
                tracing::warn!("[Scan] Load existing hashes failed: {e}");
                Default::default()
            }),
            Err(e) => {
                tracing::error!("[Scan] DB pool during hash lookup: {e}");
                Default::default()
            }
        };

        enum Update {
            // 哈希与库里相同：只刷新 stat 列。
            Unchanged(String),
            // 内容变了，或者这一行此前没有哈希：连同新的元数据（装箱，见下）。
            Changed((Box<ExifData>, String)),
        }

        enum UpdatedFile {
            // NewPhoto 带有完整的 EXIF 字符串字段；装箱避免整个枚举维持最大变体尺寸。
            Metadata(Box<NewPhoto>),
            StatOnly {
                path: String,
                file_size: i64,
                modified_at: String,
                reappeared: bool,
            },
        }

        // F-06：to_update 在读取预算内并行哈希，单次 pool.get() 批量 UPDATE。
        // 闭包里的 `path` 是单个文件的路径；归属的监听根是外层的扫描根。
        let scan_root = path.clone();
        let outcomes: Vec<UpdatedFile> = read_all(
            budget,
            &to_update,
            &mut skipped,
            // 先只算哈希：内容没变就不必重新解析 EXIF。变了才从同一个句柄再读一次，
            // 哈希与元数据因此一定来自同一份内容。
            |entry, source| {
                let hash = source.hash()?;
                let text = entry.path.to_string_lossy().into_owned();
                if existing_hashes
                    .get(&text)
                    .is_some_and(|stored| *stored == hash)
                {
                    return Ok(Update::Unchanged(text));
                }
                Ok(Update::Changed((Box::new(source.exif()?), hash)))
            },
            |entry, update, stamp| {
                let reappeared = reappeared_rows.contains(entry.path.to_string_lossy().as_ref());
                match update {
                    Update::Unchanged(text) => Ok(UpdatedFile::StatOnly {
                        path: text,
                        file_size: stamp.len as i64,
                        modified_at: stamp_time(stamp.modified),
                        reappeared,
                    }),
                    // 内容变了，或者这一行此前没有哈希（旧版本扫描时读不了的文件留下的）：补全。
                    Update::Changed((exif, hash)) => {
                        Ok(UpdatedFile::Metadata(Box::new(photo_record(
                            &entry.path,
                            stamp.len,
                            stamp_modified(stamp),
                            &exif,
                            hash,
                            scan_root.clone(),
                        ))))
                    }
                }
            },
        );

        let mut updated_photos: Vec<NewPhoto> = Vec::new();
        let mut stat_only: Vec<(String, i64, String)> = Vec::new();
        let mut reactivated: Vec<String> = Vec::new();
        for outcome in outcomes {
            match outcome {
                UpdatedFile::Metadata(photo) => updated_photos.push(*photo),
                UpdatedFile::StatOnly {
                    path,
                    file_size,
                    modified_at,
                    reappeared,
                } => {
                    if reappeared {
                        reactivated.push(path.clone());
                    }
                    stat_only.push((path, file_size, modified_at));
                }
            }
        }

        // 内容未变的文件只刷新 size / mtime，不计入 modified，避免前端重建。
        if !stat_only.is_empty() {
            match db.get() {
                Ok(conn) => match photo_db::refresh_file_stats(&conn, &stat_only) {
                    Ok(n) => {
                        tracing::debug!("[Scan] Refreshed stats for {n} unchanged files");
                        // 之前缺失的行恢复可见：内容没变，也要告诉前端它回来了。
                        for path in &reactivated {
                            push_change(&mut change, &conn, path, ChangeKind::Added);
                        }
                    }
                    Err(e) => tracing::warn!("[Scan] refresh_file_stats error: {e}"),
                },
                Err(e) => tracing::error!("[Scan] DB pool during stat refresh: {e}"),
            }
        }

        if !updated_photos.is_empty() {
            let conn = match db.get() {
                Ok(c) => c,
                Err(e) => {
                    tracing::error!("[Scan] DB pool during update: {e}");
                    total_errors += updated_photos.len() as u64;
                    continue;
                }
            };
            match photo_db::update_metadata_batch(&conn, &updated_photos) {
                Ok(n) => {
                    total_updated += n as u64;
                    total_indexed += n as u64;
                    for p in &updated_photos {
                        // 缺失的行随这次更新恢复可见：对前端是“新增”，不是“修改”。
                        let kind = if reappeared_rows.contains(&p.file_path) {
                            ChangeKind::Added
                        } else {
                            ChangeKind::Modified
                        };
                        push_change(&mut change, &conn, &p.file_path, kind);
                    }
                }
                Err(e) => tracing::error!("[Scan] update_metadata_batch error: {e}"),
            }
        }

        // 这一批里没能读取的文件：报告出来，算作这次扫描不完整。它们的 stat 列
        // 不刷新，下一次扫描会再来读。
        for (text, why) in &skipped {
            tracing::warn!("[Scan] {text}: {}", why.message());
            sink.walk_error(&public_error_path(&db, text), &why.message());
        }
        total_errors += skipped.len() as u64;
        skipped_count += skipped.len() as u64;

        // OCR：仅为新增 / 内容变化的照片入队（启用时）。按批入队，不必在内存里
        // 攒下整个扫描的路径；每批入队是幂等的，语义与扫描结束时一次入队相同。
        if ocr.is_enabled() && !(new_photos.is_empty() && updated_photos.is_empty()) {
            let paths: Vec<String> = new_photos
                .iter()
                .chain(updated_photos.iter())
                .map(|p| p.file_path.clone())
                .collect();
            match db.get() {
                Ok(conn) => {
                    if let Err(e) = crate::ocr::queue::enqueue_paths(&conn, &paths) {
                        tracing::warn!("[Scan] OCR enqueue failed: {e}");
                    }
                }
                Err(e) => tracing::error!("[Scan] DB pool during OCR enqueue: {e}"),
            }
        }

        // ── 进度 emit（每批次至少一次，300ms 节流防高频刷新）──
        //
        // Bugfix-B v2：
        //   原实现仅在 `now.duration_since(last_emit) >= 300ms` 时才 emit，
        //   当所有文件都已索引时每批处理 < 10ms，整个扫描 < 300ms 完成，
        //   导致 0 个进度事件发出，前端进度条跳过中间态直接到"完成"。
        //
        //   新策略：每批次结束时，若距上次 emit 已超过 300ms 则正常发送；
        //   若不足 300ms 但 last_emit == start（首批）则强制发送一次，
        //   确保快速扫描（< 300ms）至少有一条进度事件到达前端。
        let now = Instant::now();
        let elapsed = start.elapsed().as_secs_f64().max(0.001);
        let speed = total_indexed as f64 / elapsed;
        let since_last = now.duration_since(last_emit).as_millis();
        // 首批（last_emit == start）或距上次 >= 300ms 时发送
        let force_emit = since_last >= 300 || last_emit == start;

        // current_file 优先从新增批次取，其次从更新批次取，最后从 entries 取；
        // 私密照片的文件名不进入进度事件。
        let current_file = public_current_file(&db, &new_photos, &updated_photos, &entries);

        // 尚未遍历完，剩余量只能按「已发现但尚未索引」估算；不为此二次遍历。
        let remaining = total_discovered.saturating_sub(total_indexed);
        let eta = if speed > 0.0 {
            Some(remaining as f64 / speed)
        } else {
            None
        };
        let percent = if total_discovered > 0 {
            (total_indexed as f64 / total_discovered as f64 * 100.0).min(99.0)
        } else {
            0.0
        };

        if force_emit {
            last_emit = now;
            let progress = ScanProgress {
                task_id: control.task_id().to_string(),
                folder: path.clone(),
                phase: ScanPhase::Indexing,
                discovered: total_discovered,
                indexed: total_indexed,
                thumbnails_done: 0,
                errors: total_errors,
                current_file,
                speed_per_sec: (speed * 10.0).round() / 10.0,
                eta_seconds: eta,
                percent,
            };
            {
                let mut status = scan_status.lock().unwrap();
                status.done = total_indexed;
                status.new_photos = total_new;
            }
            sink.progress(&progress);
        }
    }

    // ── 缺失文件检测 ──
    //
    // 分页进行：读一页行、释放连接、到磁盘上核对，再把确实消失的那一页一次
    // 标记掉。内存里同时只有一页，也不在持有数据库连接的时候做 stat。
    //
    // 扫描不完整时，没读到的位置之下的行不参与判定（见 gone_from_disk）。读不了的
    // 位置多到没有全部记下来时，无法知道哪些行该跳过，整体不做缺失判定。
    // 被取消的扫描没有看完整个目录：同样不判定任何文件消失。
    if cancelled {
        tracing::info!("[Scan] {path}: cancelled; skipping missing detection");
    } else if unreadable_count as usize > MAX_TRACKED_UNREADABLE {
        tracing::error!(
            "[Scan] {path}: {unreadable_count} unreadable paths; skipping missing detection"
        );
    } else {
        let mut scan = differ::MissingScan::new(&folder);
        loop {
            let page = match db.get() {
                Err(e) => {
                    tracing::error!("[Scan] DB pool during missing detection: {e}");
                    break;
                }
                Ok(conn) => match scan.page(&conn) {
                    Err(e) => {
                        tracing::error!("[Scan] Missing detection query failed: {e}");
                        break;
                    }
                    Ok(page) => page,
                },
            };
            if page.is_empty() {
                break;
            }
            let gone = differ::gone_from_disk(page, &unreadable);
            if gone.is_empty() {
                continue;
            }
            let paths: Vec<String> = gone.into_iter().map(|(_, path)| path).collect();
            match db.get() {
                Err(e) => {
                    tracing::error!("[Scan] DB pool during missing marking: {e}");
                    break;
                }
                Ok(conn) => {
                    // 不能调用 soft_delete：那会写入 deleted_at，把“文件暂时
                    // 不可达”当成用户主动删除，30 天后回收站清理会永久删除
                    // 原文件。mark_missing_batch 保持 deleted_at = NULL，文件回来
                    // 后可被重新扫描复活，也不会进入回收站自动清理。
                    if let Err(e) = photo_db::mark_missing_batch(&conn, &paths) {
                        tracing::error!("[Scan] mark_missing_batch failed: {e}");
                        break;
                    }
                    for file_path in &paths {
                        push_change(&mut change, &conn, file_path, ChangeKind::Removed);
                    }
                }
            }
        }
    }
    if change.removed_total > 0 {
        tracing::info!(
            "[Scan] {path}: {} files missing from disk",
            change.removed_total
        );
    }

    // ── 更新 watched_folders 统计 ──
    // 取消的扫描不算一次完整的扫描，不记 last_scan_at。
    if !cancelled {
        if let Ok(conn) = db.get() {
            let photo_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM photos WHERE folder_path = ?1 AND is_deleted = 0",
                    rusqlite::params![path],
                    |row| row.get(0),
                )
                .unwrap_or(0);
            let _ = conn.execute(
                "UPDATE watched_folders \
                 SET last_scan_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), \
                     photo_count  = ?1 \
                 WHERE path = ?2",
                rusqlite::params![photo_count, path],
            );
        }
    }

    {
        // is_scanning 由 ScanGuard 在任务结束时统一复位，这里只写统计值，
        // 避免提前放开槽位让下一次扫描与本任务重叠。
        let mut status = scan_status.lock().unwrap();
        status.done = total_indexed;
        status.new_photos = total_new;
    }

    let duration_ms = start.elapsed().as_millis() as u64;
    tracing::info!(
        "[Scan] {path}: completed — new={total_new} updated={total_updated} \
         errors={total_errors} ({duration_ms}ms)"
    );

    let revision = if change.is_empty() {
        revision.load(Ordering::SeqCst)
    } else {
        let next = revision.fetch_add(1, Ordering::SeqCst) + 1;
        crate::state::store_revision(&db, next);
        next
    };

    let outcome = ScanOutcome {
        folder: path.clone(),
        total_new,
        total_updated,
        errors: unreadable_count + skipped_count,
        duration_ms,
        cancelled,
    };
    sink.completed(&outcome, revision);

    // 没有变化时不发 library:changed：前端对空事件本来也不做任何处理。
    if !change.is_empty() {
        sink.library_changed(&change, revision);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        library_change_payload, run_scan, LibraryChange, ScanOutcome, ScanProgress, ScanSink,
        ScanStatus, LIBRARY_EVENT_PATH_CAP,
    };
    use crate::db::schema;
    use crate::ocr::scheduler::OcrRuntime;
    use crate::state::{DbPool, ScanControl, ScanGuard};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex};

    /// 记录事件的内存出口。
    #[derive(Default)]
    struct RecordingSink {
        outcomes: Mutex<Vec<ScanOutcome>>,
        changes: Mutex<Vec<LibraryChange>>,
        walk_errors: Mutex<Vec<(String, String)>>,
        /// 设置之后，收到第一份进度就请求取消这个句柄。
        cancel_on_progress: Mutex<Option<ScanControl>>,
    }

    impl RecordingSink {
        fn last_change(&self) -> LibraryChange {
            self.changes
                .lock()
                .unwrap()
                .last()
                .cloned()
                .expect("a library:changed event")
        }
    }

    impl ScanSink for RecordingSink {
        fn progress(&self, _progress: &ScanProgress) {
            // 测试用：收到第一份进度就请求取消，模拟用户在扫描途中按下取消。
            if let Some(control) = self.cancel_on_progress.lock().unwrap().as_ref() {
                control.cancel();
            }
        }

        fn walk_error(&self, path: &str, error: &str) {
            self.walk_errors
                .lock()
                .unwrap()
                .push((path.to_string(), error.to_string()));
        }

        fn completed(&self, outcome: &ScanOutcome, _revision: u64) {
            self.outcomes.lock().unwrap().push(outcome.clone());
        }

        fn library_changed(&self, change: &LibraryChange, _revision: u64) {
            self.changes.lock().unwrap().push(change.clone());
        }
    }

    /// 一个临时图库。`library/` 是扫描根：根目录自己的名字不能以点开头。
    struct Harness {
        pool: DbPool,
        /// 数据库文件的所在目录；必须比连接池活得久，所以由这里持有。
        #[allow(dead_code)]
        dir: tempfile::TempDir,
        root: PathBuf,
        sink: Arc<RecordingSink>,
    }

    impl Harness {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let db_path = dir.path().join("library.db");
            let pool = r2d2::Pool::builder()
                .max_size(2)
                .build(r2d2_sqlite::SqliteConnectionManager::file(&db_path))
                .unwrap();
            schema::run_migrations(&pool.get().unwrap(), &db_path).unwrap();
            let root = dir.path().join("library");
            std::fs::create_dir(&root).unwrap();
            Self {
                pool,
                dir,
                root,
                sink: Arc::new(RecordingSink::default()),
            }
        }

        /// 写一个文件（相对路径用 `/` 分隔），返回它入库时使用的路径文本。
        /// 逐段拼接，得到的是原生分隔符——扫描器入库用的就是这种写法。
        fn write(&self, relative: &str, bytes: &[u8]) -> String {
            let path = relative
                .split('/')
                .filter(|part| !part.is_empty())
                .fold(self.root.clone(), |path, part| path.join(part));
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, bytes).unwrap();
            path.to_string_lossy().into_owned()
        }

        fn root_text(&self) -> String {
            self.root.to_string_lossy().into_owned()
        }

        fn scan(&self) -> ScanOutcome {
            self.scan_with(ScanControl::default())
        }

        fn scan_with(&self, control: ScanControl) -> ScanOutcome {
            run_scan(
                self.pool.clone(),
                Arc::new(Mutex::new(ScanStatus::default())),
                Arc::new(AtomicU64::new(0)),
                Arc::new(OcrRuntime::new(false)),
                self.sink.as_ref(),
                self.root_text(),
                control,
            );
            self.outcomes().pop().expect("scan:completed")
        }

        fn outcomes(&self) -> Vec<ScanOutcome> {
            self.sink.outcomes.lock().unwrap().clone()
        }

        /// 一行的 (是否可见, deleted_at)；没有这一行时为 None。
        fn row(&self, file_path: &str) -> Option<(bool, Option<String>)> {
            self.pool
                .get()
                .unwrap()
                .query_row(
                    "SELECT is_deleted, deleted_at FROM photos WHERE file_path = ?1",
                    [file_path],
                    |row| Ok((row.get::<_, i64>(0)? == 0, row.get(1)?)),
                )
                .ok()
        }

        /// 一行归属的监听根（folder_path）。
        fn row_folder(&self, file_path: &str) -> String {
            self.pool
                .get()
                .unwrap()
                .query_row(
                    "SELECT folder_path FROM photos WHERE file_path = ?1",
                    [file_path],
                    |row| row.get(0),
                )
                .unwrap()
        }

        /// 一行的哈希；没有这一行时为 None。
        fn hash_of(&self, file_path: &str) -> Option<String> {
            self.pool
                .get()
                .unwrap()
                .query_row(
                    "SELECT file_hash FROM photos WHERE file_path = ?1",
                    [file_path],
                    |row| row.get(0),
                )
                .ok()
        }
    }

    #[test]
    fn change_keeps_a_bounded_detail_and_exact_counts() {
        let mut change = LibraryChange::default();
        for i in 0..(LIBRARY_EVENT_PATH_CAP as u64 + 500) {
            change.push_added(format!("/photos/added-{i}.jpg"));
        }
        change.push_removed("/photos/gone.jpg".into());

        // 明细总数不超过上限，三类数量都是真实值。
        assert_eq!(change.added.len(), LIBRARY_EVENT_PATH_CAP);
        assert!(change.added_total > LIBRARY_EVENT_PATH_CAP as u64);
        assert_eq!(change.added_total, LIBRARY_EVENT_PATH_CAP as u64 + 500);
        assert_eq!(change.removed_total, 1);
        assert!(change.removed.is_empty());
        assert!(!change.is_complete());
        assert!(!change.is_empty());

        let payload = library_change_payload(&change, 7);
        assert_eq!(payload["addedCount"], change.added_total);
        assert_eq!(payload["removedCount"], 1);
        assert_eq!(payload["revision"], 7);
        let detail: Vec<String> = serde_json::from_value(payload["added"].clone()).unwrap();
        assert_eq!(detail.len(), LIBRARY_EVENT_PATH_CAP);
    }

    #[test]
    fn small_change_carries_every_path() {
        let mut change = LibraryChange::default();
        change.push_added("/photos/a.jpg".into());
        change.push_modified("/photos/b.jpg".into());

        assert!(change.is_complete());
        assert_eq!(change.total(), 2);
        let payload = library_change_payload(&change, 1);
        assert_eq!(payload["modified"][0], "/photos/b.jpg");
        assert_eq!(payload["modifiedCount"], 1);
        assert!(LibraryChange::default().is_empty());
    }

    #[test]
    fn private_photos_are_reported_without_their_paths() {
        let h = Harness::new();
        let secret = h.write("secret.jpg", b"first");
        let public = h.write("public.jpg", b"first");
        h.scan();
        let id: String = h
            .pool
            .get()
            .unwrap()
            .query_row(
                "SELECT id FROM photos WHERE file_path = ?1",
                [&secret],
                |row| row.get(0),
            )
            .unwrap();
        {
            let conn = h.pool.get().unwrap();
            conn.execute(
                "INSERT INTO albums (id, name, is_private) VALUES ('a1', 'Private', 1)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO album_photos (album_id, photo_id) VALUES ('a1', ?1)",
                [&id],
            )
            .unwrap();
        }

        h.write("secret.jpg", b"second, longer");
        h.write("public.jpg", b"second, longer");
        h.scan();

        let change = h.sink.last_change();
        assert_eq!(change.modified, vec![public.clone()]);
        assert_eq!(change.modified_total, 1);
        assert_eq!(change.hidden_total, 1);
        assert_eq!(change.total(), 1);
        assert!(!change.is_empty());
        let payload = library_change_payload(&change, 9);
        assert_eq!(payload["refresh"], true);
        assert!(!payload.to_string().contains("secret.jpg"));
    }

    #[test]
    fn rescan_marks_only_files_that_are_gone_and_reports_them() {
        let h = Harness::new();
        let a = h.write("a.jpg", b"a");
        let b = h.write("b.jpg", b"b");
        let nested = h.write("sub/c.jpg", b"c");

        let first = h.scan();
        assert_eq!(
            (first.total_new, first.total_updated, first.errors),
            (3, 0, 0)
        );
        assert_eq!(h.sink.last_change().added_total, 3);

        std::fs::remove_file(&b).unwrap();
        let second = h.scan();

        assert_eq!(
            (second.total_new, second.total_updated, second.errors),
            (0, 0, 0)
        );
        let change = h.sink.last_change();
        assert_eq!(change.removed, std::slice::from_ref(&b));
        assert!(change.added.is_empty() && change.modified.is_empty());
        // 缺失而不是进回收站：deleted_at 必须为空。其它行不受影响，
        // 嵌套子目录里的也算在这次扫描之内。
        assert_eq!(h.row(&b), Some((false, None)));
        assert_eq!(h.row(&a), Some((true, None)));
        assert_eq!(h.row(&nested), Some((true, None)));
    }

    #[test]
    fn missing_file_that_comes_back_is_reported_as_added() {
        let h = Harness::new();
        let a = h.write("a.jpg", b"same bytes");
        h.scan();
        std::fs::remove_file(&a).unwrap();
        h.scan();
        assert_eq!(h.row(&a), Some((false, None)));

        // 内容不变地回来：只刷新 stat，但对前端是这张照片重新出现。
        h.write("a.jpg", b"same bytes");
        h.scan();
        assert_eq!(h.row(&a), Some((true, None)));
        let change = h.sink.last_change();
        assert_eq!(change.added, std::slice::from_ref(&a));
        assert!(change.modified.is_empty());

        // 内容也变了：更新元数据并恢复可见，同样报告为新增。
        std::fs::remove_file(&a).unwrap();
        h.scan();
        h.write("a.jpg", b"different bytes");
        h.scan();
        assert_eq!(h.row(&a), Some((true, None)));
        assert_eq!(h.sink.last_change().added, [a]);
    }

    #[test]
    fn scan_of_an_unreachable_root_reports_it_and_keeps_every_row() {
        let h = Harness::new();
        let a = h.write("a.jpg", b"a");
        let nested = h.write("sub/b.jpg", b"b");
        h.scan();

        // 扫描根本身读不到（卷离线、根目录权限）：相当于什么都没看到。
        std::fs::remove_dir_all(&h.root).unwrap();
        let outcome = h.scan();

        assert_eq!(outcome.errors, 1);
        let errors = h.sink.walk_errors.lock().unwrap().clone();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].0, h.root_text());
        // 两行都保持可见；这次扫描没有产生任何图库变化事件。
        assert_eq!(h.row(&a), Some((true, None)));
        assert_eq!(h.row(&nested), Some((true, None)));
        assert_eq!(h.sink.changes.lock().unwrap().len(), 1);
        assert_eq!(h.outcomes().len(), 2);
    }

    #[test]
    fn rows_always_belong_to_the_scan_root() {
        let h = Harness::new();
        let a = h.write("sub/a.jpg", b"first");

        let first = h.scan();
        assert_eq!(first.total_new, 1);
        assert_eq!(h.row_folder(&a), h.root_text());

        // 内容变化后更新元数据：归属仍是扫描根，不是文件自己的路径。
        std::fs::write(&a, b"second, longer").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&a)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let second = h.scan();
        assert_eq!(second.total_updated, 1);
        assert_eq!(h.row_folder(&a), h.root_text());
        assert_eq!(h.sink.last_change().modified, std::slice::from_ref(&a));
    }

    #[test]
    fn a_cancelled_scan_indexes_only_what_it_saw_and_judges_nothing_missing() {
        let h = Harness::new();
        // 一个已经入库、但在这次扫描开始前就已经不在磁盘上的文件：取消的扫描
        // 没有看完整个目录，不能把它标成缺失。
        let gone = h.write("gone.jpg", b"g");
        h.scan();
        std::fs::remove_file(&gone).unwrap();

        // 超过一个批次（200 个）才会跨批次：第一批处理完发出进度，这时请求取消。
        let paths: Vec<String> = (0..205)
            .map(|i| h.write(&format!("img-{i:04}.jpg"), b"x"))
            .collect();
        let control = ScanControl::new(h.root_text());
        *h.sink.cancel_on_progress.lock().unwrap() = Some(control.clone());
        let outcome = h.scan_with(control);

        assert!(outcome.cancelled);
        // 第一批（200 个）入库；第二批没读。
        assert_eq!(outcome.total_new, 200);
        let indexed = paths
            .iter()
            .filter(|path| h.row(path) == Some((true, None)))
            .count();
        assert_eq!(indexed, 200);
        // 中断时读不到的 gone.jpg 保持可见。
        assert_eq!(h.row(&gone), Some((true, None)));
        // 已入库的部分仍然通知前端，而且只有新增、没有“缺失”。
        let change = h.sink.last_change();
        assert_eq!(change.added_total, 200);
        assert_eq!(change.removed_total, 0);
    }

    #[test]
    fn a_scan_cancelled_before_it_starts_reads_nothing() {
        let h = Harness::new();
        h.write("a.jpg", b"a");

        let control = ScanControl::new(h.root_text());
        control.cancel();
        let outcome = h.scan_with(control);

        assert!(outcome.cancelled);
        assert_eq!((outcome.total_new, outcome.errors), (0, 0));
        assert_eq!(h.sink.changes.lock().unwrap().len(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn a_file_being_written_is_left_for_a_later_scan() {
        let h = Harness::new();
        let text = h.write("a.jpg", b"");
        let mut writer = std::fs::OpenOptions::new().write(true).open(&text).unwrap();
        std::io::Write::write_all(&mut writer, b"first half").unwrap();
        std::io::Write::flush(&mut writer).unwrap();

        let outcome = h.scan();

        // 这次不入库、不发事件；报告出来，扫描因此不完整。
        assert_eq!((outcome.total_new, outcome.errors), (0, 1));
        assert_eq!(h.hash_of(&text), None);
        let errors = h.sink.walk_errors.lock().unwrap().clone();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].0, text);
        assert!(errors[0].1.contains("being written"), "{errors:?}");
        assert!(h.sink.changes.lock().unwrap().is_empty());

        // 写完之后再来一次：入库，哈希对应完整内容。
        std::io::Write::write_all(&mut writer, b" and the second half").unwrap();
        drop(writer);
        let outcome = h.scan();
        assert_eq!((outcome.total_new, outcome.errors), (1, 0));
        let path = std::path::Path::new(&text);
        assert_eq!(
            h.hash_of(&text),
            Some(crate::metadata::hasher::hash_file(path).unwrap())
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_file_nobody_can_read_is_not_indexed_with_an_empty_hash() {
        use std::os::windows::fs::OpenOptionsExt;
        let h = Harness::new();
        let text = h.write("a.jpg", b"content");
        // 被别的进程独占：读不了。
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&text)
            .unwrap();

        let outcome = h.scan();

        // 以前这样的文件会以空哈希入库：生成不了缩略图，前端一直等。
        assert_eq!((outcome.total_new, outcome.errors), (0, 1));
        assert_eq!(h.hash_of(&text), None);
        assert_eq!(h.sink.walk_errors.lock().unwrap().len(), 1);

        drop(holder);
        let outcome = h.scan();
        assert_eq!((outcome.total_new, outcome.errors), (1, 0));
        assert!(h.hash_of(&text).is_some_and(|hash| !hash.is_empty()));
    }

    #[test]
    fn a_row_without_a_hash_is_read_again_on_the_next_scan() {
        let h = Harness::new();
        let text = h.write("a.jpg", b"content");
        // 旧版本扫描时读不了的文件会留下空哈希的行：stat 与磁盘一致，内容却没读进来。
        let path = PathBuf::from(&text);
        let stamp = crate::scanner::settle::Stamp::of(&path).unwrap();
        crate::db::photo::insert_batch(
            &h.pool.get().unwrap(),
            std::slice::from_ref(&crate::scanner::sync::photo_record(
                &path,
                stamp.len,
                crate::scanner::sync::stamp_modified(stamp),
                &crate::metadata::exif::ExifData::default(),
                String::new(),
                h.root_text(),
            )),
        )
        .unwrap();
        assert_eq!(h.hash_of(&text), Some(String::new()));

        let outcome = h.scan();

        assert_eq!(
            (outcome.total_new, outcome.total_updated, outcome.errors),
            (0, 1, 0)
        );
        assert_eq!(
            h.hash_of(&text),
            Some(crate::metadata::hasher::hash_file(&path).unwrap())
        );
        assert_eq!(h.sink.last_change().modified, vec![text]);
    }

    #[test]
    fn cancelling_one_folder_leaves_another_alone() {
        let control = ScanControl::new("/photos/a");
        let slot = Arc::new(Mutex::new(None));
        let status = Arc::new(Mutex::new(ScanStatus::default()));

        // 没有扫描在进行：什么都不取消。
        assert!(!cancel_via(&slot, None));
        assert!(!cancel_via(&slot, Some("/photos/a")));

        let guard =
            ScanGuard::try_acquire(&status, &slot, control.clone()).expect("the scan slot is free");
        // 已有扫描在跑时槽位不能再被占用，句柄也不会被换掉。
        assert!(
            ScanGuard::try_acquire(&status, &slot, ScanControl::new("/photos/other")).is_none()
        );
        // 别的目录的扫描不受影响；本目录的扫描被取消。
        assert!(!cancel_via(&slot, Some("/photos/ab")));
        assert!(!control.is_cancelled());
        assert!(cancel_via(&slot, Some("/photos/a")));
        assert!(control.is_cancelled());

        // 占用权释放时撤下句柄、放开槽位。
        drop(guard);
        assert!(slot.lock().unwrap().is_none());
        assert!(ScanGuard::try_acquire(&status, &slot, ScanControl::new("/photos/b")).is_some());
    }

    /// 与 `AppState::cancel_scan` 相同的判定，作用在一个独立的槽位上。
    fn cancel_via(slot: &crate::state::ScanControlSlot, folder: Option<&str>) -> bool {
        let slot = slot.lock().unwrap();
        match slot.as_ref() {
            Some(control) if folder.is_none_or(|folder| control.folder() == folder) => {
                control.cancel();
                true
            }
            _ => false,
        }
    }
}

// ─────────────────────────────────────────────────────────
//  import_scan_status / folders_list / folders_remove
// ─────────────────────────────────────────────────────────

/// Return current scan status (whether a scan is in progress).
///
/// Returns `{ isScanning: bool, progress: null }`. Poll from the frontend if
/// real-time progress is not needed; prefer `scan:progress` events otherwise.
#[tauri::command]
pub async fn import_scan_status(state: State<'_, AppState>) -> Result<serde_json::Value, AppError> {
    let status = state.scan_status.lock().unwrap();
    Ok(serde_json::json!({
        "isScanning": status.is_scanning,
        "progress":   null,
    }))
}

/// List all watched folders ordered by `added_at` ascending.
///
/// Returns `[{ path, addedAt, lastScanAt, photoCount }]`.
#[tauri::command]
pub async fn folders_list(state: State<'_, AppState>) -> Result<Vec<WatchedFolder>, AppError> {
    let conn = state.conn()?;
    // 不直接读取缓存的 photo_count：它由扫描写入，包含私密相册照片。
    // 文件夹属于常规视图，实时计数时排除任何私密相册成员。
    let mut stmt = conn.prepare(
        "SELECT wf.path, wf.added_at, wf.last_scan_at, \
            (SELECT COUNT(*) FROM photos p \
             WHERE p.folder_path = wf.path AND p.is_deleted = 0 \
               AND NOT EXISTS ( \
                 SELECT 1 FROM album_photos ap \
                 INNER JOIN albums a ON a.id = ap.album_id \
                 WHERE ap.photo_id = p.id AND COALESCE(a.is_private, 0) = 1 \
               )) AS photo_count \
         FROM watched_folders wf \
         ORDER BY wf.added_at ASC",
    )?;
    let folders = stmt
        .query_map([], |row| {
            Ok(WatchedFolder {
                path: row.get(0)?,
                added_at: row.get(1)?,
                last_scan_at: row.get(2)?,
                photo_count: row.get(3)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(folders)
}

// Fix: folders_remove 改为扁平参数，与 import_scan 等其他命令保持一致。
// 原实现使用 params: RemoveFolderParams 结构体参数，Tauri 2 要求
// 前端调用时传 { params: { path, deletePhotos } }，但前端实际传的是
// { path, deletePhotos }（扁平），导致 "missing required key params" 错误。
// 改为直接接收 path: String 和 delete_photos: Option<bool>，
// 前端无需任何修改（已经按此格式传参）。
/// Remove a watched folder and optionally soft-delete its photos.
///
/// Unregisters the folder from the file watcher, deletes it from
/// `watched_folders`, and — if `delete_photos` is `true` — sets
/// `is_deleted = 1` for all photos in this folder.
/// Emits `library:changed` with empty arrays on completion.
#[tauri::command]
pub async fn folders_remove(
    path: String,
    delete_photos: Option<bool>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    // F-03：先注销 watcher
    let folder_path = PathBuf::from(&path);
    state.unregister_watch(&folder_path);
    // 正在扫描这个文件夹的任务先停下：它都要被移出了，没必要继续读。
    state.cancel_scan(Some(&path));

    let conn = state.conn()?;
    conn.execute(
        "DELETE FROM watched_folders WHERE path = ?1",
        rusqlite::params![path],
    )?;

    if delete_photos == Some(true) {
        // 私密相册照片不随文件夹移除进入回收站：该操作没有相册令牌，
        // 且回收站到期后会永久删除原文件。
        let affected = crate::db::photo::soft_delete_folder(&conn, &path, false)?;
        tracing::info!("[Folders] Soft-deleted {affected} photos from {path}");
    }

    // 文件夹被移除本身也是图库结构变化
    let revision = state.bump_revision();

    // Phase-A：空数组格式（与 watcher 保持一致）
    let _ = app.emit(
        "library:changed",
        serde_json::json!({
            "added":    serde_json::Value::Array(vec![]),
            "modified": serde_json::Value::Array(vec![]),
            "removed":  serde_json::Value::Array(vec![]),
            "revision": revision,
        }),
    );

    Ok(())
}
