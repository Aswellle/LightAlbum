//! S-02：把「选择要导入的文件夹」收回可信的原生交互边界。
//!
//! ## 原来的问题
//!
//! `import_scan(path)` 直接信任渲染进程传入的任意路径字符串，并据此建索引、
//! 注册监听、扩大文件系统访问范围。前端只是**显示**了一个原生选目录对话框，
//! 但后端无法证明这个路径真的来自用户点击——被注入或失陷的渲染进程可以
//! 直接调用 `import_scan("C:\\Users\\...")` 把任意目录拉进图库。
//!
//! ## 现在的模型
//!
//! 1. `import_pick_folder` 在 **Rust 侧**弹出原生目录选择框；
//! 2. 用户确认后，Rust 对路径做 `canonicalize` + 目录类型校验，
//!    签发一张**一次性、短时效、绑定该规范化路径**的授权凭证；
//! 3. `import_scan` 必须携带匹配的凭证才会接受一个**新**路径；
//! 4. 已经存在于 `watched_folders` 的路径允许免凭证重扫（增量扫描），
//!    因为这些路径此前已经过授权。
//!
//! 凭证只存在进程内，使用后立即作废；伪造 `path` 但没有凭证的调用会被
//! 拒绝，而不是静默扫描任意目录。

use crate::error::{AppError, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// 凭证有效期：用户选完目录后通常立刻点「导入」，2 分钟足够宽裕。
const GRANT_TTL_SECS: i64 = 120;

struct Grant {
    canonical: PathBuf,
    expires_at: i64,
}

/// 一次性目录授权凭证表。
#[derive(Default)]
pub struct FolderGrants {
    inner: Mutex<HashMap<String, Grant>>,
}

impl FolderGrants {
    pub fn new() -> Self {
        Self::default()
    }

    /// 为用户刚刚通过原生对话框选中的目录签发凭证。
    ///
    /// 调用方必须传入已经 `canonicalize` 且确认是目录的路径。
    pub fn issue(&self, canonical: &Path) -> String {
        self.issue_with_ttl(canonical, GRANT_TTL_SECS)
    }

    /// 同 [`Self::issue`]，有效期由调用方指定（例如导出目录选择后可能停留更久）。
    pub fn issue_with_ttl(&self, canonical: &Path, ttl_secs: i64) -> String {
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let now = unix_now();
        map.retain(|_, grant| grant.expires_at > now);
        map.insert(
            token.clone(),
            Grant {
                canonical: canonical.to_path_buf(),
                expires_at: now + ttl_secs.max(1),
            },
        );
        token
    }

    /// 消费一张凭证，校验它确实对应该路径。
    ///
    /// 无论校验成功与否，凭证都会被移除——一次性使用。
    pub fn consume(&self, token: &str, path: &Path) -> bool {
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(grant) = map.remove(token) else {
            return false;
        };
        if unix_now() >= grant.expires_at {
            return false;
        }
        paths_match(&grant.canonical, path)
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 比较两个路径是否指向同一目录。
///
/// Windows 上大小写不敏感，且 `\\?\` verbatim 前缀可能只出现在一侧
/// （`canonicalize` 会加，用户输入的不会），比较前统一去掉。
fn paths_match(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| -> String {
        let text = p.to_string_lossy().replace('\\', "/");
        let text = text.strip_prefix("//?/").unwrap_or(&text).to_string();
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        }
    };
    norm(a) == norm(b)
}

/// 校验并规范化用户选中的目录。
///
/// 拒绝：不存在、不是目录、`canonicalize` 失败（权限/符号链接断裂）。
/// 符号链接会被解析到真实目标，因此授权的是目标目录而不是链接本身。
pub fn canonicalize_folder(path: &Path) -> Result<PathBuf> {
    if !path.exists() {
        return Err(AppError::InvalidArgument(format!(
            "Folder not found: {}",
            path.display()
        )));
    }
    if !path.is_dir() {
        return Err(AppError::InvalidArgument(format!(
            "Not a directory: {}",
            path.display()
        )));
    }
    std::fs::canonicalize(path)
        .map_err(|e| AppError::InvalidArgument(format!("Cannot resolve {}: {e}", path.display())))
}

/// 没有有效凭证时的拒绝理由。
const NOT_PICKED: &str = "Folder was not selected through the native picker";

/// 导入一个**尚未在图库里**的文件夹之前的校验，返回通过校验的规范化路径。
///
/// 凭证是用户选目录时针对当时规范化得到的路径签发的。从选目录到真正开始
/// 导入之间，这个位置可能已经被换成指向别处的链接，所以这里重新规范化一次
/// 再比对：解析结果必须与凭证绑定的路径相同。扫描、登记监听、写入
/// `watched_folders` 都用返回的这个路径。
///
/// 没有凭证、凭证过期或不匹配，一律拒绝；凭证无论成败都作废（一次性）。
pub fn authorize_new_folder(
    grants: &FolderGrants,
    folder: &Path,
    token: Option<&str>,
) -> Result<PathBuf> {
    let token = token.ok_or_else(|| AppError::InvalidArgument(NOT_PICKED.into()))?;
    let canonical = canonicalize_folder(folder)?;
    if grants.consume(token, &canonical) {
        Ok(canonical)
    } else {
        Err(AppError::InvalidArgument(NOT_PICKED.into()))
    }
}

/// 解析 `import_scan` 要扫描的目录，返回（用于扫描/监听的路径，写入
/// `watched_folders` 的路径字符串）。
///
/// 无论新路径还是已监听路径都重新 `canonicalize`：已监听的路径必须仍然解析到
/// 当初登记的那个目录；如果它被换成了指向别处的符号链接/联接点，解析结果不再
/// 匹配，就当作新路径要求用户重新选择（凭证绑定的也是原来的规范化路径，同样
/// 无法通过），不能顺着新目标扫描。
pub fn authorize_import_folder(
    grants: &FolderGrants,
    folder: &Path,
    token: Option<&str>,
    watched: &[String],
) -> Result<(PathBuf, String)> {
    let canonical = canonicalize_folder(folder)?;
    if let Some(existing) = watched
        .iter()
        .find(|path| paths_match(Path::new(path), &canonical))
    {
        return Ok((PathBuf::from(existing), existing.clone()));
    }
    let token = token.ok_or_else(|| AppError::InvalidArgument(NOT_PICKED.into()))?;
    if !grants.consume(token, &canonical) {
        return Err(AppError::InvalidArgument(NOT_PICKED.into()));
    }
    let text = canonical.to_string_lossy().into_owned();
    Ok((canonical, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_is_one_time() {
        let grants = FolderGrants::new();
        let dir = tempfile::tempdir().unwrap();
        let token = grants.issue(dir.path());
        assert!(grants.consume(&token, dir.path()));
        assert!(!grants.consume(&token, dir.path()), "凭证只能使用一次");
    }

    #[test]
    fn grant_is_bound_to_the_selected_path() {
        let grants = FolderGrants::new();
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let token = grants.issue(dir.path());
        assert!(
            !grants.consume(&token, other.path()),
            "凭证不能用于另一个目录"
        );
    }

    #[test]
    fn unknown_token_is_rejected() {
        let grants = FolderGrants::new();
        let dir = tempfile::tempdir().unwrap();
        assert!(!grants.consume("forged", dir.path()));
    }

    #[test]
    fn canonicalize_rejects_missing_and_non_directory() {
        let dir = tempfile::tempdir().unwrap();
        assert!(canonicalize_folder(&dir.path().join("nope")).is_err());

        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        assert!(canonicalize_folder(&file).is_err());
        assert!(canonicalize_folder(dir.path()).is_ok());
    }

    #[test]
    fn new_folder_needs_its_own_valid_token() {
        let grants = FolderGrants::new();
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(dir.path()).unwrap();

        // 没有凭证：拒绝。
        assert!(authorize_new_folder(&grants, dir.path(), None).is_err());

        // 凭证对应的就是这个目录：通过，并给出规范化路径。
        let token = grants.issue(&canonical);
        assert_eq!(
            authorize_new_folder(&grants, dir.path(), Some(&token)).unwrap(),
            canonical
        );
        // 凭证已经用过：再次导入同一个目录也要重新选。
        assert!(authorize_new_folder(&grants, dir.path(), Some(&token)).is_err());

        // 凭证对应别的目录，或者这个目录下面的子目录：拒绝。
        let token = grants.issue(other.path());
        assert!(authorize_new_folder(&grants, dir.path(), Some(&token)).is_err());
        let inner = dir.path().join("inner");
        std::fs::create_dir(&inner).unwrap();
        let token = grants.issue(&canonical);
        assert!(authorize_new_folder(&grants, &inner, Some(&token)).is_err());

        // 位置已经不存在：规范化失败，同样拒绝。
        let token = grants.issue(&canonical);
        assert!(authorize_new_folder(&grants, &dir.path().join("gone"), Some(&token)).is_err());
    }

    #[test]
    fn a_watched_folder_is_re_resolved_without_a_grant() {
        let grants = FolderGrants::new();
        let dir = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        let watched = vec![canonical.to_string_lossy().into_owned()];
        let (folder, path) = authorize_import_folder(&grants, dir.path(), None, &watched).unwrap();
        assert_eq!(path, watched[0]);
        assert_eq!(folder, PathBuf::from(&watched[0]));
    }

    #[cfg(unix)]
    #[test]
    fn a_watched_folder_retargeted_to_a_link_is_rejected() {
        let grants = FolderGrants::new();
        let base = tempfile::tempdir().unwrap();
        let watched_dir = base.path().join("watched");
        let elsewhere = base.path().join("elsewhere");
        std::fs::create_dir(&watched_dir).unwrap();
        std::fs::create_dir(&elsewhere).unwrap();
        let watched = vec![std::fs::canonicalize(&watched_dir)
            .unwrap()
            .to_string_lossy()
            .into_owned()];

        // 选中之后原目录被换成指向别处的链接：不再匹配已监听路径。
        std::fs::remove_dir(&watched_dir).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &watched_dir).unwrap();

        assert!(authorize_import_folder(&grants, &watched_dir, None, &watched).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_retargeted_after_picking_is_rejected() {
        let grants = FolderGrants::new();
        let base = tempfile::tempdir().unwrap();
        let picked = base.path().join("picked");
        let elsewhere = base.path().join("elsewhere");
        std::fs::create_dir(&picked).unwrap();
        std::fs::create_dir(&elsewhere).unwrap();

        // 用户选中的是 picked，凭证绑定它当时的规范化路径。
        let token = grants.issue(&std::fs::canonicalize(&picked).unwrap());
        // 选完之后这个位置被换成指向别处的链接。
        std::fs::remove_dir(&picked).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &picked).unwrap();

        // 凭证绑定的是原来的目录，不是链接指向的别处：拒绝。
        assert!(authorize_new_folder(&grants, &picked, Some(&token)).is_err());
    }
}
