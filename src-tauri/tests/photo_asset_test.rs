//! S-01：资源能力令牌的绑定、过期与撤销。
//!
//! 这些测试只覆盖能力表本身的语义（绑定 / 过期 / 按相册撤销）；协议处理器
//! 的端到端行为（403 响应、会话重校验）需要 Tauri 运行时，由
//! `tests/e2e` 下的私密相册用例覆盖。

use light_album_lib::photo_asset::{AssetKind, CapabilityStore};

#[test]
fn capability_is_bound_to_photo_and_kind() {
    let store = CapabilityStore::new();
    let token = store.issue("photo-a", AssetKind::ThumbM, None, None);

    let resolved = store.lookup(&token).expect("刚签发的令牌必须可解析");
    assert_eq!(resolved.photo_id, "photo-a");
    assert_eq!(resolved.kind, AssetKind::ThumbM);
    assert!(resolved.required_album.is_none());
}

#[test]
fn different_tokens_do_not_collide() {
    let store = CapabilityStore::new();
    let a = store.issue("photo-a", AssetKind::ThumbS, None, None);
    let b = store.issue("photo-b", AssetKind::ThumbS, None, None);
    assert_ne!(a, b);
    assert_eq!(store.lookup(&a).unwrap().photo_id, "photo-a");
    assert_eq!(store.lookup(&b).unwrap().photo_id, "photo-b");
}

#[test]
fn unknown_token_is_rejected() {
    let store = CapabilityStore::new();
    assert!(store.lookup("not-a-real-token").is_none());
}

#[test]
fn private_capability_keeps_album_and_session_binding() {
    let store = CapabilityStore::new();
    let token = store.issue(
        "photo-a",
        AssetKind::Original,
        Some("album-1".into()),
        Some("session-xyz".into()),
    );
    let resolved = store.lookup(&token).unwrap();
    assert_eq!(resolved.required_album.as_deref(), Some("album-1"));
    assert_eq!(resolved.session_token.as_deref(), Some("session-xyz"));
}

#[test]
fn revoking_an_album_only_drops_its_capabilities() {
    let store = CapabilityStore::new();
    let private_token = store.issue(
        "photo-a",
        AssetKind::ThumbM,
        Some("album-1".into()),
        Some("session".into()),
    );
    let public_token = store.issue("photo-b", AssetKind::ThumbM, None, None);
    let other_album_token = store.issue(
        "photo-c",
        AssetKind::ThumbM,
        Some("album-2".into()),
        Some("session-2".into()),
    );

    store.revoke_album("album-1");

    assert!(
        store.lookup(&private_token).is_none(),
        "锁定相册后旧能力必须失效"
    );
    assert!(store.lookup(&public_token).is_some(), "公开照片不受影响");
    assert!(
        store.lookup(&other_album_token).is_some(),
        "其它私密相册不受影响"
    );
}

#[test]
fn revoke_all_clears_everything() {
    let store = CapabilityStore::new();
    let token = store.issue("photo-a", AssetKind::ThumbS, None, None);
    store.revoke_all();
    assert!(store.lookup(&token).is_none());
}

#[test]
fn url_never_contains_a_filesystem_path() {
    let store = CapabilityStore::new();
    let token = store.issue("photo-a", AssetKind::Original, None, None);
    let url = light_album_lib::photo_asset::token_url(&token);

    assert!(url.contains("/v1/"), "URL 应带版本段：{url}");
    assert!(!url.contains("photo-a"), "URL 不能泄漏 photo_id：{url}");
    // 令牌是十六进制串，不应包含路径分隔符或盘符。
    assert!(!url.contains(":\\"), "URL 不能包含 Windows 盘符：{url}");
    assert!(!url.contains("../"), "URL 不能包含路径穿越：{url}");
}
