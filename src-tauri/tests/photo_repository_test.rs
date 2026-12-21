//! PhotoRepository 集成测试 — 使用 tempfile 隔离数据库
use light_album_lib::db::photo::{self, NewPhoto};
use light_album_lib::db::{schema, PhotoRepository, SqlitePhotoRepository};
use light_album_lib::query::filter::PhotoFilter;
use r2d2_sqlite::SqliteConnectionManager;
use std::sync::Arc;
use tempfile::tempdir;

fn make_repo() -> (
    tempfile::TempDir,
    SqlitePhotoRepository,
    Arc<r2d2::Pool<SqliteConnectionManager>>,
) {
    let dir = tempdir().unwrap();
    let db = dir.path().join("test.db");
    let mgr = SqliteConnectionManager::file(&db);
    let pool = r2d2::Pool::builder().max_size(2).build(mgr).unwrap();
    {
        let conn = pool.get().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")
            .unwrap();
        schema::run_migrations(&conn, &db).unwrap();
    }
    let pool_arc = Arc::new(pool);
    let repo = SqlitePhotoRepository::new(Arc::clone(&pool_arc));
    (dir, repo, pool_arc)
}

fn sample_photo(file_path: &str) -> NewPhoto {
    NewPhoto {
        file_path: file_path.into(),
        file_name: "test.jpg".into(),
        file_size: 1024,
        file_hash: uuid::Uuid::new_v4().to_string(),
        width: 100,
        height: 100,
        orientation: 1,
        format: "jpeg".into(),
        created_at: "2024-01-01T00:00:00Z".into(),
        modified_at: "2024-01-01T00:00:00Z".into(),
        folder_path: "/photos".into(),
        gps_lat: None,
        gps_lng: None,
        camera_make: None,
        camera_model: None,
        lens_model: None,
        focal_length: None,
        aperture: None,
        shutter_speed: None,
        iso: None,
        exposure_comp: None,
    }
}

#[test]
fn test_insert_and_list() {
    let (_dir, repo, _pool) = make_repo();
    let photos = vec![sample_photo("/photos/a.jpg"), sample_photo("/photos/b.jpg")];
    let inserted = repo.insert_batch(&photos).unwrap();
    assert_eq!(inserted, 2);

    let page = repo.list(&PhotoFilter::default(), None, 10).unwrap();
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.total, 2);
}

#[test]
fn test_list_limit_enforced() {
    let (_dir, repo, _pool) = make_repo();
    let photos: Vec<NewPhoto> = (0..5)
        .map(|i| sample_photo(&format!("/photos/{i}.jpg")))
        .collect();
    repo.insert_batch(&photos).unwrap();

    let page = repo.list(&PhotoFilter::default(), None, 2).unwrap();
    assert_eq!(page.items.len(), 2);
    assert!(page.next_cursor.is_some());
}

#[test]
fn test_cursor_pagination() {
    let (_dir, repo, _pool) = make_repo();
    let photos: Vec<NewPhoto> = (0..5)
        .map(|i| sample_photo(&format!("/photos/{i}.jpg")))
        .collect();
    repo.insert_batch(&photos).unwrap();

    let page1 = repo.list(&PhotoFilter::default(), None, 3).unwrap();
    assert_eq!(page1.items.len(), 3);
    assert_eq!(page1.total, 5, "first page reports the full count");
    let cursor = page1.next_cursor.unwrap();

    let page2 = repo
        .list(&PhotoFilter::default(), Some(&cursor), 3)
        .unwrap();
    assert_eq!(page2.items.len(), 2);
    assert!(page2.next_cursor.is_none());
    // 翻页不再重算 COUNT(*)：返回 0 表示“沿用首页的 total”。
    assert_eq!(page2.total, 0);
}

#[test]
fn test_reactivate_missing_only_revives_watcher_rows() {
    let (_dir, repo, pool) = make_repo();
    repo.insert_batch(&[
        sample_photo("/photos/reappear.jpg"),
        sample_photo("/photos/user-deleted.jpg"),
    ])
    .unwrap();

    let conn = pool.get().unwrap();
    let user_deleted_id: String = conn
        .query_row(
            "SELECT id FROM photos WHERE file_path = '/photos/user-deleted.jpg'",
            [],
            |row| row.get(0),
        )
        .unwrap();

    photo::mark_missing(&conn, "/photos/reappear.jpg").unwrap();
    repo.soft_delete(&[user_deleted_id]).unwrap();

    assert!(photo::reactivate_missing(&conn, "/photos/reappear.jpg").unwrap());
    assert!(!photo::reactivate_missing(&conn, "/photos/user-deleted.jpg").unwrap());

    let reappear_deleted: i64 = conn
        .query_row(
            "SELECT is_deleted FROM photos WHERE file_path = '/photos/reappear.jpg'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let user_deleted: i64 = conn
        .query_row(
            "SELECT is_deleted FROM photos WHERE file_path = '/photos/user-deleted.jpg'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(reappear_deleted, 0);
    assert_eq!(user_deleted, 1);
}

#[test]
fn test_reappeared_missing_file_is_reactivated_but_user_delete_is_not() {
    let (_dir, repo, pool) = make_repo();
    repo.insert_batch(&[
        sample_photo("/photos/reappear.jpg"),
        sample_photo("/photos/user-deleted.jpg"),
    ])
    .unwrap();

    let (reappear_id, user_deleted_id) = {
        let conn = pool.get().unwrap();
        let reappear: String = conn
            .query_row(
                "SELECT id FROM photos WHERE file_path = '/photos/reappear.jpg'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let deleted: String = conn
            .query_row(
                "SELECT id FROM photos WHERE file_path = '/photos/user-deleted.jpg'",
                [],
                |row| row.get(0),
            )
            .unwrap();

        // watcher 因文件暂时消失标记缺失（deleted_at = NULL）
        photo::mark_missing(&conn, "/photos/reappear.jpg").unwrap();
        // 用户主动删除（deleted_at 非 NULL）
        repo.soft_delete(std::slice::from_ref(&deleted)).unwrap();
        (reappear, deleted)
    };

    assert_eq!(
        repo.list(&PhotoFilter::default(), None, 10).unwrap().total,
        0
    );

    // 文件重新出现：stat 刷新应把「缺失」行重新激活。
    {
        let conn = pool.get().unwrap();
        photo::refresh_file_stats(
            &conn,
            &[(
                "/photos/reappear.jpg".into(),
                1024,
                "2024-01-01T00:00:00Z".into(),
            )],
        )
        .unwrap();
        // 用户删除的行即使被扫描看到，也不能复活。
        photo::refresh_file_stats(
            &conn,
            &[(
                "/photos/user-deleted.jpg".into(),
                1024,
                "2024-01-01T00:00:00Z".into(),
            )],
        )
        .unwrap();
    }

    let page = repo.list(&PhotoFilter::default(), None, 10).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].id, reappear_id);
    assert_ne!(page.items[0].id, user_deleted_id);
}

#[test]
fn test_lazy_thumbnail_update_preserves_other_sizes() {
    let (_dir, repo, pool) = make_repo();
    repo.insert_batch(&[sample_photo("/photos/a.jpg")]).unwrap();

    let conn = pool.get().unwrap();
    let id: String = conn
        .query_row("SELECT id FROM photos LIMIT 1", [], |row| row.get(0))
        .unwrap();

    photo::update_thumbnails(&conn, &id, Some("/thumbs/a.s.webp"), None, None).unwrap();
    photo::update_thumbnails(&conn, &id, None, Some("/thumbs/a.m.webp"), None).unwrap();

    let photo = photo::get_by_id(&conn, &id).unwrap().unwrap();
    assert_eq!(photo.thumbnail_s.as_deref(), Some("/thumbs/a.s.webp"));
    assert_eq!(photo.thumbnail_m.as_deref(), Some("/thumbs/a.m.webp"));
}

#[test]
fn test_text_filter_matches_file_name() {
    let (_dir, repo, _pool) = make_repo();
    let mut beach = sample_photo("/photos/beach.jpg");
    beach.file_name = "beach.jpg".into();
    let mut mountain = sample_photo("/photos/mountain.jpg");
    mountain.file_name = "mountain.jpg".into();
    repo.insert_batch(&[beach, mountain]).unwrap();

    let filter = PhotoFilter {
        text: Some("beach".into()),
        ..Default::default()
    };
    let page = repo.list(&filter, None, 10).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].file_name, "beach.jpg");

    let none = PhotoFilter {
        text: Some("100%".into()),
        ..Default::default()
    };
    assert_eq!(repo.list(&none, None, 10).unwrap().total, 0);
}

#[test]
fn test_favorites_filter() {
    let (_dir, repo, _pool) = make_repo();
    repo.insert_batch(&[sample_photo("/photos/a.jpg")]).unwrap();
    let page = repo.list(&PhotoFilter::default(), None, 10).unwrap();
    let id = page.items[0].id.clone();

    repo.set_favorite(&id, true).unwrap();
    let filter = PhotoFilter {
        favorites_only: true,
        ..Default::default()
    };
    let fav_page = repo.list(&filter, None, 10).unwrap();
    assert_eq!(fav_page.items.len(), 1);
    assert_eq!(fav_page.items[0].id, id);
}

#[test]
fn test_soft_delete_and_restore() {
    let (_dir, repo, _pool) = make_repo();
    repo.insert_batch(&[sample_photo("/photos/a.jpg")]).unwrap();
    let page = repo.list(&PhotoFilter::default(), None, 10).unwrap();
    let id = page.items[0].id.clone();

    repo.soft_delete(std::slice::from_ref(&id)).unwrap();
    let after_delete = repo.list(&PhotoFilter::default(), None, 10).unwrap();
    assert_eq!(after_delete.total, 0);

    repo.restore(std::slice::from_ref(&id)).unwrap();
    let after_restore = repo.list(&PhotoFilter::default(), None, 10).unwrap();
    assert_eq!(after_restore.total, 1);
}

/// BUGFIX regression test: purge_old_trash previously deleted expired rows and
/// returned only a row count, giving callers no way to clean up the matching
/// original/thumbnail files on disk — and it was never actually wired up to run
/// anywhere, so trash never auto-expired at all. This confirms it now: (a) only
/// deletes rows past the 30-day cutoff, (b) leaves recently-deleted rows alone,
/// and (c) returns enough info (id, file_path, file_hash) for disk cleanup.
#[test]
fn test_purge_old_trash_only_removes_expired() {
    use light_album_lib::db::photo as photo_db;

    let (_dir, repo, pool) = make_repo();
    repo.insert_batch(&[
        sample_photo("/photos/old.jpg"),
        sample_photo("/photos/recent.jpg"),
    ])
    .unwrap();

    let conn = pool.get().unwrap();
    let old_id = photo_db::get_by_path(&conn, "/photos/old.jpg")
        .unwrap()
        .unwrap()
        .id;
    let recent_id = photo_db::get_by_path(&conn, "/photos/recent.jpg")
        .unwrap()
        .unwrap()
        .id;
    drop(conn);

    repo.soft_delete(&[old_id.clone(), recent_id.clone()])
        .unwrap();

    // Backdate one of the two deleted_at timestamps past the 30-day cutoff directly via SQL,
    // since soft_delete() always stamps "now" and there's no repository method for backdating.
    {
        let conn = pool.get().unwrap();
        conn.execute(
            "UPDATE photos SET deleted_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-31 days') WHERE id = ?1",
            rusqlite::params![old_id],
        )
        .unwrap();
    }

    let expired = repo.purge_old_trash(30).unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].0, old_id);

    // Expired row is gone; recently-deleted row survives (still soft-deleted, not purged).
    let conn = pool.get().unwrap();
    assert!(photo_db::get_by_id(&conn, &old_id).unwrap().is_none());
    assert!(photo_db::get_by_id(&conn, &recent_id).unwrap().is_some());
}

/// 设置页的回收站保留期必须真正传给 SQL：7 天保留期下，10 天前删除的
/// 照片被清理，2 天前删除的照片保留。
#[test]
fn test_purge_old_trash_uses_configured_retention_days() {
    use light_album_lib::db::photo as photo_db;

    let (_dir, repo, pool) = make_repo();
    repo.insert_batch(&[
        sample_photo("/photos/ten-days.jpg"),
        sample_photo("/photos/two-days.jpg"),
    ])
    .unwrap();

    let conn = pool.get().unwrap();
    let ten_days_id = photo_db::get_by_path(&conn, "/photos/ten-days.jpg")
        .unwrap()
        .unwrap()
        .id;
    let two_days_id = photo_db::get_by_path(&conn, "/photos/two-days.jpg")
        .unwrap()
        .unwrap()
        .id;
    drop(conn);

    repo.soft_delete(&[ten_days_id.clone(), two_days_id.clone()])
        .unwrap();

    {
        let conn = pool.get().unwrap();
        conn.execute(
            "UPDATE photos SET deleted_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-10 days') WHERE id = ?1",
            rusqlite::params![ten_days_id],
        )
        .unwrap();
        conn.execute(
            "UPDATE photos SET deleted_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-2 days') WHERE id = ?1",
            rusqlite::params![two_days_id],
        )
        .unwrap();
    }

    let expired = repo.purge_old_trash(7).unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].0, ten_days_id);

    let conn = pool.get().unwrap();
    assert!(photo_db::get_by_id(&conn, &ten_days_id).unwrap().is_none());
    assert!(photo_db::get_by_id(&conn, &two_days_id).unwrap().is_some());
}

/// Regression test for the data-loss fix: photos the file watcher marked missing
/// (mark_missing → is_deleted=1, deleted_at=NULL) are NOT user trash and must never
/// be auto-purged — their original files may just be temporarily offline (unplugged
/// drive / network share), and a purge that deletes originals once they return would
/// destroy data irrecoverably.
#[test]
fn test_purge_old_trash_skips_watcher_missing() {
    use light_album_lib::db::photo as photo_db;

    let (_dir, repo, pool) = make_repo();
    repo.insert_batch(&[sample_photo("/photos/missing.jpg")])
        .unwrap();

    let conn = pool.get().unwrap();
    let id = photo_db::get_by_path(&conn, "/photos/missing.jpg")
        .unwrap()
        .unwrap()
        .id;
    drop(conn);

    // Simulate the watcher marking the file as missing: is_deleted=1, deleted_at stays NULL.
    {
        let conn = pool.get().unwrap();
        conn.execute(
            "UPDATE photos SET is_deleted = 1, deleted_at = NULL WHERE id = ?1",
            rusqlite::params![id],
        )
        .unwrap();
    }

    // Even though the row is soft-deleted, it must NOT be auto-purged (deleted_at NULL).
    let expired = repo.purge_old_trash(30).unwrap();
    assert!(
        expired.is_empty(),
        "watcher-missing rows must not be auto-purged"
    );

    let conn = pool.get().unwrap();
    assert!(photo_db::get_by_id(&conn, &id).unwrap().is_some());
}

#[test]
fn test_get_batch_handles_more_ids_than_one_query_chunk() {
    let (_dir, repo, _pool) = make_repo();
    let photos: Vec<NewPhoto> = (0..650)
        .map(|i| sample_photo(&format!("/photos/{i:04}.jpg")))
        .collect();
    repo.insert_batch(&photos).unwrap();
    let conn = repo.list(&PhotoFilter::default(), None, 1000).unwrap();
    let ids: Vec<String> = conn.items.into_iter().map(|p| p.id).collect();
    let got = repo.get_batch(&ids).unwrap();
    assert_eq!(got.len(), 650);
}

#[test]
fn test_purge_with_retention_rechecks_cutoff_at_delete_time() {
    let (_dir, repo, pool) = make_repo();
    repo.insert_batch(&[sample_photo("/photos/recent.jpg")])
        .unwrap();
    let conn = pool.get().unwrap();
    let id = photo::get_by_path(&conn, "/photos/recent.jpg")
        .unwrap()
        .unwrap()
        .id;
    drop(conn);
    repo.soft_delete(std::slice::from_ref(&id)).unwrap();

    // 即使调用方手里有一份过期列表，删除语句也必须再次核对保留期。
    let conn = pool.get().unwrap();
    let mut noop = |_: &str| -> std::io::Result<()> { Ok(()) };
    let outcome = photo::purge_with_retention(&conn, &[id.clone()], 30, &mut noop).unwrap();
    assert!(outcome.removed.is_empty());
    assert!(outcome.failures.is_empty());
    assert!(photo::get_by_id(&conn, &id).unwrap().is_some());
}

#[test]
fn test_purge_with_keeps_rows_when_original_deletion_fails() {
    use light_album_lib::db::photo as photo_db;

    let (_dir, repo, pool) = make_repo();
    repo.insert_batch(&[
        sample_photo("/photos/good.jpg"),
        sample_photo("/photos/locked.jpg"),
    ])
    .unwrap();
    let conn = pool.get().unwrap();
    let good_id = photo_db::get_by_path(&conn, "/photos/good.jpg")
        .unwrap()
        .unwrap()
        .id;
    let locked_id = photo_db::get_by_path(&conn, "/photos/locked.jpg")
        .unwrap()
        .unwrap()
        .id;
    drop(conn);
    repo.soft_delete(&[good_id.clone(), locked_id.clone()])
        .unwrap();

    let mut remove = |path: &str| -> std::io::Result<()> {
        if path.ends_with("locked.jpg") {
            Err(std::io::Error::other("file is in use"))
        } else {
            Ok(())
        }
    };
    let outcome = repo
        .purge_with(&[good_id.clone(), locked_id.clone()], &mut remove)
        .unwrap();
    assert_eq!(outcome.removed.len(), 1);
    assert_eq!(outcome.removed[0].0, good_id);
    assert_eq!(outcome.failures.len(), 1);
    assert_eq!(outcome.failures[0].0, locked_id);

    let conn = pool.get().unwrap();
    assert!(
        photo_db::get_by_id(&conn, &good_id).unwrap().is_none(),
        "successful purge removes the row"
    );
    assert!(
        photo_db::get_by_id(&conn, &locked_id).unwrap().is_some(),
        "failed file deletion must keep the row for retry"
    );
    let still_deleted: i64 = conn
        .query_row(
            "SELECT is_deleted FROM photos WHERE id = ?1",
            rusqlite::params![locked_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(still_deleted, 1);
}

#[test]
fn test_hash_lookup_and_stat_refresh_keep_content_hash() {
    use light_album_lib::db::photo as photo_db;

    let (_dir, repo, pool) = make_repo();
    let photos = vec![sample_photo("/photos/a.jpg"), sample_photo("/photos/b.jpg")];
    repo.insert_batch(&photos).unwrap();

    let conn = pool.get().unwrap();
    let paths = vec![
        "/photos/a.jpg".to_string(),
        "/photos/missing.jpg".to_string(),
    ];
    let hashes = photo_db::load_file_hashes(&conn, &paths).unwrap();
    assert_eq!(hashes.len(), 1);
    assert_eq!(
        hashes.get("/photos/a.jpg"),
        Some(&photos[0].file_hash),
        "only indexed paths are returned"
    );

    let stats = vec![(
        "/photos/a.jpg".to_string(),
        2048,
        "2025-01-01T00:00:00Z".to_string(),
    )];
    assert_eq!(photo_db::refresh_file_stats(&conn, &stats).unwrap(), 1);

    let (size, modified_at, hash): (i64, String, String) = conn
        .query_row(
            "SELECT file_size, modified_at, file_hash FROM photos WHERE file_path = '/photos/a.jpg'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(size, 2048);
    assert_eq!(modified_at, "2025-01-01T00:00:00Z");
    assert_eq!(
        hash, photos[0].file_hash,
        "stat refresh must not replace the content hash"
    );
}
