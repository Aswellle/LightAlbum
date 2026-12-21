// src-tauri/src/lib.rs
//
// Tauri 应用入口（v2 — 新增回收站/私密相册命令）
//
// v2 新增命令注册：
//   photos_purge_data     — 从程序中清除（不删磁盘文件）
//   albums_list_all       — 含私密相册的全量列表
//   album_create_private  — 创建私密相册
//   album_set_private     — 设置/取消私密状态
//   album_verify_password — 验证私密相册密码
//
// Phase-B 新增命令注册（M-12 标签系统）：
// Phase-D 新增命令注册（M-11 批量操作）：
//   photos_favorite_batch — 批量收藏（单条原子 undo_log，支持 Ctrl+Z 回滚整批）
//   tags_list          — 列出所有标签
//   tags_create        — 创建标签
//   tags_delete        — 删除标签
//   photo_tags_get     — 获取照片标签
//   photo_tags_add     — 为照片添加标签
//   photo_tags_remove  — 从照片移除标签

pub mod auth;
pub mod commands;
pub mod db;
pub mod error;
pub mod folder_grant;
pub mod log_bridge;
pub mod mem_budget;
pub mod metadata;
pub mod ocr;
pub mod photo_asset;
pub mod query;
pub mod scanner;
pub mod state;
pub mod thumbnail;

use state::AppState;
use tauri::{Emitter, Manager};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "light_album=info,warn".into()),
        )
        .init();
    // 只接了 log 的依赖库（notify 等）报的错也进 tracing：notify 在 Windows 上通知缓冲
    // 区溢出之后会悄悄注销那一个监听，只写一条 log::error!。
    log_bridge::install();

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .manage(AppState::new().expect("Failed to initialize AppState"));

    // S-01：照片与缩略图改走资源级鉴权的自定义协议，不再用 asset: 的路径授权。
    let builder = photo_asset::register(builder);

    builder
        .invoke_handler(tauri::generate_handler![
            // ── 扫描 ──────────────────────────────────────
            commands::scan::import_pick_folder,
            commands::scan::import_scan,
            commands::scan::import_scan_cancel,
            commands::scan::import_scan_status,
            commands::scan::folders_list,
            commands::scan::folders_remove,
            // ── 图库同步 ──────────────────────────────────
            commands::library::library_get_sync_state,
            // ── 照片查询 ──────────────────────────────────
            commands::photo::photos_list,
            commands::photo::photos_get,
            commands::photo::photos_get_batch,
            commands::photo::photos_resolve_paths,
            // ── 照片修改 ──────────────────────────────────
            commands::photo::photos_update,
            commands::photo::photos_favorite,
            commands::photo::photos_favorite_batch, // Phase-D：批量收藏（原子 undo_log）
            commands::photo::photos_delete,
            commands::photo::photos_restore,
            commands::photo::photos_purge,
            commands::photo::photos_purge_data, // v2 新增：仅从程序清除，不删磁盘文件
            commands::export::export_pick_folder, // 导出目录选择（原生对话框 + 一次性凭证）
            commands::export::photos_export,    // 导出为 JPEG/PNG（HEIC/RAW 转码）
            // ── 搜索 ──────────────────────────────────────
            commands::photo::search_photos,
            commands::photo::search_suggestions,
            commands::photo::search_stats,
            // ── 缩略图 ────────────────────────────────────
            commands::thumbnail::thumbnail_get_path,
            commands::thumbnail::thumbnail_request,
            commands::thumbnail::photo_asset_url,
            // ── 相册 ──────────────────────────────────────
            commands::album::albums_list,
            commands::album::albums_list_all, // v2 新增：含私密相册
            commands::album::albums_get,
            commands::album::albums_create,
            commands::album::albums_update,
            commands::album::albums_delete,
            commands::album::album_photos_list,
            commands::album::album_photos_add,
            commands::album::album_photos_remove,
            commands::album::album_photos_reorder,
            commands::album::album_create_private,  // v2 新增
            commands::album::album_set_private,     // v2 新增
            commands::album::album_verify_password, // v2 新增；SEC-H3：返回 HMAC token
            commands::album::album_check_token,     // SEC-H3 新增：验证 token 是否有效
            commands::album::album_lock_session,    // 离开/锁定私密相册时作废资源能力 URL
            // ── 标签（Phase-B M-12）──────────────────────
            commands::tag::tags_list,
            commands::tag::tags_create,
            commands::tag::tags_delete,
            commands::tag::photo_tags_get,
            commands::tag::photo_tags_add,
            commands::tag::photo_tags_remove,
            // ── OCR 图片文字搜索 ──────────────────────────
            commands::ocr::ocr_status,
            commands::ocr::ocr_set_enabled,
            commands::ocr::ocr_pause,
            commands::ocr::ocr_download_model,
            commands::ocr::ocr_retry_failed,
            commands::ocr::ocr_rebuild_index,
            commands::ocr::ocr_clear_index,
            commands::ocr::ocr_suggestions,
            commands::ocr::ocr_search_snippets,
            // ── 设置 ──────────────────────────────────────
            commands::settings::settings_get,
            commands::settings::settings_update,
            commands::settings::storage_get_info,
            commands::settings::storage_clear_thumbnails,
            commands::settings::storage_open_data_dir,
            // ── 在资源管理器中显示 ────────────────────────
            commands::reveal::photos_reveal,
            // ── 撤销 ──────────────────────────────────────
            commands::undo::undo_last,
        ])
        .setup(|app| {
            let state_arc = app.state::<AppState>();

            state_arc.init_db().map_err(|e| {
                tracing::error!("DB init failed: {e}");
                e
            })?;

            // S-01: 照片与缩略图不再经过 asset 协议的路径授权。图库目录
            // 完全不在 asset scope 里，渲染进程只能通过 la-photo:// 的
            // 能力 URL 读取照片，且每次请求都会重新校验权限。

            // 安装版把 sharp/ 作为 bundle resource 打包；macOS/Linux 的
            // resources 不在 sidecar 旁边，SidecarHandle 会按需暂存到数据目录。
            if let Ok(resource_dir) = app.path().resource_dir() {
                state_arc
                    .sidecar
                    .lock()
                    .unwrap()
                    .set_resource_dir(resource_dir);
            }
            // sidecar 空闲回收：空闲超过 30 秒就结束它，不等下一次请求。
            thumbnail::sidecar::spawn_reaper(std::sync::Arc::clone(&state_arc.sidecar));

            let startup_settings = state_arc.load_settings();

            state_arc.start_pipeline(app.handle().clone());
            if startup_settings.file_watcher_enabled {
                state_arc.start_watcher(app.handle().clone());
                // 应用没运行的这段时间里发生的变化没有事件可收。用户打开了这个
                // 开关就在启动时对账一次；离线的监听根由对账自己跳过并保留请求。
                // 现有的限频同样适用：它不会与随后到来的事件挤在一起。
                if startup_settings.reconcile_on_startup {
                    state_arc.request_startup_reconcile();
                }
            }

            // OCR 后台调度器：常驻线程，仅在用户启用且有模型时工作。
            // 上次进程中断留下的 processing 行由 start_scheduler 恢复。
            state_arc
                .ocr
                .set_max_image_side(startup_settings.ocr_max_image_side);
            crate::ocr::scheduler::start_scheduler(
                std::sync::Arc::clone(&state_arc.ocr),
                app.handle().clone(),
                state_arc.db.clone(),
                state_arc.data_dir.clone(),
                std::sync::Arc::clone(&state_arc.sidecar),
            );

            {
                let cache = std::sync::Arc::clone(&state_arc.cache);
                std::thread::spawn(move || thumbnail::cache::rebuild_usage(&cache));
            }

            if startup_settings.thumbnail_backfill_on_startup {
                let db = state_arc.db.clone();
                let pipeline: Option<std::sync::Arc<thumbnail::pipeline::ThumbnailPipeline>> =
                    state_arc.pipeline.lock().unwrap().clone();

                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    if let Some(ref p) = pipeline {
                        // 按页把整个图库里还没有缩略图的照片喂给后台队列。
                        p.start_backfill(&db);
                    }
                });
            }

            // BUGFIX: purge_old_trash existed in the DB layer but no caller ever invoked
            // it, so the advertised "30-day trash auto-purge" never actually ran — expired
            // photos (and their original + thumbnail files) accumulated on disk forever.
            // Run once shortly after startup, then every 24h for the life of the process.
            {
                let app_handle = app.handle().clone();
                std::thread::spawn(move || loop {
                    std::thread::sleep(std::time::Duration::from_secs(30));
                    let (removed, removed_private) =
                        app_handle.state::<AppState>().run_trash_purge();
                    // BUGFIX: purge mutates the library (rows + files), so the frontend
                    // must be told or TanStack Query (staleTime Infinity) and the
                    // entity/collection stores keep ghost entries for photos that no
                    // longer exist. Private photo paths/counts never enter the event;
                    // `refresh` asks the active view to refetch instead.
                    if !removed.is_empty() || removed_private {
                        let revision = app_handle.state::<AppState>().bump_revision();
                        let _ = app_handle.emit(
                            "library:changed",
                            serde_json::json!({
                                "added": [],
                                "modified": [],
                                "removed": removed,
                                "addedCount": 0,
                                "modifiedCount": 0,
                                "removedCount": removed.len(),
                                "refresh": removed_private,
                                "revision": revision,
                            }),
                        );
                    }
                    std::thread::sleep(std::time::Duration::from_secs(24 * 60 * 60));
                });
            }

            tracing::info!("LightAlbum started. Data: {}", state_arc.data_dir.display());
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Error while building LightAlbum")
        .run(|app_handle, event| {
            // 退出时把后台任务收住：正在进行的扫描在当前批次之后停下，
            // watcher 停止监听（丢弃后通道关闭，消费线程自行退出），缩略图
            // worker 与后台补全线程结束循环。
            if let tauri::RunEvent::Exit = event {
                let state = app_handle.state::<AppState>();
                state.cancel_scan(None);
                state.stop_watcher();
                let pipeline = state.pipeline.lock().unwrap().clone();
                if let Some(pipeline) = pipeline {
                    pipeline.stop();
                }
            }
        });
}
