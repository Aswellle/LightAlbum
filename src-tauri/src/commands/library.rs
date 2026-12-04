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

    let photo_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM photos WHERE is_deleted = 0",
        [],
        |row| row.get(0),
    )?;
    let deleted_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM photos WHERE is_deleted = 1",
        [],
        |row| row.get(0),
    )?;
    let last_scan_at: Option<String> =
        conn.query_row("SELECT MAX(last_scan_at) FROM watched_folders", [], |row| {
            row.get(0)
        })?;

    Ok(LibrarySyncSnapshot {
        revision: state.current_revision(),
        photo_count,
        deleted_count,
        last_scan_at,
    })
}
