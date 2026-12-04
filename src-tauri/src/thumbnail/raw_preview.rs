// src-tauri/src/thumbnail/raw_preview.rs
//
// 相机 RAW 预览提取。
//
// 背景：
//   image crate 与 sharp 的预编译 libvips 都无法解码相机 RAW（CR2/CR3/NEF/ARW/
//   DNG/ORF/RW2/RAF）。rawler 可以解析这些容器并取出相机写入的
//   全尺寸 JPEG 预览（没有内嵌预览时才回退到 RAW 显影）。
//
// 限制：
//   这里只负责“预览级”像素，不承诺 RAW 全分辨率显影。预览链路会优先使用
//   L（1600px）缩略图，避免 WebView 直接加载 RAW 原文件。
//
// 并发：
//   高像素 RAW 显影占用内存较大，串行执行，避免多个 worker 同时解码造成 OOM。

use crate::error::{AppError, Result};
use image::{DynamicImage, ImageFormat};
use rawler::analyze::extract_full_pixels;
use rawler::decoders::RawDecodeParams;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

fn decode_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// 提取 RAW 文件的可显示图像（优先内嵌全尺寸 JPEG，必要时回退到显影）。
///
/// rawler 内部使用 rayon 并行解码；pipeline 本身运行在自定义 rayon 线程池里，
/// 若直接在池内调用 rawler，会形成嵌套并行并可能把所有 worker 卡死。
/// 因此把解码放到独立的 std::thread，rawler 使用全局 rayon 池，不再与
/// 缩略图 worker 池互相等待。
pub fn extract_preview(source: &Path) -> Result<DynamicImage> {
    let source = source.to_path_buf();
    std::thread::spawn(move || {
        let _guard = decode_lock()
            .lock()
            .map_err(|_| AppError::Other("RAW decoder lock poisoned".into()))?;

        match extract_full_pixels(&source, &RawDecodeParams::default()) {
            Ok(image) => Ok(image),
            Err(err) => {
                // 少数 DNG/RAW 的预览不是 rawler 期望的 LJPEG（例如直接以 DQT
                // 开头的普通 JPEG），rawler 会拒绝。退回到容器内嵌 JPEG 扫描，
                // 取面积最大的可解码预览。
                if let Some(image) = extract_embedded_jpeg(&source)? {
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
fn extract_embedded_jpeg(source: &Path) -> Result<Option<DynamicImage>> {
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

        if let Ok(image) =
            image::load_from_memory_with_format(&bytes[start..end], ImageFormat::Jpeg)
        {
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
