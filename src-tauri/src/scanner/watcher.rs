// src-tauri/src/scanner/watcher.rs
//
// 文件系统实时监听（后台常驻）
//
// 职责边界：这里只把文件系统事件翻译成轻量的“路径提示”，送进通道。
// 回调里不做 stat、EXIF、哈希、数据库查询或图片处理——那些在消费线程
// （consumer.rs）里完成。回调跑在 notify 自己的线程上，它被拖住的时候
// 系统会直接丢掉之后的变化，不报错。
//
// 提示只表示“这个路径可能变了”，事实以消费时的 stat 与文件内容为准。
//
// 注意事项：
//   - Debouncer 必须保持存活（drop 即停止监听），AppState 持有其所有权
//   - Windows ReadDirectoryChangesW 在 notify v6 中已自动使用
//   - 对 HEIC/RAW 等大文件，写入完成事件可能延迟，debounce 时间适当延长

use crate::error::Result;
use notify::event::{ModifyKind, RenameMode};
use notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{new_debouncer_opt, DebounceEventResult, Debouncer, NoCache};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

/// Debounced 文件系统监听器类型
///
/// 不带文件 id 缓存（[`NoCache`]）。默认缓存是为了把重命名的新旧两个事件配成
/// 一对，代价是在 notify 自己的事件线程上做文件 I/O：`watch()` 时同步遍历整棵
/// 树、逐个打开文件取 id，之后每个 Create 事件再打开一次。实测后果：
///
/// - 注册监听要等遍历结束：一万个文件 3.4–4.8 秒，发生在应用启动的主线程和
///   导入新文件夹的请求线程上；全部路径的 id 常驻内存，随图库规模增长。
/// - Windows 上 notify 在事件线程里刚重新挂起读取请求就去处理上一批事件。
///   每个事件都打开文件时这一步拖得很长，挂起的请求很快又被写满并完成，
///   完成之后到事件线程空闲之前发生的变化没有人接收，系统直接丢掉，不报错。
///   8 线程连续创建文件时，五千个里有近四成收不到事件，监听本身却还活着；
///   去掉缓存之后同一场景全部收到。
///
/// 这里的事件只是“路径可能变了”的提示：消费端对每个路径重新 stat，新旧两个
/// 路径各走各的，不依赖重命名配对。
pub type FsWatcher = Debouncer<RecommendedWatcher, NoCache>;

/// 文件变化提示（已防抖）。
///
/// 种类只决定消费端的第一步：`Removed` 先确认路径确实消失，其余一律重新
/// 核对文件内容。同一路径收到哪种提示都不会写错库。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsChange {
    Created(PathBuf),
    Modified(PathBuf),
    Removed(PathBuf),
}

impl FsChange {
    pub fn path(&self) -> &Path {
        match self {
            FsChange::Created(path) | FsChange::Modified(path) | FsChange::Removed(path) => path,
        }
    }
}

/// 需要对账的范围。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileScope {
    /// 全部监听根。
    All,
    /// 包含这些路径的监听根。消费线程把路径解析成根；一个都解析不出时不需要对账。
    Under(Vec<PathBuf>),
}

impl ReconcileScope {
    /// 两个范围的并集。
    pub fn merge(self, other: ReconcileScope) -> ReconcileScope {
        match (self, other) {
            (ReconcileScope::All, _) | (_, ReconcileScope::All) => ReconcileScope::All,
            (ReconcileScope::Under(mut mine), ReconcileScope::Under(theirs)) => {
                mine.extend(theirs);
                ReconcileScope::Under(mine)
            }
        }
    }
}

/// watcher 入口向消费线程传递的状态：提示丢了之后要靠对账补齐，请求登记在这里。
///
/// 事件回调线程、消费线程和对账线程都会调用它，所以只做标记和叫醒：回调线程
/// 不查库、不扫描。
#[derive(Debug, Default)]
pub struct WatchIngress {
    /// 等待中的对账范围。多次请求合并成一个。
    reconcile: Mutex<Option<ReconcileScope>>,
    /// 到目前为止登记过多少次对账请求（诊断用）。
    reconcile_requests: AtomicU64,
    /// 登记对账之后用它给消费线程发一个空批，把它从等待里叫醒。
    wake: Mutex<Option<mpsc::Sender<Vec<FsChange>>>>,
}

impl WatchIngress {
    /// `wake` 是消费线程正在接收的那个通道的发送端。
    pub fn new(wake: mpsc::Sender<Vec<FsChange>>) -> Self {
        Self {
            wake: Mutex::new(Some(wake)),
            ..Self::default()
        }
    }

    /// 请求一次对账，与等待中的请求合并（范围取并集）。任何线程都可以调用。
    pub fn request_reconcile(&self, scope: ReconcileScope) {
        {
            let mut waiting = self
                .reconcile
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *waiting = Some(match waiting.take() {
                Some(already) => already.merge(scope),
                None => scope,
            });
        }
        self.reconcile_requests.fetch_add(1, Ordering::Relaxed);
        // 叫醒可能在等待的消费线程。发不出去说明消费线程已经退出。
        let wake = self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(tx) = wake.as_ref() {
            let _ = tx.send(Vec::new());
        }
    }

    /// 取走等待中的对账范围；没有请求时返回 `None`。
    pub fn take_reconcile_request(&self) -> Option<ReconcileScope> {
        self.reconcile
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// 到目前为止登记过的对账请求数。
    pub fn reconcile_requests(&self) -> u64 {
        self.reconcile_requests.load(Ordering::Relaxed)
    }

    /// 放开通道的发送端。停止监听时必须调用：否则通道一直连着，消费线程
    /// 不会因为 watcher 被丢弃而退出。
    pub fn close(&self) {
        *self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

/// 创建 debounced 文件监听器
///
/// `debounce_ms`：事件合并窗口（毫秒），建议 500ms
/// 返回 (watcher, receiver, ingress)；watcher 必须保持存活
pub fn create_watcher(
    debounce_ms: u64,
) -> Result<(FsWatcher, mpsc::Receiver<Vec<FsChange>>, Arc<WatchIngress>)> {
    let (tx, rx) = mpsc::channel::<Vec<FsChange>>();
    let ingress = Arc::new(WatchIngress::new(tx.clone()));
    let callback_ingress = Arc::clone(&ingress);

    let debouncer = new_debouncer_opt::<_, RecommendedWatcher, _>(
        Duration::from_millis(debounce_ms),
        None,
        move |result: DebounceEventResult| match result {
            Ok(events) => {
                let mut changes: Vec<FsChange> = Vec::new();
                for event in events {
                    // 后端明确要求重新扫描（通知缓冲区溢出、监听失效）：
                    // 中间丢掉的事件无法重放，登记一次对账（它会叫醒消费线程）。
                    if event.need_rescan() {
                        callback_ingress.request_reconcile(scope_of(&event.paths));
                        continue;
                    }
                    changes.extend(map_event(&event));
                }
                if !changes.is_empty() {
                    let _ = tx.send(changes);
                }
            }
            Err(errors) => {
                // 监听出错：丢失的事件同样无法重放，只能靠对账把数据库与磁盘重新对齐。
                let mut paths: Vec<PathBuf> = Vec::new();
                for e in errors {
                    tracing::error!("Filesystem watch error: {e:?}");
                    paths.extend(e.paths);
                }
                callback_ingress.request_reconcile(scope_of(&paths));
            }
        },
        NoCache,
        notify::Config::default(),
    )
    .map_err(|e| crate::error::AppError::Other(format!("Failed to create watcher: {e}")))?;

    Ok((debouncer, rx, ingress))
}

/// 出事的路径对应多大的对账范围：说不出路径就是全部监听根。
fn scope_of(paths: &[PathBuf]) -> ReconcileScope {
    if paths.is_empty() {
        ReconcileScope::All
    } else {
        ReconcileScope::Under(paths.to_vec())
    }
}

/// 一个路径在事件里对应的变化。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hint {
    Created,
    Modified,
    Removed,
}

/// 把 notify 事件映射为路径提示：事件里的每个路径各出一条，顺序与事件一致。
/// 不是图片格式的路径不出提示。
///
/// 先按位置映射、再按格式过滤。重命名事件的 paths 是 `[旧路径, 新路径]`；
/// 如果先过滤再配对，`x.part → x.jpg` 会变成对 `x.jpg` 的 Removed，
/// 编辑器“写临时文件再改名覆盖已索引的照片”也是这种情况。
///
/// 所有“修改”类事件一律当作 Modified：Windows 后端对内容和属性修改只发
/// `Modify(Any)`（notify `src/windows.rs`），区分不出数据和属性变化；
/// 漏掉它，已入库文件的原地修改在 Windows 上就完全不可见。
fn map_event(event: &notify::Event) -> Vec<FsChange> {
    let per_path = |hint: Hint| event.paths.iter().map(move |_| hint).collect::<Vec<Hint>>();
    let hints: Vec<Hint> = match &event.kind {
        notify::EventKind::Create(_) => per_path(Hint::Created),
        // 重命名：旧路径要确认消失，新路径要（重新）索引。
        notify::EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => event
            .paths
            .iter()
            .enumerate()
            .map(|(index, _)| {
                if index == 0 {
                    Hint::Removed
                } else {
                    Hint::Created
                }
            })
            .collect(),
        notify::EventKind::Modify(ModifyKind::Name(RenameMode::From)) => per_path(Hint::Removed),
        notify::EventKind::Modify(ModifyKind::Name(RenameMode::To)) => per_path(Hint::Created),
        // 数据 / 属性修改、Windows 的 Any，以及方向不明的 Name(Any)：按位置重新核对。
        notify::EventKind::Modify(_) => per_path(Hint::Modified),
        notify::EventKind::Remove(_) => per_path(Hint::Removed),
        // 分不出类型的变化同样只说明“这个路径可能变了”。
        notify::EventKind::Any => per_path(Hint::Modified),
        _ => Vec::new(),
    };

    hints
        .into_iter()
        .zip(event.paths.iter())
        .filter(|(_, path)| crate::scanner::is_supported(path))
        .map(|(hint, path)| match hint {
            Hint::Created => FsChange::Created(path.clone()),
            Hint::Modified => FsChange::Modified(path.clone()),
            Hint::Removed => FsChange::Removed(path.clone()),
        })
        .collect()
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
    use notify::event::CreateKind;
    use notify::{Event, EventKind};

    fn event(kind: EventKind, paths: &[&str]) -> Event {
        Event {
            kind,
            paths: paths.iter().map(PathBuf::from).collect(),
            attrs: Default::default(),
        }
    }

    /// 每条提示的“种类:路径”，路径里的分隔符统一成 `/` 便于比较。
    fn names(changes: &[FsChange]) -> Vec<String> {
        changes
            .iter()
            .map(|change| {
                let (kind, path) = match change {
                    FsChange::Created(path) => ("C", path),
                    FsChange::Modified(path) => ("M", path),
                    FsChange::Removed(path) => ("R", path),
                };
                format!("{kind}:{}", path.to_string_lossy().replace('\\', "/"))
            })
            .collect()
    }

    #[test]
    fn rename_both_emits_removed_then_created() {
        let changes = map_event(&event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &["/photos/old.jpg", "/photos/new.jpg"],
        ));

        assert_eq!(names(&changes), ["R:/photos/old.jpg", "C:/photos/new.jpg"]);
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
            EventKind::Create(CreateKind::File),
            &["/photos/notes.txt"],
        ));
        assert!(changes.is_empty());
    }

    #[test]
    fn temp_file_renamed_over_indexed_photo_targets_the_photo() {
        // 编辑器保存：IMG.jpg.savetmp → IMG.jpg。旧路径不是图片格式，
        // 过滤之后剩下的仍然是对新路径的 Created，而不是对它的 Removed。
        let changes = map_event(&event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &["/photos/IMG_001.jpg.savetmp", "/photos/IMG_001.jpg"],
        ));
        assert_eq!(names(&changes), ["C:/photos/IMG_001.jpg"]);
    }

    #[test]
    fn partial_download_renamed_to_jpg_is_indexed() {
        // 相机 / 下载工具：x.part → x.jpg。
        let changes = map_event(&event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &["/photos/x.part", "/photos/x.jpg"],
        ));
        assert_eq!(names(&changes), ["C:/photos/x.jpg"]);
    }

    #[test]
    fn photo_renamed_to_non_image_is_removed() {
        // 反过来：IMG.jpg → IMG.jpg.deleted。
        let changes = map_event(&event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &["/photos/IMG_001.jpg", "/photos/IMG_001.jpg.deleted"],
        ));
        assert_eq!(names(&changes), ["R:/photos/IMG_001.jpg"]);
    }

    #[test]
    fn windows_modify_any_is_a_modification() {
        // notify 的 Windows 后端对内容和属性修改只发 Modify(Any)。
        let changes = map_event(&event(
            EventKind::Modify(ModifyKind::Any),
            &["/photos/IMG_001.jpg"],
        ));
        assert_eq!(names(&changes), ["M:/photos/IMG_001.jpg"]);
    }

    #[test]
    fn direction_unknown_rename_refreshes_metadata() {
        let changes = map_event(&event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
            &["/photos/IMG_001.jpg"],
        ));
        assert_eq!(names(&changes), ["M:/photos/IMG_001.jpg"]);
    }

    #[test]
    fn untyped_change_refreshes_the_path() {
        let changes = map_event(&event(EventKind::Any, &["/photos/IMG_001.jpg"]));
        assert_eq!(names(&changes), ["M:/photos/IMG_001.jpg"]);
    }

    #[test]
    fn every_path_in_an_event_is_mapped() {
        let changes = map_event(&event(
            EventKind::Modify(ModifyKind::Data(notify::event::DataChange::Any)),
            &["/photos/a.jpg", "/photos/b.png", "/photos/c.txt"],
        ));
        assert_eq!(names(&changes), ["M:/photos/a.jpg", "M:/photos/b.png"]);
    }

    #[test]
    fn meta_events_produce_no_hints() {
        let changes = map_event(&event(EventKind::Other, &["/photos/IMG_001.jpg"]));
        assert!(changes.is_empty());
    }

    #[test]
    fn reconcile_requests_are_merged_and_served_once() {
        let ingress = WatchIngress::default();
        assert_eq!(ingress.take_reconcile_request(), None);

        let a = PathBuf::from("/photos/a.jpg");
        let b = PathBuf::from("/photos/b.jpg");
        ingress.request_reconcile(ReconcileScope::Under(vec![a.clone()]));
        ingress.request_reconcile(ReconcileScope::Under(vec![b.clone()]));
        assert_eq!(
            ingress.take_reconcile_request(),
            Some(ReconcileScope::Under(vec![a, b]))
        );
        assert_eq!(ingress.take_reconcile_request(), None);
        // 取走之后登记的请求不会被吞掉。
        ingress.request_reconcile(ReconcileScope::All);
        assert_eq!(ingress.take_reconcile_request(), Some(ReconcileScope::All));
        assert_eq!(ingress.reconcile_requests(), 3);
    }

    #[test]
    fn reconcile_scopes_merge_by_union() {
        use ReconcileScope::{All, Under};
        let one = |path: &str| Under(vec![PathBuf::from(path)]);

        assert_eq!(All.clone().merge(one("/a.jpg")), All);
        assert_eq!(one("/a.jpg").merge(All), All);
        assert_eq!(
            one("/a.jpg").merge(one("/b.jpg")),
            Under(vec![PathBuf::from("/a.jpg"), PathBuf::from("/b.jpg")])
        );
    }

    #[test]
    fn a_scope_without_paths_covers_every_root() {
        assert_eq!(scope_of(&[]), ReconcileScope::All);
        assert_eq!(
            scope_of(&[PathBuf::from("/photos")]),
            ReconcileScope::Under(vec![PathBuf::from("/photos")])
        );
    }
}
