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
    /// `to_update` 里之前被标记为缺失、这次文件又出现了的路径（是 `to_update` 的子集）。
    /// 这些行在图库里本来不可见：无论内容是否变化，恢复后都要作为“新增”通知前端。
    pub reappeared: Vec<String>,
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
        "SELECT file_path, file_size, modified_at, is_deleted, deleted_at, file_hash \
         FROM photos \
         WHERE file_path IN ({placeholders})" // 注意：不加 is_deleted = 0，即使已软删除的文件也要检测到
                                              // 若文件重新出现（用户移回），应能重新激活
    );

    let mut stmt = conn.prepare(&sql)?;

    // file_path → (db_size, db_modified, is_deleted, deleted_at, db_hash)
    let mut existing: HashMap<String, (i64, String, bool, Option<String>, String)> = HashMap::new();

    let rows = stmt.query_map(rusqlite::params_from_iter(paths.iter()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, bool>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, String>(5)?,
        ))
    })?;

    for row in rows {
        let (path, size, modified, is_deleted, deleted_at, hash) = row?;
        existing.insert(path, (size, modified, is_deleted, deleted_at, hash));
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
            Some((db_size, db_modified, is_deleted, deleted_at, db_hash)) => {
                // 文件存在，判断是否有变化
                let size_changed = *db_size != entry.file_size as i64;
                // 时间比较：截取到秒（DB 存储精度为秒）
                let time_changed = db_modified != &file_modified;
                // watcher 因文件暂时消失而标记的缺失行（deleted_at 为 NULL）
                // 在文件重新出现时必须重新激活；用户主动删除（deleted_at
                // 非 NULL）的行保持删除状态，不能被扫描复活。
                let reappeared = *is_deleted && deleted_at.is_none();
                // 没有哈希的可见行要再读一次：空哈希的行生成不了缩略图。只比较
                // stat 的话它永远不会再被读到——stat 早就和磁盘一致了。
                let needs_hash = db_hash.is_empty() && !(*is_deleted && deleted_at.is_some());

                if size_changed || time_changed || reappeared || needs_hash {
                    result.to_update.push((*entry).clone());
                    if reappeared {
                        result.reappeared.push((*path_str).to_string());
                    }
                }
                // 否则：文件未变，跳过
            }
        }
    }

    Ok(result)
}

/// 缺失检测每页读取的行数。内存里同时只有这一页，不随图库规模增长。
pub const MISSING_PAGE: u32 = 2000;

/// 分页遍历某个目录之下当前可见的行（`is_deleted = 0`），按 file_path 升序。
///
/// 行按 `file_path` 的唯一索引做范围扫描：以 `{root}{sep}` 开头的全部路径。
/// D-01：`folder_path` 存的是扫描根目录，嵌套子目录里的照片行也是这个值，
/// 先后以不同目录为根导入过的行 `folder_path` 各不相同——所以不按 `folder_path`
/// 找，而是直接按文件路径的范围找，嵌套子目录和两种导入顺序都覆盖到；
/// 带分隔符的前缀也保证 `/Photos/A` 不会把 `/Photos/AB` 下的行算进来。
///
/// 以前这里先把候选行全部收进一个 Vec，再持着数据库连接逐个 `exists()`：
/// 十万行时内存和连接占用都随图库规模增长。现在一次只取一页，调用方在
/// 两页之间释放连接去核对磁盘（见 [`gone_from_disk`]）。
pub struct MissingScan {
    lower: String,
    upper: String,
    after: Option<String>,
    done: bool,
}

impl MissingScan {
    /// `root` 之下可见的行。`root` 为空时不会产出任何行。
    pub fn new(root: &std::path::Path) -> Self {
        let bounds = descendant_prefix(root)
            .and_then(|prefix| prefix_upper_bound(&prefix).map(|upper| (prefix, upper)));
        let (lower, upper) = bounds.unwrap_or_default();
        Self {
            done: lower.is_empty(),
            lower,
            upper,
            after: None,
        }
    }

    /// 下一页 `(id, file_path)`，最多 [`MISSING_PAGE`] 行；读完后返回空 Vec。
    pub fn page(&mut self, conn: &Connection) -> Result<Vec<(String, String)>> {
        if self.done {
            return Ok(Vec::new());
        }
        let mut sql = String::from(
            "SELECT id, file_path FROM photos \
             WHERE is_deleted = 0 AND file_path >= ?1 AND file_path < ?2",
        );
        if self.after.is_some() {
            sql.push_str(" AND file_path > ?3");
        }
        sql.push_str(" ORDER BY file_path LIMIT ");
        sql.push_str(&MISSING_PAGE.to_string());

        let mut stmt = conn.prepare(&sql)?;
        let row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<(String, String)> {
            Ok((row.get(0)?, row.get(1)?))
        };
        let rows: Vec<(String, String)> = match &self.after {
            Some(after) => stmt
                .query_map(rusqlite::params![self.lower, self.upper, after], row)?
                .collect::<rusqlite::Result<_>>()?,
            None => stmt
                .query_map(rusqlite::params![self.lower, self.upper], row)?
                .collect::<rusqlite::Result<_>>()?,
        };
        self.done = rows.len() < MISSING_PAGE as usize;
        if let Some((_, last)) = rows.last() {
            self.after = Some(last.clone());
        }
        Ok(rows)
    }
}

/// 一页行里磁盘上确实已经不存在的那些。
///
/// `skip_beneath` 是这次扫描没能读取的位置（权限、卷离线）：它们下面的行
/// 不参与判定。文件很可能还在，只是这次没看到；把它们标成缺失，一次目录
/// 权限变化就会让一整个目录的照片从图库里消失。
///
/// 只有“没有这个文件”才算消失；读不出状态（权限、卷不可达）的行保持原样。
pub fn gone_from_disk(
    page: Vec<(String, String)>,
    skip_beneath: &[std::path::PathBuf],
) -> Vec<(String, String)> {
    let mut gone = Vec::new();
    for (id, file_path) in page {
        let path = std::path::Path::new(&file_path);
        if skip_beneath
            .iter()
            .any(|unreadable| path.starts_with(unreadable))
        {
            continue;
        }
        if crate::scanner::settle::is_gone(path) {
            tracing::debug!("File missing from disk: {file_path}");
            gone.push((id, file_path));
        }
    }
    gone
}

/// 检测某文件夹（含全部后代目录）下 DB 中记录的文件，哪些已不存在于磁盘，
/// 一次返回全部 id。
///
/// 生产路径用 [`MissingScan`] + [`gone_from_disk`] 分页处理（见
/// `commands::scan::run_scan`）；这个封装给需要一次性拿到结果的调用方和
/// 基准使用，会一直持有传入的连接。
///
/// `skip_beneath` 的含义见 [`gone_from_disk`]。只返回 `is_deleted = 0` 的行：
/// 已经进入回收站的记录不参与缺失判定。
pub fn find_missing(
    conn: &Connection,
    folder_path: &str,
    skip_beneath: &[std::path::PathBuf],
) -> Result<Vec<String>> {
    let mut scan = MissingScan::new(std::path::Path::new(folder_path));
    let mut missing = Vec::new();
    loop {
        let page = scan.page(conn)?;
        if page.is_empty() {
            return Ok(missing);
        }
        missing.extend(
            gone_from_disk(page, skip_beneath)
                .into_iter()
                .map(|(id, _)| id),
        );
    }
}

/// 目录之下路径的公共前缀：`/Photos` → `/Photos/`。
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

/// 前缀的上界：把最后一个字节 +1，得到 `file_path < upper` 的范围终点。
/// 字节为 0xFF 时无法递增，返回 None（此时没有可用的范围）。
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

    /// 测试里的路径用 `/` 写；`file_path` 入库时是原生分隔符，范围比较之前先统一。
    fn native(text: &str) -> String {
        text.replace('/', std::path::MAIN_SEPARATOR_STR)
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
        // 恢复可见的行要单独标出来：对前端它是“新增”，不是“修改”。
        assert_eq!(diff.reappeared, ["/photos/reappear.jpg"]);
    }

    #[test]
    fn a_visible_row_without_a_hash_is_scheduled_for_update() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.db");
        let conn = Connection::open(&db).unwrap();
        schema::run_migrations(&conn, &db).unwrap();
        insert_batch(
            &conn,
            &[
                photo("/photos/no-hash.jpg", "2024-01-01T00:00:00Z"),
                photo("/photos/has-hash.jpg", "2024-01-01T00:00:00Z"),
                photo("/photos/trashed.jpg", "2024-01-01T00:00:00Z"),
            ],
        )
        .unwrap();
        conn.execute(
            "UPDATE photos SET file_hash = ''              WHERE file_path IN ('/photos/no-hash.jpg', '/photos/trashed.jpg')",
            [],
        )
        .unwrap();
        let trashed: String = conn
            .query_row(
                "SELECT id FROM photos WHERE file_path = '/photos/trashed.jpg'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        soft_delete(&conn, &[trashed]).unwrap();

        let diff = diff_batch(
            &conn,
            &[
                entry("/photos/no-hash.jpg"),
                entry("/photos/has-hash.jpg"),
                entry("/photos/trashed.jpg"),
            ],
        )
        .unwrap();

        // stat 与磁盘一致、但没有哈希的可见行要再读一次；有哈希的不动，用户删掉的不碰。
        assert_eq!(diff.to_update.len(), 1);
        assert_eq!(diff.to_update[0].path, PathBuf::from("/photos/no-hash.jpg"));
        assert!(diff.reappeared.is_empty());
    }

    #[test]
    fn rows_beneath_an_unreadable_directory_are_not_reported_missing() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.db");
        let conn = Connection::open(&db).unwrap();
        schema::run_migrations(&conn, &db).unwrap();
        let (root, locked) = (native("/photos"), native("/photos/locked"));
        insert_batch(
            &conn,
            &[
                photo(&native("/photos/locked/a.jpg"), "2024-01-01T00:00:00Z"),
                photo(&native("/photos/open/b.jpg"), "2024-01-01T00:00:00Z"),
            ],
        )
        .unwrap();

        // 两个文件都不在磁盘上：全部读得到时两个都算缺失。
        assert_eq!(find_missing(&conn, &root, &[]).unwrap().len(), 2);

        // locked 这次读不到：它下面的行保持原样，只有 open 的行被报告。
        let partial = find_missing(&conn, &root, &[PathBuf::from(&locked)]).unwrap();
        assert_eq!(partial.len(), 1);
        let reported: String = conn
            .query_row(
                "SELECT file_path FROM photos WHERE id = ?1",
                [&partial[0]],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(reported, native("/photos/open/b.jpg"));

        // 扫描根本身读不到（卷离线、根目录权限）：等于什么都没看到。
        assert!(find_missing(&conn, &root, &[PathBuf::from(&root)])
            .unwrap()
            .is_empty());
    }

    #[test]
    fn missing_scan_pages_through_nested_rows_without_repeats() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.db");
        let conn = Connection::open(&db).unwrap();
        schema::run_migrations(&conn, &db).unwrap();

        // 嵌套子目录里的行 folder_path 仍是扫描根（D-01）；兄弟目录的行不能被算进来。
        let rows: Vec<NewPhoto> = (0..MISSING_PAGE as usize + 3)
            .map(|i| {
                photo(
                    &native(&format!("/photos/sub/dir-{}/p-{i}.jpg", i % 7)),
                    "2024-01-01T00:00:00Z",
                )
            })
            .collect();
        insert_batch(&conn, &rows).unwrap();
        insert_batch(
            &conn,
            &[photo(
                &native("/photos-backup/other.jpg"),
                "2024-01-01T00:00:00Z",
            )],
        )
        .unwrap();

        let root = native("/photos");
        let mut scan = MissingScan::new(std::path::Path::new(&root));
        let mut seen: Vec<String> = Vec::new();
        let mut pages = 0;
        loop {
            let page = scan.page(&conn).unwrap();
            if page.is_empty() {
                break;
            }
            pages += 1;
            assert!(page.len() as u32 <= MISSING_PAGE);
            seen.extend(page.into_iter().map(|(_, path)| path));
        }

        // 跨过分页边界：正好两页，每行只出现一次，顺序即查询顺序。
        assert_eq!(pages, 2);
        assert_eq!(seen.len(), MISSING_PAGE as usize + 3);
        let mut sorted = seen.clone();
        sorted.sort();
        assert_eq!(seen, sorted);
        let inside = native("/photos/");
        assert!(seen.iter().all(|path| path.starts_with(&inside)));

        // 空根目录没有可用的范围，不产出任何行。
        let mut empty = MissingScan::new(std::path::Path::new(""));
        assert!(empty.page(&conn).unwrap().is_empty());
    }
}
