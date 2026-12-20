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
// 运行时布局（sharp 0.35 起）：
//   sharp 可执行文件只打包了 JS。原生库在旁边的 sharp/node_modules/@img/ 下，由
//   NODE_PATH 指过去——sharp 按平台名 require("@img/sharp-<platform>/sharp.node")，这个
//   包名在运行时才拼出来，打包器跟不到，也不能内嵌进可执行文件。
//     {sidecar 可执行文件}
//     sharp/node_modules/@img/sharp-{platform}/lib/   ← .node 与 libvips 的动态库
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

/// 打包后的运行时所在的目录名（可执行文件旁边，与 tauri.conf.json 的 resources 映射一致）。
const RUNTIME_DIR: &str = "sharp";

/// `sharp` 运行时目录里供 `require` 用的那一层。
fn node_modules_of(sharp_dir: &Path) -> PathBuf {
    sharp_dir.join("node_modules")
}

/// 暂存目录里的 sharp 布局是否与源目录一致。
///
/// 比较两边各自可用的运行时（见 [`runtime_packages`]）。旧版本（sharp 0.32）的运行时是
/// `build/Release` 加版本化的 `vendor/`，没有平台包，这样的暂存目录必须被判定为过期
/// 并重拷——否则升级后的用户会一直带着一份新进程加载不了的运行时。
fn sharp_layout_matches(src: &Path, staged: &Path) -> bool {
    let packages = runtime_packages(src);
    !packages.is_empty() && packages == runtime_packages(staged)
}

/// 运行时目录 `sharp/node_modules/@img/` 下，当前平台上加载 sharp 所需的包。
///
/// 每个是 `<平台包>/<原生模块>+<libvips 动态库>`，两项都是相对 `@img/` 的路径，只列出
/// 缺了就加载不了的那一个文件：
///
/// - 原生模块：平台包 `@img/sharp-<platform>` 的 `lib/` 里恰好一个 `.node`。文件名带着
///   sharp 的版本（`sharp-win32-x64-0.35.6.node`），所以 sharp 升级后这里的结果会变，
///   旧的暂存目录随之被判定为过期。
/// - libvips：Windows 上它就在平台包自己的 `lib/` 里（`libvips-42.dll`）；Linux 与 macOS
///   上平台包里只有 `.node`，动态库在相邻的另一个包 `@img/sharp-libvips-<platform>` 的
///   `lib/` 里（`libvips-cpp.so.8.18.8` / `libvips-cpp.8.18.8.dylib`）。
///
/// 哪一项不满足，那个平台包就不算可用。返回值按包名排序。
fn runtime_packages(sharp_dir: &Path) -> Vec<String> {
    runtime_packages_for(sharp_dir, cfg!(windows))
}

/// [`runtime_packages`]，由调用方说明按哪种布局找 libvips：`windows_layout` 为真时在
/// 平台包自己的 `lib/` 里找，否则在相邻的 `@img/sharp-libvips-<platform>` 包里找。
/// 测试用它在任一台机器上覆盖两种平台。
fn runtime_packages_for(sharp_dir: &Path, windows_layout: bool) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let Ok(entries) = fs::read_dir(node_modules_of(sharp_dir).join("@img")) else {
        return found;
    };
    for entry in entries.flatten() {
        let package = entry.path();
        let Some(native) = only_file_with(&package.join("lib"), ".node") else {
            continue;
        };
        let Some(libvips) = libvips_library(&package, windows_layout) else {
            continue;
        };
        found.push(format!(
            "{}/{}+{}",
            package_file_name(&package),
            native,
            libvips
        ));
    }
    found.sort();
    found
}

/// 目录的最后一项名字；读不出来时为 `None`。
fn package_file_name(package: &Path) -> String {
    package
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `dir` 里恰好一个以 `suffix` 结尾的文件时，返回它的文件名。
fn only_file_with(dir: &Path, suffix: &str) -> Option<String> {
    let mut matches = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|file| file.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(suffix));
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

/// `dir` 里第一个动态库（`.dll`、`.so`、`.dylib`，可以带版本号）的文件名。
fn first_library_in(dir: &Path) -> Option<String> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|file| file.file_name().to_string_lossy().into_owned())
        .find(|name| {
            [".dll", ".so", ".dylib"]
                .iter()
                .any(|ext| name.ends_with(ext) || name.contains(&format!("{ext}.")))
        })
}

/// 平台包所需的 libvips 动态库，写成相对 `@img/` 的路径；找不到时为 `None`。
///
/// Windows 布局：与 `.node` 同在平台包的 `lib/` 里。其它平台：相邻的
/// `@img/sharp-libvips-<platform>/lib/`，`.node` 按自带的搜索路径找到它，所以两个包
/// 必须并排放着。
fn libvips_library(package: &Path, windows_layout: bool) -> Option<String> {
    let name = package_file_name(package);
    if windows_layout {
        return first_library_in(&package.join("lib")).map(|file| format!("{name}/lib/{file}"));
    }
    let libvips = format!("sharp-libvips-{}", name.strip_prefix("sharp-")?);
    first_library_in(&package.with_file_name(&libvips).join("lib"))
        .map(|file| format!("{libvips}/lib/{file}"))
}

/// 递归复制目录（sharp/node_modules/@img/sharp-<platform>/ 是多层目录）。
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

/// 可以启动的 sidecar，连同它加载原生库要用的 `sharp/` 目录。
struct Runtime {
    bin: PathBuf,
    sharp_dir: PathBuf,
}

/// 把 `NODE_PATH` 设成 `node_modules` 的绝对路径，后面接上调用方原来已有的值。
///
/// 追加而不是覆盖：从终端启动应用做开发时，用户自己设置的 `NODE_PATH` 不该被抹掉。
fn set_node_path(command: &mut Command, node_modules: &Path) {
    let separator = if cfg!(windows) { ';' } else { ':' };
    let added = node_modules.to_string_lossy().into_owned();
    let key = std::ffi::OsStr::new("NODE_PATH");
    let existing = command
        .get_envs()
        .find(|(name, _)| *name == key)
        .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()));
    let value = match existing {
        Some(existing) if !existing.is_empty() => format!("{existing}{separator}{added}"),
        _ => added,
    };
    command.env(key, value);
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
        let runtime = self.resolve_runtime(&bin_path)?;

        tracing::info!(
            "Spawning Sharp sidecar: {} (native modules under {})",
            runtime.bin.display(),
            node_modules_of(&runtime.sharp_dir).display()
        );

        let mut command = Command::new(&runtime.bin);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // sharp 从这里 require 它的平台包。pkg 打包后的进程只认 NODE_PATH 指向的磁盘
        // 目录，不会自己去可执行文件旁边找。
        set_node_path(&mut command, &node_modules_of(&runtime.sharp_dir));
        let mut child = command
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

    /// 返回可直接启动的 sidecar，连同它旁边（或暂存目录里）的 `sharp/` 目录。
    ///
    /// 如果 `sharp/` 已经在 sidecar 旁边（Windows 安装版、开发版），直接使用；
    /// 否则从 Tauri resources 找到 `sharp/`，把二进制和运行时一起暂存到
    /// `{data_dir}/sidecar-runtime/`，保证两者始终同级。
    ///
    /// 找不到可用的运行时直接报错。以前这一步不看运行时，进程启动后加载不了原生库、
    /// stdout 一行都不写，用户要等到请求超时才看到失败。
    fn resolve_runtime(&self, bin_path: &Path) -> Result<Runtime> {
        let bin_dir = bin_path.parent().unwrap_or_else(|| Path::new("."));
        let beside = bin_dir.join(RUNTIME_DIR);
        if !runtime_packages(&beside).is_empty() {
            return Ok(Runtime {
                bin: bin_path.to_path_buf(),
                sharp_dir: beside,
            });
        }

        let mut candidates = Vec::new();
        if let Some(resource_dir) = &self.resource_dir {
            candidates.push(resource_dir.join(RUNTIME_DIR));
            candidates.push(resource_dir.join("binaries").join(RUNTIME_DIR));
        }
        candidates.push(self.data_dir.join(RUNTIME_DIR));
        candidates.push(self.data_dir.join("binaries").join(RUNTIME_DIR));

        let Some(sharp_src) = candidates
            .into_iter()
            .find(|path| !runtime_packages(path).is_empty())
        else {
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
        let staged_sharp = stage_dir.join(RUNTIME_DIR);

        let src_len = fs::metadata(bin_path).map(|m| m.len()).unwrap_or(0);
        let staged_len = fs::metadata(&staged_bin).map(|m| m.len()).unwrap_or(0);
        // 除了二进制大小，还要确认暂存目录里的 sharp 与源是同一套平台包。旧版本留下的
        // 暂存目录（sharp 0.32 的 build/ + vendor/）即使二进制没变也必须重拷。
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

        Ok(Runtime {
            bin: staged_bin,
            sharp_dir: staged_sharp,
        })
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

    /// 在 `dir` 里造一个在两种平台上都算可用的运行时：
    ///
    /// - `@img/<package>/lib/<native>`，旁边再放一个 `libvips.dll`（Windows 布局）；
    /// - `@img/sharp-libvips-<platform>/lib/libvips-cpp.so.8.18.8`（其它平台）。
    ///
    /// `package` 形如 `sharp-win32-x64`。
    fn make_platform_package(dir: &Path, package: &str, native: &str) -> PathBuf {
        let lib = dir
            .join("node_modules")
            .join("@img")
            .join(package)
            .join("lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join(native), b"node").unwrap();
        fs::write(lib.join("libvips.dll"), b"dll").unwrap();
        make_libvips_package(dir, package);
        lib
    }

    /// 造 Linux / macOS 布局里的 libvips 包：`@img/sharp-libvips-<platform>/lib/`。
    fn make_libvips_package(dir: &Path, platform_package: &str) -> PathBuf {
        let lib = dir
            .join("node_modules")
            .join("@img")
            .join(format!(
                "sharp-libvips-{}",
                platform_package.strip_prefix("sharp-").unwrap()
            ))
            .join("lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("libvips-cpp.so.8.18.8"), b"so").unwrap();
        lib
    }

    #[test]
    fn a_platform_package_needs_its_native_module_and_its_libraries() {
        let root = tempfile::tempdir().unwrap();
        let sharp_dir = root.path().join("sharp");

        // 什么都没有。
        assert!(runtime_packages(&sharp_dir).is_empty());

        // 旧版本（sharp 0.32）的布局：build/Release 与 vendor/，没有平台包。
        fs::create_dir_all(sharp_dir.join("build/Release")).unwrap();
        fs::create_dir_all(sharp_dir.join("vendor/8.14.5/linux-x64/lib")).unwrap();
        fs::write(sharp_dir.join("build/Release/fake.node"), b"node").unwrap();
        fs::write(
            sharp_dir.join("vendor/8.14.5/linux-x64/lib/libvips.so"),
            b"so",
        )
        .unwrap();
        assert!(runtime_packages(&sharp_dir).is_empty());

        // 两种布局下，libvips 各在自己的位置才可用；缺了就加载不了。
        for windows_layout in [true, false] {
            let dir = root
                .path()
                .join(if windows_layout { "win" } else { "unix" });
            let lib = make_platform_package(&dir, "sharp-win32-x64", "sharp-win32-x64-0.35.6.node");
            let libvips = make_libvips_package(&dir, "sharp-win32-x64");
            let expected = if windows_layout {
                "sharp-win32-x64/sharp-win32-x64-0.35.6.node+sharp-win32-x64/lib/libvips.dll"
            } else {
                "sharp-win32-x64/sharp-win32-x64-0.35.6.node+sharp-libvips-win32-x64/lib/libvips-cpp.so.8.18.8"
            };
            assert_eq!(runtime_packages_for(&dir, windows_layout), [expected]);

            // 去掉这个布局下的 libvips：不可用。另一个布局的 libvips 还在，但不算数。
            if windows_layout {
                fs::remove_file(lib.join("libvips.dll")).unwrap();
            } else {
                fs::remove_file(libvips.join("libvips-cpp.so.8.18.8")).unwrap();
            }
            assert!(runtime_packages_for(&dir, windows_layout).is_empty());

            // 两个 .node：不知道该加载哪一个。
            fs::write(lib.join("sharp-win32-x64-0.35.7.node"), b"node").unwrap();
            fs::write(lib.join("libvips.dll"), b"dll").unwrap();
            fs::write(libvips.join("libvips-cpp.so.8.18.8"), b"so").unwrap();
            assert!(runtime_packages_for(&dir, windows_layout).is_empty());
        }
    }

    #[test]
    fn the_runtime_is_used_in_place_when_it_sits_beside_the_binary() {
        let root = tempfile::tempdir().unwrap();
        let bin_dir = root.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join("sharp-worker");
        fs::write(&bin, b"fake-binary").unwrap();
        make_platform_package(
            &bin_dir.join("sharp"),
            "sharp-fake",
            "sharp-fake-0.35.6.node",
        );

        let handle = SidecarHandle::new(root.path().join("data"));

        let runtime = handle.resolve_runtime(&bin).unwrap();
        assert_eq!(runtime.bin, bin);
        assert_eq!(runtime.sharp_dir, bin_dir.join("sharp"));
    }

    #[test]
    fn the_runtime_is_staged_from_the_resources_when_it_is_not_beside_the_binary() {
        // 安装版的 macOS / Linux：resources 不在可执行文件旁边。
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let bin_dir = root.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join("sharp-worker");
        fs::write(&bin, b"fake-binary").unwrap();

        let resources = root.path().join("resources");
        make_platform_package(
            &resources.join("sharp"),
            "sharp-fake",
            "sharp-fake-0.35.6.node",
        );

        let mut handle = SidecarHandle::new(data.clone());
        handle.set_resource_dir(resources);

        let runtime = handle.resolve_runtime(&bin).unwrap();
        let staged = data.join("sidecar-runtime");
        assert!(runtime.bin.starts_with(&staged));
        assert!(runtime.bin.exists());
        assert!(node_modules_of(&runtime.sharp_dir)
            .join("@img/sharp-fake/lib/sharp-fake-0.35.6.node")
            .exists());

        // 第二次解析复用暂存目录，不重复复制。
        let again = handle.resolve_runtime(&bin).unwrap();
        assert_eq!(runtime.bin, again.bin);
    }

    #[test]
    fn a_missing_runtime_is_an_error_instead_of_a_timeout() {
        let root = tempfile::tempdir().unwrap();
        let bin_dir = root.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join("sharp-worker");
        fs::write(&bin, b"fake-binary").unwrap();
        // 只有旧版本的 build/ + vendor/，没有平台包。
        fs::create_dir_all(bin_dir.join("sharp/build/Release")).unwrap();

        let handle = SidecarHandle::new(root.path().join("data"));
        assert!(handle.resolve_runtime(&bin).is_err());
    }

    #[test]
    fn a_stale_staged_runtime_is_replaced() {
        // 源里是当前的平台包，暂存目录里是旧版本（sharp 0.32 的 build/ + vendor/）
        // 留下的：必须重拷，否则升级后的用户会一直带着一份新进程加载不了的运行时。
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        make_platform_package(&src, "sharp-fake", "sharp-fake-0.35.6.node");

        let stale = root.path().join("stale");
        fs::create_dir_all(stale.join("build/Release")).unwrap();
        assert!(!sharp_layout_matches(&src, &stale));

        // 同一个包、原生模块的版本不同（sharp 升级了）：也要重拷。
        let other_version = root.path().join("other");
        make_platform_package(&other_version, "sharp-fake", "sharp-fake-0.34.0.node");
        assert!(!sharp_layout_matches(&src, &other_version));

        // 完全一致才复用。
        let same = root.path().join("same");
        make_platform_package(&same, "sharp-fake", "sharp-fake-0.35.6.node");
        assert!(sharp_layout_matches(&src, &same));
    }

    #[test]
    fn node_path_points_at_the_node_modules_of_the_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("sharp").join("node_modules");
        fs::create_dir_all(&modules).unwrap();

        let mut command = Command::new("unused");
        set_node_path(&mut command, &modules);

        assert_eq!(node_path_of(&command), modules.to_string_lossy());
    }

    #[test]
    fn node_path_keeps_what_the_caller_already_set() {
        let modules = Path::new("/app/sharp/node_modules");
        let separator = if cfg!(windows) { ';' } else { ':' };

        let mut command = Command::new("unused");
        command.env("NODE_PATH", "/somewhere/else");
        set_node_path(&mut command, modules);

        assert_eq!(
            node_path_of(&command),
            format!("/somewhere/else{separator}/app/sharp/node_modules")
        );
    }

    /// 进程环境里最终的 `NODE_PATH`。
    fn node_path_of(command: &Command) -> String {
        command
            .get_envs()
            .find(|(name, _)| *name == std::ffi::OsStr::new("NODE_PATH"))
            .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
            .expect("NODE_PATH is set")
    }
}
