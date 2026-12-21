// src-tauri/src/commands/tag.rs
//
// 标签相关 Tauri IPC 命令（Phase-B M-12）
//
// 命令清单（对应 DB_API_Design §6 标签接口）：
//   tags_list       — GET  /tags        列出所有标签
//   tags_create     — POST /tags        创建标签
//   tags_delete     — DELETE /tags/:id  删除标签
//   photo_tags_add  — POST /photos/:id/tags  为照片添加标签
//   photo_tags_remove — DELETE /photos/:id/tags/:tag_id  从照片移除标签
//   photo_tags_get  — GET /photos/:id/tags  获取照片的标签列表

use crate::db::tag::Tag;
use crate::error::AppError;
use crate::state::AppState;
use tauri::State;

// ─────────────────────────────────────────────────────────
//  标签 CRUD
// ─────────────────────────────────────────────────────────

/// 列出当前会话可见的标签（按 sort_order ASC, usage_count DESC）。
///
/// 未解锁私密相册时隐藏只被私密照片使用的标签并只统计公开照片；会话令牌
/// 对任一私密相册有效时返回全量。
#[tauri::command]
pub async fn tags_list(
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<Tag>, AppError> {
    let conn = state.conn()?;
    let include_private = match session_token.as_deref() {
        Some(token) => {
            let mut stmt =
                conn.prepare("SELECT id FROM albums WHERE COALESCE(is_private, 0) = 1")?;
            let album_ids: Vec<String> = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<std::result::Result<_, _>>()?;
            album_ids.iter().any(|album_id| {
                crate::auth::session::verify_token(state.hmac_secret.as_slice(), token, album_id)
            })
        }
        None => false,
    };
    crate::db::tag::list_tags_for_session(&conn, include_private)
}

/// 校验 `#RRGGBB` 形式的十六进制颜色。
fn is_valid_hex_color(value: &str) -> bool {
    let Some(hex) = value.strip_prefix('#') else {
        return false;
    };
    hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit())
}

/// 创建标签
/// - name：标签名（大小写不敏感唯一）
/// - color：HEX 色值，如 "#007AFF"
/// 若同名标签已存在，返回 TAG_DUPLICATE 错误
#[tauri::command]
pub async fn tags_create(
    name: String,
    color: String,
    state: State<'_, AppState>,
) -> Result<Tag, AppError> {
    if name.trim().is_empty() {
        return Err(AppError::InvalidArgument("标签名不能为空".into()));
    }
    if name.len() > 50 {
        return Err(AppError::InvalidArgument("标签名最长 50 个字符".into()));
    }
    // 色值直接进入 CSS（标签角标 / 侧边栏圆点）：只接受 #RRGGBB，
    // 否则任意字符串都能被写进样式属性。
    if !is_valid_hex_color(&color) {
        return Err(AppError::InvalidArgument(
            "标签颜色必须是 #RRGGBB 格式".into(),
        ));
    }
    state.tags.create(name.trim(), &color)
}

/// 删除标签（级联删除所有 photo_tags 关联）
#[tauri::command]
pub async fn tags_delete(id: String, state: State<'_, AppState>) -> Result<(), AppError> {
    state.tags.delete(&id)
}

// ─────────────────────────────────────────────────────────
//  照片-标签关联
// ─────────────────────────────────────────────────────────

/// 获取照片的所有标签
#[tauri::command]
pub async fn photo_tags_get(
    photo_id: String,
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<Tag>, AppError> {
    // SEC-H3: 标签属于照片元数据，私密相册照片必须先授权。
    // 授权与读取复用同一个连接，避免网格滚动时每个格子多取一次连接。
    let conn = state.conn()?;
    crate::auth::access::ensure_photo_access(
        &conn,
        state.hmac_secret.as_slice(),
        &photo_id,
        session_token.as_deref(),
    )?;
    crate::db::tag::get_photo_tags(&conn, &photo_id)
}

/// 为照片添加标签（幂等，已存在的关联自动跳过）
#[tauri::command]
pub async fn photo_tags_add(
    photo_id: String,
    tag_ids: Vec<String>,
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    if tag_ids.is_empty() {
        return Ok(());
    }
    if tag_ids.len() > 50 {
        return Err(AppError::InvalidArgument("单次最多添加 50 个标签".into()));
    }
    // SEC-H3: 修改私密相册照片的标签需要相册会话令牌。
    let conn = state.conn()?;
    crate::auth::access::ensure_photo_access(
        &conn,
        state.hmac_secret.as_slice(),
        &photo_id,
        session_token.as_deref(),
    )?;
    crate::db::tag::add_photo_tags(&conn, &photo_id, &tag_ids)
}

/// 从照片移除标签
#[tauri::command]
pub async fn photo_tags_remove(
    photo_id: String,
    tag_ids: Vec<String>,
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    if tag_ids.is_empty() {
        return Ok(());
    }
    // SEC-H3: 修改私密相册照片的标签需要相册会话令牌。
    let conn = state.conn()?;
    crate::auth::access::ensure_photo_access(
        &conn,
        state.hmac_secret.as_slice(),
        &photo_id,
        session_token.as_deref(),
    )?;
    crate::db::tag::remove_photo_tags(&conn, &photo_id, &tag_ids)
}

#[cfg(test)]
mod tests {
    use super::is_valid_hex_color;

    #[test]
    fn accepts_six_digit_hex_colors() {
        assert!(is_valid_hex_color("#007AFF"));
        assert!(is_valid_hex_color("#ffffff"));
    }

    #[test]
    fn rejects_malformed_colors() {
        assert!(!is_valid_hex_color("007AFF"));
        assert!(!is_valid_hex_color("#07AFF"));
        assert!(!is_valid_hex_color("#GGGGGG"));
        assert!(!is_valid_hex_color("#007AFFFF"));
        assert!(!is_valid_hex_color("red"));
    }
}
