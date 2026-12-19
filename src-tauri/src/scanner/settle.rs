// src-tauri/src/scanner/settle.rs
//
// 文件稳定性检测：读之前先等文件停止变化，读完之后再核对一次。
//
// 相机、同步工具、编辑器写入文件需要时间，而文件系统事件可能在文件写完
// 之前就到。把写到一半的状态写进数据库（大小、哈希、尺寸）比晚一点索引
// 更糟：哈希会对不上任何真实内容，之后“内容是否变化”的判断全部失真。
//
// 等待有上限：到上限仍在变化的路径返回为“未稳定”，调用方这一轮不读它，
// 稍后（或者在下一条提示到来时）再试。有人开着句柄写的路径同样直接返回为
// “未稳定”，不在这一批里干等。
//
// 最后一次修改离现在足够久的路径不用等：扫描一个旧图库时不该为每个文件
// 多停一个采样间隔。
//
// 这里也提供 `is_gone`：判断“文件是不是真的没了”的唯一口径，扫描的缺失检测
// 和 watcher 的删除确认共用，两边的结论才一致。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// 两次采样之间的间隔，也是小文件需要保持不变的时长。
pub const SETTLE_INTERVAL: Duration = Duration::from_millis(150);

/// 单批最长等待。一批里的路径一起采样，所以这只是一个批次的总等待，
/// 不随路径数量累加。
pub const SETTLE_MAX_WAIT: Duration = Duration::from_secs(3);

/// 大文件需要保持不变的时长上限。
pub const SETTLE_WINDOW_MAX: Duration = Duration::from_secs(2);

/// 假设的慢速写入速度（字节 / 秒）：按它写完这个文件要多久，就要求文件保持
/// 不变多久。
const SLOW_WRITER_BYTES_PER_SEC: f64 = 50.0 * 1024.0 * 1024.0;

/// 判断“最后一次修改离现在足够久”时多让出的余量。
///
/// 有的文件系统 mtime 只有秒级精度（exFAT、FAT、HFS+）：写入发生在这一秒的
/// 末尾，读出来的时间戳却指向这一秒的开头，看起来比实际早了将近一秒。
const MTIME_SLACK: Duration = Duration::from_secs(1);

/// 一个文件要保持不变多久才算写完。
///
/// 小文件看 `interval` 就够；大文件按 [`SLOW_WRITER_BYTES_PER_SEC`] 写完它所需
/// 的时间计，最长 [`SETTLE_WINDOW_MAX`]。慢速拷贝时两次写入之间可能停顿超过
/// 一个采样间隔，只看固定的间隔会把这种停顿当成“写完了”。调用方给的采样
/// 间隔比上限还长时以它为准。
pub fn stable_window(len: u64, interval: Duration) -> Duration {
    let slow = len as f64 / SLOW_WRITER_BYTES_PER_SEC;
    let lower = interval.as_secs_f64();
    let upper = SETTLE_WINDOW_MAX.as_secs_f64().max(lower);
    Duration::from_secs_f64(slow.clamp(lower, upper))
}

/// 一次 stat 里用来判断“读的过程中文件有没有变”的几个字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
    pub is_dir: bool,
}

impl Stamp {
    pub fn of(path: &Path) -> io::Result<Self> {
        let meta = fs::metadata(path)?;
        Ok(Stamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            is_dir: meta.is_dir(),
        })
    }
}

/// 路径是否确实不存在。
///
/// 只有“没有这个文件”才算不存在。权限不足、卷不可达这类读不出状态的情况
/// 一律当作还在：宁可暂时漏掉一次缺失判定，也不能把只是读不到的照片标成
/// 消失——标成缺失的照片会从图库里隐藏。用 `symlink_metadata` 是为了不跟随
/// 链接，判断的是路径本身。
pub fn is_gone(path: &Path) -> bool {
    matches!(
        fs::symlink_metadata(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound
    )
}

/// 最后一次修改是否已经远超过这个路径的稳定窗口。
///
/// 只是“不用再观察”的依据，不是“稳定”的结论：Windows 上有人开着句柄写时
/// 大小和时间戳可能迟迟不更新，所以复查时照样确认没有写句柄。
/// 取不到 mtime、或者 mtime 在未来，一律当作刚刚改过。
fn untouched_for(stamp: Stamp, interval: Duration) -> bool {
    let Some(modified) = stamp.modified else {
        return false;
    };
    let Ok(age) = SystemTime::now().duration_since(modified) else {
        return false;
    };
    age >= stable_window(stamp.len, interval) + MTIME_SLACK
}

/// 是否还有别的进程开着这个文件写。
///
/// Windows 上用“只允许读共享”的方式打开一次：已经有人持有写句柄时，这次
/// 打开会被拒绝（共享冲突）。写文件的程序（相机、同步盘、编辑器）通常写完
/// 才关句柄，所以这比只看时间准。其它平台没有对应的机制，一律返回 false。
pub fn is_held_open_for_write(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        const ERROR_LOCK_VIOLATION: i32 = 33;
        // 打不开的其它原因（权限等）不算“有人正在写”，交给后面的读取去报错。
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .map_or_else(
                |e| {
                    matches!(
                        e.raw_os_error(),
                        Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
                    )
                },
                |_| false,
            )
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// 一批路径的稳定性检测结果。
pub struct Settled {
    /// 已经稳定的路径及其最后一次采样，调用方读完之后再 stat 一次与它比对。
    pub stamps: HashMap<PathBuf, Stamp>,
    /// 到达等待上限时仍在变化的路径：这一轮不读。
    pub unstable: HashSet<PathBuf>,
}

impl Settled {
    pub fn is_unstable(&self, path: &Path) -> bool {
        self.unstable.contains(path)
    }
}

/// 等一批文件的大小与 mtime 稳定下来。
///
/// 每个路径有自己的稳定窗口（见 [`stable_window`]），从它最后一次变化算起；
/// 到窗口时大小与 mtime 都没变、并且没有进程开着它写，才算稳定。
///
/// 采样时已经不存在的路径不会出现在结果里（调用方按“路径已消失”处理）。
pub fn wait_stable(paths: &[PathBuf], interval: Duration, max_wait: Duration) -> Settled {
    let started = Instant::now();
    let deadline = started + max_wait;
    let mut settled = Settled {
        stamps: HashMap::with_capacity(paths.len()),
        unstable: HashSet::new(),
    };
    // 还在观察的路径：最后一次采样，以及它从什么时候起没有再变。
    let mut watching: HashMap<PathBuf, (Stamp, Instant)> = HashMap::new();
    for path in paths {
        if let Ok(stamp) = Stamp::of(path) {
            // 最后一次修改离现在足够久的路径不必再观察一个窗口：第一轮复查通过就算稳定。
            let window = stable_window(stamp.len, interval);
            let since = if untouched_for(stamp, interval) {
                started.checked_sub(window + max_wait).unwrap_or(started)
            } else {
                started
            };
            watching.insert(path.clone(), (stamp, since));
        }
    }

    while !watching.is_empty() {
        let now = Instant::now();
        if now >= deadline {
            settled.unstable.extend(watching.keys().cloned());
            break;
        }

        // 到了各自窗口的路径现在复查；没到的，等到最近的一个窗口。
        let mut due: Vec<PathBuf> = Vec::new();
        let mut next = deadline;
        for (path, (stamp, since)) in &watching {
            let ready = *since + stable_window(stamp.len, interval);
            if ready <= now {
                due.push(path.clone());
            } else if ready < next {
                next = ready;
            }
        }
        if due.is_empty() {
            std::thread::sleep((next - now).min(interval));
            continue;
        }

        for path in due {
            let Some((before, _)) = watching.get(&path).copied() else {
                continue;
            };
            match Stamp::of(&path) {
                Ok(stamp) if stamp == before => {
                    // 大小与 mtime 都没变。目录不需要再看；文件还要确认没有进程开着它写。
                    if !stamp.is_dir && is_held_open_for_write(&path) {
                        // 写的人还开着它：这一轮不读。调用方有自己的重试，不在这一批里干等。
                        settled.unstable.insert(path.clone());
                        watching.remove(&path);
                    } else {
                        settled.stamps.insert(path.clone(), stamp);
                        watching.remove(&path);
                    }
                }
                Ok(stamp) => {
                    // 采样期间变了：从现在起重新等。
                    watching.insert(path, (stamp, now));
                }
                Err(_) => {
                    // 采样期间消失：改名或删除，交给对应的提示处理。
                    watching.remove(&path);
                }
            }
        }
    }
    settled
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    #[test]
    fn unchanged_file_is_stable_with_its_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        fs::write(&path, b"hello").unwrap();

        let settled = wait_stable(
            std::slice::from_ref(&path),
            SETTLE_INTERVAL,
            SETTLE_MAX_WAIT,
        );

        assert!(!settled.is_unstable(&path));
        let stamp = settled.stamps[&path];
        assert_eq!(stamp.len, 5);
        assert!(!stamp.is_dir);
        assert_eq!(stamp, Stamp::of(&path).unwrap());
    }

    #[test]
    fn directory_is_stable_and_flagged_as_directory() {
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join("album");
        fs::create_dir(&inner).unwrap();

        let settled = wait_stable(
            std::slice::from_ref(&inner),
            SETTLE_INTERVAL,
            SETTLE_MAX_WAIT,
        );

        assert!(settled.stamps[&inner].is_dir);
    }

    #[test]
    fn larger_files_get_a_longer_window_up_to_the_cap() {
        assert_eq!(stable_window(1, SETTLE_INTERVAL), SETTLE_INTERVAL);

        // 按 50 MB/s 写：10 MB 要 200 ms，50 MB 要 1 s，100 MB 起到达 2 s 的上限。
        let mb = 1024 * 1024;
        assert_eq!(
            stable_window(10 * mb, SETTLE_INTERVAL),
            Duration::from_millis(200)
        );
        assert_eq!(
            stable_window(50 * mb, SETTLE_INTERVAL),
            Duration::from_secs(1)
        );
        assert_eq!(stable_window(100 * mb, SETTLE_INTERVAL), SETTLE_WINDOW_MAX);
        assert_eq!(stable_window(200 * mb, SETTLE_INTERVAL), SETTLE_WINDOW_MAX);

        // 采样间隔本身比窗口长时不缩短。
        assert_eq!(
            stable_window(1, Duration::from_secs(3)),
            Duration::from_secs(3)
        );
    }

    #[test]
    fn file_growing_past_the_deadline_is_reported_unstable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("growing.jpg");
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(b"x").unwrap();
        file.flush().unwrap();

        // 一个一直写到检测结束之后的写入线程。
        let writer_path = path.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let writer_stop = Arc::clone(&stop);
        let writer = std::thread::spawn(move || {
            let mut file = fs::OpenOptions::new()
                .append(true)
                .open(&writer_path)
                .unwrap();
            let mut state = 0u64;
            while !writer_stop.load(std::sync::atomic::Ordering::Relaxed) {
                state = state.wrapping_mul(6364136222376793005).wrapping_add(1);
                file.write_all(&state.to_be_bytes()).unwrap();
                std::thread::sleep(Duration::from_millis(40));
            }
        });

        let settled = wait_stable(
            std::slice::from_ref(&path),
            Duration::from_millis(60),
            Duration::from_millis(400),
        );
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        writer.join().unwrap();

        assert!(settled.is_unstable(&path));
        assert!(!settled.stamps.contains_key(&path));
    }

    #[test]
    fn file_removed_during_settle_is_not_in_the_result() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone.jpg");
        fs::write(&path, b"hello").unwrap();
        let dir_path = dir.path().to_path_buf();

        let remover = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            fs::remove_file(dir_path.join("gone.jpg")).unwrap();
        });

        // 窗口给得比删除晚得多：全部测试并行跑、机器负载高时，50 毫秒的睡眠
        // 可能被拖长，但复查无论如何都在它之后。
        let settled = wait_stable(
            std::slice::from_ref(&path),
            Duration::from_millis(600),
            Duration::from_secs(2),
        );
        remover.join().unwrap();

        assert!(!settled.stamps.contains_key(&path));
        assert!(!settled.is_unstable(&path));
    }

    /// 把文件的 mtime 推到过去。
    fn modified_ago(path: &Path, ago: Duration) {
        let then = SystemTime::now() - ago;
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(then)
            .unwrap();
    }

    #[test]
    fn a_path_untouched_for_a_while_is_stable_without_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.jpg");
        fs::write(&path, b"archived").unwrap();
        modified_ago(&path, Duration::from_secs(3600));

        let started = Instant::now();
        let settled = wait_stable(
            std::slice::from_ref(&path),
            SETTLE_INTERVAL,
            SETTLE_MAX_WAIT,
        );

        // 正常是几毫秒；要是不跳过等待，至少得停一个采样间隔（150 毫秒）。
        // 上限给到 1 秒是留给并行跑测试时的调度延迟。
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "an untouched path was still made to wait"
        );
        assert_eq!(settled.stamps.get(&path), Some(&Stamp::of(&path).unwrap()));
    }

    #[test]
    fn a_freshly_written_path_is_still_observed_for_a_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.jpg");
        fs::write(&path, b"just written").unwrap();
        let interval = Duration::from_millis(200);

        let started = Instant::now();
        let settled = wait_stable(std::slice::from_ref(&path), interval, SETTLE_MAX_WAIT);

        assert!(
            started.elapsed() >= interval,
            "a fresh path was not observed"
        );
        assert!(settled.stamps.contains_key(&path));
    }

    #[test]
    fn only_an_old_enough_timestamp_skips_the_wait() {
        let mut stamp = Stamp {
            len: 1,
            // 刚过窗口、但不到余量：秒级精度的文件系统上这可能是一秒内写的。
            modified: Some(SystemTime::now() - SETTLE_INTERVAL - Duration::from_millis(500)),
            is_dir: false,
        };
        assert!(!untouched_for(stamp, SETTLE_INTERVAL));

        stamp.modified = Some(SystemTime::now() - SETTLE_WINDOW_MAX - MTIME_SLACK);
        assert!(untouched_for(stamp, SETTLE_INTERVAL));

        // 时间在未来（时钟不一致、exFAT 的本地时间）：不信任。
        stamp.modified = Some(SystemTime::now() + Duration::from_secs(3600));
        assert!(!untouched_for(stamp, SETTLE_INTERVAL));

        // 取不到 mtime。
        stamp.modified = None;
        assert!(!untouched_for(stamp, SETTLE_INTERVAL));
    }

    #[cfg(windows)]
    #[test]
    fn an_untouched_path_someone_still_writes_is_not_stable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("edited.jpg");
        let mut writer = fs::File::create(&path).unwrap();
        writer.write_all(b"new content").unwrap();
        writer.flush().unwrap();
        modified_ago(&path, Duration::from_secs(3600));

        // 时间戳很旧，但写的人开着句柄：时间戳可能只是还没更新。
        let settled = wait_stable(
            std::slice::from_ref(&path),
            SETTLE_INTERVAL,
            SETTLE_MAX_WAIT,
        );
        assert!(settled.is_unstable(&path));
        assert!(!settled.stamps.contains_key(&path));

        drop(writer);
        let settled = wait_stable(
            std::slice::from_ref(&path),
            SETTLE_INTERVAL,
            SETTLE_MAX_WAIT,
        );
        assert!(settled.stamps.contains_key(&path));
    }

    #[test]
    fn only_a_missing_path_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().join("here.jpg");
        fs::write(&present, b"hello").unwrap();

        assert!(!is_gone(&present));
        assert!(!is_gone(dir.path()));
        assert!(is_gone(&dir.path().join("gone.jpg")));
    }

    #[cfg(windows)]
    #[test]
    fn a_file_someone_still_writes_is_not_stable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slow.jpg");
        let mut writer = fs::File::create(&path).unwrap();
        writer.write_all(b"first chunk").unwrap();
        writer.flush().unwrap();

        // 写的人没有关句柄：即使内容暂时不变，也不算写完。
        let settled = wait_stable(
            std::slice::from_ref(&path),
            Duration::from_millis(50),
            Duration::from_millis(400),
        );
        assert!(settled.is_unstable(&path), "写句柄还开着，不应判定为稳定");

        // 只读的句柄不算写；写句柄关掉之后就稳定。
        let _reader = fs::File::open(&path).unwrap();
        drop(writer);
        assert!(!is_held_open_for_write(&path));
        let settled = wait_stable(
            std::slice::from_ref(&path),
            Duration::from_millis(50),
            Duration::from_secs(2),
        );
        assert!(settled.stamps.contains_key(&path));
    }

    #[cfg(not(windows))]
    #[test]
    fn held_open_check_is_always_false_here() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        fs::write(&path, b"x").unwrap();
        assert!(!is_held_open_for_write(&path));
    }
}
