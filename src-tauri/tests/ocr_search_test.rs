// OCR 搜索与队列的集成测试。
//
// 覆盖：
//   - v8 迁移创建 photo_ocr 与 FTS5 trigram（bundled SQLite 必须支持）
//   - 长查询走 FTS、1–2 字符查询走 instr() 回退
//   - 私密相册照片不会出现在全局 OCR 结果中，也不会被入队
//   - 队列认领 / 完成 / hash 变化重新入队 / 重试
use light_album_lib::db::schema;
use light_album_lib::db::search::private_exclusion;
use light_album_lib::ocr::{queue, search};
use light_album_lib::query::filter::PhotoFilter;
use rusqlite::{params, Connection};
use tempfile::tempdir;

fn migrated_conn() -> (tempfile::TempDir, Connection) {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("test.db");
    let conn = Connection::open(&db_path).unwrap();
    schema::run_migrations(&conn, &db_path).unwrap();
    (dir, conn)
}

fn insert_photo(conn: &Connection, id: &str, path: &str, hash: &str) -> String {
    conn.execute(
        "INSERT INTO photos
         (id, file_path, file_name, file_size, file_hash, format,
          created_at, modified_at, folder_path)
         VALUES (?1, ?2, ?3, 100, ?4, 'jpeg',
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '/photos')",
        params![id, path, format!("{id}.jpg"), hash],
    )
    .unwrap();
    id.to_string()
}

fn mark_ocr_done(conn: &Connection, photo_id: &str, hash: &str, text: &str) {
    conn.execute(
        "INSERT INTO photo_ocr (photo_id, file_hash, status, text, engine, indexed_at)
         VALUES (?1, ?2, 'done', ?3, 'test-engine', '2026-01-01T00:00:00Z')
         ON CONFLICT(photo_id) DO UPDATE SET status='done', text=excluded.text",
        params![photo_id, hash, text],
    )
    .unwrap();
}

fn ocr_page(conn: &Connection, query: &str) -> Vec<String> {
    let filter = PhotoFilter {
        is_deleted: false,
        ocr_text: Some(query.to_string()),
        ..Default::default()
    };
    let page = light_album_lib::db::photo::query_paged(conn, &filter, None, 100).unwrap();
    page.items.into_iter().map(|p| p.id).collect()
}

#[test]
fn migration_v8_creates_ocr_tables_and_fts() {
    let (_dir, conn) = migrated_conn();
    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 8);

    let has_table = |name: &str| -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            params![name],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
            != 0
    };
    assert!(has_table("photo_ocr"));
    assert!(
        has_table("photo_ocr_fts"),
        "bundled SQLite must provide FTS5 trigram"
    );
    assert!(search::fts_available(&conn));
}

#[test]
fn ocr_search_matches_long_and_short_queries() {
    let (_dir, conn) = migrated_conn();
    let a = insert_photo(&conn, "p1", "/photos/a.jpg", "h1");
    let b = insert_photo(&conn, "p2", "/photos/b.jpg", "h2");
    mark_ocr_done(&conn, &a, "h1", "超市小票 合计 128.00 元");
    mark_ocr_done(&conn, &b, "h2", "登机牌 北京首都机场");

    // 长查询：FTS trigram
    assert_eq!(ocr_page(&conn, "超市小票"), vec!["p1".to_string()]);
    // 2 个字符：instr() 回退
    assert_eq!(ocr_page(&conn, "登机"), vec!["p2".to_string()]);
    // 1 个字符：instr() 回退
    assert_eq!(ocr_page(&conn, "元"), vec!["p1".to_string()]);
    // 无命中
    assert!(ocr_page(&conn, "不存在的文字").is_empty());
}

#[test]
fn ocr_search_and_queue_exclude_private_albums() {
    let (_dir, conn) = migrated_conn();
    let public = insert_photo(&conn, "pub", "/photos/pub.jpg", "h1");
    let secret = insert_photo(&conn, "priv", "/photos/priv.jpg", "h2");
    mark_ocr_done(&conn, &public, "h1", "发票 12345");
    mark_ocr_done(&conn, &secret, "h2", "发票 99999");

    conn.execute(
        "INSERT INTO albums (id, name, is_private) VALUES ('a1', 'Private', 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO album_photos (album_id, photo_id) VALUES ('a1', ?1)",
        params![secret],
    )
    .unwrap();

    // 全局 OCR 搜索只返回公开照片
    assert_eq!(ocr_page(&conn, "发票"), vec!["pub".to_string()]);

    // enqueue_all 不会为私密照片建任务
    queue::enqueue_all(&conn).unwrap();
    let pending: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM photo_ocr WHERE photo_id = ?1 AND status = 'pending'",
            params![secret],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(pending, 0);

    // 私密排除 SQL 片段本身仍然生效
    let excl = private_exclusion(&conn);
    assert_ne!(excl, "1");
}

#[test]
fn queue_claims_finishes_and_requeues_on_hash_change() {
    let (_dir, conn) = migrated_conn();
    let id = insert_photo(&conn, "p1", "/photos/a.jpg", "h1");
    queue::enqueue_paths(&conn, &["/photos/a.jpg".to_string()]).unwrap();

    let job = queue::claim_next(&conn).unwrap().expect("a pending job");
    assert_eq!(job.photo_id, id);
    assert_eq!(job.file_hash, "h1");

    // 内容变化：写回应被拒绝并重新入队
    conn.execute(
        "UPDATE photos SET file_hash = 'h2' WHERE id = ?1",
        params![id],
    )
    .unwrap();
    let finished = queue::finish(&conn, &job, "done", Some("text"), 1, 0.9).unwrap();
    assert!(!finished);
    let status: String = conn
        .query_row(
            "SELECT status FROM photo_ocr WHERE photo_id = ?1",
            params![id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(status, "pending");

    // 下一次认领会拿到新 hash，并能正常写回
    let job2 = queue::claim_next(&conn).unwrap().unwrap();
    assert_eq!(job2.file_hash, "h2");
    assert!(queue::finish(&conn, &job2, "done", Some("发票 12345"), 1, 0.95).unwrap());
    assert_eq!(ocr_page(&conn, "发票"), vec![id]);
}

#[test]
fn failed_jobs_retry_then_stop_at_the_cap() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "p1", "/photos/a.jpg", "h1");
    queue::enqueue_paths(&conn, &["/photos/a.jpg".to_string()]).unwrap();

    let mut job = queue::claim_next(&conn).unwrap().unwrap();
    for _ in 0..queue::MAX_ATTEMPTS {
        queue::fail(&conn, &job, "decode error").unwrap();
        let status: String = conn
            .query_row(
                "SELECT status FROM photo_ocr WHERE photo_id = ?1",
                params![job.photo_id],
                |row| row.get(0),
            )
            .unwrap();
        if status == "pending" {
            // 立即重试时 next_attempt_at 在将来，手动清空以便测试认领
            conn.execute(
                "UPDATE photo_ocr SET next_attempt_at = NULL WHERE photo_id = ?1",
                params![job.photo_id],
            )
            .unwrap();
            job = queue::claim_next(&conn).unwrap().unwrap();
        } else {
            assert_eq!(status, "failed");
        }
    }
    let status: String = conn
        .query_row(
            "SELECT status FROM photo_ocr WHERE photo_id = ?1",
            params![job.photo_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(status, "failed");
}

#[test]
fn recover_stale_requeues_only_expired_processing_jobs() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "p1", "/photos/a.jpg", "h1");
    insert_photo(&conn, "p2", "/photos/b.jpg", "h2");
    queue::enqueue_paths(
        &conn,
        &["/photos/a.jpg".to_string(), "/photos/b.jpg".to_string()],
    )
    .unwrap();

    let first = queue::claim_next(&conn).unwrap().unwrap();
    // 模拟进程崩溃：第一条任务停留在 processing 且已超时
    conn.execute(
        "UPDATE photo_ocr SET updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now','-20 minutes')
         WHERE photo_id = ?1",
        params![first.photo_id],
    )
    .unwrap();

    // 第二条任务是刚认领的，不应被恢复
    let second = queue::claim_next(&conn).unwrap().unwrap();
    assert_ne!(first.photo_id, second.photo_id);

    let recovered = queue::recover_stale(&conn).unwrap();
    assert_eq!(recovered, 1);

    let status_first: String = conn
        .query_row(
            "SELECT status FROM photo_ocr WHERE photo_id = ?1",
            params![first.photo_id],
            |row| row.get(0),
        )
        .unwrap();
    let status_second: String = conn
        .query_row(
            "SELECT status FROM photo_ocr WHERE photo_id = ?1",
            params![second.photo_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(status_first, "pending");
    assert_eq!(status_second, "processing");

    let reclaimed = queue::claim_next(&conn).unwrap().unwrap();
    assert_eq!(reclaimed.photo_id, first.photo_id);
}

#[test]
fn duplicate_hash_result_is_reused_without_reinference() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "p1", "/photos/a.jpg", "same-hash");
    insert_photo(&conn, "p2", "/photos/b.jpg", "same-hash");
    mark_ocr_done(&conn, "p1", "same-hash", "共享的文本 12345");

    queue::enqueue_paths(&conn, &["/photos/b.jpg".to_string()]).unwrap();
    let job = queue::claim_next(&conn).unwrap().unwrap();
    assert_eq!(job.photo_id, "p2");

    let shared = queue::find_shared_result(&conn, &job.file_hash, &job.photo_id)
        .unwrap()
        .expect("shared OCR result for identical hash");
    assert_eq!(shared.status, "done");
    assert_eq!(shared.text.as_deref(), Some("共享的文本 12345"));

    assert!(queue::finish(
        &conn,
        &job,
        &shared.status,
        shared.text.as_deref(),
        shared.line_count,
        shared.mean_conf.unwrap_or(0.0) as f32
    )
    .unwrap());

    let mut ids = ocr_page(&conn, "共享的文本");
    ids.sort();
    assert_eq!(ids, vec!["p1".to_string(), "p2".to_string()]);
}

#[test]
fn retry_failed_and_clear_index_reset_queue_state() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "p1", "/photos/a.jpg", "h1");
    insert_photo(&conn, "p2", "/photos/b.jpg", "h2");
    queue::enqueue_paths(
        &conn,
        &["/photos/a.jpg".to_string(), "/photos/b.jpg".to_string()],
    )
    .unwrap();

    // 一条失败到终态，一条正常完成
    conn.execute(
        "UPDATE photo_ocr SET status = 'failed', attempts = 3, last_error = 'x' WHERE photo_id = 'p1'",
        [],
    )
    .unwrap();
    let job2 = queue::claim_next(&conn).unwrap().unwrap();
    assert_eq!(job2.photo_id, "p2");
    queue::finish(&conn, &job2, "done", Some("保留文本"), 1, 0.9).unwrap();

    let counts = queue::counts(&conn).unwrap();
    assert_eq!(counts.failed, 1);
    assert_eq!(counts.done, 1);

    let retried = queue::retry_failed(&conn).unwrap();
    assert_eq!(retried, 1);
    let attempts: i64 = conn
        .query_row(
            "SELECT attempts FROM photo_ocr WHERE photo_id = 'p1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(attempts, 0);

    let removed = queue::clear(&conn).unwrap();
    assert_eq!(removed, 2);
    let counts = queue::counts(&conn).unwrap();
    assert_eq!(counts.done + counts.pending + counts.failed, 0);
    // FTS 触发器同步删除：旧文本不再命中
    assert!(ocr_page(&conn, "保留文本").is_empty());
}

#[test]
fn prune_private_removes_every_private_ocr_row() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "solo", "/photos/solo.jpg", "h-solo");
    insert_photo(&conn, "priv", "/photos/priv.jpg", "h-shared");
    insert_photo(&conn, "pub", "/photos/pub.jpg", "h-shared");
    mark_ocr_done(&conn, "solo", "h-solo", "独特文本 独有");
    mark_ocr_done(&conn, "priv", "h-shared", "共享文本 发票");
    mark_ocr_done(&conn, "pub", "h-shared", "共享文本 发票");

    conn.execute(
        "INSERT INTO albums (id, name, is_private) VALUES ('a1', 'Private', 1)",
        [],
    )
    .unwrap();
    for id in ["solo", "priv"] {
        conn.execute(
            "INSERT INTO album_photos (album_id, photo_id) VALUES ('a1', ?1)",
            params![id],
        )
        .unwrap();
    }

    // 两张私密照片的行都删除：即使 priv 的 hash 仍被公开照片引用，
    // 公开照片也有自己的行，不需要保留私密照片这一行。
    let deleted = queue::prune_private(&conn).unwrap();
    assert_eq!(deleted, 2);

    for id in ["solo", "priv"] {
        let rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM photo_ocr WHERE photo_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0, "{id} must not keep an OCR row");
    }

    assert_eq!(ocr_page(&conn, "共享文本 发票"), vec!["pub".to_string()]);
    let counts = queue::counts(&conn).unwrap();
    assert_eq!(counts.done, 1, "counts must exclude private photos");
    assert_eq!(counts.total_photos, 1);
}

#[test]
fn private_ocr_rows_are_not_reused_as_shared_results() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "priv", "/photos/priv.jpg", "shared-hash");
    insert_photo(&conn, "pub", "/photos/pub.jpg", "shared-hash");
    // 模拟历史遗留：OCR 关闭期间照片转入私密相册，旧行没有被清理。
    mark_ocr_done(&conn, "priv", "shared-hash", "私密照片上的文字");
    conn.execute(
        "INSERT INTO albums (id, name, is_private) VALUES ('a1', 'Private', 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO album_photos (album_id, photo_id) VALUES ('a1', 'priv')",
        [],
    )
    .unwrap();

    assert!(
        queue::find_shared_result(&conn, "shared-hash", "pub")
            .unwrap()
            .is_none(),
        "a private photo's OCR result must not be shared"
    );

    // 开启/重建索引时会把遗留的私密行清掉。
    queue::enqueue_all(&conn).unwrap();
    let priv_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM photo_ocr WHERE photo_id = 'priv'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(priv_rows, 0);
}

#[test]
fn finish_refuses_to_store_text_for_a_photo_that_became_private() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "p1", "/photos/a.jpg", "h1");
    queue::enqueue_paths(&conn, &["/photos/a.jpg".to_string()]).unwrap();
    let job = queue::claim_next(&conn).unwrap().unwrap();

    conn.execute(
        "INSERT INTO albums (id, name, is_private) VALUES ('a1', 'Private', 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO album_photos (album_id, photo_id) VALUES ('a1', ?1)",
        params![job.photo_id],
    )
    .unwrap();

    let written = queue::finish(&conn, &job, "done", Some("不应写回的文字"), 1, 0.9).unwrap();
    assert!(!written);
    let rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM photo_ocr WHERE photo_id = ?1",
            params![job.photo_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rows, 0);
    assert!(ocr_page(&conn, "不应写回的文字").is_empty());
}
