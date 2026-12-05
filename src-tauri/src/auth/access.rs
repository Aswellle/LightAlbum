//! SEC-H3：私密相册照片的读权限校验。
//!
//! `photos_list` 在私密相册视图上要求 `filter.session_token`，但按 ID 读取的
//! 命令（`photos_get` / `photos_get_batch` / `album_photos_list`）曾经可以
//! 绕过该检查。这里统一判断「照片是否属于私密相册」：不在私密相册中的照片
//! 始终可读；属于一个或多个私密相册时，token 必须对其中至少一个相册有效。

use crate::error::{AppError, Result};
use rusqlite::Connection;
use std::collections::HashMap;

/// 单张照片的私密相册归属校验。
pub fn ensure_photo_access(
    conn: &Connection,
    secret: &[u8],
    photo_id: &str,
    token: Option<&str>,
) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT ap.album_id
         FROM album_photos ap
         INNER JOIN albums a ON a.id = ap.album_id
         WHERE ap.photo_id = ?1 AND COALESCE(a.is_private, 0) = 1",
    )?;
    let albums: Vec<String> = stmt
        .query_map([photo_id], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<_, _>>()?;

    if albums.is_empty() {
        return Ok(());
    }
    let allowed = token
        .map(|value| {
            albums
                .iter()
                .any(|album_id| crate::auth::session::verify_token(secret, value, album_id))
        })
        .unwrap_or(false);

    if allowed {
        Ok(())
    } else {
        Err(AppError::Other("TOKEN_REQUIRED".into()))
    }
}

/// 批量版本：任何一张照片未通过私密归属校验即整体拒绝。
///
/// 批量接口本来就返回同一视图的多张照片，整体拒绝比静默过滤更安全，
/// 避免调用方把「缺了几张」误判为照片被删除。
pub fn ensure_photos_access(
    conn: &Connection,
    secret: &[u8],
    photo_ids: &[String],
    token: Option<&str>,
) -> Result<()> {
    if photo_ids.is_empty() {
        return Ok(());
    }

    let placeholders = (1..=photo_ids.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT ap.photo_id, ap.album_id
         FROM album_photos ap
         INNER JOIN albums a ON a.id = ap.album_id
         WHERE ap.photo_id IN ({placeholders}) AND COALESCE(a.is_private, 0) = 1"
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(photo_ids.iter()), |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;

    let mut private_by_photo: HashMap<String, Vec<String>> = HashMap::new();
    for row in rows {
        let (photo_id, album_id) = row?;
        private_by_photo.entry(photo_id).or_default().push(album_id);
    }

    for albums in private_by_photo.values() {
        let allowed = token
            .map(|value| {
                albums
                    .iter()
                    .any(|album_id| crate::auth::session::verify_token(secret, value, album_id))
            })
            .unwrap_or(false);
        if !allowed {
            return Err(AppError::Other("TOKEN_REQUIRED".into()));
        }
    }

    Ok(())
}

/// 相册是否为私密相册（不存在时按公开处理）。
pub fn is_private_album(conn: &Connection, album_id: &str) -> bool {
    conn.query_row(
        "SELECT COALESCE(is_private, 0) FROM albums WHERE id = ?1",
        [album_id],
        |row| row.get::<_, i64>(0),
    )
    .map(|value| value != 0)
    .unwrap_or(false)
}

/// `album_photos_list` 的相册级校验：私密相册必须携带绑定该相册的 token。
pub fn ensure_album_access(
    conn: &Connection,
    secret: &[u8],
    album_id: &str,
    token: Option<&str>,
) -> Result<()> {
    let is_private = is_private_album(conn, album_id);

    if !is_private {
        return Ok(());
    }

    let allowed = token
        .map(|value| crate::auth::session::verify_token(secret, value, album_id))
        .unwrap_or(false);

    if allowed {
        Ok(())
    } else {
        Err(AppError::Other("TOKEN_REQUIRED".into()))
    }
}
