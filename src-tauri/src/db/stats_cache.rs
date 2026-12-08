//! P-01：图库统计的 revision 缓存。
//!
//! `library_stats` 是 7 条全表聚合（总数、收藏数、相册数、总字节、格式分布、
//! 相机分布、日期范围、近 12 个月计数）。侧边栏、统计面板和若干组件都会
//! 读它，同一 revision 下反复执行没有意义——10 万行图库上每次约 60–120 ms
//! 的纯 CPU 与 I/O。
//!
//! 这里按 `(revision)` 缓存最近一次结果：
//!
//! - revision 由所有会改变图库数据的批次推进（扫描、watcher、写操作）；
//! - revision 未变 → 直接复用缓存，不碰数据库；
//! - revision 变化 → 重算并替换。
//!
//! 私密相册隔离由 `library_stats` 自身的 SQL 保证，缓存只保存已经脱敏的
//! 结果，不会因为复用而泄漏私密照片的数量。

use crate::db::search::LibraryStats;
use std::sync::Mutex;

/// 单条缓存槽：记录产生结果时的 revision。
#[derive(Default)]
pub struct StatsCache {
    inner: Mutex<Option<(u64, LibraryStats)>>,
}

impl StatsCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// 取得 `revision` 对应的统计；未命中时调用 `compute` 并缓存。
    ///
    /// `compute` 在锁外执行：它可能耗时上百毫秒，持锁会把并发的其它统计
    /// 请求全部串行化。并发未命中时会有多个请求各算一次，但只会有一个
    /// 结果被写入缓存——这是可接受的（正确性不受影响，且只有首个请求会
    /// 真正触发多次重算）。
    pub fn get_or_compute<F>(&self, revision: u64, compute: F) -> crate::error::Result<LibraryStats>
    where
        F: FnOnce() -> crate::error::Result<LibraryStats>,
    {
        {
            let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if let Some((cached_revision, stats)) = guard.as_ref() {
                if *cached_revision == revision {
                    return Ok(stats.clone());
                }
            }
        }

        let stats = compute()?;

        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        // 只在缓存比当前 revision 旧（或相同）时写入：并发场景下后到的
        // 计算结果可能来自更旧的 revision，不能让它覆盖更新的结果。
        match guard.as_ref() {
            Some((cached_revision, _)) if *cached_revision > revision => {}
            _ => *guard = Some((revision, stats.clone())),
        }
        Ok(stats)
    }

    /// 丢弃缓存（例如手动要求强制刷新时）。
    pub fn invalidate(&self) {
        *self.inner.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::search::{DateRange, LibraryStats};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sample(total: i64) -> LibraryStats {
        LibraryStats {
            total_photos: total,
            total_favorites: 0,
            total_albums: 0,
            total_size_bytes: 0,
            format_distribution: vec![],
            camera_distribution: vec![],
            date_range: DateRange {
                earliest: None,
                latest: None,
            },
            monthly_counts: vec![],
        }
    }

    #[test]
    fn same_revision_reuses_the_cached_result() {
        let cache = StatsCache::new();
        let calls = AtomicUsize::new(0);

        let first = cache
            .get_or_compute(7, || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(sample(10))
            })
            .unwrap();
        let second = cache
            .get_or_compute(7, || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(sample(999))
            })
            .unwrap();

        assert_eq!(calls.load(Ordering::SeqCst), 1, "同一 revision 只算一次");
        assert_eq!(first.total_photos, 10);
        assert_eq!(second.total_photos, 10, "第二次必须命中缓存");
    }

    #[test]
    fn a_new_revision_recomputes() {
        let cache = StatsCache::new();
        cache.get_or_compute(7, || Ok(sample(10))).unwrap();
        let next = cache.get_or_compute(8, || Ok(sample(11))).unwrap();
        assert_eq!(next.total_photos, 11);
    }

    #[test]
    fn an_older_revision_does_not_overwrite_a_newer_cache() {
        let cache = StatsCache::new();
        cache.get_or_compute(9, || Ok(sample(90))).unwrap();
        // 一个迟到的旧 revision 计算完成：结果不应覆盖 revision 9 的缓存。
        cache.get_or_compute(5, || Ok(sample(50))).unwrap();
        let again = cache.get_or_compute(9, || Ok(sample(-1))).unwrap();
        assert_eq!(again.total_photos, 90);
    }

    #[test]
    fn invalidate_forces_a_recompute() {
        let cache = StatsCache::new();
        cache.get_or_compute(3, || Ok(sample(1))).unwrap();
        cache.invalidate();
        let after = cache.get_or_compute(3, || Ok(sample(2))).unwrap();
        assert_eq!(after.total_photos, 2);
    }
}
