//! S-01：照片资源的资源级访问控制。
//!
//! ## 原来的问题
//!
//! 照片、缩略图和原图都通过 Tauri 的 `asset:` 协议按**文件系统路径**读取。
//! 为了让 `<img src>` 能加载用户照片，`asset_scope.rs` 必须把整个图库根目录
//! 递归授权给 asset 协议。于是出现了这样的缺口：
//!
//! - 命令层（`photos_list` / `photos_get` / `thumbnail_get_path`）对私密相册
//!   做了 HMAC 令牌校验；
//! - 但文件层没有——只要渲染进程知道一个路径（或能猜到），就能直接
//!   `asset://...` 把私密照片读出来，完全绕过命令鉴权。
//!
//! 也就是说「API 鉴权」并不等于「文件受保护」。
//!
//! ## 现在的模型
//!
//! 新增自定义协议 `la-photo`，URL 里只出现**不可猜测的能力令牌**，不出现
//! 任何文件路径：
//!
//! ```text
//! la-photo://localhost/v1/<token>          (macOS / Linux)
//! http://la-photo.localhost/v1/<token>     (Windows)
//! ```
//!
//! 令牌由 Rust 在命令返回前签发，绑定：
//!
//! | 绑定项 | 作用 |
//! | --- | --- |
//! | photo_id + 尺寸 | 改令牌或改尺寸都取不到别的照片 |
//! | 过期时间 | 默认 15 分钟，过期后旧 URL 自动失效 |
//! | 私密相册会话 | 私密照片的令牌附带签发时的会话令牌，每次请求重新校验；会话过期即失效 |
//!
//! 协议处理器在**每次请求**时重新查库解析真实路径，并且对私密照片重新
//! 校验会话。因此：
//!
//! - 未解锁时拿不到私密照片的任何令牌（签发命令本身要求令牌）；
//! - 锁定 / 会话过期后，已签发的 URL 立即失效；
//! - 应用重启后内存中的能力表清空，旧 URL 全部失效；
//! - 伪造或修改 URL 只会得到 403，无法遍历文件系统。
//!
//! 由于照片不再走 `asset:`，`asset_scope` 也不再需要递归授权图库根目录
//! ——那条递归授权正是这个漏洞的根源。

use crate::error::{AppError, Result};
use crate::state::AppState;
use crate::thumbnail::ThumbSize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::http::{header, Method, Request, Response, StatusCode};
use tauri::{Manager, UriSchemeContext, Wry};

/// 自定义协议名（不叫 `asset`，与 Tauri 内置的静态资源协议区分开）。
pub const SCHEME: &str = "la-photo";

/// 能力令牌有效期。足够一次浏览会话，又足够短，让泄漏窗口有限。
const TOKEN_TTL_SECS: i64 = 15 * 60;

/// 一次请求要取哪一份文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetKind {
    ThumbS,
    ThumbM,
    ThumbL,
    ThumbXl,
    Original,
}

impl AssetKind {
    fn thumb_size(self) -> Option<ThumbSize> {
        match self {
            AssetKind::ThumbS => Some(ThumbSize::S),
            AssetKind::ThumbM => Some(ThumbSize::M),
            AssetKind::ThumbL => Some(ThumbSize::L),
            AssetKind::ThumbXl => Some(ThumbSize::Xl),
            AssetKind::Original => None,
        }
    }
}

/// 一条已签发的能力。
struct Capability {
    photo_id: String,
    kind: AssetKind,
    expires_at: i64,
    /// 该照片属于私密相册时为 `Some(album_id)`；请求时必须重新校验会话。
    required_album: Option<String>,
    /// 签发时的私密相册会话令牌。只存在服务端，绝不出现在 URL 里。
    session_token: Option<String>,
}

/// 进程内的能力表。应用重启即清空——这是刻意的：重启后所有旧 URL 失效。
#[derive(Default)]
pub struct CapabilityStore {
    inner: Mutex<HashMap<String, Capability>>,
}

impl CapabilityStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 签发一个新的能力令牌。
    ///
    /// `required_album` 由调用方在完成相册鉴权后传入；这里不重复鉴权，
    /// 只负责把绑定关系记录下来，供协议处理器逐次校验。
    pub fn issue(
        &self,
        photo_id: &str,
        kind: AssetKind,
        required_album: Option<String>,
        session_token: Option<String>,
    ) -> String {
        let token = new_token();
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        prune_expired(&mut map);
        map.insert(
            token.clone(),
            Capability {
                photo_id: photo_id.to_string(),
                kind,
                expires_at: unix_now() + TOKEN_TTL_SECS,
                required_album,
                session_token,
            },
        );
        token
    }

    /// 撤销某个相册签发的全部能力（主动锁定 / 退出私密相册时调用）。
    pub fn revoke_album(&self, album_id: &str) {
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, cap| cap.required_album.as_deref() != Some(album_id));
    }

    /// 撤销全部能力（例如锁定所有私密相册）。
    pub fn revoke_all(&self) {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }

    /// 取出令牌对应的绑定信息（不消费）。
    pub fn lookup(&self, token: &str) -> Option<ResolvedCapability> {
        let map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let cap = map.get(token)?;
        if unix_now() >= cap.expires_at {
            return None;
        }
        Some(ResolvedCapability {
            photo_id: cap.photo_id.clone(),
            kind: cap.kind,
            required_album: cap.required_album.clone(),
            session_token: cap.session_token.clone(),
        })
    }
}

/// 校验通过后的能力快照（已脱离锁）。
#[derive(Debug, Clone)]
pub struct ResolvedCapability {
    pub photo_id: String,
    pub kind: AssetKind,
    pub required_album: Option<String>,
    pub session_token: Option<String>,
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 122 位随机令牌。用 UUID v4（由操作系统 CSPRNG 支撑）拼接以进一步降低碰撞。
fn new_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn prune_expired(map: &mut HashMap<String, Capability>) {
    let now = unix_now();
    map.retain(|_, cap| cap.expires_at > now);
}

/// 把令牌拼成当前平台可用的 URL。
///
/// Windows/Android 的自定义协议映射到 `http://<scheme>.localhost/`，其它平台是
/// `<scheme>://localhost/`。CSP 的 `img-src` 两个写法都要放行。
pub fn token_url(token: &str) -> String {
    if cfg!(any(windows, target_os = "android")) {
        format!("http://{SCHEME}.localhost/v1/{token}")
    } else {
        format!("{SCHEME}://localhost/v1/{token}")
    }
}

/// 在 `tauri::Builder` 上注册协议处理器。
pub fn register(builder: tauri::Builder<Wry>) -> tauri::Builder<Wry> {
    builder.register_uri_scheme_protocol(SCHEME, handle_request)
}

fn handle_request(ctx: UriSchemeContext<'_, Wry>, request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    // 能力 URL 是只读资源：只接受 GET/HEAD，其它方法一律拒绝，避免协议语义被误用。
    if !method_allowed(request.method()) {
        return error_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }

    let path = request.uri().path();
    // 只接受 `/v1/<token>`，其它路径一律拒绝，不做任何文件系统猜测。
    let token = match path.strip_prefix("/v1/") {
        Some(rest) if !rest.is_empty() && !rest.contains('/') => rest,
        _ => return error_response(StatusCode::NOT_FOUND, "not found"),
    };

    let state = ctx.app_handle().state::<AppState>();
    let Some(cap) = state.photo_assets.lookup(token) else {
        // 过期 / 不存在 / 已撤销，全部返回同一响应，不泄漏是哪一种。
        return error_response(StatusCode::FORBIDDEN, "expired or unknown capability");
    };

    // 私密照片：每次请求都按**当前**相册归属重新判断。这既能拦截会话过期，
    // 也能拦截「照片公开时签发的能力在照片转入私密相册后仍可用」的越权。
    let authorized = match state.conn() {
        Ok(conn) => current_private_albums(&conn, &cap.photo_id).map(|albums| {
            capability_authorized(
                state.hmac_secret.as_slice(),
                cap.required_album.as_deref(),
                cap.session_token.as_deref(),
                &albums,
            )
        }),
        Err(e) => Err(e),
    };
    match authorized {
        Ok(true) => {}
        Ok(false) => return error_response(StatusCode::FORBIDDEN, "session expired"),
        Err(e) => {
            tracing::warn!("photo asset authorization lookup failed: {e}");
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, "lookup failed");
        }
    }

    match resolve_path(&state, &cap.photo_id, cap.kind) {
        Ok(Some(path)) => match std::fs::read(&path) {
            Ok(bytes) => {
                let mime = mime_for(&path);
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, mime)
                    // 能力 URL 本身就是一次性的：不允许中间层长期缓存，
                    // 否则锁定后浏览器仍可能从缓存里取出旧图片。
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(bytes)
                    .unwrap_or_else(|_| error_response(StatusCode::INTERNAL_SERVER_ERROR, "encode"))
            }
            Err(e) => {
                tracing::debug!("photo asset read failed {}: {e}", path.display());
                error_response(StatusCode::NOT_FOUND, "file missing")
            }
        },
        Ok(None) => error_response(StatusCode::NOT_FOUND, "no such asset"),
        Err(e) => {
            tracing::warn!("photo asset resolve failed: {e}");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "lookup failed")
        }
    }
}

/// 按能力里的 photo_id + 尺寸解析出磁盘路径。
///
/// 路径**只**来自数据库与缩略图目录，永远不接受请求方传入的任何路径片段。
fn resolve_path(
    state: &AppState,
    photo_id: &str,
    kind: AssetKind,
) -> Result<Option<std::path::PathBuf>> {
    let conn = state.conn()?;
    let Some(photo) = crate::db::photo::get_by_id(&conn, photo_id)? else {
        return Ok(None);
    };

    if let Some(size) = kind.thumb_size() {
        // 缩略图按 file_hash 分片命名；空 hash 的行没有可用的缩略图。
        if photo.file_hash.is_empty() {
            return Ok(None);
        }
        let path = crate::thumbnail::thumb_path(&state.thumb_dir, &photo.file_hash, size);
        return Ok(path.exists().then_some(path));
    }

    // 原图：路径来自数据库记录，且必须真实存在。
    let path = std::path::PathBuf::from(&photo.file_path);
    Ok(path.exists().then_some(path))
}

fn mime_for(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("webp") => "image/webp",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        Some("avif") => "image/avif",
        Some("heic") | Some("heif") => "image/heic",
        Some("tif") | Some("tiff") => "image/tiff",
        _ => "application/octet-stream",
    }
}

fn error_response(status: StatusCode, message: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(message.as_bytes().to_vec())
        .expect("static response builds")
}

/// 能力 URL 是只读资源，只接受 GET/HEAD。
fn method_allowed(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD)
}

/// 当前仍属于私密相册的全部 album_id。
///
/// 协议处理器在每次请求时查询它，而不是只看签发时记录的状态，这样
/// 「公开时签发的 URL」在照片之后被加入私密相册时也会立即被拒绝。
fn current_private_albums(conn: &rusqlite::Connection, photo_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT ap.album_id FROM album_photos ap \
         INNER JOIN albums a ON a.id = ap.album_id \
         WHERE ap.photo_id = ?1 AND COALESCE(a.is_private, 0) = 1",
    )?;
    let rows = stmt.query_map([photo_id], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// 判断一条能力在当前相册归属下是否仍然可用。
///
/// - 照片当前不属于任何私密相册：允许；
/// - 照片当前属于私密相册：能力必须在签发时绑定到其中一个相册，并且
///   随能力保存的会话令牌对该相册仍有效（签名、相册绑定、未过期）。
fn capability_authorized(
    secret: &[u8],
    cap_required_album: Option<&str>,
    cap_session_token: Option<&str>,
    current_private_albums: &[String],
) -> bool {
    if current_private_albums.is_empty() {
        return true;
    }
    let (Some(bound_album), Some(token)) = (cap_required_album, cap_session_token) else {
        return false;
    };
    current_private_albums
        .iter()
        .any(|album| album == bound_album)
        && crate::auth::session::verify_token(secret, token, bound_album)
}

/// 为一张照片签发能力 URL。调用方必须已经完成鉴权。
pub fn issue_url(
    state: &AppState,
    photo_id: &str,
    kind: AssetKind,
    required_album: Option<String>,
    session_token: Option<String>,
) -> String {
    let token = state
        .photo_assets
        .issue(photo_id, kind, required_album, session_token);
    token_url(&token)
}

/// 一张照片所属的私密相册（用于把能力绑定到会话）。
///
/// 返回 `None` 表示公开照片；`Some(album_id)` 表示请求时必须重新校验该相册会话。
pub fn private_album_of(conn: &rusqlite::Connection, photo_id: &str) -> Option<String> {
    conn.query_row(
        "SELECT ap.album_id FROM album_photos ap \
         INNER JOIN albums a ON a.id = ap.album_id \
         WHERE ap.photo_id = ?1 AND COALESCE(a.is_private, 0) = 1 \
         LIMIT 1",
        [photo_id],
        |row| row.get::<_, String>(0),
    )
    .ok()
}

/// 照片所属私密相册中，调用方当前会话令牌能解锁的那一个。
///
/// 同一张照片可以同时属于多个私密相册。能力必须绑定到令牌对应的相册，
/// 否则协议处理器会拿另一个相册去验签而拒绝请求。公开照片返回 `None`；
/// 私密照片但令牌一个都不匹配时同样返回 `None`（调用方的 `ensure_photo_access`
/// 已经在此之前拒绝，这里只是不签出一个必然失效的能力）。
pub fn private_album_for_session(
    conn: &rusqlite::Connection,
    secret: &[u8],
    photo_id: &str,
    session_token: Option<&str>,
) -> Option<String> {
    let mut stmt = conn
        .prepare(
            "SELECT ap.album_id FROM album_photos ap \
             INNER JOIN albums a ON a.id = ap.album_id \
             WHERE ap.photo_id = ?1 AND COALESCE(a.is_private, 0) = 1",
        )
        .ok()?;
    let albums: Vec<String> = stmt
        .query_map([photo_id], |row| row.get::<_, String>(0))
        .ok()?
        .filter_map(std::result::Result::ok)
        .collect();
    if albums.is_empty() {
        return None;
    }
    let token = session_token?;
    albums
        .into_iter()
        .find(|album| crate::auth::session::verify_token(secret, token, album))
}

/// 供命令层使用的共享句柄。
pub type SharedCapabilities = Arc<CapabilityStore>;

/// 统一的「未授权」错误，与既有 TOKEN_REQUIRED 契约保持一致。
pub fn token_required() -> AppError {
    AppError::Other("TOKEN_REQUIRED".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::session::generate_token;

    const SECRET: &[u8] = b"asset-unit-test-secret";

    #[test]
    fn public_capability_is_rejected_once_photo_becomes_private() {
        // 公开时签发：无绑定相册、无会话令牌
        assert!(capability_authorized(SECRET, None, None, &[]));
        // 照片之后进入私密相册：旧能力立即失效
        let albums = vec!["album-a".to_string()];
        assert!(!capability_authorized(SECRET, None, None, &albums));
    }

    #[test]
    fn private_capability_requires_matching_album_and_valid_token() {
        let token = generate_token(SECRET, "album-a");
        let albums = vec!["album-a".to_string()];
        assert!(capability_authorized(
            SECRET,
            Some("album-a"),
            Some(&token),
            &albums
        ));
        // 令牌绑定的相册与当前私密相册不匹配
        assert!(!capability_authorized(
            SECRET,
            Some("album-b"),
            Some(&token),
            &albums
        ));
        // 令牌属于另一个相册
        assert!(!capability_authorized(
            SECRET,
            Some("album-a"),
            Some("forged-token"),
            &albums
        ));
        // 缺少会话令牌
        assert!(!capability_authorized(
            SECRET,
            Some("album-a"),
            None,
            &albums
        ));
    }

    #[test]
    fn current_private_albums_tracks_privacy_transitions() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE albums (id TEXT PRIMARY KEY, is_private INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE album_photos (album_id TEXT NOT NULL, photo_id TEXT NOT NULL);",
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO albums (id, is_private) VALUES ('a1', 1);
             INSERT INTO albums (id, is_private) VALUES ('a2', 0);
             INSERT INTO album_photos (album_id, photo_id) VALUES ('a1', 'p1');
             INSERT INTO album_photos (album_id, photo_id) VALUES ('a2', 'p1');",
        )
        .unwrap();

        // 只有私密相册计入
        assert_eq!(current_private_albums(&conn, "p1").unwrap(), vec!["a1"]);
        // 相册取消私密后不再计入
        conn.execute("UPDATE albums SET is_private = 0 WHERE id = 'a1'", [])
            .unwrap();
        assert!(current_private_albums(&conn, "p1").unwrap().is_empty());
        // 移出私密相册后不再计入
        conn.execute("UPDATE albums SET is_private = 1 WHERE id = 'a2'", [])
            .unwrap();
        conn.execute(
            "DELETE FROM album_photos WHERE album_id = 'a2' AND photo_id = 'p1'",
            [],
        )
        .unwrap();
        assert!(current_private_albums(&conn, "p1").unwrap().is_empty());
    }

    #[test]
    fn asset_protocol_only_accepts_read_methods() {
        assert!(method_allowed(&Method::GET));
        assert!(method_allowed(&Method::HEAD));
        for method in [
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ] {
            assert!(!method_allowed(&method), "{method} must be rejected");
        }
    }

    #[test]
    fn capability_revocation_invalidates_album_and_all() {
        let store = CapabilityStore::new();
        let public = store.issue("p-public", AssetKind::ThumbS, None, None);
        let private = store.issue(
            "p-private",
            AssetKind::Original,
            Some("album-a".into()),
            Some("token-a".into()),
        );
        let other = store.issue(
            "p-other",
            AssetKind::ThumbM,
            Some("album-b".into()),
            Some("token-b".into()),
        );

        store.revoke_album("album-a");
        assert!(store.lookup(&public).is_some());
        assert!(store.lookup(&private).is_none());
        assert!(store.lookup(&other).is_some());

        store.revoke_all();
        assert!(store.lookup(&public).is_none());
        assert!(store.lookup(&other).is_none());
    }
}
