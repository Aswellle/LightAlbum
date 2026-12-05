// src-tauri/src/thumbnail/raw_preview.rs
//
// 相机 RAW 预览提取。
//
// 背景：
//   image crate 与 sharp 的预编译 libvips 都无法解码相机 RAW（CR2/CR3/NEF/ARW/
//   DNG/ORF/RW2/RAF）。rawler 可以解析这些容器并取出相机写入的
//   内嵌 JPEG 预览（没有内嵌预览时才回退到 RAW 显影）。
//
// 限制：
//   这里只负责“预览级”像素，不承诺 RAW 全分辨率显影。预览链路会优先使用
//   L（1600px）缩略图，避免 WebView 直接加载 RAW 原文件。
//
// 并发：
//   RAW 队列可以并行做轻量的内嵌 JPEG 扫描；rawler 的显影路径在这里
//   用一把锁串行，避免多个 worker 同时做高内存解码。

use crate::error::{AppError, Result};
use image::{DynamicImage, ImageFormat};
use rawler::analyze::extract_preview_pixels;
use rawler::decoders::RawDecodeParams;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

fn decode_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// 提取网格用的 RAW 预览：优先直接扫描容器里的 JPEG 预览。
///
/// 相机写入的预览 JPEG 通常已经有 1600px 左右，足够生成 200/600px 网格
/// 缩略图；而 rawler 解析某些容器（尤其 DNG 的 SubIFD）仍要几百毫秒到
/// 数秒。网格首屏不应该为了几张 RAW 等待完整 RAW 解析，因此这里先走
/// 纯字节扫描；找不到足够大的内嵌 JPEG 时才回退到 rawler。
pub fn extract_grid_preview(source: &Path) -> Result<DynamicImage> {
    // 网格只需要 600px；找到第一张至少 480×320 的内嵌 JPEG 就立即返回，
    // 不再解码后续（可能高达数千万像素的）全尺寸预览。只有 160×120
    // 缩略图的机型（ORF/RAF 等）放大到 600px 会明显糊，改走 rawler 的
    // 高质量预览。
    if let Some(image) = extract_embedded_jpeg(source, Some((480, 320)))? {
        if image.width() >= 480 && image.height() >= 320 {
            return Ok(image);
        }
    }
    extract_preview(source)
}

/// 提取 RAW 文件的可显示图像（优先内嵌 JPEG 预览，必要时回退到显影）。
///
/// 使用 `extract_preview_pixels` 而不是 `extract_full_pixels`：后者对没有
/// 实现 `full_image` 的格式（例如 ARW）会直接走全尺寸 RAW 显影，单张就要
/// 数秒；网格只是要一张 200/600px 缩略图，没有必要为它做完整显影。没有
/// 内嵌预览时，rawler 仍会自动回退到全尺寸显影。
///
/// rawler 内部使用 rayon；把解码放到独立的 std::thread，避免与缩略图
/// worker 池嵌套并行。
pub fn extract_preview(source: &Path) -> Result<DynamicImage> {
    let source = source.to_path_buf();
    std::thread::spawn(move || {
        let _guard = decode_lock()
            .lock()
            .map_err(|_| AppError::Other("RAW decoder lock poisoned".into()))?;

        match extract_preview_pixels(&source, &RawDecodeParams::default()) {
            Ok(image) => {
                // 某些机型 rawler 返回的是很小的缩略图（NEF 可能是 160×120），
                // 而容器里其实有更大的 JPEG 预览。L 要用于大图查看，取两者中
                // 面积更大的一个；rawler 已经给出 ≥1200px 预览时不额外扫描。
                if image.width() >= 1200 && image.height() >= 800 {
                    return Ok(image);
                }
                if let Some(embedded) = extract_embedded_jpeg(&source, None)? {
                    let area =
                        |img: &DynamicImage| u64::from(img.width()) * u64::from(img.height());
                    if area(&embedded) > area(&image) {
                        tracing::info!(
                            "RAW preview: embedded JPEG is larger than rawler preview for {}",
                            source.display()
                        );
                        return Ok(embedded);
                    }
                }
                Ok(image)
            }
            Err(err) => {
                // 少数 DNG/RAW 的预览不是 rawler 期望的 LJPEG（例如直接以 DQT
                // 开头的普通 JPEG），rawler 会拒绝。退回到容器内嵌 JPEG 扫描，
                // 取面积最大的可解码预览。
                if let Some(image) = extract_embedded_jpeg(&source, None)? {
                    tracing::info!(
                        "RAW preview: used embedded JPEG fallback for {}",
                        source.display()
                    );
                    Ok(image)
                } else {
                    Err(AppError::Other(format!(
                        "RAW preview extraction failed for {}: {err}",
                        source.display()
                    )))
                }
            }
        }
    })
    .join()
    .map_err(|_| AppError::Other("RAW decoder thread panicked".into()))?
}

/// 从 RAW/DNG 容器中扫描内嵌 JPEG（SOI...EOI），返回面积最大的可解码图像。
///
/// 这是 rawler 失败时的兜底路径，不替代正规 RAW 解析；只处理“容器里已经
/// 有一张完整 JPEG 预览”的常见情况。
fn extract_embedded_jpeg(
    source: &Path,
    min_size: Option<(u32, u32)>,
) -> Result<Option<DynamicImage>> {
    const SOI: [u8; 3] = [0xFF, 0xD8, 0xFF];
    const EOI: [u8; 2] = [0xFF, 0xD9];
    const MAX_CANDIDATES: usize = 16;

    let bytes = std::fs::read(source)?;
    let mut best: Option<DynamicImage> = None;
    let mut search_from = 0usize;
    let mut candidates = 0usize;

    while candidates < MAX_CANDIDATES {
        let Some(rel_start) = bytes[search_from..]
            .windows(SOI.len())
            .position(|window| window == SOI)
        else {
            break;
        };
        let start = search_from + rel_start;
        let Some(rel_end) = bytes[start + SOI.len()..]
            .windows(EOI.len())
            .position(|window| window == EOI)
        else {
            break;
        };
        let end = start + SOI.len() + rel_end + EOI.len();
        candidates += 1;

        if let Ok(mut image) =
            image::load_from_memory_with_format(&bytes[start..end], ImageFormat::Jpeg)
        {
            // RAW 内嵌预览通常带 EXIF 方向；image crate 不会自动应用。
            crate::thumbnail::encoder::apply_exif_orientation_bytes(&bytes[start..end], &mut image);

            if let Some((min_w, min_h)) = min_size {
                if image.width() >= min_w && image.height() >= min_h {
                    return Ok(Some(image));
                }
            }
            let replace = best
                .as_ref()
                .map(|current| {
                    u64::from(image.width()) * u64::from(image.height())
                        > u64::from(current.width()) * u64::from(current.height())
                })
                .unwrap_or(true);
            if replace {
                best = Some(image);
            }
        }

        // 从下一个字节继续找；RAW 中可能有多级预览。
        search_from = start + SOI.len();
    }

    Ok(best)
}
