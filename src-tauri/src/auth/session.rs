// src-tauri/src/auth/session.rs
//
// SEC-H3: HMAC-SHA256 session token for private album authorization.
//
// Token format: base64url_nopad(payload) + "." + base64url_nopad(hmac_sig)
//   payload   = "{album_id}\n{issued_at_unix_ms}\n{expires_at_unix_secs}"
//   hmac_sig  = HMAC-SHA256(hmac_secret, payload.as_bytes())
//
// The token is album-scoped (bound to a specific album_id) and time-limited (1h TTL).
// The HMAC secret is generated at app startup (AppState.hmac_secret); tokens are
// invalidated automatically when the app restarts. Locking a private album or
// changing its privacy/password records a per-album revocation timestamp, so
// tokens issued before that point stop working immediately.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

type HmacSha256 = Hmac<Sha256>;

/// Per-album revocation timestamps (Unix milliseconds). Tokens issued at or
/// before the recorded time are rejected. Entries are bounded by real album
/// ids because callers only revoke existing albums.
fn revocations() -> &'static Mutex<HashMap<String, u64>> {
    static REVOKED: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    REVOKED.get_or_init(|| Mutex::new(HashMap::new()))
}

fn revoked_at(album_id: &str) -> Option<u64> {
    revocations()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(album_id)
        .copied()
}

/// Invalidate every session token issued for `album_id` so far.
pub fn revoke_album(album_id: &str) {
    let now = unix_now_ms();
    let mut map = revocations()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.entry(album_id.to_string())
        .and_modify(|revoked| *revoked = (*revoked).max(now))
        .or_insert(now);
}

/// Drop the revocation record for an album that no longer exists.
pub fn forget_album(album_id: &str) {
    revocations()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(album_id);
}

/// Token time-to-live: 1 hour (matches ADR-004 specification).
const TOKEN_TTL_SECS: u64 = 3600;

/// Generate a time-limited, album-scoped HMAC session token.
///
/// The returned opaque string should be stored by the frontend and passed back
/// as `PhotoFilter.session_token` on every `photos_list` call for private albums.
pub fn generate_token(secret: &[u8], album_id: &str) -> String {
    let expires_at = unix_now() + TOKEN_TTL_SECS;
    // A token issued right after a revoke in the same millisecond must still be
    // newer than the revocation cutoff.
    let now_ms = unix_now_ms();
    let issued_ms = revoked_at(album_id)
        .map(|revoked| now_ms.max(revoked.saturating_add(1)))
        .unwrap_or(now_ms);
    let payload = format!("{}\n{}\n{}", album_id, issued_ms, expires_at);
    let sig = compute_hmac(secret, payload.as_bytes());
    format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(payload.as_bytes()),
        URL_SAFE_NO_PAD.encode(&sig),
    )
}

/// Verify a token: checks HMAC integrity, album_id binding, and expiry.
///
/// Uses constant-time comparison for the HMAC check to prevent timing side-channels.
/// Returns `true` only when all three checks pass.
pub fn verify_token(secret: &[u8], token: &str, expected_album_id: &str) -> bool {
    let (payload_b64, sig_b64) = match token.split_once('.') {
        Some(p) => p,
        None => return false,
    };

    let payload_bytes = match URL_SAFE_NO_PAD.decode(payload_b64) {
        Ok(b) => b,
        Err(_) => return false,
    };
    let sig_bytes = match URL_SAFE_NO_PAD.decode(sig_b64) {
        Ok(b) => b,
        Err(_) => return false,
    };

    // HMAC verification — must happen before payload parsing to prevent oracle attacks.
    let expected_sig = compute_hmac(secret, &payload_bytes);
    if !constant_time_eq(&sig_bytes, &expected_sig) {
        return false;
    }

    // Parse verified payload: "{album_id}\n{issued_ms}\n{expires_at}"
    let payload_str = match std::str::from_utf8(&payload_bytes) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let mut parts = payload_str.splitn(3, '\n');
    let (Some(album_id), Some(issued_str), Some(expires_str)) =
        (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let issued_ms: u64 = match issued_str.parse() {
        Ok(v) => v,
        Err(_) => return false,
    };
    let expires_at: u64 = match expires_str.parse() {
        Ok(v) => v,
        Err(_) => return false,
    };

    album_id == expected_album_id
        && unix_now() < expires_at
        && revoked_at(album_id).is_none_or(|revoked| issued_ms > revoked)
}

fn compute_hmac(secret: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts keys of any size");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// Constant-time byte-slice equality to prevent timing side-channels.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"unit-test-secret";

    #[test]
    fn valid_token_is_accepted_for_its_album() {
        let token = generate_token(SECRET, "album-a");
        assert!(verify_token(SECRET, &token, "album-a"));
    }

    #[test]
    fn token_is_rejected_for_another_album() {
        let token = generate_token(SECRET, "album-a");
        assert!(!verify_token(SECRET, &token, "album-b"));
    }

    #[test]
    fn tampered_payload_or_signature_is_rejected() {
        let token = generate_token(SECRET, "album-a");
        let (payload, sig) = token.split_once('.').expect("token has two parts");

        // 篡改签名
        let mut sig_bytes = URL_SAFE_NO_PAD.decode(sig).unwrap();
        sig_bytes[0] ^= 0xff;
        let forged = format!("{payload}.{}", URL_SAFE_NO_PAD.encode(&sig_bytes));
        assert!(!verify_token(SECRET, &forged, "album-a"));

        // 篡改 payload（把过期时间改到很远的未来）
        let forged_payload = URL_SAFE_NO_PAD.encode("album-a\n99999999999");
        assert!(!verify_token(
            SECRET,
            &format!("{forged_payload}.{sig}"),
            "album-a"
        ));
    }

    #[test]
    fn expired_token_is_rejected() {
        // 直接构造一个签名正确但已过期的 payload。
        let payload = format!(
            "album-a\n{}\n{}",
            unix_now_ms(),
            unix_now().saturating_sub(1)
        );
        let sig = compute_hmac(SECRET, payload.as_bytes());
        let token = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(payload.as_bytes()),
            URL_SAFE_NO_PAD.encode(&sig),
        );
        assert!(!verify_token(SECRET, &token, "album-a"));
    }

    #[test]
    fn malformed_tokens_are_rejected() {
        assert!(!verify_token(SECRET, "", "album-a"));
        assert!(!verify_token(SECRET, "not-a-token", "album-a"));
        assert!(!verify_token(SECRET, "a.b.c", "album-a"));
    }

    #[test]
    fn revoking_an_album_invalidates_tokens_issued_before_it() {
        let album = "album-revoke-before";
        let token = generate_token(SECRET, album);
        assert!(verify_token(SECRET, &token, album));

        revoke_album(album);
        assert!(!verify_token(SECRET, &token, album));

        // 撤销之后重新签发（同毫秒内）的令牌仍然有效；其它相册不受影响。
        let fresh = generate_token(SECRET, album);
        assert!(verify_token(SECRET, &fresh, album));

        let other = "album-revoke-other";
        let other_token = generate_token(SECRET, other);
        revoke_album(album);
        assert!(verify_token(SECRET, &other_token, other));
        forget_album(album);
        forget_album(other);
    }
}
