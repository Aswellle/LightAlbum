// src-tauri/src/scanner/budget.rs
//
// 索引读取的并发预算。
//
// 扫描和对账读取文件时原来直接用 Rayon 的全局池：线程数等于逻辑核数，一个批次就能
// 把所有核心占满；缩略图、RAW 预览、OCR 各有自己的并发，彼此不知道对方的存在。
//
// 这里给索引读取（用户导入、对账、watcher 提示的核实）一个共用的专用池，留出两个核
// 给界面和文件系统回调，同时限制同时打开读取的文件数：机械盘、网络盘上并发读只会
// 互相拖慢，开着实时防护的 Windows 上每次打开都要同步等一次扫描。预算是**排队**而
// 不是丢弃——拿不到线程或读取槽位的文件等着轮到自己，不会因此漏掉。
//
// 生命周期：`shared()` 在第一次用到时建池，线程随进程结束；没有需要显式停掉的后台
// 循环。建不出池时退回在调用线程上逐个处理：慢，但一个文件都不会漏。

use std::sync::{Condvar, Mutex, OnceLock};

use rayon::prelude::*;

/// 留给界面与文件系统回调的逻辑核数。
const RESERVED_CORES: usize = 2;
/// 同时打开读取的文件数上限。
pub const DEFAULT_READ_PERMITS: usize = 4;

/// 索引读取可用的线程与读取槽位。
pub struct ReadBudget {
    pool: Pool,
    reads: Semaphore,
}

/// 建不出专用线程池（系统线程资源不足）时退回逐个处理。
enum Pool {
    Owned(rayon::ThreadPool),
    Inline,
}

impl ReadBudget {
    /// 进程内共用的预算：线程数 = max(1, 逻辑核数 − 2)，读取并发 = [`DEFAULT_READ_PERMITS`]。
    /// 用户导入、对账、watcher 提示的核实都用它，三者的并发加起来不会超过预算。
    pub fn shared() -> &'static ReadBudget {
        static SHARED: OnceLock<ReadBudget> = OnceLock::new();
        SHARED.get_or_init(|| ReadBudget::new(default_threads(), DEFAULT_READ_PERMITS))
    }

    /// `threads` 为 0 时按 1 处理；`read_permits` 为 0 时按 1 处理。
    pub fn new(threads: usize, read_permits: usize) -> Self {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads.max(1))
            .thread_name(|i| format!("scan-reader-{i}"))
            .build();
        let pool = match pool {
            Ok(pool) => Pool::Owned(pool),
            Err(e) => {
                tracing::error!(
                    "Cannot start the scan reader pool ({e}); files are read one at a time"
                );
                Pool::Inline
            }
        };
        ReadBudget {
            pool,
            reads: Semaphore::new(read_permits.max(1)),
        }
    }

    /// 在预算内对一批条目并行执行 `work`，结果与输入顺序一致。条目按值交出去
    /// （里面可能有只能在一个线程里用的句柄）。
    pub fn map<T: Send, R: Send>(
        &self,
        items: Vec<T>,
        work: impl Fn(T) -> R + Sync + Send,
    ) -> Vec<R> {
        match &self.pool {
            Pool::Owned(pool) => pool.install(|| items.into_par_iter().map(work).collect()),
            Pool::Inline => items.into_iter().map(work).collect(),
        }
    }

    /// 同 [`Self::map`]，条目借用。
    pub fn map_ref<T: Sync, R: Send>(
        &self,
        items: &[T],
        work: impl Fn(&T) -> R + Sync + Send,
    ) -> Vec<R> {
        match &self.pool {
            Pool::Owned(pool) => pool.install(|| items.par_iter().map(work).collect()),
            Pool::Inline => items.iter().map(work).collect(),
        }
    }

    /// 读文件之前取一个读取槽位，离开作用域时归还。槽位只罩住文件的打开、读取与关闭。
    pub fn read_slot(&self) -> Permit<'_> {
        self.reads.acquire()
    }

    /// 读取线程数。退回逐个处理时为 1。
    pub fn threads(&self) -> usize {
        match &self.pool {
            Pool::Owned(pool) => pool.current_num_threads(),
            Pool::Inline => 1,
        }
    }

    /// 同时打开读取的文件数上限。
    pub fn read_permits(&self) -> usize {
        self.reads.permits
    }
}

/// 专用池的默认线程数：逻辑核数留出 [`RESERVED_CORES`] 个之后剩下的，至少 1 个。
pub fn default_threads() -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(RESERVED_CORES + 2);
    cores.saturating_sub(RESERVED_CORES).max(1)
}

/// 计数信号量：没有空闲槽位时阻塞等待。
struct Semaphore {
    permits: usize,
    free: Mutex<usize>,
    released: Condvar,
}

impl Semaphore {
    fn new(permits: usize) -> Self {
        Semaphore {
            permits,
            free: Mutex::new(permits),
            released: Condvar::new(),
        }
    }

    fn acquire(&self) -> Permit<'_> {
        let mut free = self.lock();
        while *free == 0 {
            free = self
                .released
                .wait(free)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        *free -= 1;
        Permit { semaphore: self }
    }

    fn release(&self) {
        *self.lock() += 1;
        self.released.notify_one();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, usize> {
        self.free
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 一个读取槽位的持有凭证，`Drop` 时归还。
pub struct Permit<'a> {
    semaphore: &'a Semaphore,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.semaphore.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::walker::FileEntry;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn entries(n: usize) -> Vec<FileEntry> {
        (0..n)
            .map(|i| FileEntry {
                path: std::path::PathBuf::from(format!("/photos/{i:05}.jpg")),
                file_name: format!("{i:05}.jpg"),
                file_size: i as u64,
                modified_at: chrono::Utc::now(),
            })
            .collect()
    }

    #[test]
    fn results_keep_the_input_order() {
        let budget = ReadBudget::new(4, 2);
        let got = budget.map(entries(500), |entry| {
            std::thread::sleep(std::time::Duration::from_micros(
                (entry.file_size % 7) * 100,
            ));
            entry.file_size
        });
        assert_eq!(got, (0..500).collect::<Vec<_>>());

        let got = budget.map_ref(&entries(50), |entry| entry.file_size * 2);
        assert_eq!(got, (0..50).map(|n| n * 2).collect::<Vec<_>>());
    }

    /// 条目按值交出去：里面装一个只能在一条线程里用的东西也行。
    #[test]
    fn items_are_handed_over_by_value() {
        let budget = ReadBudget::new(4, 2);
        let got = budget.map(entries(20), |entry| entry.path);
        assert_eq!(got.len(), 20);
        assert!(got[3].ends_with("00003.jpg"));
    }

    #[test]
    fn no_more_files_are_read_at_once_than_permits() {
        let budget = ReadBudget::new(8, 3);
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        budget.map(entries(200), |entry| {
            let slot = budget.read_slot();
            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_micros(entry.file_size % 5));
            active.fetch_sub(1, Ordering::SeqCst);
            drop(slot);
        });
        assert!(
            peak.load(Ordering::SeqCst) <= 3,
            "peak {}",
            peak.load(Ordering::SeqCst)
        );
    }

    #[test]
    fn a_single_permit_serializes_reads() {
        let budget = ReadBudget::new(4, 1);
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        budget.map(entries(100), |_| {
            let slot = budget.read_slot();
            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_micros(200));
            active.fetch_sub(1, Ordering::SeqCst);
            drop(slot);
        });
        assert_eq!(peak.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn limits_below_one_are_raised_to_one() {
        let budget = ReadBudget::new(0, 0);
        let got = budget.map(entries(10), |entry| entry.file_size);
        assert_eq!(got, (0..10).collect::<Vec<_>>());
        assert_eq!(budget.threads(), 1);
        assert_eq!(budget.read_permits(), 1);
        let _slot = budget.read_slot();
    }

    #[test]
    fn a_slot_dropped_early_is_returned() {
        let budget = ReadBudget::new(1, 1);
        let done = AtomicUsize::new(0);
        budget.map(entries(50), |_| {
            {
                let _slot = budget.read_slot();
            }
            done.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(done.load(Ordering::SeqCst), 50);
    }

    #[test]
    fn the_shared_budget_leaves_room_for_the_ui() {
        assert_eq!(ReadBudget::shared().threads(), default_threads());
        assert_eq!(ReadBudget::shared().read_permits(), DEFAULT_READ_PERMITS);
        assert!(std::ptr::eq(ReadBudget::shared(), ReadBudget::shared()));
    }
}
