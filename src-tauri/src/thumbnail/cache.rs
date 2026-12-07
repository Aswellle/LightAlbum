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
// API 不变：SharedCache / ThumbnailCache / new_shared / 所有方法签名均保持，
// 其他模块无需改动。

use lru::LruCache;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

// ─────────────────────────────────────────────────────────
//  常量
// ─────────────────────────────────────────────────────────

pub const DEFAULT_MAX_BYTES: u64 = 5 * 1024 * 1024 * 1024; // 5GB
pub const MAX_INDEX_ENTRIES: usize = 100_000;

// ─────────────────────────────────────────────────────────
//  CacheEntry（不变）
// ─────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct CacheEntry {
    path: PathBuf,
    size_bytes: u64,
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
}

impl ThumbnailCache {
    pub fn new(thumb_dir: PathBuf, max_bytes: u64) -> Self {
        let cap = NonZeroUsize::new(MAX_INDEX_ENTRIES).expect("MAX_INDEX_ENTRIES must be > 0");
        Self {
            lru: LruCache::new(cap),
            used_bytes: 0,
            max_bytes,
            thumb_dir,
        }
    }

    fn key(photo_id: &str, size_suffix: &str) -> String {
        format!("{photo_id}:{size_suffix}")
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

    /// 记录新生成的缩略图（path 已写入磁盘）
    pub fn insert(&mut self, photo_id: &str, size_suffix: &str, path: PathBuf) {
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
        let target = (self.max_bytes as f64 * 0.90) as u64;
        let protected_path = self.lru.peek(protected_key).map(|entry| entry.path.clone());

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
                    // 索引里没有可逐出的条目（通常是启动时 rebuild_usage
                    // 只统计了磁盘、没有填充 LRU）。退化为按 mtime 扫描磁盘。
                    self.evict_oldest_from_disk(protected_path.as_deref(), target);
                    break;
                }
            }
        }
    }

    /// 索引为空时的兜底：按修改时间从旧到新删除磁盘文件。
    fn evict_oldest_from_disk(&mut self, protected: Option<&Path>, target: u64) {
        let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
        let Ok(read) = std::fs::read_dir(&self.thumb_dir) else {
            return;
        };
        for bucket in read.flatten() {
            let bucket_path = bucket.path();
            if !bucket_path.is_dir() {
                continue;
            }
            let Ok(files_in_bucket) = std::fs::read_dir(&bucket_path) else {
                continue;
            };
            for file in files_in_bucket.flatten() {
                let path = file.path();
                if !path.is_file() || protected == Some(path.as_path()) {
                    continue;
                }
                let Ok(meta) = file.metadata() else { continue };
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                files.push((path, meta.len(), modified));
            }
        }
        files.sort_by_key(|(_, _, modified)| *modified);
        for (path, size, _) in files {
            if self.used_bytes <= target {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                self.used_bytes = self.used_bytes.saturating_sub(size);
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
    pub fn set_max_bytes(&mut self, max_bytes: u64) {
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

    // ── 启动时重建索引（不变）────────────────────────────

    pub fn rebuild_usage(&mut self) {
        // 索引以 photo_id:size 为键，无法从磁盘文件名反推 photo_id；
        // 因此这里清空旧索引，只保留磁盘总占用。后续 insert 会重新填充，
        // 超限时由 evict_oldest_from_disk 兜底。
        self.lru.clear();
        let mut total = 0u64;
        if let Ok(read) = std::fs::read_dir(&self.thumb_dir) {
            for bucket in read.flatten() {
                let bucket_path = bucket.path();
                if !bucket_path.is_dir() {
                    continue;
                }
                if let Ok(files) = std::fs::read_dir(&bucket_path) {
                    for file in files.flatten() {
                        total += file.metadata().map(|m| m.len()).unwrap_or(0);
                    }
                }
            }
        }
        self.used_bytes = total;
        tracing::info!(
            "ThumbnailCache: {} entries, {:.1} MB / {:.1} MB ({:.1}%)",
            self.entry_count(),
            total as f64 / 1_048_576.0,
            self.max_bytes as f64 / 1_048_576.0,
            self.usage_percent(),
        );
    }
}

// ─────────────────────────────────────────────────────────
//  类型别名（不变）
// ─────────────────────────────────────────────────────────

pub type SharedCache = Arc<Mutex<ThumbnailCache>>;

pub fn new_shared(thumb_dir: PathBuf, max_bytes: u64) -> SharedCache {
    Arc::new(Mutex::new(ThumbnailCache::new(thumb_dir, max_bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuild_usage_does_not_evict_the_newly_inserted_thumbnail() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = dir.path().join("aa");
        std::fs::create_dir_all(&bucket).unwrap();

        // 模拟启动时已有 100 字节缩略图（LRU 索引为空）。
        let old = bucket.join("old.s.webp");
        std::fs::write(&old, vec![0u8; 100]).unwrap();

        let mut cache = ThumbnailCache::new(dir.path().to_path_buf(), 50);
        cache.rebuild_usage();
        assert_eq!(cache.used_bytes(), 100);

        // 新生成 60 字节缩略图：必须保留，旧的 100 字节按 mtime 兜底删除。
        let new = bucket.join("new.s.webp");
        std::fs::write(&new, vec![1u8; 60]).unwrap();
        cache.insert("photo-new", "s", new.clone());

        assert!(
            new.exists(),
            "newly generated thumbnail must survive eviction"
        );
        assert!(!old.exists(), "old unindexed thumbnail should be evicted");
        assert_eq!(cache.used_bytes(), 60);
    }

    #[test]
    fn lowering_max_bytes_evicts_least_recently_used_entries() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = dir.path().join("bb");
        std::fs::create_dir_all(&bucket).unwrap();

        let mut cache = ThumbnailCache::new(dir.path().to_path_buf(), 1_000);
        for (id, size) in [("p1", 100u8), ("p2", 100), ("p3", 100)] {
            let path = bucket.join(format!("{id}.s.webp"));
            std::fs::write(&path, vec![size; 100]).unwrap();
            cache.insert(id, "s", path);
        }
        assert_eq!(cache.used_bytes(), 300);

        cache.set_max_bytes(150);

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
}
