//! 进程级资源计数：CPU 时间、峰值 RSS、读写字节数。
//!
//! Windows 走 `windows-sys`（`GetProcessTimes` / `GetProcessMemoryInfo` /
//! `GetProcessIoCounters`），Unix 走 `libc::getrusage`。不需要管理员权限。
//! 读字节数包含命中页缓存的读（它统计的是 `ReadFile` 等调用传输的字节），
//! 内存映射读（SQLite 的 mmap）不计入。

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessCounters {
    pub user_time: Duration,
    pub kernel_time: Duration,
    pub peak_rss_bytes: u64,
    pub rss_bytes: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub read_ops: u64,
}

/// 两个采样点之间的差值，即被测量代码段的资源消耗。
#[derive(Debug, Clone, Copy)]
pub struct Delta {
    pub wall: Duration,
    pub user: Duration,
    pub kernel: Duration,
    /// 进程启动以来的峰值 RSS（峰值无法在进程内重置，跨阶段比较时取较大者）
    pub process_peak_rss_bytes: u64,
    pub rss_delta_bytes: i64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub read_ops: u64,
}

impl Delta {
    pub fn cpu(&self) -> Duration {
        self.user + self.kernel
    }

    /// 平均占用的核心数 = CPU 时间 / 墙钟时间。
    pub fn avg_cores(&self) -> f64 {
        let wall = self.wall.as_secs_f64().max(1e-9);
        self.cpu().as_secs_f64() / wall
    }

    pub fn mb_per_sec(&self, bytes: u64) -> f64 {
        bytes as f64 / 1_048_576.0 / self.wall.as_secs_f64().max(1e-9)
    }
}

impl ProcessCounters {
    pub fn capture() -> Self {
        platform::capture()
    }

    pub fn since(&self, earlier: &ProcessCounters, wall: Duration) -> Delta {
        Delta {
            wall,
            user: self.user_time.saturating_sub(earlier.user_time),
            kernel: self.kernel_time.saturating_sub(earlier.kernel_time),
            process_peak_rss_bytes: self.peak_rss_bytes,
            rss_delta_bytes: self.rss_bytes as i64 - earlier.rss_bytes as i64,
            read_bytes: self.read_bytes.saturating_sub(earlier.read_bytes),
            write_bytes: self.write_bytes.saturating_sub(earlier.write_bytes),
            read_ops: self.read_ops.saturating_sub(earlier.read_ops),
        }
    }
}

/// 执行 `f` 并返回结果与期间的资源差值。
pub fn measure<T>(f: impl FnOnce() -> T) -> (T, Delta) {
    let before = ProcessCounters::capture();
    let start = Instant::now();
    let value = f();
    let wall = start.elapsed();
    let after = ProcessCounters::capture();
    (value, after.since(&before, wall))
}

#[cfg(windows)]
mod platform {
    use super::ProcessCounters;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{FILETIME, HANDLE};
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessIoCounters, GetProcessTimes, IO_COUNTERS,
    };

    /// FILETIME 是自 1601-01-01 起的 100 ns 计数；这里只关心差值。
    fn filetime(t: FILETIME) -> Duration {
        let ticks = ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
        Duration::from_secs(ticks / 10_000_000) + Duration::from_nanos((ticks % 10_000_000) * 100)
    }

    pub fn capture() -> ProcessCounters {
        let mut c = ProcessCounters::default();
        unsafe {
            let proc: HANDLE = GetCurrentProcess();
            let mut creation: FILETIME = std::mem::zeroed();
            let mut exit: FILETIME = std::mem::zeroed();
            let mut kernel: FILETIME = std::mem::zeroed();
            let mut user: FILETIME = std::mem::zeroed();
            if GetProcessTimes(proc, &mut creation, &mut exit, &mut kernel, &mut user) != 0 {
                c.kernel_time = filetime(kernel);
                c.user_time = filetime(user);
            }
            let mut pmc: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            if GetProcessMemoryInfo(proc, &mut pmc, pmc.cb) != 0 {
                c.peak_rss_bytes = pmc.PeakWorkingSetSize as u64;
                c.rss_bytes = pmc.WorkingSetSize as u64;
            }
            let mut io: IO_COUNTERS = std::mem::zeroed();
            if GetProcessIoCounters(proc, &mut io) != 0 {
                c.read_bytes = io.ReadTransferCount;
                c.write_bytes = io.WriteTransferCount;
                c.read_ops = io.ReadOperationCount;
            }
        }
        c
    }
}

#[cfg(unix)]
mod platform {
    use super::ProcessCounters;
    use std::time::Duration;

    pub fn capture() -> ProcessCounters {
        let mut c = ProcessCounters::default();
        unsafe {
            let mut ru: libc::rusage = std::mem::zeroed();
            libc::getrusage(libc::RUSAGE_SELF, &mut ru);
            c.user_time = Duration::new(
                ru.ru_utime.tv_sec as u64,
                (ru.ru_utime.tv_usec * 1000) as u32,
            );
            c.kernel_time = Duration::new(
                ru.ru_stime.tv_sec as u64,
                (ru.ru_stime.tv_usec * 1000) as u32,
            );
            // Linux 的 ru_maxrss 单位是 KB，macOS 是字节。
            #[cfg(target_os = "linux")]
            let peak = (ru.ru_maxrss as u64).saturating_mul(1024);
            #[cfg(not(target_os = "linux"))]
            let peak = ru.ru_maxrss as u64;
            c.peak_rss_bytes = peak;
            c.rss_bytes = peak;
            // 块设备 I/O；Linux 在 RUSAGE_SELF 上通常报 0，只能作为参考。
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                c.read_bytes = (ru.ru_inblock as u64).saturating_mul(512);
                c.write_bytes = (ru.ru_oublock as u64).saturating_mul(512);
            }
        }
        c
    }
}

#[cfg(not(any(windows, unix)))]
mod platform {
    use super::ProcessCounters;
    pub fn capture() -> ProcessCounters {
        ProcessCounters::default()
    }
}
