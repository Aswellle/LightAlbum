// src-tauri/src/db/photo.rs
//
// 照片数据层 — 完整 CRUD + 分页查询
// Round-4（F-05）：新增 PhotoThumb 精简类型 + query_paged 使用投影 SQL
//
// F-05 修复说明：
//   原 query_paged 执行 SELECT p.*，将 photos 表全部 30+ 列序列化后
//   经 IPC 传输到前端，但前端 PhotoThumb 接口仅需 12 个字段。
//   以 100 条/页计算，每页多传输约 50-80KB 无用 JSON，
//   前端 serde 反序列化开销也随之增加。
//
//   修复：
//     1. 新增 PhotoThumb 结构体（12 字段，与前端接口完全对齐）
//     2. 新增 row_to_photo_thumb 行映射函数
//     3. PhotoPage.items 类型从 Vec<Photo> 改为 Vec<PhotoThumb>
//     4. query_paged 的 SELECT 改为精确列枚举
//        附带 file_size + imported_at（仅用于游标构建，不进入 PhotoThumb 结构）
//
// PrivateAlbum（v1 新增）：
//   query_paged 在非相册视图（album_id = None）时，
//   自动排除属于私密相册（albums.is_private = 1）的照片，
//   使私密相册内的照片在「所有照片」「收藏」「文件夹」等视图中不可见。
//
// 其他说明：
//   - Photo（完整体）保持不变，供 photos_get / photos_get_batch 使用
//   - row_to_photo 保持不变

use crate::error::{AppError, Result};
use crate::query::filter::PhotoFilter;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

// ─────────────────────────────────────────────────────────
//  数据结构
// ─────────────────────────────────────────────────────────

/// 完整照片实体（对应 DB photos 表所有字段）
/// 用于 photos_get / photos_get_batch（EXIF 面板 / 大图预览）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Photo {
    pub id: String,
    pub file_path: String,
    pub file_name: String,
    pub file_size: i64,
    pub file_hash: String,
    pub width: i32,
    pub height: i32,
    pub orientation: i32,
    pub format: String,
    pub created_at: String,
    pub modified_at: String,
    pub imported_at: String,
    pub folder_path: String,
    pub gps_lat: Option<f64>,
    pub gps_lng: Option<f64>,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens_model: Option<String>,
    pub focal_length: Option<f64>,
    pub aperture: Option<f64>,
    pub shutter_speed: Option<String>,
    pub iso: Option<i32>,
    pub exposure_comp: Option<f64>,
    pub is_favorite: bool,
    pub is_deleted: bool,
    pub deleted_at: Option<String>,
    pub rating: i32,
    pub thumbnail_s: Option<String>,
    pub thumbnail_m: Option<String>,
    pub thumbnail_l: Option<String>,
}

/// 网格视图精简型（F-05 新增）
/// 仅包含 photos_list / search_photos / album_photos_list 所需的 12 个字段，
/// 与前端 PhotoThumb 接口严格对齐，消除 IPC 冗余传输。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhotoThumb {
    pub id: String,
    pub file_name: String,
    pub width: i32,
    pub height: i32,
    pub orientation: i32,
    pub created_at: String,
    pub is_favorite: bool,
    pub is_deleted: bool,
    pub thumbnail_s: Option<String>,
    pub thumbnail_m: Option<String>,
    pub format: String,
    pub folder_path: String,
}

/// F-05：12 字段精简投影 SQL（被 query_paged / search / album_photos_list 共用）
/// file_size 和 imported_at 额外追加，供游标构建使用，不进入 PhotoThumb
pub const PHOTO_THUMB_SELECT: &str = "p.id, p.file_name, p.width, p.height, p.orientation, \
     p.created_at, p.is_favorite, p.is_deleted, \
     p.thumbnail_s, p.thumbnail_m, p.format, p.folder_path, \
     p.file_size, p.imported_at";

/// 分页响应（F-05：items 改为 Vec<PhotoThumb>）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhotoPage {
    pub items: Vec<PhotoThumb>,
    pub next_cursor: Option<String>,
    pub total: i64,
}

/// 插入新照片的数据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewPhoto {
    pub file_path: String,
    pub file_name: String,
    pub file_size: i64,
    pub file_hash: String,
    pub width: i32,
    pub height: i32,
    pub orientation: i32,
    pub format: String,
    pub created_at: String,
    pub modified_at: String,
    pub folder_path: String,
    pub gps_lat: Option<f64>,
    pub gps_lng: Option<f64>,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens_model: Option<String>,
    pub focal_length: Option<f64>,
    pub aperture: Option<f64>,
    pub shutter_speed: Option<String>,
    pub iso: Option<i32>,
    pub exposure_comp: Option<f64>,
}

// ─────────────────────────────────────────────────────────
//  Row 映射
// ─────────────────────────────────────────────────────────

/// 完整 Photo 行映射（SELECT * 查询使用）
pub fn row_to_photo(row: &rusqlite::Row<'_>) -> rusqlite::Result<Photo> {
    Ok(Photo {
        id: row.get("id")?,
        file_path: row.get("file_path")?,
        file_name: row.get("file_name")?,
        file_size: row.get("file_size")?,
        file_hash: row.get("file_hash")?,
        width: row.get("width")?,
        height: row.get("height")?,
        orientation: row.get::<_, Option<i32>>("orientation")?.unwrap_or(1),
        format: row.get("format")?,
        created_at: row.get("created_at")?,
        modified_at: row.get("modified_at")?,
        imported_at: row.get("imported_at")?,
        folder_path: row.get("folder_path")?,
        gps_lat: row.get("gps_lat")?,
        gps_lng: row.get("gps_lng")?,
        camera_make: row.get("camera_make")?,
        camera_model: row.get("camera_model")?,
        lens_model: row.get::<_, Option<String>>("lens_model").unwrap_or(None),
        focal_length: row.get("focal_length")?,
        aperture: row.get("aperture")?,
        shutter_speed: row.get("shutter_speed")?,
        iso: row.get("iso")?,
        exposure_comp: row.get::<_, Option<f64>>("exposure_comp").unwrap_or(None),
        is_favorite: row.get::<_, i32>("is_favorite")? != 0,
        is_deleted: row.get::<_, i32>("is_deleted")? != 0,
        deleted_at: row.get("deleted_at")?,
        rating: row.get::<_, Option<i32>>("rating")?.unwrap_or(0),
        thumbnail_s: row.get("thumbnail_s")?,
        thumbnail_m: row.get("thumbnail_m")?,
        thumbnail_l: row.get("thumbnail_l")?,
    })
}

/// F-05：精简 PhotoThumb 行映射（PHOTO_THUMB_SELECT 投影查询使用）
/// 通过列名访问，与列顺序无关，安全
pub fn row_to_photo_thumb(row: &rusqlite::Row<'_>) -> rusqlite::Result<PhotoThumb> {
    Ok(PhotoThumb {
        id: row.get("id")?,
        file_name: row.get("file_name")?,
        width: row.get("width")?,
        height: row.get("height")?,
        orientation: row.get::<_, Option<i32>>("orientation")?.unwrap_or(1),
        created_at: row.get("created_at")?,
        is_favorite: row.get::<_, i32>("is_favorite")? != 0,
        is_deleted: row.get::<_, i32>("is_deleted")? != 0,
        thumbnail_s: row.get("thumbnail_s")?,
        thumbnail_m: row.get("thumbnail_m")?,
        format: row.get("format")?,
        folder_path: row.get("folder_path")?,
    })
}

// ─────────────────────────────────────────────────────────
//  写操作（不变）
// ─────────────────────────────────────────────────────────

pub fn insert_batch(conn: &Connection, photos: &[NewPhoto]) -> Result<usize> {
    let tx = conn.unchecked_transaction()?;
    let mut inserted = 0usize;

    for p in photos {
        let rows = tx.execute(
            r#"INSERT OR IGNORE INTO photos
               (id, file_path, file_name, file_size, file_hash,
                width, height, orientation, format,
                created_at, modified_at, folder_path,
                gps_lat, gps_lng, camera_make, camera_model, lens_model,
                focal_length, aperture, shutter_speed, iso, exposure_comp)
               VALUES
               (?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9,
                ?10, ?11, ?12,
                ?13, ?14, ?15, ?16, ?17,
                ?18, ?19, ?20, ?21, ?22)"#,
            params![
                Uuid::new_v4().to_string(),
                p.file_path,
                p.file_name,
                p.file_size,
                p.file_hash,
                p.width,
                p.height,
                p.orientation,
                p.format,
                p.created_at,
                p.modified_at,
                p.folder_path,
                p.gps_lat,
                p.gps_lng,
                p.camera_make,
                p.camera_model,
                p.lens_model,
                p.focal_length,
                p.aperture,
                p.shutter_speed,
                p.iso,
                p.exposure_comp,
            ],
        )?;
        inserted += rows;
    }

    tx.commit()?;
    Ok(inserted)
}

pub fn update_metadata(conn: &Connection, file_path: &str, p: &NewPhoto) -> Result<bool> {
    let rows = conn.execute(
        r#"UPDATE photos SET
            file_size = ?1, file_hash = ?2,
            width = ?3, height = ?4, orientation = ?5,
            modified_at = ?6,
            gps_lat = ?7, gps_lng = ?8,
            camera_make = ?9, camera_model = ?10, lens_model = ?11,
            focal_length = ?12, aperture = ?13, shutter_speed = ?14,
            iso = ?15, exposure_comp = ?16,
            thumbnail_s = NULL, thumbnail_m = NULL, thumbnail_l = NULL,
            is_deleted = 0, deleted_at = NULL
           WHERE file_path = ?17 AND (is_deleted = 0 OR deleted_at IS NULL)"#,
        params![
            p.file_size,
            p.file_hash,
            p.width,
            p.height,
            p.orientation,
            p.modified_at,
            p.gps_lat,
            p.gps_lng,
            p.camera_make,
            p.camera_model,
            p.lens_model,
            p.focal_length,
            p.aperture,
            p.shutter_speed,
            p.iso,
            p.exposure_comp,
            file_path,
        ],
    )?;
    Ok(rows > 0)
}

/// 批量更新 EXIF 元数据（F-06: 供 scan.rs to_update 循环使用）
pub fn update_metadata_batch(conn: &Connection, photos: &[NewPhoto]) -> Result<usize> {
    if photos.is_empty() {
        return Ok(0);
    }
    let tx = conn.unchecked_transaction()?;
    let mut updated = 0usize;
    for p in photos {
        let rows = tx.execute(
            r#"UPDATE photos SET
                file_size = ?1, file_hash = ?2,
                width = ?3, height = ?4, orientation = ?5,
                modified_at = ?6,
                gps_lat = ?7, gps_lng = ?8,
                camera_make = ?9, camera_model = ?10, lens_model = ?11,
                focal_length = ?12, aperture = ?13, shutter_speed = ?14,
                iso = ?15, exposure_comp = ?16,
                thumbnail_s = NULL, thumbnail_m = NULL, thumbnail_l = NULL,
                is_deleted = 0, deleted_at = NULL
               WHERE file_path = ?17 AND (is_deleted = 0 OR deleted_at IS NULL)"#,
            params![
                p.file_size,
                p.file_hash,
                p.width,
                p.height,
                p.orientation,
                p.modified_at,
                p.gps_lat,
                p.gps_lng,
                p.camera_make,
                p.camera_model,
                p.lens_model,
                p.focal_length,
                p.aperture,
                p.shutter_speed,
                p.iso,
                p.exposure_comp,
                p.file_path,
            ],
        )?;
        updated += rows;
    }
    tx.commit()?;
    Ok(updated)
}

/// 读取一批路径已存的内容哈希（hash-on-uncertainty）。
///
/// 扫描器只在 size / mtime 变化时进入更新候选；内容是否真的变化要等
/// 重新哈希后才能确定。这里一次 `IN (...)` 取出旧哈希，供调用方把
/// 「元数据变了但字节相同」的文件降级为只刷新统计列。
pub fn load_file_hashes(conn: &Connection, paths: &[String]) -> Result<HashMap<String, String>> {
    if paths.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders = (1..=paths.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql =
        format!("SELECT file_path, file_hash FROM photos WHERE file_path IN ({placeholders})");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(paths.iter()), |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut map = HashMap::with_capacity(paths.len());
    for row in rows {
        let (path, hash) = row?;
        map.insert(path, hash);
    }
    Ok(map)
}

/// 只刷新文件大小与 mtime，不重新提取 EXIF、不更新哈希。
///
/// 用于「size / mtime 变化但内容哈希相同」的文件：把它们的新 stat 写回，
/// 下一次扫描就不会再次因同一组 stat 进入哈希流程；因为内容没变，
/// 不产生 modified 事件，也不重建缩略图。
pub fn refresh_file_stats(conn: &Connection, stats: &[(String, i64, String)]) -> Result<usize> {
    if stats.is_empty() {
        return Ok(0);
    }
    let tx = conn.unchecked_transaction()?;
    let mut updated = 0usize;
    for (path, size, modified_at) in stats {
        let rows = tx.execute(
            "UPDATE photos SET file_size = ?1, modified_at = ?2, \
                    is_deleted = 0, deleted_at = NULL \
             WHERE file_path = ?3 AND (is_deleted = 0 OR deleted_at IS NULL)",
            params![size, modified_at, path],
        )?;
        updated += rows;
    }
    tx.commit()?;
    Ok(updated)
}

pub fn set_favorite(conn: &Connection, id: &str, fav: bool) -> Result<()> {
    let rows = conn.execute(
        "UPDATE photos SET is_favorite = ?1 WHERE id = ?2",
        params![fav as i32, id],
    )?;
    if rows == 0 {
        return Err(AppError::NotFound(format!("Photo {id} not found")));
    }
    Ok(())
}

pub fn set_favorite_batch(conn: &Connection, ids: &[String], fav: bool) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    for id in ids {
        tx.execute(
            "UPDATE photos SET is_favorite = ?1 WHERE id = ?2",
            params![fav as i32, id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// 按文件夹软删除（移除被监听文件夹时使用）。
///
/// `include_private = false` 时跳过属于私密相册的照片：移除文件夹是常规视图
/// 的操作，没有相册令牌，不能借此把私密照片移进回收站并在保留期后被永久删除。
pub fn soft_delete_folder(
    conn: &Connection,
    folder_path: &str,
    include_private: bool,
) -> Result<usize> {
    let privacy_clause = if include_private {
        ""
    } else {
        "AND NOT EXISTS (\
            SELECT 1 FROM album_photos ap_priv \
            INNER JOIN albums a_priv ON a_priv.id = ap_priv.album_id \
            WHERE ap_priv.photo_id = photos.id \
            AND COALESCE(a_priv.is_private, 0) = 1\
         )"
    };
    let affected = conn.execute(
        &format!(
            "UPDATE photos SET is_deleted = 1, \
                deleted_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
             WHERE folder_path = ?1 AND is_deleted = 0 {privacy_clause}"
        ),
        rusqlite::params![folder_path],
    )?;
    Ok(affected)
}

/// 文件重新出现时复活被 watcher 标记为缺失的照片。
///
/// 只处理 `deleted_at IS NULL` 的行（用户主动删除的照片有 deleted_at，
/// 不能因为文件还在磁盘上就悄悄回到图库）。
pub fn reactivate_missing(conn: &Connection, file_path: &str) -> Result<bool> {
    let affected = conn.execute(
        "UPDATE photos SET is_deleted = 0 \
         WHERE file_path = ?1 AND is_deleted = 1 AND deleted_at IS NULL",
        rusqlite::params![file_path],
    )?;
    Ok(affected > 0)
}

pub fn soft_delete(conn: &Connection, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    for id in ids {
        tx.execute(
            "UPDATE photos SET is_deleted = 1, deleted_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
             WHERE id = ?1 AND is_deleted = 0",
            params![id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn restore(conn: &Connection, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    for id in ids {
        tx.execute(
            "UPDATE photos SET is_deleted = 0, deleted_at = NULL WHERE id = ?1",
            params![id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// 永久删除回收站中的照片记录。
///
/// D-03 / D-04：删除资格写在最终 DELETE 的 WHERE 里，而不是调用方的 if
/// 判断——前端只在回收站触发永久删除，但前端限制不是安全边界。
///
/// 守卫条件：
///   - `is_deleted = 1`：未删除的照片不能被永久删除；
///   - `deleted_at IS NOT NULL`：watcher 标记缺失（文件暂时离线）的行
///     虽然 `is_deleted = 1`，但不是用户主动删除的回收站内容，不能在这里
///     被抹掉——外置盘重新接上后它们还要恢复成正常照片。
///
/// 返回实际删除的 (id, file_path, file_hash)，供调用方只清理确实删除了的行
/// 对应的磁盘文件，避免「数据库没删、原图却删了」的不一致。
pub fn purge(conn: &Connection, ids: &[String]) -> Result<Vec<(String, String, String)>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut noop = |_: &str| -> std::io::Result<()> { Ok(()) };
    Ok(purge_with(conn, ids, &mut noop)?.removed)
}

/// 永久删除一批回收站照片的结果。
#[derive(Debug, Default)]
pub struct PurgeOutcome {
    /// 已经从数据库删除、并且原文件删除成功（或本来就不存在）的行。
    pub removed: Vec<(String, String, String)>,
    /// 原文件删除或数据库操作失败、记录被回滚/保留的行：(photo_id, 原因)。
    pub failures: Vec<(String, String)>,
}

fn purge_rows(
    conn: &Connection,
    ids: &[String],
    retention_days: Option<u32>,
    remove_file: &mut dyn FnMut(&str) -> std::io::Result<()>,
) -> PurgeOutcome {
    let mut outcome = PurgeOutcome::default();
    let modifier = retention_days.map(|days| format!("-{} days", days.max(1)));
    for id in ids {
        let tx = match conn.unchecked_transaction() {
            Ok(tx) => tx,
            Err(e) => {
                outcome
                    .failures
                    .push((id.clone(), format!("database error: {e}")));
                continue;
            }
        };
        // RETURNING 让「校验 + 删除 + 取回文件信息」成为单条原子语句。
        // 自动清理还要在删除时重新核对保留期，防止 SELECT 之后恢复又重新删除
        // 的行被提前永久删除。
        let row = if let Some(modifier) = modifier.as_deref() {
            tx.query_row(
                "DELETE FROM photos \
                 WHERE id = ?1 AND is_deleted = 1 AND deleted_at IS NOT NULL \
                   AND deleted_at < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?2) \
                 RETURNING id, file_path, file_hash",
                params![id, modifier],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
        } else {
            tx.query_row(
                "DELETE FROM photos \
                 WHERE id = ?1 AND is_deleted = 1 AND deleted_at IS NOT NULL \
                 RETURNING id, file_path, file_hash",
                params![id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
        };
        match row {
            Ok(tuple) => match remove_file(&tuple.1) {
                Ok(()) => match tx.commit() {
                    Ok(()) => outcome.removed.push(tuple),
                    Err(e) => outcome
                        .failures
                        .push((tuple.0, format!("database error: {e}"))),
                },
                Err(e) => {
                    let _ = tx.rollback();
                    outcome
                        .failures
                        .push((tuple.0, format!("failed to delete original file: {e}")));
                }
            },
            // 不存在或未进入回收站 → 跳过，不视为错误（批量请求里混入
            // 非法 ID 时，合法部分照常处理）。
            Err(rusqlite::Error::QueryReturnedNoRows) => {
                let _ = tx.commit();
            }
            Err(e) => {
                let _ = tx.rollback();
                outcome
                    .failures
                    .push((id.clone(), format!("database error: {e}")));
            }
        }
    }
    outcome
}

/// 逐行永久删除：在同一事务里删记录并调用 `remove_file` 删原文件。
///
/// 原文件删除失败时回滚这一行，记录仍留在回收站里供用户重试——不会出现
/// 「记录没了、原文件成了没人管的孤儿」的状态。单个 id 的数据库错误记入
/// `failures` 并继续处理其余 id，已成功的行不会因后续失败而丢失清理结果。
pub fn purge_with(
    conn: &Connection,
    ids: &[String],
    remove_file: &mut dyn FnMut(&str) -> std::io::Result<()>,
) -> Result<PurgeOutcome> {
    Ok(purge_rows(conn, ids, None, remove_file))
}

/// 自动清理专用的永久删除：删除语句本身再次核对保留期。
pub fn purge_with_retention(
    conn: &Connection,
    ids: &[String],
    retention_days: u32,
    remove_file: &mut dyn FnMut(&str) -> std::io::Result<()>,
) -> Result<PurgeOutcome> {
    Ok(purge_rows(conn, ids, Some(retention_days), remove_file))
}

/// 回收站里已超过保留期的照片 ID。
pub fn expired_trash_ids(conn: &Connection, retention_days: u32) -> Result<Vec<String>> {
    let modifier = format!("-{} days", retention_days.max(1));
    let mut stmt = conn.prepare(
        "SELECT id FROM photos          WHERE is_deleted = 1            AND deleted_at IS NOT NULL            AND deleted_at < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?1)",
    )?;
    let ids = stmt
        .query_map([&modifier], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ids)
}

pub fn update_thumbnails(
    conn: &Connection,
    id: &str,
    thumb_s: Option<&str>,
    thumb_m: Option<&str>,
    thumb_l: Option<&str>,
) -> Result<()> {
    // 懒更新一次只填一档；COALESCE 避免把另外两档已有路径覆盖成 NULL。
    conn.execute(
        "UPDATE photos SET \
            thumbnail_s = COALESCE(?1, thumbnail_s), \
            thumbnail_m = COALESCE(?2, thumbnail_m), \
            thumbnail_l = COALESCE(?3, thumbnail_l) \
         WHERE id = ?4",
        params![thumb_s, thumb_m, thumb_l, id],
    )?;
    Ok(())
}

/// 删除回收站中超过 `retention_days` 天的照片记录，返回 (id, file_path, file_hash) 供调用方
/// 删除对应的原文件与缩略图文件（本函数只负责 DB 行，不触碰文件系统）。
///
/// BUGFIX: 原实现直接执行 `DELETE ... WHERE deleted_at < ...` 并只返回受影响行数，
/// 调用方拿不到被删照片的 file_path/file_hash，导致磁盘上的原文件和缩略图永远
/// 不会被清理——这也是本函数此前从未被任何调用方触发的原因之一（见 lib.rs 接入）。
///
/// 守卫条件（单条原子 DELETE...RETURNING，无 SELECT 后 DELETE 的间隙）：
///   - `is_deleted = 1`：关闭恢复竞态——用户在 SELECT 后、DELETE 前并发恢复的行
///     （is_deleted 置 0）在写锁下不会被误删；
///   - `deleted_at IS NOT NULL`：watcher 的 mark_missing 标记缺失的照片不参与自动
///     清除（它们不是用户主动删除的回收站内容，原文件可能只是暂时离线）。
pub fn purge_old_trash(
    conn: &Connection,
    retention_days: u32,
) -> Result<Vec<(String, String, String)>> {
    let ids = expired_trash_ids(conn, retention_days)?;
    let mut noop = |_: &str| -> std::io::Result<()> { Ok(()) };
    Ok(purge_with_retention(conn, &ids, retention_days, &mut noop)?.removed)
}

// ─────────────────────────────────────────────────────────
//  读操作
// ─────────────────────────────────────────────────────────

pub fn get_by_id(conn: &Connection, id: &str) -> Result<Option<Photo>> {
    let mut stmt = conn.prepare("SELECT * FROM photos WHERE id = ?1")?;
    match stmt.query_row(params![id], row_to_photo) {
        Ok(p) => Ok(Some(p)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn get_by_path(conn: &Connection, path: &str) -> Result<Option<Photo>> {
    let mut stmt = conn.prepare("SELECT * FROM photos WHERE file_path = ?1")?;
    match stmt.query_row(params![path], row_to_photo) {
        Ok(p) => Ok(Some(p)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn list_folder_index(
    conn: &Connection,
    folder_path: &str,
) -> Result<Vec<(String, String, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT file_path, modified_at, file_size FROM photos \
         WHERE folder_path = ?1 AND is_deleted = 0",
    )?;
    let rows = stmt
        .query_map(params![folder_path], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

/// 把一批文件路径解析成 (id, file_path, is_deleted)。
///
/// P-02：扫描与 watcher 事件带的是路径，前端需要 photo_id 才能做局部
/// 实体更新。一次 `IN (...)` 完成，避免逐条查询占满连接池。
pub fn resolve_paths(
    conn: &Connection,
    paths: &[String],
) -> Result<Vec<crate::commands::photo::PhotoPathRef>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = (1..=paths.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    // 私密相册照片不能被路径解析成 photo_id：事件已经不再携带它们的路径，
    // 这里再挡一层，避免有人拿已知路径探测私密照片是否存在。
    let excl = crate::db::search::private_exclusion(conn);
    let sql = format!(
        "SELECT p.id, p.file_path, p.is_deleted FROM photos p          WHERE p.file_path IN ({placeholders}) AND {excl}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(paths.iter()), |row| {
        Ok(crate::commands::photo::PhotoPathRef {
            id: row.get(0)?,
            file_path: row.get(1)?,
            is_deleted: row.get::<_, i32>(2)? != 0,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// 文件从磁盘消失（watcher 触发）时标记为缺失。
///
/// 与用户主动删除（soft_delete）的关键区别：**不设置 deleted_at**。
/// 回收站 30 天自动清除只处理用户主动删除的行（deleted_at IS NOT NULL），
/// 因此 watcher 标记缺失的照片永远不会被自动清除——它们不是用户主动删除的，
/// 原文件可能只是暂时离线（拔出移动硬盘 / 网络盘暂不可达），30 天后若原图
/// 重新出现在磁盘上，自动清除若把它们当回收站处理会永久删除原图，造成数据丢失。
pub fn mark_missing(conn: &Connection, file_path: &str) -> Result<()> {
    conn.execute(
        "UPDATE photos SET is_deleted = 1, deleted_at = NULL \
         WHERE file_path = ?1 AND is_deleted = 0",
        params![file_path],
    )?;
    Ok(())
}

/// [`mark_missing`] 的批量版本：一次事务标记一批确认已从磁盘消失的文件。
///
/// 守卫条件相同——只动 `is_deleted = 0` 的行、不写 `deleted_at`。一次扫描
/// 里消失的文件可能成千上万，逐条自动提交既慢，也会让一次提交一半的
/// 状态被前端看到。返回实际标记的行数。
pub fn mark_missing_batch(conn: &Connection, file_paths: &[String]) -> Result<usize> {
    if file_paths.is_empty() {
        return Ok(0);
    }
    let tx = conn.unchecked_transaction()?;
    let mut marked = 0usize;
    // SQLite 对一条语句里的参数个数有上限（旧版本 999），分块足够小，各版本都安全。
    for chunk in file_paths.chunks(500) {
        let placeholders = (1..=chunk.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "UPDATE photos SET is_deleted = 1, deleted_at = NULL \
             WHERE is_deleted = 0 AND file_path IN ({placeholders})"
        );
        marked += tx.execute(&sql, rusqlite::params_from_iter(chunk.iter()))?;
    }
    tx.commit()?;
    Ok(marked)
}

// ─────────────────────────────────────────────────────────
//  游标分页查询（F-05：SELECT 改为精确投影）
// ─────────────────────────────────────────────────────────

/// 转义 LIKE 模式中的通配符，避免用户输入的 `%`/`_` 变成通配符。
fn escape_like(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// 图库中是否存在私密相册（走 albums 主键扫描，成本可忽略）。
fn has_private_album(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM albums WHERE COALESCE(is_private, 0) = 1)",
        [],
        |row| row.get::<_, i64>(0),
    )
    .map(|value| value != 0)
    .unwrap_or(true) // 查询失败时按“存在”处理，保守地保留排除条件
}

pub fn query_paged(
    conn: &Connection,
    filter: &PhotoFilter,
    cursor: Option<&str>,
    limit: u32,
) -> Result<PhotoPage> {
    let sort_col = match filter.sort_by.as_deref() {
        Some("file_name") => "file_name",
        Some("file_size") => "file_size",
        Some("imported_at") => "imported_at",
        _ => "created_at",
    };
    // file_name 排序必须大小写不敏感，并且与 V7 复合索引
    // `idx_photos_file_name_nocase_id (file_name COLLATE NOCASE, id)` 的
    // collation 完全一致，否则 SQLite 无法用索引消除排序。
    //
    // ORDER BY、游标比较、索引三者必须使用同一个 collation：只改其中一处会让
    // keyset 分页与排序顺序不一致，翻页时出现重复或漏项。
    let sort_expr = if sort_col == "file_name" {
        "file_name COLLATE NOCASE"
    } else {
        sort_col
    };
    let order = if filter.sort_asc { "ASC" } else { "DESC" };
    let cmp_dir = if filter.sort_asc { ">" } else { "<" };
    let cmp_eq_id = if filter.sort_asc { ">" } else { "<" };

    let mut conds: Vec<String> = Vec::new();
    let mut bind: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

    if filter.is_deleted {
        // D-04：回收站只显示**用户主动删除**的照片（deleted_at 非空）。
        // watcher 因文件暂时离线而 mark_missing 的行同样是 is_deleted = 1，
        // 但它们不是回收站内容：列出来会让用户「清空回收站」时永久删掉
        // 外置盘上暂时不可达的原图，以及它们的相册/标签元数据。
        conds.push("p.is_deleted = 1 AND p.deleted_at IS NOT NULL".into());
    } else {
        conds.push("p.is_deleted = 0".into());
    }

    if filter.favorites_only {
        conds.push("p.is_favorite = 1".into());
    }

    if let Some(ref folder) = filter.folder_path {
        bind.push(Box::new(folder.clone()));
        conds.push(format!("p.folder_path = ?{}", bind.len()));
    }

    if let Some(ref fmt) = filter.format {
        bind.push(Box::new(fmt.clone()));
        conds.push(format!("p.format = ?{}", bind.len()));
    }

    // 文本与 OCR 可以单独使用，也可以组合为 OR（搜索范围 = 全部）。
    let mut text_clause: Option<String> = None;
    if let Some(ref text) = filter.text {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            bind.push(Box::new(format!("%{}%", escape_like(trimmed))));
            text_clause = Some(format!(
                "COALESCE(p.search_text, p.file_name) LIKE ?{} ESCAPE '\\'",
                bind.len()
            ));
        }
    }

    // OCR 图片文字检索：短查询/无 FTS 时自动回退 instr()。
    let mut ocr_clause: Option<String> = None;
    if let Some(ref ocr_text) = filter.ocr_text {
        if let Some((clause, value)) =
            crate::ocr::search::build_condition(conn, ocr_text, bind.len() + 1)
        {
            bind.push(value);
            ocr_clause = Some(clause);
        }
    }

    match (text_clause, ocr_clause) {
        (Some(t), Some(o)) => conds.push(format!("({t} OR {o})")),
        (Some(t), None) => conds.push(t),
        (None, Some(o)) => conds.push(o),
        (None, None) => {}
    }

    if let Some(ref from) = filter.date_from {
        bind.push(Box::new(from.clone()));
        conds.push(format!("p.created_at >= ?{}", bind.len()));
    }

    if let Some(ref to) = filter.date_to {
        bind.push(Box::new(to.clone()));
        conds.push(format!("p.created_at <= ?{}", bind.len()));
    }

    if filter.has_gps == Some(true) {
        conds.push("p.gps_lat IS NOT NULL".into());
    }

    let join_clause = if let Some(ref album_id) = filter.album_id {
        bind.push(Box::new(album_id.clone()));
        format!(
            "INNER JOIN album_photos ap ON p.id = ap.photo_id AND ap.album_id = ?{}",
            bind.len()
        )
    } else {
        String::new()
    };

    // PrivateAlbum 修复：
    // 除非当前查询已通过私密相册授权（filter.include_private = true），
    // 否则排除属于任何私密相册的照片。这不仅覆盖「所有照片」「收藏」
    // 「文件夹」「回收站」等无相册视图，也覆盖公开相册视图 —— 同一张照片
    // 可能同时属于公开相册与私密相册，不能从公开相册侧泄漏。
    //
    // include_private 由 photos_list 在 ensure_album_access 之后按数据库
    // 状态覆盖，前端传入的值不会被信任。
    // 没有私密相册时这条相关子查询恒为真：先用走索引的 EXISTS 判断，
    // 省掉每行一次的关联查询（10 万行 COUNT 实测从 60–90 ms 降到 4 ms）。
    if !filter.include_private && has_private_album(conn) {
        conds.push(
            "NOT EXISTS (\
                SELECT 1 FROM album_photos ap_priv \
                INNER JOIN albums a_priv ON ap_priv.album_id = a_priv.id \
                WHERE ap_priv.photo_id = p.id \
                AND COALESCE(a_priv.is_private, 0) = 1\
            )"
            .into(),
        );
    }

    let where_base = format!("WHERE {}", conds.join(" AND "));

    // ── BugFix：在追加 cursor 参数之前，先记录 where/join 阶段的参数数量 ──
    //
    // 问题根因：原实现先将 cursor 的 2 个参数 push 进全局 bind 向量，
    // 再用完整 bind（含 cursor 参数）执行 count_sql。
    // 但 count_sql 的 SQL 文本中没有 cursor 的 ? 占位符，
    // 导致 SQLite 报：
    //   "Wrong number of parameters passed to query. Got 1, needed 0"
    // → AppError::Database → code:"DB_ERROR" → 前端 toast "数据库操作失败"
    //
    // 触发条件：滚动触底 → loadMore() → photos_list 带 cursor → 必现
    // 首页（cursor=None）不触发，所以导入后首次加载正常，滚动后异常。
    //
    // 修复：记录追加 cursor 参数前的 bind 长度 count_bind_len，
    // count_sql 执行时只传 bind[..count_bind_len]（不含 cursor）。
    let count_bind_len = bind.len();

    let cursor_clause = if let Some(c) = cursor {
        if let Some((val, cid)) = c.split_once("::") {
            bind.push(Box::new(val.to_string()));
            let val_idx = bind.len();
            bind.push(Box::new(cid.to_string()));
            let id_idx = bind.len();
            format!(
                "AND (p.{sort_expr} {cmp_dir} ?{val_idx} \
                 OR (p.{sort_expr} = ?{val_idx} AND p.id {cmp_eq_id} ?{id_idx}))"
            )
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    // ── 总数查询：仅使用 where/join 阶段的参数（不含 cursor）──
    //
    // 只有首页需要精确总数（前端仅读取 pages[0].total）；后续分页沿用
    // 首页的值即可。每翻一页都跑一次 COUNT(*) 在十万级图库上会随滚动
    // 反复全表扫描，因此 cursor 存在时跳过统计，返回 0 表示“见首页”。
    let total: i64 = if cursor.is_some() {
        0
    } else {
        let count_sql = format!("SELECT COUNT(*) FROM photos p {join_clause} {where_base}");
        let mut stmt = conn.prepare(&count_sql)?;
        let mut v = 0i64;
        stmt.query_and_then(
            // 关键修复：只传前 count_bind_len 个参数，排除 cursor 追加的参数
            rusqlite::params_from_iter(bind[..count_bind_len].iter().map(|b| b.as_ref())),
            |row| row.get::<_, i64>(0),
        )?
        .for_each(|r| {
            if let Ok(n) = r {
                v = n;
            }
        });
        v
    };

    // ── F-05：精确列投影（PHOTO_THUMB_SELECT 包含 file_size + imported_at 供游标）──
    let data_sql = format!(
        "SELECT {PHOTO_THUMB_SELECT} FROM photos p \
         {join_clause} \
         {where_base} \
         {cursor_clause} \
         ORDER BY p.{sort_expr} {order}, p.id {order} \
         LIMIT ?{}",
        bind.len() + 1
    );

    bind.push(Box::new(limit as i64 + 1));

    let mut stmt = conn.prepare(&data_sql)?;
    let rows = stmt
        .query_and_then(
            rusqlite::params_from_iter(bind.iter().map(|b| b.as_ref())),
            |row| -> Result<(PhotoThumb, String)> {
                let thumb = row_to_photo_thumb(row).map_err(AppError::from)?;
                // 读取额外游标字段（不进入 PhotoThumb 结构）
                let sort_val = match sort_col {
                    "file_name" => thumb.file_name.clone(),
                    "file_size" => row
                        .get::<_, i64>("file_size")
                        .map_err(AppError::from)?
                        .to_string(),
                    "imported_at" => row
                        .get::<_, String>("imported_at")
                        .map_err(AppError::from)?,
                    _ => thumb.created_at.clone(),
                };
                Ok((thumb, sort_val))
            },
        )?
        .collect::<Result<Vec<_>>>()?;

    let mut items: Vec<PhotoThumb> = rows.iter().map(|(t, _)| t.clone()).collect();
    let sort_vals: Vec<String> = rows.into_iter().map(|(_, s)| s).collect();

    let next_cursor = if items.len() > limit as usize {
        items.pop();
        let last_idx = items.len().saturating_sub(1);
        items
            .get(last_idx)
            .map(|p| format!("{}::{}", sort_vals[last_idx], p.id))
    } else {
        None
    };

    Ok(PhotoPage {
        items,
        next_cursor,
        total,
    })
}

// ─────────────────────────────────────────────────────────
//  更新参数（由 commands/photo.rs 迁移至此）
// ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhotoUpdateParams {
    pub is_favorite: Option<bool>,
    pub rating: Option<i32>,
}

// 向后兼容别名
pub use row_to_photo as row_to_photo_public;
