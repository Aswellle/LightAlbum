//! 真实文件集生成器。
//!
//! 目标是给基准提供“真实存在于磁盘、能被生产代码完整处理”的照片文件，而不是
//! 内存里的合成数组：
//! - JPEG / PNG / WebP 由本模块渲染并编码；JPEG 带真实的 EXIF APP1 段。
//! - HEIC / HEIF / AVIF / RAW 无法凭空合成，使用调用方提供的真实样本逐份复制。
//!
//! 同一格式、同一变体的像素完全相同，唯一性来自写进容器的编号：JPEG 用 COM 段，
//! PNG / WebP 在文件尾追加注释。这样每张照片的 xxHash64 都不同，缩略图不会被按
//! 内容去重，而解码器看到的仍然是合法图像（生成后会实际解码一次做校验）。
//!
//! 目录结构模拟真实图库的嵌套：`<root>/<年>/<月>/<日>/IMG_<序号>.<ext>`。
//! 基准自身的状态（数据库、缩略图、基础图像）放在 `<root>/.la-bench/` 下，
//! 以 `.` 开头的目录会被生产的遍历器跳过。

use image::{
    codecs::jpeg::JpegEncoder,
    codecs::png::{CompressionType, FilterType, PngEncoder},
    ImageEncoder, Rgb, RgbImage,
};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// 每个格式的基础图像变体数。
pub const VARIANTS: usize = 4;

/// 提供样本时，每 20 张里的最后一张换成真实样本（5%）。
const SAMPLE_EVERY: usize = 20;

/// JPEG 80% / PNG 10% / WebP 10%。
fn format_of(index: usize) -> Format {
    match index % 10 {
        8 => Format::Png,
        9 => Format::WebP,
        _ => Format::Jpeg,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Jpeg,
    Png,
    WebP,
}

impl Format {
    pub fn ext(self) -> &'static str {
        match self {
            Format::Jpeg => "jpg",
            Format::Png => "png",
            Format::WebP => "webp",
        }
    }

    pub fn of_path(path: &Path) -> Option<&'static str> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "jpg" | "jpeg" => "jpg",
            "png" => "png",
            "webp" => "webp",
            "heic" | "heif" => "heic",
            "avif" => "avif",
            "cr2" | "cr3" | "nef" | "arw" | "dng" | "orf" | "rw2" | "raf" => "raw",
            _ => return None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Spec {
    pub root: PathBuf,
    pub count: usize,
    pub width: u32,
    pub height: u32,
    /// 在年 / 月 / 日之前再嵌这么多次目录；大于 12 时路径会超过 Windows 的
    /// MAX_PATH（260 字符），用来验证长路径。
    pub depth: usize,
    /// 真实样本（HEIC / HEIF / AVIF / RAW）的路径，按需在构造时读取一次。
    pub samples: Vec<PathBuf>,
}

impl Spec {
    pub fn new(
        root: PathBuf,
        count: usize,
        width: u32,
        height: u32,
        depth: usize,
        samples: Option<PathBuf>,
    ) -> Self {
        Self {
            root,
            count,
            width,
            height,
            depth,
            samples: samples.map(|dir| list_samples(&dir)).unwrap_or_default(),
        }
    }

    fn is_sample_index(&self, index: usize) -> bool {
        !self.samples.is_empty() && index % SAMPLE_EVERY == SAMPLE_EVERY - 1
    }

    fn is_regular_index(&self, index: usize) -> bool {
        !self.is_sample_index(index)
    }

    fn sample_source(&self, index: usize) -> Option<&Path> {
        if !self.is_sample_index(index) {
            return None;
        }
        self.samples
            .get((index / SAMPLE_EVERY) % self.samples.len())
            .map(PathBuf::as_path)
    }

    fn regular_path(&self, index: usize) -> PathBuf {
        let year = 2015 + (index % 10) as i32;
        let month = 1 + (index / 10) % 12;
        let day = 1 + (index / 120) % 28;
        let mut dir = self.root.clone();
        for level in 0..self.depth {
            dir = dir.join(format!("level_{level:02}_xxxxxxxxxxxx"));
        }
        dir.join(format!("{year}"))
            .join(format!("{month:02}"))
            .join(format!("{day:02}"))
            .join(format!("IMG_{index:08}.{}", format_of(index).ext()))
    }

    fn sample_path(&self, index: usize) -> Option<PathBuf> {
        let source = self.sample_source(index)?;
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("bin")
            .to_ascii_lowercase();
        let stem = source
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("sample")
            .replace([' ', '.'], "_");
        Some(
            self.root
                .join("samples")
                .join(format!("{stem}_{index:08}.{ext}")),
        )
    }

    /// 第 `index` 个文件的路径；样本序号但没有样本时为 `None`。
    pub fn path_for(&self, index: usize) -> Option<PathBuf> {
        self.sample_path(index)
            .or_else(|| Some(self.regular_path(index)))
    }

    pub fn is_regular(&self, index: usize) -> bool {
        self.is_regular_index(index)
    }
}

/// 样本的分配方式变化时递增，让已有数据集重新生成。
const LAYOUT_VERSION: u32 = 3;

/// 列出样本目录里的真实样本，并按格式族轮转排序（avif → heic → 其它 → raw）：
/// 样本位很少时也能覆盖到 HEIC / AVIF，而不是全被数量最多的 RAW 占满。
fn list_samples(dir: &Path) -> Vec<PathBuf> {
    fn visit(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                visit(&path, out);
            } else if light_album_lib::scanner::is_supported(&path) {
                out.push(path);
            }
        }
    }
    let mut found = Vec::new();
    visit(dir, &mut found);

    let mut families: BTreeMap<&'static str, Vec<PathBuf>> = BTreeMap::new();
    for path in found {
        families
            .entry(Format::of_path(&path).unwrap_or("other"))
            .or_default()
            .push(path);
    }
    let mut out = Vec::new();
    loop {
        let mut taken = false;
        for (_, members) in families.iter_mut() {
            if !members.is_empty() {
                out.push(members.remove(0));
                taken = true;
            }
        }
        if !taken {
            return out;
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GeneratedStats {
    pub files: usize,
    pub bytes: u64,
    pub sample_files: usize,
    pub skipped: bool,
}

pub fn state_dir(root: &Path) -> PathBuf {
    root.join(".la-bench")
}

// ─────────────────────────────────────────────────────────
//  渲染与编码
// ─────────────────────────────────────────────────────────

fn noise(x: u32, y: u32, variant: u32) -> u32 {
    let mut h = x.wrapping_mul(0x9E37_79B1)
        ^ y.wrapping_mul(0x85EB_CA77).rotate_left(7)
        ^ variant.wrapping_mul(0xC2B2_AE3D);
    h ^= h >> 15;
    h.wrapping_mul(0x2545_F491)
}

/// 平滑渐变叠加细粒度噪声：接近真实照片的熵，压缩后体积有代表性。
fn render(variant: usize, width: u32, height: u32, amplitude: i32) -> RgbImage {
    const BASE: [[i32; 3]; VARIANTS] = [
        [96, 148, 204],
        [82, 128, 92],
        [204, 158, 108],
        [140, 136, 150],
    ];
    let base = BASE[variant % VARIANTS];
    let v = variant as f32;
    RgbImage::from_fn(width, height, |x, y| {
        let shade = 0.78
            + 0.18 * ((x as f32 * 0.013 + v).sin() * (y as f32 * 0.010 - v).cos())
            + 0.08 * (y as f32 / height as f32 - 0.5);
        let span = 2 * amplitude as u32 + 1;
        let n = (noise(x, y, variant as u32) % span) as i32 - amplitude;
        let channel = |c: i32| ((c as f32 * shade) as i32 + n).clamp(0, 255) as u8;
        Rgb([channel(base[0]), channel(base[1]), channel(base[2])])
    })
}

/// 用 kamadak-exif 的写入器构造一段真实可解析的 TIFF，再包成 APP1。
fn exif_app1(variant: usize, width: u32, height: u32) -> Vec<u8> {
    use exif::{experimental::Writer, Field, In, Rational, SRational, Tag, Value};
    let ascii = |s: &str| Value::Ascii(vec![s.as_bytes().to_vec()]);
    let rational = |num: u32, denom: u32| Value::Rational(vec![Rational { num, denom }]);
    let primary = |tag, value| Field {
        tag,
        ifd_num: In::PRIMARY,
        value,
    };
    let coord = |d: u32, m: u32, s: u32| {
        Value::Rational(vec![
            Rational { num: d, denom: 1 },
            Rational { num: m, denom: 1 },
            Rational { num: s, denom: 100 },
        ])
    };

    let fields = vec![
        primary(Tag::ImageWidth, Value::Long(vec![width])),
        primary(Tag::ImageLength, Value::Long(vec![height])),
        primary(Tag::BitsPerSample, Value::Short(vec![8, 8, 8])),
        primary(Tag::Compression, Value::Short(vec![6])),
        primary(Tag::PhotometricInterpretation, Value::Short(vec![2])),
        primary(Tag::Make, ascii("LightAlbum")),
        primary(Tag::Model, ascii(&format!("Bench X{variant}"))),
        primary(Tag::Orientation, Value::Short(vec![1])),
        primary(Tag::XResolution, rational(72, 1)),
        primary(Tag::YResolution, rational(72, 1)),
        primary(Tag::ResolutionUnit, Value::Short(vec![2])),
        primary(Tag::DateTime, ascii("2024:06:15 10:30:00")),
        primary(Tag::ExposureTime, rational(1, 250)),
        primary(Tag::FNumber, rational(28, 10)),
        primary(Tag::PhotographicSensitivity, Value::Short(vec![400])),
        primary(
            Tag::ExposureBiasValue,
            Value::SRational(vec![SRational { num: -1, denom: 3 }]),
        ),
        primary(Tag::DateTimeOriginal, ascii("2024:06:15 10:30:00")),
        primary(Tag::DateTimeDigitized, ascii("2024:06:15 10:30:00")),
        primary(Tag::FocalLength, rational(50, 1)),
        primary(Tag::LensModel, ascii("RF 50mm F1.8")),
        primary(Tag::PixelXDimension, Value::Long(vec![width])),
        primary(Tag::PixelYDimension, Value::Long(vec![height])),
        primary(Tag::GPSLatitudeRef, ascii("N")),
        primary(Tag::GPSLatitude, coord(35, 41, 1234)),
        primary(Tag::GPSLongitudeRef, ascii("E")),
        primary(Tag::GPSLongitude, coord(139, 46, 5678)),
    ];

    let mut writer = Writer::new();
    for field in &fields {
        writer.push_field(field);
    }
    let mut tiff = std::io::Cursor::new(Vec::new());
    writer.write(&mut tiff, true).expect("write synthetic EXIF");
    let tiff = tiff.into_inner();

    let mut app1 = Vec::with_capacity(tiff.len() + 12);
    app1.extend_from_slice(&[0xFF, 0xE1]);
    app1.extend_from_slice(&((tiff.len() + 8) as u16).to_be_bytes());
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(&tiff);
    app1
}

fn encode_base(format: Format, variant: usize, width: u32, height: u32) -> Vec<u8> {
    match format {
        Format::Jpeg => {
            let img = render(variant, width, height, 12);
            let mut jpeg = Vec::new();
            JpegEncoder::new_with_quality(&mut jpeg, 85)
                .encode_image(&img)
                .expect("encode base jpeg");
            let app1 = exif_app1(variant, width, height);
            let mut out = Vec::with_capacity(jpeg.len() + app1.len());
            out.extend_from_slice(&jpeg[..2]);
            // 有 JFIF APP0 时把 EXIF 放在它后面，保持 JFIF 要求的段顺序。
            let insert_at = if jpeg[2..4] == [0xFF, 0xE0] {
                4 + u16::from_be_bytes([jpeg[4], jpeg[5]]) as usize
            } else {
                2
            };
            out.extend_from_slice(&jpeg[2..insert_at]);
            out.extend_from_slice(&app1);
            out.extend_from_slice(&jpeg[insert_at..]);
            out
        }
        // 噪声幅度决定压缩后的体积：PNG 接近截图（低噪声），WebP 接近照片。
        Format::Png => {
            let img = render(variant, width, height, 1);
            let mut out = Vec::new();
            PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive)
                .write_image(img.as_raw(), width, height, image::ExtendedColorType::Rgb8)
                .expect("encode base png");
            out
        }
        Format::WebP => {
            let img = render(variant, width, height, 10);
            webp::Encoder::from_rgb(img.as_raw(), width, height)
                .encode(80.0)
                .to_vec()
        }
    }
}

fn base_dir(spec: &Spec) -> PathBuf {
    state_dir(&spec.root).join("bases")
}

fn base_path(spec: &Spec, format: Format, variant: usize) -> PathBuf {
    base_dir(spec).join(format!("base_{variant}.{}", format.ext()))
}

/// 基础图像缓存在 `<root>/.la-bench/bases/`，供后续进程（变更、新增）复用。
fn read_or_build_base(spec: &Spec, format: Format, variant: usize) -> Vec<u8> {
    let path = base_path(spec, format, variant);
    if let Ok(bytes) = fs::read(&path) {
        return bytes;
    }
    fs::create_dir_all(base_dir(spec)).expect("create base dir");
    let bytes = encode_base(format, variant, spec.width, spec.height);
    fs::write(&path, &bytes).expect("write base");
    bytes
}

/// 在基础图像上写入唯一编号，得到内容不同但像素相同的文件。
fn with_marker(base: &[u8], format: Format, marker: &str) -> Vec<u8> {
    match format {
        Format::Jpeg => {
            let payload = marker.as_bytes();
            let mut out = Vec::with_capacity(base.len() + payload.len() + 4);
            out.extend_from_slice(&base[..2]);
            out.extend_from_slice(&[0xFF, 0xFE]);
            out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(payload);
            out.extend_from_slice(&base[2..]);
            out
        }
        Format::Png | Format::WebP => {
            let mut out = Vec::with_capacity(base.len() + marker.len() + 1);
            out.extend_from_slice(base);
            out.push(b'\n');
            out.extend_from_slice(marker.as_bytes());
            out
        }
    }
}

fn write_file(path: &Path, bytes: &[u8], modified: SystemTime) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.set_modified(modified)?;
    Ok(())
}

/// 文件 mtime 的基准时间点加上序号秒：各文件 mtime 稳定且互不相同。
fn mtime_for(index: usize) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::new(1_600_000_000 + index as u64, 0)
}

fn regular_bytes(spec: &Spec, index: usize, generation: u32) -> Vec<u8> {
    let format = format_of(index);
    let base = read_or_build_base(spec, format, index % VARIANTS);
    with_marker(&base, format, &format!("la-bench:{index}:{generation}"))
}

// ─────────────────────────────────────────────────────────
//  生成与变更
// ─────────────────────────────────────────────────────────

fn layout_marker(spec: &Spec) -> String {
    format!(
        "layout={}\ncount={}\nwidth={}\nheight={}\ndepth={}\nsamples={}\n",
        LAYOUT_VERSION,
        spec.count,
        spec.width,
        spec.height,
        spec.depth,
        spec.samples.len()
    )
}

/// 只读统计一个目录树当前的规模（跳过隐藏目录），不写入任何文件。
pub fn survey(root: &Path) -> GeneratedStats {
    let paths = list_files(root);
    GeneratedStats {
        files: paths.len(),
        bytes: paths.iter().map(|path| file_bytes(path)).sum(),
        sample_files: 0,
        skipped: true,
    }
}

/// 确保数据集存在并返回它当前的规模。
///
/// - 清单与规格一致：直接统计（churn 等模式改过文件后数量以实际为准）。
/// - 目录里还没有任何东西：生成。
/// - 其它情况一律拒绝：同一目录里换掉数据集会让前后对比失效，
///   目录是用户自己的照片库时更不能往里写合成文件。
pub fn ensure(spec: &Spec, threads: usize) -> std::io::Result<GeneratedStats> {
    let marker = layout_marker(spec);
    let marker_path = state_dir(&spec.root).join("manifest.txt");
    if let Ok(existing) = fs::read_to_string(&marker_path) {
        if existing != marker {
            return Err(std::io::Error::other(format!(
                "{} was generated with a different spec.\n  existing:  {}\n  requested: {}\n\
                 Use another --dir, or delete this directory to regenerate.",
                spec.root.display(),
                existing.replace('\n', ", "),
                marker.replace('\n', ", ")
            )));
        }
        return Ok(survey(&spec.root));
    }
    // 没有清单：除了基准自己的状态目录之外，目录必须没有内容。
    let occupied = fs::read_dir(&spec.root)
        .map(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name() != ".la-bench")
        })
        .unwrap_or(false);
    if occupied {
        return Err(std::io::Error::other(format!(
            "{} is not empty and is not a benchmark dataset; \
             refusing to write into it (use another --dir)",
            spec.root.display()
        )));
    }
    generate(spec, threads)
}

/// 生成整个文件集（调用方已确认目录没有内容）。
pub fn generate(spec: &Spec, threads: usize) -> std::io::Result<GeneratedStats> {
    let marker = layout_marker(spec);
    let marker_path = state_dir(&spec.root).join("manifest.txt");

    // 先把全部基础图像准备好，再并行写文件。
    for format in [Format::Jpeg, Format::Png, Format::WebP] {
        for variant in 0..VARIANTS {
            read_or_build_base(spec, format, variant);
        }
    }
    fs::create_dir_all(spec.root.join("samples"))?;

    let indices: Vec<usize> = (0..spec.count).collect();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .expect("build generator pool");
    let written: Vec<(usize, u64, bool)> = pool.install(|| {
        use rayon::prelude::*;
        indices
            .par_iter()
            .filter_map(|&index| {
                let path = spec.path_for(index)?;
                let (bytes, is_sample) = match spec.sample_source(index) {
                    Some(source) => (fs::read(source).ok()?, true),
                    None => (regular_bytes(spec, index, 0), false),
                };
                write_file(&path, &bytes, mtime_for(index)).ok()?;
                Some((index, bytes.len() as u64, is_sample))
            })
            .collect()
    });

    validate(spec)?;

    fs::create_dir_all(state_dir(&spec.root))?;
    fs::write(&marker_path, marker)?;

    let stats = GeneratedStats {
        files: written.len(),
        bytes: written.iter().map(|(_, bytes, _)| *bytes).sum(),
        sample_files: written.iter().filter(|(_, _, s)| *s).count(),
        skipped: false,
    };
    if stats.files != spec.count {
        return Err(std::io::Error::other(format!(
            "generated {} files, expected {}",
            stats.files, spec.count
        )));
    }
    Ok(stats)
}

/// 生成后实际解码每个格式的第一个文件，再用生产的 EXIF 解析器读一张 JPEG：
/// 确认编号注入没有破坏图像，合成的 EXIF 能被生产代码读到。
fn validate(spec: &Spec) -> std::io::Result<()> {
    for format in [Format::Jpeg, Format::Png, Format::WebP] {
        let Some(index) = (0..spec.count).find(|&i| format_of(i) == format && spec.is_regular(i))
        else {
            continue;
        };
        let path = spec.regular_path(index);
        let decoded = image::open(&path)
            .map_err(|e| std::io::Error::other(format!("{}: {e}", path.display())))?;
        if (decoded.width(), decoded.height()) != (spec.width, spec.height) {
            return Err(std::io::Error::other(format!(
                "{}: decoded {}x{}, expected {}x{}",
                path.display(),
                decoded.width(),
                decoded.height(),
                spec.width,
                spec.height
            )));
        }
    }
    let jpeg = (0..spec.count).find(|&i| format_of(i) == Format::Jpeg && spec.is_regular(i));
    if let Some(index) = jpeg {
        let path = spec.regular_path(index);
        let data = light_album_lib::metadata::exif::extract(&path)
            .map_err(|e| std::io::Error::other(format!("{}: {e}", path.display())))?;
        if data.camera_make.as_deref() != Some("LightAlbum") || data.width != Some(spec.width) {
            return Err(std::io::Error::other(format!(
                "{}: synthetic EXIF not readable by the production parser \
                 (make {:?}, width {:?})",
                path.display(),
                data.camera_make,
                data.width
            )));
        }
    }
    Ok(())
}

/// 按比例挑选常规文件的序号：从第 `offset` 个开始每 `100/pct` 个取一个，
/// 避免全部聚在前缀。不同 `offset` 得到互不重叠的集合（供新增 / 删除 / 改名分摊）。
pub fn pick_regular_from(spec: &Spec, pct: f64, offset: usize) -> Vec<usize> {
    let total = (spec.count as f64 * pct / 100.0).round().max(1.0) as usize;
    let step = (100.0 / pct).round().max(1.0) as usize;
    (0..spec.count)
        .filter(|&i| spec.is_regular(i))
        .skip(offset)
        .step_by(step)
        .take(total)
        .collect()
}

pub fn pick_regular(spec: &Spec, pct: f64) -> Vec<usize> {
    pick_regular_from(spec, pct, 7)
}

/// 第 `index` 个变体的 JPEG 加编号后的完整字节；watcher 基准用它写入任意路径。
pub fn jpeg_bytes(spec: &Spec, index: usize, generation: u32) -> Vec<u8> {
    let base = read_or_build_base(spec, Format::Jpeg, index % VARIANTS);
    with_marker(
        &base,
        Format::Jpeg,
        &format!("la-bench:{index}:{generation}"),
    )
}

fn bumped_mtime(spec: &Spec, index: usize) -> SystemTime {
    mtime_for(spec.count + 10_000 + index)
}

/// 改写这些文件的内容（新的编号），并把 mtime 推迟到晚于首次导入。
pub fn modify(spec: &Spec, indices: &[usize], generation: u32) -> std::io::Result<usize> {
    let mut changed = 0;
    for &index in indices {
        let path = spec.regular_path(index);
        if !path.exists() {
            continue;
        }
        let bytes = regular_bytes(spec, index, generation);
        write_file(&path, &bytes, bumped_mtime(spec, index))?;
        changed += 1;
    }
    Ok(changed)
}

/// 只更新 mtime，内容不变（模拟 touch / 同步工具改时间戳）。
pub fn touch(spec: &Spec, indices: &[usize]) -> std::io::Result<usize> {
    let mut changed = 0;
    for &index in indices {
        let path = spec.regular_path(index);
        if !path.exists() {
            continue;
        }
        File::options()
            .write(true)
            .open(&path)?
            .set_modified(bumped_mtime(spec, index))?;
        changed += 1;
    }
    Ok(changed)
}

/// 新增 `count` 个文件，序号从 `first` 开始。
pub fn add(spec: &Spec, first: usize, count: usize) -> std::io::Result<usize> {
    let mut added = 0;
    for index in first..first + count {
        let Some(path) = spec.path_for(index) else {
            continue;
        };
        if path.exists() {
            return Err(std::io::Error::other(format!(
                "{} already exists (dataset count is stale)",
                path.display()
            )));
        }
        let bytes = match spec.sample_source(index) {
            Some(source) => fs::read(source)?,
            None => regular_bytes(spec, index, 0),
        };
        write_file(&path, &bytes, mtime_for(index))?;
        added += 1;
    }
    Ok(added)
}

/// 删除这些文件。
pub fn remove(spec: &Spec, indices: &[usize]) -> std::io::Result<usize> {
    let mut removed = 0;
    for &index in indices {
        if let Some(path) = spec.path_for(index) {
            if path.exists() {
                fs::remove_file(&path)?;
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// 把这些文件改名为 `*_renamed.<ext>`（同一目录内改名）。
pub fn rename(spec: &Spec, indices: &[usize]) -> std::io::Result<usize> {
    let mut renamed = 0;
    for &index in indices {
        let Some(path) = spec.path_for(index) else {
            continue;
        };
        if !path.exists() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("jpg")
            .to_string();
        let target = path.with_file_name(format!("IMG_{index:08}_renamed.{ext}"));
        fs::rename(&path, &target)?;
        renamed += 1;
    }
    Ok(renamed)
}

/// 追加若干“大文件”：合法 JPEG 后面跟伪随机尾部，解码头仍然有效，
/// 用来测哈希吞吐与大文件处理期间的内存。
pub fn add_large(spec: &Spec, first: usize, count: usize, size_mb: u64) -> std::io::Result<usize> {
    let base = read_or_build_base(spec, Format::Jpeg, 0);
    let dir = spec.root.join("large");
    fs::create_dir_all(&dir)?;
    let block_len = 1024 * 1024;
    let mut state: u32 = 0x9E37_79B9;
    for n in 0..count {
        let index = first + n;
        let path = dir.join(format!("BIG_{index:08}.jpg"));
        let mut file = File::create(&path)?;
        file.write_all(&with_marker(
            &base,
            Format::Jpeg,
            &format!("la-bench-large:{index}"),
        ))?;
        for _ in 0..size_mb {
            let mut block = vec![0u8; block_len];
            for b in block.iter_mut() {
                state = noise(state.wrapping_add(1), state, 7);
                *b = state as u8;
            }
            file.write_all(&block)?;
        }
        file.set_modified(mtime_for(index))?;
    }
    Ok(count)
}

/// 列出文件集中当前存在、且被生产扫描器视为支持格式的文件（跳过隐藏目录）。
pub fn list_files(root: &Path) -> Vec<PathBuf> {
    fn visit(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let hidden = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with('.'));
            if hidden {
                continue;
            }
            if path.is_dir() {
                visit(&path, out);
            } else if light_album_lib::scanner::is_supported(&path) {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    visit(root, &mut out);
    out
}

pub fn file_bytes(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}
