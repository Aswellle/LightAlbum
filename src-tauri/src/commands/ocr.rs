// src-tauri/src/commands/ocr.rs
//
// OCR 图片文字搜索的 IPC 命令。
//
// 命令按「状态 / 开关 / 模型 / 队列 / 片段」分组；所有命令只接受
// 结构化参数，不接受任意模型路径或文件路径。

use std::sync::Arc;

use tauri::{AppHandle, Emitter, State};

use crate::error::{AppError, Result};
use crate::ocr::models;
use crate::ocr::queue;
use crate::ocr::scheduler::{self, ModelState, OcrStatus};
use crate::ocr::search::{self, OcrSnippet};
use crate::state::AppState;

#[tauri::command]
pub async fn ocr_status(state: State<'_, AppState>) -> Result<OcrStatus> {
    Ok(scheduler::snapshot(&state.ocr, &state.db))
}

/// 启用/停用 OCR。`backfill` 仅在启用时有效：
/// true = 为已有图库入队，false = 只处理此后的新增/变化照片。
#[tauri::command]
pub async fn ocr_set_enabled(
    enabled: bool,
    backfill: bool,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<OcrStatus> {
    {
        let _guard = state.settings_lock.lock().unwrap();
        let mut settings = state.load_settings();
        if settings.ocr_enabled != enabled {
            settings.ocr_enabled = enabled;
            state.save_settings(&settings)?;
        }
    }
    state.ocr.set_enabled(enabled);

    if enabled {
        let conn = state.conn()?;
        // 清理 OCR 关闭期间被移入私密相册的照片可能遗留的文字索引。
        queue::prune_private(&conn)?;
        if backfill {
            queue::enqueue_all(&conn)?;
        }
    }
    let status = scheduler::snapshot(&state.ocr, &state.db);
    let _ = app.emit("ocr:status", status.clone());
    Ok(status)
}

#[tauri::command]
pub async fn ocr_pause(
    paused: bool,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<OcrStatus> {
    state.ocr.set_paused(paused);
    let status = scheduler::snapshot(&state.ocr, &state.db);
    let _ = app.emit("ocr:status", status.clone());
    Ok(status)
}

/// 下载并安装本地模型。完成后调度器会自动加载引擎。
#[tauri::command]
pub async fn ocr_download_model(app: AppHandle, state: State<'_, AppState>) -> Result<OcrStatus> {
    {
        let current = state.ocr.model_state();
        if matches!(current, ModelState::Downloading { .. }) {
            return Ok(scheduler::snapshot(&state.ocr, &state.db));
        }
    }
    let data_dir = state.data_dir.clone();
    let runtime = Arc::clone(&state.ocr);
    let app_thread = app.clone();

    std::thread::Builder::new()
        .name("ocr-model-download".into())
        .spawn(move || {
            runtime.set_model_state(ModelState::Downloading {
                downloaded: 0,
                total: models::TOTAL_DOWNLOAD_BYTES,
            });
            let mut last_emit = std::time::Instant::now() - std::time::Duration::from_secs(10);
            let result = models::download_and_install(&data_dir, |downloaded, total| {
                runtime.set_model_state(ModelState::Downloading { downloaded, total });
                if last_emit.elapsed() >= std::time::Duration::from_millis(500) {
                    last_emit = std::time::Instant::now();
                    let status = scheduler::snapshot(&runtime, &data_dir_pool(&app_thread));
                    let _ = app_thread.emit("ocr:status", status);
                }
            });
            match result {
                Ok(_) => {
                    // 让调度器重新加载新模型。
                    runtime.set_model_state(ModelState::Installed);
                    runtime.set_enabled(runtime.is_enabled());
                }
                Err(e) => {
                    tracing::warn!("OCR model download failed: {e}");
                    runtime.set_model_state(ModelState::Error {
                        message: e.to_string(),
                    });
                }
            }
            let status = scheduler::snapshot(&runtime, &data_dir_pool(&app_thread));
            let _ = app_thread.emit("ocr:status", status);
        })
        .map_err(|e| AppError::Other(format!("OCR_MODEL_DOWNLOAD: {e}")))?;

    Ok(scheduler::snapshot(&state.ocr, &state.db))
}

fn data_dir_pool(app: &AppHandle) -> crate::state::DbPool {
    use tauri::Manager;
    app.state::<AppState>().db.clone()
}

#[tauri::command]
pub async fn ocr_retry_failed(app: AppHandle, state: State<'_, AppState>) -> Result<OcrStatus> {
    let conn = state.conn()?;
    queue::retry_failed(&conn)?;
    let status = scheduler::snapshot(&state.ocr, &state.db);
    let _ = app.emit("ocr:status", status.clone());
    Ok(status)
}

/// 清空并重建整个 OCR 索引（只收录非私密照片）。
#[tauri::command]
pub async fn ocr_rebuild_index(app: AppHandle, state: State<'_, AppState>) -> Result<OcrStatus> {
    let conn = state.conn()?;
    queue::clear(&conn)?;
    queue::enqueue_all(&conn)?;
    let status = scheduler::snapshot(&state.ocr, &state.db);
    let _ = app.emit("ocr:status", status.clone());
    Ok(status)
}

#[tauri::command]
pub async fn ocr_clear_index(app: AppHandle, state: State<'_, AppState>) -> Result<OcrStatus> {
    let conn = state.conn()?;
    queue::clear(&conn)?;
    let status = scheduler::snapshot(&state.ocr, &state.db);
    let _ = app.emit("ocr:status", status.clone());
    Ok(status)
}

/// OCR 搜索建议：直接返回命中照片的文字片段。
#[tauri::command]
pub async fn ocr_suggestions(
    query: String,
    limit: Option<u32>,
    state: State<'_, AppState>,
) -> Result<Vec<OcrSnippet>> {
    let conn = state.conn()?;
    search::suggestions(&conn, &query, limit.unwrap_or(5) as usize)
}

/// 为少量命中照片生成文字片段（前端搜索下拉使用）。
#[tauri::command]
pub async fn ocr_search_snippets(
    query: String,
    photo_ids: Vec<String>,
    limit: Option<u32>,
    state: State<'_, AppState>,
) -> Result<Vec<OcrSnippet>> {
    let conn = state.conn()?;
    search::snippets(&conn, &query, &photo_ids, limit.unwrap_or(5) as usize)
}
