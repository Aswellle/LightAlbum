// src-tauri/src/thumbnail/sidecar.rs
//
// Sharp Node.js Sidecar 进程管理
//
// 架构（对应架构文档 §1.3）：
//
//   Rust                       Node.js (sharp-worker)
//   ┌──────────────┐  stdin    ┌─────────────────────┐
//   │ SidecarHandle│ ────────→ │ readline JSON Lines  │
//   │              │  stdout   │                      │
//   │              │ ←──────── │ sharp.resize().webp()│
//   └──────────────┘           └─────────────────────┘
//
// 生命周期：
//   - 首次请求 HEIC/RAW 时按需启动（lazy spawn）
//   - 空闲 IDLE_TIMEOUT_SECS（30s）后自动终止：回收线程每 REAPER_INTERVAL 看一眼
//     （拿得到锁、也就是没有请求在进行时才检查），下一次请求到来时也会检查
//   - 进程崩溃时自动重启（下次请求时 re-spawn）
//   - 刚拉起来的进程在第一个请求上卡死或退出：重新拉起再试一次。已经正常回应过
//     请求的进程卡在某个请求上、或者被这个请求弄崩时不重试：同一个请求再来一次
//     多半还是这样，白等一个超时。进程照样杀掉，错误交给调用方
//
// 协议：
//   请求：{"cmd":"thumbnail","input":"/path","sizes":[200,600],"outputs":[...],"quality":85}\n
//   响应：{"ok":true}\n  或  {"ok":false,"error":"..."}\n

use crate::error::{AppError, Result};
use crate::thumbnail::ThumbSize;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

const IDLE_TIMEOUT_SECS: u64 = 30;

/// 空闲回收线程多久看一眼。
const REAPER_INTERVAL: Duration = Duration::from_secs(5);

/// 单次请求等待 sidecar 响应的上限。
///
/// 卡死的 sidecar 不会自己退出，而调用方（缩略图管线、导出）在整个请求期间
/// 持有 `SidecarHandle` 的互斥锁，没有超时就会把整条链路永久阻塞到应用重启。
const RESPONSE_TIMEOUT_SECS: u64 = 120;

/// 等待响应的三种结局（与 `recv_timeout` 一一对应，抽出来便于单测）。
#[derive(Debug, PartialEq, Eq)]
enum ResponseWait {
    Line(String),
    Timeout,
    Disconnected,
}

/// 一次请求没有完成的原因。
#[derive(Debug)]
enum SendFailure {
    /// 请求本身没送出去（管道已经断了）。与 sidecar 的死活无关，重试没有意义。
    Failed(AppError),
    /// sidecar 没有在期限内回应。进程已经杀掉。
    Unresponsive,
    /// sidecar 退出了。句柄已经清理。
    Exited,
}

impl SendFailure {
    fn io(what: &str, e: std::io::Error) -> Self {
        SendFailure::Failed(AppError::Sidecar(format!("{what}: {e}")))
    }

    /// 值不值得重新拉起再试一次：只有“进程是为这个请求刚拉起来的”才值得（见模块
    /// 头部的“生命周期”）。`served` 是这个进程已经回应过的请求数。
    fn retry_after(&self, served: u32) -> bool {
        match self {
            SendFailure::Failed(_) => false,
            SendFailure::Unresponsive | SendFailure::Exited => served == 0,
        }
    }

    /// 交给调用方的说法。
    fn into_error(self) -> AppError {
        match self {
            SendFailure::Failed(e) => e,
            SendFailure::Unresponsive => {
                AppError::Sidecar("图片处理服务无响应，已重启，请重试".into())
            }
            SendFailure::Exited => AppError::Sidecar("图片处理服务已退出，请重试".into()),
        }
    }
}

/// 从读线程通道等待一行响应；超时或进程退出都不会无限阻塞。
fn wait_for_response(rx: &Receiver<String>, timeout: Duration) -> ResponseWait {
    match rx.recv_timeout(timeout) {
        Ok(line) => ResponseWait::Line(line),
        Err(RecvTimeoutError::Timeout) => ResponseWait::Timeout,
        Err(RecvTimeoutError::Disconnected) => ResponseWait::Disconnected,
    }
}

/// 暂存目录里的 sharp 布局是否与源目录一致。
///
/// 只比较「是否存在版本化的 vendor 子目录」这一条：这正是 sharp.node 的
/// RPATH 依赖的层级。旧版本把 vendor 拍平成 `vendor/lib`，这样的暂存目录
/// 必须被判定为过期并重拷。
fn sharp_layout_matches(src: &Path, staged: &Path) -> bool {
    if !staged.is_dir() {
        return false;
    }
    // 源里有版本化 vendor，暂存里也必须有；反之亦然。
    has_versioned_vendor(src) == has_versioned_vendor(staged)
        && staged.join("build").join("Release").is_dir()
}

/// `sharp/vendor/<vips>/<platform>/lib` 是否存在。
fn has_versioned_vendor(sharp_dir: &Path) -> bool {
    let Ok(versions) = fs::read_dir(sharp_dir.join("vendor")) else {
        return false;
    };
    for version in versions.flatten() {
        if !version.path().is_dir() {
            continue;
        }
        let Ok(platforms) = fs::read_dir(version.path()) else {
            continue;
        };
        for platform in platforms.flatten() {
            if platform.path().join("lib").is_dir() {
                return true;
            }
        }
    }
    false
}

/// 递归复制目录（sharp/build/Release、sharp/vendor/<vips>/<platform>/ 都是多层目录）。
fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)
        .map_err(|e| AppError::Sidecar(format!("Failed to create {}: {e}", dst.display())))?;
    for entry in fs::read_dir(src)
        .map_err(|e| AppError::Sidecar(format!("Failed to read {}: {e}", src.display())))?
    {
        let entry =
            entry.map_err(|e| AppError::Sidecar(format!("Failed to read dir entry: {e}")))?;
        let file_type = entry
            .file_type()
            .map_err(|e| AppError::Sidecar(format!("Failed to stat dir entry: {e}")))?;
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target).map_err(|e| {
                AppError::Sidecar(format!("Failed to copy {}: {e}", entry.path().display()))
            })?;
        }
    }
    Ok(())
}

/// 动态解析 sidecar 二进制路径
///
/// 优先查找与可执行文件同目录的二进制，再 fallback 到 data_dir 同级。
fn sidecar_binary_path(data_dir: &Path) -> PathBuf {
    // 优先查找与可执行文件同目录的二进制
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            let candidate = exe_dir.join(if cfg!(windows) {
                "sharp-worker.exe"
            } else {
                "sharp-worker"
            });
            if candidate.exists() {
                return candidate;
            }
        }
    }
    // fallback: data_dir 同级
    data_dir.join(if cfg!(windows) {
        "sharp-worker.exe"
    } else {
        "sharp-worker"
    })
}

// ─────────────────────────────────────────────────────────
//  JSON Lines 协议类型
// ─────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
struct SidecarRequest {
    cmd: String,
    input: String,
    sizes: Vec<u32>,
    outputs: Vec<String>,
    quality: u8,
}

#[derive(Debug, Serialize)]
struct MetadataRequest {
    cmd: String,
    input: String,
}

/// export 命令请求（协议见 sidecar/handlers/export.js）
///
/// 注意：`max_dim` 在 JSON 协议中为 camelCase `maxDim`。
#[derive(Debug, Serialize)]
struct ExportRequest {
    cmd: String,
    src: String,
    dest: String,
    format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    quality: Option<u32>,
    #[serde(rename = "maxDim", skip_serializing_if = "Option::is_none")]
    max_dim: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct SidecarResponse {
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MetadataResponse {
    pub ok: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub orientation: Option<i32>,
    pub format: Option<String>,
    pub error: Option<String>,
}

/// export 命令响应：{ ok, path, width, height } / { ok:false, error }
#[derive(Debug, Deserialize)]
pub struct ExportResponse {
    pub ok: bool,
    pub path: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub error: Option<String>,
}

// ─────────────────────────────────────────────────────────
//  SidecarHandle
// ─────────────────────────────────────────────────────────

pub struct SidecarHandle {
    process: Option<Child>,
    stdin: Option<ChildStdin>,
    /// stdout 由独立线程逐行读取，请求方带超时等待，避免 read_line 永久阻塞。
    stdout_rx: Option<Receiver<String>>,
    last_used: Instant,
    /// 当前这个进程已经回应过的请求数：0 说明它是为手上这个请求刚拉起来的。
    served: u32,
    /// 应用数据目录（用于 sidecar 运行时暂存）
    data_dir: PathBuf,
    /// Tauri 资源目录（用于定位打包后的 sharp/ 运行时）
    resource_dir: Option<PathBuf>,
}

impl SidecarHandle {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            process: None,
            stdin: None,
            stdout_rx: None,
            last_used: Instant::now(),
            served: 0,
            data_dir,
            resource_dir: None,
        }
    }

    /// Tauri setup 阶段注入资源目录（安装版 macOS/Linux 的 sharp/ 在这里）。
    pub fn set_resource_dir(&mut self, resource_dir: PathBuf) {
        self.resource_dir = Some(resource_dir);
    }

    // ── 确保进程运行（懒加载 + 自动重启）──────────────
    fn ensure_running(&mut self) -> Result<()> {
        self.reap_idle();

        // 检查进程是否已退出（意外崩溃）
        if let Some(ref mut proc) = self.process {
            match proc.try_wait() {
                Ok(Some(status)) => {
                    tracing::warn!("Sharp sidecar exited unexpectedly: {status}");
                    self.process = None;
                    self.stdin = None;
                    self.stdout_rx = None;
                }
                Ok(None) => {} // 进程正常运行中
                Err(e) => {
                    tracing::warn!("Failed to check sidecar status: {e}");
                }
            }
        }

        if self.process.is_none() {
            self.spawn()?;
        }

        self.last_used = Instant::now();
        Ok(())
    }

    fn spawn(&mut self) -> Result<()> {
        let bin_path = sidecar_binary_path(&self.data_dir);

        if !bin_path.exists() {
            return Err(AppError::Sidecar(format!(
                "Sharp sidecar binary not found: {}. \
                 Run `cd sidecar && npm run build` to generate it.",
                bin_path.display()
            )));
        }

        // 安装版必须让 sharp/ 与 sidecar 可执行文件同目录：pkg 只内嵌 JS，
        // .node/.dll 需要从可执行文件旁边加载。Windows 的 resource_dir 与
        // exe 同目录；macOS/Linux 的 resources 在别处，因此这里按需把
        // sidecar + sharp/ 暂存到可写的数据目录后再启动。
        let run_path = self.resolve_runtime(&bin_path)?;

        tracing::info!("Spawning Sharp sidecar: {}", run_path.display());

        let mut child = Command::new(&run_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| AppError::Sidecar(format!("Failed to spawn sidecar: {e}")))?;

        // sidecar 的 stderr 不应静默丢弃：Sharp 原生库加载失败、OOM 等
        // 只会写 stderr，吞掉后用户只能看到超时/“转码失败”。
        if let Some(stderr) = child.stderr.take() {
            std::thread::spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines().map_while(std::result::Result::ok) {
                    tracing::warn!("[sharp-worker] {line}");
                }
            });
        }

        self.stdin = child.stdin.take();
        let raw_out: ChildStdout = child
            .stdout
            .take()
            .ok_or_else(|| AppError::Sidecar("No stdout from sidecar".into()))?;

        // 读取线程只负责把每一行转发给通道；进程退出时 read_line 返回 0 字节，
        // 线程随之结束、通道关闭，请求方的 recv 立即得到 Disconnected。
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::Builder::new()
            .name("sharp-worker-stdout".into())
            .spawn(move || {
                let mut reader = BufReader::new(raw_out);
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if tx.send(line).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
            .map_err(|e| AppError::Sidecar(format!("Failed to start sidecar reader: {e}")))?;

        self.stdout_rx = Some(rx);
        self.process = Some(child);
        self.served = 0;

        Ok(())
    }

    /// 返回可直接启动的 sidecar 路径。
    ///
    /// 如果 `sharp/` 已经在 sidecar 旁边（Windows 安装版、开发版），直接使用；
    /// 否则从 Tauri resources 找到 `sharp/`，把二进制和运行时一起暂存到
    /// `{data_dir}/sidecar-runtime/`，保证两者始终同级。
    fn resolve_runtime(&self, bin_path: &Path) -> Result<PathBuf> {
        let bin_dir = bin_path.parent().unwrap_or_else(|| Path::new("."));
        if bin_dir.join("sharp").is_dir() {
            return Ok(bin_path.to_path_buf());
        }

        let mut candidates = Vec::new();
        if let Some(resource_dir) = &self.resource_dir {
            candidates.push(resource_dir.join("sharp"));
            candidates.push(resource_dir.join("binaries").join("sharp"));
        }
        candidates.push(self.data_dir.join("sharp"));
        candidates.push(self.data_dir.join("binaries").join("sharp"));

        let Some(sharp_src) = candidates.into_iter().find(|path| path.is_dir()) else {
            return Err(AppError::Sidecar(format!(
                "Sharp runtime not found next to {} or in the app resources. \
                 Reinstall LightAlbum or rebuild the sidecar with `node scripts/bundle.js`.",
                bin_path.display()
            )));
        };

        let stage_dir = self.data_dir.join("sidecar-runtime");
        fs::create_dir_all(&stage_dir)
            .map_err(|e| AppError::Sidecar(format!("Failed to create sidecar runtime dir: {e}")))?;

        let file_name = bin_path
            .file_name()
            .ok_or_else(|| AppError::Sidecar("Invalid sidecar path".into()))?;
        let staged_bin = stage_dir.join(file_name);
        let staged_sharp = stage_dir.join("sharp");

        let src_len = fs::metadata(bin_path).map(|m| m.len()).unwrap_or(0);
        let staged_len = fs::metadata(&staged_bin).map(|m| m.len()).unwrap_or(0);
        // 除了二进制大小，还要确认暂存目录里的 sharp 布局与源一致。
        // 旧版本把 vendor 拍平到 `vendor/lib`，这类暂存目录即使二进制没变
        // 也必须重拷，否则升级后的用户会一直带着一个 Linux/macOS 上必然
        // 崩溃的运行时（原生模块的 RPATH 指向 vendor/<vips>/<plat>/lib）。
        let needs_copy = staged_len != src_len || !sharp_layout_matches(&sharp_src, &staged_sharp);

        if needs_copy {
            let _ = fs::remove_file(&staged_bin);
            let _ = fs::remove_dir_all(&staged_sharp);
            fs::copy(bin_path, &staged_bin)
                .map_err(|e| AppError::Sidecar(format!("Failed to stage sidecar binary: {e}")))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&staged_bin, fs::Permissions::from_mode(0o755));
            }
            copy_dir_all(&sharp_src, &staged_sharp)?;
            tracing::info!(
                "Staged Sharp sidecar runtime: {} + {}",
                staged_bin.display(),
                staged_sharp.display()
            );
        }

        Ok(staged_bin)
    }

    // ── 发送请求并读取响应 ──────────────────────────────
    fn send_recv(&mut self, json: &str) -> std::result::Result<String, SendFailure> {
        // 写入请求（以 \n 结尾）
        if let Some(ref mut stdin) = self.stdin {
            stdin
                .write_all(json.as_bytes())
                .map_err(|e| SendFailure::io("Write to sidecar failed", e))?;
            stdin
                .write_all(b"\n")
                .map_err(|e| SendFailure::io("Write newline failed", e))?;
            stdin
                .flush()
                .map_err(|e| SendFailure::io("Flush to sidecar failed", e))?;
        } else {
            return Err(SendFailure::Failed(AppError::Sidecar(
                "Sidecar stdin not available".into(),
            )));
        }

        // 带超时等待响应行：sidecar 卡死时杀掉进程，让下一次请求重新拉起。
        let Some(ref rx) = self.stdout_rx else {
            return Err(SendFailure::Failed(AppError::Sidecar(
                "Sidecar stdout not available".into(),
            )));
        };

        match wait_for_response(rx, Duration::from_secs(RESPONSE_TIMEOUT_SECS)) {
            ResponseWait::Line(line) => {
                self.served += 1;
                Ok(line)
            }
            ResponseWait::Timeout => {
                tracing::error!(
                    "Sharp sidecar did not answer within {RESPONSE_TIMEOUT_SECS}s — terminating"
                );
                self.kill();
                Err(SendFailure::Unresponsive)
            }
            ResponseWait::Disconnected => {
                // 进程已退出：清理句柄，让下一次请求重新启动。
                self.kill();
                Err(SendFailure::Exited)
            }
        }
    }

    /// 发一个请求并等响应。sidecar 卡死或退出时按模块头部的“生命周期”决定要不要重新
    /// 拉起再试一次。请求都是幂等的（按路径覆盖写文件），重试没有副作用。
    fn exchange(&mut self, json: &str) -> Result<String> {
        let failure = match self.send_recv(json) {
            Ok(line) => return Ok(line),
            Err(failure) => failure,
        };
        if !failure.retry_after(self.served) {
            return Err(failure.into_error());
        }
        tracing::warn!("Sharp sidecar {failure:?} on its first request; retrying it once");
        self.ensure_running()?;
        self.send_recv(json).map_err(SendFailure::into_error)
    }

    // ── 公开接口 ─────────────────────────────────────────

    /// 请求生成缩略图
    ///
    /// # 参数
    /// - `source`       源图片路径
    /// - `sizes`        需要生成的尺寸列表
    /// - `output_paths` 各尺寸对应的输出路径
    /// - `quality`      WEBP 质量 0-100
    pub fn request_thumbnails(
        &mut self,
        source: &Path,
        sizes: &[ThumbSize],
        output_paths: &[PathBuf],
        quality: u8,
    ) -> Result<SidecarResponse> {
        self.ensure_running()?;

        let req = SidecarRequest {
            cmd: "thumbnail".into(),
            input: source.to_string_lossy().into_owned(),
            sizes: sizes.iter().map(|s| s.pixels()).collect(),
            outputs: output_paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            quality,
        };

        let json = serde_json::to_string(&req)?;
        let resp_line = self.exchange(&json)?;

        if resp_line.trim().is_empty() {
            return Err(AppError::Sidecar("Empty response from sidecar".into()));
        }

        serde_json::from_str(resp_line.trim())
            .map_err(|e| AppError::Sidecar(format!("Invalid JSON response: {e}")))
    }

    /// 请求读取图片元数据（宽高/方向/格式）
    pub fn request_metadata(&mut self, source: &Path) -> Result<MetadataResponse> {
        self.ensure_running()?;

        let req = MetadataRequest {
            cmd: "metadata".into(),
            input: source.to_string_lossy().into_owned(),
        };

        let json = serde_json::to_string(&req)?;
        let resp_line = self.exchange(&json)?;

        if resp_line.trim().is_empty() {
            return Err(AppError::Sidecar("Empty metadata response".into()));
        }

        serde_json::from_str(resp_line.trim())
            .map_err(|e| AppError::Sidecar(format!("Invalid metadata JSON: {e}")))
    }

    /// 请求导出（转码）单张图片为 JPEG / PNG
    ///
    /// HEIC / RAW 的解码全部由 sidecar 内部的 Sharp/libvips 完成，
    /// 与缩略图、预览共用同一条解码路径。
    ///
    /// # 参数
    /// - `source`   源图片路径（HEIC / RAW / 任意 Sharp 可读格式）
    /// - `dest`     目标文件绝对路径（父目录须已存在）
    /// - `format`   `"jpeg"` | `"png"`
    /// - `quality`  JPEG 质量 1-100（None → 侧车默认 90）
    /// - `max_dim`  最长边上限（None → 保持原尺寸；不放大）
    pub fn request_export(
        &mut self,
        source: &Path,
        dest: &Path,
        format: &str,
        quality: Option<u32>,
        max_dim: Option<u32>,
    ) -> Result<ExportResponse> {
        self.ensure_running()?;

        let req = ExportRequest {
            cmd: "export".into(),
            src: source.to_string_lossy().into_owned(),
            dest: dest.to_string_lossy().into_owned(),
            format: format.to_string(),
            quality,
            max_dim,
        };

        let json = serde_json::to_string(&req)?;
        let resp_line = self.exchange(&json)?;

        if resp_line.trim().is_empty() {
            return Err(AppError::Sidecar("Empty export response".into()));
        }

        serde_json::from_str(resp_line.trim())
            .map_err(|e| AppError::Sidecar(format!("Invalid export JSON: {e}")))
    }

    /// 空闲超过 [`IDLE_TIMEOUT_SECS`] 就结束 sidecar；返回有没有结束它。
    ///
    /// 回收线程在拿得到锁的时候（没有请求在进行）调用它；`ensure_running` 也调用它。
    pub fn reap_idle(&mut self) -> bool {
        if self.process.is_none()
            || self.last_used.elapsed() < Duration::from_secs(IDLE_TIMEOUT_SECS)
        {
            return false;
        }
        tracing::info!("Sharp sidecar idle timeout — terminating");
        self.kill();
        true
    }

    pub fn kill(&mut self) {
        if let Some(ref mut proc) = self.process {
            let _ = proc.kill();
            let _ = proc.wait();
        }
        self.process = None;
        self.stdin = None;
        self.stdout_rx = None;
        tracing::debug!("Sharp sidecar terminated");
    }
}

impl Drop for SidecarHandle {
    fn drop(&mut self) {
        self.kill();
    }
}

/// 空闲回收线程：每 [`REAPER_INTERVAL`] 看一眼，拿得到锁（没有请求在进行）才检查。
/// 随进程结束，不需要单独停。
pub fn spawn_reaper(handle: Arc<Mutex<SidecarHandle>>) {
    let started = std::thread::Builder::new()
        .name("sidecar-reaper".into())
        .spawn(move || loop {
            std::thread::sleep(REAPER_INTERVAL);
            let _ = match handle.try_lock() {
                Ok(mut guard) => guard.reap_idle(),
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner().reap_idle(),
                Err(TryLockError::WouldBlock) => false,
            };
        });
    if let Err(e) = started {
        tracing::warn!("Failed to start the sidecar reaper: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 只有“进程是为这个请求刚拉起来的”才重试；请求本身没送出去时不重试。
    #[test]
    fn only_a_failure_on_a_fresh_process_is_retried() {
        assert!(SendFailure::Unresponsive.retry_after(0));
        assert!(SendFailure::Exited.retry_after(0));
        assert!(!SendFailure::Unresponsive.retry_after(1));
        assert!(!SendFailure::Exited.retry_after(40));
        let broken_pipe = SendFailure::io("Write to sidecar failed", std::io::Error::other("x"));
        assert!(!broken_pipe.retry_after(0), "the request itself failed");
    }

    /// 一个不会自己退出的子进程，冒充 sidecar。
    fn sleeper() -> Child {
        if cfg!(windows) {
            Command::new("cmd.exe")
                .args(["/C", "ping -n 60 127.0.0.1"])
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        } else {
            Command::new("sleep")
                .arg("60")
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        }
    }

    /// 刚用过的进程不动；空闲超过时限的结束掉。
    #[test]
    fn an_idle_sidecar_is_reaped_and_a_busy_one_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut handle = SidecarHandle::new(dir.path().to_path_buf());
        assert!(!handle.reap_idle(), "nothing is running");

        handle.process = Some(sleeper());
        assert!(!handle.reap_idle(), "just used: left alone");

        handle.last_used = Instant::now() - Duration::from_secs(IDLE_TIMEOUT_SECS + 1);
        assert!(handle.reap_idle());
        assert!(handle.process.is_none());
    }

    #[test]
    fn wait_for_response_returns_line_when_sidecar_answers() {
        let (tx, rx) = mpsc::channel::<String>();
        tx.send("{\"ok\":true}".to_string()).unwrap();

        assert_eq!(
            wait_for_response(&rx, Duration::from_secs(1)),
            ResponseWait::Line("{\"ok\":true}".to_string())
        );
    }

    #[test]
    fn wait_for_response_times_out_instead_of_blocking_forever() {
        // 发送端保持存活但永不发送：模拟 sidecar 卡死。
        let (_tx, rx) = mpsc::channel::<String>();

        assert_eq!(
            wait_for_response(&rx, Duration::from_millis(20)),
            ResponseWait::Timeout
        );
    }

    #[test]
    fn wait_for_response_reports_disconnect_when_sidecar_exits() {
        let (tx, rx) = mpsc::channel::<String>();
        drop(tx);

        assert_eq!(
            wait_for_response(&rx, Duration::from_secs(1)),
            ResponseWait::Disconnected
        );
    }

    #[test]
    fn stages_sharp_runtime_beside_binary() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        fs::create_dir_all(&data).unwrap();

        let bin_dir = root.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join(if cfg!(windows) {
            "sharp-worker.exe"
        } else {
            "sharp-worker"
        });
        fs::write(&bin, b"fake-binary").unwrap();

        let resources = root.path().join("resources");
        fs::create_dir_all(resources.join("sharp/build/Release")).unwrap();
        fs::write(resources.join("sharp/build/Release/fake.node"), b"node").unwrap();

        let mut handle = SidecarHandle::new(data.clone());
        handle.set_resource_dir(resources);

        let run_path = handle.resolve_runtime(&bin).unwrap();
        assert!(run_path.starts_with(data.join("sidecar-runtime")));
        assert!(run_path.exists());
        assert!(data
            .join("sidecar-runtime/sharp/build/Release/fake.node")
            .exists());

        // 第二次解析复用暂存目录，不重复复制。
        let run_path_again = handle.resolve_runtime(&bin).unwrap();
        assert_eq!(run_path, run_path_again);
    }

    #[test]
    fn versioned_vendor_layout_is_detected() {
        let root = tempfile::tempdir().unwrap();
        let sharp_dir = root.path().join("sharp");
        fs::create_dir_all(sharp_dir.join("vendor/8.14.5/linux-x64/lib")).unwrap();
        fs::create_dir_all(sharp_dir.join("build/Release")).unwrap();

        assert!(has_versioned_vendor(&sharp_dir));

        // 拍平布局（旧版本产物）不算版本化布局。
        let flat = root.path().join("flat");
        fs::create_dir_all(flat.join("vendor/lib")).unwrap();
        fs::create_dir_all(flat.join("build/Release")).unwrap();
        assert!(!has_versioned_vendor(&flat));
    }

    #[test]
    fn flattened_vendor_layout_forces_a_restage() {
        // 源是版本化布局，暂存目录是旧版本拍平出来的：必须判定为不一致，
        // 否则升级后的用户会一直带着一个 Linux/macOS 上必然崩溃的运行时。
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        fs::create_dir_all(src.join("vendor/8.14.5/linux-x64/lib")).unwrap();
        fs::create_dir_all(src.join("build/Release")).unwrap();

        let staged = root.path().join("staged");
        fs::create_dir_all(staged.join("vendor/lib")).unwrap();
        fs::create_dir_all(staged.join("build/Release")).unwrap();

        assert!(!sharp_layout_matches(&src, &staged));

        // 布局一致时才复用。
        let staged_ok = root.path().join("staged-ok");
        fs::create_dir_all(staged_ok.join("vendor/8.14.5/linux-x64/lib")).unwrap();
        fs::create_dir_all(staged_ok.join("build/Release")).unwrap();
        assert!(sharp_layout_matches(&src, &staged_ok));
    }
}
