//! D-01 / D-03 / D-04：数据完整性回归测试。
//!
//! - D-01：父目录扫描必须能识别嵌套子目录中已缺失的照片。
//! - D-03：永久删除只作用于已进入回收站（is_deleted = 1）的行。
//! - D-04：回收站列表排除 watcher 标记缺失（deleted_at IS NULL）的行。

use light_album_lib::db::photo::{self, query_paged, NewPhoto};
use light_album_lib::db::schema;
use light_album_lib::query::filter::PhotoFilter;
use light_album_lib::scanner::differ::find_missing;
use rusqlite::Connection;
use tempfile::tempdir;

fn photo(file_path: &str, folder_path: &str) -> NewPhoto {
    NewPhoto {
        file_path: file_path.into(),
        file_name: file_path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(file_path)
            .into(),
        file_size: 1024,
        file_hash: uuid::Uuid::new_v4().to_string(),
        width: 100,
        height: 100,
        orientation: 1,
        format: "jpeg".into(),
        created_at: "2024-01-01T00:00:00Z".into(),
        modified_at: "2024-01-01T00:00:00Z".into(),
        folder_path: folder_path.into(),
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

fn setup() -> (tempfile::TempDir, Connection) {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("test.db");
    let conn = Connection::open(&db_path).unwrap();
    schema::run_migrations(&conn, &db_path).unwrap();
    (dir, conn)
}

fn id_of(conn: &Connection, file_path: &str) -> String {
    conn.query_row(
        "SELECT id FROM photos WHERE file_path = ?1",
        [file_path],
        |row| row.get(0),
    )
    .unwrap()
}

// ─────────────────────────────────────────────────────────
//  D-01：嵌套目录的缺失检测
// ─────────────────────────────────────────────────────────

#[test]
fn find_missing_sees_photos_in_nested_subdirectories() {
    let (dir, conn) = setup();
    let root = dir.path().join("Photos");
    let nested = root.join("2025").join("Travel");
    std::fs::create_dir_all(&nested).unwrap();

    // 三张照片：根目录、一级子目录、多级嵌套子目录。全部由根目录扫描索引，
    // 因此 folder_path 都是根目录。
    let root_file = root.join("a.jpg");
    let child_file = root.join("2025").join("b.jpg");
    let deep_file = nested.join("c.jpg");
    for f in [&root_file, &child_file, &deep_file] {
        std::fs::write(f, b"x").unwrap();
    }

    let root_s = root.to_string_lossy().to_string();
    photo::insert_batch(
        &conn,
        &[
            photo(&root_file.to_string_lossy(), &root_s),
            photo(&child_file.to_string_lossy(), &root_s),
            photo(&deep_file.to_string_lossy(), &root_s),
        ],
    )
    .unwrap();

    // 一开始都在磁盘上 → 没有缺失
    assert!(find_missing(&conn, &root_s, &[]).unwrap().is_empty());

    // 删掉深层那张：父目录扫描必须发现它
    std::fs::remove_file(&deep_file).unwrap();
    let missing = find_missing(&conn, &root_s, &[]).unwrap();
    assert_eq!(missing.len(), 1, "嵌套子目录中的缺失文件必须被识别");
    assert_eq!(missing[0], id_of(&conn, &deep_file.to_string_lossy()));
}

#[test]
fn find_missing_does_not_leak_into_sibling_directories() {
    let (dir, conn) = setup();
    let photos = dir.path().join("Photos");
    let sibling = dir.path().join("Photos2");
    std::fs::create_dir_all(&photos).unwrap();
    std::fs::create_dir_all(&sibling).unwrap();

    let ours = photos.join("keep.jpg");
    let theirs = sibling.join("other.jpg");
    std::fs::write(&ours, b"x").unwrap();
    std::fs::write(&theirs, b"y").unwrap();

    photo::insert_batch(
        &conn,
        &[
            photo(&ours.to_string_lossy(), &photos.to_string_lossy()),
            photo(&theirs.to_string_lossy(), &sibling.to_string_lossy()),
        ],
    )
    .unwrap();

    // 删除兄弟目录里的文件：扫描 /Photos 不能把它算作缺失
    std::fs::remove_file(&theirs).unwrap();
    let missing = find_missing(&conn, &photos.to_string_lossy(), &[]).unwrap();
    assert!(
        missing.is_empty(),
        "/Photos 不能匹配 /Photos2（前缀相同但是兄弟目录）"
    );
}

#[test]
fn find_missing_skips_rows_already_in_the_trash() {
    let (dir, conn) = setup();
    let root = dir.path().join("Photos");
    std::fs::create_dir_all(&root).unwrap();
    let gone = root.join("gone.jpg");

    let root_s = root.to_string_lossy().to_string();
    photo::insert_batch(&conn, &[photo(&gone.to_string_lossy(), &root_s)]).unwrap();
    let id = id_of(&conn, &gone.to_string_lossy());
    photo::soft_delete(&conn, &[id]).unwrap();

    assert!(
        find_missing(&conn, &root_s, &[]).unwrap().is_empty(),
        "已在回收站的照片不参与缺失检测"
    );
}

// ─────────────────────────────────────────────────────────
//  D-03：永久删除的 is_deleted 守卫
// ─────────────────────────────────────────────────────────

#[test]
fn purge_refuses_photos_that_are_not_in_the_trash() {
    let (dir, conn) = setup();
    let root = dir.path().join("Photos");
    std::fs::create_dir_all(&root).unwrap();
    let live = root.join("live.jpg");
    std::fs::write(&live, b"x").unwrap();

    photo::insert_batch(
        &conn,
        &[photo(&live.to_string_lossy(), &root.to_string_lossy())],
    )
    .unwrap();
    let id = id_of(&conn, &live.to_string_lossy());

    let removed = photo::purge(&conn, std::slice::from_ref(&id)).unwrap();
    assert!(removed.is_empty(), "未进入回收站的照片不能被永久删除");
    assert!(
        photo::get_by_id(&conn, &id).unwrap().is_some(),
        "记录必须保留"
    );
    assert!(live.exists(), "原文件必须保留");
}

#[test]
fn purge_deletes_trashed_rows_and_reports_them() {
    let (dir, conn) = setup();
    let root = dir.path().join("Photos");
    std::fs::create_dir_all(&root).unwrap();
    let trashed = root.join("trashed.jpg");

    photo::insert_batch(
        &conn,
        &[photo(&trashed.to_string_lossy(), &root.to_string_lossy())],
    )
    .unwrap();
    let id = id_of(&conn, &trashed.to_string_lossy());
    photo::soft_delete(&conn, std::slice::from_ref(&id)).unwrap();

    let removed = photo::purge(&conn, std::slice::from_ref(&id)).unwrap();
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].0, id);
    assert!(photo::get_by_id(&conn, &id).unwrap().is_none());
}

#[test]
fn purge_with_mixed_ids_only_removes_the_trashed_ones() {
    let (dir, conn) = setup();
    let root = dir.path().join("Photos");
    std::fs::create_dir_all(&root).unwrap();
    let live = root.join("live.jpg");
    let trashed = root.join("trashed.jpg");

    photo::insert_batch(
        &conn,
        &[
            photo(&live.to_string_lossy(), &root.to_string_lossy()),
            photo(&trashed.to_string_lossy(), &root.to_string_lossy()),
        ],
    )
    .unwrap();
    let live_id = id_of(&conn, &live.to_string_lossy());
    let trashed_id = id_of(&conn, &trashed.to_string_lossy());
    photo::soft_delete(&conn, std::slice::from_ref(&trashed_id)).unwrap();

    let removed = photo::purge(&conn, &[live_id.clone(), trashed_id.clone()]).unwrap();
    assert_eq!(removed.len(), 1, "只有回收站里的那张被删除");
    assert_eq!(removed[0].0, trashed_id);
    assert!(photo::get_by_id(&conn, &live_id).unwrap().is_some());
}

#[test]
fn purge_skips_watcher_missing_rows_without_deleted_at() {
    let (dir, conn) = setup();
    let root = dir.path().join("Photos");
    std::fs::create_dir_all(&root).unwrap();
    let offline = root.join("offline.jpg");

    photo::insert_batch(
        &conn,
        &[photo(&offline.to_string_lossy(), &root.to_string_lossy())],
    )
    .unwrap();
    let id = id_of(&conn, &offline.to_string_lossy());
    // watcher 标记缺失：is_deleted = 1 但 deleted_at 为 NULL
    photo::mark_missing(&conn, &offline.to_string_lossy()).unwrap();

    let removed = photo::purge(&conn, std::slice::from_ref(&id)).unwrap();
    assert!(removed.is_empty(), "暂时离线的文件不能被当作回收站内容删除");
    assert!(photo::get_by_id(&conn, &id).unwrap().is_some());
}

// ─────────────────────────────────────────────────────────
//  D-04：回收站查询排除 watcher 缺失
// ─────────────────────────────────────────────────────────

#[test]
fn trash_list_excludes_watcher_missing_rows() {
    let (dir, conn) = setup();
    let root = dir.path().join("Photos");
    std::fs::create_dir_all(&root).unwrap();
    let user_deleted = root.join("user-deleted.jpg");
    let offline = root.join("offline.jpg");

    photo::insert_batch(
        &conn,
        &[
            photo(&user_deleted.to_string_lossy(), &root.to_string_lossy()),
            photo(&offline.to_string_lossy(), &root.to_string_lossy()),
        ],
    )
    .unwrap();
    let user_id = id_of(&conn, &user_deleted.to_string_lossy());
    photo::soft_delete(&conn, std::slice::from_ref(&user_id)).unwrap();
    photo::mark_missing(&conn, &offline.to_string_lossy()).unwrap();

    let filter = PhotoFilter {
        is_deleted: true,
        ..PhotoFilter::default()
    };
    let page = query_paged(&conn, &filter, None, 50).unwrap();

    assert_eq!(page.items.len(), 1, "回收站只显示用户主动删除的照片");
    assert_eq!(page.items[0].id, user_id);
    assert_eq!(page.total, 1);
}

#[test]
fn restoring_a_watcher_missing_photo_keeps_it_visible() {
    // 文件重新出现后，watcher 会 reactivate；此过程不应受回收站筛选影响。
    let (dir, conn) = setup();
    let root = dir.path().join("Photos");
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("reappear.jpg");
    std::fs::write(&file, b"x").unwrap();

    photo::insert_batch(
        &conn,
        &[photo(&file.to_string_lossy(), &root.to_string_lossy())],
    )
    .unwrap();
    photo::mark_missing(&conn, &file.to_string_lossy()).unwrap();
    assert!(photo::reactivate_missing(&conn, &file.to_string_lossy()).unwrap());

    let filter = PhotoFilter::default();
    let page = query_paged(&conn, &filter, None, 50).unwrap();
    assert_eq!(page.items.len(), 1, "复活后应重新出现在常规视图");
}

// ─────────────────────────────────────────────────────────
//  P-04：file_name 排序走复合索引 + keyset 分页正确
// ─────────────────────────────────────────────────────────

fn file_name_page(conn: &Connection, cursor: Option<&str>, asc: bool) -> Vec<String> {
    let filter = PhotoFilter {
        sort_by: Some("file_name".into()),
        sort_asc: asc,
        ..PhotoFilter::default()
    };
    query_paged(conn, &filter, cursor, 3)
        .unwrap()
        .items
        .into_iter()
        .map(|p| p.file_name)
        .collect()
}

#[test]
fn file_name_sort_uses_the_composite_index() {
    let (_dir, conn) = setup();
    // EXPLAIN QUERY PLAN 的输出包含 "USING INDEX idx_photos_file_name_nocase_id"
    // 时，说明 ORDER BY 被索引直接满足，不需要临时 B 树排序。
    let plan: Vec<String> = {
        let mut stmt = conn
            .prepare(
                "EXPLAIN QUERY PLAN \
                 SELECT id, file_name FROM photos p \
                 WHERE p.is_deleted = 0 \
                 ORDER BY p.file_name COLLATE NOCASE DESC, p.id DESC LIMIT 10",
            )
            .unwrap();
        stmt.query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let joined = plan.join("\n");
    assert!(
        joined.contains("idx_photos_deleted_file_name_id"),
        "file_name 排序应使用复合索引，实际计划：\n{joined}"
    );
}

#[test]
fn file_name_sort_is_case_insensitive_and_stable() {
    let (dir, conn) = setup();
    let root = dir.path().join("Photos");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.to_string_lossy().to_string();

    // 大小写不同但 NOCASE 相同的名称，验证排序不因大小写跳动。
    let names = ["b.jpg", "A.jpg", "a.jpg", "C.jpg", "c.jpg", "B.jpg"];
    let photos: Vec<NewPhoto> = names
        .iter()
        .map(|n| photo(&root.join(n).to_string_lossy(), &root_s))
        .collect();
    photo::insert_batch(&conn, &photos).unwrap();

    let asc = file_name_page(&conn, None, true);
    let lowered: Vec<String> = asc.iter().map(|n| n.to_lowercase()).collect();
    let mut sorted = lowered.clone();
    sorted.sort();
    assert_eq!(lowered, sorted, "升序必须大小写不敏感：{asc:?}");
}

#[test]
fn file_name_keyset_pagination_has_no_gaps_or_duplicates() {
    let (dir, conn) = setup();
    let root = dir.path().join("Photos");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.to_string_lossy().to_string();

    // 包含同名文件（不同目录），验证 id 作为次级排序键保证稳定分页。
    let names = [
        "dup.jpg", "dup.jpg", "dup.jpg", "aaa.jpg", "zzz.jpg", "mmm.jpg", "qqq.jpg",
    ];
    let photos: Vec<NewPhoto> = names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let sub = root.join(format!("sub{i}"));
            std::fs::create_dir_all(&sub).unwrap();
            photo(&sub.join(n).to_string_lossy(), &root_s)
        })
        .collect();
    photo::insert_batch(&conn, &photos).unwrap();

    let filter = PhotoFilter {
        sort_by: Some("file_name".into()),
        sort_asc: true,
        ..PhotoFilter::default()
    };

    // 逐页翻完，收集全部 ID。
    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = query_paged(&conn, &filter, cursor.as_deref(), 2).unwrap();
        for item in &page.items {
            seen.push(item.id.clone());
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
        assert!(seen.len() <= names.len(), "分页不能无限循环");
    }

    assert_eq!(seen.len(), names.len(), "翻页不能漏项：{seen:?}");
    let unique: std::collections::HashSet<_> = seen.iter().collect();
    assert_eq!(unique.len(), seen.len(), "翻页不能出现重复项");
}
