//! SEC-C1：私密相册 PIN 失败计数与锁定（持久化）。
//!
//! 原实现把失败次数放在进程内的 `HashMap<String, Instant>` 里，有两个缺口：
//!
//! 1. **重启清零**：关掉应用再打开，失败次数与锁定窗口一起消失，暴力破解
//!    只要重启即可重置。
//! 2. **并发绕过**：`album_verify_password` 先检查锁定、释放锁，再在
//!    `spawn_blocking` 里跑 bcrypt（约 300ms），最后才加锁累加失败次数。
//!    这段时间内并发请求都能通过前置检查，几十个请求可以同时进入验证阶段，
//!    把「3 次失败后锁定」变成「3 批并发请求后锁定」。
//!
//! 这里把状态落进 `private_album_lockout` 表（v7 迁移创建），用绝对 Unix
//! 秒记录锁定截止时间，重启后仍然有效；并发问题由调用方的按相册互斥锁
//! 解决（见 `state::VerifyLocks`）——锁覆盖整个「读取状态 → bcrypt 校验 →
//! 写回状态」过程，同一相册的验证严格串行。

use crate::error::Result;
use rusqlite::{params, Connection};

/// 某个私密相册的当前锁定状态。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LockoutState {
    pub failed_count: u32,
    /// 锁定截止的 Unix 秒；`None` 表示未锁定。
    pub locked_until: Option<i64>,
}

/// 当前 Unix 秒。
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 读取相册的锁定状态（无记录 = 从未失败）。
pub fn read(conn: &Connection, album_id: &str) -> Result<LockoutState> {
    let mut stmt = conn.prepare(
        "SELECT failed_count, locked_until FROM private_album_lockout WHERE album_id = ?1",
    )?;
    let mut rows = stmt.query(params![album_id])?;
    match rows.next()? {
        Some(row) => Ok(LockoutState {
            failed_count: row.get::<_, i64>(0)?.max(0) as u32,
            locked_until: row.get(1)?,
        }),
        None => Ok(LockoutState::default()),
    }
}

/// 记录一次失败，按指数退避计算新的锁定截止时间。
///
/// 返回更新后的状态，调用方可据此决定是否要提示剩余等待时间。
pub fn record_failure(
    conn: &Connection,
    album_id: &str,
    threshold: u32,
    max_lockout_secs: u64,
) -> Result<LockoutState> {
    let current = read(conn, album_id)?;
    let failed_count = current.failed_count.saturating_add(1);

    let locked_until = if failed_count >= threshold {
        // 1s, 2s, 4s … 上限 max_lockout_secs。指数从「刚达到阈值」算起。
        let exponent = failed_count - threshold;
        let delay = if exponent >= 63 {
            max_lockout_secs
        } else {
            (1u64 << exponent).min(max_lockout_secs)
        };
        Some(unix_now() + delay as i64)
    } else {
        current.locked_until
    };

    conn.execute(
        "INSERT INTO private_album_lockout (album_id, failed_count, locked_until, updated_at) \
         VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%SZ', 'now')) \
         ON CONFLICT(album_id) DO UPDATE SET \
             failed_count = excluded.failed_count, \
             locked_until = excluded.locked_until, \
             updated_at   = excluded.updated_at",
        params![album_id, i64::from(failed_count), locked_until],
    )?;

    Ok(LockoutState {
        failed_count,
        locked_until,
    })
}

/// 验证成功后清除该相册的失败记录。
pub fn clear(conn: &Connection, album_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM private_album_lockout WHERE album_id = ?1",
        params![album_id],
    )?;
    Ok(())
}

/// 相册是否仍在锁定窗口内。
pub fn is_locked(state: LockoutState, now: i64) -> bool {
    state.locked_until.is_some_and(|until| now < until)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema;

    fn conn() -> Connection {
        // tempdir 在函数返回时会被删除，但 SQLite 连接需要文件继续存在：
        // 泄漏 tempdir，让测试进程结束时由操作系统回收。
        let dir = tempfile::tempdir().unwrap();
        let db = Box::leak(Box::new(dir.path().join("lockout.db")));
        let conn = Connection::open(&*db).unwrap();
        schema::run_migrations(&conn, &*db).unwrap();
        std::mem::forget(dir);
        conn
    }

    #[test]
    fn failures_below_threshold_do_not_lock() {
        let conn = conn();
        record_failure(&conn, "a", 3, 300).unwrap();
        let state = record_failure(&conn, "a", 3, 300).unwrap();
        assert_eq!(state.failed_count, 2);
        assert!(!is_locked(state, unix_now()));
    }

    #[test]
    fn threshold_locks_and_escalates() {
        let conn = conn();
        for _ in 0..3 {
            record_failure(&conn, "a", 3, 300).unwrap();
        }
        let state = read(&conn, "a").unwrap();
        assert_eq!(state.failed_count, 3);
        assert!(is_locked(state, unix_now()));

        let first_deadline = state.locked_until.unwrap();
        record_failure(&conn, "a", 3, 300).unwrap();
        let second = read(&conn, "a").unwrap().locked_until.unwrap();
        assert!(second > first_deadline, "锁定时间应随失败次数递增");
    }

    #[test]
    fn lockout_is_per_album() {
        let conn = conn();
        for _ in 0..3 {
            record_failure(&conn, "a", 3, 300).unwrap();
        }
        let other = read(&conn, "b").unwrap();
        assert_eq!(other.failed_count, 0);
        assert!(!is_locked(other, unix_now()));
    }

    #[test]
    fn success_clears_the_record() {
        let conn = conn();
        record_failure(&conn, "a", 3, 300).unwrap();
        clear(&conn, "a").unwrap();
        assert_eq!(read(&conn, "a").unwrap(), LockoutState::default());
    }

    #[test]
    fn lockout_survives_a_new_connection() {
        // 模拟重启：同一数据库文件重新打开，锁定状态必须还在。
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("restart.db");
        {
            let conn = Connection::open(&db).unwrap();
            schema::run_migrations(&conn, &db).unwrap();
            for _ in 0..3 {
                record_failure(&conn, "a", 3, 300).unwrap();
            }
        }
        let conn = Connection::open(&db).unwrap();
        let state = read(&conn, "a").unwrap();
        // 断言的是「状态被持久化」，而不是「此刻仍在锁定窗口内」——阈值刚
        // 达到时退避只有 1 秒，机器负载高时可能已经过期。
        assert_eq!(state.failed_count, 3);
        assert!(state.locked_until.is_some(), "锁定截止时间必须跨重启保留");
    }
}
