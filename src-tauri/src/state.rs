// src-tauri/src/state.rs
//
// 应用全局状态
// Round-3：unsafe pipeline 指针已消除（pipeline: Mutex<Option<Arc<...>>>）
// Round-4（F-01）：Arc<Mutex<Connection>> → r2d2 连接池
// Round-5（F-03）：新增 watcher 字段 + start_watcher() 方法
//
// F-03 修复说明：
//   watcher.rs 实现了完整的 debounced 文件系统监听，但 AppState 从未
//   持有 watcher 字段，lib.rs setup 也从未调用 create_watcher()，
//   导致 watcher 模块完全是死代码：新增/删除照片后用户必须手动重扫。
//
//   修复：
//     1. 新增 pub watcher: Mutex<Option<FsWatcher>>
//     2. start_watcher(&self, app) 方法：
//        a. 从 DB 读取已有 watched_folders 并注册
//        b. 启动后台线程（scanner::consumer）消费 watcher 的提示
//        c. Created  → insert_batch + enqueue thumbnail (Low 优先级)
//        d. Modified → update_metadata + emit 事件
//        e. Removed  → mark_missing (软删)
//        f. 每组变化后 emit library:changed（携带路径数组，与前端类型对齐）
//     3. 暴露 register_watch / unregister_watch 供 scan.rs 命令动态更新

use crate::db::{
    self, AlbumRepository, PhotoRepository, SqliteAlbumRepository, SqlitePhotoRepository,
    SqliteTagRepository, SqliteUndoRepository, TagRepository, UndoRepository,
};
use crate::error::{AppError, Result};
use crate::scanner::consumer::{self, WatchContext};
use crate::scanner::supervisor::{self, SharedWatcher};
use crate::scanner::watcher::{self as fs_watcher, FsWatcher};
use crate::thumbnail::{
    cache::{self, SharedCache},
    pipeline::{self, ThumbnailPipeline},
    sidecar::SidecarHandle,
};
use r2d2_sqlite::SqliteConnectionManager;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

// ─────────────────────────────────────────────────────────
//  公开类型别名
// ─────────────────────────────────────────────────────────

pub type DbPool = r2d2::Pool<SqliteConnectionManager>;
pub type DbConn = r2d2::PooledConnection<SqliteConnectionManager>;

/// 拿监听器的锁最多等多久（见 `AppState::lock_watcher`）。
const WATCHER_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// 持久化图库 revision。
///
/// 扫描线程与文件监听线程各自只持有 `DbPool` 与 `Arc<AtomicU64>`，不持有
/// `AppState`，因此统一走这个自由函数。并发推进时用 MAX 保证落盘值不会
/// 因写入顺序而回退。
pub fn store_revision(db: &DbPool, revision: u64) {
    if let Ok(conn) = db.get() {
        if let Err(e) = conn.execute(
            "INSERT INTO library_meta(key, value) VALUES('revision', ?1)
             ON CONFLICT(key) DO UPDATE SET value = CAST(
                 MAX(CAST(value AS INTEGER), CAST(excluded.value AS INTEGER)) AS TEXT
             )",
            [revision.to_string()],
        ) {
            tracing::warn!("[Revision] Persist failed: {e}");
        }
    }
}

// ─────────────────────────────────────────────────────────
//  PIN 暴力破解保护状态（SEC-C1）
// ─────────────────────────────────────────────────────────

/// 每个私密相册一把验证互斥锁。
///
/// 键是 album_id，值是被 `Arc` 共享的锁本体——同一相册的并发验证排队，
/// 不同相册互不影响。锁只保护「读锁定状态 → bcrypt → 写锁定状态」这段
/// 临界区，不保护数据库连接本身。
///
/// 用 `tokio::sync::Mutex` 而不是 `std::sync::Mutex`：验证流程里要 `await`
/// bcrypt 的 `spawn_blocking`，而 `std::sync::MutexGuard` 不是 `Send`，
/// 跨 await 持有会让整个 IPC future 失去 `Send`。tokio 的锁可以 `lock_owned()`
/// 拿到拥有所有权的 guard，正好适配这个场景。
pub type VerifyLocks = Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>;

// ─────────────────────────────────────────────────────────
//  per-connection PRAGMA 初始化器
// ─────────────────────────────────────────────────────────

#[derive(Debug)]
struct ConnCustomizer;

impl r2d2::CustomizeConnection<rusqlite::Connection, rusqlite::Error> for ConnCustomizer {
    fn on_acquire(&self, conn: &mut rusqlite::Connection) -> rusqlite::Result<()> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous  = NORMAL;
             PRAGMA mmap_size    = 268435456;
             PRAGMA cache_size   = -32000;
             PRAGMA temp_store   = MEMORY;
             PRAGMA busy_timeout = 5000;",
        )
    }
}

// ─────────────────────────────────────────────────────────
//  AppState
// ─────────────────────────────────────────────────────────

pub struct AppState {
    /// SQLite 连接池（Round-4 F-01）
    pub(crate) db: DbPool,

    /// 照片仓库
    pub photos: Arc<dyn PhotoRepository>,
    /// 相册仓库
    pub albums: Arc<dyn AlbumRepository>,
    /// 标签仓库
    pub tags: Arc<dyn TagRepository>,
    /// Undo 仓库
    pub undo: Arc<dyn UndoRepository>,

    /// 应用数据目录：%APPDATA%/LightAlbum/（debug 构建为 LightAlbum-dev/，与生产隔离）
    pub data_dir: PathBuf,

    /// 缩略图目录：{data_dir}/thumbnails/
    pub thumb_dir: PathBuf,

    /// 当前扫描状态
    pub scan_status: Arc<Mutex<ScanStatus>>,

    /// 缩略图生成调度器（Round-3 F-02：Mutex 内部可变性）
    pub pipeline: Mutex<Option<Arc<ThumbnailPipeline>>>,

    /// 磁盘缓存索引
    pub cache: SharedCache,

    /// Sharp sidecar 进程句柄
    pub sidecar: Arc<Mutex<SidecarHandle>>,

    /// 文件系统监听器（Round-5 F-03：原死代码，现接入）
    /// Mutex 保护，供 import_scan / folders_remove 命令动态注册/注销路径；监听的看护
    /// 线程（`scanner::supervisor`）也通过它操作，所以由 `SharedWatcher` 在两处共享。
    pub watcher: SharedWatcher,

    /// watcher 入口的状态。停止监听时要放开它持有的通道发送端，消费线程才会退出。
    /// 它也说明监听是否在运行：停止时可能拿不到监听器的锁（见 `stop_watcher`）。
    pub watch_ingress: Mutex<Option<Arc<fs_watcher::WatchIngress>>>,

    /// 看护线程的停止标志。停止监听时置位，线程看到它就退出；应用不等它。
    pub watch_supervisor_stop: Mutex<Arc<AtomicBool>>,

    /// 串行化 settings.json 的读-改-写。
    /// 主题、排序、布局、侧边栏宽度等来自不同组件的防抖保存可能同时到达，
    /// 没有这把锁时后写入的响应会覆盖先写入的字段。
    pub settings_lock: Mutex<()>,

    /// SEC-C1：私密相册 PIN 验证的按相册串行化锁（失败计数本身持久化在
    /// `private_album_lockout` 表中，这里只负责并发互斥）。
    pub(crate) verify_locks: VerifyLocks,

    /// SEC-H3: HMAC-SHA256 secret — generated once at startup, tokens invalidated on restart
    pub(crate) hmac_secret: Arc<Vec<u8>>,

    /// 图库数据版本。任何会改变照片集合/元数据的批次完成后 +1；
    /// 事件信封携带该值，前端据此检测丢失的事件（revision gap）。
    pub(crate) revision: Arc<AtomicU64>,

    /// S-01：`la-photo://` 协议的能力令牌表（进程内，重启即清空）。
    pub photo_assets: crate::photo_asset::CapabilityStore,

    /// S-02：原生目录选择签发的一次性授权凭证。
    pub folder_grants: crate::folder_grant::FolderGrants,

    /// P-01：图库统计按 revision 缓存（全表聚合，同一 revision 只算一次）。
    pub stats_cache: crate::db::stats_cache::StatsCache,

    /// 本地 OCR 运行时：模型状态、引擎与后台调度器开关。
    pub ocr: Arc<crate::ocr::scheduler::OcrRuntime>,

    /// 当前扫描的取消句柄（有扫描在进行时才有）。ScanGuard 在扫描结束时清空。
    pub scan_control: ScanControlSlot,
}

impl AppState {
    pub fn new() -> Result<Self> {
        // BUGFIX: `cargo tauri dev` and the installed release build both resolved to
        // the exact same `%APPDATA%/LightAlbum/` folder (same library.db + thumbnails/),
        // so photos imported while developing showed up in the production install and
        // vice versa. Debug builds get their own sibling folder so the two never collide.
        let dir_name = if cfg!(debug_assertions) {
            "LightAlbum-dev"
        } else {
            "LightAlbum"
        };
        let data_dir = dirs_next::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(dir_name);

        let thumb_dir = data_dir.join("thumbnails");
        std::fs::create_dir_all(&data_dir)?;
        std::fs::create_dir_all(&thumb_dir)?;

        // 缓存上限在构造缓存之前就要确定，因此这里直接读 settings.json。
        // 之后的 pipeline / watcher 启动也会再次读取（设置可在运行时修改）。
        let startup_settings = read_settings_file(&data_dir);

        let db_path = data_dir.join("library.db");
        tracing::info!("Database: {}", db_path.display());

        let manager = SqliteConnectionManager::file(&db_path);
        let pool = r2d2::Pool::builder()
            .max_size(5)
            // r2d2 默认 min_idle = max_size，build() 会并发建立 5 个连接；
            // 全新数据库上每个连接都执行 PRAGMA journal_mode=WAL，与迁移争抢
            // 写锁，日志里会出现 "database is locked"。改为按需建连，迁移完成
            // 后再由实际查询逐个打开连接。
            .min_idle(Some(0))
            .connection_timeout(std::time::Duration::from_secs(10))
            .connection_customizer(Box::new(ConnCustomizer))
            .build(manager)
            .map_err(|e| AppError::Other(format!("Failed to create DB pool: {e}")))?;

        let db_arc = Arc::new(pool.clone());
        let photos: Arc<dyn PhotoRepository> =
            Arc::new(SqlitePhotoRepository::new(Arc::clone(&db_arc)));
        let albums: Arc<dyn AlbumRepository> =
            Arc::new(SqliteAlbumRepository::new(Arc::clone(&db_arc)));
        let tags: Arc<dyn TagRepository> = Arc::new(SqliteTagRepository::new(Arc::clone(&db_arc)));
        let undo: Arc<dyn UndoRepository> =
            Arc::new(SqliteUndoRepository::new(Arc::clone(&db_arc)));

        let cache_limit_bytes = u64::from(
            startup_settings
                .thumbnail_cache_limit_mb
                .clamp(256, 102_400),
        ) * 1024
            * 1024;
        let cache = cache::new_shared(thumb_dir.clone(), cache_limit_bytes);
        let sidecar = Arc::new(Mutex::new(SidecarHandle::new(data_dir.clone())));

        // SEC-H3: generate 32-byte HMAC secret from two random UUIDs (UUID v4 is OS-backed CSPRNG)
        let hmac_secret = {
            let u1 = uuid::Uuid::new_v4();
            let u2 = uuid::Uuid::new_v4();
            let mut s = Vec::with_capacity(32);
            s.extend_from_slice(u1.as_bytes());
            s.extend_from_slice(u2.as_bytes());
            Arc::new(s)
        };

        Ok(Self {
            db: pool,
            photos,
            albums,
            tags,
            undo,
            data_dir,
            thumb_dir,
            scan_status: Arc::new(Mutex::new(ScanStatus::default())),
            pipeline: Mutex::new(None),
            cache,
            sidecar,
            watcher: SharedWatcher::empty(),
            watch_ingress: Mutex::new(None),
            watch_supervisor_stop: Mutex::new(Arc::new(AtomicBool::new(false))),
            settings_lock: Mutex::new(()),
            verify_locks: Mutex::new(std::collections::HashMap::new()),
            hmac_secret,
            revision: Arc::new(AtomicU64::new(0)),
            photo_assets: crate::photo_asset::CapabilityStore::new(),
            folder_grants: crate::folder_grant::FolderGrants::new(),
            stats_cache: crate::db::stats_cache::StatsCache::new(),
            ocr: {
                let runtime = Arc::new(crate::ocr::scheduler::OcrRuntime::new(
                    startup_settings.ocr_enabled,
                ));
                runtime.set_max_image_side(startup_settings.ocr_max_image_side);
                runtime
            },
            scan_control: Arc::new(Mutex::new(None)),
        })
    }

    /// 请求取消正在进行的扫描；给了 `folder` 时只取消扫描该目录的任务。
    ///
    /// 取消是协作式的：扫描线程在当前批次处理完之后停下，已经入库的行保留。
    /// 返回是否确有扫描被取消。
    pub fn cancel_scan(&self, folder: Option<&str>) -> bool {
        let slot = self
            .scan_control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match slot.as_ref() {
            Some(control) if folder.is_none_or(|folder| control.folder() == folder) => {
                control.cancel();
                true
            }
            _ => false,
        }
    }

    /// 当前图库数据版本。
    pub fn current_revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    /// 图库数据发生一批变化后推进版本，返回新版本。
    ///
    /// revision 同时写入 library_meta，重启后从磁盘恢复，避免每次启动都被
    /// 前端判定为「版本缺口」而全量重取。
    pub fn bump_revision(&self) -> u64 {
        let next = self.revision.fetch_add(1, Ordering::SeqCst) + 1;
        store_revision(&self.db, next);
        next
    }

    /// 取得某个私密相册的验证互斥锁（async，可跨 await 持有）。
    ///
    /// 返回的 guard 存活期间，同一相册的其它验证请求排队等待；相册之间互不影响。
    /// 锁表只增不减，但一个图库里的私密相册数量是个位数，不需要淘汰。
    pub async fn verify_lock(&self, album_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.verify_locks.lock().unwrap_or_else(|p| p.into_inner());
            Arc::clone(
                locks
                    .entry(album_id.to_string())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        lock.lock_owned().await
    }

    pub fn conn(&self) -> Result<DbConn> {
        self.db
            .get()
            .map_err(|e| AppError::Other(format!("DB pool error: {e}")))
    }

    pub fn init_db(&self) -> Result<()> {
        let conn = self.conn()?;
        db::schema::run_migrations(&conn, &self.data_dir.join("library.db"))?;

        // 恢复上次进程持久化的 revision（首次启动 / v6 之前的库为 0）。
        if let Ok(value) = conn.query_row(
            "SELECT value FROM library_meta WHERE key = 'revision'",
            [],
            |row| row.get::<_, String>(0),
        ) {
            if let Ok(revision) = value.parse::<u64>() {
                self.revision.store(revision, Ordering::SeqCst);
            }
        }
        Ok(())
    }

    /// 启动缩略图工作线程池（Round-3 F-02：&self 签名）
    pub fn start_pipeline(&self, app: tauri::AppHandle) {
        // 0 = 自动：沿用 min(CPU/2, 4)；否则使用用户在性能设置中选择的值
        // （修改后下次启动生效，避免在缩略图任务进行中重建线程池）。
        let settings = self.load_settings();
        let worker_count = if settings.thumbnail_threads == 0 {
            (num_cpus() / 2).clamp(1, 4)
        } else {
            (settings.thumbnail_threads as usize).clamp(1, 8)
        };
        let pipeline = Arc::new(ThumbnailPipeline::new());
        let p_clone = Arc::clone(&pipeline);

        pipeline::start_workers(
            p_clone,
            self.db.clone(),
            self.thumb_dir.clone(),
            Arc::clone(&self.cache),
            Arc::clone(&self.sidecar),
            Arc::new(pipeline::TauriThumbnailSink(app)),
            worker_count,
        );

        *self.pipeline.lock().unwrap() = Some(pipeline);
        tracing::info!("Thumbnail pipeline started ({worker_count} workers)");
    }

    /// 开始一轮缩略图后台补全（见 `thumbnail::backfill`）。
    pub fn enqueue_pending(&self) {
        let lock = self.pipeline.lock().unwrap();
        if let Some(ref p) = *lock {
            p.start_backfill(&self.db);
        }
    }

    // ─────────────────────────────────────────────────────
    //  F-03：文件系统监听器启动
    // ─────────────────────────────────────────────────────

    /// 启动文件系统监听器，为所有已注册文件夹开始实时监听
    ///
    /// 调用时机：lib.rs setup，在 start_pipeline 之后。
    /// 注意：watcher（Debouncer）必须保持存活，存入 self.watcher。
    pub fn start_watcher(&self, app: tauri::AppHandle) {
        // 已启动时不重复创建监听线程（设置页可反复开关）。是否在运行以入口为准：停止
        // 监听时可能拿不到监听器的锁（见 stop_watcher），槽位里会留着上一个监听器。
        if self.watch_ingress.lock().unwrap().is_some() {
            return;
        }

        // 1. 读取已有 watched_folders（启动时恢复监听）
        let folders: Vec<String> = self
            .conn()
            .and_then(|conn: DbConn| {
                let mut stmt = conn.prepare("SELECT path FROM watched_folders")?;
                let paths = stmt
                    .query_map([], |row: &rusqlite::Row<'_>| row.get::<_, String>(0))?
                    .filter_map(|r: rusqlite::Result<String>| r.ok())
                    .collect();
                Ok(paths)
            })
            .unwrap_or_default();

        // 2. 创建 debounced watcher（500ms 合并窗口）
        let (mut watcher, rx, ingress) = match fs_watcher::create_watcher(500) {
            Ok(created) => created,
            Err(e) => {
                tracing::error!("Failed to create filesystem watcher: {e}");
                return;
            }
        };

        // 3. 为每个已有文件夹注册监听。目录现在不在的（离线的卷、启动时还没接上）记
        //    下来交给看护线程，等它回来再注册。
        let mut registered: Vec<PathBuf> = Vec::new();
        let mut unavailable: Vec<PathBuf> = Vec::new();
        for folder in &folders {
            let path = PathBuf::from(folder);
            match fs_watcher::watch_folder(&mut watcher, &path) {
                Ok(()) => registered.push(path),
                Err(e) => {
                    tracing::warn!("Failed to watch folder {folder}: {e}");
                    unavailable.push(path);
                }
            }
        }

        // 4. 保存 watcher（必须在 spawn 前，确保其存活时间覆盖整个 app 生命周期）
        let Some(mut slot) = self.lock_watcher() else {
            return;
        };
        *slot = Some(watcher);
        drop(slot);
        *self.watch_ingress.lock().unwrap() = Some(Arc::clone(&ingress));
        let supervisor_ingress = Arc::clone(&ingress);

        // 5. 后台线程：消费提示 → 与磁盘核对 → 更新 DB → 入队缩略图 → 通知前端。
        // 提示丢了（通道满、监听出错）或者出现新目录时，由它安排对账。
        let ctx = WatchContext {
            db: self.db.clone(),
            pipeline: self.pipeline.lock().unwrap().clone(),
            ocr: Arc::clone(&self.ocr),
            sink: Arc::new(crate::commands::scan::TauriScanSink(app)),
            revision: Arc::clone(&self.revision),
            ingress,
            stats: Arc::new(consumer::ConsumerStats::default()),
        };
        if let Err(e) = std::thread::Builder::new()
            .name("watch-consumer".into())
            .spawn(move || consumer::run(rx, ctx))
        {
            // 没有人消费提示：监听留着只会白白产生事件，一并停掉。
            *self.watcher.lock().unwrap() = None;
            *self.watch_ingress.lock().unwrap() = None;
            tracing::error!("Failed to start the watcher consumer thread: {e}");
            return;
        }

        // 6. 看护线程：监听根离线又回来时重新注册并对账、交叉核对事件有没有在 notify 的
        //    事件线程上丢掉、定期把 WAL 并回主文件。停止监听时在 stop_watcher 里叫停。
        let stop = Arc::new(AtomicBool::new(false));
        *self.watch_supervisor_stop.lock().unwrap() = Arc::clone(&stop);
        let ctx = supervisor::Context {
            db: self.db.clone(),
            ingress: supervisor_ingress,
            handle: supervisor::as_handle(&self.watcher),
            registered,
            unavailable,
            poll: supervisor::POLL,
            checkpoint: supervisor::CHECKPOINT,
        };
        if let Err(e) = std::thread::Builder::new()
            .name("watch-supervisor".into())
            .spawn(move || supervisor::run(ctx, stop))
        {
            tracing::error!("Failed to start the watcher supervisor thread: {e}");
        }

        tracing::info!("Filesystem watcher started for {} folder(s)", folders.len());
    }

    /// 停止文件系统监听（设置页关闭「实时监听文件变化」、应用退出时调用）。
    ///
    /// 先放开入口持有的通道发送端，再丢弃 watcher：两边的发送端都没了，通道
    /// 关闭，后台消费线程自行退出，并取消正在跑的对账。
    pub fn stop_watcher(&self) {
        // 先让看护线程停下：它在动监听器之前会再看一眼这个标志。
        self.watch_supervisor_stop
            .lock()
            .unwrap()
            .store(true, Ordering::SeqCst);
        if let Some(ingress) = self.watch_ingress.lock().unwrap().take() {
            ingress.close();
        }
        // 看护线程可能正拿着监听器的锁，在一条不通的网络路径上等系统调用返回，所以这
        // 里有时间限制。等不到也不妨碍退出：监听器留在槽位里，下次启动监听时被替换，
        // 或者随 AppState 一起销毁。不去等看护线程退出，理由相同。
        if let Some(mut slot) = self.lock_watcher() {
            if slot.take().is_some() {
                tracing::info!("Filesystem watcher stopped");
            }
        }
    }

    /// 拿监听器的锁，最多等 [`WATCHER_LOCK_WAIT`]。
    ///
    /// 看护线程会拿着这把锁注册 / 注销监听根，而注册一个不通的网络路径要等系统调用
    /// 返回。等不到就返回 `None`：调用方宁可这一步不做，也不能卡住 IPC 或应用退出。
    fn lock_watcher(&self) -> Option<MutexGuard<'_, Option<FsWatcher>>> {
        let deadline = std::time::Instant::now() + WATCHER_LOCK_WAIT;
        loop {
            match self.watcher.try_lock() {
                Ok(slot) => return Some(slot),
                Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
                Err(TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(TryLockError::WouldBlock) => {
                    tracing::warn!("The filesystem watcher is busy; skipping this step");
                    return None;
                }
            }
        }
    }

    /// 启动时对账一次（设置里的 `reconcile_on_startup`）。
    ///
    /// 只是向监听入口登记一个“全部监听根”的请求，由消费线程按它平时的节奏执行：
    /// 同一时刻只有一个对账、两次之间至少间隔 [`consumer::Tuning`] 的间隔、离线的
    /// 监听根跳过并保留请求。监听没有在运行时什么都不做——没有消费线程，登记了
    /// 也没有人处理。
    pub fn request_startup_reconcile(&self) {
        let ingress = self.watch_ingress.lock().unwrap_or_else(|p| p.into_inner());
        request_reconcile_all(ingress.as_deref());
    }

    /// 动态注册新文件夹（import_scan 成功后调用）
    pub fn register_watch(&self, path: &PathBuf) {
        let mut lock = self.watcher.lock().unwrap();
        if let Some(ref mut watcher) = *lock {
            if let Err(e) = fs_watcher::watch_folder(watcher, path) {
                tracing::warn!("Failed to register watcher for {:?}: {e}", path);
            } else {
                tracing::info!("Watcher registered: {:?}", path);
            }
        }
    }

    /// 动态注销文件夹（folders_remove 调用）
    pub fn unregister_watch(&self, path: &PathBuf) {
        let mut lock = self.watcher.lock().unwrap();
        if let Some(ref mut watcher) = *lock {
            if let Err(e) = fs_watcher::unwatch_folder(watcher, path) {
                tracing::warn!("Failed to unregister watcher for {:?}: {e}", path);
            } else {
                tracing::info!("Watcher unregistered: {:?}", path);
            }
        }
    }

    pub fn load_settings(&self) -> AppSettings {
        read_settings_file(&self.data_dir)
    }

    /// 写设置文件：先写同目录下的临时文件并落盘，再原子地换掉旧文件。
    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let path = self.data_dir.join("settings.json");
        let raw = serde_json::to_string_pretty(settings)?;
        let temporary = self.data_dir.join("settings.json.tmp");
        replace_file(&temporary, &path, raw.as_bytes())?;
        Ok(())
    }

    /// 删除一张照片的 s/m/l/xl 四档缩略图文件（若存在于磁盘），并驱逐对应的内存缓存索引。
    /// Best-effort：删除失败仅记录 warn。供 photos_purge / photos_purge_data /
    /// 回收站 30 天自动清理共用，避免各处各写一份孤儿文件清理逻辑。
    pub fn remove_thumbnails(&self, photo_id: &str, file_hash: &str) {
        use crate::thumbnail::{thumb_path, ThumbSize};

        // BUGFIX: scan 失败时 file_hash 可能为空串，而 thumb_path("") 会把所有
        // 空 hash 照片映射到同一个 {thumb_dir}/.s.webp —— 绝不能碰它。
        if file_hash.is_empty() {
            return;
        }
        // BUGFIX: 缩略图按 file_hash 命名，字节相同的两张照片共享同一组 .webp。
        // 若仍有其他照片行引用该 hash（含回收站中的，恢复后还要用），则保留文件，
        // 否则存活照片的网格/预览缩略图会永久损坏。
        if self.count_photos_with_hash(file_hash) > 0 {
            return;
        }

        // 一次加锁覆盖四档尺寸；Mutex 中毒时恢复内部数据继续驱逐（而非静默跳过）。
        // XL 只落盘不入 DB，但同样按 hash 命名，永久删除时也必须清理。
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        for size in [ThumbSize::S, ThumbSize::M, ThumbSize::L, ThumbSize::Xl] {
            let path = thumb_path(&self.thumb_dir, file_hash, size);
            if path.exists() {
                if let Err(e) = std::fs::remove_file(&path) {
                    tracing::warn!("Failed to delete thumbnail {}: {}", path.display(), e);
                }
            }
            cache.evict(photo_id, size.file_suffix());
        }
    }

    /// 统计仍引用给定 file_hash 的照片行数（含回收站中的行——恢复后仍需缩略图）。
    ///
    /// 查询失败时返回 1（而不是 0）：调用方据此决定是否删除共享缩略图文件，
    /// 失败必须「不删」，否则一次数据库抖动就会删掉其他照片仍在用的缩略图。
    fn count_photos_with_hash(&self, file_hash: &str) -> i64 {
        let conn = match self.conn() {
            Ok(c) => c,
            Err(_) => return 1,
        };
        conn.query_row(
            "SELECT COUNT(*) FROM photos WHERE file_hash = ?1",
            [file_hash],
            |row| row.get(0),
        )
        .unwrap_or(1)
    }

    /// 回收站 30 天自动清理：删除已过期的软删除记录，同时清理原文件和缩略图文件。
    /// 返回（可公开的原文件路径列表，是否清理了私密照片），供调用方广播
    /// `library:changed`；私密照片的路径与数量不进入事件。
    pub fn run_trash_purge(&self) -> (Vec<String>, bool) {
        let retention_days = self
            .load_settings()
            .recycle_bin_retention_days
            .clamp(1, 365);
        let mut private_ids = std::collections::HashSet::new();
        if let Ok(conn) = self.conn() {
            if let Ok(expired) = crate::db::photo::expired_trash_ids(&conn, retention_days) {
                for id in expired {
                    if crate::auth::access::photo_in_private_album(&conn, &id) {
                        private_ids.insert(id);
                    }
                }
            }
        }
        let mut remove_file = |path: &str| -> std::io::Result<()> {
            match std::fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            }
        };
        let outcome = match self
            .photos
            .purge_old_trash_with(retention_days, &mut remove_file)
        {
            Ok(outcome) => outcome,
            Err(e) => {
                tracing::error!("Trash auto-purge: DB error: {e}");
                return (Vec::new(), false);
            }
        };
        let mut removed_paths = Vec::with_capacity(outcome.removed.len());
        let mut removed_private = false;
        for (photo_id, file_path, file_hash) in &outcome.removed {
            self.remove_thumbnails(photo_id, file_hash);
            if private_ids.contains(photo_id) {
                removed_private = true;
            } else {
                removed_paths.push(file_path.clone());
            }
        }
        for (photo_id, reason) in &outcome.failures {
            tracing::warn!("Trash auto-purge: kept photo {photo_id}: {reason}");
        }
        tracing::info!(
            "Trash auto-purge: removed {} public photo(s), private={removed_private}, kept {} for retry",
            removed_paths.len(),
            outcome.failures.len()
        );
        (removed_paths, removed_private)
    }
}

fn num_cpus() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
}

// ─────────────────────────────────────────────────────────
//  ScanStatus / AppSettings（不变）
// ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ScanStatus {
    pub is_scanning: bool,
    pub total: u64,
    pub done: u64,
    pub new_photos: u64,
    pub progress: Option<serde_json::Value>,
}

/// 一次扫描的协作式取消句柄。
///
/// `run_scan` 在每个批次之间检查它。取消后扫描在当前批次处理完就停：已经
/// 入库的行保留（它们是读到的文件的真实状态），没读到的部分不做任何判定。
#[derive(Clone, Debug, Default)]
pub struct ScanControl {
    /// 被扫描的目录（入库用的写法）。后台对账这类不对外报告的任务留空。
    folder: String,
    /// 对外报告进度时用的任务 id；不对外报告的任务为空。
    task_id: String,
    cancelled: Arc<AtomicBool>,
}

impl ScanControl {
    pub fn new(folder: impl Into<String>) -> Self {
        Self {
            folder: folder.into(),
            ..Self::default()
        }
    }

    pub fn with_task_id(mut self, task_id: impl Into<String>) -> Self {
        self.task_id = task_id.into();
        self
    }

    pub fn folder(&self) -> &str {
        &self.folder
    }

    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// 当前扫描的取消句柄所在的槽位；ScanGuard 在扫描结束时清空。
pub type ScanControlSlot = Arc<Mutex<Option<ScanControl>>>;

/// 扫描任务的独占占用权（D-02）。
///
/// 扫描状态曾经是「先检查 is_scanning，释放锁，再做别的事，最后重新加锁
/// 置位」——两个并发 `import_scan` 都能通过检查，同时启动两个后台扫描，
/// 互相覆盖 ScanStatus 并重复写入同一批照片。
///
/// 现在把「检查 + 置位」放进同一个临界区，由这个 RAII 守卫持有占用权：
/// 守卫析构时自动复位 `is_scanning` 并撤下取消句柄，因此扫描正常结束、
/// 提前 return、线程 panic 都不会让状态永久卡在「扫描中」。
pub struct ScanGuard {
    status: Arc<Mutex<ScanStatus>>,
    control: ScanControlSlot,
}

impl ScanGuard {
    /// 原子地占用扫描槽位并登记本次扫描的取消句柄；已有扫描在进行时返回 `None`。
    pub fn try_acquire(
        status: &Arc<Mutex<ScanStatus>>,
        control: &ScanControlSlot,
        scan: ScanControl,
    ) -> Option<Self> {
        let mut guard = status.lock().unwrap_or_else(|p| p.into_inner());
        if guard.is_scanning {
            return None;
        }
        *guard = ScanStatus {
            is_scanning: true,
            ..ScanStatus::default()
        };
        *control.lock().unwrap_or_else(|p| p.into_inner()) = Some(scan);
        Some(Self {
            status: Arc::clone(status),
            control: Arc::clone(control),
        })
    }

    /// 更新进度字段（与占用权同一把锁，避免与释放竞争）。
    pub fn status_handle(&self) -> &Arc<Mutex<ScanStatus>> {
        &self.status
    }
}

impl Drop for ScanGuard {
    fn drop(&mut self) {
        let mut guard = self.status.lock().unwrap_or_else(|p| p.into_inner());
        guard.is_scanning = false;
        *self.control.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSettings {
    pub theme: String,
    pub grid_density: u32,
    pub sort_by: String,
    pub sort_asc: bool,
    pub sidebar_width: u32,
    pub auto_hide_preview_ui: bool,
    pub preview_on_double_click: bool,
    /// 启动时使用的布局：grid / waterfall
    pub layout_mode: String,
    /// 将照片移入回收站前是否弹出确认框（永久删除始终确认）
    pub confirm_before_delete: bool,
    /// 回收站照片的保留天数
    pub recycle_bin_retention_days: u32,
    /// 缩略图磁盘缓存上限（MB）
    pub thumbnail_cache_limit_mb: u32,
    /// 缩略图工作线程数；0 = 自动
    pub thumbnail_threads: u32,
    /// 是否启用文件系统实时监听
    pub file_watcher_enabled: bool,
    /// 启动时是否对账一次：应用没运行的这段时间里发生的变化没有事件可收，
    /// 只能靠重新扫描发现。默认关闭——大图库每次启动都要遍历一遍。
    pub reconcile_on_startup: bool,
    /// 是否在滚动时预加载缩略图（前端偏好）
    pub preload_thumbnails: bool,
    /// 启动时是否为缺失缩略图排队补全
    pub thumbnail_backfill_on_startup: bool,
    /// 是否启用本地 OCR 图片文字搜索（默认关闭）
    pub ocr_enabled: bool,
    /// OCR 输入的最长边（px）
    pub ocr_max_image_side: u32,
}

/// 读取 `data_dir/settings.json`；文件缺失或解析失败时返回默认值。
///
/// 使用 `#[serde(default)]`，旧版本写入的 settings.json 缺少新字段时
/// 会逐字段回退到默认值，而不是整份设置解析失败。
pub fn read_settings_file(data_dir: &std::path::Path) -> AppSettings {
    let path = data_dir.join("settings.json");
    match std::fs::read_to_string(&path) {
        Ok(raw) => match serde_json::from_str(&raw) {
            Ok(settings) => settings,
            Err(e) => {
                tracing::warn!("Failed to parse settings.json, using defaults: {e}");
                AppSettings::default()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => AppSettings::default(),
        Err(e) => {
            tracing::warn!("Failed to read settings.json, using defaults: {e}");
            AppSettings::default()
        }
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            grid_density: 2,
            sort_by: "created_at".into(),
            sort_asc: false,
            sidebar_width: 220,
            auto_hide_preview_ui: true,
            preview_on_double_click: false,
            layout_mode: "grid".into(),
            confirm_before_delete: true,
            recycle_bin_retention_days: 30,
            thumbnail_cache_limit_mb: 5120,
            thumbnail_threads: 0,
            file_watcher_enabled: true,
            reconcile_on_startup: false,
            preload_thumbnails: true,
            thumbnail_backfill_on_startup: true,
            ocr_enabled: false,
            ocr_max_image_side: 2048,
        }
    }
}

/// 用 `bytes` 替换 `path` 的内容：先写同目录下的 `temporary`，落盘后再改名过去。
///
/// 以前设置是直接往 `settings.json` 里写的：写到一半崩溃或者磁盘满，会留下一个截断
/// 的 JSON，下次启动解析失败就静默回退成默认设置。同一个卷上的改名是原子的，旧文件
/// 要么原样留着，要么被完整的新文件换掉。失败时临时文件留着（下次覆盖），旧文件不受
/// 影响。
fn replace_file(
    temporary: &std::path::Path,
    path: &std::path::Path,
    bytes: &[u8],
) -> std::io::Result<()> {
    let mut file = std::fs::File::create(temporary)?;
    std::io::Write::write_all(&mut file, bytes)?;
    // 内容先落盘再改名：否则掉电之后可能名字换过去了，内容还是旧的。
    file.sync_all()?;
    drop(file);
    std::fs::rename(temporary, path)
}

/// 向监听入口登记一个“全部监听根”的对账请求。监听没有在运行时只记一条日志。
fn request_reconcile_all(ingress: Option<&fs_watcher::WatchIngress>) -> bool {
    match ingress {
        Some(ingress) => {
            tracing::info!("Reconciling the library on startup");
            ingress.request_reconcile(fs_watcher::ReconcileScope::All);
            true
        }
        None => {
            tracing::warn!("Startup reconcile requested, but the file watcher is not running");
            false
        }
    }
}

#[cfg(test)]
mod settings_file_tests {
    use super::replace_file;

    /// 监听在运行：登记一个覆盖全部监听根的请求，消费线程取得走。
    #[test]
    fn startup_reconcile_is_registered_with_the_running_watcher() {
        use super::request_reconcile_all;
        use crate::scanner::watcher::{ReconcileScope, WatchIngress};
        use std::sync::mpsc;

        let (wake, _keep_alive) = mpsc::sync_channel(1);
        let ingress = WatchIngress::new(wake);

        assert!(request_reconcile_all(Some(&ingress)));
        assert!(matches!(
            ingress.take_reconcile_request(),
            Some(ReconcileScope::All)
        ));
        assert!(ingress.take_reconcile_request().is_none());
    }

    /// 监听没有在运行：不登记，也不会出错。
    #[test]
    fn startup_reconcile_does_nothing_without_a_watcher() {
        assert!(!super::request_reconcile_all(None));
    }

    /// 旧文件被完整的新内容换掉，上次留下的临时文件被复用，最后不留临时文件。
    #[test]
    fn a_file_is_replaced_whole_and_no_temporary_file_is_left() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let temporary = dir.path().join("settings.json.tmp");
        std::fs::write(&path, b"{\"old\": true}").unwrap();
        std::fs::write(&temporary, b"{\"half").unwrap();

        replace_file(&temporary, &path, b"{\"new\": false}").unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"{\"new\": false}");
        assert!(!temporary.exists());
    }

    /// 目录不存在时返回错误，不创建任何文件。
    #[test]
    fn a_missing_directory_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope");

        assert!(replace_file(&missing.join("a.tmp"), &missing.join("a.json"), b"x").is_err());
        assert!(!missing.exists());
    }
}
