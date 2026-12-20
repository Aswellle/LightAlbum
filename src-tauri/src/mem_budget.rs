// src-tauri/src/mem_budget.rs
//
// 内存许可：按字节计的池子。
//
// 有些一次性分配的大小由文件本身决定，读之前就知道：把整张图解码成位图（宽 × 高 × 4）、
// 把 TIFF 系文件整个读进内存来解析元数据。几张大图同时解，峰值可以把内存压爆；可它们
// 之间本来没有先后依赖，等一等没有任何代价。
//
// 做之前按估价从池子里取许可，不够就等别人做完再开始。池子只限制同时进行的总量，不会
// 因为文件大就拒绝处理；单文件的上限由各处的调用方自己定（损坏的文件头会在那里被拦下）。
//
// 池子总量是物理内存的四分之一（限制在 256 MB 到 4 GB 之间）。要不小于整个池子的那一个
// 单独进行：等其它许可全部归还之后才开始，期间小请求也让它先拿到，免得它被源源不断的
// 小请求饿死。
//
// 生命周期：`shared()` 在第一次用到时建池，随进程结束；许可靠 `Drop` 归还，没有需要
// 显式停掉的后台循环。

use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

/// 池子总量占物理内存的比例（分之一）。
const SHARE_OF_RAM: u64 = 4;
/// 池子总量的下限：内存很少的机器也得能同时解一张 12 MP 的图和几张小图。
const MIN_TOTAL: u64 = 256 * 1024 * 1024;
/// 池子总量的上限：后台解码不必占用更多。
const MAX_TOTAL: u64 = 4 * 1024 * 1024 * 1024;
/// 查不到物理内存时按这个数估算。
const ASSUMED_RAM: u64 = 8 * 1024 * 1024 * 1024;

/// 按字节计的内存许可池。
pub struct ByteBudget {
    total: u64,
    state: Mutex<State>,
    released: Condvar,
}

#[derive(Debug)]
struct State {
    /// 还能给出的字节数。
    free: u64,
    /// 正在等整池空闲的大请求个数。
    big_waiters: u32,
}

impl ByteBudget {
    /// 进程内共用的池子：物理内存的四分之一，限制在 256 MB 到 4 GB 之间。
    /// 缩略图 / OCR 的解码与索引时的整文件读取共用它。
    pub fn shared() -> &'static ByteBudget {
        static SHARED: OnceLock<ByteBudget> = OnceLock::new();
        SHARED.get_or_init(|| ByteBudget::new(budget_for(physical_memory())))
    }

    pub fn new(total: u64) -> Self {
        ByteBudget {
            total,
            state: Mutex::new(State {
                free: total,
                big_waiters: 0,
            }),
            released: Condvar::new(),
        }
    }

    /// 池子总量。
    pub fn total(&self) -> u64 {
        self.total
    }

    /// 取 `bytes` 字节的许可，不够时等到别人归还。
    ///
    /// 不小于池子总量的那一个单独进行：等其它许可全部归还之后才开始。
    pub fn acquire(&self, bytes: u64) -> Permit<'_> {
        let mut state = self.lock();
        if bytes >= self.total {
            state.big_waiters += 1;
        }
        while !Self::can_take(&state, bytes, self.total) {
            state = self
                .released
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        if bytes >= self.total {
            state.big_waiters -= 1;
        }
        state.free = state.free.saturating_sub(bytes);
        Permit {
            budget: self,
            bytes,
        }
    }

    /// 现在够不够：够就立刻取，不够返回 `None`（不等待）。
    pub fn try_acquire(&self, bytes: u64) -> Option<Permit<'_>> {
        let mut state = self.lock();
        Self::can_take(&state, bytes, self.total).then(|| {
            state.free = state.free.saturating_sub(bytes);
            Permit {
                budget: self,
                bytes,
            }
        })
    }

    fn can_take(state: &State, bytes: u64, total: u64) -> bool {
        if bytes >= total {
            // 大请求要整池空闲。
            state.free == total
        } else {
            // 有大请求在等：小请求让它先，否则它可能一直等不到整池空闲。
            bytes <= state.free && state.big_waiters == 0
        }
    }

    fn release(&self, bytes: u64) {
        {
            let mut state = self.lock();
            state.free = state.free.saturating_add(bytes).min(self.total);
        }
        self.released.notify_all();
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 一个许可的持有凭证，`Drop` 时归还。
pub struct Permit<'a> {
    budget: &'a ByteBudget,
    bytes: u64,
}

impl Permit<'_> {
    /// 这个许可占着的字节数。
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.budget.release(self.bytes);
    }
}

/// 物理内存对应的池子总量。
fn budget_for(ram: Option<u64>) -> u64 {
    (ram.unwrap_or(ASSUMED_RAM) / SHARE_OF_RAM).clamp(MIN_TOTAL, MAX_TOTAL)
}

/// 物理内存的字节数；查不到时为 `None`。
#[cfg(windows)]
fn physical_memory() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: `status` 是有效的可写结构，`dwLength` 按文档设置为结构大小；
    // 函数只写入这个结构。
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut status) != 0).then_some(status.ullTotalPhys)
    }
}

/// 物理内存的字节数；查不到时为 `None`。
#[cfg(unix)]
fn physical_memory() -> Option<u64> {
    // SAFETY: sysconf 只读取一个系统整数，不涉及指针参数。
    unsafe {
        let pages = libc::sysconf(libc::_SC_PHYS_PAGES);
        let page_size = libc::sysconf(libc::_SC_PAGESIZE);
        (pages > 0 && page_size > 0).then_some((pages as u64) * (page_size as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, Instant};

    /// 等一个结果；超时返回 `None`。只用于“应该很快完成”的断言。
    fn soon<T>(rx: mpsc::Receiver<T>) -> Option<T> {
        rx.recv_timeout(Duration::from_secs(20)).ok()
    }

    /// 一直等到条件成立；20 秒内不成立就失败。
    fn until(mut condition: impl FnMut() -> bool, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !condition() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn permits_add_up_to_the_total_and_come_back_on_drop() {
        let budget = ByteBudget::new(100);
        let a = budget.acquire(60);
        assert_eq!(a.bytes(), 60);
        assert!(budget.try_acquire(50).is_none(), "only 40 left");
        let b = budget.try_acquire(40).unwrap();
        assert_eq!(b.bytes(), 40);
        drop((a, b));
        assert!(budget.try_acquire(100).is_some(), "everything is back");
    }

    #[test]
    fn a_permit_beyond_the_total_runs_alone() {
        let budget = ByteBudget::new(100);
        let alone = budget.acquire(500);
        // 它占着池子：别的都得等，哪怕只要 1 个字节。
        assert!(budget.try_acquire(1).is_none());
        drop(alone);
        assert!(budget.try_acquire(100).is_some());
        // 归还的量不超过池子总量：500 字节的许可归还后池子仍然是 100。
        drop(budget.try_acquire(1));
        let _all = budget.acquire(100);
        assert!(budget.try_acquire(1).is_none());
    }

    #[test]
    fn waiters_proceed_once_memory_is_released() {
        let budget = Arc::new(ByteBudget::new(100));
        let held = budget.acquire(100);

        let (tx, rx) = mpsc::channel();
        let waiter = {
            let budget = Arc::clone(&budget);
            std::thread::spawn(move || {
                let _permit = budget.acquire(60);
                tx.send(()).unwrap();
            })
        };

        // 许可还占着：它不可能开始。
        assert!(rx.recv_timeout(Duration::from_millis(150)).is_err());
        drop(held);
        assert!(soon(rx).is_some(), "waiter proceeds after release");
        waiter.join().unwrap();
    }

    #[test]
    fn a_huge_request_waits_for_everyone_else_to_finish() {
        let budget = Arc::new(ByteBudget::new(100));
        let small = budget.acquire(30);

        let (tx, rx) = mpsc::channel();
        let huge = {
            let budget = Arc::clone(&budget);
            std::thread::spawn(move || {
                let _permit = budget.acquire(500);
                tx.send(()).unwrap();
            })
        };

        // 还有 30 字节没归还：单独跑的那一个不能开始。
        assert!(rx.recv_timeout(Duration::from_millis(150)).is_err());
        drop(small);
        assert!(
            soon(rx).is_some(),
            "huge request starts once the pool is empty"
        );
        huge.join().unwrap();
    }

    /// 大请求在等整池空闲的时候，小请求即使放得下也让它先：不然持续不断的小请求
    /// 可以让大请求永远等不到。
    #[test]
    fn small_requests_yield_to_a_huge_one_that_is_waiting() {
        let budget = Arc::new(ByteBudget::new(100));
        let held = budget.acquire(30);

        let (tx, rx) = mpsc::channel();
        let huge = {
            let budget = Arc::clone(&budget);
            std::thread::spawn(move || {
                let _permit = budget.acquire(500);
                tx.send(()).unwrap();
            })
        };
        until(
            || budget.lock().big_waiters == 1,
            "the huge request is waiting",
        );

        // 还剩 70 字节，50 本来放得下；但大请求排在前面。
        assert!(budget.try_acquire(50).is_none());

        drop(held);
        assert!(soon(rx).is_some(), "huge request gets the whole pool");
        huge.join().unwrap();
        // 它做完了，小请求又能取了。
        assert!(budget.try_acquire(50).is_some());
    }

    #[test]
    fn the_budget_is_a_quarter_of_ram_within_limits() {
        const GB: u64 = 1024 * 1024 * 1024;
        assert_eq!(budget_for(Some(16 * GB)), 4 * GB);
        assert_eq!(budget_for(Some(8 * GB)), 2 * GB);
        assert_eq!(budget_for(Some(64 * GB)), MAX_TOTAL);
        assert_eq!(budget_for(Some(512 * 1024 * 1024)), MIN_TOTAL);
        assert_eq!(budget_for(None), 2 * GB);
    }

    #[test]
    fn the_shared_budget_comes_from_this_machine() {
        let budget = ByteBudget::shared();
        assert_eq!(budget.total(), budget_for(physical_memory()));
        assert!(budget.total() >= MIN_TOTAL && budget.total() <= MAX_TOTAL);
        assert!(std::ptr::eq(budget, ByteBudget::shared()));
    }
}
