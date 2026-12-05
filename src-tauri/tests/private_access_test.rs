//! SEC-H3：私密相册照片的按 ID 读取校验。
use light_album_lib::auth::access::{
    ensure_album_access, ensure_photo_access, ensure_photos_access,
};
use light_album_lib::auth::session::generate_token;
use light_album_lib::db::photo::{self, NewPhoto};
use light_album_lib::db::schema;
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
