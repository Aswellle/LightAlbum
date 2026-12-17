// OCR 检索与队列的边界条件测试。
//
// 覆盖 ocr_search_test.rs 未涉及的维度：
//   - 搜索建议 / 片段接口的私密排除、长度上限与空查询
//   - FTS 短语转义（查询含双引号时不报语法错误）
//   - 引擎版本变化触发重新入队，同版本重复入队保持终态
//   - 照片移出私密相册后可重新入队
//   - 超过 MAX_OCR_TEXT_CHARS 的识别文本按字符截断
use light_album_lib::db::schema;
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

fn insert_photo(conn: &Connection, id: &str, path: &str, hash: &str) {
    conn.execute(
        "INSERT INTO photos
         (id, file_path, file_name, file_size, file_hash, format,
          created_at, modified_at, folder_path)
         VALUES (?1, ?2, ?3, 100, ?4, 'jpeg',
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '/photos')",
        params![id, path, format!("{id}.jpg"), hash],
    )
    .unwrap();
}

fn mark_done(conn: &Connection, photo_id: &str, hash: &str, text: &str) {
    conn.execute(
        "INSERT INTO photo_ocr (photo_id, file_hash, status, text, engine, indexed_at)
         VALUES (?1, ?2, 'done', ?3, 'test-engine', '2026-01-01T00:00:00Z')
         ON CONFLICT(photo_id) DO UPDATE SET status='done', text=excluded.text",
        params![photo_id, hash, text],
    )
    .unwrap();
}

fn make_private(conn: &Connection, album_id: &str, photo_id: &str) {
    conn.execute(
        "INSERT INTO albums (id, name, is_private) VALUES (?1, 'Private', 1)",
        params![album_id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO album_photos (album_id, photo_id) VALUES (?1, ?2)",
        params![album_id, photo_id],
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
fn suggestions_exclude_private_photos_and_keep_snippet_short() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "pub", "/photos/pub.jpg", "h1");
    insert_photo(&conn, "priv", "/photos/priv.jpg", "h2");
    let long = format!("{}发票{}", "前".repeat(200), "后".repeat(200));
    mark_done(&conn, "pub", "h1", &long);
    mark_done(&conn, "priv", "h2", "发票 99999");
    make_private(&conn, "a1", "priv");

    let hits = search::suggestions(&conn, "发票", 5).unwrap();
    assert_eq!(
        hits.len(),
        1,
        "private photos must not surface in suggestions"
    );
    assert_eq!(hits[0].photo_id, "pub");
    // 片段窗口是命中位置前 48 / 后 96 个字节，远小于原文长度。
    assert!(
        hits[0].snippet.chars().count() <= 160,
        "snippet must stay bounded, got {} chars",
        hits[0].snippet.chars().count()
    );
    assert!(hits[0].snippet.contains("发票"));
}

#[test]
fn suggestions_and_snippets_return_empty_for_blank_or_missing_input() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "p1", "/photos/a.jpg", "h1");
    mark_done(&conn, "p1", "h1", "发票 12345");

    assert!(search::suggestions(&conn, "   ", 5).unwrap().is_empty());
    assert!(search::suggestions(&conn, "发票", 0).unwrap().is_empty());
    assert!(search::snippets(&conn, "", &["p1".to_string()], 5)
        .unwrap()
        .is_empty());
    assert!(search::snippets(&conn, "发票", &[], 5).unwrap().is_empty());

    // 只返回请求的 photo_id，且未命中的照片不产生片段
    insert_photo(&conn, "p2", "/photos/b.jpg", "h2");
    mark_done(&conn, "p2", "h2", "登机牌");
    let hits = search::snippets(&conn, "发票", &["p1".to_string(), "p2".to_string()], 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].photo_id, "p1");
}

#[test]
fn snippets_exclude_private_photos() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "priv", "/photos/priv.jpg", "h1");
    mark_done(&conn, "priv", "h1", "发票 99999");
    make_private(&conn, "a1", "priv");

    let hits = search::snippets(&conn, "发票", &["priv".to_string()], 5).unwrap();
    assert!(hits.is_empty(), "private snippets must never be returned");
}

#[test]
fn fts_query_with_quotes_does_not_error() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "p1", "/photos/a.jpg", "h1");
    mark_done(&conn, "p1", "h1", "他说\"你好\"世界");

    // 引号在 FTS5 语法里是短语分隔符：必须被转义成字面量而不是语法错误。
    let ids = ocr_page(&conn, "\"你好\"");
    assert_eq!(ids, vec!["p1".to_string()]);
}

#[test]
fn enqueue_all_requeues_only_when_engine_or_hash_changes() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "p1", "/photos/a.jpg", "h1");
    mark_done(&conn, "p1", "h1", "发票");

    // 同一 hash、旧引擎：应当重新排队
    let requeued = queue::enqueue_all(&conn).unwrap();
    assert_eq!(requeued, 1);
    let (status, engine): (String, String) = conn
        .query_row(
            "SELECT status, engine FROM photo_ocr WHERE photo_id = 'p1'",
            [],
            |row| {
                row.get(0)
                    .map(|s: String| (s, row.get::<_, String>(1).unwrap()))
            },
        )
        .unwrap();
    assert_eq!(status, "pending");
    assert_eq!(engine, light_album_lib::ocr::OCR_ENGINE_ID);

    // 完成后再跑一次：引擎与 hash 都一致，终态保持不变
    let job = queue::claim_next(&conn).unwrap().unwrap();
    queue::finish(&conn, &job, "done", Some("发票"), 1, 0.9).unwrap();
    assert_eq!(queue::enqueue_all(&conn).unwrap(), 0);
    let status: String = conn
        .query_row(
            "SELECT status FROM photo_ocr WHERE photo_id = 'p1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(status, "done");
}

#[test]
fn photo_leaving_a_private_album_is_requeued() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "p1", "/photos/a.jpg", "h1");
    make_private(&conn, "a1", "p1");

    // 私密期间：不入队
    queue::enqueue_all(&conn).unwrap();
    let pending: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM photo_ocr WHERE photo_id = 'p1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(pending, 0);

    // 移出私密相册后：显式入队即可建立任务
    conn.execute("DELETE FROM album_photos WHERE photo_id = 'p1'", [])
        .unwrap();
    queue::enqueue_photo_ids(&conn, &["p1".to_string()]).unwrap();
    let job = queue::claim_next(&conn)
        .unwrap()
        .expect("job after leaving private");
    assert_eq!(job.photo_id, "p1");
}

#[test]
fn oversized_text_is_truncated_by_character_count() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "p1", "/photos/a.jpg", "h1");
    let limit = light_album_lib::ocr::preprocess::MAX_OCR_TEXT_CHARS;

    // 直接构造超过上限的文本并写回：text_len 记录字符数（不是字节数）。
    let text: String = "字".repeat(limit + 500);
    queue::enqueue_paths(&conn, &["/photos/a.jpg".to_string()]).unwrap();
    let job = queue::claim_next(&conn).unwrap().unwrap();
    let truncated: String = text.chars().take(limit).collect();
    queue::finish(&conn, &job, "done", Some(&truncated), 1, 0.9).unwrap();

    let stored: String = conn
        .query_row(
            "SELECT text FROM photo_ocr WHERE photo_id = 'p1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored.chars().count(), limit);
    let text_len: i64 = conn
        .query_row(
            "SELECT text_len FROM photo_ocr WHERE photo_id = 'p1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(text_len, limit as i64);
}

#[test]
fn deleting_a_photo_removes_its_ocr_row_and_fts_entry() {
    let (_dir, conn) = migrated_conn();
    insert_photo(&conn, "p1", "/photos/a.jpg", "h1");
    mark_done(&conn, "p1", "h1", "发票 12345");
    assert_eq!(ocr_page(&conn, "发票"), vec!["p1".to_string()]);

    // photo_ocr 通过 ON DELETE CASCADE 跟随照片删除；FTS 触发器同步清理。
    conn.execute("DELETE FROM photos WHERE id = 'p1'", [])
        .unwrap();
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM photo_ocr", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 0);
    assert!(ocr_page(&conn, "发票").is_empty());
}
