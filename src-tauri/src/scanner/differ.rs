// src-tauri/src/scanner/differ.rs
//
// 增量扫描差异计算
//
// 职责：
//   将文件系统上的文件列表与数据库中已索引的记录进行比对，
//   输出需要新增、更新或标记为缺失的文件集合。
//
// 比对策略：
//   - 新增：file_path 在 DB 中不存在
//   - 更新：file_path 存在，但 modified_at 或 file_size 与 DB 不一致
//   - 缺失：DB 中记录的文件在磁盘上已不存在（find_missing 单独处理）
//
// 性能：
//   diff_batch 一次查询一批路径（最多 BATCH_SIZE 条），
//   使用 IN (...) 参数绑定，单次 RTT 完成比对。

use crate::error::Result;
use crate::scanner::walker::FileEntry;
use rusqlite::Connection;
use std::collections::HashMap;

/// 差异计算结果
#[derive(Debug, Default)]
pub struct DiffResult {
    /// 需要新增到 DB 的文件
    pub to_add: Vec<FileEntry>,
    /// 需要更新 DB 记录的文件（元数据变更）
    pub to_update: Vec<FileEntry>,
}

/// 将一批文件与 DB 中的记录进行比对
///
/// 通过单次 SQL IN 查询获取这批文件在 DB 中的状态，
/// 比较 modified_at（精确到秒）和 file_size 判断是否需要更新。
pub fn diff_batch(conn: &Connection, entries: &[FileEntry]) -> Result<DiffResult> {
    if entries.is_empty() {
        return Ok(DiffResult::default());
    }

    // 构建路径 → 文件系统信息的 Map（快速查找）
    let entries_map: HashMap<&str, &FileEntry> = entries
        .iter()
        .filter_map(|e| e.path.to_str().map(|s| (s, e)))
        .collect();

    if entries_map.is_empty() {
        return Ok(DiffResult::default());
    }

    // 从 DB 查询这批路径的已有记录
    // 使用 params_from_iter 动态绑定（安全，无注入风险）
    let paths: Vec<&str> = entries_map.keys().copied().collect();

    let placeholders = (1..=paths.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");

    let sql = format!(
        "SELECT file_path, file_size, modified_at, is_deleted, deleted_at \
         FROM photos \
         WHERE file_path IN ({placeholders})" // 注意：不加 is_deleted = 0，即使已软删除的文件也要检测到
                                              // 若文件重新出现（用户移回），应能重新激活
    );

    let mut stmt = conn.prepare(&sql)?;

    // file_path → (db_size, db_modified, is_deleted, deleted_at)
    let mut existing: HashMap<String, (i64, String, bool, Option<String>)> = HashMap::new();

    let rows = stmt.query_map(rusqlite::params_from_iter(paths.iter()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, bool>(3)?,
            row.get::<_, Option<String>>(4)?,
        ))
    })?;

    for row in rows {
        let (path, size, modified, is_deleted, deleted_at) = row?;
        existing.insert(path, (size, modified, is_deleted, deleted_at));
    }

    // ── 差异判断 ──
    let mut result = DiffResult::default();

    for (path_str, entry) in &entries_map {
        let file_modified = entry.modified_at.format("%Y-%m-%dT%H:%M:%SZ").to_string();

        match existing.get(*path_str) {
            None => {
                // 新文件
                result.to_add.push((*entry).clone());
            }
            Some((db_size, db_modified, is_deleted, deleted_at)) => {
                // 文件存在，判断是否有变化
                let size_changed = *db_size != entry.file_size as i64;
                // 时间比较：截取到秒（DB 存储精度为秒）
                let time_changed = db_modified != &file_modified;
                // watcher 因文件暂时消失而标记的缺失行（deleted_at 为 NULL）
                // 在文件重新出现时必须重新激活；用户主动删除（deleted_at
                // 非 NULL）的行保持删除状态，不能被扫描复活。
                let reappeared = *is_deleted && deleted_at.is_none();

                if size_changed || time_changed || reappeared {
                    result.to_update.push((*entry).clone());
                }
                // 否则：文件未变，跳过
            }
        }
    }

    Ok(result)
}

/// 检测某文件夹下 DB 中记录的文件，哪些已不存在于磁盘（缺失检测）
///
/// 返回缺失文件的 photo ID 列表（供 soft_delete 使用）。
/// 注意：此函数需要遍历 DB 记录并逐一检查磁盘，
/// 对于大型库（10万+）需要批次处理，避免一次锁定 DB 过长。
pub fn find_missing(conn: &Connection, folder_path: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT id, file_path FROM photos \
         WHERE folder_path = ?1 AND is_deleted = 0",
    )?;

    let mut missing = Vec::new();

    let rows = stmt.query_map(rusqlite::params![folder_path], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;

    for row in rows {
        let (id, file_path) = row?;
        if !std::path::Path::new(&file_path).exists() {
            tracing::debug!("File missing from disk: {file_path}");
            missing.push(id);
        }
    }

    Ok(missing)
}

/// 从 DB 中获取某文件夹的（路径 → mtime + size）索引，
/// 用于快速判断增量扫描时哪些文件已存在。
pub fn load_folder_index(
    conn: &Connection,
    folder_path: &str,
) -> Result<HashMap<String, (i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT file_path, file_size, modified_at FROM photos \
         WHERE folder_path = ?1 AND is_deleted = 0",
    )?;

    let mut index = HashMap::new();
    let rows = stmt.query_map(rusqlite::params![folder_path], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;

    for row in rows {
        let (path, size, modified) = row?;
        index.insert(path, (size, modified));
    }

    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::photo::{insert_batch, mark_missing, soft_delete, NewPhoto};
    use crate::db::schema;
    use chrono::TimeZone;
    use std::path::PathBuf;

    fn photo(path: &str, modified: &str) -> NewPhoto {
        NewPhoto {
            file_path: path.into(),
            file_name: path.rsplit('/').next().unwrap_or(path).into(),
            file_size: 1024,
            file_hash: format!("hash-{path}"),
            width: 100,
            height: 100,
            orientation: 1,
            format: "jpeg".into(),
            created_at: modified.into(),
            modified_at: modified.into(),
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

    fn entry(path: &str) -> FileEntry {
        FileEntry {
            path: PathBuf::from(path),
            file_name: path.rsplit('/').next().unwrap_or(path).into(),
            file_size: 1024,
            modified_at: chrono::Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap(),
        }
    }

    #[test]
    fn reappeared_missing_file_is_scheduled_for_update() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.db");
        let conn = Connection::open(&db).unwrap();
        schema::run_migrations(&conn, &db).unwrap();

        insert_batch(
            &conn,
            &[
                photo("/photos/reappear.jpg", "2024-01-01T00:00:00Z"),
                photo("/photos/user-deleted.jpg", "2024-01-01T00:00:00Z"),
            ],
        )
        .unwrap();
        mark_missing(&conn, "/photos/reappear.jpg").unwrap();
        let user_deleted: String = conn
            .query_row(
                "SELECT id FROM photos WHERE file_path = '/photos/user-deleted.jpg'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        soft_delete(&conn, &[user_deleted]).unwrap();

        let diff = diff_batch(
            &conn,
            &[
                entry("/photos/reappear.jpg"),
                entry("/photos/user-deleted.jpg"),
            ],
        )
        .unwrap();

        // 缺失行（deleted_at = NULL）重新出现 → 必须进入 to_update；
        // 用户主动删除的行不能被扫描复活。
        assert_eq!(diff.to_update.len(), 1);
        assert_eq!(
            diff.to_update[0].path,
            PathBuf::from("/photos/reappear.jpg")
        );
    }
}
