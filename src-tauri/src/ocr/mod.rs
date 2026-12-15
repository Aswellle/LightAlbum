// src-tauri/src/ocr/mod.rs
//
// 本地 OCR 图片文字搜索。
//
// 设计约束（见 docs/implementation/ocr-search-implementation-audit.md）：
//   - OCR 默认关闭；首次启用由用户确认是否回填已有图库
//   - 推理只在 Rust 后端执行，React 主线程不参与
//   - DB 驱动、低优先级、可恢复的后台队列；默认 1 个 worker
//   - 全局 OCR 索引只收录非私密照片，检索复用 PRIVATE_EXCLUSION
//   - 模型下载带 SHA-256 校验与原子安装；不接受任意 URL
//   - 日志与事件不携带 OCR 全文、绝对路径或私密照片文件名

pub mod engine;
pub mod image_source;
pub mod models;
pub mod preprocess;
pub mod queue;
pub mod scheduler;
pub mod search;

/// 引擎/模型组合的稳定标识。模型或前后处理契约变化时必须提高版本，
/// 以便让旧索引按新版本重建。
pub const OCR_ENGINE_ID: &str = "ppocrv6_small.ort.1";
