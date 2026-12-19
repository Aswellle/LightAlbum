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

/// 判断 `candidate` 是否位于 `root` 目录之下（含 root 自身）。
///
/// 用路径组件比较，而不是字符串前缀：
///   - `/Photos/A` 不能匹配 `/Photos/AB`（字符串前缀会误判）；
///   - Windows 上反斜杠与正斜杠混用、大小写差异都由 `Path` 组件比较消化；
///   - 末尾分隔符（`/Photos/`）不会产生空组件。
fn path_is_within(candidate: &std::path::Path, root: &std::path::Path) -> bool {
    let mut cand = candidate.components();
    for part in root.components() {
        match cand.next() {
            Some(c) if path_component_eq(c, part) => {}
            _ => return false,
        }
    }
    true
}

/// Windows 的路径比较大小写不敏感；其它平台按字节比较。
fn path_component_eq(a: std::path::Component<'_>, b: std::path::Component<'_>) -> bool {
    let a = a.as_os_str().to_string_lossy();
    let b = b.as_os_str().to_string_lossy();
    if cfg!(windows) {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b
    }
}

/// 检测某文件夹（含全部后代目录）下 DB 中记录的文件，哪些已不存在于磁盘。
///
/// D-01：`folder_path` 存的是**扫描根目录**，嵌套子目录里的照片行也是这个值
/// （见 scan.rs 的 `folder_path: path.clone()`）。因此不能只按 `folder_path = ?`
/// 精确匹配——那样父目录重扫时永远看不到子目录的照片，这些记录会一直挂在
/// 图库里，磁盘上已经不存在的文件也永远不会被标记。
///
/// 这里改为先按 `folder_path` 粗筛（走索引），再用路径组件比较确认该行确实
/// 在本次扫描根之下，避免把兄弟目录的照片算进来。
///
/// `skip_beneath` 是这次扫描没能读取的位置（权限、卷离线）：它们下面的行
/// 不参与判定。文件很可能还在，只是这次没看到；把它们标成缺失，一次目录
/// 权限变化就会让一整个目录的照片从图库里消失。
///
/// 只返回 `is_deleted = 0` 的行：已经进入回收站的记录不参与缺失判定。
pub fn find_missing(
    conn: &Connection,
    folder_path: &str,
    skip_beneath: &[std::path::PathBuf],
) -> Result<Vec<String>> {
    let root = std::path::Path::new(folder_path);
    let mut missing = Vec::new();

    // 候选行的 folder_path 一定是本次扫描根 path 的「祖先、自身或后代」：
    //   - 自身：照片由本次扫描根索引；
    //   - 祖先：先导入 /Photos，之后又把 /Photos/2025 单独加为图库并扫描，
    //           这些行的 folder_path 仍是 /Photos（file_path 唯一，不会重复插入）；
    //   - 后代：反过来先导入 /Photos/2025，再导入父目录 /Photos 扫描。
    // 三种情况都必须被识别，否则父目录重扫会漏掉子目录照片（D-01）。
    let ancestors = ancestor_paths(root);
    let mut candidates: Vec<(String, String)> = Vec::new();

    // 1) 祖先 + 自身：数量等于路径深度，走 idx_photos_folder。
    if !ancestors.is_empty() {
        let placeholders = (1..=ancestors.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id, file_path FROM photos \
             WHERE is_deleted = 0 AND folder_path IN ({placeholders})"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(ancestors.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            candidates.push(row?);
        }
    }

    // 2) 后代扫描根：`folder_path` 以 `{root}{sep}` 开头。用 TEXT 范围比较
    //    （BINARY collation，可走索引）而不是 LIKE，避免 NOCASE 让索引失效。
    let prefix = descendant_prefix(root);
    if let Some(prefix) = prefix {
        if let Some(upper) = prefix_upper_bound(&prefix) {
            let mut stmt = conn.prepare(
                "SELECT id, file_path FROM photos \
                 WHERE is_deleted = 0 AND folder_path >= ?1 AND folder_path < ?2",
            )?;
            let rows = stmt.query_map(rusqlite::params![prefix, upper], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                candidates.push(row?);
            }
        }
    }

    // 组件级校验：`/Photos/A` 不能匹配 `/Photos/AB`，兄弟目录不能被算进来。
    let mut seen = std::collections::HashSet::new();
    for (id, file_path) in candidates {
        let path = std::path::Path::new(&file_path);
        if !path_is_within(path, root) {
            continue;
        }
        // 这次没读到的位置：下面行的存在与否无从判断，保持原样。
        if skip_beneath
            .iter()
            .any(|unreadable| path.starts_with(unreadable))
        {
            continue;
        }
        if !seen.insert(id.clone()) {
            continue;
        }
        if !path.exists() {
            tracing::debug!("File missing from disk: {file_path}");
            missing.push(id);
        }
    }

    Ok(missing)
}

/// `root` 自身及其所有祖先目录的字符串形式（用于 `folder_path IN (...)`）。
fn ancestor_paths(root: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    for ancestor in root.ancestors() {
        // 空路径（相对路径耗尽组件后）没有意义。
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        out.push(ancestor.to_string_lossy().to_string());
    }
    out
}

/// 后代目录的字符串前缀：`/Photos` → `/Photos/`。
fn descendant_prefix(root: &std::path::Path) -> Option<String> {
    let text = root.to_string_lossy();
    if text.is_empty() {
        return None;
    }
    let sep = std::path::MAIN_SEPARATOR;
    if text.ends_with(sep) || text.ends_with('/') || text.ends_with('\\') {
        Some(text.to_string())
    } else {
        Some(format!("{text}{sep}"))
    }
}

/// 前缀的上界：把最后一个字节 +1，得到 `folder_path < upper` 的范围终点。
/// 字节为 0xFF 时无法递增，返回 None（此时跳过该范围查询）。
fn prefix_upper_bound(prefix: &str) -> Option<String> {
    let mut bytes = prefix.as_bytes().to_vec();
    let last = bytes.pop()?;
    if last == 0xFF {
        return None;
    }
    bytes.push(last + 1);
    String::from_utf8(bytes).ok()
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

    #[test]
    fn rows_beneath_an_unreadable_directory_are_not_reported_missing() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.db");
        let conn = Connection::open(&db).unwrap();
        schema::run_migrations(&conn, &db).unwrap();
        insert_batch(
            &conn,
            &[
                photo("/photos/locked/a.jpg", "2024-01-01T00:00:00Z"),
                photo("/photos/open/b.jpg", "2024-01-01T00:00:00Z"),
            ],
        )
        .unwrap();
        let root = "/photos";

        // 两个文件都不在磁盘上：全部读得到时两个都算缺失。
        assert_eq!(find_missing(&conn, root, &[]).unwrap().len(), 2);

        // locked 这次读不到：它下面的行保持原样，只有 open 的行被报告。
        let partial = find_missing(&conn, root, &[PathBuf::from("/photos/locked")]).unwrap();
        assert_eq!(partial.len(), 1);
        let reported: String = conn
            .query_row(
                "SELECT file_path FROM photos WHERE id = ?1",
                [&partial[0]],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(reported, "/photos/open/b.jpg");

        // 扫描根本身读不到（卷离线、根目录权限）：等于什么都没看到。
        assert!(find_missing(&conn, root, &[PathBuf::from(root)])
            .unwrap()
            .is_empty());
    }
}
