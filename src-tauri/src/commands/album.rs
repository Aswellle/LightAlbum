// src-tauri/src/commands/album.rs
//
// 相册相关 Tauri IPC 命令（v2 — 私密相册）
//
// v2 新增命令：
//   album_create_private(name, password)       — 创建私密相册（前端传明文密码，后端 bcrypt）
//   album_set_private(id, is_private, password) — 设置/取消相册私密状态
//   album_verify_password(id, password)         — 验证私密相册密码（通过则返回 true）
//   albums_list_all()                           — 返回含私密相册的完整列表（管理用）
//
// Phase-A（撤销完整性）：
//   album_photos_add — 添加照片到相册后写入 undo_log("album_photos_add", ...)
//   支持 Ctrl+Z 从相册移除刚添加的照片
//   payload 格式：{ "album_id": "...", "photo_ids": ["id1", ...] }

use crate::db::album::{
    find_best_portrait, get_cover_photo_id, Album, AlbumSummary, UpdateAlbumParams,
};
use crate::db::photo::PhotoPage;
use crate::error::AppError;
use crate::state::AppState;
use tauri::State;

/// bcrypt work factor — 12 与 ADR-004 修订版一致（现代桌面 CPU 上约 300ms）。
/// 不得低于 10，OWASP 建议桌面应用使用 10-12。
const BCRYPT_COST: u32 = 12;
/// SEC-C1: 开始指数退避的失败次数阈值（3 次后开始锁定）
const BACKOFF_THRESHOLD: u32 = 3;
/// SEC-C1: 最长锁定时间（5 分钟）
const MAX_LOCKOUT_SECS: u64 = 300;

// ─────────────────────────────────────────────────────────
//  查询
// ─────────────────────────────────────────────────────────

/// List non-private albums as summaries for the sidebar. Private albums are excluded
/// entirely to avoid leaking their existence to unauthenticated viewers.
#[tauri::command]
pub async fn albums_list(state: State<'_, AppState>) -> Result<Vec<AlbumSummary>, AppError> {
    // 侧边栏：排除私密相册，避免泄漏存在
    let mut summaries = state.albums.list_summaries()?;
    // S-01：封面缩略图改为资源能力 URL（不再暴露磁盘路径）。
    for s in summaries.iter_mut() {
        s.cover_thumbnail = cover_asset_url(&state, s.cover_photo_id.as_deref());
        if s.cover_thumbnail.is_none() {
            s.cover_photo_id = None;
        }
    }
    Ok(summaries)
}

/// 列出所有相册含私密（管理/私密相册入口用）
#[tauri::command]
pub async fn albums_list_all(state: State<'_, AppState>) -> Result<Vec<AlbumSummary>, AppError> {
    let mut summaries = state.albums.list_all_summaries()?;
    // SEC-C2: 私密相册的封面缩略图与照片数量在验证前不应暴露，
    // 与 albums_get 的脱敏行为保持一致。
    for s in summaries.iter_mut() {
        if s.is_private {
            s.cover_thumbnail = None;
            s.cover_photo_id = None;
            s.photo_count = 0;
        } else {
            s.cover_thumbnail = cover_asset_url(&state, s.cover_photo_id.as_deref());
            if s.cover_thumbnail.is_none() {
                // 公开相册不能泄漏私密照片的 ID（旧数据或回退封面可能指向它）。
                s.cover_photo_id = None;
            }
        }
    }
    Ok(summaries)
}

/// 为相册封面签发缩略图能力 URL。
///
/// 封面永远来自公开相册（私密相册的封面在锁定状态下已被清空），因此不需要
/// 绑定会话令牌；若某张照片同时属于私密相册，`private_album_of` 会返回相册
/// ID，但这里没有会话可绑定，故直接返回 `None`——宁可显示占位图，也不签发
/// 一个未绑定会话的私密能力。
fn cover_asset_url(state: &AppState, photo_id: Option<&str>) -> Option<String> {
    let photo_id = photo_id?;
    let conn = state.conn().ok()?;
    if crate::photo_asset::private_album_of(&conn, photo_id).is_some() {
        return None;
    }
    Some(crate::photo_asset::issue_url(
        state,
        photo_id,
        crate::photo_asset::AssetKind::ThumbM,
        None,
        None,
    ))
}

/// 给已授权的相册记录签发封面能力 URL；公开相册的封面若指向私密照片则清空。
fn attach_cover_thumbnail(
    state: &AppState,
    album: &mut Album,
    session_token: Option<&str>,
) -> Result<(), AppError> {
    let Some(ref cover_id) = album.cover_photo_id else {
        album.cover_thumbnail = None;
        return Ok(());
    };
    let private_album = if album.is_private {
        Some(album.id.clone())
    } else {
        let conn = state.conn()?;
        let bound = crate::photo_asset::private_album_for_session(
            &conn,
            state.hmac_secret.as_slice(),
            cover_id,
            session_token,
        );
        if bound.is_none() && crate::photo_asset::private_album_of(&conn, cover_id).is_some() {
            album.cover_photo_id = None;
            album.cover_thumbnail = None;
            return Ok(());
        }
        bound
    };
    album.cover_thumbnail = Some(crate::photo_asset::issue_url(
        state,
        cover_id,
        crate::photo_asset::AssetKind::ThumbM,
        private_album,
        session_token.map(str::to_string),
    ));
    Ok(())
}

/// Fetch a single album's full record by ID. Returns `ALBUM_NOT_FOUND` if absent.
#[tauri::command]
pub async fn albums_get(
    id: String,
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<Album, AppError> {
    let mut album = state
        .albums
        .get_by_id(&id)?
        .ok_or_else(|| AppError::NotFound(format!("Album {id} not found")))?;

    // SEC-H3: 锁定状态下只返回路由所需字段，隐藏封面、描述与照片数量。
    if album.is_private {
        let authorized = session_token
            .as_deref()
            .map(|token| {
                crate::auth::session::verify_token(state.hmac_secret.as_slice(), token, &album.id)
            })
            .unwrap_or(false);
        if !authorized {
            album.description = None;
            album.cover_photo_id = None;
            album.cover_thumbnail = None;
            album.photo_count = 0;
            return Ok(album);
        }
    }

    // S-01：封面缩略图改为资源能力 URL；私密相册封面绑定当前会话。
    attach_cover_thumbnail(&state, &mut album, session_token.as_deref())?;

    Ok(album)
}

// ─────────────────────────────────────────────────────────
//  写操作
// ─────────────────────────────────────────────────────────

/// Create a public album. `name` must be 1–100 characters; `description` at most 500.
/// Returns `INVALID_PARAMS` on length violations.
#[tauri::command]
pub async fn albums_create(
    name: String,
    description: Option<String>,
    state: State<'_, AppState>,
) -> Result<Album, AppError> {
    // SEC-M3: 防止超长输入占用 DB 空间或导致 UI 渲染问题
    if name.is_empty() || name.len() > 100 {
        return Err(AppError::InvalidArgument(
            "Album name must be 1–100 characters".into(), // LOC: album.create.name_length
        ));
    }
    if let Some(ref d) = description {
        if d.len() > 500 {
            return Err(AppError::InvalidArgument(
                "Description must be at most 500 characters".into(), // LOC: album.create.desc_length
            ));
        }
    }
    let album = state.albums.create(&name, description.as_deref())?;
    state.stats_cache.invalidate();
    Ok(album)
}

/// 创建私密相册（密码在 Rust 侧 bcrypt hash，前端只传明文）
#[tauri::command]
pub async fn album_create_private(
    name: String,
    password: String,
    state: State<'_, AppState>,
) -> Result<Album, AppError> {
    // 与 albums_create 一致：私密相册同样受名称长度约束。
    if name.trim().is_empty() || name.len() > 100 {
        return Err(AppError::InvalidArgument(
            "Album name must be 1–100 characters".into(),
        ));
    }
    // SEC-H2: 弃用仅6位数字PIN，改为至少8位字母数字混合
    if password.len() < 8 || !password.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(AppError::InvalidArgument(
            "密码至少需要8位字母或数字".into(), // LOC: album.password.requirement
        ));
    }
    // PERF-M3: bcrypt 是 CPU 密集型操作，在独立线程运行以避免阻塞 Tokio 事件循环
    let hash = tokio::task::spawn_blocking(move || bcrypt::hash(&password, BCRYPT_COST))
        .await
        .map_err(|e| AppError::Other(format!("Task join error: {e}")))?
        .map_err(|e| AppError::Other(format!("Password hash failed: {e}")))?;
    let album = state.albums.create_private(&name, &hash)?;
    state.stats_cache.invalidate();
    Ok(album)
}

/// 设置或取消相册的私密状态
/// password: Some("123456") = 设置密码, None = 取消私密（清除密码）
#[tauri::command]
pub async fn album_set_private(
    id: String,
    is_private: bool,
    password: Option<String>,
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<Album, AppError> {
    // SEC-H3: 已加密的相册在修改私密状态或重置密码前必须先解锁，
    // 否则任何拿到相册 ID 的调用方都能清空/覆盖密码。
    {
        let conn = state.conn()?;
        if crate::auth::access::is_private_album(&conn, &id) {
            crate::auth::access::ensure_album_access(
                &conn,
                state.hmac_secret.as_slice(),
                &id,
                session_token.as_deref(),
            )?;
        }
    }

    let password_hash = if is_private {
        match password {
            Some(pw) => {
                // SEC-H2: 8+ 位字母数字混合密码
                if pw.len() < 8 || !pw.chars().all(|c| c.is_ascii_alphanumeric()) {
                    return Err(AppError::InvalidArgument(
                        "密码至少需要8位字母或数字".into(), // LOC: album.password.requirement
                    ));
                }
                // PERF-M3: bcrypt 在独立线程运行
                let hash = tokio::task::spawn_blocking(move || bcrypt::hash(&pw, BCRYPT_COST))
                    .await
                    .map_err(|e| AppError::Other(format!("Task join error: {e}")))?
                    .map_err(|e| AppError::Other(format!("Hash failed: {e}")))?;
                Some(hash)
            }
            None => return Err(AppError::InvalidArgument("设置私密相册需要提供密码".into())),
        }
    } else {
        None // 取消私密时清除密码
    };
    let mut album = state
        .albums
        .set_private(&id, is_private, password_hash.as_deref())?;
    state.stats_cache.invalidate();
    if album.is_private {
        album.cover_photo_id = None;
        album.cover_thumbnail = None;
    } else {
        attach_cover_thumbnail(&state, &mut album, None)?;
    }

    // 对隐私状态或密码的修改作废该相册已签发的全部能力 URL 与会话令牌。
    state.photo_assets.revoke_album(&id);
    crate::auth::session::revoke_album(&id);

    // OCR 隐私边界：照片转入私密后，无论 OCR 当前是否开启都要清掉已有文字索引
    // （OCR 可能在关闭期间被关掉，但数据库里的旧行还在）；转回公开后若 OCR
    // 已启用则重新入队。
    if let Ok(conn) = state.conn() {
        if is_private {
            if let Err(e) = crate::ocr::queue::prune_private(&conn) {
                tracing::warn!("Failed to prune private OCR rows: {e}");
            }
        } else if state.ocr.is_enabled() {
            let mut stmt = conn.prepare("SELECT photo_id FROM album_photos WHERE album_id = ?1")?;
            let ids: Vec<String> = stmt
                .query_map(rusqlite::params![id], |row| row.get(0))?
                .filter_map(|r| r.ok())
                .collect();
            let _ = crate::ocr::queue::enqueue_photo_ids(&conn, &ids);
        }
    }
    Ok(album)
}

/// 验证私密相册密码，成功返回 HMAC 会话 token，失败返回 null。
///
/// SEC-C1: 内置暴力破解保护 — 连续失败 3 次后开始指数退避锁定（最长 5 分钟）
/// SEC-H3: 返回的 token 是 HMAC-SHA256 签名、相册绑定、有效期 1 小时的会话凭证。
///         前端必须将 token 附在后续 photos_list 调用的 session_token 字段中。
///
/// 锁定状态持久化在 `private_album_lockout` 表（v7），重启不清零；整个
/// 「读状态 → bcrypt → 写状态」过程持有按相册的互斥锁，并发请求无法
/// 同时通过前置检查。
#[tauri::command]
pub async fn album_verify_password(
    id: String,
    password: String,
    state: State<'_, AppState>,
) -> Result<Option<String>, AppError> {
    // 先确认相册存在再进入按相册的锁表：verify_locks 的条目不会回收，
    // 任意伪造的 album_id 不能让它无限增长。
    if state.albums.get_password_hash(&id)?.is_none() {
        return Ok(None);
    }
    // 按相册串行化：bcrypt 校验耗时约 300ms，期间必须独占该相册的验证状态。
    let album_lock = state.verify_lock(&id).await;

    // SEC-C1: 锁定窗口内直接拒绝，不进入 bcrypt。
    {
        let conn = state.conn()?;
        let lockout = crate::auth::lockout::read(&conn, &id)?;
        if crate::auth::lockout::is_locked(lockout, crate::auth::lockout::unix_now()) {
            return Err(AppError::Other("TOO_MANY_ATTEMPTS".into())); // LOC: album.verify.too_many_attempts
        }
    }

    let hash = match state.albums.get_password_hash(&id)? {
        None => return Ok(None), // 相册不存在或无密码
        Some(hash) => hash,
    };

    // PERF-M3: bcrypt::verify 是 CPU 密集型操作，在独立线程运行
    let ok = tokio::task::spawn_blocking(move || bcrypt::verify(&password, &hash))
        .await
        .map_err(|e| AppError::Other(format!("Task join error: {e}")))?
        .map_err(|e| AppError::Other(format!("Verify failed: {e}")))?;

    let conn = state.conn()?;
    if ok {
        // 成功后清除该相册的失败记录（其它相册不受影响）
        crate::auth::lockout::clear(&conn, &id)?;
        drop(album_lock);
        // SEC-H3: issue a time-limited HMAC session token bound to this album
        let token = crate::auth::session::generate_token(&state.hmac_secret, &id);
        Ok(Some(token))
    } else {
        crate::auth::lockout::record_failure(&conn, &id, BACKOFF_THRESHOLD, MAX_LOCKOUT_SECS)?;
        Ok(None)
    }
}

/// Validate a previously issued HMAC session token for a private album.
///
/// Returns `true` if the token is valid, album-bound, and not yet expired.
/// Useful for the frontend to check whether a stored token can still be used
/// without prompting the user for the PIN again.
#[tauri::command]
pub async fn album_check_token(
    id: String,
    token: String,
    state: State<'_, AppState>,
) -> Result<bool, AppError> {
    Ok(crate::auth::session::verify_token(
        &state.hmac_secret,
        &token,
        &id,
    ))
}

/// Patch album metadata. All fields are optional; only supplied fields are changed.
/// `cover_photo_id: Some(None)` clears the cover; `Some(Some(id))` sets a new one.
#[tauri::command]
pub async fn albums_update(
    id: String,
    name: Option<String>,
    description: Option<String>,
    cover_photo_id: Option<Option<String>>,
    sort_order: Option<i32>,
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<Album, AppError> {
    // 与 albums_create 保持同样的输入约束，避免更新绕过创建时的校验。
    if let Some(ref value) = name {
        if value.trim().is_empty() || value.len() > 100 {
            return Err(AppError::InvalidArgument(
                "Album name must be 1–100 characters".into(),
            ));
        }
    }
    if let Some(ref value) = description {
        if value.len() > 500 {
            return Err(AppError::InvalidArgument(
                "Description must be at most 500 characters".into(),
            ));
        }
    }

    // SEC-H3: 私密相册的元数据修改需要先解锁。
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_album_access(
            &conn,
            state.hmac_secret.as_slice(),
            &id,
            session_token.as_deref(),
        )?;

        // 封面只能取自本相册；公开相册还不能用私密照片作封面，
        // 否则封面缩略图会绕过相册密码被直接读取。
        if let Some(Some(ref cover_id)) = cover_photo_id {
            let is_member: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM album_photos WHERE album_id = ?1 AND photo_id = ?2)",
                    rusqlite::params![id, cover_id],
                    |row| row.get(0),
                )
                .unwrap_or(false);
            if !is_member {
                return Err(AppError::InvalidArgument("封面照片必须属于该相册".into()));
            }
            if !crate::auth::access::is_private_album(&conn, &id)
                && crate::auth::access::photo_in_private_album(&conn, cover_id)
            {
                return Err(AppError::InvalidArgument(
                    "公开相册不能使用私密相册中的照片作为封面".into(),
                ));
            }
        }
    }
    let params_in = UpdateAlbumParams {
        name,
        description,
        cover_photo_id,
        sort_order,
    };
    let mut album = state.albums.update(&id, &params_in)?;
    attach_cover_thumbnail(&state, &mut album, session_token.as_deref())?;
    Ok(album)
}

/// Delete an album and all its photo associations. The photos themselves are not deleted.
#[tauri::command]
pub async fn albums_delete(
    id: String,
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    // SEC-H3: 删除私密相册需要先解锁，避免绕过密码移除整个相册。
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_album_access(
            &conn,
            state.hmac_secret.as_slice(),
            &id,
            session_token.as_deref(),
        )?;
    }
    {
        let conn = state.conn()?;
        state.albums.delete(&id)?;
        // 删除私密相册后清理它的失败/锁定记录，避免残留行。
        let _ = crate::auth::lockout::clear(&conn, &id);
    }
    state.stats_cache.invalidate();
    // 删除私密相册后作废已签发的资源能力与会话令牌。
    state.photo_assets.revoke_album(&id);
    crate::auth::session::revoke_album(&id);
    Ok(())
}

/// 前端离开/锁定私密相册时调用：立即作废该相册已签发的 la-photo 能力 URL。
///
/// 恢复（revoke）是安全兜底动作，不需要鉴权；即使被拒绝也不会泄露任何数据。
#[tauri::command]
pub async fn album_lock_session(
    album_id: String,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    // 只对真实存在的相册登记撤销时间，避免任意 id 让进程内的撤销表无限增长。
    let exists = state.albums.get_by_id(&album_id)?.is_some();
    if exists {
        state.photo_assets.revoke_album(&album_id);
        crate::auth::session::revoke_album(&album_id);
    }
    Ok(())
}

/// List photos belonging to an album, paginated by cursor. `limit` defaults to 100, max 500.
#[tauri::command]
pub async fn album_photos_list(
    album_id: String,
    cursor: Option<String>,
    limit: Option<u32>,
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<PhotoPage, AppError> {
    let limit = limit.unwrap_or(100).min(500);
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_album_access(
            &conn,
            state.hmac_secret.as_slice(),
            &album_id,
            session_token.as_deref(),
        )?;
    }
    state
        .albums
        .list_photos(&album_id, cursor.as_deref(), limit)
}

/// 向相册添加照片
///
/// Phase-A：添加成功后写入 undo_log，支持 Ctrl+Z 撤销添加操作。
/// payload 格式：{ "album_id": "...", "photo_ids": ["id1", ...] }
#[tauri::command]
pub async fn album_photos_add(
    album_id: String,
    photo_ids: Vec<String>,
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    if photo_ids.is_empty() {
        return Ok(());
    }
    // SEC-H3: 向私密相册添加照片需要先解锁。
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_album_access(
            &conn,
            state.hmac_secret.as_slice(),
            &album_id,
            session_token.as_deref(),
        )?;
        // 同时校验照片本身：不能把另一个未解锁私密相册里的照片
        // 借道当前相册（公开或已解锁）带出来。
        crate::auth::access::ensure_photos_access(
            &conn,
            state.hmac_secret.as_slice(),
            &photo_ids,
            session_token.as_deref(),
        )?;
    }
    state.albums.add_photos(&album_id, &photo_ids)?;
    state.stats_cache.invalidate();

    // 自动设置相册封面（若相册尚无封面）：
    //   优先选用人像方向照片，次选用批次中第一张照片
    //   需要 a connection for the utility functions
    let conn = state.conn()?;
    if get_cover_photo_id(&conn, &album_id)?.is_none() {
        let album_is_private = crate::auth::access::is_private_album(&conn, &album_id);
        if let Some(cover_id) = find_best_portrait(&conn, &photo_ids, album_is_private)? {
            let params = UpdateAlbumParams {
                name: None,
                description: None,
                cover_photo_id: Some(Some(cover_id)),
                sort_order: None,
            };
            state.albums.update(&album_id, &params)?;
        }
    }

    // Phase-A：写 undo_log（添加成功后再记录，避免操作失败仍写入 log）
    let payload = serde_json::json!({
        "album_id":  album_id,
        "photo_ids": photo_ids,
    })
    .to_string();
    let _ = state.undo.record("album_photos_add", &payload);

    // 加入私密相册后，无论 OCR 当前是否开启都要清理不再公开可见的 OCR 数据。
    if crate::auth::access::is_private_album(&conn, &album_id) {
        if let Err(e) = crate::ocr::queue::prune_private(&conn) {
            tracing::warn!("Failed to prune private OCR rows: {e}");
        }
    }

    Ok(())
}

/// Remove photos from an album without deleting the photos themselves.
#[tauri::command]
pub async fn album_photos_remove(
    album_id: String,
    photo_ids: Vec<String>,
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    // SEC-H3: 从私密相册移出照片需要先解锁。
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_album_access(
            &conn,
            state.hmac_secret.as_slice(),
            &album_id,
            session_token.as_deref(),
        )?;
    }
    state.albums.remove_photos(&album_id, &photo_ids)?;
    state.stats_cache.invalidate();

    // 移出私密相册后照片可能重新公开：重新入队（内容未变时为空操作）。
    if state.ocr.is_enabled() {
        if let Ok(conn) = state.conn() {
            let _ = crate::ocr::queue::enqueue_photo_ids(&conn, &photo_ids);
        }
    }
    Ok(())
}

/// Persist a new display order for photos in an album. `ordered_photo_ids` must contain
/// every photo currently in the album; IDs not in the list are left at their current position.
#[tauri::command]
pub async fn album_photos_reorder(
    album_id: String,
    ordered_photo_ids: Vec<String>,
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    // SEC-H3: 重排私密相册内的照片需要先解锁。
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_album_access(
            &conn,
            state.hmac_secret.as_slice(),
            &album_id,
            session_token.as_deref(),
        )?;
    }
    state.albums.reorder_photos(&album_id, &ordered_photo_ids)
}
