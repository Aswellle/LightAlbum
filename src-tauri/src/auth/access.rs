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
    // SQLite 的参数上限在旧版本只有 999；按块查询，任意长度的批量请求都不会
    // 因为 IN (...) 参数过多而整体失败。
    for chunk in photo_ids.chunks(500) {
        let placeholders = (1..=chunk.len())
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
        let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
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
    }

    Ok(())
}

/// 撤销操作同样可能触碰私密相册数据，必须按 action 校验受影响对象。
///
/// 撤销日志没有记录会话令牌，因此调用方必须显式传入当前会话的 token；
/// 校验失败时调用方应保留日志条目（而不是先消费再报错）。
pub fn ensure_undo_access(
    conn: &Connection,
    secret: &[u8],
    action: &str,
    payload: &str,
    token: Option<&str>,
) -> Result<()> {
    let value: serde_json::Value = match serde_json::from_str(payload) {
        Ok(v) => v,
        // 解析失败交给 apply_undo 报错；这里不把畸形 payload 当成越权。
        Err(_) => return Ok(()),
    };

    let ids_from = |key: &str| -> Vec<String> {
        value[key]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };

    match action {
        "photo_delete" | "favorite_batch" => {
            ensure_photos_access(conn, secret, &ids_from("ids"), token)
        }
        "favorite_set" => {
            let id = value["id"].as_str().unwrap_or_default();
            ensure_photo_access(conn, secret, id, token)
        }
        "album_photos_add" => {
            let album_id = value["album_id"].as_str().unwrap_or_default();
            ensure_album_access(conn, secret, album_id, token)?;
            ensure_photos_access(conn, secret, &ids_from("photo_ids"), token)
        }
        _ => Ok(()),
    }
}

/// 照片是否属于任意一个私密相册。
pub fn photo_in_private_album(conn: &Connection, photo_id: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS (\
            SELECT 1 FROM album_photos ap \
            INNER JOIN albums a ON a.id = ap.album_id \
            WHERE ap.photo_id = ?1 AND COALESCE(a.is_private, 0) = 1\
         )",
        [photo_id],
        |row| row.get::<_, i64>(0),
    )
    .map(|value| value != 0)
    .unwrap_or(false)
}

/// 文件路径对应的照片是否属于任意一个私密相册。
///
/// 查询失败时按「是私密」处理：宁可让事件只触发一次通用刷新，也不把私密
/// 照片的路径/文件名写进给渲染进程的事件。
pub fn photo_path_in_private_album(conn: &Connection, file_path: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS (\
            SELECT 1 FROM photos p \
            INNER JOIN album_photos ap ON ap.photo_id = p.id \
            INNER JOIN albums a ON a.id = ap.album_id \
            WHERE p.file_path = ?1 AND COALESCE(a.is_private, 0) = 1\
         )",
        [file_path],
        |row| row.get::<_, i64>(0),
    )
    .map(|value| value != 0)
    .unwrap_or(true)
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

/// 会话令牌是否能解锁任意一个私密相册。
///
/// 用于不需要指定单个相册的会话级查询（例如标签列表）：任一私密相册令牌有效
/// 即视为已解锁私密内容。
pub fn token_unlocks_any_private_album(
    conn: &Connection,
    secret: &[u8],
    token: &str,
) -> Result<bool> {
    let mut stmt = conn.prepare("SELECT id FROM albums WHERE COALESCE(is_private, 0) = 1")?;
    let album_ids: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(album_ids
        .iter()
        .any(|album_id| crate::auth::session::verify_token(secret, token, album_id)))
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
