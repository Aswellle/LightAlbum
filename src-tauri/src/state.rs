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
//        b. 启动后台线程消费 mpsc::Receiver<Vec<FsChange>>
//        c. Created  → insert_batch + enqueue thumbnail (Low 优先级)
//        d. Modified → update_metadata + emit 事件
//        e. Removed  → mark_missing (软删)
//        f. 每批变化后 emit library:changed（携带路径数组，与前端类型对齐）
//     3. 暴露 register_watch / unregister_watch 供 scan.rs 命令动态更新

use crate::db::{
    self, AlbumRepository, PhotoRepository, SqliteAlbumRepository, SqlitePhotoRepository,
    SqliteTagRepository, SqliteUndoRepository, TagRepository, UndoRepository,
};
use crate::error::{AppError, Result};
use crate::scanner::watcher::{self as fs_watcher, FsWatcher};
use crate::thumbnail::{
    cache::{self, SharedCache},
    pipeline::{self, ThumbnailPipeline},
    sidecar::SidecarHandle,
};
use r2d2_sqlite::SqliteConnectionManager;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

// ─────────────────────────────────────────────────────────
//  公开类型别名
// ─────────────────────────────────────────────────────────

pub type DbPool = r2d2::Pool<SqliteConnectionManager>;
pub type DbConn = r2d2::PooledConnection<SqliteConnectionManager>;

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
    /// Mutex 保护，供 import_scan / folders_remove 命令动态注册/注销路径
    pub watcher: Mutex<Option<FsWatcher>>,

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
            watcher: Mutex::new(None),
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

    pub fn enqueue_pending(&self) {
        let lock = self.pipeline.lock().unwrap();
        if let Some(ref p) = *lock {
            pipeline::enqueue_pending_all(p, &self.db);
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
        // 已启动时不重复创建监听线程（设置页可反复开关）。
        if self.watcher.lock().unwrap().is_some() {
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
        let (mut watcher, rx) = match fs_watcher::create_watcher(500) {
            Ok(pair) => pair,
            Err(e) => {
                tracing::error!("Failed to create filesystem watcher: {e}");
                return;
            }
        };

        // 3. 为每个已有文件夹注册监听
        for folder in &folders {
            let path = PathBuf::from(folder);
            if path.exists() {
                if let Err(e) = fs_watcher::watch_folder(&mut watcher, &path) {
                    tracing::warn!("Failed to watch folder {folder}: {e}");
                }
            }
        }

        // 4. 保存 watcher（必须在 spawn 前，确保其存活时间覆盖整个 app 生命周期）
        *self.watcher.lock().unwrap() = Some(watcher);

        // 5. 克隆后台线程所需的句柄
        let db = self.db.clone();
        let pipeline_opt = self.pipeline.lock().unwrap().clone();
        let revision = Arc::clone(&self.revision);
        let ocr = Arc::clone(&self.ocr);
        let sink: Arc<dyn crate::commands::scan::ScanSink> =
            Arc::new(crate::commands::scan::TauriScanSink(app));

        // 6. 后台线程：消费 FsChange 事件 → 更新 DB → 入队缩略图 → 通知前端
        std::thread::spawn(move || {
            handle_watch_events(rx, db, pipeline_opt, ocr, sink, revision);
        });

        tracing::info!("Filesystem watcher started for {} folder(s)", folders.len());
    }

    /// 停止文件系统监听（设置页关闭「实时监听文件变化」时调用）。
    ///
    /// 丢弃 watcher 后，事件通道关闭，后台消费线程会自行退出。
    pub fn stop_watcher(&self) {
        let mut lock = self.watcher.lock().unwrap();
        if lock.take().is_some() {
            tracing::info!("Filesystem watcher stopped");
        }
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

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let path = self.data_dir.join("settings.json");
        let raw = serde_json::to_string_pretty(settings)?;
        std::fs::write(&path, raw)?;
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
    /// 返回被移除的照片原文件路径列表，供调用方广播 library:changed 事件。
    ///
    /// BUGFIX: purge_old_trash 此前是死代码——DB 层实现存在但从未被任何调用方
    /// 触发，导致 README/CLAUDE.md 宣称的「30 天自动清除」从未真正发生，回收站
    /// 中过期照片会无限期保留（原文件 + 缩略图都占着磁盘空间）。
    pub fn run_trash_purge(&self) -> Vec<String> {
        let retention_days = self
            .load_settings()
            .recycle_bin_retention_days
            .clamp(1, 365);
        let expired = match self.photos.purge_old_trash(retention_days) {
            Ok(rows) => rows,
            Err(e) => {
                tracing::error!("Trash auto-purge: DB error: {e}");
                return Vec::new();
            }
        };
        if expired.is_empty() {
            return Vec::new();
        }
        let mut removed_paths = Vec::with_capacity(expired.len());
        for (photo_id, file_path, file_hash) in &expired {
            let path = std::path::Path::new(file_path.as_str());
            if path.exists() {
                if let Err(e) = std::fs::remove_file(path) {
                    tracing::warn!(
                        "Trash auto-purge: failed to delete file {}: {}",
                        file_path,
                        e
                    );
                }
            }
            self.remove_thumbnails(photo_id, file_hash);
            removed_paths.push(file_path.clone());
        }
        tracing::info!(
            "Trash auto-purge: removed {} expired photo(s)",
            expired.len()
        );
        removed_paths
    }
}

fn num_cpus() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
}

// ─────────────────────────────────────────────────────────
//  F-03：watcher 事件处理循环
// ─────────────────────────────────────────────────────────

/// 后台线程：阻塞等待 FsChange 事件，处理后通知前端
///
/// 事件处理策略：
///   Created  → EXIF 提取 → insert_batch → enqueue thumbnail (Low)
///   Modified → update_metadata（仅元数据，不重生成缩略图）
///   Removed  → mark_missing（软删）
///
/// 每批次处理完毕统一发送一次 library:changed，避免事件风暴。
/// payload 携带路径数组（与前端 LibraryChangedPayload 类型对齐）。
///
/// 事件经 `sink` 发出、OCR 开关读取 `ocr`，不依赖 Tauri 运行时，
/// 因此可以在基准与集成测试中直接驱动。
pub fn handle_watch_events(
    rx: std::sync::mpsc::Receiver<Vec<crate::scanner::watcher::FsChange>>,
    db: DbPool,
    pipeline: Option<Arc<ThumbnailPipeline>>,
    ocr: Arc<crate::ocr::scheduler::OcrRuntime>,
    sink: Arc<dyn crate::commands::scan::ScanSink>,
    revision: Arc<AtomicU64>,
) {
    use crate::db::photo as photo_db;
    use crate::metadata::{exif as exif_meta, hasher};
    use crate::scanner::watcher::FsChange;
    use crate::thumbnail::pipeline::{PipelineTask, Priority};

    for changes in &rx {
        let mut added_paths: Vec<String> = Vec::new();
        let mut modified_paths: Vec<String> = Vec::new();
        let mut removed_paths: Vec<String> = Vec::new();

        for change in changes {
            match change {
                // ── 新文件：插入 DB + 入队缩略图 ──
                FsChange::Created(path) => {
                    let file_path = path.to_string_lossy().to_string();

                    // 通过 DB 查找该文件所属的 watched_folder
                    let folder_path = match find_folder_for_path(&db, &path) {
                        Some(fp) => fp,
                        None => {
                            tracing::debug!("Watcher: no folder found for {file_path}, skipping");
                            continue;
                        }
                    };

                    // 文件元数据
                    let file_size = std::fs::metadata(&path)
                        .map(|m| m.len() as i64)
                        .unwrap_or(0);
                    let modified_at = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .map(|t| {
                            let dt: chrono::DateTime<chrono::Utc> = t.into();
                            dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
                        })
                        .unwrap_or_else(|_| {
                            chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
                        });

                    // EXIF 提取（同步，此处已在独立线程中）
                    let mut exif = exif_meta::extract(&path).unwrap_or_default();
                    exif_meta::enrich_dimensions(&mut exif, &path);

                    // 哈希失败时不要伪造随机 hash：随机 hash 会让同一文件在
                    // 每次 watcher 事件中产生不同缩略图路径且无法去重。
                    // 空 hash 由 pipeline 跳过，后续扫描可重新计算。
                    let hash = hasher::hash_file(&path).unwrap_or_default();
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("unknown");
                    let created_at = exif.created_at.unwrap_or_else(|| modified_at.clone());
                    let file_name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_string();

                    let new_photo = photo_db::NewPhoto {
                        file_path: file_path.clone(),
                        file_name,
                        file_size,
                        file_hash: hash.clone(),
                        width: exif.width.unwrap_or(0) as i32,
                        height: exif.height.unwrap_or(0) as i32,
                        orientation: exif.orientation,
                        format: exif_meta::normalize_format(ext).to_string(),
                        created_at,
                        modified_at,
                        folder_path,
                        gps_lat: exif.gps_lat,
                        gps_lng: exif.gps_lng,
                        camera_make: exif.camera_make,
                        camera_model: exif.camera_model,
                        lens_model: exif.lens_model,
                        focal_length: exif.focal_length,
                        aperture: exif.aperture,
                        shutter_speed: exif.shutter_speed,
                        iso: exif.iso,
                        exposure_comp: exif.exposure_comp,
                    };

                    let conn = match db.get() {
                        Ok(c) => c,
                        Err(e) => {
                            tracing::error!("Watcher: DB pool error (Created): {e}");
                            continue;
                        }
                    };
                    match photo_db::insert_batch(&conn, &[new_photo]) {
                        Ok(n) if n > 0 => {
                            added_paths.push(file_path.clone());
                            tracing::info!("Watcher: new photo indexed — {file_path}");

                            // 查询刚插入的 photo_id，入队缩略图生成
                            if let Some(ref p) = pipeline {
                                if let Ok(Some(photo)) = photo_db::get_by_path(&conn, &file_path) {
                                    p.enqueue(PipelineTask {
                                        photo_id: photo.id,
                                        file_path: file_path.clone(),
                                        file_hash: hash,
                                        priority: Priority::Low,
                                        need_large: false,
                                        need_xl: false,
                                    });
                                }
                            }
                        }
                        Ok(_) => {
                            // INSERT OR IGNORE 跳过：文件已索引，或者之前被
                            // watcher 标记为缺失（磁盘暂时离线）而现在重新出现。
                            // 后者必须复活，否则照片会一直隐形到下次手动扫描。
                            match photo_db::reactivate_missing(&conn, &file_path) {
                                Ok(true) => {
                                    added_paths.push(file_path.clone());
                                    tracing::info!("Watcher: photo reactivated — {file_path}");
                                    if let Some(ref p) = pipeline {
                                        if let Ok(Some(photo)) =
                                            photo_db::get_by_path(&conn, &file_path)
                                        {
                                            p.enqueue(PipelineTask {
                                                photo_id: photo.id,
                                                file_path: file_path.clone(),
                                                file_hash: hash,
                                                priority: Priority::Low,
                                                need_large: false,
                                                need_xl: false,
                                            });
                                        }
                                    }
                                }
                                Ok(false) => {
                                    tracing::debug!("Watcher: file already indexed — {file_path}");
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        "Watcher: reactivate failed for {file_path}: {e}"
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            tracing::error!("Watcher: insert failed for {file_path}: {e}");
                        }
                    }
                }

                // ── 文件修改：更新元数据 ──
                FsChange::Modified(path) => {
                    let file_path = path.to_string_lossy().to_string();
                    let conn = match db.get() {
                        Ok(c) => c,
                        Err(e) => {
                            tracing::error!("Watcher: DB pool error (Modified): {e}");
                            continue;
                        }
                    };

                    // 只处理已索引的文件
                    if let Ok(Some(photo)) = photo_db::get_by_path(&conn, &file_path) {
                        let file_size = std::fs::metadata(&path)
                            .map(|m| m.len() as i64)
                            .unwrap_or(photo.file_size);
                        let modified_at = std::fs::metadata(&path)
                            .and_then(|m| m.modified())
                            .map(|t| {
                                let dt: chrono::DateTime<chrono::Utc> = t.into();
                                dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
                            })
                            .unwrap_or(photo.modified_at.clone());

                        // 仅当 mtime 或 size 有变化时才重新提取 EXIF
                        if modified_at != photo.modified_at || file_size != photo.file_size {
                            let mut exif = exif_meta::extract(&path).unwrap_or_default();
                            exif_meta::enrich_dimensions(&mut exif, &path);
                            let hash = hasher::hash_file(&path).unwrap_or(photo.file_hash.clone());
                            let content_changed = hash != photo.file_hash;
                            let ext = path
                                .extension()
                                .and_then(|e| e.to_str())
                                .unwrap_or("unknown");

                            let updated = photo_db::NewPhoto {
                                file_path: file_path.clone(),
                                file_name: photo.file_name.clone(),
                                file_size,
                                file_hash: hash.clone(),
                                width: exif.width.unwrap_or(photo.width as u32) as i32,
                                height: exif.height.unwrap_or(photo.height as u32) as i32,
                                orientation: exif.orientation,
                                format: exif_meta::normalize_format(ext).to_string(),
                                created_at: exif.created_at.unwrap_or(photo.created_at),
                                modified_at: modified_at.clone(),
                                folder_path: photo.folder_path,
                                gps_lat: exif.gps_lat.or(photo.gps_lat),
                                gps_lng: exif.gps_lng.or(photo.gps_lng),
                                camera_make: exif.camera_make.or(photo.camera_make),
                                camera_model: exif.camera_model.or(photo.camera_model),
                                lens_model: exif.lens_model.or(photo.lens_model),
                                focal_length: exif.focal_length.or(photo.focal_length),
                                aperture: exif.aperture.or(photo.aperture),
                                shutter_speed: exif.shutter_speed.or(photo.shutter_speed),
                                iso: exif.iso.or(photo.iso),
                                exposure_comp: exif.exposure_comp.or(photo.exposure_comp),
                            };

                            if content_changed {
                                if photo_db::update_metadata(&conn, &file_path, &updated)
                                    .unwrap_or(false)
                                {
                                    modified_paths.push(file_path.clone());
                                    tracing::info!("Watcher: metadata updated — {file_path}");

                                    // 内容变化 → 旧缩略图已失效（update_metadata 会清空
                                    // thumbnail_s/m/l），重新入队生成。
                                    if let Some(ref pipeline) = pipeline {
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
                            } else {
                                // 只有 mtime/size 变化、内容哈希未变：仅刷新统计，
                                // 不重建缩略图、不触发 modified 事件。
                                let _ = photo_db::refresh_file_stats(
                                    &conn,
                                    &[(file_path.clone(), file_size, modified_at)],
                                );
                            }
                        }
                    }
                }

                // ── 文件删除：软删 ──
                FsChange::Removed(path) => {
                    let file_path = path.to_string_lossy().to_string();
                    let conn = match db.get() {
                        Ok(c) => c,
                        Err(e) => {
                            tracing::error!("Watcher: DB pool error (Removed): {e}");
                            continue;
                        }
                    };
                    if let Ok(()) = photo_db::mark_missing(&conn, &file_path) {
                        removed_paths.push(file_path.clone());
                        tracing::info!("Watcher: file removed — {file_path}");
                    }
                }
            }
        }

        // OCR：启用时为新增/内容变化的照片入队（与扫描路径同一份队列逻辑）。
        if (!added_paths.is_empty() || !modified_paths.is_empty()) && ocr.is_enabled() {
            let mut paths = added_paths.clone();
            paths.extend(modified_paths.iter().cloned());
            if let Ok(conn) = db.get() {
                if let Err(e) = crate::ocr::queue::enqueue_paths(&conn, &paths) {
                    tracing::warn!("Watcher: OCR enqueue failed: {e}");
                }
            }
        }

        // ── 批次结束：一次性通知前端刷新（避免多次 invalidate）──
        if !added_paths.is_empty() || !modified_paths.is_empty() || !removed_paths.is_empty() {
            let revision = revision.fetch_add(1, Ordering::SeqCst) + 1;
            store_revision(&db, revision);
            let mut change = crate::commands::scan::LibraryChange::default();
            for path in added_paths {
                change.push_added(path);
            }
            for path in modified_paths {
                change.push_modified(path);
            }
            for path in removed_paths {
                change.push_removed(path);
            }
            sink.library_changed(&change, revision);
        }
    }

    tracing::info!("Filesystem watcher event loop exited");
}

// ─────────────────────────────────────────────────────────
//  工具：查找文件所属 watched_folder
// ─────────────────────────────────────────────────────────

/// 从 DB watched_folders 中找到匹配文件路径的最长前缀文件夹
///
/// 例：watched_folders = ["/photos", "/photos/vacation"]
///     path = "/photos/vacation/img.jpg" → "/photos/vacation"（最长匹配）
pub fn find_folder_for_path(db: &DbPool, path: &std::path::Path) -> Option<String> {
    let file_path = path.to_string_lossy().to_string();
    // 统一路径分隔符（Windows 兼容）
    let file_path_norm = file_path.replace('\\', "/");

    let conn = db.get().ok()?;
    let mut stmt = conn.prepare("SELECT path FROM watched_folders").ok()?;
    let folders: Vec<String> = stmt
        .query_map([], |row: &rusqlite::Row<'_>| row.get::<_, String>(0))
        .ok()?
        .filter_map(|r: rusqlite::Result<String>| r.ok())
        .collect();

    // 找最长匹配前缀（处理嵌套监听文件夹场景）
    folders
        .into_iter()
        .filter(|folder: &String| {
            let folder_norm = folder.replace('\\', "/");
            file_path_norm.starts_with(&folder_norm)
        })
        .max_by_key(|folder: &String| folder.len())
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
            preload_thumbnails: true,
            thumbnail_backfill_on_startup: true,
            ocr_enabled: false,
            ocr_max_image_side: 2048,
        }
    }
}
