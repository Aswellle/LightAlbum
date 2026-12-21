// src-tauri/src/scanner/supervisor.rs
//
// 文件监听的看护线程。
//
// notify 只管已经注册成功的目录：启动时不存在的监听根、之后离线又回来的卷，不会再被
// 注册；事件在 notify 的事件线程上丢了（Windows 上通知缓冲区溢出之后，它甚至会把这
// 一根悄悄注销，只在 log 里留一条），之前也没有任何检测手段。这里每隔一段时间看一遍
// 每个监听根：
//
//   1. 根目录回来了（卷重新接上、启动时还不存在）→ 重新注册监听，并对账一次；
//   2. 根目录不在了 → 注销监听（留着只会报错），等它回来；
//   3. Windows：用一个不会被写满的内核变化通知（`FindFirstChangeNotification`）与实际
//      收到的提示交叉核对。系统说“这棵目录树里有文件或目录出现、消失、改名”，而入口
//      连续两次检查都没收到任何提示，说明事件丢了：重新注册这一根（先把旧的停掉，
//      notify 8 对同一个目录重复注册不会替换旧的，事件会翻倍），并对账。只等一次不够：
//      事件经过 500 ms 防抖才到，检查得太早会把“还没到”误当成“丢了”。
//
// 交叉核对只看出现、消失、改名，不看修改：任何路径的出现与消失都会送出提示，而修改
// 只对图片格式送提示。目录里别的文件（相册软件的数据库、同步客户端的临时文件）被
// 改写是常事，连修改一起看的话，会把“没有提示”误判成丢了，反复对账。原地修改的
// 图片事件丢了的极端情况这里发现不了，留到下一次对账收敛。
//
// 按根看信号、按全局数提示：别的根有事件到达时，这一根丢掉的事件发现不了。这是有
// 意的取舍——回调线程上不做路径归属——有变化但对不上的情况仍然会被下一次事件或
// 对账收敛。
//
// 另外每隔几分钟做一次 WAL 检查点，把已经提交的内容从 `-wal` 文件并回主文件。
//
// 停止：`stop` 置位后，循环在下一个 tick、以及在动监听器之前各看一眼，看到就退出。
// 应用不等这个线程退出：它可能正拿着监听器的锁在一条不通的网络路径上等系统调用。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::scanner::watcher::{
    unwatch_folder, watch_folder, FsWatcher, ReconcileScope, WatchIngress,
};
use crate::state::DbPool;

/// 多久看一次监听根。
pub const POLL: Duration = Duration::from_secs(15);
/// 多久做一次 WAL 检查点。
pub const CHECKPOINT: Duration = Duration::from_secs(300);

/// 应用里共享的监听器：`AppState` 持有，看护线程通过它注册 / 注销监听根。停止监听
/// 时槽位被清空，之后任何操作都返回错误。
///
/// 是一个新类型，不是 `Arc<Mutex<…>>` 的别名：`Arc<dyn WatcherHandle>` 要求被指向的
/// 类型自己实现这个 trait，别名做不到。
#[derive(Clone)]
pub struct SharedWatcher(Arc<Mutex<Option<FsWatcher>>>);

impl SharedWatcher {
    pub fn new(watcher: FsWatcher) -> Self {
        Self(Arc::new(Mutex::new(Some(watcher))))
    }

    pub fn empty() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }
}

impl std::ops::Deref for SharedWatcher {
    type Target = Mutex<Option<FsWatcher>>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// 对监听器的操作。生产环境由 [`SharedWatcher`] 提供；测试里用内存实现。
pub trait WatcherHandle: Send + Sync {
    fn register(&self, root: &Path) -> Result<(), String>;
    fn unregister(&self, root: &Path) -> Result<(), String>;
}

impl WatcherHandle for SharedWatcher {
    fn register(&self, root: &Path) -> Result<(), String> {
        with_watcher(self, |watcher| watch_folder(watcher, &root.to_path_buf()))
    }

    fn unregister(&self, root: &Path) -> Result<(), String> {
        with_watcher(self, |watcher| unwatch_folder(watcher, &root.to_path_buf()))
    }
}

/// 把共享的监听器当作 [`WatcherHandle`] 交给看护线程。
pub fn as_handle(shared: &SharedWatcher) -> Arc<dyn WatcherHandle> {
    Arc::new(shared.clone())
}

fn with_watcher(
    shared: &SharedWatcher,
    action: impl FnOnce(&mut FsWatcher) -> crate::error::Result<()>,
) -> Result<(), String> {
    let mut slot = shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match slot.as_mut() {
        Some(watcher) => action(watcher).map_err(|e| e.to_string()),
        None => Err("the watcher is stopped".into()),
    }
}

/// 独立于 notify 的“这棵目录树自上次布防以来变过没有”信号。
pub trait ChangeSignal {
    fn changed(&mut self) -> bool;
    fn arm(&mut self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// 在监听。
    Registered,
    /// 在 `watched_folders` 里，但目录现在不存在，没法监听。
    Unavailable,
}

struct Root {
    path: PathBuf,
    status: Status,
    signal: Option<Box<dyn ChangeSignal>>,
    /// 上一次检查时信号已经亮了、却还没等到提示。
    suspected: bool,
}

fn new_root(path: PathBuf, status: Status) -> Root {
    Root {
        path,
        status,
        signal: None,
        suspected: false,
    }
}

/// 一次检查要做的事。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub register: Vec<PathBuf>,
    pub unregister: Vec<PathBuf>,
    pub reconcile: Vec<PathBuf>,
}

pub struct Supervisor {
    roots: Vec<Root>,
    hints_seen: u64,
}

impl Supervisor {
    /// `registered` 是启动时已经注册成功的监听根，`unavailable` 是启动时目录还
    /// 不存在、没能注册的。
    pub fn start(
        registered: impl IntoIterator<Item = PathBuf>,
        unavailable: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        let mut roots: Vec<Root> = registered
            .into_iter()
            .map(|path| new_root(path, Status::Registered))
            .collect();
        for path in unavailable {
            if !roots.iter().any(|root| root.path == path) {
                roots.push(new_root(path, Status::Unavailable));
            }
        }
        Supervisor {
            roots,
            hints_seen: 0,
        }
    }

    /// 看一遍每个监听根。`folders` 是 `watched_folders` 里现在的全部路径；
    /// `hints_seen` 是入口到目前为止收到的提示数；`make_signal` 为一个监听中的根
    /// 准备变化信号（拿不到就用 `None`，那一根只做 1、2 两项检查）。
    pub fn check(
        &mut self,
        folders: &[String],
        exists: impl Fn(&Path) -> bool,
        hints_seen: u64,
        mut make_signal: impl FnMut(&Path) -> Option<Box<dyn ChangeSignal>>,
    ) -> Plan {
        let mut plan = Plan::default();
        let hints_arrived = hints_seen != self.hints_seen;

        // 图库里移除的文件夹不再管。新加进来的（导入之后）只记下来，不再注册：导入时
        // 已经注册过，notify 8 对同一个目录重复注册会让事件翻倍。目录其实不在的，下一轮
        // 按离线处理。
        self.roots
            .retain(|root| folders.iter().any(|folder| Path::new(folder) == root.path));
        for folder in folders {
            let path = PathBuf::from(folder);
            if !self.roots.iter().any(|root| root.path == path) {
                // 现在就不在的按离线处理：等它回来再注册、对账，不用先去注销一个没注册过的。
                let status = if exists(&path) {
                    Status::Registered
                } else {
                    Status::Unavailable
                };
                self.roots.push(new_root(path, status));
            }
        }

        for root in &mut self.roots {
            let online = exists(&root.path);
            match root.status {
                Status::Registered if !online => {
                    root.status = Status::Unavailable;
                    root.signal = None;
                    root.suspected = false;
                    plan.unregister.push(root.path.clone());
                }
                Status::Unavailable if online => {
                    root.status = Status::Registered;
                    root.signal = make_signal(&root.path);
                    root.suspected = false;
                    plan.register.push(root.path.clone());
                    // 不在的这段时间里发生的变化没有任何提示，只能对账。
                    plan.reconcile.push(root.path.clone());
                }
                Status::Registered => {
                    // 启动时就注册成功的根，第一轮检查时才拿到信号。
                    if root.signal.is_none() {
                        root.signal = make_signal(&root.path);
                    }
                    let Some(signal) = root.signal.as_mut() else {
                        continue;
                    };
                    if !signal.changed() {
                        root.suspected = false;
                        continue;
                    }
                    if hints_arrived {
                        root.suspected = false;
                        signal.arm();
                    } else if root.suspected {
                        // 信号亮了两次检查都没等到提示：事件丢了。这一根重新注册（先注销，
                        // 见上），并对账。
                        root.suspected = false;
                        signal.arm();
                        plan.unregister.push(root.path.clone());
                        plan.register.push(root.path.clone());
                        plan.reconcile.push(root.path.clone());
                    } else {
                        // 先不下结论：事件可能还在防抖窗口里。
                        root.suspected = true;
                    }
                }
                Status::Unavailable => {}
            }
        }

        self.hints_seen = hints_seen;
        plan
    }
}

pub struct Context {
    pub db: DbPool,
    pub ingress: Arc<WatchIngress>,
    pub handle: Arc<dyn WatcherHandle>,
    /// 启动时已经注册成功的监听根。
    pub registered: Vec<PathBuf>,
    /// 启动时目录还不存在、没能注册的监听根。
    pub unavailable: Vec<PathBuf>,
    pub poll: Duration,
    pub checkpoint: Duration,
}

/// 看护循环，直到 `stop` 置位。任何一步出错都只记日志：下一轮再看。
pub fn run(ctx: Context, stop: Arc<AtomicBool>) {
    let mut supervisor = Supervisor::start(ctx.registered, ctx.unavailable);
    let tick = (ctx.poll / 10).clamp(Duration::from_millis(10), Duration::from_secs(1));
    let mut last_checkpoint = Instant::now();
    loop {
        let mut waited = Duration::ZERO;
        while waited < ctx.poll {
            if stop.load(Ordering::SeqCst) {
                tracing::debug!("Watcher supervisor stopped");
                return;
            }
            std::thread::sleep(tick);
            waited += tick;
        }

        // 检查点按墙上时钟算，放在看监听根之前：下面卡在一条不通的路径上时，它不受影响。
        if last_checkpoint.elapsed() >= ctx.checkpoint {
            last_checkpoint = Instant::now();
            checkpoint(&ctx.db);
        }

        // 拿不到文件夹列表时这一轮不看：不能把根都当成“已经移出图库”。
        let folders = match watched_folders(&ctx.db) {
            Ok(folders) => folders,
            Err(e) => {
                tracing::warn!("Watcher supervisor: {e}");
                continue;
            }
        };
        let hints = ctx.ingress.hints_received();
        let plan = supervisor.check(&folders, |path| path.is_dir(), hints, kernel_signal);
        // 停止监听之后监听器可能已经不在了，这一轮的结论不再执行。
        if stop.load(Ordering::SeqCst) {
            tracing::debug!("Watcher supervisor stopped");
            return;
        }

        for root in &plan.unregister {
            match ctx.handle.unregister(root) {
                Ok(()) => tracing::info!("Watcher: {} is gone; unregistered", root.display()),
                Err(e) => tracing::warn!("Watcher: cannot unregister {}: {e}", root.display()),
            }
        }
        for root in &plan.register {
            // 先注销再注册：旧的监听还在的话停掉它。它已经不在了时，Windows 上这一步
            // 什么都不做，Linux 的 inotify 后端会报 “No watch was found”；两种情况下都
            // 不影响后面的注册，所以结果不看作错误。
            let _ = ctx.handle.unregister(root);
            match ctx.handle.register(root) {
                Ok(()) => tracing::info!("Watcher: {} is registered", root.display()),
                Err(e) => tracing::warn!("Watcher: cannot register {}: {e}", root.display()),
            }
        }
        if !plan.reconcile.is_empty() {
            tracing::info!(
                "Watcher: {} watched folder(s) need a reconcile (offline, new, or events were lost)",
                plan.reconcile.len()
            );
            ctx.ingress
                .request_reconcile(ReconcileScope::Under(plan.reconcile));
        }
    }
}

fn watched_folders(db: &DbPool) -> Result<Vec<String>, String> {
    let conn = db
        .get()
        .map_err(|e| format!("cannot get a database connection: {e}"))?;
    let mut stmt = conn
        .prepare("SELECT path FROM watched_folders")
        .map_err(|e| format!("cannot list watched folders: {e}"))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| format!("cannot list watched folders: {e}"))?;
    Ok(rows.flatten().collect())
}

/// 把 WAL 里已经提交的内容并回主文件。有读者挡着时 PASSIVE 只做到能做的部分，不等待。
fn checkpoint(db: &DbPool) {
    let Ok(conn) = db.get() else {
        return;
    };
    if let Err(e) = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(())) {
        tracing::debug!("WAL checkpoint skipped: {e}");
    }
}

// ─────────────────────────────────────────────────────────
//  变化信号
// ─────────────────────────────────────────────────────────

/// 为一个监听中的根准备变化信号。
#[cfg(windows)]
fn kernel_signal(root: &Path) -> Option<Box<dyn ChangeSignal>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FindFirstChangeNotificationW, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    };

    // 内核的变化通知只是一个事件，没有缓冲区，不会被写满；notify 的
    // ReadDirectoryChangesW 丢掉的变化，这里仍然亮着。只看出现、消失、改名（见文件头）。
    let wide: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` 以 NUL 结尾，在调用期间有效；返回的句柄由 `KernelSignal` 持有，
    // `Drop` 时关闭。第二个参数为 1：监视整棵子树。
    let handle = unsafe {
        FindFirstChangeNotificationW(
            wide.as_ptr(),
            1,
            FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        tracing::warn!(
            "Watcher: cannot arm a change notification for {}",
            root.display()
        );
        return None;
    }
    Some(Box::new(KernelSignal(handle)))
}

/// 没有独立信号的平台：只做离线与重新出现的检查。
#[cfg(not(windows))]
fn kernel_signal(_root: &Path) -> Option<Box<dyn ChangeSignal>> {
    None
}

#[cfg(windows)]
struct KernelSignal(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl ChangeSignal for KernelSignal {
    fn changed(&mut self) -> bool {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        // SAFETY: 句柄有效，等待时间为 0（只查询状态）。
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }

    fn arm(&mut self) {
        use windows_sys::Win32::Storage::FileSystem::FindNextChangeNotification;
        // SAFETY: 句柄有效。失败时下一次 `changed` 仍然为真，只会多对账一次。
        if unsafe { FindNextChangeNotification(self.0) } == 0 {
            tracing::debug!("Watcher: re-arming a change notification failed");
        }
    }
}

#[cfg(windows)]
impl Drop for KernelSignal {
    fn drop(&mut self) {
        use windows_sys::Win32::Storage::FileSystem::FindCloseChangeNotification;
        // SAFETY: 句柄有效，且只在这里关闭一次。
        unsafe { FindCloseChangeNotification(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    /// 测试用信号：`lit` 为真时一直报告“变过”，`arm` 之后熄灭。
    struct Fake(Arc<AtomicBool>);

    impl ChangeSignal for Fake {
        fn changed(&mut self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
        fn arm(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    fn root(name: &str) -> PathBuf {
        PathBuf::from(format!("/{name}"))
    }

    fn no_signal(_: &Path) -> Option<Box<dyn ChangeSignal>> {
        None
    }

    /// 所有根共用一个测试信号。
    fn fake_signals<'a>(
        lit: &'a Arc<AtomicBool>,
    ) -> impl FnMut(&Path) -> Option<Box<dyn ChangeSignal>> + 'a {
        move |_| Some(Box::new(Fake(Arc::clone(lit))) as Box<dyn ChangeSignal>)
    }

    #[test]
    fn nothing_changes_nothing_is_done() {
        let a = root("a");
        let mut supervisor = Supervisor::start([a.clone()], []);
        let folders = vec![text(&a)];
        let plan = supervisor.check(&folders, |_| true, 0, no_signal);
        assert_eq!(plan, Plan::default());
    }

    #[test]
    fn a_root_that_appears_later_is_registered_and_reconciled() {
        let a = root("a");
        let b = root("b");
        let mut supervisor = Supervisor::start([a.clone()], [b.clone()]);
        let folders = vec![text(&a), text(&b)];

        // b 还不存在。
        let plan = supervisor.check(&folders, |path| path == a, 0, no_signal);
        assert_eq!(plan, Plan::default());

        // b 回来了：注册，并对账（不在的时候发生的变化没有提示）。
        let plan = supervisor.check(&folders, |_| true, 0, no_signal);
        assert_eq!(plan.register.as_slice(), std::slice::from_ref(&b));
        assert_eq!(plan.reconcile.as_slice(), std::slice::from_ref(&b));
        assert!(plan.unregister.is_empty());

        let plan = supervisor.check(&folders, |_| true, 0, no_signal);
        assert_eq!(plan, Plan::default());
    }

    #[test]
    fn a_folder_added_to_the_library_is_tracked_but_not_registered_again() {
        // 导入时已经注册过、也刚扫描过：再注册一次会让 notify 对同一个目录发两份事件。
        let a = root("a");
        let mut supervisor = Supervisor::start([], []);
        let plan = supervisor.check(&[text(&a)], |_| true, 0, no_signal);
        assert_eq!(plan, Plan::default());

        // 记下来了：之后离线、回来都照常处理。
        let plan = supervisor.check(&[text(&a)], |_| false, 0, no_signal);
        assert_eq!(plan.unregister.as_slice(), std::slice::from_ref(&a));
    }

    #[test]
    fn a_root_that_goes_away_is_unregistered_until_it_is_back() {
        let a = root("a");
        let mut supervisor = Supervisor::start([a.clone()], []);
        let folders = vec![text(&a)];

        let plan = supervisor.check(&folders, |_| false, 0, no_signal);
        assert_eq!(plan.unregister.as_slice(), std::slice::from_ref(&a));
        let plan = supervisor.check(&folders, |_| false, 0, no_signal);
        assert_eq!(plan, Plan::default(), "still gone: nothing to do");

        let plan = supervisor.check(&folders, |_| true, 0, no_signal);
        assert_eq!(plan.register.as_slice(), std::slice::from_ref(&a));
        assert_eq!(plan.reconcile.as_slice(), std::slice::from_ref(&a));
    }

    #[test]
    fn a_folder_removed_from_the_library_is_forgotten() {
        let a = root("a");
        let mut supervisor = Supervisor::start([a.clone()], []);
        // 移出图库时 folders_remove 自己注销监听；看护线程不再管这个根。
        let plan = supervisor.check(&[], |_| true, 0, no_signal);
        assert_eq!(plan, Plan::default());
        let plan = supervisor.check(&[text(&a)], |_| false, 0, no_signal);
        assert_eq!(plan.unregister, Vec::<PathBuf>::new());
    }

    #[test]
    fn a_change_without_events_is_a_loss_only_on_the_second_look() {
        let a = root("a");
        let mut supervisor = Supervisor::start([a.clone()], []);
        let folders = vec![text(&a)];
        let lit = Arc::new(AtomicBool::new(false));
        let mut make = fake_signals(&lit);
        let _ = supervisor.check(&folders, |_| true, 0, &mut make);

        // 目录树里变过，提示还没到：第一次只记下。
        lit.store(true, Ordering::SeqCst);
        let plan = supervisor.check(&folders, |_| true, 0, &mut make);
        assert_eq!(
            plan,
            Plan::default(),
            "events may still be in the debounce window"
        );

        // 第二次检查仍然没有提示：丢了。重新注册这一根，并对账。
        let plan = supervisor.check(&folders, |_| true, 0, &mut make);
        assert_eq!(plan.unregister.as_slice(), std::slice::from_ref(&a));
        assert_eq!(plan.register.as_slice(), std::slice::from_ref(&a));
        assert_eq!(plan.reconcile.as_slice(), std::slice::from_ref(&a));
        assert!(
            !lit.load(Ordering::SeqCst),
            "the signal is consumed once handled"
        );
    }

    #[test]
    fn a_slow_event_is_not_mistaken_for_a_loss() {
        let a = root("a");
        let mut supervisor = Supervisor::start([a.clone()], []);
        let folders = vec![text(&a)];
        let lit = Arc::new(AtomicBool::new(false));
        let mut make = fake_signals(&lit);
        let _ = supervisor.check(&folders, |_| true, 0, &mut make);

        lit.store(true, Ordering::SeqCst);
        let plan = supervisor.check(&folders, |_| true, 0, &mut make);
        assert_eq!(plan, Plan::default());

        // 提示到了（入口收到的提示数变了）。
        let plan = supervisor.check(&folders, |_| true, 5, &mut make);
        assert_eq!(plan, Plan::default());
        assert!(
            !lit.load(Ordering::SeqCst),
            "the signal is consumed once its events have arrived"
        );

        // 之后再有变化而没有提示，仍然要两轮才判定。
        lit.store(true, Ordering::SeqCst);
        let plan = supervisor.check(&folders, |_| true, 5, &mut make);
        assert_eq!(plan, Plan::default());
        let plan = supervisor.check(&folders, |_| true, 5, &mut make);
        assert_eq!(plan.reconcile.as_slice(), std::slice::from_ref(&a));
    }

    #[test]
    fn a_root_without_a_signal_is_only_checked_for_being_online() {
        let a = root("a");
        let mut supervisor = Supervisor::start([a.clone()], []);
        let folders = vec![text(&a)];
        // 提示数一直不变：没有信号就谈不上“信号亮了却没提示”。
        let plan = supervisor.check(&folders, |_| true, 0, no_signal);
        assert_eq!(plan, Plan::default());
        let plan = supervisor.check(&folders, |_| true, 0, no_signal);
        assert_eq!(plan, Plan::default());
    }

    #[cfg(windows)]
    #[test]
    fn the_kernel_signal_lights_up_for_a_new_file_and_is_armed_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        std::fs::create_dir(&root).unwrap();
        let mut signal = kernel_signal(&root).expect("change notification");

        assert!(!signal.changed(), "nothing happened yet");
        std::fs::write(root.join("a.jpg"), b"x").unwrap();
        assert!(signal.changed(), "a new file lights it up");

        signal.arm();
        assert!(
            !signal.changed(),
            "armed again: waiting for the next change"
        );

        // 子目录里的变化也算（监视整棵树）。
        std::fs::create_dir(root.join("sub")).unwrap();
        assert!(signal.changed(), "a new directory lights it up");
        drop(signal);
    }

    #[cfg(windows)]
    #[test]
    fn a_missing_tree_has_no_signal() {
        let dir = tempfile::tempdir().unwrap();
        assert!(kernel_signal(&dir.path().join("nope")).is_none());
    }

    /// 生产环境用的句柄：操作真的监听器；监听器停掉之后返回错误而不是 panic。
    #[test]
    fn the_shared_watcher_handle_drives_the_real_watcher() {
        use crate::scanner::watcher::create_watcher;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        std::fs::create_dir(&root).unwrap();
        let (watcher, _rx, _ingress) = create_watcher(200).unwrap();
        let shared = SharedWatcher::new(watcher);

        WatcherHandle::register(&shared, &root).unwrap();
        WatcherHandle::unregister(&shared, &root).unwrap();
        // 没有注册过的路径再注销一次：Windows 上什么都不做，Linux 的 inotify 后端会报
        // “No watch was found”。看护线程的“先注销再注册”忽略这一次的结果，所以两种
        // 行为下随后的注册都必须成功。
        let again = WatcherHandle::unregister(&shared, &root);
        if let Err(e) = &again {
            assert!(
                e.contains("No watch was found"),
                "unwatching an unknown path failed for an unexpected reason: {e}"
            );
        }
        WatcherHandle::register(&shared, &root).unwrap();
        assert!(
            WatcherHandle::register(&shared, &dir.path().join("nope")).is_err(),
            "a missing directory cannot be watched"
        );

        *shared.lock().unwrap() = None;
        assert_eq!(
            WatcherHandle::register(&shared, &root),
            Err("the watcher is stopped".into())
        );
    }

    struct Noop;

    impl WatcherHandle for Noop {
        fn register(&self, _root: &Path) -> Result<(), String> {
            Ok(())
        }
        fn unregister(&self, _root: &Path) -> Result<(), String> {
            Ok(())
        }
    }

    fn test_db(dir: &Path) -> DbPool {
        let db_path = dir.join("library.db");
        let db = r2d2::Pool::builder()
            .max_size(2)
            .build(r2d2_sqlite::SqliteConnectionManager::file(&db_path))
            .unwrap();
        crate::db::schema::run_migrations(&db.get().unwrap(), &db_path).unwrap();
        db
    }

    #[test]
    fn the_loop_stops_when_asked_to() {
        let dir = tempfile::tempdir().unwrap();
        let db = test_db(dir.path());
        let (tx, _rx) = std::sync::mpsc::sync_channel(4);
        let ingress = Arc::new(WatchIngress::new(tx));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                run(
                    Context {
                        db,
                        ingress,
                        handle: Arc::new(Noop),
                        registered: Vec::new(),
                        unavailable: Vec::new(),
                        poll: Duration::from_millis(50),
                        checkpoint: Duration::from_millis(120),
                    },
                    stop,
                )
            })
        };
        // 让它跑过几次检查（包括一次检查点），再停。
        std::thread::sleep(Duration::from_millis(300));
        stop.store(true, Ordering::SeqCst);
        thread.join().unwrap();
    }

    #[test]
    fn the_loop_registers_a_root_that_appears_and_asks_for_a_reconcile() {
        let dir = tempfile::tempdir().unwrap();
        let db = test_db(dir.path());
        let root = dir.path().join("photos");
        db.get()
            .unwrap()
            .execute(
                "INSERT INTO watched_folders (path) VALUES (?1)",
                rusqlite::params![text(&root)],
            )
            .unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(4);
        let ingress = Arc::new(WatchIngress::new(tx));
        let registered = Arc::new(std::sync::Mutex::new(Vec::<PathBuf>::new()));

        struct Recording(Arc<std::sync::Mutex<Vec<PathBuf>>>);
        impl WatcherHandle for Recording {
            fn register(&self, root: &Path) -> Result<(), String> {
                self.0.lock().unwrap().push(root.to_path_buf());
                Ok(())
            }
            fn unregister(&self, _root: &Path) -> Result<(), String> {
                Ok(())
            }
        }

        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = Arc::clone(&stop);
            let registered = Arc::clone(&registered);
            let ingress = Arc::clone(&ingress);
            let unavailable = root.clone();
            std::thread::spawn(move || {
                run(
                    Context {
                        db,
                        ingress,
                        handle: Arc::new(Recording(registered)),
                        registered: Vec::new(),
                        unavailable: vec![unavailable],
                        poll: Duration::from_millis(50),
                        checkpoint: Duration::from_secs(3600),
                    },
                    stop,
                )
            })
        };

        // 目录出现之前什么都不做。
        std::thread::sleep(Duration::from_millis(160));
        assert!(registered.lock().unwrap().is_empty());

        std::fs::create_dir(&root).unwrap();
        let mut saw_reconcile = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            // 入口这边登记的对账请求：消费线程平时取走它，这里直接取。
            if ingress.take_reconcile_request().is_some() {
                saw_reconcile = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        stop.store(true, Ordering::SeqCst);
        thread.join().unwrap();

        assert_eq!(*registered.lock().unwrap(), [root]);
        assert!(saw_reconcile, "a root that appears is reconciled");
    }
}
