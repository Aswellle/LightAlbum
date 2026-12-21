// src-tauri/src/commands/library.rs
//
// 图库同步状态查询。
//
// `revision` 由所有会改变图库数据的批次推进（扫描、watcher、照片写操作、
// 文件夹移除、回收站清理）。前端启动时对比本地保存的 revision；不一致
// 说明应用关闭期间发生了未被前端观察到的变化，需要重新拉取当前视图。

use crate::error::AppError;
use crate::state::AppState;
use serde::Serialize;
use tauri::State;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibrarySyncSnapshot {
    pub revision: u64,
    pub photo_count: i64,
    pub deleted_count: i64,
    pub last_scan_at: Option<String>,
}

/// Return the current library revision plus a lightweight count snapshot.
///
/// Used at startup (and after HMR remounts) to reconcile a client that may
/// have missed events while the frontend was not listening.
#[tauri::command]
pub async fn library_get_sync_state(
    state: State<'_, AppState>,
) -> Result<LibrarySyncSnapshot, AppError> {
    let conn = state.conn()?;
    // 所有计数与 revision 在同一个读事务快照里取出，避免并发扫描/删除时
    // 返回「新 revision + 旧计数」的不一致快照。
    let tx = conn.unchecked_transaction()?;

    // 与前端常规视图保持一致：私密相册照片不计入同步快照。
    let photo_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM photos p WHERE p.is_deleted = 0 \
         AND NOT EXISTS ( \
             SELECT 1 FROM album_photos ap \
             INNER JOIN albums a ON a.id = ap.album_id \
             WHERE ap.photo_id = p.id AND COALESCE(a.is_private, 0) = 1 \
         )",
        [],
        |row| row.get(0),
    )?;
    // D-04：回收站计数只统计用户主动删除的行（deleted_at 非空），
    // 与 photos_list 的回收站筛选保持一致；watcher 标记缺失的照片不计入。
    let deleted_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM photos p WHERE p.is_deleted = 1 AND p.deleted_at IS NOT NULL \
         AND NOT EXISTS ( \
             SELECT 1 FROM album_photos ap \
             INNER JOIN albums a ON a.id = ap.album_id \
             WHERE ap.photo_id = p.id AND COALESCE(a.is_private, 0) = 1 \
         )",
        [],
        |row| row.get(0),
    )?;
    let last_scan_at: Option<String> =
        tx.query_row("SELECT MAX(last_scan_at) FROM watched_folders", [], |row| {
            row.get(0)
        })?;
    let persisted_revision: Option<String> = tx
        .query_row(
            "SELECT value FROM library_meta WHERE key = 'revision'",
            [],
            |row| row.get(0),
        )
        .ok();
    let revision = persisted_revision
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or_else(|| state.current_revision());
    tx.commit()?;

    Ok(LibrarySyncSnapshot {
        revision,
        photo_count,
        deleted_count,
        last_scan_at,
    })
}
