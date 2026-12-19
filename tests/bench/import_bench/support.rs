//! 基准与生产代码之间的支撑代码：连接池、事件出口、sidecar 运行时。

use light_album_lib::commands::scan::{ScanProgress, ScanSink};
use light_album_lib::thumbnail::pipeline::ThumbnailSink;
use rusqlite::Connection;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub type DbPool = r2d2::Pool<r2d2_sqlite::SqliteConnectionManager>;

/// 与 `state.rs` 的 `ConnCustomizer` 完全相同的每连接 PRAGMA，
/// 让基准看到的数据库行为与生产一致。
#[derive(Debug)]
struct ConnCustomizer;

impl r2d2::CustomizeConnection<Connection, rusqlite::Error> for ConnCustomizer {
    fn on_acquire(&self, conn: &mut Connection) -> rusqlite::Result<()> {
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

/// 按生产配置（max 5、按需建连、10 秒超时）打开连接池，并执行迁移。
pub fn open_pool(db_path: &Path) -> Result<DbPool, String> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let manager = r2d2_sqlite::SqliteConnectionManager::file(db_path);
    let pool = r2d2::Pool::builder()
        .max_size(5)
        .min_idle(Some(0))
        .connection_timeout(Duration::from_secs(10))
        .connection_customizer(Box::new(ConnCustomizer))
        .build(manager)
        .map_err(|e| format!("open pool: {e}"))?;
    let conn = pool.get().map_err(|e| e.to_string())?;
    light_album_lib::db::schema::run_migrations(&conn, db_path)
        .map_err(|e| format!("migrations: {e}"))?;
    Ok(pool)
}

/// 执行一条返回单个整数的查询。
pub fn scalar(pool: &DbPool, sql: &str) -> i64 {
    let conn = pool.get().expect("db connection");
    conn.query_row(sql, [], |row| row.get::<_, i64>(0))
        .unwrap_or(-1)
}

/// 执行一条带两个字符串参数、返回单个整数的查询。
pub fn scalar2(pool: &DbPool, sql: &str, a: &str, b: &str) -> i64 {
    let conn = pool.get().expect("db connection");
    conn.query_row(sql, rusqlite::params![a, b], |row| row.get::<_, i64>(0))
        .unwrap_or(-1)
}

/// 执行一条返回 (文本, 整数) 两列的分组统计查询。
pub fn text_counts(pool: &DbPool, sql: &str) -> Vec<(String, i64)> {
    let Ok(conn) = pool.get() else {
        return Vec::new();
    };
    let Ok(mut stmt) = conn.prepare(sql) else {
        return Vec::new();
    };
    stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })
    .map(|rows| rows.filter_map(|row| row.ok()).collect())
    .unwrap_or_default()
}

/// 删除数据库文件及其 WAL / SHM 伴生文件。
pub fn remove_db(db_path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", db_path.display(), suffix));
    }
}

// ─────────────────────────────────────────────────────────
//  事件出口
// ─────────────────────────────────────────────────────────

#[derive(Debug, Default)]
pub struct SinkCounters {
    pub progress: AtomicU64,
    pub walk_errors: AtomicU64,
    pub completed: AtomicU64,
    pub library_changed: AtomicU64,
    pub added_paths: AtomicU64,
    pub modified_paths: AtomicU64,
    pub removed_paths: AtomicU64,
    pub revisions: AtomicU64,
    /// 发出事件的 JSON 字节数（与生产 `app.emit` 的序列化成本一致，不含 IPC 传输）。
    pub payload_bytes: AtomicU64,
    pub thumbs_ready: AtomicU64,
    pub thumbs_failed: AtomicU64,
    /// 最初的几条缩略图失败原因（`照片 id 尺寸: 错误`），只保留前 8 条。
    pub thumb_errors: Mutex<Vec<String>>,
    /// 最初的几条遍历错误（`路径: 错误`），只保留前 8 条。
    pub walk_error_samples: Mutex<Vec<String>>,
}

fn push_sample(samples: &Mutex<Vec<String>>, text: String) {
    let mut samples = samples.lock().unwrap_or_else(|e| e.into_inner());
    if samples.len() < 8 {
        samples.push(text);
    }
}

/// 内存事件出口：按生产实现的方式构造并序列化载荷，但不经过 IPC。
#[derive(Clone, Default)]
pub struct CountingSink(pub Arc<SinkCounters>);

impl CountingSink {
    fn count(&self) -> &SinkCounters {
        &self.0
    }
}

impl ScanSink for CountingSink {
    fn progress(&self, progress: &ScanProgress) {
        if let Ok(bytes) = serde_json::to_vec(progress) {
            self.count()
                .payload_bytes
                .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        }
        self.count().progress.fetch_add(1, Ordering::Relaxed);
    }

    fn walk_error(&self, path: &str, error: &str) {
        self.count().walk_errors.fetch_add(1, Ordering::Relaxed);
        push_sample(&self.count().walk_error_samples, format!("{path}: {error}"));
    }

    fn completed(
        &self,
        _folder: &str,
        _total_new: u64,
        _total_updated: u64,
        _duration_ms: u64,
        _revision: u64,
    ) {
        self.count().completed.fetch_add(1, Ordering::Relaxed);
    }

    fn library_changed(
        &self,
        added: &[String],
        modified: &[String],
        removed: &[String],
        revision: u64,
    ) {
        let payload = serde_json::json!({
            "added":    added,
            "modified": modified,
            "removed":  removed,
            "revision": revision,
        });
        let bytes = serde_json::to_vec(&payload)
            .map(|b| b.len() as u64)
            .unwrap_or(0);
        let c = self.count();
        c.payload_bytes.fetch_add(bytes, Ordering::Relaxed);
        c.added_paths
            .fetch_add(added.len() as u64, Ordering::Relaxed);
        c.modified_paths
            .fetch_add(modified.len() as u64, Ordering::Relaxed);
        c.removed_paths
            .fetch_add(removed.len() as u64, Ordering::Relaxed);
        c.library_changed.fetch_add(1, Ordering::Relaxed);
        c.revisions.store(revision, Ordering::Relaxed);
    }
}

impl ThumbnailSink for CountingSink {
    fn ready(&self, _photo_id: &str, _size: &str) {
        self.count().thumbs_ready.fetch_add(1, Ordering::Relaxed);
    }

    fn failed(&self, photo_id: &str, size: &str, error: &str) {
        self.count().thumbs_failed.fetch_add(1, Ordering::Relaxed);
        push_sample(
            &self.count().thumb_errors,
            format!("{photo_id} {size}: {error}"),
        );
    }
}

// ─────────────────────────────────────────────────────────
//  Sidecar 运行时
// ─────────────────────────────────────────────────────────

fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// 把已打包的 sidecar 与 Sharp 运行时放到数据目录，供缩略图基准处理 HEIC / AVIF。
/// `binaries_dir` 通常是 `src-tauri/binaries`。找不到时返回 `false`，相关任务会按
/// 生产代码的路径失败（计入 failures）。
pub fn stage_sidecar(data_dir: &Path, binaries_dir: &Path) -> bool {
    // 打包文件名（tauri externalBin 的 target 三元组后缀）→ 暂存后的名字，
    // 与 `sidecar::sidecar_binary_path` 在数据目录里查找的文件名一致。
    let (bundled, staged) = if cfg!(windows) {
        (
            "sharp-worker-x86_64-pc-windows-msvc.exe",
            "sharp-worker.exe",
        )
    } else if cfg!(target_os = "macos") {
        ("sharp-worker-aarch64-apple-darwin", "sharp-worker")
    } else {
        ("sharp-worker-x86_64-unknown-linux-gnu", "sharp-worker")
    };
    let exe = binaries_dir.join(bundled);
    let sharp = binaries_dir.join("sharp");
    if !exe.is_file() || !sharp.is_dir() {
        return false;
    }
    let staged_exe = data_dir.join(staged);

    // 版本变化时重新暂存；否则复用。
    let up_to_date = staged_exe
        .metadata()
        .ok()
        .zip(exe.metadata().ok())
        .is_some_and(|(a, b)| a.len() == b.len())
        && data_dir.join("sharp").join("build").is_dir();
    if up_to_date {
        return true;
    }
    let _ = std::fs::remove_file(&staged_exe);
    let _ = std::fs::remove_dir_all(data_dir.join("sharp"));
    std::fs::copy(&exe, &staged_exe).is_ok()
        && copy_dir_all(&sharp, &data_dir.join("sharp")).is_ok()
}
