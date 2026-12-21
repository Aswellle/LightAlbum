// src-tauri/src/thumbnail/cache.rs
//
// 缩略图磁盘缓存管理
// Round-6（F-12）：O(N) VecDeque+retain → O(1) lru::LruCache
//
// 问题根因：
//   get() 调用 self.order.retain(|s| s != &k) 将访问项移到队首。
//   retain() 是 O(N)，遍历整个 VecDeque 比较每个 key。
//   thumbnail_get_path 是热路径（每个可见 GridItem 都调用），
//   100K 缓存条目时每次访问约 100K 次字符串比较。
//
// 修复方案：
//   用 lru::LruCache<String, CacheEntry> 替代 VecDeque<String> + HashMap。
//   lru crate 内部用双向链表 + HashMap 实现 O(1) get/put/pop_lru。
//   字节驱逐逻辑保持不变（pop_lru() 逐出最旧条目直到低于阈值）。
//
// 冷状态下的逐出：
//   索引以 photo_id:size 为键，启动时无法从磁盘文件名反推 photo_id，所以每次启动
//   之后索引都是空的（“冷”），只有磁盘总占用。占用超过上限、而索引里还没有可逐出
//   的条目时，只能按修改时间删磁盘上最旧的文件。
//   以前这发生在持有缓存锁的时候：每插入一张缩略图，就遍历、收集并排序整个缩略图
//   目录，所有缩略图 worker 都在等它。现在：
//   - 磁盘扫描在锁外进行，只保留最旧的一批候选（有上限），逐出直接从候选里取；
//   - 删除按小批在锁内做，批与批之间放开锁；
//   - 冷逐出同一时刻只有一个线程做，其它 worker 不等它；
//   - 候选用完了还超限就再扫一次，直到降下来，或者磁盘上再没有本次运行之前写入
//     的文件。
//   只有本次运行开始之前就在磁盘上的文件才会成为候选：本次运行里写入的缩略图都在
//   索引里，由 LRU 管理。
//
// 对外的是模块级函数：[`new_shared`]、[`insert_sizes`]、[`set_max_bytes`]、
// [`rebuild_usage`]。会扫磁盘的三件事只在模块级提供，它们把扫描放在锁外；
// `ThumbnailCache` 上不再有持锁扫描的版本。

use lru::LruCache;
use std::collections::{BinaryHeap, VecDeque};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, SystemTime};

// ─────────────────────────────────────────────────────────
//  常量
// ─────────────────────────────────────────────────────────

pub const DEFAULT_MAX_BYTES: u64 = 5 * 1024 * 1024 * 1024; // 5GB
pub const MAX_INDEX_ENTRIES: usize = 100_000;
/// 冷状态下最多记下多少个逐出候选（按修改时间最旧的一批）。用完了再扫一次磁盘。
#[cfg(not(test))]
const COLD_CANDIDATES: usize = 20_000;
/// 测试里用小一点的上限：几个文件就能走到“候选用完再扫一次”。
#[cfg(test)]
const COLD_CANDIDATES: usize = 4;
/// 冷逐出每批最多删多少个文件。删除在锁内做，批与批之间放开锁。
#[cfg(not(test))]
const COLD_EVICT_BATCH: usize = 64;
/// 测试里一批只删 3 个：十几个文件就能走到“分几批删”。
#[cfg(test)]
const COLD_EVICT_BATCH: usize = 3;
/// 文件的修改时间比“本次运行开始”早这么多，才算本次运行之前的文件。文件时间戳的
/// 精度比系统时钟粗，刚写完的文件可能带着略早的时间戳。
const SESSION_MARGIN: Duration = Duration::from_secs(2);

// ─────────────────────────────────────────────────────────
//  CacheEntry（不变）
// ─────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct CacheEntry {
    path: PathBuf,
    size_bytes: u64,
}

/// 索引之外、可能需要逐出的一个磁盘文件：扫描时记下的大小与修改时间。
///
/// 逐出时再核对一次：对不上说明文件在扫描之后被重写（它现在是索引里的新条目），
/// 不删。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ColdCandidate {
    path: PathBuf,
    size_bytes: u64,
    modified: SystemTime,
}

impl Ord for ColdCandidate {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // BinaryHeap 是最大堆：修改时间最新的排在最前面，超过上限时先弹出它。
        self.modified
            .cmp(&other.modified)
            .then_with(|| self.path.cmp(&other.path))
    }
}
impl PartialOrd for ColdCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

// ─────────────────────────────────────────────────────────
//  ThumbnailCache
// ─────────────────────────────────────────────────────────

pub struct ThumbnailCache {
    /// F-12: 用 lru::LruCache 替代 VecDeque<String> + HashMap<String, CacheEntry>
    /// get() / put() / pop_lru() 均为 O(1) 均摊
    lru: LruCache<String, CacheEntry>,
    /// 已使用磁盘字节数
    used_bytes: u64,
    /// 最大磁盘字节数
    max_bytes: u64,
    /// 缩略图根目录（用于删除文件）
    thumb_dir: PathBuf,
    /// 本次运行开始的时间。早于它的文件才会成为冷逐出的候选。
    session_start: SystemTime,
    /// 冷状态下的逐出候选，按修改时间从旧到新。
    cold: VecDeque<ColdCandidate>,
    /// 索引里没有可逐出的条目、候选也用完了，还需要一次冷逐出（见模块级 [`insert_sizes`]）。
    pending_scan: bool,
    /// 冷逐出的令牌：同一时刻只让一个线程做，见 [`evict_cold`]。
    scan_turn: Arc<Mutex<()>>,
}

impl ThumbnailCache {
    pub fn new(thumb_dir: PathBuf, max_bytes: u64) -> Self {
        let cap = NonZeroUsize::new(MAX_INDEX_ENTRIES).expect("MAX_INDEX_ENTRIES must be > 0");
        Self {
            lru: LruCache::new(cap),
            used_bytes: 0,
            max_bytes,
            thumb_dir,
            session_start: SystemTime::now(),
            cold: VecDeque::new(),
            pending_scan: false,
            scan_turn: Arc::new(Mutex::new(())),
        }
    }

    fn key(photo_id: &str, size_suffix: &str) -> String {
        format!("{photo_id}:{size_suffix}")
    }

    /// 降到上限的九成为止：多逐出一截，免得每插一张都要再逐出一张。
    fn target(&self) -> u64 {
        (self.max_bytes as f64 * 0.90) as u64
    }

    // ── 查询（F-12 核心：get 从 O(N) → O(1)）──────────────

    /// 查询缓存中是否有该缩略图，并将其标记为最近使用
    /// F-12: lru.get() 内部 O(1)，不再调用 O(N) retain()
    pub fn get(&mut self, photo_id: &str, size_suffix: &str) -> Option<&Path> {
        let k = Self::key(photo_id, size_suffix);

        // lru.get() 自动将 k 移到 MRU 位置（O(1)）
        // 需要先取出 path 检查文件是否存在
        let path_exists = self.lru.get(&k).map(|e| e.path.clone()).map(|p| p.exists());

        match path_exists {
            Some(true) => self.lru.get(&k).map(|e| e.path.as_path()),
            Some(false) => {
                // 文件被外部删除，清理缓存条目
                self.remove_entry(&k);
                None
            }
            None => None,
        }
    }

    /// 直接按路径检查（不更新 LRU 顺序，用于 pipeline 判断是否需要重新生成）
    pub fn exists(&self, photo_id: &str, size_suffix: &str) -> bool {
        let k = Self::key(photo_id, size_suffix);
        // peek() 不改变 LRU 顺序
        self.lru.peek(&k).map(|e| e.path.exists()).unwrap_or(false)
    }

    // ── 写入（O(1)）──────────────────────────────────────

    /// 记录新生成的缩略图（path 已写入磁盘）。
    ///
    /// 索引是冷的而磁盘又超了的时候，这里只登记一次冷逐出（[`Self::pending_scan`]），
    /// 由调用方在锁外完成：见模块级的 [`insert_sizes`]。
    fn insert(&mut self, photo_id: &str, size_suffix: &str, path: PathBuf) {
        let k = Self::key(photo_id, size_suffix);

        // 若已有旧条目，先移除以正确计算 used_bytes
        if let Some(old) = self.lru.peek(&k) {
            self.used_bytes = self.used_bytes.saturating_sub(old.size_bytes);
        }

        // LruCache 在容量满时会静默丢弃最旧条目（put 的返回值被忽略会
        // 导致文件与 used_bytes 泄漏）。先手动逐出，再写入新条目。
        if !self.lru.contains(&k) && self.lru.len() >= self.lru.cap().get() {
            if let Some((_, old)) = self.lru.pop_lru() {
                self.used_bytes = self.used_bytes.saturating_sub(old.size_bytes);
                let _ = std::fs::remove_file(&old.path);
            }
        }

        let size_bytes = path.metadata().map(|m| m.len()).unwrap_or(0);
        self.used_bytes += size_bytes;
        self.lru.put(k.clone(), CacheEntry { path, size_bytes });

        // 字节超限：逐出 LRU 条目直到低于阈值；绝不逐出刚写入的条目。
        self.evict_if_needed(&k);
    }

    // ── 驱逐（LRU，O(1) per eviction）──────────────────

    fn evict_if_needed(&mut self, protected_key: &str) {
        let target = self.target();

        while self.used_bytes > self.max_bytes {
            // 找到最旧且不是刚写入的条目。pop_lru 会移出条目；若恰好是
            // 受保护条目，则原样放回并继续找下一条。
            let mut skipped = 0usize;
            let mut victim: Option<CacheEntry> = None;
            let len = self.lru.len();
            while skipped < len {
                match self.lru.pop_lru() {
                    Some((key, entry)) if key == protected_key => {
                        self.lru.put(key, entry.clone());
                        skipped += 1;
                    }
                    Some((_, entry)) => {
                        victim = Some(entry);
                        break;
                    }
                    None => break,
                }
            }

            match victim {
                Some(entry) => {
                    self.used_bytes = self.used_bytes.saturating_sub(entry.size_bytes);
                    let _ = std::fs::remove_file(&entry.path);
                    if self.used_bytes <= target {
                        break;
                    }
                }
                None => {
                    // 索引里没有可逐出的条目（启动之后还没记下任何缩略图）：
                    // 删磁盘上最旧的文件。
                    self.evict_oldest_from_disk();
                    break;
                }
            }
        }
    }

    /// 索引为空时的兜底：按修改时间从旧到新删除磁盘文件。
    ///
    /// 删除由 [`evict_cold`] 分批做、候选用完了还要扫磁盘，都不适合在锁内进行：
    /// 这里只登记，等调用方在锁外完成。
    fn evict_oldest_from_disk(&mut self) {
        self.pending_scan = true;
    }

    /// 从候选里由旧到新删除，直到降到 `target` 以下，或者这一批
    /// （[`COLD_EVICT_BATCH`] 个）用完。
    fn evict_from_candidates(&mut self, target: u64) {
        for _ in 0..COLD_EVICT_BATCH {
            if self.used_bytes <= target {
                break;
            }
            let Some(candidate) = self.cold.pop_front() else {
                break;
            };
            match std::fs::metadata(&candidate.path) {
                // 扫描之后没人动过它：删掉。
                Ok(meta)
                    if meta.len() == candidate.size_bytes
                        && meta.modified().ok() == Some(candidate.modified) =>
                {
                    if std::fs::remove_file(&candidate.path).is_ok() {
                        self.used_bytes = self.used_bytes.saturating_sub(candidate.size_bytes);
                    }
                }
                // 扫描之后被重写：现在是索引里的新条目，不删。它按新大小记在
                // used_bytes 里，扫描时记下的旧大小不再对应任何文件。
                Ok(_) => {
                    self.used_bytes = self.used_bytes.saturating_sub(candidate.size_bytes);
                }
                // 已经不在了：扫描时记下的占用要扣掉。
                Err(_) => {
                    self.used_bytes = self.used_bytes.saturating_sub(candidate.size_bytes);
                }
            }
        }
    }

    fn remove_entry(&mut self, key: &str) {
        if let Some(entry) = self.lru.pop(key) {
            self.used_bytes = self.used_bytes.saturating_sub(entry.size_bytes);
            let _ = std::fs::remove_file(&entry.path);
        }
    }

    /// 显式驱逐单个条目（不删除磁盘文件——调用方已自行删除或即将删除）。
    /// 用于 photos_purge / photos_purge_data：照片被删除后，其缩略图缓存索引
    /// 必须立刻失效，否则 used_bytes 记录的是已不存在文件的大小，
    /// 直到下次 rebuild_usage() 之前会持续偏离磁盘真实占用。
    pub fn evict(&mut self, photo_id: &str, size_suffix: &str) {
        let k = Self::key(photo_id, size_suffix);
        if let Some(entry) = self.lru.pop(&k) {
            self.used_bytes = self.used_bytes.saturating_sub(entry.size_bytes);
        }
    }

    // ── 统计 ──────────────────────────────────────────────

    pub fn used_bytes(&self) -> u64 {
        self.used_bytes
    }
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// 运行时调整缓存上限。上限降低时立即按 LRU 驱逐，直到回落到阈值内。
    fn set_max_bytes(&mut self, max_bytes: u64) {
        self.max_bytes = max_bytes.max(1);
        if self.used_bytes > self.max_bytes {
            // 没有正在写入的条目，不需要保护任何 key。
            self.evict_if_needed("");
        }
    }

    pub fn entry_count(&self) -> usize {
        self.lru.len()
    }

    pub fn usage_percent(&self) -> f64 {
        if self.max_bytes == 0 {
            return 0.0;
        }
        (self.used_bytes as f64 / self.max_bytes as f64 * 100.0).min(100.0)
    }

    /// 还有没有一次冷逐出没做完：索引是冷的、候选又不够，占用仍然超限。
    fn pending_scan(&self) -> bool {
        self.pending_scan
    }

    /// 用一次磁盘扫描的结果更新状态：索引清空，占用为磁盘总量，候选为最旧的一批。
    fn apply_scan(&mut self, scan: DiskScan) {
        self.lru.clear();
        self.used_bytes = scan.total_bytes;
        self.cold = scan.oldest;
        self.pending_scan = false;
    }

    fn log_usage(&self) {
        tracing::info!(
            "ThumbnailCache: {} entries, {:.1} MB / {:.1} MB ({:.1}%)",
            self.entry_count(),
            self.used_bytes as f64 / 1_048_576.0,
            self.max_bytes as f64 / 1_048_576.0,
            self.usage_percent(),
        );
    }
}

// ─────────────────────────────────────────────────────────
//  磁盘扫描（不持锁）
// ─────────────────────────────────────────────────────────

struct DiskScan {
    total_bytes: u64,
    /// 修改时间早于 `before` 的文件里最旧的一批，由旧到新。
    oldest: VecDeque<ColdCandidate>,
}

/// 这个文件是不是在 `session_start` 之前（本次运行开始之前）写的。
fn written_before_session(modified: SystemTime, session_start: SystemTime) -> bool {
    // 扣不掉余量的时间戳没有意义，当作不是。
    session_start
        .checked_sub(SESSION_MARGIN)
        .is_some_and(|limit| modified < limit)
}

/// 遍历缩略图目录：统计总占用，并找出 `before` 之前写入的、最旧的 `limit` 个文件。
///
/// 内存里只保留 `limit` 个候选，不随目录里的文件数增长。
fn scan_disk(thumb_dir: &Path, before: SystemTime, limit: usize) -> DiskScan {
    let mut total_bytes = 0u64;
    let mut newest_first: BinaryHeap<ColdCandidate> = BinaryHeap::new();
    let Ok(buckets) = std::fs::read_dir(thumb_dir) else {
        return DiskScan {
            total_bytes,
            oldest: VecDeque::new(),
        };
    };
    for bucket in buckets.flatten() {
        // 只扫描真实目录：缩略图目录里的符号链接/联接点不能把外部文件
        // 带进逐出候选（否则冷逐出会删掉缓存目录之外的文件）。
        let Ok(bucket_type) = bucket.file_type() else {
            continue;
        };
        if !bucket_type.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(bucket.path()) else {
            continue;
        };
        for file in files.flatten() {
            let Ok(file_type) = file.file_type() else {
                continue;
            };
            if !file_type.is_file() {
                continue;
            }
            let Ok(meta) = file.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            total_bytes += meta.len();
            let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            if !written_before_session(modified, before) {
                continue;
            }
            newest_first.push(ColdCandidate {
                path: file.path(),
                size_bytes: meta.len(),
                modified,
            });
            if newest_first.len() > limit {
                // 弹出的是最新的那个：留下的永远是最旧的 limit 个。
                newest_first.pop();
            }
        }
    }
    let mut oldest: Vec<ColdCandidate> = newest_first.into_iter().collect();
    oldest.sort();
    DiskScan {
        total_bytes,
        oldest: oldest.into(),
    }
}

// ─────────────────────────────────────────────────────────
//  共享缓存上的操作：把磁盘扫描放在锁外
// ─────────────────────────────────────────────────────────

/// 类型别名（不变）
pub type SharedCache = Arc<Mutex<ThumbnailCache>>;

pub fn new_shared(thumb_dir: PathBuf, max_bytes: u64) -> SharedCache {
    Arc::new(Mutex::new(ThumbnailCache::new(thumb_dir, max_bytes)))
}

fn lock(shared: &SharedCache) -> MutexGuard<'_, ThumbnailCache> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 刚才那一步登记了冷逐出：现在做（见 [`evict_cold`]）。
fn settle(shared: &SharedCache) {
    if lock(shared).pending_scan() {
        evict_cold(shared);
    }
}

/// 记录新生成的缩略图，必要时逐出旧文件。
///
/// 索引是冷的而磁盘又超了的时候，逐出需要一次磁盘扫描：扫描在锁外进行，其它
/// worker 不用等它。
pub fn insert_sizes(shared: &SharedCache, photo_id: &str, sizes: &[(&str, PathBuf)]) {
    {
        let mut cache = lock(shared);
        for (size_suffix, path) in sizes {
            cache.insert(photo_id, size_suffix, path.clone());
        }
    }
    settle(shared);
}

/// 运行时调整缓存上限；需要磁盘扫描时同样放在锁外。
pub fn set_max_bytes(shared: &SharedCache, max_bytes: u64) {
    lock(shared).set_max_bytes(max_bytes);
    settle(shared);
}

/// 重建索引：清空旧索引，统计磁盘占用，并记下最旧的一批候选。
///
/// 遍历在锁外进行，期间缩略图 worker 可以照常读写缓存。占用以扫描时的磁盘总量
/// 为准；遍历期间新生成的缩略图算在总量里，但不在索引里，要等下次运行才会成为
/// 逐出候选。
pub fn rebuild_usage(shared: &SharedCache) {
    let (thumb_dir, session_start) = {
        let cache = lock(shared);
        (cache.thumb_dir.clone(), cache.session_start)
    };
    let scan = scan_disk(&thumb_dir, session_start, COLD_CANDIDATES);
    let mut cache = lock(shared);
    cache.apply_scan(scan);
    cache.log_usage();
}

/// 冷逐出：索引里没有可逐出的条目，从候选里由旧到新删磁盘文件，直到降下来；候选
/// 用完了还超限就再扫一次磁盘（不持缓存锁），直到磁盘上再没有本次运行之前写入
/// 的文件。删除按小批进行，每一批之间放开缓存锁。
///
/// 同一时刻只有一个线程做这件事：拿到令牌的那个会做到占用降下来为止，没拿到的
/// 不等它，直接回去继续生成缩略图。
fn evict_cold(shared: &SharedCache) {
    let turn = lock(shared).scan_turn.clone();
    let _turn = match turn.try_lock() {
        Ok(turn) => turn,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    // 这一轮里候选是否非空、占用有没有变化：有候选却毫无变化，说明文件删不掉。
    let (mut had_candidates, mut progressed) = (false, false);
    loop {
        {
            let mut cache = lock(shared);
            // 排在后面的线程进来时，前面的已经做完。
            if !cache.pending_scan {
                return;
            }
            let before = cache.used_bytes;
            had_candidates |= !cache.cold.is_empty();
            let target = cache.target();
            cache.evict_from_candidates(target);
            progressed |= cache.used_bytes != before;
            if cache.used_bytes <= cache.max_bytes {
                cache.pending_scan = false;
                return;
            }
            if !cache.cold.is_empty() {
                continue;
            }
        }
        if had_candidates && !progressed {
            // 有候选却一个都删不掉（被别的进程占着、没有权限）：再扫也是同一批文件。
            let (over, max_bytes) = {
                let mut cache = lock(shared);
                cache.pending_scan = false;
                (
                    cache.used_bytes.saturating_sub(cache.max_bytes),
                    cache.max_bytes,
                )
            };
            tracing::warn!(
                "Thumbnail cache is {over} bytes over the limit of {max_bytes}; \
                 the oldest files could not be deleted"
            );
            return;
        }
        // 候选用完了还超限（或者还没有扫描过）：再扫一次，不持缓存锁。
        let (thumb_dir, session_start) = {
            let cache = lock(shared);
            (cache.thumb_dir.clone(), cache.session_start)
        };
        let scan = scan_disk(&thumb_dir, session_start, COLD_CANDIDATES);
        let mut cache = lock(shared);
        if scan.oldest.is_empty() {
            // 磁盘上只剩本次运行写入的文件，它们都在索引里；再扫也不会有新的候选。
            cache.pending_scan = false;
            tracing::warn!(
                "Thumbnail cache is {} bytes over the limit with nothing left to evict",
                cache.used_bytes.saturating_sub(cache.max_bytes)
            );
            return;
        }
        cache.cold = scan.oldest;
        had_candidates = false;
        progressed = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// 测试里都只插一档。
    fn insert(shared: &SharedCache, photo_id: &str, size_suffix: &str, path: PathBuf) {
        insert_sizes(shared, photo_id, &[(size_suffix, path)]);
    }

    /// 把文件的修改时间设成 `ago` 秒之前，让“最旧”的顺序确定。
    fn age(path: &Path, ago: u64) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(ago))
            .unwrap();
    }

    fn write(path: &Path, len: usize) {
        let mut file = std::fs::File::create(path).unwrap();
        file.write_all(&vec![7u8; len]).unwrap();
    }

    /// 缩略图按 `thumbnails/{aa}/{hash}.{size}.webp` 放：先建一个桶目录。
    fn bucket(temp: &tempfile::TempDir) -> PathBuf {
        let bucket = temp.path().join("aa");
        std::fs::create_dir_all(&bucket).unwrap();
        bucket
    }

    /// 目录里还剩哪些文件名（按名字排序）。
    fn remaining(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn rebuild_usage_does_not_evict_the_newly_inserted_thumbnail() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = bucket(&dir);

        // 模拟启动时已有 100 字节缩略图（LRU 索引为空）。
        let old = bucket.join("old.s.webp");
        write(&old, 100);
        age(&old, 3_600);

        let shared = new_shared(dir.path().to_path_buf(), 50);
        rebuild_usage(&shared);
        assert_eq!(lock(&shared).used_bytes(), 100);

        // 新生成 60 字节缩略图：必须保留，旧的 100 字节按 mtime 兜底删除。
        let fresh = bucket.join("fresh.s.webp");
        write(&fresh, 60);
        insert(&shared, "photo-new", "s", fresh.clone());

        assert!(
            fresh.exists(),
            "newly generated thumbnail must survive eviction"
        );
        assert!(!old.exists(), "old unindexed thumbnail should be evicted");
        assert_eq!(lock(&shared).used_bytes(), 60);
        assert!(!lock(&shared).pending_scan());
    }

    #[test]
    fn lowering_max_bytes_evicts_least_recently_used_entries() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = bucket(&dir);

        let shared = new_shared(dir.path().to_path_buf(), 1_000);
        for (id, size) in [("p1", 100u8), ("p2", 100), ("p3", 100)] {
            let path = bucket.join(format!("{id}.s.webp"));
            std::fs::write(&path, vec![size; 100]).unwrap();
            insert(&shared, id, "s", path);
        }
        assert_eq!(lock(&shared).used_bytes(), 300);

        set_max_bytes(&shared, 150);

        let cache = lock(&shared);
        assert!(cache.max_bytes() == 150);
        assert!(cache.used_bytes() <= 150);
        assert!(
            !bucket.join("p1.s.webp").exists(),
            "oldest entry should be evicted"
        );
        assert!(!bucket.join("p2.s.webp").exists());
        assert!(
            bucket.join("p3.s.webp").exists(),
            "most recent entry should survive"
        );
    }

    #[test]
    fn a_cold_cache_evicts_the_oldest_files_first_and_keeps_files_written_this_run() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = bucket(&dir);
        // 运行之前的三个文件：a 最旧，c 最新。
        let a = bucket.join("a.s.webp");
        let b = bucket.join("b.s.webp");
        let c = bucket.join("c.s.webp");
        write(&a, 100);
        age(&a, 3_000);
        write(&b, 100);
        age(&b, 2_000);
        write(&c, 100);
        age(&c, 1_000);

        let shared = new_shared(dir.path().to_path_buf(), 250);
        rebuild_usage(&shared);
        assert_eq!(lock(&shared).entry_count(), 0, "index starts cold");

        // 新缩略图 100 字节：总共 400，上限 250，要删掉最旧的两个。
        let fresh = bucket.join("fresh.m.webp");
        write(&fresh, 100);
        insert(&shared, "photo-fresh", "m", fresh.clone());

        assert!(fresh.exists(), "the thumbnail written now must survive");
        assert!(!a.exists(), "oldest file is evicted first");
        assert!(!b.exists(), "next oldest is evicted to get under the limit");
        assert!(c.exists(), "newest old file survives: 200 <= 250");
        assert_eq!(lock(&shared).used_bytes(), 200);
    }

    /// 旧文件比一次扫描保留的候选多：候选用完之后接着扫，直到降下来为止。
    /// 用户把上限从很大调小的时候就是这样。
    #[test]
    fn more_old_files_than_one_scan_keeps_are_evicted_too() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = bucket(&dir);
        // 10 个运行之前的文件，序号越大越新。
        for index in 0..10 {
            let path = bucket.join(format!("{index:02}.s.webp"));
            write(&path, 100);
            age(&path, 3_000 - index as u64);
        }

        let shared = new_shared(dir.path().to_path_buf(), 250);
        rebuild_usage(&shared);
        let cache = lock(&shared);
        assert_eq!(cache.used_bytes(), 1_000);
        assert_eq!(cache.cold.len(), COLD_CANDIDATES, "one scan keeps a few");
        drop(cache);

        let fresh = bucket.join("fresh.m.webp");
        write(&fresh, 100);
        insert(&shared, "photo-fresh", "m", fresh.clone());

        let cache = lock(&shared);
        // 1 100 要降到上限的九成（225）以下：删掉 9 个旧文件，只剩最新的一个。
        assert_eq!(cache.used_bytes(), 200);
        assert!(!cache.pending_scan());
        drop(cache);
        assert_eq!(remaining(&bucket), ["09.s.webp", "fresh.m.webp"]);
    }

    /// 一次要删的文件比一批多：分几批删完，结果与一批删完一样。
    #[test]
    fn a_large_cold_eviction_is_done_in_batches() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = bucket(&dir);
        let count = COLD_EVICT_BATCH * 5;
        for index in 0..count {
            let path = bucket.join(format!("{index:03}.s.webp"));
            write(&path, 10);
            age(&path, 3_600 + count as u64 - index as u64);
        }
        let total = (count * 10) as u64;
        let shared = new_shared(dir.path().to_path_buf(), total / 2);
        rebuild_usage(&shared);
        assert_eq!(lock(&shared).used_bytes(), total);

        let fresh = bucket.join("fresh.m.webp");
        write(&fresh, 10);
        insert(&shared, "photo-fresh", "m", fresh.clone());

        let cache = lock(&shared);
        assert!(fresh.exists());
        assert!(cache.used_bytes() <= total / 2, "{}", cache.used_bytes());
        assert!(!cache.pending_scan());
    }

    /// 有候选却一个都删不掉（被别的进程占着）：不能反复重扫，记一条日志就停。
    #[cfg(windows)]
    #[test]
    fn files_that_cannot_be_deleted_do_not_trap_the_eviction() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bucket = bucket(&dir);
        let old = bucket.join("old.s.webp");
        write(&old, 300);
        age(&old, 3_600);
        // 不带删除共享的句柄：它开着的时候删除会失败。
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&old)
            .unwrap();

        let shared = new_shared(dir.path().to_path_buf(), 250);
        rebuild_usage(&shared);
        let fresh = bucket.join("fresh.m.webp");
        write(&fresh, 100);
        insert(&shared, "photo-fresh", "m", fresh.clone());

        let cache = lock(&shared);
        assert!(old.exists());
        assert!(fresh.exists());
        assert_eq!(cache.used_bytes(), 400);
        assert!(!cache.pending_scan());
        drop(cache);
        drop(holder);
    }

    #[test]
    fn a_candidate_rewritten_after_the_scan_is_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = bucket(&dir);
        let old = bucket.join("old.s.webp");
        write(&old, 300);
        age(&old, 3_600);

        let shared = new_shared(dir.path().to_path_buf(), 250);
        rebuild_usage(&shared);

        // 扫描之后这个文件被重写成了一张新的缩略图（大小变了），并记进了索引。
        write(&old, 120);
        insert(&shared, "photo-old", "s", old.clone());

        assert!(old.exists(), "a rewritten file is a live thumbnail now");
        // 旧的 300 字节不再对应任何文件；占用是重写后记进索引的 120。
        let cache = lock(&shared);
        assert_eq!(cache.used_bytes(), 120);
        assert_eq!(cache.entry_count(), 1);
    }

    #[test]
    fn candidates_that_disappeared_stop_counting_against_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = bucket(&dir);
        let old = bucket.join("old.s.webp");
        write(&old, 300);
        age(&old, 3_600);

        let shared = new_shared(dir.path().to_path_buf(), 100);
        rebuild_usage(&shared);

        // 用户（或别的清理工具）在扫描之后删掉了它。
        std::fs::remove_file(&old).unwrap();

        let fresh = bucket.join("fresh.m.webp");
        write(&fresh, 50);
        insert(&shared, "photo-fresh", "m", fresh.clone());

        assert!(fresh.exists());
        assert_eq!(lock(&shared).used_bytes(), 50);
    }

    #[test]
    fn a_scan_keeps_only_the_oldest_files_and_only_those_older_than_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = bucket(&dir);
        for index in 0..12 {
            let path = bucket.join(format!("{index:02}.s.webp"));
            write(&path, 10);
            age(&path, 2_000 - index as u64);
        }
        let now = bucket.join("now.s.webp");
        write(&now, 99);

        // 扫描的是缓存根目录：缩略图在它下面的桶目录里。
        let scan = scan_disk(dir.path(), SystemTime::now(), 5);

        assert_eq!(scan.total_bytes, 12 * 10 + 99);
        let names: Vec<_> = scan
            .oldest
            .iter()
            .map(|c| c.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        // 最旧的 5 个，由旧到新；本次运行写的 now.s.webp 不在候选里。
        assert_eq!(
            names,
            [
                "00.s.webp",
                "01.s.webp",
                "02.s.webp",
                "03.s.webp",
                "04.s.webp"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_bucket_is_not_scanned_for_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let thumb_dir = dir.path().join("thumbnails");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&thumb_dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let external = outside.join("external.webp");
        write(&external, 10);
        age(&external, 3600);
        std::os::unix::fs::symlink(&outside, thumb_dir.join("aa")).unwrap();

        let scan = scan_disk(&thumb_dir, SystemTime::now(), COLD_CANDIDATES);
        assert_eq!(scan.total_bytes, 0);
        assert!(scan.oldest.is_empty());
    }

    #[test]
    fn lowering_the_limit_on_a_cold_cache_evicts_outside_the_caller() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = bucket(&dir);
        let old = bucket.join("old.s.webp");
        write(&old, 400);
        age(&old, 3_600);

        let shared = new_shared(dir.path().to_path_buf(), 1_000);
        rebuild_usage(&shared);
        set_max_bytes(&shared, 100);

        assert!(!old.exists());
        assert_eq!(lock(&shared).used_bytes(), 0);
    }
}
