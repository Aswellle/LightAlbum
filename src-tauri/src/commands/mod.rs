// src-tauri/src/commands/mod.rs
pub mod album;
pub mod export; // 导出（另存 / HEIC·RAW 转码）
pub mod library; // 图库同步状态（revision）
pub mod ocr; // 本地 OCR 图片文字搜索
pub mod photo;
pub mod reveal; // 「在资源管理器中显示」
pub mod scan;
pub mod settings;
pub mod tag; // Phase-B: M-12 标签系统
pub mod thumbnail;
pub mod undo;
