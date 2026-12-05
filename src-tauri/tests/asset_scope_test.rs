//! The asset protocol is scoped to library data, not the whole filesystem.

use light_album_lib::asset_scope::collect_roots;
use light_album_lib::db::photo::{self, NewPhoto};
use light_album_lib::db::schema;
use rusqlite::{params, Connection};
use std::path::PathBuf;
use tempfile::tempdir;

fn sample_photo(folder_path: &str, file_path: &str) -> NewPhoto {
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

#[test]
fn collects_thumbnail_watched_and_photo_folders() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("test.db");
    let conn = Connection::open(&db_path).unwrap();
    schema::run_migrations(&conn, &db_path).unwrap();

    let library_root = dir.path().join("library");
    let year_folder = library_root.join("2024");
    let other_folder = dir.path().join("removed-library");

    conn.execute(
        "INSERT INTO watched_folders (path) VALUES (?1)",
        params![library_root.to_string_lossy()],
    )
    .unwrap();

    photo::insert_batch(
        &conn,
        &[
            sample_photo(
                &year_folder.to_string_lossy(),
                &year_folder.join("a.jpg").to_string_lossy(),
            ),
            sample_photo(
                &year_folder.to_string_lossy(),
                &year_folder.join("b.jpg").to_string_lossy(),
            ),
            sample_photo(
                &other_folder.to_string_lossy(),
                &other_folder.join("c.jpg").to_string_lossy(),
            ),
        ],
    )
    .unwrap();

    let thumb_dir = dir.path().join("thumbnails");
    let roots = collect_roots(&conn, &thumb_dir).unwrap();

    assert!(roots.recursive.contains(&thumb_dir));
    assert!(roots.recursive.contains(&library_root));

    // Folders under a watched root are already covered recursively.
    assert!(roots
        .recursive
        .iter()
        .any(|root| year_folder.starts_with(root)));
    assert!(!roots.flat.contains(&year_folder));

    // A folder whose watched-folder row is gone still needs a flat grant.
    assert!(roots.flat.contains(&other_folder));
    assert!(!roots.recursive.contains(&other_folder));
    assert!(!roots.flat.iter().any(|path| path == &PathBuf::from("")));
}
