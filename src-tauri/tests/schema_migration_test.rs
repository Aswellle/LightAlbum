use light_album_lib::db::schema;
use r2d2_sqlite::SqliteConnectionManager;
use tempfile::tempdir;

#[test]
fn test_migration_idempotent() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("test.db");
    let mgr = SqliteConnectionManager::file(&db);
    let pool = r2d2::Pool::builder().max_size(1).build(mgr).unwrap();
    let conn = pool.get().unwrap();

    // 运行两次 migration，不应 panic 或返回错误
    schema::run_migrations(&conn, &db).expect("first migration failed");
    schema::run_migrations(&conn, &db).expect("second migration (idempotency) failed");
}

#[test]
fn test_tables_exist_after_migration() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("test.db");
    let mgr = SqliteConnectionManager::file(&db);
    let pool = r2d2::Pool::builder().max_size(1).build(mgr).unwrap();
    let conn = pool.get().unwrap();
    schema::run_migrations(&conn, &db).unwrap();

    let tables: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap();
        stmt.query_map([], |row| row.get(0))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect()
    };

    for expected in &[
        "photos",
        "albums",
        "album_photos",
        "tags",
        "photo_tags",
        "undo_log",
        "watched_folders",
        "library_meta",
    ] {
        assert!(
            tables.contains(&expected.to_string()),
            "missing table: {expected}"
        );
    }
}

#[test]
fn test_library_revision_persists_monotonically() {
    use light_album_lib::state::store_revision;

    let dir = tempdir().unwrap();
    let db = dir.path().join("test.db");
    let mgr = SqliteConnectionManager::file(&db);
    let pool = r2d2::Pool::builder().max_size(1).build(mgr).unwrap();
    {
        let conn = pool.get().unwrap();
        schema::run_migrations(&conn, &db).unwrap();
    }

    store_revision(&pool, 7);
    // 并发写入可能乱序，落盘值必须保持最大版本，不能回退。
    store_revision(&pool, 4);
    let conn = pool.get().unwrap();
    let value: String = conn
        .query_row(
            "SELECT value FROM library_meta WHERE key = 'revision'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(value, "7");
}

#[test]
fn test_migration_backup_includes_uncheckpointed_wal_data() {
    use light_album_lib::db::photo::{self, NewPhoto};

    let dir = tempdir().unwrap();
    let db = dir.path().join("test.db");

    let conn = rusqlite::Connection::open(&db).unwrap();
    schema::run_migrations(&conn, &db).unwrap();

    // 模拟旧版本数据库：把 user_version 调回 5，下一次启动会触发迁移备份。
    conn.execute_batch("PRAGMA user_version = 5;").unwrap();

    // 在 WAL 中写入一条已提交但尚未 checkpoint 的记录。
    photo::insert_batch(
        &conn,
        &[NewPhoto {
            file_path: "/photos/wal.jpg".into(),
            file_name: "wal.jpg".into(),
            file_size: 1024,
            file_hash: "hash-wal".into(),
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
        }],
    )
    .unwrap();

    // 迁移会先 checkpoint 再复制备份；备份必须包含上面这条记录。
    schema::run_migrations(&conn, &db).unwrap();

    let backup_path = db.with_extension("db.bak.5");
    assert!(backup_path.exists(), "migration backup was not created");

    let backup = rusqlite::Connection::open(&backup_path).unwrap();
    let count: i64 = backup
        .query_row(
            "SELECT COUNT(*) FROM photos WHERE file_path = '/photos/wal.jpg'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1, "backup is missing data that was still in the WAL");
}

// ─────────────────────────────────────────────────────────
//  P-04：v7 迁移
// ─────────────────────────────────────────────────────────

#[test]
fn test_v7_creates_file_name_sort_index_and_lockout_table() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("test.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    schema::run_migrations(&conn, &db).unwrap();

    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, schema::LATEST_VERSION);

    let index_sql: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='index' AND name='idx_photos_deleted_file_name_id'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        index_sql.to_uppercase().contains("COLLATE NOCASE"),
        "排序索引必须使用与 ORDER BY 一致的 collation：{index_sql}"
    );
    assert!(
        index_sql.contains("id"),
        "复合索引必须包含 id 作为稳定次级排序键：{index_sql}"
    );

    let table_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='private_album_lockout'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(table_exists, 1);
}

#[test]
fn test_v7_upgrades_a_v6_database_without_losing_data() {
    use light_album_lib::db::photo::{self, NewPhoto};

    let dir = tempdir().unwrap();
    let db = dir.path().join("test.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    schema::run_migrations(&conn, &db).unwrap();

    photo::insert_batch(
        &conn,
        &[NewPhoto {
            file_path: "/photos/keep.jpg".into(),
            file_name: "keep.jpg".into(),
            file_size: 1024,
            file_hash: "hash-keep".into(),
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
        }],
    )
    .unwrap();

    // 模拟 v6 数据库：回退版本号后重新迁移，等同于旧库升级到 v7。
    conn.execute_batch("PRAGMA user_version = 6;").unwrap();
    schema::run_migrations(&conn, &db).unwrap();

    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, schema::LATEST_VERSION);

    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM photos WHERE file_path = '/photos/keep.jpg'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1, "v7 迁移不能丢失已有照片");
}

#[test]
fn test_v7_migration_is_idempotent() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("test.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    schema::run_migrations(&conn, &db).unwrap();

    // 已是 v7 的库重复启动：不重建、不报错。
    for _ in 0..3 {
        schema::run_migrations(&conn, &db).unwrap();
    }
    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, schema::LATEST_VERSION);
}
