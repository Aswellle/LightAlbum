// src-tauri/src/commands/settings.rs
//
// 设置相关 Tauri IPC 命令（v2 — 新增存储管理命令）
//
// v2 新增（替代前端 @tauri-apps/plugin-fs，修复 Vite 编译报错）：
//   storage_get_info         → 读取数据目录信息 + 缩略图缓存统计
//   storage_clear_thumbnails → 清空缩略图目录下所有文件
//   storage_open_data_dir    → 用系统文件管理器打开数据目录

use crate::error::AppError;
use crate::state::{AppSettings, AppState};
use serde::Serialize;
use tauri::{AppHandle, State};

// ─────────────────────────────────────────────────────────
//  settings_get
// ─────────────────────────────────────────────────────────

/// Return the current application settings loaded from disk (or defaults if no settings file exists).
#[tauri::command]
pub async fn settings_get(state: State<'_, AppState>) -> Result<AppSettings, AppError> {
    // 避免读到正在被 settings_update 截断写入的文件。
    let _guard = state.settings_lock.lock().unwrap();
    Ok(state.load_settings())
}

/// 应用设置后需要同步到运行时组件的副作用。
#[derive(Debug, Default, PartialEq)]
struct SettingsEffects {
    /// 新的缩略图缓存上限（字节）；只在数值变化时出现
    cache_limit_bytes: Option<u64>,
    /// 文件监听开关的新值；只在开关变化时出现
    watcher_enabled: Option<bool>,
}

/// 把 JSON patch 合并进 `current`，返回需要应用到运行时的副作用。
///
/// 所有数值字段都在这里夹取到安全范围；未知字段与非法枚举值直接忽略。
fn apply_settings_patch(current: &mut AppSettings, patch: &serde_json::Value) -> SettingsEffects {
    let mut effects = SettingsEffects::default();
    let Some(obj) = patch.as_object() else {
        return effects;
    };

    if let Some(v) = obj.get("theme").and_then(|v| v.as_str()) {
        if matches!(v, "light" | "dark" | "system") {
            current.theme = v.to_string();
        }
    }
    if let Some(v) = obj.get("gridDensity").and_then(|v| v.as_u64()) {
        current.grid_density = (v as u32).clamp(1, 4);
    }
    if let Some(v) = obj.get("sortBy").and_then(|v| v.as_str()) {
        let valid = ["created_at", "imported_at", "file_name", "file_size"];
        if valid.contains(&v) {
            current.sort_by = v.to_string();
        }
    }
    if let Some(v) = obj.get("sortAsc").and_then(|v| v.as_bool()) {
        current.sort_asc = v;
    }
    if let Some(v) = obj.get("sidebarWidth").and_then(|v| v.as_u64()) {
        current.sidebar_width = (v as u32).clamp(160, 320);
    }
    if let Some(v) = obj.get("autoHidePreviewUi").and_then(|v| v.as_bool()) {
        current.auto_hide_preview_ui = v;
    }
    if let Some(v) = obj.get("previewOnDoubleClick").and_then(|v| v.as_bool()) {
        current.preview_on_double_click = v;
    }
    if let Some(v) = obj.get("layoutMode").and_then(|v| v.as_str()) {
        if matches!(v, "grid" | "waterfall") {
            current.layout_mode = v.to_string();
        }
    }
    if let Some(v) = obj.get("confirmBeforeDelete").and_then(|v| v.as_bool()) {
        current.confirm_before_delete = v;
    }
    if let Some(v) = obj.get("recycleBinRetentionDays").and_then(|v| v.as_u64()) {
        current.recycle_bin_retention_days = (v as u32).clamp(1, 365);
    }
    if let Some(v) = obj.get("thumbnailCacheLimitMb").and_then(|v| v.as_u64()) {
        let mb = (v as u32).clamp(256, 102_400);
        if mb != current.thumbnail_cache_limit_mb {
            current.thumbnail_cache_limit_mb = mb;
            effects.cache_limit_bytes = Some(u64::from(mb) * 1024 * 1024);
        }
    }
    if let Some(v) = obj.get("thumbnailThreads").and_then(|v| v.as_u64()) {
        current.thumbnail_threads = (v as u32).clamp(0, 8);
    }
    if let Some(v) = obj.get("fileWatcherEnabled").and_then(|v| v.as_bool()) {
        if v != current.file_watcher_enabled {
            current.file_watcher_enabled = v;
            effects.watcher_enabled = Some(v);
        }
    }
    if let Some(v) = obj.get("preloadThumbnails").and_then(|v| v.as_bool()) {
        current.preload_thumbnails = v;
    }
    if let Some(v) = obj
        .get("thumbnailBackfillOnStartup")
        .and_then(|v| v.as_bool())
    {
        current.thumbnail_backfill_on_startup = v;
    }

    effects
}

// ─────────────────────────────────────────────────────────
//  settings_update
// ─────────────────────────────────────────────────────────

/// Patch application settings. Only recognized fields in the JSON object are applied;
/// unknown keys are silently ignored. Returns the full updated settings.
///
/// 部分设置会立即同步到运行时：缩略图缓存上限、文件监听开关。
/// 缩略图线程数与启动补全开关在下次启动时生效。
#[tauri::command]
pub async fn settings_update(
    settings: serde_json::Value,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<AppSettings, AppError> {
    // 不同组件（主题、排序、布局、设置页）会各自防抖保存；
    // 读-改-写必须在同一把锁内完成，否则并发请求会互相覆盖字段。
    let (current, effects) = {
        let _guard = state.settings_lock.lock().unwrap();
        let mut current = state.load_settings();
        let effects = apply_settings_patch(&mut current, &settings);
        state.save_settings(&current)?;
        (current, effects)
    };

    if let Some(enabled) = effects.watcher_enabled {
        if enabled {
            state.start_watcher(app.clone());
        } else {
            state.stop_watcher();
        }
    }

    if let Some(bytes) = effects.cache_limit_bytes {
        let cache = std::sync::Arc::clone(&state.cache);
        // 驱逐会删除磁盘文件，放到阻塞线程执行，避免卡住 IPC。
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(mut cache) = cache.lock() {
                cache.set_max_bytes(bytes);
            }
        })
        .await;
    }

    Ok(current)
}

// ─────────────────────────────────────────────────────────
//  v2 新增：存储信息响应类型
// ─────────────────────────────────────────────────────────

/// 存储信息（serde camelCase → TypeScript StorageInfo 接口）
///
/// BUGFIX: 原字段为 thumb_cache_bytes / thumb_file_count，而前端
/// src/types/filters.ts 的 StorageInfo 契约声明的是 thumbnailSizeBytes /
/// thumbnailCount / dbSizeBytes / totalSizeBytes。字段名不一致导致前端
/// storageInfo.thumbnailCount.toLocaleString() 对 undefined 调用抛 TypeError，
/// React 无错误边界 → 整个界面白屏。这里按前端契约补齐所有字段。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageInfo {
    pub data_dir: String,
    pub thumb_dir: String,
    pub thumbnail_size_bytes: u64,
    pub thumbnail_count: u64,
    pub db_size_bytes: u64,
    pub total_size_bytes: u64,
}

// ─────────────────────────────────────────────────────────
//  storage_get_info
// ─────────────────────────────────────────────────────────

/// 获取存储信息：目录路径 + 缩略图缓存大小和文件数量
/// 替代前端 @tauri-apps/plugin-fs 的目录遍历操作
#[tauri::command]
pub async fn storage_get_info(state: State<'_, AppState>) -> Result<StorageInfo, AppError> {
    let data_dir = state.data_dir.clone();
    let thumb_dir = state.thumb_dir.clone();
    let db_path = data_dir.join("library.db");
    let thumb_dir_for_stat = thumb_dir.clone();

    let (thumbnail_size_bytes, thumbnail_count, db_size_bytes) =
        tokio::task::spawn_blocking(move || -> (u64, u64, u64) {
            // 缩略图按 {hash 前两位}/{hash}.{size}.webp 分桶存放，
            // 只统计顶层会把所有 bucket 当成目录跳过（永远是 0）。
            let (thumb_bytes, file_count) = dir_stats(&thumb_dir_for_stat);
            let db_bytes = std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
            (thumb_bytes, file_count, db_bytes)
        })
        .await
        .unwrap_or((0, 0, 0));

    Ok(StorageInfo {
        data_dir: data_dir.to_string_lossy().to_string(),
        thumb_dir: thumb_dir.to_string_lossy().to_string(),
        thumbnail_size_bytes,
        thumbnail_count,
        db_size_bytes,
        total_size_bytes: thumbnail_size_bytes + db_size_bytes,
    })
}

// ─────────────────────────────────────────────────────────
//  storage_clear_thumbnails
// ─────────────────────────────────────────────────────────

/// 清空缩略图缓存，返回删除的文件数量
/// 替代前端 @tauri-apps/plugin-fs 的 readDir + remove 操作
#[tauri::command]
pub async fn storage_clear_thumbnails(state: State<'_, AppState>) -> Result<u64, AppError> {
    let thumb_dir = state.thumb_dir.clone();
    let cache = std::sync::Arc::clone(&state.cache);

    let deleted_count = tokio::task::spawn_blocking(move || -> u64 {
        // 缩略图按 hash 前缀放在两级目录：thumbnails/{aa}/{hash}.{size}.webp。
        // 只扫顶层会把所有 bucket 目录当成“非文件”跳过，结果一个文件都删不掉。
        let count = remove_thumbnail_files(&thumb_dir);
        // 重建内存缓存索引（清空 LRU 并清零 used_bytes）
        if let Ok(mut c) = cache.lock() {
            c.rebuild_usage();
        }
        count
    })
    .await
    .unwrap_or(0);

    Ok(deleted_count)
}

/// 递归统计目录下的文件总字节数与文件数（缩略图 bucket 是两层目录）。
fn dir_stats(dir: &std::path::Path) -> (u64, u64) {
    let mut bytes = 0u64;
    let mut count = 0u64;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (bytes, count);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let (child_bytes, child_count) = dir_stats(&path);
            bytes += child_bytes;
            count += child_count;
        } else if let Ok(meta) = entry.metadata() {
            if meta.is_file() {
                bytes += meta.len();
                count += 1;
            }
        }
    }
    (bytes, count)
}

/// 递归删除缩略图 bucket 下的所有文件，返回删除数量。
fn remove_thumbnail_files(dir: &std::path::Path) -> u64 {
    let mut count = 0u64;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return count;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            count += remove_thumbnail_files(&path);
        } else if path.is_file() && std::fs::remove_file(&path).is_ok() {
            count += 1;
        }
    }
    count
}

// ─────────────────────────────────────────────────────────
//  storage_open_data_dir
// ─────────────────────────────────────────────────────────

/// 用系统文件管理器打开数据目录（Windows：资源管理器）
/// 使用已安装的 tauri-plugin-shell，替代前端直接调用 plugin-shell
#[tauri::command]
pub async fn storage_open_data_dir(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    let data_dir_str = state.data_dir.to_string_lossy().to_string();

    #[allow(deprecated)]
    use tauri_plugin_shell::ShellExt;
    #[allow(deprecated)]
    app.shell()
        .open(&data_dir_str, None)
        .map_err(|e| AppError::Other(format!("Failed to open directory: {e}")))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{apply_settings_patch, dir_stats, remove_thumbnail_files};
    use crate::state::AppSettings;

    #[test]
    fn old_settings_without_new_fields_keep_defaults() {
        // 0.7.x 及更早版本写出的 settings.json 没有新字段。
        let parsed: AppSettings = serde_json::from_str(
            r#"{
                "theme": "dark",
                "gridDensity": 3,
                "sortBy": "created_at",
                "sortAsc": false,
                "sidebarWidth": 240,
                "autoHidePreviewUi": true,
                "previewOnDoubleClick": false
            }"#,
        )
        .unwrap();

        assert_eq!(parsed.theme, "dark");
        assert_eq!(parsed.sidebar_width, 240);
        assert_eq!(parsed.layout_mode, "grid");
        assert!(parsed.confirm_before_delete);
        assert_eq!(parsed.recycle_bin_retention_days, 30);
        assert_eq!(parsed.thumbnail_cache_limit_mb, 5120);
        assert_eq!(parsed.thumbnail_threads, 0);
        assert!(parsed.file_watcher_enabled);
        assert!(parsed.preload_thumbnails);
        assert!(parsed.thumbnail_backfill_on_startup);
    }

    #[test]
    fn patch_clamps_values_and_reports_runtime_effects() {
        let mut settings = AppSettings::default();
        let effects = apply_settings_patch(
            &mut settings,
            &serde_json::json!({
                "recycleBinRetentionDays": 9999,
                "thumbnailCacheLimitMb": 10,
                "thumbnailThreads": 99,
                "fileWatcherEnabled": false,
                "layoutMode": "waterfall",
                "confirmBeforeDelete": false,
                "preloadThumbnails": false
            }),
        );

        assert_eq!(settings.recycle_bin_retention_days, 365);
        assert_eq!(settings.thumbnail_cache_limit_mb, 256);
        assert_eq!(settings.thumbnail_threads, 8);
        assert!(!settings.file_watcher_enabled);
        assert_eq!(settings.layout_mode, "waterfall");
        assert!(!settings.confirm_before_delete);
        assert!(!settings.preload_thumbnails);

        assert_eq!(effects.cache_limit_bytes, Some(256 * 1024 * 1024));
        assert_eq!(effects.watcher_enabled, Some(false));
    }

    #[test]
    fn patch_ignores_invalid_enums_and_unknown_fields() {
        let mut settings = AppSettings::default();
        let effects = apply_settings_patch(
            &mut settings,
            &serde_json::json!({
                "theme": "purple",
                "sortBy": "exif",
                "layoutMode": "carousel",
                "unknownSetting": true
            }),
        );

        assert_eq!(settings.theme, "system");
        assert_eq!(settings.sort_by, "created_at");
        assert_eq!(settings.layout_mode, "grid");
        assert_eq!(effects, super::SettingsEffects::default());
    }

    #[test]
    fn unchanged_watcher_and_cache_values_do_not_report_effects() {
        let mut settings = AppSettings::default();
        let effects = apply_settings_patch(
            &mut settings,
            &serde_json::json!({
                "fileWatcherEnabled": true,
                "thumbnailCacheLimitMb": 5120
            }),
        );

        assert_eq!(effects, super::SettingsEffects::default());
    }

    #[test]
    fn dir_stats_recurses_into_hash_buckets() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = dir.path().join("a3");
        std::fs::create_dir_all(&bucket).unwrap();
        std::fs::write(bucket.join("a3f1.s.webp"), b"xx").unwrap();
        std::fs::write(dir.path().join("a3f1.l.webp"), b"zzz").unwrap();

        let (bytes, count) = dir_stats(dir.path());
        assert_eq!(count, 2);
        assert_eq!(bytes, 5);
    }

    #[test]
    fn remove_thumbnail_files_recurses_into_hash_buckets() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = dir.path().join("a3");
        std::fs::create_dir_all(&bucket).unwrap();
        std::fs::write(bucket.join("a3f1.s.webp"), b"x").unwrap();
        std::fs::write(bucket.join("a3f1.m.webp"), b"y").unwrap();
        std::fs::write(dir.path().join("a3f1.l.webp"), b"z").unwrap();

        assert_eq!(remove_thumbnail_files(dir.path()), 3);
        assert!(!bucket.join("a3f1.s.webp").exists());
        assert!(!bucket.join("a3f1.m.webp").exists());
        assert!(!dir.path().join("a3f1.l.webp").exists());
    }
}
