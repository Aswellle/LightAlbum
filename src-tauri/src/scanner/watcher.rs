// src-tauri/src/scanner/watcher.rs
//
// 文件系统实时监听（后台常驻）
//
// 架构（对应架构文档 §4.1 Phase 5）：
//   AppState 中保存 FsWatcher 实例（Option<FsWatcher>）
//   应用启动时为所有 watched_folders 注册监听
//   文件变化 → debounce 500ms → FsChange 事件
//   → 前端 'library:changed' Tauri 事件
//
// 注意事项：
//   - Debouncer 必须保持存活（drop 即停止监听），AppState 持有其所有权
//   - Windows ReadDirectoryChangesW 在 notify v6 中已自动使用
//   - 对 HEIC/RAW 等大文件，写入完成事件可能延迟，debounce 时间适当延长

use crate::error::Result;
use notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{new_debouncer, DebounceEventResult, Debouncer, RecommendedCache};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

/// Debounced 文件系统监听器类型
pub type FsWatcher = Debouncer<RecommendedWatcher, RecommendedCache>;

/// 文件变化事件（已 debounce）
#[derive(Debug, Clone)]
pub enum FsChange {
    Created(PathBuf),
    Modified(PathBuf),
    Removed(PathBuf),
}

/// 创建 debounced 文件监听器
///
/// `debounce_ms`：事件合并窗口（毫秒），建议 500ms
/// 返回 (watcher, receiver)，watcher 必须保持存活
pub fn create_watcher(debounce_ms: u64) -> Result<(FsWatcher, mpsc::Receiver<Vec<FsChange>>)> {
    let (tx, rx) = mpsc::channel::<Vec<FsChange>>();

    let debouncer = new_debouncer(
        Duration::from_millis(debounce_ms),
        None,
        move |result: DebounceEventResult| match result {
            Ok(events) => {
                let changes: Vec<FsChange> =
                    events.into_iter().flat_map(|e| map_event(&e)).collect();

                if !changes.is_empty() {
                    let _ = tx.send(changes);
                }
            }
            Err(errors) => {
                for e in errors {
                    tracing::error!("Filesystem watch error: {e:?}");
                }
            }
        },
    )
    .map_err(|e| crate::error::AppError::Other(format!("Failed to create watcher: {e}")))?;

    Ok((debouncer, rx))
}

/// 把 notify 事件映射为内部变更（过滤非图片文件）。
fn map_event(event: &notify::Event) -> Vec<FsChange> {
    let paths: Vec<PathBuf> = event
        .paths
        .iter()
        .filter(|p| crate::scanner::is_supported(p))
        .cloned()
        .collect();
    if paths.is_empty() {
        return Vec::new();
    }

    match event.kind {
        notify::EventKind::Create(_) => vec![FsChange::Created(paths[0].clone())],
        // 重命名：旧路径要标记缺失，新路径要重新索引。
        // 只处理第一个路径会让改名后的照片永久留在旧路径上。
        notify::EventKind::Modify(notify::event::ModifyKind::Name(
            notify::event::RenameMode::Both,
        )) => {
            let mut changes = Vec::with_capacity(2);
            if let Some(from) = paths.first() {
                changes.push(FsChange::Removed(from.clone()));
            }
            if let Some(to) = paths.get(1) {
                changes.push(FsChange::Created(to.clone()));
            }
            changes
        }
        notify::EventKind::Modify(notify::event::ModifyKind::Name(
            notify::event::RenameMode::From,
        )) => vec![FsChange::Removed(paths[0].clone())],
        notify::EventKind::Modify(notify::event::ModifyKind::Name(
            notify::event::RenameMode::To,
        )) => vec![FsChange::Created(paths[0].clone())],
        // 无法判断方向时只刷新元数据，避免误删有效记录。
        notify::EventKind::Modify(notify::event::ModifyKind::Name(_)) => {
            vec![FsChange::Modified(paths[0].clone())]
        }
        notify::EventKind::Modify(notify::event::ModifyKind::Data(_))
        | notify::EventKind::Modify(notify::event::ModifyKind::Metadata(_)) => {
            vec![FsChange::Modified(paths[0].clone())]
        }
        notify::EventKind::Remove(_) => vec![FsChange::Removed(paths[0].clone())],
        _ => Vec::new(),
    }
}

/// 开始监听一个文件夹（递归）
pub fn watch_folder(watcher: &mut FsWatcher, path: &PathBuf) -> Result<()> {
    watcher
        .watch(path, RecursiveMode::Recursive)
        .map_err(|e| crate::error::AppError::Other(format!("Watch failed for {path:?}: {e}")))?;
    tracing::info!("Started watching: {:?}", path);
    Ok(())
}

/// 停止监听一个文件夹
pub fn unwatch_folder(watcher: &mut FsWatcher, path: &PathBuf) -> Result<()> {
    watcher
        .unwatch(path)
        .map_err(|e| crate::error::AppError::Other(format!("Unwatch failed for {path:?}: {e}")))?;
    tracing::info!("Stopped watching: {:?}", path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{ModifyKind, RenameMode};
    use notify::{Event, EventKind};

    fn event(kind: EventKind, paths: &[&str]) -> Event {
        Event {
            kind,
            paths: paths.iter().map(PathBuf::from).collect(),
            attrs: Default::default(),
        }
    }

    #[test]
    fn rename_both_emits_removed_then_created() {
        let changes = map_event(&event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &["/photos/old.jpg", "/photos/new.jpg"],
        ));

        assert!(matches!(&changes[0], FsChange::Removed(p) if p.ends_with("old.jpg")));
        assert!(matches!(&changes[1], FsChange::Created(p) if p.ends_with("new.jpg")));
    }

    #[test]
    fn rename_from_and_to_are_handled() {
        let from = map_event(&event(
            EventKind::Modify(ModifyKind::Name(RenameMode::From)),
            &["/photos/old.jpg"],
        ));
        assert!(matches!(from.as_slice(), [FsChange::Removed(_)]));

        let to = map_event(&event(
            EventKind::Modify(ModifyKind::Name(RenameMode::To)),
            &["/photos/new.jpg"],
        ));
        assert!(matches!(to.as_slice(), [FsChange::Created(_)]));
    }

    #[test]
    fn non_image_events_are_filtered() {
        let changes = map_event(&event(
            EventKind::Create(notify::event::CreateKind::File),
            &["/photos/notes.txt"],
        ));
        assert!(changes.is_empty());
    }
}
