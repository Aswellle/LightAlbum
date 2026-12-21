// src-tauri/src/scanner/walker.rs
//
// 递归文件遍历器
//
// 使用 ignore crate（比标准库 WalkDir 快 ~3x）：
//   - 自动跳过隐藏文件/目录（以 . 开头）
//   - 不尊重 .gitignore（照片库场景）
//   - 不跟随符号链接（避免循环）
//
// 性能：
//   每批 BATCH_SIZE（200）个文件，外层扫描循环可渐进式处理，
//   不需要等待全部遍历完成即可开始索引 + 发送进度事件。
//
// 错误：
//   读不了的目录和文件以 Err 交给调用方，不再只打一条日志就吞掉。扫描器
//   据此把扫描标记为不完整，并且不在读不了的目录之下判定“文件已消失”。

use crate::scanner::is_supported;
use ignore::WalkBuilder;
use std::fmt;
use std::path::{Path, PathBuf};

pub const BATCH_SIZE: usize = 200;

/// 遍历器产出的一项：一批文件，或者一个读不了的位置。
pub type WalkItem = std::result::Result<Vec<FileEntry>, WalkError>;

/// 单个文件的基础信息（不含 EXIF，EXIF 在后续步骤提取）
#[derive(Debug, Clone)]
pub struct FileEntry {
    /// 绝对路径
    pub path: PathBuf,
    /// 文件名（含扩展名）
    pub file_name: String,
    /// 文件大小（字节）
    pub file_size: u64,
    /// 文件最后修改时间（UTC）
    pub modified_at: chrono::DateTime<chrono::Utc>,
}

/// 遍历时读不了的目录或文件。
///
/// 以前这类错误只打一条 debug 日志就被丢掉：目录读不了时扫描照样“成功”，
/// 里面的照片随即被当成已从磁盘消失而标记为缺失。
#[derive(Debug, Clone)]
pub struct WalkError {
    /// 出错的路径；遍历器没有给出路径时为 None。
    pub path: Option<PathBuf>,
    /// 出错原因（不含路径）。
    pub message: String,
}

impl fmt::Display for WalkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(f, "{}: {}", path.display(), self.message),
            None => f.write_str(&self.message),
        }
    }
}

/// 递归文件遍历器
pub struct FileWalker {
    /// 每批输出的文件数（默认 200）
    pub batch_size: usize,
}

impl Default for FileWalker {
    fn default() -> Self {
        Self {
            batch_size: BATCH_SIZE,
        }
    }
}

impl FileWalker {
    /// 遍历一个或多个根目录，以批次迭代器方式返回支持的图片文件。
    ///
    /// 每个 `ignore::Walk` 自身拥有遍历状态，`Vec<Walk>` 不借用 `roots`；
    /// 因此可以边遍历边产出批次，不再先把整个目录树的路径 `collect()` 到内存。
    ///
    /// 读不了的位置产出 `Err(WalkError)`，遍历继续；错误与它所在位置的批次
    /// 先后顺序和目录遍历一致。
    pub fn walk(&self, roots: &[PathBuf]) -> impl Iterator<Item = WalkItem> {
        let batch_size = self.batch_size;

        let walks: Vec<ignore::Walk> = roots
            .iter()
            .map(|root| {
                WalkBuilder::new(root)
                    .hidden(true) // 跳过隐藏文件/目录（.DS_Store, thumbs.db 等）
                    .ignore(false) // 不读取 .ignore 文件：用户目录里可能存在别处工具留下的规则
                    .git_ignore(false) // 照片库不尊重 .gitignore
                    .git_global(false) // 不使用全局 gitignore
                    .git_exclude(false)
                    .follow_links(false) // 不跟随符号链接（防循环）
                    .same_file_system(false) // 跨挂载点也扫描（外置硬盘）
                    .build()
            })
            .collect();

        BatchIterator {
            inner: Box::new(walks.into_iter().flatten().filter_map(|result| {
                match result {
                    Ok(entry) => {
                        // 只处理文件（跳过目录）
                        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                            return None;
                        }
                        let path = entry.into_path();
                        is_supported(&path).then_some(Ok(path))
                    }
                    Err(e) => {
                        // 路径和原因分开给：扫描器按路径决定“哪些行不做缺失判定”，
                        // 原因原样报告给前端。
                        let (path, message) = split_error(&e);
                        Some(Err(WalkError { path, message }))
                    }
                }
            })),
            batch_size,
            pending_error: None,
        }
    }

    /// 统计目录下支持格式的文件总数（用于进度条 total 计算）
    /// 快速遍历，不读取文件元数据。
    pub fn count(roots: &[PathBuf]) -> u64 {
        let mut total = 0u64;
        for root in roots {
            let count = WalkBuilder::new(root)
                .hidden(true)
                .git_ignore(false)
                .follow_links(false)
                .build()
                .filter(|r| {
                    r.as_ref()
                        .map(|e| {
                            e.file_type().map(|ft| ft.is_file()).unwrap_or(false)
                                && is_supported(e.path())
                        })
                        .unwrap_or(false)
                })
                .count() as u64;
            total += count;
        }
        total
    }
}

// ─────────────────────────────────────────────────────────
//  BatchIterator — 内部批次迭代器
// ─────────────────────────────────────────────────────────

struct BatchIterator {
    inner: Box<dyn Iterator<Item = std::result::Result<PathBuf, WalkError>>>,
    batch_size: usize,
    /// 攒下来的错误：先把手里的批次交出去，下一个元素再交出它。
    pending_error: Option<WalkError>,
}

impl Iterator for BatchIterator {
    type Item = WalkItem;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(error) = self.pending_error.take() {
            return Some(Err(error));
        }

        let mut batch: Vec<FileEntry> = Vec::with_capacity(self.batch_size);
        while batch.len() < self.batch_size {
            let error = match self.inner.next() {
                None => break,
                Some(Err(error)) => error,
                Some(Ok(path)) => match build_entry(&path) {
                    Ok(entry) => {
                        batch.push(entry);
                        continue;
                    }
                    // 列目录和 stat 之间文件被改名或删除（临时文件常见）：
                    // 它已经不在了，不算读取失败。
                    Err(EntryError::Vanished) => {
                        tracing::debug!("Skipping {:?}: vanished during the walk", path);
                        continue;
                    }
                    Err(EntryError::Unreadable(message)) => WalkError {
                        path: Some(path),
                        message,
                    },
                },
            };
            if batch.is_empty() {
                return Some(Err(error));
            }
            self.pending_error = Some(error);
            break;
        }

        if batch.is_empty() {
            None
        } else {
            Some(Ok(batch))
        }
    }
}

// ─────────────────────────────────────────────────────────
//  错误路径
// ─────────────────────────────────────────────────────────

/// 把 `ignore::Error` 拆成（出错的路径，不含路径的原因）。
///
/// `ignore::Error` 不公开路径字段，只把它写进显示文本：`<路径>: <原因>`。
/// 原因文本可以单独取得，所以用它把路径从末尾剥出来。读目录失败的错误来自
/// `walkdir`，原因文本里还会再带一次路径（`IO error for operation on <路径>: <原因>`），
/// 这里一并去掉。不带路径的错误（纯粹的 I/O 错误、多条错误合并）返回 None。
fn split_error(error: &ignore::Error) -> (Option<PathBuf>, String) {
    let Some(reason) = error.io_error().map(|io| io.to_string()) else {
        return (None, error.to_string());
    };
    let text = error.to_string();
    let Some(path) = text
        .strip_suffix(&format!(": {reason}"))
        .filter(|path| !path.is_empty())
    else {
        return (None, reason);
    };
    let prefix = format!("IO error for operation on {path}: ");
    let message = reason.strip_prefix(&prefix).unwrap_or(&reason).to_string();
    (Some(PathBuf::from(path)), message)
}

// ─────────────────────────────────────────────────────────
//  文件元信息读取
// ─────────────────────────────────────────────────────────

/// 读取单个文件的元信息时出了什么状况。
enum EntryError {
    /// 文件在遍历过程中消失了。
    Vanished,
    /// 文件在，但读不到它的元信息（权限等）。
    Unreadable(String),
}

fn build_entry(path: &Path) -> std::result::Result<FileEntry, EntryError> {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(EntryError::Vanished),
        Err(e) => return Err(EntryError::Unreadable(e.to_string())),
    };

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();

    let modified_at: chrono::DateTime<chrono::Utc> = meta
        .modified()
        .map(Into::into)
        .unwrap_or_else(|_| chrono::Utc::now());

    Ok(FileEntry {
        path: path.to_path_buf(),
        file_name,
        file_size: meta.len(),
        modified_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walker() -> FileWalker {
        FileWalker { batch_size: 2 }
    }

    fn batches(roots: &[PathBuf]) -> (Vec<usize>, Vec<WalkError>) {
        let mut sizes = Vec::new();
        let mut errors = Vec::new();
        for batch in walker().walk(roots) {
            match batch {
                Ok(entries) => sizes.push(entries.len()),
                Err(e) => errors.push(e),
            }
        }
        (sizes, errors)
    }

    #[test]
    fn readable_tree_yields_only_file_batches() {
        let dir = tempfile::tempdir().unwrap();
        // 临时目录本身的名字以点开头（隐藏），所以另建一层当作根。
        let root = dir.path().join("tree");
        std::fs::create_dir(&root).unwrap();
        for name in ["a.jpg", "b.png", "notes.txt"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("c.jpg"), b"x").unwrap();

        let (sizes, errors) = batches(std::slice::from_ref(&root));

        // 3 个图片文件、每批 2 个；目录和 txt 不出现，也没有错误。
        assert_eq!(sizes, vec![2, 1]);
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn a_dot_ignore_file_does_not_hide_photos() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join(".ignore"), b"*.jpg\n").unwrap();
        std::fs::write(root.join("a.jpg"), b"x").unwrap();

        let (sizes, errors) = batches(std::slice::from_ref(&root));
        assert_eq!(sizes, vec![1]);
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn missing_root_is_reported_with_its_path_instead_of_an_empty_scan() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("offline-volume");

        let (sizes, errors) = batches(std::slice::from_ref(&missing));

        assert!(sizes.is_empty());
        assert_eq!(errors.len(), 1, "{errors:?}");
        // 扫描器靠这个路径判断“是扫描根本身读不到”，从而不做缺失判定。
        assert_eq!(errors[0].path, Some(missing));
        assert!(!errors[0].message.is_empty());
        assert!(
            !errors[0].message.contains("offline-volume"),
            "{}",
            errors[0]
        );
    }

    #[test]
    fn error_is_split_into_path_and_reason() {
        let path = PathBuf::from("/photos/locked");
        let io = |text: &str| std::io::Error::new(std::io::ErrorKind::PermissionDenied, text);
        let wrapped = |path: &Path, text: &str| ignore::Error::WithPath {
            path: path.to_path_buf(),
            err: Box::new(ignore::Error::Io(io(text))),
        };

        // 纯 I/O 错误没有路径可剥，不能把原因文本当成路径。
        let plain = ignore::Error::Io(io("denied"));
        assert_eq!(split_error(&plain), (None, "denied".to_string()));

        // 带路径的 I/O 错误：路径和原因分开。
        let tagged = wrapped(&path, "denied");
        assert_eq!(
            split_error(&tagged),
            (Some(path.clone()), "denied".to_string())
        );

        // 读目录失败的错误来自 walkdir：原因文本里还会再带一次路径，同样剥掉。
        let via_walkdir = wrapped(
            &path,
            "IO error for operation on /photos/locked: Access is denied. (os error 5)",
        );
        assert_eq!(
            split_error(&via_walkdir),
            (
                Some(path.clone()),
                "Access is denied. (os error 5)".to_string()
            )
        );

        // 外面再套一层深度：显示不变，结果也不变。
        let nested = ignore::Error::WithDepth {
            depth: 3,
            err: Box::new(via_walkdir),
        };
        assert_eq!(split_error(&nested).0, Some(path));
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_directory_is_reported_and_the_walk_continues() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        // 临时目录本身的名字以点开头（隐藏），所以另建一层当作根。
        let root = dir.path().join("tree");
        std::fs::create_dir(&root).unwrap();
        let locked = root.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(root.join("visible.jpg"), b"x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

        let result = batches(std::slice::from_ref(&root));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (sizes, errors) = result;

        // 以 root 运行时权限位不生效，读得了就不存在错误可报。
        if errors.is_empty() {
            assert_eq!(sizes, vec![1]);
            return;
        }
        assert!(sizes == vec![1] || sizes.is_empty(), "{sizes:?}");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].path, Some(locked.clone()));
    }
}
