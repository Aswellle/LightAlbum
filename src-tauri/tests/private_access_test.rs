//! SEC-H3：私密相册照片的按 ID 读取校验。
use light_album_lib::auth::access::{
    ensure_album_access, ensure_photo_access, ensure_photos_access, ensure_undo_access,
};
use light_album_lib::auth::session::generate_token;
use light_album_lib::db::album;
use light_album_lib::db::photo::{self, query_paged, NewPhoto};
use light_album_lib::db::schema;
use light_album_lib::db::search::{library_stats, search, suggestions, SearchQuery};
use light_album_lib::query::filter::PhotoFilter;
use rusqlite::{params, Connection};
use tempfile::tempdir;

fn sample_photo(file_path: &str) -> NewPhoto {
    NewPhoto {
        file_path: file_path.into(),
        file_name: file_path.rsplit('/').next().unwrap_or(file_path).into(),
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

fn setup() -> (tempfile::TempDir, Connection, String, String) {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("test.db");
    let conn = Connection::open(&db_path).unwrap();
    schema::run_migrations(&conn, &db_path).unwrap();

    photo::insert_batch(
        &conn,
        &[
            sample_photo("/photos/private.jpg"),
            sample_photo("/photos/public.jpg"),
        ],
    )
    .unwrap();

    let private_id: String = conn
        .query_row(
            "SELECT id FROM photos WHERE file_path = '/photos/private.jpg'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let public_id: String = conn
        .query_row(
            "SELECT id FROM photos WHERE file_path = '/photos/public.jpg'",
            [],
            |row| row.get(0),
        )
        .unwrap();

    conn.execute(
        "INSERT INTO albums (id, name, is_private, password_hash) VALUES (?1, ?2, 1, 'hash')",
        params!["album-private", "Private"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO albums (id, name, is_private) VALUES (?1, ?2, 0)",
        params!["album-public", "Public"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO album_photos (album_id, photo_id) VALUES (?1, ?2)",
        params!["album-private", private_id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO album_photos (album_id, photo_id) VALUES (?1, ?2)",
        params!["album-public", public_id],
    )
    .unwrap();

    (dir, conn, private_id, public_id)
}

fn assert_token_required(result: light_album_lib::error::Result<()>) {
    let err = result.expect_err("private photo without token must be rejected");
    assert!(
        err.to_string().contains("TOKEN_REQUIRED"),
        "unexpected error: {err}"
    );
}

#[test]
fn test_undo_of_private_album_operations_requires_token() {
    let (_dir, conn, private_id, public_id) = setup();
    let secret = b"test-secret";
    let token = generate_token(secret, "album-private");

    let add_payload = serde_json::json!({
        "album_id": "album-private",
        "photo_ids": [private_id],
    })
    .to_string();
    assert_token_required(ensure_undo_access(
        &conn,
        secret,
        "album_photos_add",
        &add_payload,
        None,
    ));
    assert!(ensure_undo_access(
        &conn,
        secret,
        "album_photos_add",
        &add_payload,
        Some(&token)
    )
    .is_ok());

    let delete_payload = serde_json::json!({ "ids": [private_id] }).to_string();
    assert_token_required(ensure_undo_access(
        &conn,
        secret,
        "photo_delete",
        &delete_payload,
        None,
    ));
    assert!(
        ensure_undo_access(&conn, secret, "photo_delete", &delete_payload, Some(&token)).is_ok()
    );

    // 公开照片的撤销不需要令牌。
    let public_payload = serde_json::json!({ "ids": [public_id] }).to_string();
    assert!(ensure_undo_access(&conn, secret, "photo_delete", &public_payload, None).is_ok());
}

#[test]
fn test_folder_removal_skips_private_album_photos() {
    let (_dir, conn, _private_id, _public_id) = setup();

    // 常规的文件夹移除没有令牌：只软删除公开照片。
    let affected = photo::soft_delete_folder(&conn, "/photos", false).unwrap();
    assert_eq!(affected, 1);

    let deleted: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM photos WHERE folder_path = '/photos' AND is_deleted = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(deleted, 1);
}

#[test]
fn test_public_album_auto_cover_skips_private_photos() {
    let (_dir, conn, private_id, public_id) = setup();
    let ids = vec![private_id.clone(), public_id.clone()];

    let best = album::find_best_portrait(&conn, &ids, false)
        .unwrap()
        .expect("public photo should be eligible");
    assert_eq!(best, public_id);

    assert!(album::find_best_portrait(&conn, &ids, true)
        .unwrap()
        .is_some());
}

#[test]
fn test_private_photo_requires_album_token() {
    let (_dir, conn, private_id, public_id) = setup();
    let secret = b"test-secret";
    let token = generate_token(secret, "album-private");

    assert!(ensure_photo_access(&conn, secret, &public_id, None).is_ok());
    assert_token_required(ensure_photo_access(&conn, secret, &private_id, None));
    assert_token_required(ensure_photo_access(&conn, secret, &private_id, Some("bad")));
    assert!(ensure_photo_access(&conn, secret, &private_id, Some(&token)).is_ok());

    let ids = vec![private_id.clone(), public_id.clone()];
    assert_token_required(ensure_photos_access(&conn, secret, &ids, None));
    assert!(ensure_photos_access(&conn, secret, &ids, Some(&token)).is_ok());
    assert!(ensure_photos_access(&conn, secret, &[public_id], None).is_ok());

    assert_token_required(ensure_album_access(&conn, secret, "album-private", None));
    assert!(ensure_album_access(&conn, secret, "album-private", Some(&token)).is_ok());
    assert!(ensure_album_access(&conn, secret, "album-public", None).is_ok());

    // token 绑定相册：另一个私密相册的 token 不能解锁本相册。
    let other_token = generate_token(secret, "album-other");
    assert_token_required(ensure_photo_access(
        &conn,
        secret,
        &private_id,
        Some(&other_token),
    ));
}

#[test]
fn test_private_photos_are_excluded_from_global_search_and_stats() {
    let (_dir, conn, private_id, _public_id) = setup();

    // 文本搜索：私密照片不可见，公开照片正常返回。
    let private_page = search(
        &conn,
        &SearchQuery {
            text: Some("private".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(private_page.total, 0);
    assert!(private_page.items.is_empty());

    let public_page = search(
        &conn,
        &SearchQuery {
            text: Some("public".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(public_page.total, 1);

    // 标签视图同样不能泄漏私密照片。
    conn.execute(
        "INSERT INTO tags (id, name, color) VALUES ('tag-1', 'secret', '#fff')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO photo_tags (photo_id, tag_id) VALUES (?1, 'tag-1')",
        [&private_id],
    )
    .unwrap();
    let tag_page = search(
        &conn,
        &SearchQuery {
            tag_ids: Some(vec!["tag-1".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(tag_page.total, 0);

    // 自动补全与库统计不应暴露私密照片的文件名/数量。
    let public_suggestions = suggestions(&conn, "private", 10).unwrap();
    assert!(public_suggestions.file_names.is_empty());
    let stats = library_stats(&conn).unwrap();
    assert_eq!(stats.total_photos, 1);
    assert_eq!(stats.total_albums, 1, "private albums must not be counted");

    // 只被私密照片使用的标签不出现在公共标签列表与搜索建议里；
    // 解锁私密相册的会话可以拿到完整列表。
    let public_tags = light_album_lib::db::tag::list_tags_for_session(&conn, false).unwrap();
    assert!(
        public_tags.iter().all(|t| t.id != "tag-1"),
        "private-only tag must be hidden from public tag list"
    );
    let private_tags = light_album_lib::db::tag::list_tags_for_session(&conn, true).unwrap();
    assert!(private_tags.iter().any(|t| t.id == "tag-1"));
    let tag_suggestions = suggestions(&conn, "sec", 10).unwrap();
    assert!(
        tag_suggestions.tags.iter().all(|t| t.id != "tag-1"),
        "private-only tag must be hidden from public suggestions"
    );
}

#[test]
fn test_public_album_does_not_expose_photo_that_is_also_private() {
    let (_dir, conn, private_id, public_id) = setup();

    // 同一张私密照片同时加入公开相册：从公开相册侧也不能看到它。
    conn.execute(
        "INSERT INTO album_photos (album_id, photo_id) VALUES ('album-public', ?1)",
        [&private_id],
    )
    .unwrap();

    let public_filter = PhotoFilter {
        album_id: Some("album-public".into()),
        ..Default::default()
    };
    let page = query_paged(&conn, &public_filter, None, 100).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].id, public_id);

    // 私密相册视图（已授权）仍然能看到自己的照片。
    let private_filter = PhotoFilter {
        album_id: Some("album-private".into()),
        include_private: true,
        ..Default::default()
    };
    let page = query_paged(&conn, &private_filter, None, 100).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].id, private_id);

    // album_photos_list 使用独立的 list_photos SQL，同样不能从公开相册泄漏。
    let page = album::list_photos(&conn, "album-public", None, 100).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].id, public_id);
    let page = album::list_photos(&conn, "album-private", None, 100).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].id, private_id);

    // 侧边栏摘要的 photo_count 也不能把跨私密相册的照片算进去。
    let summaries = album::list_summaries(&conn).unwrap();
    let public_summary = summaries
        .iter()
        .find(|album| album.id == "album-public")
        .expect("public album summary");
    assert_eq!(public_summary.photo_count, 1);
    let all = album::list_all_summaries(&conn).unwrap();
    let private_summary = all
        .iter()
        .find(|album| album.id == "album-private")
        .expect("private album summary");
    assert_eq!(private_summary.photo_count, 1);
}

#[test]
fn test_public_album_fallback_cover_skips_private_photos() {
    let (_dir, conn, private_id, public_id) = setup();
    // 公开相册里只有一张同时属于私密相册的照片，且没有显式封面。
    conn.execute(
        "INSERT INTO album_photos (album_id, photo_id) VALUES ('album-public', ?1)",
        [&private_id],
    )
    .unwrap();
    conn.execute(
        "DELETE FROM album_photos WHERE album_id = 'album-public' AND photo_id = ?1",
        [&public_id],
    )
    .unwrap();

    let album = album::get_by_id(&conn, "album-public").unwrap().unwrap();
    assert_eq!(
        album.cover_photo_id, None,
        "public album must not fall back to a private photo as cover"
    );
    let summaries = album::list_summaries(&conn).unwrap();
    let summary = summaries
        .iter()
        .find(|a| a.id == "album-public")
        .expect("public album summary");
    assert_eq!(summary.cover_photo_id, None);
    assert_eq!(summary.photo_count, 0);
}

#[test]
fn test_capability_binds_to_the_private_album_whose_token_matches() {
    let (_dir, conn, private_id, _public_id) = setup();
    let secret = b"test-secret";
    // 同一张照片同时属于两个私密相册。
    conn.execute(
        "INSERT INTO albums (id, name, is_private, password_hash) VALUES ('album-private-2', 'Private 2', 1, 'hash')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO album_photos (album_id, photo_id) VALUES ('album-private-2', ?1)",
        [&private_id],
    )
    .unwrap();
    let token = generate_token(secret, "album-private-2");
    let bound = light_album_lib::photo_asset::private_album_for_session(
        &conn,
        secret,
        &private_id,
        Some(&token),
    );
    assert_eq!(bound.as_deref(), Some("album-private-2"));
    assert!(light_album_lib::photo_asset::private_album_for_session(
        &conn,
        secret,
        &private_id,
        None
    )
    .is_none());
}
