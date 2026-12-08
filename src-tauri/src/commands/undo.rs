// src-tauri/src/commands/undo.rs
use crate::error::AppError;
use crate::state::AppState;
use tauri::{AppHandle, Emitter, State};

/// Pop the most recent undo entry and replay it in reverse.
///
/// Supported actions: `photo_delete`, `favorite_set`, `favorite_batch`, `album_photos_add`.
/// Returns `{ undoId, action, reversed, detail }` on success.
/// Returns `UNDO_EMPTY` if the undo log is empty.
#[tauri::command]
pub async fn undo_last(
    session_token: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, AppError> {
    let entry = state.undo.pop_last()?.ok_or_else(|| AppError::UndoEmpty)?;

    // SEC-H3: 撤销可能把照片移出私密相册或恢复其状态；没有有效令牌时
    // 拒绝执行并保留日志，避免一次 Ctrl+Z 绕过相册密码。
    {
        let conn = state.conn()?;
        if let Err(e) = crate::auth::access::ensure_undo_access(
            &conn,
            state.hmac_secret.as_slice(),
            &entry.action,
            &entry.payload,
            session_token.as_deref(),
        ) {
            if let Err(restore_err) = state.undo.record(&entry.action, &entry.payload) {
                tracing::warn!("Failed to restore undo entry after auth error: {restore_err}");
            }
            return Err(e);
        }
    }

    // 撤销失败时把记录放回日志，否则一次数据库/IO 抖动就会永久丢掉
    // 用户的撤销机会。放回后仍是最新一条，可以直接重试。
    let reversed = match apply_undo(&state, &entry.action, &entry.payload).await {
        Ok(reversed) => reversed,
        Err(e) => {
            if let Err(restore_err) = state.undo.record(&entry.action, &entry.payload) {
                tracing::warn!("Failed to restore undo entry after error: {restore_err}");
            }
            return Err(e);
        }
    };

    // 撤销会改变照片/相册数据，必须推进 revision 并通知前端。
    // 事件本身不携带路径（撤销可能涉及多张照片），前端据此整体刷新。
    let revision = state.bump_revision();
    let _ = app.emit(
        "library:changed",
        serde_json::json!({
            "added":    [],
            "modified": [],
            "removed":  [],
            "revision": revision,
        }),
    );

    Ok(serde_json::json!({
        "undoId":   entry.id,
        "action":   entry.action,
        "reversed": reversed,
        "detail":   entry.payload,
    }))
}

async fn apply_undo(state: &AppState, action: &str, payload: &str) -> Result<bool, AppError> {
    let v: serde_json::Value = serde_json::from_str(payload)
        .map_err(|e| AppError::Other(format!("undo parse error: {e}")))?;

    match action {
        "photo_delete" => {
            let ids: Vec<String> = serde_json::from_value(v["ids"].clone())
                .map_err(|e| AppError::Other(e.to_string()))?;
            state.photos.restore(&ids)?;
            Ok(true)
        }
        "favorite_set" => {
            let id: String = serde_json::from_value(v["id"].clone())
                .map_err(|e| AppError::Other(e.to_string()))?;
            let old: bool = v["old_value"]
                .as_bool()
                .ok_or_else(|| AppError::Other("undo payload missing 'old_value'".into()))?;
            state.photos.set_favorite(&id, old)?;
            Ok(true)
        }
        "favorite_batch" => {
            let old_values = v["old_values"]
                .as_object()
                .ok_or_else(|| AppError::Other("invalid undo payload".into()))?;
            // 按目标值分组，用 set_favorite_batch 批量更新（最多 2 次事务，而非 N 次）
            let mut ids_true: Vec<String> = Vec::new();
            let mut ids_false: Vec<String> = Vec::new();
            for (id, val) in old_values {
                match val.as_bool() {
                    Some(true) => ids_true.push(id.clone()),
                    Some(false) => ids_false.push(id.clone()),
                    None => {
                        return Err(AppError::Other(format!(
                            "invalid bool in favorite_batch undo for id={id}"
                        )))
                    }
                }
            }
            if !ids_true.is_empty() {
                state.photos.set_favorite_batch(&ids_true, true)?;
            }
            if !ids_false.is_empty() {
                state.photos.set_favorite_batch(&ids_false, false)?;
            }
            Ok(true)
        }
        "album_photos_add" => {
            let album_id: String = serde_json::from_value(v["album_id"].clone())
                .map_err(|e| AppError::Other(e.to_string()))?;
            let photo_ids: Vec<String> = serde_json::from_value(v["photo_ids"].clone())
                .map_err(|e| AppError::Other(e.to_string()))?;
            state.albums.remove_photos(&album_id, &photo_ids)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}
