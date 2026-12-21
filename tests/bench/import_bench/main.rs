//! import_bench — 真实文件集上的导入、缩略图与 watcher 基准。
//!
//! 运行（在 `src-tauri` 下）：
//!
//! ```text
//! cargo bench --bench import_bench -- <mode> [--dir <数据集根目录>] [选项]
//! ```
//!
//! 调用的是生产代码本身（`run_scan`、watcher 消费循环 `consumer::run`、缩略图流水线），
//! 只把事件出口换成内存实现。每次调用执行一个模式；峰值 RSS 是进程级计数，
//! 需要独立峰值时每个模式单独起一个进程。模式与选项见 `--help`。
//!
//! 功能验证可以走 dev profile，复用 `cargo test` 已编译的产物：
//!
//! ```text
//! cargo bench --profile dev --bench import_bench -- <mode> ...
//! ```

mod dataset;
mod metrics;
mod support;

use light_album_lib::db::photo::{self, NewPhoto};
use light_album_lib::metadata::{exif, hasher};
use light_album_lib::ocr::scheduler::OcrRuntime;
use light_album_lib::scanner::budget::{default_threads, ReadBudget, DEFAULT_READ_PERMITS};
use light_album_lib::scanner::consumer::{self, ConsumerStats, WatchContext};
use light_album_lib::scanner::differ;
use light_album_lib::scanner::walker::{FileEntry, FileWalker, BATCH_SIZE};
use light_album_lib::scanner::watcher::{create_watcher, unwatch_folder, watch_folder};
use light_album_lib::state::{ScanControl, ScanStatus};
use light_album_lib::thumbnail::pipeline::{self, ThumbnailPipeline};
use light_album_lib::thumbnail::sidecar::SidecarHandle;
use light_album_lib::thumbnail::{cache, encoder, raw_preview, ThumbSize};
use metrics::{measure, Delta};
use rusqlite::Connection;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use support::CountingSink;

/// 与 `thumbnail::pipeline` 使用的 WEBP 质量相同。
const WEBP_QUALITY: u8 = 85;

/// watcher 场景等待数据库收敛的上限。
const WATCH_TIMEOUT: Duration = Duration::from_secs(300);

/// 还没有 S / M 缩略图、且值得生成的行（空哈希的行 pipeline 会直接跳过）。
const PENDING_WHERE: &str =
    "is_deleted = 0 AND file_hash != '' AND (thumbnail_s IS NULL OR thumbnail_m IS NULL)";

/// `large` 模式的大文件序号从哪里开始：远在普通文件的序号之外，不会撞名。
const LARGE_FIRST: usize = 10_000_000;

const HELP: &str = "\
模式
  generate            生成文件集（其它模式缺文件集时会自动生成）
  stages              单线程阶段分解：遍历 / 完整读取 / EXIF / 尺寸 / 哈希 / 写库 / 差异 / 缺失 / 缩略图
  cold                空库导入
  noop                无变化重扫
  modify   [--pct P]  改写 P% 文件内容后重扫（重复运行请递增 --generation）
  touch    [--pct P]  只改 P% 文件的 mtime 后重扫
  churn    [--pct P]  新增 / 删除 / 改名各 P% 后重扫
  large    [--large-files N] [--large-mb N]  追加 N 个大文件后重扫（扫完即删；之后的 noop 会把它们记成缺失）
  perm     [--n N]  数据集里放一个读不了的目录：扫描是否报错并继续、是否误标缺失
  thumbs   [--workers N]  用真实缩略图流水线为整个库生成 S + M
  watch-register      只测 watch() 的注册耗时
  watch-burst N       突发创建 N 个文件后的同步覆盖率
  watch-overflow N    8 个线程同时高速创建 N 个文件
  watch-rename N      改名 N 个已索引文件
  watch-delete N      删除 N 个已索引文件
  watch-modify N      原地改写 N 个已索引文件的内容
  watch-saveas N      写临时文件后改名覆盖 N 个已索引文件
  watch-slowwrite     边写边读：慢速写入一个大文件期间入库的状态（--large-files 为试验次数）
  exif-probe --file <路径>  用生产的解析器读取一个文件并打印结果
  webp     [--n N]  WebP 编码器的 method 0–6 各自的耗时、体积与失真（S + M 缩略图）

选项
  --dir <路径>      数据集根目录（默认 target/la-bench/<count>_<宽>x<高>）
  --count N         文件数（默认 10000）
  --res WxH         生成图像的分辨率（默认 800x600）
  --depth N         在年 / 月 / 日之前再嵌 N 层目录（默认 0；30 层会超过 MAX_PATH）
  --samples <目录>  真实样本目录（HEIC / AVIF / RAW），每 20 张替换 1 张
  --n N             stages 的取样数 / watch 模式的文件数（默认 1000）
  --pct P           变更比例（默认 1.0）
  --workers N       thumbs 的常规格式线程数（默认与生产一致）
  --scan-threads N  导入 / 对账读取文件的线程数（默认与生产一致：逻辑核数 − 2）
  --scan-reads N    同时读取的文件数（默认与生产一致：4）
  --large-files N   大文件模式的文件数（默认 4；与大小的乘积上限 64 GB）
  --large-mb N      大文件 / watch-slowwrite 每个文件的大小，MB（默认 200）
  --timeout-secs N  等待上限（默认 900）
  --json            输出单行 JSON
";

type BenchResult<T> = Result<T, String>;

// ─────────────────────────────────────────────────────────
//  参数
// ─────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Args {
    mode: String,
    dir: Option<PathBuf>,
    file: Option<PathBuf>,
    count: usize,
    width: u32,
    height: u32,
    depth: usize,
    samples: Option<PathBuf>,
    pct: f64,
    n: usize,
    workers: usize,
    scan_threads: Option<usize>,
    scan_reads: Option<usize>,
    generation: u32,
    large_files: usize,
    large_mb: u64,
    timeout: Duration,
    json: bool,
}

/// 取出选项的值。
fn take<I: Iterator<Item = String>>(raw: &mut I, option: &str) -> BenchResult<String> {
    raw.next().ok_or_else(|| format!("{option} needs a value"))
}

/// 取出选项的值并解析成数字。
fn take_number<I: Iterator<Item = String>, T: std::str::FromStr>(
    raw: &mut I,
    option: &str,
) -> BenchResult<T> {
    let text = take(raw, option)?;
    text.trim()
        .parse()
        .map_err(|_| format!("{option} expects a number, got {text:?}"))
}

impl Args {
    fn parse() -> BenchResult<Args> {
        let mut args = Args {
            mode: String::new(),
            dir: None,
            file: None,
            count: 10_000,
            width: 800,
            height: 600,
            depth: 0,
            samples: None,
            pct: 1.0,
            n: 1000,
            workers: 0,
            scan_threads: None,
            scan_reads: None,
            generation: 1,
            large_files: 4,
            large_mb: 200,
            timeout: Duration::from_secs(900),
            json: false,
        };
        let mut raw = std::env::args().skip(1);
        while let Some(arg) = raw.next() {
            match arg.as_str() {
                "--dir" => args.dir = Some(PathBuf::from(take(&mut raw, "--dir")?)),
                "--file" => args.file = Some(PathBuf::from(take(&mut raw, "--file")?)),
                "--count" => args.count = take_number(&mut raw, "--count")?,
                "--res" => {
                    let res = take(&mut raw, "--res")?;
                    let (w, h) = res
                        .trim()
                        .split_once('x')
                        .ok_or("--res expects <width>x<height>")?;
                    args.width = w.trim().parse().map_err(|e| format!("--res width: {e}"))?;
                    args.height = h.trim().parse().map_err(|e| format!("--res height: {e}"))?;
                }
                "--samples" => args.samples = Some(PathBuf::from(take(&mut raw, "--samples")?)),
                "--depth" => args.depth = take_number(&mut raw, "--depth")?,
                "--pct" => args.pct = take_number(&mut raw, "--pct")?,
                "--n" => args.n = take_number(&mut raw, "--n")?,
                "--workers" => args.workers = take_number(&mut raw, "--workers")?,
                "--scan-threads" => {
                    args.scan_threads = Some(take_number(&mut raw, "--scan-threads")?);
                }
                "--scan-reads" => args.scan_reads = Some(take_number(&mut raw, "--scan-reads")?),
                "--generation" => args.generation = take_number(&mut raw, "--generation")?,
                "--large-files" => args.large_files = take_number(&mut raw, "--large-files")?,
                "--large-mb" => args.large_mb = take_number(&mut raw, "--large-mb")?,
                "--timeout-secs" => {
                    args.timeout = Duration::from_secs(take_number(&mut raw, "--timeout-secs")?);
                }
                "--json" => args.json = true,
                // `cargo bench` 会给基准二进制追加 `--bench`（libtest / criterion 的
                // 标志），对本程序没有意义。
                "--bench" => {}
                "--help" | "-h" => args.mode = "help".into(),
                other if !other.starts_with("--") && args.mode.is_empty() => {
                    args.mode = other.to_string();
                }
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        if args.count == 0 || args.n == 0 {
            return Err("--count and --n must be > 0".into());
        }
        if !(0.0..=100.0).contains(&args.pct) || args.pct == 0.0 {
            return Err("--pct must be in (0, 100]".into());
        }
        // 大文件模式会一次性写满磁盘：默认只写 4 × 200 MB，总量有上限。
        if args.large_files == 0 || args.large_files as u64 * args.large_mb > 64 * 1024 {
            return Err("--large-files x --large-mb must be in (0, 65536] MB".into());
        }
        Ok(args)
    }

    fn dataset_dir(&self) -> PathBuf {
        match &self.dir {
            Some(dir) => dir.clone(),
            None => {
                let mut name = format!("{}_{}x{}", self.count, self.width, self.height);
                if self.depth > 0 {
                    name.push_str(&format!("_d{}", self.depth));
                }
                Path::new("target/la-bench").join(name)
            }
        }
    }

    fn spec(&self) -> dataset::Spec {
        dataset::Spec::new(
            self.dataset_dir(),
            self.count,
            self.width,
            self.height,
            self.depth,
            self.samples.clone(),
        )
    }
}

// ─────────────────────────────────────────────────────────
//  报告
// ─────────────────────────────────────────────────────────

struct Report {
    values: serde_json::Map<String, serde_json::Value>,
    rows: Vec<(String, String)>,
}

impl Report {
    fn new(mode: &str) -> Report {
        let mut report = Report {
            values: serde_json::Map::new(),
            rows: Vec::new(),
        };
        report.add("mode", mode, mode);
        report
    }

    fn add(
        &mut self,
        key: &str,
        value: impl Into<serde_json::Value>,
        display: impl std::fmt::Display,
    ) {
        self.values.insert(key.to_string(), value.into());
        self.rows.push((key.to_string(), display.to_string()));
    }

    fn secs(&mut self, key: &str, duration: Duration) {
        self.add(
            key,
            duration.as_secs_f64(),
            format!("{:.3} s", duration.as_secs_f64()),
        );
    }

    /// 保留一位小数的比率（JSON 与显示一致）。
    fn rate(&mut self, key: &str, value: f64, unit: &str) {
        let rounded = (value * 10.0).round() / 10.0;
        self.add(key, rounded, format!("{rounded:.1} {unit}"));
    }

    fn add_delta(&mut self, delta: &Delta) {
        self.secs("wall", delta.wall);
        self.add(
            "cpu_user_s",
            delta.user.as_secs_f64(),
            format!("{:.2} s", delta.user.as_secs_f64()),
        );
        self.add(
            "cpu_kernel_s",
            delta.kernel.as_secs_f64(),
            format!("{:.2} s", delta.kernel.as_secs_f64()),
        );
        self.rate("avg_cores", delta.avg_cores(), "");
        self.add(
            "read_mb",
            (delta.read_bytes as f64 / 1_048_576.0).round() as u64,
            format!(
                "{:.0} MB ({} ops)",
                delta.read_bytes as f64 / 1_048_576.0,
                delta.read_ops
            ),
        );
        self.add(
            "write_mb",
            (delta.write_bytes as f64 / 1_048_576.0).round() as u64,
            format!("{:.0} MB", delta.write_bytes as f64 / 1_048_576.0),
        );
        self.add(
            "peak_rss_mb",
            (delta.process_peak_rss_bytes as f64 / 1_048_576.0).round() as u64,
            format!(
                "{:.0} MB (delta {:+.0})",
                delta.process_peak_rss_bytes as f64 / 1_048_576.0,
                delta.rss_delta_bytes as f64 / 1_048_576.0
            ),
        );
    }

    /// `files` / `bytes` 是这段代码实际处理的数量，不是数据集总量。
    fn add_throughput(&mut self, files: u64, bytes: u64, delta: &Delta) {
        let wall = delta.wall.as_secs_f64().max(1e-9);
        self.rate("files_per_sec", files as f64 / wall, "/ s");
        self.rate("mb_per_sec", delta.mb_per_sec(bytes), "MB/s");
    }

    fn print(&self, json: bool) {
        if json {
            println!("{}", serde_json::Value::Object(self.values.clone()));
            return;
        }
        let width = self
            .rows
            .iter()
            .map(|(key, _)| key.len())
            .max()
            .unwrap_or(0);
        for (key, value) in &self.rows {
            println!("{key:<width$}  {value}");
        }
    }
}

// ─────────────────────────────────────────────────────────
//  公共片段
// ─────────────────────────────────────────────────────────

fn ensure_dataset(args: &Args) -> BenchResult<dataset::GeneratedStats> {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    dataset::ensure(&args.spec(), threads).map_err(|e| format!("dataset: {e}"))
}

/// 与 `folder_grant::canonicalize_folder` 相同：生产环境入库的就是这个形式
/// （Windows 上带 `\\?\` 前缀）。
fn canonical_text(path: &Path) -> BenchResult<String> {
    let canonical = fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(canonical.to_string_lossy().into_owned())
}

/// `--scan-threads` / `--scan-reads` 给了的时候，用它代替生产环境的共享读取预算。
static SCAN_BUDGET: OnceLock<ReadBudget> = OnceLock::new();

/// 这次运行实际生效的读取预算（线程数，读取并发）。
fn scan_budget_numbers() -> (usize, usize) {
    match SCAN_BUDGET.get() {
        Some(budget) => (budget.threads(), budget.read_permits()),
        None => {
            let budget = ReadBudget::shared();
            (budget.threads(), budget.read_permits())
        }
    }
}

/// 在调用线程上同步执行生产环境的 `run_scan`，返回资源差值。
fn run_scan(pool: support::DbPool, sink: &CountingSink, root: &str) -> Delta {
    let scan_status = Arc::new(Mutex::new(ScanStatus::default()));
    let revision = Arc::new(AtomicU64::new(0));
    let ocr = Arc::new(OcrRuntime::new(false));
    let root = root.to_string();
    let (_, delta) = measure(|| match SCAN_BUDGET.get() {
        Some(budget) => light_album_lib::commands::scan::run_scan_with(
            pool,
            scan_status,
            revision,
            ocr,
            sink,
            root,
            ScanControl::default(),
            budget,
        ),
        None => light_album_lib::commands::scan::run_scan(
            pool,
            scan_status,
            revision,
            ocr,
            sink,
            root,
            ScanControl::default(),
        ),
    });
    delta
}

/// 与 `AppState::start_pipeline` 的默认线程数一致：min(CPU/2, 4)。
fn production_workers(override_value: usize) -> usize {
    if override_value > 0 {
        return override_value;
    }
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    (cpus / 2).clamp(1, 4)
}

fn dir_size(path: &Path) -> u64 {
    fn visit(path: &Path, total: &mut u64) {
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                visit(&entry.path(), total);
            } else {
                *total += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    let mut total = 0;
    visit(path, &mut total);
    total
}

/// 每 100 ms 轮询一次，直到 `probe` 的返回值达到 `target` 或超时。
fn wait_until(
    timeout: Duration,
    mut probe: impl FnMut() -> u64,
    target: u64,
) -> (u64, bool, Duration) {
    let start = Instant::now();
    loop {
        let value = probe();
        if value >= target {
            return (value, true, start.elapsed());
        }
        if start.elapsed() >= timeout {
            return (value, false, start.elapsed());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 让 `prefix` 的最后一个字符加一，得到 BINARY 比较下的开区间上界。
fn range_upper(prefix: &str) -> String {
    let mut upper = prefix.to_string();
    let last = upper.pop().map(|c| c as u32).unwrap_or(0);
    upper.push(char::from_u32(last + 1).unwrap_or(char::MAX));
    upper
}

/// `dir` 之下（按路径前缀）满足 `clause` 的行数。前缀用范围比较，可走 file_path 索引。
fn count_under(pool: &support::DbPool, dir: &str, clause: &str) -> u64 {
    let prefix = format!("{dir}{}", std::path::MAIN_SEPARATOR);
    support::scalar2(
        pool,
        &format!(
            "SELECT COUNT(*) FROM photos \
             WHERE file_path >= ?1 AND file_path < ?2 AND ({clause})"
        ),
        &prefix,
        &range_upper(&prefix),
    )
    .max(0) as u64
}

/// `0` = 在库且可见，`1` = 缺失标记，`-1` = 没有这一行。
fn row_state(conn: &Connection, path: &str) -> i64 {
    conn.query_row(
        "SELECT is_deleted FROM photos WHERE file_path = ?1",
        [path],
        |row| row.get(0),
    )
    .unwrap_or(-1)
}

fn write_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)
}

fn file_mb(path: &Path) -> f64 {
    fs::metadata(path)
        .map(|m| m.len() as f64 / 1_048_576.0)
        .unwrap_or(0.0)
}

/// 升序样本的分位值，单位与输入一致。
fn percentile(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((pct / 100.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}

/// (p50, p95, p99)，自动排序。
fn percentiles(mut samples: Vec<f64>) -> (f64, f64, f64) {
    samples.sort_by(f64::total_cmp);
    (
        percentile(&samples, 50.0),
        percentile(&samples, 95.0),
        percentile(&samples, 99.0),
    )
}

fn ext_key(path: &Path) -> &'static str {
    dataset::Format::of_path(path).unwrap_or("other")
}

// ─────────────────────────────────────────────────────────
//  generate / exif-probe
// ─────────────────────────────────────────────────────────

fn mode_generate(args: &Args) -> BenchResult<()> {
    let mut report = Report::new("generate");
    let (stats, delta) = measure(|| ensure_dataset(args));
    let stats = stats?;
    report.add(
        "dir",
        args.dataset_dir().to_string_lossy().into_owned(),
        args.dataset_dir().display(),
    );
    report.add(
        "res",
        format!("{}x{}", args.width, args.height),
        format!("{}x{}", args.width, args.height),
    );
    report.add("files", stats.files, stats.files);
    report.add(
        "mb",
        (stats.bytes as f64 / 1_048_576.0) as u64,
        format!("{:.0} MB", stats.bytes as f64 / 1_048_576.0),
    );
    report.add("sample_files", stats.sample_files, stats.sample_files);
    report.add("skipped", stats.skipped, stats.skipped);
    if !stats.skipped {
        report.add_delta(&delta);
        report.add_throughput(stats.files as u64, stats.bytes, &delta);
    }
    report.print(args.json);
    Ok(())
}

/// 用生产的解析器读取一个文件并打印结果，用来核对真实样本与合成文件。
fn mode_exif_probe(args: &Args) -> BenchResult<()> {
    let Some(file) = &args.file else {
        return Err("exif-probe needs --file <path>".into());
    };
    let mut data = exif::extract(file).map_err(|e| e.to_string())?;
    let from_exif = (data.width, data.height);
    exif::enrich_dimensions(&mut data, file);
    println!("{}", file.display());
    println!("  file_size       {}", dataset::file_bytes(file));
    println!("  created_at      {:?}", data.created_at);
    println!("  orientation     {}", data.orientation);
    println!(
        "  width x height  {from_exif:?} -> {:?} x {:?}",
        data.width, data.height
    );
    println!(
        "  make / model    {:?} / {:?}",
        data.camera_make, data.camera_model
    );
    println!("  lens            {:?}", data.lens_model);
    println!(
        "  focal / f       {:?} / {:?}",
        data.focal_length, data.aperture
    );
    println!("  shutter         {:?}", data.shutter_speed);
    println!(
        "  iso / ev        {:?} / {:?}",
        data.iso, data.exposure_comp
    );
    println!("  gps             {:?} / {:?}", data.gps_lat, data.gps_lng);
    println!("  hash            {:?}", hasher::hash_file(file));
    Ok(())
}

// ─────────────────────────────────────────────────────────
//  webp：编码器参数对比
// ─────────────────────────────────────────────────────────

/// 峰值信噪比（dB），`compressed` 相对 `original`。两张图尺寸必须相同。
fn psnr(original: &[u8], compressed: &[u8]) -> f64 {
    let mut squared: u128 = 0;
    for (a, b) in original.iter().zip(compressed) {
        let diff = i32::from(*a) - i32::from(*b);
        squared += u128::try_from(diff * diff).unwrap_or(0);
    }
    if squared == 0 {
        return f64::INFINITY;
    }
    let mean = squared as f64 / original.len().max(1) as f64;
    10.0 * (255.0f64 * 255.0 / mean).log10()
}

/// 解码一张 WebP，得到与 `encode` 输入同布局的 RGBA 字节。
fn decode_webp_rgba(bytes: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::WebP).ok()?;
    Some(image.to_rgba8().into_raw())
}

/// `webp` 模式：对真实的 S / M 缩略图位图，比较 libwebp 的各个 `method`。
///
/// `method` 是编码器愿意花多少力气找更紧凑的码流：0 最快、6 最慢，默认 4。缩略图很小，
/// 高 method 的收益（体积更小）可能不值得它的耗时。每种格式取 `--n` 张图，生成与生产
/// 完全相同的 S 和 M 位图（`encoder::pair_images`），对每个 method 编码若干轮：
/// 时间取各轮的中位数，体积与 PSNR 取平均。PSNR 是解码结果相对编码前位图的失真。
fn mode_webp(args: &Args) -> BenchResult<()> {
    ensure_dataset(args)?;
    let spec = args.spec();
    let mut report = Report::new("webp");
    let root = PathBuf::from(canonical_text(&spec.root)?);
    report.add("quality", WEBP_QUALITY, WEBP_QUALITY);

    for ext in ["jpg", "png", "webp"] {
        let paths: Vec<PathBuf> = (0..spec.count)
            .filter(|&index| spec.is_regular(index))
            .filter_map(|index| spec.path_for(index))
            .take(args.n.max(1) * 10)
            .filter(|path| ext_key(path) == ext && path.is_file())
            .take(args.n.max(1))
            .map(|path| root.join(path.strip_prefix(&spec.root).unwrap_or(&path)))
            .collect();
        if paths.is_empty() {
            continue;
        }

        // 位图只生成一次：之后所有 method 编码的是同一批像素。S 与 M 分开统计：
        // 两档尺寸不同，混在一起的“每张”时间说明不了问题。
        let mut by_size: Vec<(&'static str, Vec<image::DynamicImage>)> =
            vec![("s", Vec::new()), ("m", Vec::new())];
        for path in &paths {
            let Ok((decoded, _permit)) = encoder::open_image(path) else {
                continue;
            };
            let (small, medium) = encoder::pair_images(&decoded);
            by_size[0].1.push(small);
            by_size[1].1.push(medium);
        }

        // 每张图在每个 method 下各编码 `rounds` 次。method 的执行顺序按轮次轮换：机器
        // 状态在缓慢漂移时，不会总是让排在后面的 method 吃亏。
        let rounds = 7;
        let mut times: HashMap<(usize, &str), Vec<f64>> = HashMap::new();
        let mut bytes: HashMap<(usize, &str), usize> = HashMap::new();
        let mut distortion: HashMap<(usize, &str), (f64, usize)> = HashMap::new();
        for round in 0..rounds {
            for (size, bitmaps) in &by_size {
                for bitmap in bitmaps {
                    for offset in 0..7 {
                        let method = (offset + round) % 7;
                        let started = Instant::now();
                        let Some(encoded) =
                            encoder::encode_webp_with_method(bitmap, WEBP_QUALITY, method as i32)
                        else {
                            continue;
                        };
                        let spent = started.elapsed().as_secs_f64() * 1000.0;
                        // 第一轮是预热：不计入时间，只在这一轮统计体积与失真，这样每个
                        // method 下每张图恰好统计一次。
                        if round > 0 {
                            times.entry((method, size)).or_default().push(spent);
                        } else {
                            *bytes.entry((method, size)).or_default() += encoded.len();
                            if let Some(restored) = decode_webp_rgba(&encoded) {
                                let (total, count) = distortion.entry((method, size)).or_default();
                                *total += psnr(&bitmap.to_rgba8().into_raw(), &restored);
                                *count += 1;
                            }
                        }
                    }
                }
            }
        }

        for (size, bitmaps) in &by_size {
            if bitmaps.is_empty() {
                continue;
            }
            let per_image = bitmaps.len();
            report.add(
                &format!("webp_{ext}_{size}_images"),
                per_image,
                format!(
                    "{ext} {size}: {per_image} 张 {}×{}",
                    bitmaps[0].width(),
                    bitmaps[0].height()
                ),
            );
            for method in 0..7 {
                let Some(samples) = times.get(&(method, size)) else {
                    continue;
                };
                let mut sorted = samples.clone();
                sorted.sort_by(f64::total_cmp);
                let median = sorted[sorted.len() / 2];
                let total_bytes = bytes.get(&(method, size)).copied().unwrap_or(0);
                let (sum, count) = distortion.get(&(method, size)).copied().unwrap_or((0.0, 0));
                let psnr = sum / count.max(1) as f64;
                report.add(
                    &format!("webp_{ext}_{size}_method{method}"),
                    serde_json::json!({
                        "ms": (median * 100.0).round() / 100.0,
                        "bytes": total_bytes,
                        "psnr_db": (psnr * 100.0).round() / 100.0,
                    }),
                    format!(
                        "method {method}: {median:.2} ms，{} 张共 {total_bytes} 字节，PSNR {psnr:.2} dB",
                        per_image
                    ),
                );
            }
        }
    }

    report.print(args.json);
    Ok(())
}

// ─────────────────────────────────────────────────────────
//  stages
// ─────────────────────────────────────────────────────────

fn mode_stages(args: &Args) -> BenchResult<()> {
    let stats = ensure_dataset(args)?;
    let spec = args.spec();
    let root_text = canonical_text(&spec.root)?;
    let root = PathBuf::from(&root_text);
    let mut report = Report::new("stages");

    // 1) 遍历 + stat：生产 FileWalker 走完整棵树。
    let (walked, walk) = measure(|| {
        let walker = FileWalker::default();
        let mut count = 0;
        for entries in walker.walk(std::slice::from_ref(&root)).flatten() {
            count += entries.len();
        }
        count as u64
    });
    report.add("tree_files", walked, walked);
    report.secs("walk_stat", walk.wall);
    report.add_throughput(walked, stats.bytes, &walk);
    report.rate(
        "walk_us_per_file",
        walk.wall.as_micros() as f64 / walked.max(1) as f64,
        "µs",
    );

    // 取样：按序号取前 n 个仍存在的常规文件 + 真实样本（最多 n/2）。
    // 必须按序号而不是按排序后的路径取：格式由序号决定，按路径排序会全是 JPEG。
    let existing = |index: usize| spec.path_for(index).filter(|path| path.is_file());
    let sampled: Vec<PathBuf> = (0..spec.count)
        .filter(|&index| spec.is_regular(index))
        .filter_map(existing)
        .take(args.n)
        .chain(
            (0..spec.count)
                .filter(|&index| !spec.is_regular(index))
                .filter_map(existing)
                .take(args.n / 2),
        )
        .collect();
    // 路径换成规范化绝对路径，与生产入库的 file_path 形式一致。
    let paths: Vec<(PathBuf, u64)> = sampled
        .into_iter()
        .map(|path| {
            let absolute = root.join(path.strip_prefix(&spec.root).unwrap_or(&path));
            let bytes = dataset::file_bytes(&absolute);
            (absolute, bytes)
        })
        .collect();
    let sample_bytes: u64 = paths.iter().map(|(_, bytes)| *bytes).sum();
    report.add("sample_files", paths.len(), paths.len());
    report.add(
        "sample_mb",
        (sample_bytes as f64 / 1_048_576.0) as u64,
        format!("{:.0} MB", sample_bytes as f64 / 1_048_576.0),
    );

    // 2–4) 逐文件阶段：单线程执行，按格式记录 p50 / p95 / p99。
    let mut stage = |key: &str, run: &mut dyn FnMut(&Path) -> bool| {
        let mut by_format: HashMap<&'static str, Vec<f64>> = HashMap::new();
        let (bytes, delta) = measure(|| {
            let mut bytes = 0;
            for (path, size) in &paths {
                let started = Instant::now();
                if run(path) {
                    bytes += *size;
                }
                by_format
                    .entry(ext_key(path))
                    .or_default()
                    .push(started.elapsed().as_micros() as f64);
            }
            bytes
        });
        report.secs(key, delta.wall);
        report.add_throughput(paths.len() as u64, bytes, &delta);

        let mut per_format = serde_json::Map::new();
        let mut line = String::new();
        let mut formats: Vec<(&&'static str, &Vec<f64>)> = by_format.iter().collect();
        formats.sort_by_key(|(ext, _)| **ext);
        for (ext, micros) in formats {
            let (p50, p95, p99) = percentiles(micros.clone());
            per_format.insert(
                ext.to_string(),
                serde_json::json!({
                    "n": micros.len(),
                    "p50_us": p50.round(),
                    "p95_us": p95.round(),
                    "p99_us": p99.round(),
                }),
            );
            let _ = write!(
                line,
                "{ext}: p50 {p50:.0} / p95 {p95:.0} / p99 {p99:.0} µs ({}), ",
                micros.len()
            );
        }
        report.add(
            &format!("{key}_latency_us"),
            serde_json::Value::Object(per_format),
            line.trim_end_matches(", "),
        );
    };
    // 生产环境里读一个新文件的完整流程：等稳定、打开一次、EXIF + 尺寸 + 哈希、
    // 读完复查（scanner::sync::read_stable）。下面三项各开各的句柄，只用来拆分
    // 成本；导入时真正走的是这一项。
    stage("read", &mut |path| {
        matches!(
            light_album_lib::scanner::sync::read_stable(
                path,
                light_album_lib::scanner::sync::inspect,
            ),
            light_album_lib::scanner::sync::Stable::Read(_, _)
        )
    });
    stage("exif", &mut |path| exif::extract(path).is_ok());
    stage("dims", &mut |path| {
        let mut data = exif::ExifData::default();
        exif::enrich_dimensions(&mut data, path);
        data.width.is_some()
    });
    stage("hash", &mut |path| {
        hasher::hash_file(path).is_ok_and(|hash| !hash.is_empty())
    });

    // 5) 写库：先按 run_scan 的方式构造完整记录（不计入写库耗时），再分批插入。
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let pool = support::open_pool(&scratch.path().join("library.db"))?;
    let conn = pool.get().map_err(|e| e.to_string())?;
    let photos: Vec<NewPhoto> = paths
        .iter()
        .filter_map(|(path, _)| build_new_photo(path, &root_text))
        .collect();
    let (inserted, insert) = measure(|| {
        photos
            .chunks(BATCH_SIZE)
            .filter_map(|chunk| photo::insert_batch(&conn, chunk).ok())
            .sum::<usize>()
    });
    report.add("inserted_rows", inserted, inserted);
    report.secs("insert", insert.wall);
    report.rate(
        "insert_rows_per_sec",
        inserted as f64 / insert.wall.as_secs_f64().max(1e-9),
        "rows/s",
    );

    // 6) 差异比较（全部未变化）。
    let entries: Vec<FileEntry> = paths
        .iter()
        .filter_map(|(path, _)| file_entry(path))
        .collect();
    let (changed, diff) = measure(|| {
        entries
            .chunks(BATCH_SIZE)
            .filter_map(|chunk| differ::diff_batch(&conn, chunk).ok())
            .map(|result| result.to_add.len() + result.to_update.len())
            .sum::<usize>()
    });
    report.add("diff_changed", changed, changed);
    report.secs("diff", diff.wall);
    report.add_throughput(paths.len() as u64, 0, &diff);

    // 7) 缺失检测：无缺失，整棵取样树。
    let (missing, sweep) = measure(|| {
        differ::find_missing(&conn, &root_text, &[])
            .map(|ids| ids.len())
            .unwrap_or(0)
    });
    report.add("missing_found", missing, missing);
    report.secs("missing_sweep", sweep.wall);
    report.rate(
        "missing_us_per_row",
        sweep.wall.as_micros() as f64 / paths.len().max(1) as f64,
        "µs",
    );

    // 8) 缺失检测 + 标记：临时目录 2000 个文件入库后删掉 1%，
    //    与 run_scan 的缺失检测同一条路径：分页读行、到磁盘核对、一页一次批量标记。
    let miss_dir = scratch.path().join("missing-tree");
    let miss_root = miss_dir.to_string_lossy().into_owned();
    let miss_pool = support::open_pool(&scratch.path().join("missing.db"))?;
    let miss_conn = miss_pool.get().map_err(|e| e.to_string())?;
    let miss_photos: Vec<NewPhoto> = (0..2000)
        .filter_map(|i| {
            let path = miss_dir.join(format!("{i:05}.jpg"));
            write_bytes(&path, &dataset::jpeg_bytes(&spec, 500_000 + i, 0)).ok()?;
            build_new_photo(&path, &miss_root)
        })
        .collect();
    photo::insert_batch(&miss_conn, &miss_photos).map_err(|e| e.to_string())?;
    for i in (0..2000).step_by(100) {
        fs::remove_file(miss_dir.join(format!("{i:05}.jpg"))).map_err(|e| e.to_string())?;
    }
    let (marked, mark) = measure(|| {
        let mut scan = differ::MissingScan::new(std::path::Path::new(&miss_root));
        let mut marked = 0usize;
        loop {
            let Ok(page) = scan.page(&miss_conn) else {
                break;
            };
            if page.is_empty() {
                break;
            }
            let paths: Vec<String> = differ::gone_from_disk(page, &[])
                .into_iter()
                .map(|(_, path)| path)
                .collect();
            match photo::mark_missing_batch(&miss_conn, &paths) {
                Ok(count) => marked += count,
                Err(_) => break,
            }
        }
        marked
    });
    report.add("missing_marked", marked, marked);
    report.secs("missing_find_and_mark", mark.wall);

    // 9) 缩略图成对生成（S + M）：每个格式取有限个样本，统计单张延迟。
    for (ext, limit) in [("jpg", 40), ("png", 40), ("webp", 40), ("raw", 12)] {
        let subset: Vec<&Path> = paths
            .iter()
            .filter(|(path, _)| ext_key(path) == ext)
            .take(limit)
            .map(|(path, _)| path.as_path())
            .collect();
        if subset.is_empty() {
            continue;
        }
        let mut latencies = Vec::with_capacity(subset.len());
        let mut failures: Vec<String> = Vec::new();
        let (ok, delta) = measure(|| {
            let mut ok = 0;
            for path in &subset {
                let started = Instant::now();
                let result = if ext == "raw" {
                    raw_preview::extract_grid_preview(path).and_then(|image| {
                        encoder::generate_thumbnails_pair_from_image(&image, WEBP_QUALITY)
                    })
                } else {
                    encoder::generate_thumbnails_pair(path, WEBP_QUALITY)
                };
                latencies.push(started.elapsed().as_secs_f64() * 1000.0);
                match result {
                    Ok(_) => ok += 1,
                    Err(e) => failures.push(format!(
                        "{}: {e}",
                        path.file_name().and_then(|n| n.to_str()).unwrap_or("?")
                    )),
                }
            }
            ok
        });
        let (p50, p95, p99) = percentiles(latencies);
        report.secs(&format!("thumb_pair_total_{ext}"), delta.wall);
        report.add(
            &format!("thumb_pair_ms_{ext}"),
            serde_json::json!({ "p50": p50.round(), "p95": p95.round(), "p99": p99.round() }),
            format!(
                "p50 {p50:.1} / p95 {p95:.1} / p99 {p99:.1} ms ({} ok / {})",
                ok,
                subset.len()
            ),
        );
        if !failures.is_empty() {
            report.add(
                &format!("thumb_failed_{ext}"),
                failures.len(),
                failures.join("  |  "),
            );
        }
    }

    // 9b) 一对 S + M 的时间花在哪：解码 / 缩放 / 编码。常规格式，单线程，
    //     与上面同样的样本；不写文件，所以这里的数字不含落盘与杀毒软件的开销。
    for (ext, limit) in [("jpg", 40), ("png", 40), ("webp", 40)] {
        let subset: Vec<&Path> = paths
            .iter()
            .filter(|(path, _)| ext_key(path) == ext)
            .take(limit)
            .map(|(path, _)| path.as_path())
            .collect();
        if subset.is_empty() {
            continue;
        }
        let mut cost = encoder::PairCost::default();
        let mut ok = 0usize;
        for path in &subset {
            if let Ok(part) = encoder::profile_pair(path, WEBP_QUALITY) {
                cost.decode += part.decode;
                cost.resize += part.resize;
                cost.encode += part.encode;
                ok += 1;
            }
        }
        let ms = |spent: Duration| spent.as_secs_f64() * 1000.0 / ok.max(1) as f64;
        let (decode, resize, encode) = (ms(cost.decode), ms(cost.resize), ms(cost.encode));
        report.add(
            &format!("thumb_cost_ms_{ext}"),
            serde_json::json!({
                "decode": decode.round(),
                "resize": resize.round(),
                "encode": encode.round(),
            }),
            format!("decode {decode:.1} / resize {resize:.1} / encode {encode:.1} ms ({ok} ok)"),
        );
    }

    // 10) Sidecar 缩略图（HEIC / AVIF）：首个请求包含子进程启动。
    for ext in ["heic", "avif"] {
        let subset: Vec<&Path> = paths
            .iter()
            .filter(|(path, _)| ext_key(path) == ext)
            .take(20)
            .map(|(path, _)| path.as_path())
            .collect();
        if subset.is_empty() {
            continue;
        }
        let state = dataset::state_dir(&spec.root);
        let staged = support::stage_sidecar(&state, Path::new("binaries"));
        let out_dir = scratch.path().join("sidecar-out");
        fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
        let mut handle = SidecarHandle::new(state);
        let mut latencies = Vec::with_capacity(subset.len());
        let (ok, delta) = measure(|| {
            let mut ok = 0;
            for (i, path) in subset.iter().enumerate() {
                let started = Instant::now();
                let response = handle.request_thumbnails(
                    path,
                    &[ThumbSize::S, ThumbSize::M],
                    &[
                        out_dir.join(format!("s_{i}.webp")),
                        out_dir.join(format!("m_{i}.webp")),
                    ],
                    WEBP_QUALITY,
                );
                latencies.push(started.elapsed().as_secs_f64() * 1000.0);
                ok += usize::from(response.is_ok_and(|r| r.ok));
            }
            ok
        });
        handle.kill();
        let first = latencies.first().copied().unwrap_or(0.0);
        let (p50, p95, p99) = percentiles(latencies);
        report.add(
            &format!("sidecar_staged_{ext}"),
            staged,
            if staged {
                "runtime staged"
            } else {
                "runtime NOT found"
            },
        );
        report.secs(&format!("thumb_pair_total_{ext}"), delta.wall);
        report.add(
            &format!("thumb_pair_ms_{ext}"),
            serde_json::json!({
                "first_request_ms": first.round(),
                "p50": p50.round(),
                "p95": p95.round(),
                "p99": p99.round(),
            }),
            format!(
                "first {first:.0} ms, then p50 {p50:.1} / p95 {p95:.1} / p99 {p99:.1} ms ({} ok / {})",
                ok,
                subset.len()
            ),
        );
    }

    report.print(args.json);
    Ok(())
}

/// 与 `run_scan` 新增分支相同的方式构造一条记录。
fn build_new_photo(path: &Path, folder: &str) -> Option<NewPhoto> {
    let meta = fs::metadata(path).ok()?;
    let modified_at: chrono::DateTime<chrono::Utc> = meta.modified().ok()?.into();
    let modified_text = modified_at.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let mut exif_data = exif::extract(path).unwrap_or_default();
    exif::enrich_dimensions(&mut exif_data, path);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("unknown");
    Some(NewPhoto {
        file_path: path.to_string_lossy().into_owned(),
        file_name: path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string(),
        file_size: meta.len() as i64,
        file_hash: hasher::hash_file(path).unwrap_or_default(),
        width: exif_data.width.unwrap_or(0) as i32,
        height: exif_data.height.unwrap_or(0) as i32,
        orientation: exif_data.orientation,
        format: exif::normalize_format(ext).to_string(),
        created_at: exif_data
            .created_at
            .unwrap_or_else(|| modified_text.clone()),
        modified_at: modified_text,
        folder_path: folder.to_string(),
        gps_lat: exif_data.gps_lat,
        gps_lng: exif_data.gps_lng,
        camera_make: exif_data.camera_make,
        camera_model: exif_data.camera_model,
        lens_model: exif_data.lens_model,
        focal_length: exif_data.focal_length,
        aperture: exif_data.aperture,
        shutter_speed: exif_data.shutter_speed,
        iso: exif_data.iso,
        exposure_comp: exif_data.exposure_comp,
    })
}

fn file_entry(path: &Path) -> Option<FileEntry> {
    let meta = fs::metadata(path).ok()?;
    Some(FileEntry {
        path: path.to_path_buf(),
        file_name: path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string(),
        file_size: meta.len(),
        modified_at: meta.modified().ok()?.into(),
    })
}

// ─────────────────────────────────────────────────────────
//  import：cold / noop / modify / touch / churn
// ─────────────────────────────────────────────────────────

fn mode_import(args: &Args) -> BenchResult<()> {
    let stats = ensure_dataset(args)?;
    let spec = args.spec();
    let state = dataset::state_dir(&spec.root);
    let db_path = state.join("library.db");
    // 先检查前置条件再动数据集：改写 / 删除文件的分支不能在报错前就已经执行。
    if args.mode != "cold" && !db_path.exists() {
        return Err(format!("{} not found; run `cold` first", db_path.display()));
    }
    let mut report = Report::new(&args.mode);
    let (scan_threads, scan_reads) = scan_budget_numbers();
    report.add("scan_threads", scan_threads, scan_threads);
    report.add("scan_reads", scan_reads, scan_reads);

    // 本次扫描预计需要完整读取（哈希）的字节数。
    let (mut changed, mut rehash_bytes) = (0usize, 0u64);
    // `large` 模式追加的大文件：量完之后删掉。
    let mut large_paths: Vec<PathBuf> = Vec::new();
    let bytes_of = |indices: &[usize]| -> u64 {
        indices
            .iter()
            .filter_map(|&i| spec.path_for(i))
            .map(|path| dataset::file_bytes(&path))
            .sum()
    };
    match args.mode.as_str() {
        "cold" => {
            support::remove_db(&db_path);
            let _ = fs::remove_dir_all(state.join("thumbnails"));
            rehash_bytes = stats.bytes;
        }
        "noop" => {}
        "modify" | "touch" => {
            let indices = dataset::pick_regular(&spec, args.pct);
            rehash_bytes = bytes_of(&indices);
            changed = if args.mode == "modify" {
                dataset::modify(&spec, &indices, args.generation)
            } else {
                dataset::touch(&spec, &indices)
            }
            .map_err(|e| e.to_string())?;
        }
        "churn" => {
            // 删除与改名从同一批里交替分配，保证两者不重叠；
            // 新增文件的序号接在游标之后，重复运行不会撞名。
            let picked = dataset::pick_regular_from(&spec, args.pct * 2.0, 7);
            let removed: Vec<usize> = picked.iter().copied().step_by(2).collect();
            let renamed: Vec<usize> = picked.iter().skip(1).copied().step_by(2).collect();
            let added = (spec.count as f64 * args.pct / 100.0).round().max(1.0) as usize;
            let cursor_file = state.join("churn-cursor.txt");
            let first: usize = fs::read_to_string(&cursor_file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
                .unwrap_or(spec.count);
            let added_indices: Vec<usize> = (first..first + added).collect();
            // 新增的文件与改名后的新路径都要完整哈希。
            rehash_bytes = bytes_of(&added_indices) + bytes_of(&renamed);
            changed = dataset::add(&spec, first, added).map_err(|e| e.to_string())?;
            changed += dataset::remove(&spec, &removed).map_err(|e| e.to_string())?;
            changed += dataset::rename(&spec, &renamed).map_err(|e| e.to_string())?;
            fs::create_dir_all(&state).map_err(|e| e.to_string())?;
            fs::write(&cursor_file, (first + added).to_string()).map_err(|e| e.to_string())?;
        }
        "large" => {
            // 追加 n 个大文件（合法 JPEG 头 + 伪随机尾部），测大文件的哈希吞吐与内存。
            // 它们只为这一次扫描而存在，扫完就删：留着会混进之后每个场景的数据集
            // （上次异常退出没删掉的也在这里先清掉）。
            let dir = spec.root.join("large");
            clear_dir(&dir);
            changed = dataset::add_large(&spec, LARGE_FIRST, args.large_files, args.large_mb)
                .map_err(|e| e.to_string())?;
            large_paths = (0..args.large_files)
                .map(|k| dir.join(format!("BIG_{:08}.jpg", LARGE_FIRST + k)))
                .collect();
            rehash_bytes = large_paths
                .iter()
                .map(|path| dataset::file_bytes(path))
                .sum();
        }
        other => return Err(format!("unsupported import mode: {other}")),
    }
    report.add("dataset_files", stats.files, stats.files);
    report.add(
        "dataset_mb",
        (stats.bytes as f64 / 1_048_576.0) as u64,
        format!("{:.0} MB", stats.bytes as f64 / 1_048_576.0),
    );
    report.add("changed_files", changed, changed);
    report.add(
        "rehash_mb",
        (rehash_bytes as f64 / 1_048_576.0) as u64,
        format!("{:.0} MB", rehash_bytes as f64 / 1_048_576.0),
    );

    let pool = support::open_pool(&db_path)?;
    let root_text = canonical_text(&spec.root)?;
    let sink = CountingSink::default();
    let delta = run_scan(pool.clone(), &sink, &root_text);

    report.add_delta(&delta);
    report.add_throughput(stats.files as u64, stats.bytes, &delta);
    let rows_total = support::scalar(&pool, "SELECT COUNT(*) FROM photos");
    let rows_active = support::scalar(&pool, "SELECT COUNT(*) FROM photos WHERE is_deleted = 0");
    let rows_missing = support::scalar(
        &pool,
        "SELECT COUNT(*) FROM photos WHERE is_deleted = 1 AND deleted_at IS NULL",
    );
    report.add("rows_total", rows_total, rows_total);
    report.add("rows_active", rows_active, rows_active);
    report.add("rows_missing", rows_missing, rows_missing);
    let c = &sink.0;
    let (progress, walk_errors) = (
        c.progress.load(Ordering::Relaxed),
        c.walk_errors.load(Ordering::Relaxed),
    );
    let (added, modified, removed) = (
        c.added_paths.load(Ordering::Relaxed),
        c.modified_paths.load(Ordering::Relaxed),
        c.removed_paths.load(Ordering::Relaxed),
    );
    report.add("events_progress", progress, progress);
    report.add("events_walk_error", walk_errors, walk_errors);
    report.add(
        "event_paths_added_modified_removed",
        format!("{added} / {modified} / {removed}"),
        format!("{added} / {modified} / {removed}"),
    );
    let payload = c.payload_bytes.load(Ordering::Relaxed) as f64 / 1_048_576.0;
    report.rate("event_payload_mb", payload, "MB");
    let db_mb = file_mb(&db_path) + file_mb(&db_path.with_extension("db-wal"));
    report.rate("db_mb", db_mb, "MB");

    for path in &large_paths {
        if let Err(e) = fs::remove_file(path) {
            eprintln!("{}: cannot remove: {e}", path.display());
        }
    }

    report.print(args.json);
    Ok(())
}

// ─────────────────────────────────────────────────────────
//  perm：权限失败
// ─────────────────────────────────────────────────────────

/// 让一个目录对当前进程可读 / 不可读：Windows 改 ACL（`*S-1-1-0` 是 Everyone 的
/// SID，与系统语言无关），Unix 改模式位。
///
/// 两个原生命令都只认普通形式的绝对路径：相对路径里的正斜杠、`\\?\` 前缀都会被拒。
/// 绝对路径用 `std::path::absolute` 求，不访问文件系统——目录被锁住时
/// `canonicalize` 自己就会因拒绝访问而失败，那就再也恢复不了了。
fn set_readable(dir: &Path, readable: bool) -> std::io::Result<()> {
    let absolute = std::path::absolute(dir)?;
    let mut text = absolute.to_string_lossy().into_owned();
    if let Some(stripped) = text.strip_prefix(r"\\?\") {
        text = stripped.to_string();
    }
    let output = if cfg!(windows) {
        let mut command = std::process::Command::new("icacls");
        command.arg(&text);
        if readable {
            command.args(["/remove:d", "*S-1-1-0"]);
        } else {
            command.args(["/deny", "*S-1-1-0:(OI)(CI)F"]);
        }
        command.output()?
    } else {
        std::process::Command::new("chmod")
            .arg(if readable { "755" } else { "000" })
            .arg(&text)
            .output()?
    };
    if output.status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "permission change failed for {}:\n{}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

/// 离开作用域时恢复目录权限：出错提前返回也不会把数据集目录留在读不了的状态。
struct RestoreReadable(PathBuf);

impl Drop for RestoreReadable {
    fn drop(&mut self) {
        if let Err(e) = set_readable(&self.0, true) {
            eprintln!("warning: {e}");
        }
    }
}

/// 权限失败：数据集里放一个当前进程读不了的目录。
/// A）目录从未入库：扫描应当报出遍历错误，并继续处理其余文件；
/// B）目录已入库后变得读不了（类似子目录离线）：这些行不应被标成缺失。
fn mode_perm(args: &Args) -> BenchResult<()> {
    let _ = ensure_dataset(args)?;
    let spec = args.spec();
    let state = dataset::state_dir(&spec.root);
    let db_path = state.join("library.db");
    if !db_path.exists() {
        return Err("run `cold` first".into());
    }
    // 上一次运行如果中途被杀，目录可能还锁着；先恢复才能重建内容。
    // 被拒绝访问的目录上 `exists()` 自己就会失败，判断存在性要看链接本身的元数据。
    let locked_dir = spec.root.join("locked");
    if fs::symlink_metadata(&locked_dir).is_ok() {
        set_readable(&locked_dir, true).map_err(|e| e.to_string())?;
    }
    let _ = fs::remove_dir_all(&locked_dir);
    for i in 0..args.n {
        let path = locked_dir.join(format!("IMG_{i:08}.jpg"));
        write_bytes(&path, &dataset::jpeg_bytes(&spec, 3_000_000 + i, 0))
            .map_err(|e| e.to_string())?;
    }
    let pool = support::open_pool(&db_path)?;
    let root_text = canonical_text(&spec.root)?;
    let locked_text = canonical_text(&locked_dir)?;
    let mut report = Report::new("perm");

    // A）读不了的目录从未入库。
    let restore = RestoreReadable(locked_dir.clone());
    set_readable(&locked_dir, false).map_err(|e| e.to_string())?;
    let locked = fs::read_dir(&locked_dir).is_err();
    report.add("dir_unreadable", locked, locked);
    let sink = CountingSink::default();
    let delta = run_scan(pool.clone(), &sink, &root_text);
    report.secs("scan_unreadable", delta.wall);
    let errors = sink.0.walk_errors.load(Ordering::Relaxed);
    report.add("walk_errors_reported", errors, errors);
    let indexed = count_under(&pool, &locked_text, "is_deleted = 0");
    report.add("rows_indexed_from_unreadable", indexed, indexed);

    // B）先入库，再让目录变得读不了。
    set_readable(&locked_dir, true).map_err(|e| e.to_string())?;
    run_scan(pool.clone(), &CountingSink::default(), &root_text);
    let indexed = count_under(&pool, &locked_text, "is_deleted = 0");
    report.add("rows_indexed_before_lock", indexed, indexed);
    set_readable(&locked_dir, false).map_err(|e| e.to_string())?;
    let delta = run_scan(pool.clone(), &CountingSink::default(), &root_text);
    report.secs("scan_locked_after_index", delta.wall);
    let still_active = count_under(&pool, &locked_text, "is_deleted = 0");
    report.add("rows_still_active", still_active, still_active);
    let marked_missing = count_under(&pool, &locked_text, "is_deleted = 1 AND deleted_at IS NULL");
    report.add("rows_marked_missing", marked_missing, marked_missing);
    drop(restore);

    // 这个目录不属于数据集：清掉它的行和文件，不干扰其它模式。
    {
        let conn = pool.get().map_err(|e| e.to_string())?;
        let prefix = format!("{locked_text}{}", std::path::MAIN_SEPARATOR);
        conn.execute(
            "DELETE FROM photos WHERE file_path >= ?1 AND file_path < ?2",
            rusqlite::params![prefix, range_upper(&prefix)],
        )
        .map_err(|e| e.to_string())?;
    }
    let _ = fs::remove_dir_all(&locked_dir);

    report.print(args.json);
    Ok(())
}

// ─────────────────────────────────────────────────────────
//  thumbs
// ─────────────────────────────────────────────────────────

/// 等流水线排空：后台补全线程已经没有行可喂，三个队列都为空，且 1.5 秒内没有
/// 新的完成 / 失败事件（队列长度不含正在生成的任务）。
fn wait_pipeline_idle(
    pipeline: &ThumbnailPipeline,
    sink: &CountingSink,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    let finished = || {
        sink.0.thumbs_ready.load(Ordering::Relaxed) + sink.0.thumbs_failed.load(Ordering::Relaxed)
    };
    loop {
        if pipeline.queue_len() == 0 && !pipeline.backfill_running() {
            let seen = finished();
            std::thread::sleep(Duration::from_millis(1500));
            if finished() == seen && pipeline.queue_len() == 0 {
                return true;
            }
        } else {
            std::thread::sleep(Duration::from_millis(50));
        }
        if Instant::now() >= deadline {
            return false;
        }
    }
}

fn mode_thumbs(args: &Args) -> BenchResult<()> {
    let stats = ensure_dataset(args)?;
    let spec = args.spec();
    let state = dataset::state_dir(&spec.root);
    let db_path = state.join("library.db");
    if !db_path.exists() {
        return Err("run `cold` first".into());
    }
    let thumb_dir = state.join("thumbnails");
    let staged = support::stage_sidecar(&state, Path::new("binaries"));
    let pool = support::open_pool(&db_path)?;
    let workers = production_workers(args.workers);
    let mut report = Report::new("thumbs");
    report.add("dataset_files", stats.files, stats.files);
    report.add(
        "dataset_mb",
        (stats.bytes as f64 / 1_048_576.0) as u64,
        format!("{:.0} MB", stats.bytes as f64 / 1_048_576.0),
    );
    report.add("workers", workers, workers);
    report.add("sidecar_runtime", staged, staged);

    let pipeline = Arc::new(ThumbnailPipeline::new());
    let cache = cache::new_shared(thumb_dir.clone(), 5 * 1024 * 1024 * 1024);
    let sidecar = Arc::new(Mutex::new(SidecarHandle::new(state.clone())));
    let sink = CountingSink::default();
    pipeline::start_workers(
        pipeline.clone(),
        pool.clone(),
        thumb_dir.clone(),
        cache,
        sidecar.clone(),
        Arc::new(sink.clone()),
        workers,
    );

    // 与 `import_scan` 结束 / 启动补全相同的触发：调用一次，补全线程自己按页把
    // 整个图库喂完（以前每次只取最新的 5000 条，要等一轮排空后再调下一次）。
    let pending_sql = format!("SELECT COUNT(*) FROM photos WHERE {PENDING_WHERE}");
    let pending_before = support::scalar(&pool, &pending_sql).max(0) as u64;
    let before = metrics::ProcessCounters::capture();
    let started = Instant::now();
    pipeline.start_backfill(&pool);
    let idle = wait_pipeline_idle(&pipeline, &sink, args.timeout);
    pipeline.stop();
    let rounds = 1;
    let round_secs: Vec<f64> = vec![started.elapsed().as_secs_f64()];
    let total = started.elapsed();
    let after = metrics::ProcessCounters::capture();
    let delta = after.since(&before, total);

    let ready = sink.0.thumbs_ready.load(Ordering::Relaxed) / 2;
    let failed = sink.0.thumbs_failed.load(Ordering::Relaxed);
    report.add_delta(&delta);
    report.add("rounds", rounds, rounds);
    report.add("idle", idle, idle);
    if let (Some(min), Some(max)) = (
        round_secs.iter().cloned().reduce(f64::min),
        round_secs.iter().cloned().reduce(f64::max),
    ) {
        report.add(
            "round_secs_min_max",
            format!("{min:.1} / {max:.1}"),
            format!("{min:.1} / {max:.1} s"),
        );
    }
    report.add("pending_before", pending_before, pending_before);
    report.add("photos_thumbnailed", ready, ready);
    report.add("thumb_failures", failed, failed);
    let stuck = support::scalar(&pool, &pending_sql).max(0) as u64;
    report.add("still_pending", stuck, stuck);
    if failed > 0 {
        let errors = sink
            .0
            .thumb_errors
            .lock()
            .map(|errors| errors.clone())
            .unwrap_or_default();
        report.add("thumb_errors", errors.len(), errors.join("  |  "));
    }
    if stuck > 0 {
        // 哪些格式还挂着，判断是失败还是根本没排到。
        let by_format: Vec<String> = support::text_counts(
            &pool,
            &format!("SELECT format, COUNT(*) FROM photos WHERE {PENDING_WHERE} GROUP BY format ORDER BY 2 DESC"),
        )
        .into_iter()
        .map(|(format, count)| format!("{format}: {count}"))
        .collect();
        report.add(
            "still_pending_by_format",
            by_format.len(),
            by_format.join(", "),
        );
    }
    report.add_throughput(ready.max(1), stats.bytes, &delta);
    let thumb_mb = dir_size(&thumb_dir) as f64 / 1_048_576.0;
    report.rate("thumb_mb", thumb_mb, "MB");

    if let Ok(mut handle) = sidecar.lock() {
        handle.kill();
    }
    report.print(args.json);
    // 缩略图 worker 与 sidecar 读取线程是常驻循环，基准结束时直接退出进程。
    std::process::exit(0);
}

// ─────────────────────────────────────────────────────────
//  watch-register
// ─────────────────────────────────────────────────────────

fn mode_watch_register(args: &Args) -> BenchResult<()> {
    let stats = ensure_dataset(args)?;
    let spec = args.spec();
    let root_text = canonical_text(&spec.root)?;
    let root = PathBuf::from(&root_text);
    let mut report = Report::new("watch-register");
    report.add("tree_files", stats.files, stats.files);

    let (mut watcher, _rx, _ingress) = create_watcher(500).map_err(|e| e.to_string())?;
    // 只度量注册本身：debouncer 首次 watch() 会遍历整棵树并打开每个文件取文件 ID。
    let before = metrics::ProcessCounters::capture();
    let started = Instant::now();
    let registered = watch_folder(&mut watcher, &root);
    let wall = started.elapsed();
    let after = metrics::ProcessCounters::capture();
    let _ = unwatch_folder(&mut watcher, &root);
    drop(watcher);
    registered.map_err(|e| e.to_string())?;

    let delta = after.since(&before, wall);
    let rss_delta = (after.rss_bytes as i64 - before.rss_bytes as i64) as f64 / 1_048_576.0;
    report.secs("watch_register", wall);
    report.add_throughput(stats.files as u64, 0, &delta);
    report.rate("cpu_cores", delta.avg_cores(), "");
    report.add(
        "rss_delta_mb",
        rss_delta.round() as i64,
        format!("{rss_delta:+.0} MB"),
    );
    report.add(
        "peak_rss_mb",
        (after.peak_rss_bytes as f64 / 1_048_576.0).round() as u64,
        format!("{:.0} MB", after.peak_rss_bytes as f64 / 1_048_576.0),
    );
    report.print(args.json);
    Ok(())
}

// ─────────────────────────────────────────────────────────
//  watch-*：真实 notify + 真实的 watcher 消费循环
// ─────────────────────────────────────────────────────────

struct WatchOutcome {
    expected: u64,
    achieved: u64,
    converged: bool,
    /// 文件系统变更结束到数据库反映全部变更的时间。
    converge: Duration,
    /// 文件系统变更本身持续的时长。
    mutate: Duration,
    notes: Vec<(&'static str, serde_json::Value, String)>,
}

fn watch_note(
    key: &'static str,
    value: impl Into<serde_json::Value>,
    display: impl std::fmt::Display,
) -> (&'static str, serde_json::Value, String) {
    (key, value.into(), display.to_string())
}

fn mode_watch(args: &Args) -> BenchResult<()> {
    let spec = args.spec();
    let state = dataset::state_dir(&spec.root);
    // 沙箱放在隐藏目录里：导入模式的全树扫描会跳过它，两边互不污染。
    let watch_dir = state.join("watch");
    let _ = fs::remove_dir_all(&watch_dir);
    fs::create_dir_all(&watch_dir).map_err(|e| e.to_string())?;
    let watch_text = canonical_text(&watch_dir)?;
    let watch_root = PathBuf::from(&watch_text);
    let seed_dir = watch_root.join("seed");
    // 各场景写入的目录都在注册监听之前建好：目录是运行中才出现的话，消费循环
    // 会把它当成“移入了一棵树”而去对账，量的就不是逐个提示的处理了。
    for name in ["seed", "burst", "overflow", "slow"] {
        fs::create_dir_all(watch_root.join(name)).map_err(|e| e.to_string())?;
    }
    let db_path = state.join("library-watch.db");
    support::remove_db(&db_path);
    let pool = support::open_pool(&db_path)?;
    let n = args.n;
    let mut report = Report::new(&args.mode);

    // 预置 n 个已索引文件，等价于用户先导入过这个目录。
    let needs_seed = matches!(
        args.mode.as_str(),
        "watch-rename" | "watch-delete" | "watch-modify" | "watch-saveas"
    );
    let (seed_rows, seed_scan) = if needs_seed {
        for i in 0..n {
            let path = seed_dir.join(format!("IMG_{i:08}.jpg"));
            write_bytes(&path, &dataset::jpeg_bytes(&spec, i, 0)).map_err(|e| e.to_string())?;
        }
        let seed_sink = CountingSink::default();
        let delta = run_scan(pool.clone(), &seed_sink, &watch_text);
        (
            support::scalar(&pool, "SELECT COUNT(*) FROM photos WHERE is_deleted = 0").max(0)
                as u64,
            delta.wall,
        )
    } else {
        (0, Duration::ZERO)
    };
    report.add("seed_rows", seed_rows, seed_rows);
    report.secs("seed_scan", seed_scan);

    // 与 `import_scan` / `start_watcher` 相同的顺序：登记 watched_folders、
    // 注册监听、最后启动消费线程。
    {
        let conn = pool.get().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT OR IGNORE INTO watched_folders (path) VALUES (?1)",
            [&watch_text],
        )
        .map_err(|e| e.to_string())?;
    }
    let sink = CountingSink::default();
    let revision = Arc::new(AtomicU64::new(0));
    let (mut watcher, rx, ingress) = create_watcher(500).map_err(|e| e.to_string())?;
    watch_folder(&mut watcher, &watch_root).map_err(|e| e.to_string())?;
    // 入口持有通道的发送端：不放开它，消费线程不会因为 watcher 被丢弃而退出。
    let stop_ingress = Arc::clone(&ingress);
    let consumer_stats = Arc::new(ConsumerStats::default());
    let consumer = {
        let ctx = WatchContext {
            db: pool.clone(),
            pipeline: None,
            ocr: Arc::new(OcrRuntime::new(false)),
            sink: Arc::new(sink.clone()),
            revision,
            ingress,
            stats: Arc::clone(&consumer_stats),
        };
        std::thread::spawn(move || consumer::run(rx, ctx))
    };
    // 注册之后可能有一批初始事件，先让它们被消化掉。
    std::thread::sleep(Duration::from_millis(1500));

    let before = metrics::ProcessCounters::capture();
    let started = Instant::now();
    let timeout = args.timeout.min(WATCH_TIMEOUT);
    let outcome = match args.mode.as_str() {
        "watch-burst" => watch_burst(&spec, &pool, &watch_root, n, 1, timeout),
        "watch-overflow" => watch_burst(&spec, &pool, &watch_root, n, 8, timeout),
        "watch-rename" => watch_relabel(&pool, &seed_dir, n, "REN", false, timeout),
        "watch-delete" => watch_relabel(&pool, &seed_dir, n, "", true, timeout),
        "watch-modify" => watch_overwrite(&spec, &pool, &seed_dir, n, Overwrite::InPlace, timeout),
        "watch-saveas" => watch_overwrite(&spec, &pool, &seed_dir, n, Overwrite::SaveAs, timeout),
        "watch-slowwrite" => watch_slowwrite(
            &spec,
            &pool,
            &watch_root,
            args.large_mb,
            args.large_files,
            timeout,
        ),
        "watch-treein" => watch_tree_in(&spec, &pool, &watch_root, n, timeout),
        other => Err(format!("unsupported watch mode: {other}")),
    };

    let total = started.elapsed();
    let after = metrics::ProcessCounters::capture();
    // 场景跑完后监听是否还活着。必须先于 drop(watcher)：之后再也没有事件。
    let (watch_alive, alive_wait) = probe_watch_alive(&pool, &watch_root, &spec);
    stop_ingress.close();
    drop(watcher);
    let _ = consumer.join();
    let outcome = outcome?;
    let delta = after.since(&before, total);

    // 消费线程把时间花在了哪里。读取是并行的，那几项是各线程用时之和。
    for (key, micros) in [
        ("consumer_classify_s", &consumer_stats.classify_us),
        ("consumer_settle_s", &consumer_stats.settle_us),
        ("consumer_open_s", &consumer_stats.open_us),
        ("consumer_read_s", &consumer_stats.read_us),
        ("consumer_db_s", &consumer_stats.db_us),
        ("consumer_removed_s", &consumer_stats.removed_us),
    ] {
        report.secs(key, Duration::from_micros(micros.load(Ordering::Relaxed)));
    }
    let read = consumer_stats.read.load(Ordering::Relaxed);
    let applied = consumer_stats.applied.load(Ordering::Relaxed);
    report.add("consumer_read_files", read, read);
    report.add("consumer_applied", applied, applied);

    let coverage = outcome.achieved as f64 / outcome.expected.max(1) as f64 * 100.0;
    report.add("expected", outcome.expected, outcome.expected);
    report.add("achieved", outcome.achieved, outcome.achieved);
    report.rate("coverage_pct", coverage, "%");
    report.add("converged", outcome.converged, outcome.converged);
    report.add("watch_alive_after_run", watch_alive, watch_alive);
    report.secs("watch_alive_wait", alive_wait);
    report.secs("mutate", outcome.mutate);
    report.secs("converge", outcome.converge);
    if outcome.achieved > 0 {
        report.rate(
            "files_per_sec_converge",
            outcome.achieved as f64 / outcome.converge.as_secs_f64().max(1e-9),
            "/ s",
        );
    }
    for (key, value, display) in outcome.notes {
        report.add(key, value, display);
    }
    let c = &sink.0;
    let (added, modified, removed) = (
        c.added_paths.load(Ordering::Relaxed),
        c.modified_paths.load(Ordering::Relaxed),
        c.removed_paths.load(Ordering::Relaxed),
    );
    report.add(
        "event_paths_added_modified_removed",
        format!("{added} / {modified} / {removed}"),
        format!("{added} / {modified} / {removed}"),
    );
    report.add_delta(&delta);
    report.print(args.json);
    Ok(())
}

/// 监听还是不是活的：往监听根里再写一个文件，等它入库。
///
/// notify 的 Windows 后端在通知缓冲区写满之后只打一条 log 就注销这个目录的
/// 监听，不通知回调（`src/windows.rs` 的 `handle_event`）：之后的变化再也收不到
/// 事件，只能靠重启或重新导入。基准里表现为覆盖率停在某个值再不上涨。
/// 消费线程还在消化积压时这个探针要排在积压后面，所以等待上限给得比较宽。
///
/// 返回 (是否入库, 等了多久)。
fn probe_watch_alive(
    pool: &support::DbPool,
    watch_root: &Path,
    spec: &dataset::Spec,
) -> (bool, Duration) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = watch_root.join(format!("ALIVE_{stamp}.jpg"));
    if write_bytes(&path, &dataset::jpeg_bytes(spec, 1, 9)).is_err() {
        return (false, Duration::ZERO);
    }
    let Ok(conn) = pool.get() else {
        return (false, Duration::ZERO);
    };
    let path_text = path.to_string_lossy().into_owned();
    let (_, alive, waited) = wait_until(
        Duration::from_secs(30),
        || u64::from(row_state(&conn, &path_text) == 0),
        1,
    );
    let _ = fs::remove_file(&path);
    (alive, waited)
}

/// 清空一个目录，保留目录本身；目录不存在时建好。
fn clear_dir(dir: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let _ = fs::remove_dir_all(&path);
            } else {
                let _ = fs::remove_file(&path);
            }
        }
        return;
    }
    let _ = fs::create_dir_all(dir);
}

/// 在 `watch/<name>/` 下尽可能快地创建 `n` 个文件，然后等数据库收敛。
fn watch_burst(
    spec: &dataset::Spec,
    pool: &support::DbPool,
    watch_root: &Path,
    n: usize,
    writer_threads: usize,
    timeout: Duration,
) -> BenchResult<WatchOutcome> {
    let dir = watch_root.join(if writer_threads == 1 {
        "burst"
    } else {
        "overflow"
    });
    // 只清空、不删目录本身：目录保持注册监听之前就存在的状态，这里量的才是
    // 逐个提示的处理速度，而不是“新目录出现”触发的对账。
    clear_dir(&dir);
    let per_thread = n.div_ceil(writer_threads);
    let writers = rayon::ThreadPoolBuilder::new()
        .num_threads(writer_threads)
        .build()
        .map_err(|e| e.to_string())?;
    // 返回 (文件数, 总字节数)。
    let ((created, created_bytes), create) = measure(|| {
        writers.install(|| {
            use rayon::prelude::*;
            (0..writer_threads)
                .into_par_iter()
                .map(|thread| {
                    let (mut written, mut bytes) = (0usize, 0u64);
                    for i in 0..per_thread {
                        let index = thread * per_thread + i;
                        if index >= n {
                            break;
                        }
                        let path = dir.join(format!("B_{index:08}.jpg"));
                        let content = dataset::jpeg_bytes(spec, index, 5);
                        if write_bytes(&path, &content).is_ok() {
                            written += 1;
                            bytes += content.len() as u64;
                        }
                    }
                    (written, bytes)
                })
                .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
        })
    });
    let dir_text = dir.to_string_lossy().into_owned();
    let (achieved, converged, converge) = wait_until(
        timeout,
        || count_under(pool, &dir_text, "is_deleted = 0"),
        created as u64,
    );
    let create_rate = created as f64 / create.wall.as_secs_f64().max(1e-9);
    let notes = vec![
        watch_note("created", created, created),
        watch_note(
            "create_mb",
            created_bytes / 1_048_576,
            created_bytes / 1_048_576,
        ),
        watch_note(
            "create_files_per_sec",
            create_rate,
            format!("{create_rate:.0} / s"),
        ),
    ];
    Ok(WatchOutcome {
        expected: created as u64,
        achieved,
        converged,
        converge,
        mutate: create.wall,
        notes,
    })
}

/// 改名（`prefix = "REN"`）或删除（`delete = true`）前 n 个已索引文件。
/// 改名的期望：旧路径标记缺失，且新路径在库可见。
fn watch_relabel(
    pool: &support::DbPool,
    seed_dir: &Path,
    n: usize,
    prefix: &str,
    delete: bool,
    timeout: Duration,
) -> BenchResult<WatchOutcome> {
    let conn = pool.get().map_err(|e| e.to_string())?;
    let mut expected: Vec<(String, String)> = Vec::new();
    let started = Instant::now();
    for i in 0..n {
        let from = seed_dir.join(format!("IMG_{i:08}.jpg"));
        if !from.exists() {
            continue;
        }
        if delete {
            fs::remove_file(&from).map_err(|e| e.to_string())?;
            expected.push((from.to_string_lossy().into_owned(), String::new()));
        } else {
            let to = seed_dir.join(format!("{prefix}_{i:08}.jpg"));
            fs::rename(&from, &to).map_err(|e| e.to_string())?;
            expected.push((
                from.to_string_lossy().into_owned(),
                to.to_string_lossy().into_owned(),
            ));
        }
    }
    let mutate = started.elapsed();

    let probe = || -> u64 {
        expected
            .iter()
            .filter(|(from, to)| {
                row_state(&conn, from) == 1 && (delete || row_state(&conn, to) == 0)
            })
            .count() as u64
    };
    let (achieved, converged, converge) = wait_until(timeout, probe, expected.len() as u64);

    let old_missing = expected
        .iter()
        .filter(|(from, _)| row_state(&conn, from) == 1)
        .count() as u64;
    let new_active = expected
        .iter()
        .filter(|(_, to)| !delete && row_state(&conn, to) == 0)
        .count() as u64;
    let notes = vec![
        watch_note("old_path_marked_missing", old_missing, old_missing),
        watch_note("new_path_active", new_active, new_active),
    ];
    Ok(WatchOutcome {
        expected: expected.len() as u64,
        achieved,
        converged,
        converge,
        mutate,
        notes,
    })
}

/// 内容变了、路径没变的两种写法。
#[derive(Clone, Copy, PartialEq)]
enum Overwrite {
    /// 原地改写：截断后写入新内容。
    InPlace,
    /// 编辑器的“写临时文件再改名覆盖”。
    SaveAs,
}

/// 改写 n 个已索引文件的内容。期望：这一行的哈希被更新，并且仍然在库可见。
fn watch_overwrite(
    spec: &dataset::Spec,
    pool: &support::DbPool,
    seed_dir: &Path,
    n: usize,
    how: Overwrite,
    timeout: Duration,
) -> BenchResult<WatchOutcome> {
    let conn = pool.get().map_err(|e| e.to_string())?;
    let file_state = |path: &str| -> Option<(String, i64)> {
        conn.query_row(
            "SELECT file_hash, is_deleted FROM photos WHERE file_path = ?1",
            [path],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok()
    };
    // (路径, 旧哈希, 新哈希)
    let mut targets: Vec<(String, String, String)> = Vec::new();
    let started = Instant::now();
    for i in 0..n {
        let path = seed_dir.join(format!("IMG_{i:08}.jpg"));
        let path_text = path.to_string_lossy().into_owned();
        let Some((old_hash, 0)) = file_state(&path_text) else {
            continue;
        };
        let bytes = dataset::jpeg_bytes(spec, 2_000_000 + i, 7);
        if how == Overwrite::SaveAs {
            let tmp = seed_dir.join(format!("IMG_{i:08}.savetmp"));
            write_bytes(&tmp, &bytes).map_err(|e| e.to_string())?;
            fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        } else {
            write_bytes(&path, &bytes).map_err(|e| e.to_string())?;
        }
        targets.push((path_text, old_hash, hasher::hash_bytes(&bytes)));
    }
    let mutate = started.elapsed();

    let probe = || -> u64 {
        targets
            .iter()
            .filter(|(path, _, hash)| {
                matches!(
                    file_state(path),
                    Some((stored, 0)) if stored == *hash
                )
            })
            .count() as u64
    };
    let (achieved, converged, converge) = wait_until(timeout, probe, targets.len() as u64);

    let stale_visible = targets
        .iter()
        .filter(|(path, old, _)| {
            matches!(
                file_state(path),
                Some((stored, 0)) if stored == *old
            )
        })
        .count() as u64;
    let missing = targets
        .iter()
        .filter(|(path, _, _)| matches!(file_state(path), Some((_, 1))))
        .count() as u64;
    let notes = vec![
        watch_note("rows_hash_updated", achieved, achieved),
        watch_note("rows_stale_but_visible", stale_visible, stale_visible),
        watch_note("rows_marked_missing", missing, missing),
    ];
    Ok(WatchOutcome {
        expected: targets.len() as u64,
        achieved,
        converged,
        converge,
        mutate,
        notes,
    })
}

/// 把一整棵目录树移进监听根（同一个卷上的改名）。期望：树里的每个文件都入库。
///
/// 文件系统只为目录本身发一个事件，里面的文件一个都没有：消费循环据此对它
/// 所在的监听根做一次对账。
fn watch_tree_in(
    spec: &dataset::Spec,
    pool: &support::DbPool,
    watch_root: &Path,
    n: usize,
    timeout: Duration,
) -> BenchResult<WatchOutcome> {
    // 树先建在沙箱里、监听根之外。沙箱是隐藏目录，不在任何监听之下。
    let staging = watch_root
        .parent()
        .ok_or_else(|| "the watch root has no parent directory".to_string())?
        .join("tree-in");
    let target = watch_root.join("tree");
    let _ = fs::remove_dir_all(&staging);
    let _ = fs::remove_dir_all(&target);
    for i in 0..n {
        let relative = format!(
            "{:04}/{:02}/IMG_{i:08}.jpg",
            2000 + (i / 600) % 20,
            (i / 50) % 12 + 1
        );
        let path = staging.join(relative);
        write_bytes(&path, &dataset::jpeg_bytes(spec, i, 3)).map_err(|e| e.to_string())?;
    }

    let started = Instant::now();
    fs::rename(&staging, &target).map_err(|e| e.to_string())?;
    let mutate = started.elapsed();

    let target_text = target.to_string_lossy().into_owned();
    let (achieved, converged, converge) = wait_until(
        timeout,
        || count_under(pool, &target_text, "is_deleted = 0"),
        n as u64,
    );

    Ok(WatchOutcome {
        expected: n as u64,
        achieved,
        converged,
        converge,
        mutate,
        notes: Vec::new(),
    })
}

/// 边写边读：以约 1 MB / 15 ms 的速度写入一个大文件，期间持续记录数据库里
/// 出现过的 (size, hash, width, height) 状态。写完 3 秒后最终状态必须与文件一致。
///
/// 这是时序竞争，单次结果不稳定：重复 `trials` 次，统计最终状态过期的次数。
fn watch_slowwrite(
    spec: &dataset::Spec,
    pool: &support::DbPool,
    watch_root: &Path,
    size_mb: u64,
    trials: usize,
    timeout: Duration,
) -> BenchResult<WatchOutcome> {
    let dir = watch_root.join("slow");
    clear_dir(&dir);
    let head = dataset::jpeg_bytes(spec, 9_000_000, 3);
    let block = noise_block(1 << 20, 0x1234_5678);

    let mut full = head.clone();
    for _ in 0..size_mb {
        full.extend_from_slice(&block);
    }
    let expected_size = full.len() as u64;
    let expected_hash = hasher::hash_bytes(&full);
    drop(full);

    let conn = pool.get().map_err(|e| e.to_string())?;
    let (mut stale, mut mutate) = (0u64, Duration::ZERO);
    let (mut converged_any, mut first_converge) = (false, Duration::ZERO);
    let mut stale_states = String::new();
    for trial in 0..trials {
        let path = dir.join(format!("BIG_{trial:08}.jpg"));
        let writer = {
            let (path, head, block) = (path.clone(), head.clone(), block.clone());
            std::thread::spawn(move || -> std::io::Result<()> {
                let mut file = File::create(&path)?;
                file.write_all(&head)?;
                for _ in 0..size_mb {
                    file.write_all(&block)?;
                    std::thread::sleep(Duration::from_millis(15));
                }
                file.flush()
            })
        };

        let file_text = path.to_string_lossy().into_owned();
        let mut observed: Vec<String> = Vec::new();
        let mut probe = || -> u64 {
            let row: Option<(i64, String, i32, i32)> = conn
                .query_row(
                    "SELECT file_size, file_hash, width, height FROM photos \
                     WHERE file_path = ?1 AND is_deleted = 0",
                    [&file_text],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .ok();
            let Some((size, hash, width, height)) = row else {
                return 0;
            };
            let state = format!("{size} bytes / {hash} / {width}x{height}");
            if !observed.contains(&state) {
                observed.push(state);
            }
            u64::from(size as u64 == expected_size && hash == expected_hash)
        };

        let started = Instant::now();
        let deadline = started + timeout;
        let mut finished_at: Option<Instant> = None;
        let mut matched_at: Option<Duration> = None;
        while Instant::now() < deadline {
            let matched = probe() == 1;
            if writer.is_finished() {
                let at = *finished_at.get_or_insert_with(Instant::now);
                mutate = mutate.max(at - started);
                // 写完后多等 3 秒：之后到达的修改事件可能把状态改对，也可能改坏。
                if matched && at.elapsed() >= Duration::from_secs(3) {
                    matched_at = Some(started.elapsed());
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = writer.join();

        if probe() == 1 {
            if !converged_any {
                first_converge = matched_at.unwrap_or(timeout);
            }
            converged_any = true;
        } else {
            stale += 1;
            if stale_states.is_empty() {
                stale_states = observed.join("  |  ");
            }
        }
    }

    let notes = vec![
        watch_note(
            "file_mb",
            (expected_size as f64 / 1_048_576.0).round() as u64,
            format!("{:.0} MB", expected_size as f64 / 1_048_576.0),
        ),
        watch_note("stale_trials", stale, stale),
        watch_note("stale_db_states", stale_states.clone(), stale_states),
    ];
    Ok(WatchOutcome {
        expected: trials as u64,
        achieved: trials as u64 - stale,
        converged: stale == 0 && converged_any,
        converge: first_converge,
        mutate,
        notes,
    })
}

fn noise_block(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed;
    let mut block = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        block.push(state as u8);
    }
    block
}

// ─────────────────────────────────────────────────────────
//  main
// ─────────────────────────────────────────────────────────

fn main() {
    let args = Args::parse().unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(2);
    });
    if args.scan_threads.is_some() || args.scan_reads.is_some() {
        let budget = ReadBudget::new(
            args.scan_threads.unwrap_or_else(default_threads),
            args.scan_reads.unwrap_or(DEFAULT_READ_PERMITS),
        );
        let _ = SCAN_BUDGET.set(budget);
    }
    let result = match args.mode.as_str() {
        "help" | "" => {
            println!("{HELP}");
            return;
        }
        "generate" => mode_generate(&args),
        "stages" => mode_stages(&args),
        "webp" => mode_webp(&args),
        "cold" | "noop" | "modify" | "touch" | "churn" | "large" => mode_import(&args),
        "thumbs" => mode_thumbs(&args),
        "perm" => mode_perm(&args),
        "watch-register" => mode_watch_register(&args),
        "exif-probe" => mode_exif_probe(&args),
        other if other.starts_with("watch-") => mode_watch(&args),
        other => Err(format!("unknown mode: {other}")),
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
