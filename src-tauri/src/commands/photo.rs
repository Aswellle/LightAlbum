// src-tauri/src/commands/photo.rs
//
// 照片相关 Tauri IPC 命令（v2 — 新增 photos_purge_data）
//
// v2 新增：
//   photos_purge_data — 仅从程序数据库中清除（不删磁盘原文件）
//   对应「回收站彻底清除」功能中的「仅清除记录」选项
//
// Phase-A（撤销完整性）：
//   photos_delete    — 软删除前调用 record_undo("photo_delete", ...)
//   photos_favorite  — 切换收藏前先读取旧值，再调用 record_undo("favorite_set", ...)
//
// Phase-D（批量操作完整化）：
//   photos_favorite_batch — 批量切换收藏状态
//     问题：BatchActionBar 原通过 Promise.all(ids.map(id => setFavorite(id, value)))
//           并发调用单次命令，会写 N 条 undo_log，但 undo_last 每次只弹出最后一条，
//           导致无法一次性撤销整批收藏操作。
//     修复：新增批量命令，先查询所有照片的旧值，原子写一条 "favorite_batch" undo_log，
//           再调用 set_favorite_batch 批量更新，保证一次 Ctrl+Z 可回滚整批操作。
//     payload 格式：{ "ids": [...], "old_values": { "id1": false, "id2": true, ... }, "new_value": true }

use crate::db::photo::{Photo, PhotoPage, PhotoUpdateParams};
use crate::db::search::{LibraryStats, SearchQuery, SearchSuggestions};
use crate::error::AppError;
use crate::query::filter::PhotoFilter;
use crate::state::AppState;
use tauri::{AppHandle, Emitter, State};

/// 单条批量命令允许的最大照片数。前端会按这个上限分块，后端仍需兜底。
const MAX_BATCH_IDS: usize = 1000;

fn ensure_batch_limit(len: usize) -> Result<(), AppError> {
    if len > MAX_BATCH_IDS {
        return Err(AppError::InvalidArgument(
            "Exceeded limit of 1000 items".into(),
        ));
    }
    Ok(())
}

/// 照片数据发生写入后推进图库 revision，并通知前端。
///
/// 事件不带具体变化（前端已做乐观更新/局部刷新）；它的作用是让
/// `librarySync` 的 revision 与后端保持一致，后续事件可以检测缺口。
fn notify_library_changed(app: &AppHandle, state: &AppState) {
    let revision = state.bump_revision();
    let _ = app.emit(
        "library:changed",
        serde_json::json!({
            "added":    [],
            "modified": [],
            "removed":  [],
            "revision": revision,
        }),
    );
}

/// 单张照片字段变化：前端据此直接 patch 实体，而不是整表失效。
fn notify_photo_updated(
    app: &AppHandle,
    photo_id: &str,
    fields: &[&str],
    patch: serde_json::Value,
) {
    let _ = app.emit(
        "photo:updated",
        serde_json::json!({
            "photoId": photo_id,
            "fields":  fields,
            "patch":   patch,
        }),
    );
}

// ─────────────────────────────────────────────────────────
//  查询
// ─────────────────────────────────────────────────────────

/// Return a page of photos matching `filter`, ordered by `sort_by`/`sort_asc` from settings.
///
/// `cursor` is the opaque pagination token from the previous `PhotoPage.next_cursor`.
/// `limit` defaults to 100, capped at 500.
///
/// SEC-H3: if `filter.album_id` refers to a private album, `filter.session_token` must
/// contain a valid HMAC token issued by `album_verify_password`. Missing or expired tokens
/// return `TOKEN_REQUIRED`.
#[tauri::command]
pub async fn photos_list(
    mut filter: PhotoFilter,
    cursor: Option<String>,
    limit: Option<u32>,
    state: State<'_, AppState>,
) -> Result<PhotoPage, AppError> {
    let limit = limit.unwrap_or(100).min(500);

    // SEC-H3: enforce token for private albums. The `include_private` flag is
    // derived from the database after authorization, never from the caller.
    filter.include_private = false;
    if let Some(ref album_id) = filter.album_id {
        let conn = state.conn()?;
        crate::auth::access::ensure_album_access(
            &conn,
            state.hmac_secret.as_slice(),
            album_id,
            filter.session_token.as_deref(),
        )?;
        filter.include_private = crate::auth::access::is_private_album(&conn, album_id);
    }

    state.photos.list(&filter, cursor.as_deref(), limit)
}

/// Fetch a single photo's full record by ID. Returns `PHOTO_NOT_FOUND` if absent.
///
/// SEC-H3: private-album photos require a valid album-scoped `session_token`.
#[tauri::command]
pub async fn photos_get(
    id: String,
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<Photo, AppError> {
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_photo_access(
            &conn,
            state.hmac_secret.as_slice(),
            &id,
            session_token.as_deref(),
        )?;
    }
    state
        .photos
        .get(&id)?
        .ok_or_else(|| AppError::NotFound(format!("Photo {id} not found")))
}

/// Fetch up to 100 photos by ID in a single DB round-trip. Returns `INVALID_PARAMS` if
/// the batch exceeds 100 entries. Missing IDs are silently omitted from the result.
///
/// SEC-H3: if any requested photo belongs to a private album, the token must
/// authorize that album; the whole batch is rejected otherwise.
#[tauri::command]
pub async fn photos_get_batch(
    ids: Vec<String>,
    session_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<Photo>, AppError> {
    if ids.len() > 100 {
        return Err(AppError::InvalidArgument(
            "Batch size exceeds limit of 100".into(),
        ));
    }
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_photos_access(
            &conn,
            state.hmac_secret.as_slice(),
            &ids,
            session_token.as_deref(),
        )?;
    }
    state.photos.get_batch(&ids)
}

// ─────────────────────────────────────────────────────────
//  修改
// ─────────────────────────────────────────────────────────

/// Patch a photo's mutable metadata (`is_favorite`, `rating` 0-5).
/// Returns the updated `Photo` record. Does not support undo; use `photos_favorite` for
/// undoable favorite toggling.
#[tauri::command]
pub async fn photos_update(
    id: String,
    params: PhotoUpdateParams,
    session_token: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Photo, AppError> {
    // 先整体校验，再落库：否则 { is_favorite: true, rating: 99 } 会先写入
    // 收藏再报错，调用方看到失败但状态已被部分修改。
    validate_update_params(&params)?;

    // SEC-H3: 私密相册照片的元数据修改同样需要相册会话令牌。
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_photo_access(
            &conn,
            state.hmac_secret.as_slice(),
            &id,
            session_token.as_deref(),
        )?;
    }
    let mut fields: Vec<&str> = Vec::new();
    let mut patch = serde_json::Map::new();

    if let Some(fav) = params.is_favorite {
        state.photos.set_favorite(&id, fav)?;
        fields.push("isFavorite");
        patch.insert("isFavorite".into(), serde_json::Value::Bool(fav));
    }
    if let Some(rating) = params.rating {
        state.photos.set_rating(&id, rating)?;
        fields.push("rating");
        patch.insert("rating".into(), serde_json::Value::from(rating));
    }
    let photo = state
        .photos
        .get(&id)?
        .ok_or_else(|| AppError::NotFound(format!("Photo {id} not found")))?;
    if !fields.is_empty() {
        notify_photo_updated(&app, &id, &fields, serde_json::Value::Object(patch));
        notify_library_changed(&app, &state);
    }
    Ok(photo)
}

/// `photos_update` 的全量前置校验。
fn validate_update_params(params: &PhotoUpdateParams) -> Result<(), AppError> {
    if let Some(rating) = params.rating {
        if !(0..=5).contains(&rating) {
            return Err(AppError::InvalidArgument("Rating must be 0-5".into()));
        }
    }
    Ok(())
}

/// 切换单张照片的收藏状态
///
/// Phase-A：操作前先读取当前 is_favorite 值并写入 undo_log，
/// 支持 Ctrl+Z 恢复到操作前状态。
/// payload 格式：{ "id": "...", "old_value": <bool> }
#[tauri::command]
pub async fn photos_favorite(
    id: String,
    value: bool,
    session_token: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    // SEC-H3: 私密相册照片的收藏操作需要相册会话令牌。
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_photo_access(
            &conn,
            state.hmac_secret.as_slice(),
            &id,
            session_token.as_deref(),
        )?;
    }
    // Phase-A：读取操作前的旧值，记录到 undo_log
    if let Ok(Some(existing)) = state.photos.get(&id) {
        let old_value = existing.is_favorite;
        // 仅当值确实发生变化时才写 undo_log，避免无意义记录
        if old_value != value {
            let payload = serde_json::json!({
                "id":        id,
                "old_value": old_value,
            })
            .to_string();
            if let Err(e) = state.undo.record("favorite_set", &payload) {
                tracing::warn!("Undo record failed for favorite_set (operation proceeds): {e}");
            }
        }
    }

    state.photos.set_favorite(&id, value)?;
    notify_photo_updated(
        &app,
        &id,
        &["isFavorite"],
        serde_json::json!({ "isFavorite": value }),
    );
    notify_library_changed(&app, &state);
    Ok(())
}

/// 批量切换收藏状态（Phase-D M-11）
///
/// 相对于对每张照片分别调用 photos_favorite 的问题：
///   - N 张照片写 N 条 undo_log，Ctrl+Z 每次只能撤销一条
///   - 并发调用导致 undo_log 顺序不确定
///
/// 本命令：
///   1. 一次性查询所有照片的当前 is_favorite 值（保存旧值）
///   2. 原子写入一条 "favorite_batch" undo_log，包含所有旧值映射
///   3. 调用 set_favorite_batch 批量更新（单事务）
///
/// payload 格式：
///   { "ids": ["id1","id2",...], "old_values": {"id1": false, "id2": true, ...}, "new_value": true }
#[tauri::command]
pub async fn photos_favorite_batch(
    ids: Vec<String>,
    value: bool,
    session_token: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    if ids.is_empty() {
        return Ok(());
    }
    ensure_batch_limit(ids.len())?;
    // SEC-H3: 批量收藏中只要包含私密相册照片，就必须提供对应相册的令牌。
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_photos_access(
            &conn,
            state.hmac_secret.as_slice(),
            &ids,
            session_token.as_deref(),
        )?;
    }

    // 1. 查询所有照片当前收藏状态，构建旧值映射。
    //    用一次 get_batch（单条 IN 查询）而不是逐条 get()：1000 张的批量
    //    收藏原本要串行占用连接池 1000 次，把并发的列表查询全部挤住。
    let mut old_values = serde_json::Map::new();
    for p in state.photos.get_batch(&ids)? {
        old_values.insert(p.id.clone(), serde_json::Value::Bool(p.is_favorite));
    }

    // 2. 写入一条 favorite_batch undo_log（原子覆盖整批操作）
    let payload = serde_json::json!({
        "ids":        ids,
        "old_values": old_values,
        "new_value":  value,
    })
    .to_string();
    if let Err(e) = state.undo.record("favorite_batch", &payload) {
        tracing::warn!("Undo record failed for favorite_batch (operation proceeds): {e}");
    }

    // 3. 批量更新（单事务）
    state.photos.set_favorite_batch(&ids, value)?;
    notify_library_changed(&app, &state);
    Ok(())
}

/// 软删除：将照片移入回收站
///
/// Phase-A：record_undo 已在此命令中（原逻辑保持不变，添加注释确认）。
/// photos_delete 是 undo_log 最初支持的 action，此处无需修改，
/// 仅补充注释说明其已正确接入撤销系统。
#[tauri::command]
pub async fn photos_delete(
    ids: Vec<String>,
    session_token: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    if ids.is_empty() {
        return Ok(());
    }
    ensure_batch_limit(ids.len())?;
    // SEC-H3: 私密相册照片的软删除需要相册会话令牌。
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_photos_access(
            &conn,
            state.hmac_secret.as_slice(),
            &ids,
            session_token.as_deref(),
        )?;
    }

    // 写 undo_log：记录被删除的 id 列表，供 undo_last 恢复用
    let payload = serde_json::json!({ "ids": ids }).to_string();
    if let Err(e) = state.undo.record("photo_delete", &payload) {
        tracing::warn!("Undo record failed for photo_delete (operation proceeds): {e}");
    }

    state.photos.soft_delete(&ids)?;
    notify_library_changed(&app, &state);
    Ok(())
}

/// 从回收站恢复
#[tauri::command]
pub async fn photos_restore(
    ids: Vec<String>,
    session_token: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    if ids.is_empty() {
        return Ok(());
    }
    ensure_batch_limit(ids.len())?;
    // SEC-H3: 私密相册照片的恢复需要相册会话令牌。
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_photos_access(
            &conn,
            state.hmac_secret.as_slice(),
            &ids,
            session_token.as_deref(),
        )?;
    }
    state.photos.restore(&ids)?;
    notify_library_changed(&app, &state);
    Ok(())
}

/// 永久删除（同时删除磁盘原文件 + 缩略图文件）
///
/// BUGFIX: 原实现只删除原文件，从未清理 {thumb_dir}/{hash[0:2]}/{hash}.{s,m,l}.webp，
/// 导致每次永久删除都在磁盘上留下孤儿缩略图，且 ThumbnailCache 只在总用量超过
/// 5GB 时才会驱逐——小于该阈值的孤儿文件永远不会被回收，是缩略图目录体积
/// 膨胀的主因之一。现在按 file_hash 推算三档缩略图路径并一并删除。
/// 永久删除结果：成功的照片 ID 与失败数量，供前端逐项更新/提示。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurgeSummary {
    pub removed_ids: Vec<String>,
    pub failed: u32,
}

#[tauri::command]
pub async fn photos_purge(
    ids: Vec<String>,
    session_token: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<PurgeSummary, AppError> {
    if ids.is_empty() {
        return Ok(PurgeSummary {
            removed_ids: Vec::new(),
            failed: 0,
        });
    }
    ensure_batch_limit(ids.len())?;
    // SEC-H3: 永久删除会同时删除原文件，必须先通过私密相册授权。
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_photos_access(
            &conn,
            state.hmac_secret.as_slice(),
            &ids,
            session_token.as_deref(),
        )?;
    }
    // D-03：删除资格（is_deleted = 1）在数据库层校验。每一行在同一个事务里
    // 删记录并删原文件；文件删不掉就回滚这一行，记录仍留在回收站可重试，
    // 不会出现「记录没了、原文件成了孤儿」的状态。
    let mut remove_file = |path: &str| -> std::io::Result<()> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    };
    let outcome = state.photos.purge_with(&ids, &mut remove_file)?;
    for (photo_id, _file_path, file_hash) in &outcome.removed {
        state.remove_thumbnails(photo_id, file_hash);
    }
    if !outcome.removed.is_empty() {
        notify_library_changed(&app, &state);
    }
    if !outcome.failures.is_empty() {
        tracing::warn!(
            "Failed to delete original file(s) for {} photo(s); records kept for retry",
            outcome.failures.len()
        );
    }
    Ok(PurgeSummary {
        removed_ids: outcome.removed.into_iter().map(|(id, _, _)| id).collect(),
        failed: outcome.failures.len() as u32,
    })
}

/// v2 新增：仅从程序数据库中清除（不删磁盘原文件，但清理缩略图缓存）
///
/// 用于回收站「从程序中清除」操作：
/// 照片文件保留在磁盘，但所有数据库记录、相册关联、缩略图文件全部删除。
/// 用户可以重新导入该文件夹以恢复记录（会重新生成缩略图）。
#[tauri::command]
pub async fn photos_purge_data(
    ids: Vec<String>,
    session_token: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), AppError> {
    if ids.is_empty() {
        return Ok(());
    }
    ensure_batch_limit(ids.len())?;
    // SEC-H3: 清除私密相册照片记录同样需要相册会话令牌。
    {
        let conn = state.conn()?;
        crate::auth::access::ensure_photos_access(
            &conn,
            state.hmac_secret.as_slice(),
            &ids,
            session_token.as_deref(),
        )?;
    }
    // D-03：与 photos_purge 使用同一守卫——只有真正位于回收站的记录会被清除。
    // purge() 只删除 DB 记录，不涉及原始文件系统。
    let removed = state.photos.purge(&ids)?;
    for (photo_id, _file_path, file_hash) in &removed {
        state.remove_thumbnails(photo_id, file_hash);
    }
    if removed.is_empty() {
        return Ok(());
    }
    notify_library_changed(&app, &state);
    Ok(())
}

// ─────────────────────────────────────────────────────────
//  搜索
// ─────────────────────────────────────────────────────────

/// Full-text and filter-based photo search. Supports FTS5 queries in `query.q` and
/// date/album/tag filters. Returns a paginated `PhotoPage` like `photos_list`.
#[tauri::command]
pub async fn search_photos(
    query: SearchQuery,
    state: State<'_, AppState>,
) -> Result<PhotoPage, AppError> {
    state.photos.search(&query)
}

/// Return autocomplete suggestions for the search bar. `limit` defaults to 10.
/// Suggestions include matching album names, tag names, and date prefixes.
#[tauri::command]
pub async fn search_suggestions(
    q: String,
    limit: Option<u32>,
    state: State<'_, AppState>,
) -> Result<SearchSuggestions, AppError> {
    state.photos.search_suggestions(&q, limit.unwrap_or(10))
}

/// Return aggregate library statistics: total photo count, favorites count,
/// per-month breakdown, and storage size. Used by the sidebar stats widget.
///
/// P-01：按当前图库 revision 缓存。7 条全表聚合在 10 万行图库上每次约
/// 60–120 ms，而同一 revision 下结果不会变化——扫描/写入推进 revision 后
/// 缓存自然失效。
#[tauri::command]
pub async fn search_stats(state: State<'_, AppState>) -> Result<LibraryStats, AppError> {
    let revision = state.current_revision();
    state
        .stats_cache
        .get_or_compute(revision, || state.photos.search_stats())
}

/// 把文件路径解析成照片记录（供 `library:changed` 做局部更新）。
///
/// P-02：扫描与 watcher 的 `library:changed` 事件携带的是**文件路径**，
/// 而前端实体/集合都以 photo_id 为键。以前前端无法建立这个映射，只能
/// 把所有已加载分页整体失效重取——深度滚动后一次事件就会触发几十次
/// 请求。这里提供一次批量解析，让前端能做精确的实体更新。
///
/// 单次上限 2000 条：超出时前端应退化为整表刷新（事件量本身已经很大，
/// 逐个解析不再划算）。
#[tauri::command]
pub async fn photos_resolve_paths(
    paths: Vec<String>,
    state: State<'_, AppState>,
) -> Result<Vec<PhotoPathRef>, AppError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    if paths.len() > 2000 {
        return Err(AppError::InvalidArgument(
            "Batch size exceeds limit of 2000".into(),
        ));
    }
    let conn = state.conn()?;
    crate::db::photo::resolve_paths(&conn, &paths)
}

/// 路径解析结果：只含局部更新所需的最小字段。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhotoPathRef {
    pub id: String,
    pub file_path: String,
    /// 该行是否已被标记删除（回收站或 watcher 缺失）。
    pub is_deleted: bool,
}

#[cfg(test)]
mod tests {
    use super::{ensure_batch_limit, validate_update_params, MAX_BATCH_IDS};
    use crate::db::photo::PhotoUpdateParams;

    #[test]
    fn batch_limit_accepts_up_to_the_cap_and_rejects_beyond() {
        assert!(ensure_batch_limit(MAX_BATCH_IDS).is_ok());
        assert!(ensure_batch_limit(MAX_BATCH_IDS + 1).is_err());
    }

    fn params(is_favorite: Option<bool>, rating: Option<i32>) -> PhotoUpdateParams {
        PhotoUpdateParams {
            is_favorite,
            rating,
        }
    }

    #[test]
    fn rejects_out_of_range_rating_before_any_write() {
        assert!(validate_update_params(&params(Some(true), Some(99))).is_err());
        assert!(validate_update_params(&params(Some(true), Some(-1))).is_err());
    }

    #[test]
    fn accepts_valid_rating_and_favorite_combinations() {
        assert!(validate_update_params(&params(Some(true), Some(0))).is_ok());
        assert!(validate_update_params(&params(Some(false), Some(5))).is_ok());
        assert!(validate_update_params(&params(None, None)).is_ok());
    }
}
