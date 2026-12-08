//! 撤销日志：pop_last 必须原子地取出并删除最新一条记录。
//!
//! 回归背景：原实现先 SELECT 再 DELETE，两次并发 undo_last 可能拿到同一条
//! 记录；改为 `DELETE ... RETURNING` 后，读与删是同一条语句。

use light_album_lib::db::repositories::undo::{SqliteUndoRepository, UndoRepository};
use light_album_lib::db::schema;
use r2d2_sqlite::SqliteConnectionManager;
use std::sync::Arc;
use tempfile::tempdir;

fn setup() -> (tempfile::TempDir, SqliteUndoRepository) {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("undo-test.db");

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        schema::run_migrations(&conn, &db_path).unwrap();
    }

    let manager = SqliteConnectionManager::file(&db_path);
    let pool = r2d2::Pool::builder().max_size(2).build(manager).unwrap();
    (dir, SqliteUndoRepository::new(Arc::new(pool)))
}

#[test]
fn pop_last_returns_newest_entry_and_removes_only_it() {
    let (_dir, repo) = setup();
    repo.record("favorite_set", r#"{"id":"a","old_value":false}"#)
        .unwrap();
    repo.record("photo_delete", r#"{"ids":["b"]}"#).unwrap();

    let first = repo.pop_last().unwrap().expect("newest entry");
    assert_eq!(first.action, "photo_delete");
    assert_eq!(first.payload, r#"{"ids":["b"]}"#);

    let second = repo.pop_last().unwrap().expect("older entry");
    assert_eq!(second.action, "favorite_set");

    assert!(repo.pop_last().unwrap().is_none());
}

#[test]
fn pop_last_on_empty_log_returns_none() {
    let (_dir, repo) = setup();
    assert!(repo.pop_last().unwrap().is_none());
}
