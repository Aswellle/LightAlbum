// src-tauri/src/thumbnail/mod.rs
//
// 缩略图引擎公共接口
//
// 模块组成：
//   encoder.rs  — 图片解码 + WEBP 编码（image crate，处理常规格式）
//   sidecar.rs  — Sharp Node.js 进程通信（处理 HEIC / RAW）
//   pipeline.rs — 多线程生成调度器（优先级队列 + Tauri 事件推送）
//   backfill.rs — 后台补全的分页驱动（把整个图库按页喂给 Low 队列）
//   cache.rs    — LRU 磁盘缓存管理（5GB 上限，hash 分片目录）

pub mod backfill;
pub mod cache;
pub mod encoder;
pub mod pipeline;
pub mod raw_preview;
pub mod sidecar;

use serde::{Deserialize, Serialize};

// ─────────────────────────────────────────────────────────
//  ThumbSize
// ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThumbSize {
    S,  // 200×200  —— 网格密集视图
    M,  // 600×600  —— 标准网格 / 瀑布流 / 大图预览过渡帧
    L,  // 1600×1600 —— 大图预览（按需生成）
    Xl, // 2560×2560 —— 放大查看的高清预览（仅磁盘，不入 DB）
}

impl ThumbSize {
    /// 目标边长（正方形裁切）
    pub fn pixels(self) -> u32 {
        match self {
            ThumbSize::S => 200,
            ThumbSize::M => 600,
            ThumbSize::L => 1600,
            ThumbSize::Xl => 2560,
        }
    }

    /// DB 字段对应的列名后缀
    pub fn db_column(self) -> &'static str {
        match self {
            ThumbSize::S => "thumbnail_s",
            ThumbSize::M => "thumbnail_m",
            ThumbSize::L => "thumbnail_l",
            // XL 按 hash 路径查找，不落 DB 列（避免为可选预览扩表）
            ThumbSize::Xl => "thumbnail_xl",
        }
    }

    /// 文件名后缀（{hash}.s.webp）
    pub fn file_suffix(self) -> &'static str {
        match self {
            ThumbSize::S => "s",
            ThumbSize::M => "m",
            ThumbSize::L => "l",
            ThumbSize::Xl => "xl",
        }
    }
}

// ─────────────────────────────────────────────────────────
//  缩略图路径生成（确定性，基于 file_hash）
//
//  路径格式：{thumb_dir}/{hash[0:2]}/{hash}.{size}.webp
//  示例：    thumbnails/a3/a3f7c8d91e2b4a5f.s.webp
// ─────────────────────────────────────────────────────────

pub fn thumb_path(
    thumb_dir: &std::path::Path,
    file_hash: &str,
    size: ThumbSize,
) -> std::path::PathBuf {
    // 空 hash 不能映射到 {thumb_dir}/.s.webp —— 所有哈希失败的照片会共享
    // 同一组文件，互相覆盖/误删。返回空路径，调用方的 exists() 自然为 false。
    if file_hash.is_empty() {
        return std::path::PathBuf::new();
    }
    let prefix = &file_hash[..2.min(file_hash.len())];
    thumb_dir
        .join(prefix)
        .join(format!("{}.{}.webp", file_hash, size.file_suffix()))
}

/// 确保缩略图目录存在（bucket 目录按 hash 前两位分片）
pub fn ensure_bucket_dir(
    thumb_dir: &std::path::Path,
    file_hash: &str,
) -> crate::error::Result<std::path::PathBuf> {
    let prefix = &file_hash[..2.min(file_hash.len())];
    let bucket = thumb_dir.join(prefix);
    std::fs::create_dir_all(&bucket)?;
    Ok(bucket)
}

// ─────────────────────────────────────────────────────────
//  SIDECAR_FORMATS — 需要 Sharp sidecar 处理的格式
// ─────────────────────────────────────────────────────────

/// 相机 RAW 扩展名（小写）——由 rawler 在 Rust 侧提取内嵌预览
pub const RAW_FORMATS: &[&str] = &[
    "cr2", "cr3", // Canon
    "nef", // Nikon
    "arw", // Sony
    "dng", // Adobe DNG
    "orf", // Olympus
    "rw2", // Panasonic
    "raf", // Fujifilm
];

/// 需要路由到 Sharp sidecar 的文件扩展名（小写）
pub const SIDECAR_FORMATS: &[&str] = &[
    "heic",
    "heif", // iPhone / HEIF（HEVC，sharp 预编译版不支持，sidecar 用 WASM 回退）
    "avif", // AVIF（Rust 侧未启用原生编码器，统一交给 Sharp sidecar）
];

pub fn is_raw_format(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| RAW_FORMATS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

pub fn needs_sidecar(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| SIDECAR_FORMATS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}
