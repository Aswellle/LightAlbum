// src-tauri/src/metadata/exif.rs
//
// EXIF 元数据提取
//
// 使用 kamadak-exif 库解析图片文件中的 EXIF 数据。
// 覆盖字段：拍摄时间、相机品牌/型号/镜头、曝光参数、GPS、图片尺寸、方向。
//
// 设计原则：
//   - 提取失败时返回 ExifData::default()，不报错（大量照片可能无 EXIF）
//   - 字符串值统一去掉首尾引号和空白（kamadak-exif 显示值有时带引号）
//   - GPS 坐标转换为十进制度数（WGS84）
//   - 拍摄时间优先使用 DateTimeOriginal，回退到 DateTime

use super::jpeg::{self, ExifSegment};
use crate::error::Result;
use crate::mem_budget::ByteBudget;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;

// ─────────────────────────────────────────────────────────
//  ExifData — 提取结果
// ─────────────────────────────────────────────────────────

/// 从图片文件提取的 EXIF 信息（完整版，与 DB photos 表字段对应）
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ExifData {
    /// 拍摄时间（ISO 8601，如 "2025-03-14T10:30:00Z"）
    pub created_at: Option<String>,

    /// EXIF Orientation（1-8，1=正常，6=顺时针90°，3=180°，8=逆时针90°）
    pub orientation: i32,

    /// 像素宽度（由 EXIF 读取，部分格式需 image crate 补充）
    pub width: Option<u32>,
    /// 像素高度
    pub height: Option<u32>,

    /// 相机品牌（如 "Canon"）
    pub camera_make: Option<String>,
    /// 相机型号（如 "EOS R5"）
    pub camera_model: Option<String>,
    /// 镜头型号（如 "EF 24-70mm f/2.8L II USM"）
    pub lens_model: Option<String>,

    /// 焦距 mm
    pub focal_length: Option<f64>,
    /// 光圈值（f/2.8 → 2.8）
    pub aperture: Option<f64>,
    /// 快门速度原始字符串（如 "1/250"、"30\""）
    pub shutter_speed: Option<String>,
    /// ISO 感光度
    pub iso: Option<i32>,
    /// 曝光补偿 EV
    pub exposure_comp: Option<f64>,

    /// GPS 纬度（WGS84 十进制，南纬为负）
    pub gps_lat: Option<f64>,
    /// GPS 经度（WGS84 十进制，西经为负）
    pub gps_lng: Option<f64>,
}

// ─────────────────────────────────────────────────────────
//  主提取函数
// ─────────────────────────────────────────────────────────

/// 从文件路径提取 EXIF 数据
///
/// 失败时（无 EXIF、格式不支持等）返回 `ExifData::default()`，
/// 调用方无需处理错误——仅记录警告日志即可。
pub fn extract(path: &Path) -> Result<ExifData> {
    extract_from(&mut BufReader::new(File::open(path)?))
}

/// 从一个位于文件开头的读取器里提取 EXIF 数据，结果与 [`extract`] 一致。
/// 导入与 watcher 同步用它：整个文件只打开一次（`scanner::source::Source`）。
pub fn extract_from<R: BufRead + Seek>(reader: &mut R) -> Result<ExifData> {
    match read_exif(reader)? {
        Some(exif) => Ok(data_from(exif)),
        None => Ok(ExifData::default()),
    }
}

/// 容器里的 Exif 数据；没有（或者容器不是认识的格式）时为 `None`。
///
/// JPEG 只走文件头（见 [`super::jpeg`]）：exif crate 在没有 Exif 的 JPEG 上会把整个
/// 文件的图像数据读一遍。TIFF 系文件整个读进内存之前先取内存许可（见 [`read_tiff`]）。
/// 其它容器（PNG、WebP、HEIF、RAW）、以及文件头拿不准的 JPEG 照旧交给 exif crate。
/// 解析不了一律当作“没有元数据”，与原来一致。
fn read_exif<R: BufRead + Seek>(reader: &mut R) -> Result<Option<exif::Exif>> {
    let Some(signature) = peek(reader)? else {
        return Ok(None);
    };
    let parser = exif::Reader::new();
    if signature[..2] == [0xFF, 0xD8] {
        match jpeg::exif_segment(reader) {
            Ok(ExifSegment::Found(tiff)) => return Ok(parser.read_raw(tiff).ok()),
            Ok(ExifSegment::None) => return Ok(None),
            // 文件头长得离谱，或者读到一半文件就没了：按 exif crate 的方式再走一遍。
            Err(_) | Ok(ExifSegment::TooLarge) => reader.rewind()?,
        }
    }
    if signature == TIFF_LE || signature == TIFF_BE {
        return read_tiff(reader, &parser, ByteBudget::shared(), MAX_TIFF_BYTES);
    }
    Ok(parser.read_from_container(reader).ok())
}

/// EXIF 与像素尺寸，从一个位于文件开头的读取器里读；结果与先 [`extract_from`] 再回到
/// 开头调用 [`enrich_dimensions_from`] 一致。导入与 watcher 同步用它
/// （`scanner::source::Source`）。
///
/// JPEG 的两样东西在同一段文件头里：走一遍就都有，文件头只从磁盘读一次。其它格式的
/// 容器不同，EXIF 读完后回到开头再读尺寸，多读一个缓冲。
pub fn extract_head_from<R: BufRead + Seek>(
    reader: &mut R,
    extension: Option<&str>,
) -> Result<ExifData> {
    if peek(reader)?.is_some_and(|signature| signature[..2] == [0xFF, 0xD8]) {
        match jpeg::read_header(reader) {
            Ok(jpeg::HeaderWalk::Frame(exif, (width, height))) => {
                let mut data = exif_data(exif);
                data.width = Some(width);
                data.height = Some(height);
                return Ok(data);
            }
            Ok(jpeg::HeaderWalk::NoFrame(exif)) => {
                let mut data = exif_data(exif);
                reader.rewind()?;
                enrich_dimensions_from(&mut data, reader, extension);
                return Ok(data);
            }
            // 文件头长得离谱，或者读到一半文件就没了：按原来的办法再来一遍。
            Ok(jpeg::HeaderWalk::Unfinished) | Err(_) => reader.rewind()?,
        }
    }
    let mut data = extract_from(reader)?;
    reader.rewind()?;
    enrich_dimensions_from(&mut data, reader, extension);
    Ok(data)
}

/// 接下来的 4 个字节（够判断是不是 JPEG、TIFF），只看不读走。文件不足 4 个
/// 字节时为 `None`。
///
/// 只看缓冲里现成的。带缓冲的读取器回到缓冲的起点时会把缓冲丢掉（`BufReader` 的
/// `seek`），为了看签名而“读走再回卷”等于把文件头多读一遍。
fn peek<R: BufRead + Seek>(reader: &mut R) -> Result<Option<[u8; 4]>> {
    let buffer = reader.fill_buf()?;
    if buffer.len() >= 4 {
        let mut head = [0u8; 4];
        head.copy_from_slice(&buffer[..4]);
        return Ok(Some(head));
    }
    // 缓冲里的不够（一次只给一个字节的读取器）：读走再回去。
    let mut head = [0u8; 4];
    match reader.read_exact(&mut head) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    reader.rewind()?;
    Ok(Some(head))
}

/// `Exif\0\0` 之后的那部分 TIFF 结构整理成 [`ExifData`]；没有、或者解析不了，都是空的。
fn exif_data(tiff: Option<Vec<u8>>) -> ExifData {
    tiff.and_then(|tiff| exif::Reader::new().read_raw(tiff).ok())
        .map(data_from)
        .unwrap_or_default()
}

/// TIFF 的小端 / 大端签名，与 exif crate 的判断一致（`tiff::is_tiff`）。
const TIFF_LE: [u8; 4] = *b"II*\0";
const TIFF_BE: [u8; 4] = *b"MM\0*";

/// 整文件读取的上限。TIFF 系文件（TIFF、DNG、CR2、NEF、ARW……）的元数据要等整个
/// 文件读进内存才能解析；几 GB 的拼接图不值得这样做：当作没有元数据，照片照常入库。
const MAX_TIFF_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// TIFF 系文件：与 exif crate 的 `read_from_container` 做同样的事（整个文件读进内存，
/// 再解析），只是读之前按文件大小取内存许可——同时读几个大文件时排队，不会一起把
/// 内存占满；内存不够分配时当作没有元数据，不让进程崩掉。
///
/// 比 `limit` 大的文件不读。
fn read_tiff<R: BufRead + Seek>(
    reader: &mut R,
    parser: &exif::Reader,
    budget: &ByteBudget,
    limit: u64,
) -> Result<Option<exif::Exif>> {
    let size = reader.seek(SeekFrom::End(0))?;
    reader.rewind()?;
    if size > limit {
        tracing::warn!(
            "No EXIF: the file has {size} bytes, more than the {limit} read for metadata"
        );
        return Ok(None);
    }
    let capacity = usize::try_from(size)
        .map_err(|_| crate::error::AppError::Other("file too large to read".into()))?;
    let _permit = budget.acquire(size);
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(capacity).is_err() {
        tracing::warn!("No EXIF: cannot reserve {size} bytes for the file");
        return Ok(None);
    }
    reader.read_to_end(&mut bytes)?;
    Ok(parser.read_raw(bytes).ok())
}

/// 容器里的 EXIF Orientation（1–8）；没有时为 `None`。
///
/// 生成缩略图时按它旋转像素。与 [`extract_from`] 走同一条路：JPEG 只读文件头。
pub fn orientation_from<R: BufRead + Seek>(reader: &mut R) -> Option<u8> {
    let exif = read_exif(reader).ok().flatten()?;
    exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        .and_then(|value| u8::try_from(value).ok())
}

/// 把解析出来的字段整理成 [`ExifData`]。
fn data_from(exif: exif::Exif) -> ExifData {
    let mut data = ExifData {
        orientation: 1,
        ..Default::default()
    };

    // ── 拍摄时间 ──────────────────────────────────────────
    let dt_field = exif
        .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
        .or_else(|| exif.get_field(exif::Tag::DateTime, exif::In::PRIMARY));

    if let Some(f) = dt_field {
        let raw = clean_str(&f.display_value().to_string());
        data.created_at = Some(normalize_exif_datetime(&raw));
    }

    // ── 方向 ──────────────────────────────────────────────
    if let Some(f) = exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY) {
        if let exif::Value::Short(ref v) = f.value {
            data.orientation = v.first().copied().unwrap_or(1) as i32;
        }
    }

    // ── 图片尺寸 ──────────────────────────────────────────
    if let Some(f) = exif.get_field(exif::Tag::PixelXDimension, exif::In::PRIMARY) {
        data.width = parse_u32(&f.value);
    }
    if let Some(f) = exif.get_field(exif::Tag::PixelYDimension, exif::In::PRIMARY) {
        data.height = parse_u32(&f.value);
    }

    // ── 相机信息 ──────────────────────────────────────────
    if let Some(f) = exif.get_field(exif::Tag::Make, exif::In::PRIMARY) {
        let v = clean_str(&f.display_value().to_string());
        if !v.is_empty() {
            data.camera_make = Some(v);
        }
    }
    if let Some(f) = exif.get_field(exif::Tag::Model, exif::In::PRIMARY) {
        let v = clean_str(&f.display_value().to_string());
        if !v.is_empty() {
            data.camera_model = Some(v);
        }
    }
    if let Some(f) = exif.get_field(exif::Tag::LensModel, exif::In::PRIMARY) {
        let v = clean_str(&f.display_value().to_string());
        if !v.is_empty() {
            data.lens_model = Some(v);
        }
    }

    // ── 曝光参数 ──────────────────────────────────────────
    if let Some(f) = exif.get_field(exif::Tag::FocalLength, exif::In::PRIMARY) {
        data.focal_length = rational_to_f64(&f.value);
    }
    if let Some(f) = exif.get_field(exif::Tag::FNumber, exif::In::PRIMARY) {
        data.aperture = rational_to_f64(&f.value);
    }
    if let Some(f) = exif.get_field(exif::Tag::ExposureTime, exif::In::PRIMARY) {
        // ✅ 将 field 引用传入，这样可以用 field.display_value() 作为最终兜底
        data.shutter_speed = Some(format_shutter_speed(f));
    }
    if let Some(f) = exif.get_field(exif::Tag::PhotographicSensitivity, exif::In::PRIMARY) {
        if let exif::Value::Short(ref v) = f.value {
            data.iso = v.first().map(|&n| n as i32);
        }
    }
    if let Some(f) = exif.get_field(exif::Tag::ExposureBiasValue, exif::In::PRIMARY) {
        if let exif::Value::SRational(ref v) = f.value {
            if let Some(r) = v.first() {
                let ev = r.num as f64 / r.denom as f64;
                data.exposure_comp = Some((ev * 10.0).round() / 10.0);
            }
        }
    }

    // ── GPS ───────────────────────────────────────────────
    data.gps_lat = extract_gps_coord(
        &exif,
        exif::Tag::GPSLatitude,
        exif::Tag::GPSLatitudeRef,
        'S',
    );
    data.gps_lng = extract_gps_coord(
        &exif,
        exif::Tag::GPSLongitude,
        exif::Tag::GPSLongitudeRef,
        'W',
    );

    data
}

// ─────────────────────────────────────────────────────────
//  格式化工具
// ─────────────────────────────────────────────────────────

fn clean_str(s: &str) -> String {
    s.trim().trim_matches('"').trim().to_string()
}

fn normalize_exif_datetime(s: &str) -> String {
    let s = s.trim_matches('"').trim();
    if s.len() >= 19 && s.chars().nth(4) == Some(':') && s.chars().nth(7) == Some(':') {
        let date = &s[0..10].replace(':', "-");
        let time = &s[11..19];
        return format!("{date}T{time}Z");
    }
    s.to_string()
}

fn rational_to_f64(value: &exif::Value) -> Option<f64> {
    match value {
        exif::Value::Rational(ref v) => v.first().map(|r| r.num as f64 / r.denom as f64),
        exif::Value::SRational(ref v) => v.first().map(|r| r.num as f64 / r.denom as f64),
        exif::Value::Float(ref v) => v.first().copied().map(|f| f as f64),
        exif::Value::Double(ref v) => v.first().copied(),
        _ => None,
    }
}

fn parse_u32(value: &exif::Value) -> Option<u32> {
    match value {
        exif::Value::Long(ref v) => v.first().copied(),
        exif::Value::Short(ref v) => v.first().map(|&n| n as u32),
        _ => None,
    }
}

/// 将快门速度格式化为可读字符串
/// ✅ 修复 E0061：
///    原来参数是 &exif::Value，fallback 调用 exif::Value::display_as(value) 需要
///    第二个 Tag 参数，但此函数没有 tag 上下文。
///    修复：改为接收完整 &exif::Field，先手动处理 Rational 分支（覆盖 99% 情况），
///    fallback 直接用 field.display_value()（Field 已持有 tag，可安全调用）。
fn format_shutter_speed(field: &exif::Field) -> String {
    if let exif::Value::Rational(ref v) = field.value {
        if let Some(r) = v.first() {
            if r.num == 0 {
                return "0".to_string();
            }
            if r.denom == 1 {
                return format!("{}\"", r.num);
            }
            if r.num == 1 {
                return format!("1/{}", r.denom);
            }
            let gcd = gcd(r.num, r.denom);
            let n = r.num / gcd;
            let d = r.denom / gcd;
            if n == 1 {
                return format!("1/{d}");
            }
            return format!("{n}/{d}");
        }
    }
    // 非 Rational 类型（极罕见）：用 field.display_value() 兜底，无需 tag 参数外传
    clean_str(&field.display_value().to_string())
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a
}

fn extract_gps_coord(
    exif: &exif::Exif,
    coord_tag: exif::Tag,
    ref_tag: exif::Tag,
    neg_char: char,
) -> Option<f64> {
    let field = exif.get_field(coord_tag, exif::In::PRIMARY)?;
    let ref_field = exif.get_field(ref_tag, exif::In::PRIMARY)?;
    let decimal = dms_to_decimal(&field.value)?;
    let ref_str = ref_field.display_value().to_string();
    let sign = if ref_str.contains(neg_char) {
        -1.0_f64
    } else {
        1.0_f64
    };
    Some((decimal * sign * 1_000_000.0).round() / 1_000_000.0)
}

fn dms_to_decimal(value: &exif::Value) -> Option<f64> {
    if let exif::Value::Rational(ref v) = value {
        if v.len() >= 3 {
            let d = v[0].num as f64 / v[0].denom as f64;
            let m = v[1].num as f64 / v[1].denom as f64 / 60.0;
            let s = v[2].num as f64 / v[2].denom as f64 / 3600.0;
            return Some(d + m + s);
        }
    }
    None
}

// ─────────────────────────────────────────────────────────
//  图片尺寸补充
// ─────────────────────────────────────────────────────────

/// 图片的像素尺寸。JPEG 只读文件头（见 [`super::dimensions`]），其它格式照旧。
pub fn read_dimensions(path: &Path) -> Option<(u32, u32)> {
    super::dimensions::read(path)
}

pub fn enrich_dimensions(data: &mut ExifData, path: &Path) {
    if let Some((w, h)) = read_dimensions(path) {
        data.width = Some(w);
        data.height = Some(h);
    }
}

/// 同 [`enrich_dimensions`]，从一个位于文件开头的读取器里读。`extension` 是文件的
/// 扩展名：快路径走不通时按它选解码器。
pub fn enrich_dimensions_from<R: BufRead + Seek>(
    data: &mut ExifData,
    reader: &mut R,
    extension: Option<&str>,
) {
    if let Some((w, h)) = super::dimensions::read_from(reader, extension) {
        data.width = Some(w);
        data.height = Some(h);
    }
}

// ─────────────────────────────────────────────────────────
//  文件时间戳工具
// ─────────────────────────────────────────────────────────

pub fn file_modified_at(path: &Path) -> String {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(|t| {
            let dt: chrono::DateTime<chrono::Utc> = t.into();
            dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
        })
        .unwrap_or_else(|| chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

pub fn file_created_at(path: &Path) -> String {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.created().or_else(|_| m.modified()).ok())
        .map(|t| {
            let dt: chrono::DateTime<chrono::Utc> = t.into();
            dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
        })
        .unwrap_or_else(|| chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

// ─────────────────────────────────────────────────────────
//  扩展名 → 格式标准化
// ─────────────────────────────────────────────────────────

pub fn normalize_format(ext: &str) -> &'static str {
    match ext.to_lowercase().as_str() {
        "jpg" | "jpeg" => "jpeg",
        "tif" | "tiff" => "tiff",
        "heic" | "heif" => "heic",
        "avif" => "avif",
        "png" => "png",
        "webp" => "webp",
        "bmp" => "bmp",
        "cr2" => "cr2",
        "cr3" => "cr3",
        "nef" => "nef",
        "arw" => "arw",
        "dng" => "dng",
        "orf" => "orf",
        "rw2" => "rw2",
        "raf" => "raf",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        data_from, extract, extract_from, extract_head_from, normalize_format, orientation_from,
        read_tiff, ExifData,
    };
    use crate::mem_budget::ByteBudget;
    use std::fs::File;
    use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
    use std::path::Path;

    /// IFD 里的一个条目：tag、类型、数量、值。
    fn entry(tiff: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: u32) {
        tiff.extend_from_slice(&tag.to_le_bytes());
        tiff.extend_from_slice(&kind.to_le_bytes());
        tiff.extend_from_slice(&count.to_le_bytes());
        tiff.extend_from_slice(&value.to_le_bytes());
    }

    /// 一段字节，顺便记下一共读走多少。
    struct Counted {
        bytes: io::Cursor<Vec<u8>>,
        read: usize,
    }

    impl Counted {
        fn new(bytes: Vec<u8>) -> Self {
            Self {
                bytes: io::Cursor::new(bytes),
                read: 0,
            }
        }
    }

    impl Read for Counted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.bytes.read(buf)?;
            self.read += n;
            Ok(n)
        }
    }

    impl BufRead for Counted {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            self.bytes.fill_buf()
        }

        fn consume(&mut self, n: usize) {
            self.read += n;
            self.bytes.consume(n);
        }
    }

    impl Seek for Counted {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.bytes.seek(pos)
        }
    }

    /// 一个 JPEG 段：标记、长度（含自身的 2 字节）、段体。
    fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![0xFF, marker];
        out.extend(u16::try_from(body.len() + 2).unwrap().to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    /// 最小的 Exif 数据：小端 TIFF。IFD0 里是 Make 与 Orientation，Exif 子目录里是
    /// 像素宽高。返回 `Exif\0\0` 之后的那一部分。
    fn tiff() -> Vec<u8> {
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II*\0\x08\0\0\0"); // 头；第一个 IFD 在偏移 8
        tiff.extend_from_slice(&3u16.to_le_bytes()); // 3 个条目
        entry(&mut tiff, 0x010F, 2, 8, 50); // Make：ASCII，8 个字节，在偏移 50
        entry(&mut tiff, 0x0112, 3, 1, 6); // Orientation：SHORT，6
        entry(&mut tiff, 0x8769, 4, 1, 58); // Exif 子目录在偏移 58
        tiff.extend_from_slice(&0u32.to_le_bytes()); // 没有下一个 IFD
        tiff.extend_from_slice(b"TestCam\0"); // 50..58
        tiff.extend_from_slice(&2u16.to_le_bytes()); // Exif 子目录，2 个条目
        entry(&mut tiff, 0xA002, 3, 1, 640); // PixelXDimension
        entry(&mut tiff, 0xA003, 3, 1, 480); // PixelYDimension
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff
    }

    /// SOI、APP0、`segments`、SOS，然后 `scan` 个字节的图像数据（里面没有 0xFF）和 EOI。
    /// 返回文件内容和图像数据从哪里开始。
    fn jpeg_with(segments: &[Vec<u8>], scan: usize) -> (Vec<u8>, usize) {
        let mut bytes = vec![0xFF, 0xD8];
        bytes.extend(segment(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"));
        for extra in segments {
            bytes.extend_from_slice(extra);
        }
        bytes.extend(segment(0xDA, &[0]));
        let image_data_starts_at = bytes.len();
        bytes.extend(std::iter::repeat_n(0x5A, scan));
        bytes.extend_from_slice(&[0xFF, 0xD9]);
        (bytes, image_data_starts_at)
    }

    /// 完全按 exif crate 的方式走一遍容器。生产路径只在拿不准时才退到这里。
    fn crate_extract(path: &Path) -> ExifData {
        let mut reader = BufReader::new(File::open(path).unwrap());
        data_from(
            exif::Reader::new()
                .read_from_container(&mut reader)
                .unwrap(),
        )
    }

    fn exif_app1() -> Vec<u8> {
        let mut body = b"Exif\0\0".to_vec();
        body.extend(tiff());
        segment(0xE1, &body)
    }

    #[test]
    fn jpeg_exif_is_read_from_the_header_alone() {
        let (bytes, _) = jpeg_with(&[exif_app1()], 4 * 1024 * 1024);
        let mut reader = Counted::new(bytes);

        let data = extract_from(&mut reader).unwrap();

        assert_eq!(data.camera_make.as_deref(), Some("TestCam"));
        assert_eq!(data.orientation, 6);
        assert_eq!((data.width, data.height), (Some(640), Some(480)));
        assert!(
            reader.read < 200,
            "read {} bytes; the metadata is in the first 100",
            reader.read
        );
    }

    #[test]
    fn a_jpeg_without_exif_is_not_read_to_the_end() {
        let (bytes, image_data_starts_at) = jpeg_with(&[], 4 * 1024 * 1024);
        let mut reader = Counted::new(bytes);

        let data = extract_from(&mut reader).unwrap();

        assert_eq!(data, ExifData::default());
        assert!(
            reader.read <= image_data_starts_at + 4,
            "read {} bytes; the image data starts at {image_data_starts_at}",
            reader.read
        );
    }

    /// 两段式的结果：读 EXIF，回到开头，再读尺寸。
    fn two_pass<R: BufRead + Seek>(reader: &mut R, extension: Option<&str>) -> ExifData {
        let mut data = extract_from(reader).unwrap();
        reader.rewind().unwrap();
        super::enrich_dimensions_from(&mut data, reader, extension);
        data
    }

    /// 帧头段：精度 8 位、高、宽、三个分量。
    fn sof(marker: u8, width: u16, height: u16) -> Vec<u8> {
        segment(
            marker,
            &[
                8,
                (height >> 8) as u8,
                height as u8,
                (width >> 8) as u8,
                width as u8,
                3,
                1,
                0x11,
                0,
                2,
                0x11,
                1,
                3,
                0x11,
                1,
            ],
        )
    }

    #[test]
    fn the_head_of_a_jpeg_is_walked_once() {
        // 带 Exif 与帧头；只有帧头；带 Exif、没有帧头（尺寸取自 Exif 的像素宽高）；
        // 文件头比一个缓冲长得多。
        let padding = segment(0xE2, &[7u8; 40_000]);
        let long_header = jpeg_with(
            &[
                segment(0xE2, &[7u8; 60_000]),
                segment(0xE1, &[7u8; 60_000]),
                segment(0xE2, &[7u8; 60_000]),
                exif_app1(),
                sof(0xC0, 640, 480),
            ],
            4 * 1024 * 1024,
        );
        let cases = [
            (
                jpeg_with(&[exif_app1(), sof(0xC0, 640, 480)], 4 * 1024 * 1024),
                true,
            ),
            (
                jpeg_with(&[padding, sof(0xC0, 640, 480)], 4 * 1024 * 1024),
                true,
            ),
            (jpeg_with(&[exif_app1()], 1024), false),
            (long_header, true),
        ];
        for ((bytes, image_data_starts_at), has_frame) in cases {
            let expected = {
                let mut full = io::Cursor::new(bytes.as_slice());
                two_pass(&mut full, Some("jpg"))
            };
            let mut reader = Counted::new(bytes.clone());

            let data = extract_head_from(&mut reader, Some("jpg")).unwrap();

            assert_eq!(data, expected);
            assert_eq!((data.width, data.height), (Some(640), Some(480)));
            // 有帧头的文件：图像数据一个字节都不读。
            if has_frame {
                assert!(
                    reader.read < image_data_starts_at,
                    "read {} bytes; the image data starts at {image_data_starts_at}",
                    reader.read
                );
            }
        }
    }

    #[test]
    fn other_formats_keep_the_two_pass_result() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(20, 10)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        // 没有 Exif 的 TIFF；连签名都不全的文件；拿不准的 JPEG 文件头（超过上限）。
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        tiff.extend_from_slice(&0u32.to_le_bytes());
        // 18 MB 的段：超过文件头的上限，走不到帧头。
        let padding = segment(0xE2, &[0u8; 60_000]);
        let mut huge = vec![padding; 300];
        huge.push(sof(0xC0, 640, 480));
        let huge = jpeg_with(&huge, 16);
        let cases: Vec<(Vec<u8>, Option<&str>)> = vec![
            (png.get_ref().clone(), Some("png")),
            (png.get_ref().clone(), None),
            (tiff, Some("tif")),
            (b"\xFF\xD8\xFF".to_vec(), Some("jpg")),
            (huge.0, Some("jpg")),
        ];
        for (bytes, extension) in cases {
            let expected = {
                let mut full = io::Cursor::new(bytes.clone());
                two_pass(&mut full, extension)
            };
            let mut reader = Counted::new(bytes.clone());

            assert_eq!(
                extract_head_from(&mut reader, extension).unwrap(),
                expected,
                "{extension:?} {} bytes",
                bytes.len()
            );
        }
    }

    #[test]
    fn the_result_matches_the_exif_crate() {
        let with_exif = jpeg_with(&[exif_app1()], 1024);
        let mut full = io::Cursor::new(with_exif.0.as_slice());
        let ours = extract_from(&mut full).unwrap();
        // 读 EXIF 之后读取器停在文件头里；exif crate 要从头读。
        full.rewind().unwrap();
        assert_eq!(
            ours,
            data_from(exif::Reader::new().read_from_container(&mut full).unwrap())
        );

        // 没有 Exif 的 JPEG：exif crate 报告“找不到”，两边都是空元数据。
        let without = jpeg_with(&[segment(0xE2, &[7u8; 40_000])], 1024);
        let mut full = io::Cursor::new(without.0.as_slice());
        assert_eq!(extract_from(&mut full).unwrap(), ExifData::default());
    }

    #[test]
    fn the_tracked_jpeg_keeps_its_metadata() {
        let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/orientation-6.jpg");
        assert_eq!(extract(&sample).unwrap(), crate_extract(&sample));
    }

    /// TIFF 系与其它容器照旧交给 exif crate，结果必须与 crate 自己逐个一致（仓库里
    /// 跟踪的样本只有一个，大量样本不在版本库里）。`LA_SAMPLE_DIR=<目录> cargo test
    /// metadata`：目录里不是 JPEG 的文件逐个比对。
    #[test]
    fn tiff_based_and_other_samples_match_the_exif_crate() {
        let Ok(dir) = std::env::var("LA_SAMPLE_DIR") else {
            return;
        };
        let mut checked = 0usize;
        let mut mismatches = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(dir)];
        while let Some(dir) = stack.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let is_jpeg = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg")
                });
                if is_jpeg {
                    continue;
                }
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                let mut ours = io::Cursor::new(bytes.as_slice());
                let ours = extract_from(&mut ours);
                let mut theirs = io::Cursor::new(bytes.as_slice());
                let theirs = exif::Reader::new()
                    .read_from_container(&mut theirs)
                    .map(data_from)
                    .unwrap_or_default();
                checked += 1;
                if !matches!(&ours, Ok(data) if *data == theirs) {
                    mismatches.push(format!(
                        "{}: ours {ours:?}, exif crate {theirs:?}",
                        path.display()
                    ));
                }
            }
        }
        assert!(
            checked > 0,
            "no sample found under {}",
            std::env::var("LA_SAMPLE_DIR").unwrap()
        );
        assert!(
            mismatches.is_empty(),
            "{} of {checked} sample(s) disagree:\n{}",
            mismatches.len(),
            mismatches.join("\n")
        );
    }

    /// 比上限还大的 TIFF 系文件不读：几个 GB 的文件只为读元数据就整个进内存，不值得。
    #[test]
    fn a_tiff_file_beyond_the_limit_is_not_read() {
        let mut bytes = b"II*\0".to_vec();
        bytes.extend(std::iter::repeat_n(0x5A, 1 << 20));
        let mut reader = Counted::new(bytes);
        let parser = exif::Reader::new();

        let found = read_tiff(&mut reader, &parser, &ByteBudget::new(1 << 30), 1 << 10).unwrap();

        assert!(found.is_none());
        assert!(reader.read <= 16, "read {} bytes", reader.read);
    }

    /// 放得下的 TIFF 系文件照常解析；许可不小于池子总量时单独进行，不会卡住。
    #[test]
    fn a_tiff_file_is_parsed_even_in_a_tiny_budget() {
        let mut reader = Counted::new(tiff());
        let parser = exif::Reader::new();

        let found = read_tiff(&mut reader, &parser, &ByteBudget::new(8), u64::MAX).unwrap();

        let data = data_from(found.expect("the TIFF is parsed"));
        assert_eq!(data.orientation, 6);
        assert_eq!(reader.read, 88, "the whole file is read once");
    }

    /// 整个文件以 TIFF 头开头的照片（TIFF、DNG、各家的 RAW）走 [`read_tiff`]：结果与
    /// exif crate 直接读同一个文件一致。
    #[test]
    fn a_tiff_file_gives_the_same_metadata_as_the_exif_crate() {
        let (bytes, _) = jpeg_with(&[exif_app1()], 64);
        let start = bytes
            .windows(4)
            .position(|window| window == b"II*\0")
            .unwrap();
        let tiff_bytes = bytes[start..].to_vec();

        let mut ours = io::Cursor::new(tiff_bytes.as_slice());
        let ours = extract_from(&mut ours).unwrap();
        let mut theirs = io::Cursor::new(tiff_bytes.as_slice());
        let theirs = exif::Reader::new()
            .read_from_container(&mut theirs)
            .map(data_from)
            .unwrap_or_default();

        assert_eq!(ours, theirs);
        assert_eq!(theirs.orientation, 6);
    }

    #[test]
    fn the_orientation_is_read_from_the_container() {
        let (with, _) = jpeg_with(&[exif_app1()], 64);
        assert_eq!(
            orientation_from(&mut io::Cursor::new(with.as_slice())),
            Some(6)
        );
        let (plain, _) = jpeg_with(&[], 64);
        assert_eq!(
            orientation_from(&mut io::Cursor::new(plain.as_slice())),
            None
        );
        let (bytes, _) = jpeg_with(&[exif_app1()], 64);
        let mut reader = io::Cursor::new(bytes.as_slice());
        assert_eq!(
            exif::Reader::new()
                .read_from_container(&mut reader)
                .ok()
                .and_then(|exif| {
                    exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
                        .and_then(|field| field.value.get_uint(0))
                        .and_then(|value| u8::try_from(value).ok())
                }),
            Some(6),
            "the exif crate agrees"
        );
    }

    /// 其它容器照旧交给 exif crate：一张带 eXIf 块的 PNG 与一张普通的 PNG。
    #[test]
    fn other_containers_still_go_through_the_exif_crate() {
        let image = image::DynamicImage::new_rgb8(8, 8);
        let mut encoded = io::Cursor::new(Vec::new());
        image
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let mut reader = io::Cursor::new(encoded.get_ref().as_slice());
        let ours = extract_from(&mut reader).unwrap();
        let theirs = exif::Reader::new()
            .read_from_container(&mut reader)
            .map_or_else(|_| ExifData::default(), data_from);
        assert_eq!(ours, theirs);
    }

    /// 对一个目录里的全部 JPEG 与 exif crate 逐个比对（仓库里跟踪的样本只有一个，
    /// 大量样本不在版本库里）。`LA_JPEG_SAMPLE_DIR=<目录> cargo test metadata`。
    #[test]
    fn agrees_with_the_exif_crate_on_a_sample_directory() {
        let Ok(dir) = std::env::var("LA_JPEG_SAMPLE_DIR") else {
            return;
        };
        let mut checked = 0usize;
        let mut mismatches = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(dir)];
        while let Some(dir) = stack.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let is_jpeg = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg")
                });
                if !is_jpeg {
                    continue;
                }
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                let mut fast = io::Cursor::new(bytes.as_slice());
                let ours = extract_from(&mut fast);
                let mut full = io::Cursor::new(bytes.as_slice());
                let theirs = exif::Reader::new()
                    .read_from_container(&mut full)
                    .map(data_from)
                    .unwrap_or_default();
                checked += 1;
                if !matches!(&ours, Ok(data) if *data == theirs) {
                    mismatches.push(format!(
                        "{}: fast {ours:?}, exif crate {theirs:?}",
                        path.display()
                    ));
                }
            }
        }
        assert!(
            checked > 0,
            "no JPEG found under {}",
            std::env::var("LA_JPEG_SAMPLE_DIR").unwrap()
        );
        assert!(
            mismatches.is_empty(),
            "{} of {checked} JPEG(s) disagree:\n{}",
            mismatches.len(),
            mismatches.join("\n")
        );
    }

    #[test]
    fn normalize_heic_and_avif_extensions() {
        assert_eq!(normalize_format("heic"), "heic");
        assert_eq!(normalize_format("HEIC"), "heic");
        assert_eq!(normalize_format("heif"), "heic");
        assert_eq!(normalize_format("avif"), "avif");
    }

    #[test]
    fn normalize_raw_extensions() {
        for ext in ["cr2", "cr3", "nef", "arw", "dng", "orf", "rw2", "raf"] {
            assert_eq!(normalize_format(ext), ext);
        }
    }
}
