// src-tauri/src/thumbnail/encoder.rs
//
// 常规格式缩略图生成（image crate）
//
// 支持格式（~85% 的照片）：
//   JPEG / PNG / WebP / BMP / TIFF / GIF
//
// 生成流程：
//   S/M（网格用）：resize_cover()  — 正方形居中裁切，输出统一正方形
//   L  （预览用）：resize_contain() — 等比缩放不裁剪，保留原始宽高比
//
// 修复说明（大图预览显示不完整）：
//   原实现对 S/M/L 三种尺寸均使用 resize_cover()（正方形居中裁切）。
//   这对网格视图（S/M）是正确的——统一的正方形格子需要正方形缩略图。
//   但对大图预览（L）是错误的：
//     - 1080×2400 的手机截图 → L 缩略图变成 1600×1600（上下裁掉了 800px）
//     - PreviewImage 读取 naturalWidth=1600, naturalHeight=1600
//     - 按 1:1 比例显示，原本的 2.2:1 高宽比完全丢失
//     - 用户看到的是"只有一半"的截图
//   修复：L 尺寸改用 resize_contain()——将图片等比例缩放至 1600×1600 的框内，
//   不裁剪，输出尺寸为原始宽高比（如 900×1600 或 1600×720）。
//   PreviewImage 据此正确显示完整图片。
//
// Bugfix（"Invalid PNG signature"）：
//   原来使用 image::open(source)，该函数依靠文件扩展名判断格式。
//   改用 ImageReader::open(source)?.with_guessed_format()?.decode()
//   通过读取文件头魔数字节识别真实格式，不依赖扩展名。

use crate::error::{AppError, Result};
use crate::mem_budget::{ByteBudget, Permit};
use crate::thumbnail::ThumbSize;
use image::metadata::Orientation;
use image::{imageops::FilterType, DynamicImage, ImageDecoder, ImageReader};
use std::borrow::Cow;
use std::path::Path;
use std::time::{Duration, Instant};

/// native image crate 支持的格式扩展名
pub const NATIVE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp", "tiff", "tif", "gif"];

pub fn is_native_format(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| NATIVE_EXTENSIONS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

/// 单张图片允许的解码内存上限（按文件头里的尺寸估）。超过它的尺寸不是任何相机能
/// 拍出来的，只会是损坏的文件头：解码器会按文件头里的尺寸一次性分配内存，必须在
/// 解码之前拦下。
pub const MAX_SINGLE_DECODE: u64 = 2 * 1024 * 1024 * 1024;

/// 一张图解码后占多少内存：解码器按颜色类型报出的字节数，至少按每个像素 4 字节算。
fn decode_bytes(width: u32, height: u32, native: u64) -> u64 {
    native.max(u64::from(width) * u64::from(height) * 4)
}

/// 打开图片并按实际内容格式解码（不依赖扩展名），并应用 EXIF 方向。
///
/// `image` 0.25 的 `ImageReader::decode()` 不会自动旋转/翻转像素；
/// 手机竖拍照片（Orientation 5–8）如果不处理，缩略图会横躺。
///
/// 返回的许可覆盖解码出来的位图：同时解码的位图总量因此受同一个内存预算约束
/// （见 `mem_budget`）。调用方把它绑到一个变量上，位图还在用的时候不要丢。
pub(crate) fn open_image(source: &Path) -> Result<(DynamicImage, Permit<'static>)> {
    // EXIF 方向先读。TIFF 系文件读元数据要整个读进内存，自己也取内存许可：不能拿着
    // 解码的许可再去等另一个，那样两个都等不到。
    let orientation = read_exif_orientation(source).and_then(Orientation::from_exif);

    let reader = ImageReader::open(source)
        .map_err(|e| crate::error::AppError::Image(image::ImageError::IoError(e)))?
        .with_guessed_format()
        .map_err(|e| crate::error::AppError::Image(image::ImageError::IoError(e)))?;

    // 先看尺寸再解码：按文件头里的尺寸取内存许可，离谱的尺寸在分配内存之前拒绝。
    let mut decoder = reader
        .into_decoder()
        .map_err(crate::error::AppError::Image)?;
    let (width, height) = decoder.dimensions();
    let estimate = decode_bytes(width, height, decoder.total_bytes());
    if estimate > MAX_SINGLE_DECODE {
        return Err(too_large());
    }
    let permit = ByteBudget::shared().acquire(estimate);
    // 与 `ImageReader::decode()` 相同的两道检查：输出缓冲不超过 image crate 默认的
    // 512 MB，解码器自己的尺寸限制。
    let mut limits = image::Limits::default();
    limits
        .reserve(decoder.total_bytes())
        .map_err(crate::error::AppError::Image)?;
    decoder
        .set_limits(limits)
        .map_err(crate::error::AppError::Image)?;

    let mut img = DynamicImage::from_decoder(decoder).map_err(crate::error::AppError::Image)?;
    if let Some(orientation) = orientation {
        img.apply_orientation(orientation);
    }
    Ok((img, permit))
}

fn too_large() -> crate::error::AppError {
    crate::error::AppError::Image(image::ImageError::Limits(
        image::error::LimitError::from_kind(image::error::LimitErrorKind::InsufficientMemory),
    ))
}

/// 从文件容器读取 EXIF Orientation（1–8）。
///
/// JPEG 只读文件头：exif crate 在没有 EXIF 的 JPEG 上会把整个文件的图像数据读一遍，
/// 只为确认“没有方向信息”。
fn read_exif_orientation(source: &Path) -> Option<u8> {
    let file = std::fs::File::open(source).ok()?;
    crate::metadata::exif::orientation_from(&mut std::io::BufReader::new(file))
}

/// 对内存中的 JPEG（RAW 内嵌预览）应用 EXIF 方向。
pub(crate) fn apply_exif_orientation_bytes(bytes: &[u8], img: &mut DynamicImage) {
    let mut cursor = std::io::Cursor::new(bytes);
    let Ok(exif) = exif::Reader::new().read_from_container(&mut cursor) else {
        return;
    };
    let Some(value) = exif
        .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        .and_then(|value| u8::try_from(value).ok())
    else {
        return;
    };
    if let Some(orientation) = Orientation::from_exif(value) {
        img.apply_orientation(orientation);
    }
}

/// 生成单个尺寸的缩略图，返回 WEBP 字节
///
/// S/M 尺寸：resize_cover（正方形裁切，网格视图统一外观）
/// L 尺寸  ：resize_contain（等比缩放不裁剪，保留原始宽高比供大图预览）
pub fn generate_thumbnail(source: &Path, size: ThumbSize, quality: u8) -> Result<Vec<u8>> {
    let (img, _permit) = open_image(source)?;
    generate_thumbnail_from_image(&img, size, quality)
}

/// 将两种尺寸一次解码、两次 resize，避免重复 IO
/// S + M 均为网格用途，保持 resize_cover（正方形裁切）
pub fn generate_thumbnails_pair(source: &Path, quality: u8) -> Result<(Vec<u8>, Vec<u8>)> {
    let (img, _permit) = open_image(source)?;
    generate_thumbnails_pair_from_image(&img, quality)
}

/// 从已解码图像生成 S/M 缩略图（RAW 预览提取等场景复用）
pub fn generate_thumbnails_pair_from_image(
    img: &DynamicImage,
    quality: u8,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let (medium, small) = pair_images(img);
    let bytes_m = encode_webp(&medium, quality)?;
    let bytes_s = encode_webp(&small, quality)?;
    Ok((bytes_s, bytes_m))
}

/// S/M 两档的位图：`([`ThumbSize::S`], [`ThumbSize::M`])`。
fn pair_images(img: &DynamicImage) -> (DynamicImage, DynamicImage) {
    // 相机内嵌预览可能高达数千万像素；直接对原图做 Lanczos 缩放会占用
    // 大量 CPU。先用 box filter 快速缩到目标尺寸的 2 倍以内，再走原有的
    // Lanczos 裁切，视觉差异很小，但大图会快一个数量级。
    let prepared = downscale_before_resize(img, ThumbSize::M.pixels());

    // S/M 均用 cover（正方形），网格视图需要统一尺寸
    let medium = resize_cover(&prepared, ThumbSize::M.pixels());
    let small = resize_cover(&medium, ThumbSize::S.pixels());
    (small, medium)
}

/// 一对 S + M 缩略图的生成时间拆成三段（测量用）。
#[derive(Debug, Clone, Copy, Default)]
pub struct PairCost {
    /// 打开并解码（含读取 EXIF 方向）。
    pub decode: Duration,
    /// 预缩放、裁切缩放。
    pub resize: Duration,
    /// 两档的 WebP 编码。
    pub encode: Duration,
}

/// 测量一对 S + M 缩略图的时间花在哪一步。步骤与 [`generate_thumbnails_pair`] 相同
/// （同一组函数），只是各自计时；不写文件。
pub fn profile_pair(source: &Path, quality: u8) -> Result<PairCost> {
    let started = Instant::now();
    let (img, _permit) = open_image(source)?;
    let decode = started.elapsed();

    let started = Instant::now();
    let (small, medium) = pair_images(&img);
    let resize = started.elapsed();

    let started = Instant::now();
    let _ = (
        encode_webp(&small, quality)?,
        encode_webp(&medium, quality)?,
    );
    let encode = started.elapsed();

    Ok(PairCost {
        decode,
        resize,
        encode,
    })
}

/// 从已解码图像生成单个尺寸缩略图（RAW 预览提取等场景复用）
pub fn generate_thumbnail_from_image(
    img: &DynamicImage,
    size: ThumbSize,
    quality: u8,
) -> Result<Vec<u8>> {
    let prepared = downscale_before_resize(img, size.pixels());
    let resized = match size {
        // L/XL 是大图预览，必须保留原始宽高比；S/M 保持 cover（正方形）
        ThumbSize::L | ThumbSize::Xl => resize_contain(&prepared, size.pixels()),
        _ => resize_cover(&prepared, size.pixels()),
    };
    encode_webp(&resized, quality)
}

/// 对超大图先做一次快速 box-filter 预缩放，避免 Lanczos 直接处理数千万像素。
///
/// 不需要预缩放时借用原图：以前这里把整张图复制一份，12 MP 就是 48 MB 的分配与拷贝。
fn downscale_before_resize(img: &DynamicImage, target: u32) -> Cow<'_, DynamicImage> {
    let limit = target.saturating_mul(2);
    if img.width() <= limit && img.height() <= limit {
        return Cow::Borrowed(img);
    }
    Cow::Owned(img.thumbnail(limit, limit))
}

// ─────────────────────────────────────────────────────────
//  内部工具
// ─────────────────────────────────────────────────────────

/// 正方形居中裁切缩放（Cover fit）— S/M 网格缩略图
///
/// 算法：
///   1. 将短边缩放到 target，长边等比例放大
///   2. 将长边居中裁切到 target
///
/// 输出始终为 target × target，图片内容最大化填充。
fn resize_cover(img: &DynamicImage, target: u32) -> DynamicImage {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return img.clone();
    }

    // 短边对齐 target
    let (nw, nh) = if w <= h {
        (target, (h as u64 * target as u64 / w as u64) as u32)
    } else {
        ((w as u64 * target as u64 / h as u64) as u32, target)
    };

    // 防止溢出
    let nw = nw.min(target * 4);
    let nh = nh.min(target * 4);

    let scaled = img.resize(nw, nh, FilterType::Lanczos3);

    // 居中裁切到正方形
    let x = (scaled.width().saturating_sub(target)) / 2;
    let y = (scaled.height().saturating_sub(target)) / 2;
    scaled.crop_imm(x, y, target, target)
}

/// 等比缩放不裁剪（Contain fit）— L 大图预览缩略图
///
/// 算法：
///   将图片缩放至恰好能放入 target × target 的框内，
///   长边等于 target，短边按原始比例缩小。
///   输出尺寸为非正方形（如 900×1600 或 1600×720），保留原始宽高比。
///
/// 相比 resize_cover：
///   不裁剪任何像素，PreviewImage 读取正确的 naturalWidth/naturalHeight，
///   按原始宽高比显示完整图片。
fn resize_contain(img: &DynamicImage, target: u32) -> DynamicImage {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return img.clone();
    }

    // 长边对齐 target，短边等比缩小
    let (nw, nh) = if w >= h {
        (target, (h as u64 * target as u64 / w as u64).max(1) as u32)
    } else {
        ((w as u64 * target as u64 / h as u64).max(1) as u32, target)
    };

    img.resize(nw, nh, FilterType::Lanczos3)
}

/// WEBP 编码（使用 webp crate，有损，质量 0–100）
fn encode_webp(img: &DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    // `Encoder::encode` 在编码失败时 panic；这里把失败当作错误返回，由调用方决定
    // 怎么处理。配置与它相同（有损、给定质量、其余默认）。
    let encoded = webp::Encoder::from_rgba(&rgba, w, h)
        .encode_simple(false, quality as f32)
        .map_err(|e| AppError::Other(format!("WebP encoding failed: {e:?}")))?;
    Ok(encoded.to_vec())
}

#[cfg(test)]
mod tests {
    use super::open_image;

    #[test]
    fn image_reader_applies_exif_orientation() {
        // 2×1 JPEG，EXIF Orientation=6（顺时针 90°）；解码后应为 1×2。
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/orientation-6.jpg");
        let (image, _permit) = open_image(&path).expect("decode oriented fixture");
        assert_eq!((image.width(), image.height()), (1, 2));
    }

    /// 帧头里写着离谱尺寸的 JPEG：解码器会按它一次性分配内存，必须在解码之前拒绝。
    #[test]
    fn an_absurd_header_is_refused_before_anything_is_decoded() {
        // SOI、SOF0（60000 × 60000，3 个分量）、SOS、EOI：没有任何扫描数据。
        let mut bytes = vec![0xFF, 0xD8];
        bytes.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
        bytes.extend_from_slice(&60_000u16.to_be_bytes());
        bytes.extend_from_slice(&60_000u16.to_be_bytes());
        bytes.extend_from_slice(&[0x03, 1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
        bytes.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x0C, 0x03]);
        bytes.extend_from_slice(&[1, 0x00, 2, 0x00, 3, 0x00, 0x00, 0x3F, 0x00]);
        bytes.extend_from_slice(&[0xFF, 0xD9]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absurd.jpg");
        std::fs::write(&path, bytes).unwrap();

        let outcome = open_image(&path);

        assert!(matches!(
            outcome,
            Err(crate::error::AppError::Image(image::ImageError::Limits(_)))
        ));
    }
}
