// src-tauri/src/ocr/image_source.rs
//
// 为 OCR 准备统一的 RGB 输入。
//
// 复用现有解码路径，不新增第二套解码器：
//   - 常规格式：thumbnail::encoder::open_image（含 EXIF 方向纠正）
//   - HEIC/HEIF/AVIF：Sharp sidecar 的 export 命令转成临时 JPEG
//   - 相机 RAW：thumbnail::raw_preview::extract_preview（内嵌预览优先）
//
// 解码后统一按最长边上限等比缩小；OCR 不对大图做全尺寸多轮解码。

use std::path::Path;
use std::sync::{Arc, Mutex};

use image::{DynamicImage, RgbImage};

use crate::error::{AppError, Result};
use crate::thumbnail::{encoder, raw_preview, sidecar::SidecarHandle};

const SIDECAR_FORMATS: &[&str] = &["heic", "heif", "avif"];
const RAW_FORMATS: &[&str] = &["cr2", "cr3", "nef", "arw", "dng", "orf", "rw2", "raf"];

/// 解码一张照片为 OCR 输入（RGB，最长边 ≤ `max_side`）。
pub fn load_ocr_image(
    path: &Path,
    max_side: u32,
    sidecar: &Arc<Mutex<SidecarHandle>>,
) -> Result<RgbImage> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let max_side = max_side.clamp(512, 8192);

    if SIDECAR_FORMATS.contains(&ext.as_str()) {
        let img = decode_via_sidecar(path, max_side, sidecar)?;
        return Ok(limit_and_rgb(img, max_side));
    }
    if RAW_FORMATS.contains(&ext.as_str()) {
        let img = raw_preview::extract_preview(path)?;
        return Ok(limit_and_rgb(img, max_side));
    }
    // 常规格式：内存许可跟着位图走，缩小之后才放开（见 encoder::open_image）。
    let (img, _permit) = encoder::open_image(path)?;
    Ok(limit_and_rgb(img, max_side))
}

fn decode_via_sidecar(
    path: &Path,
    max_side: u32,
    sidecar: &Arc<Mutex<SidecarHandle>>,
) -> Result<DynamicImage> {
    let tmp = std::env::temp_dir().join(format!(
        "lightalbum-ocr-{}.png",
        uuid::Uuid::new_v4().simple()
    ));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(tmp.clone());

    {
        let mut handle = sidecar.lock().unwrap_or_else(|p| p.into_inner());
        let resp = handle.request_export(path, &tmp, "png", None, Some(max_side))?;
        if !resp.ok {
            return Err(AppError::Sidecar(
                resp.error.unwrap_or_else(|| "sidecar export failed".into()),
            ));
        }
    }
    let img = image::open(&tmp)?;
    Ok(img)
}

/// 限制最长边并转换 RGB。只做一次等比缩放，不裁剪。
pub fn limit_and_rgb(img: DynamicImage, max_side: u32) -> RgbImage {
    let (w, h) = (img.width(), img.height());
    let longest = w.max(h);
    let limited = if longest > max_side {
        let scale = max_side as f64 / longest as f64;
        let nw = (w as f64 * scale).round().max(1.0) as u32;
        let nh = (h as f64 * scale).round().max(1.0) as u32;
        img.resize_exact(nw, nh, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    limited.to_rgb8()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_and_rgb_caps_the_longest_side() {
        let img = DynamicImage::ImageRgb8(RgbImage::new(4000, 2000));
        let out = limit_and_rgb(img, 2048);
        assert_eq!(out.width(), 2048);
        assert_eq!(out.height(), 1024);
    }

    #[test]
    fn limit_and_rgb_does_not_upscale() {
        let img = DynamicImage::ImageRgb8(RgbImage::new(640, 480));
        let out = limit_and_rgb(img, 2048);
        assert_eq!((out.width(), out.height()), (640, 480));
    }
}
