// src-tauri/src/ocr/models.rs
//
// PP-OCRv6 small 模型的下载、校验与安装。
//
// 安全约束：
//   - 只允许内置清单中的固定 URL（Hugging Face 官方 PaddlePaddle 仓库，
//     固定 revision），不接受用户输入的任何模型地址或目录；
//   - 每个文件都必须通过内置 SHA-256 与字节数校验；
//   - 先下载到临时目录，校验通过后原子替换；失败时保留旧版本；
//   - 识别字典从模型仓库的 inference.yml 解析后写入本地 JSON，
//     不依赖任何外部服务。

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};
use crate::ocr::OCR_ENGINE_ID;

pub const MODEL_DIR_NAME: &str = "ppocrv6_small";

const DET_SIZE: u64 = 9_880_512;
const REC_SIZE: u64 = 21_159_378;
const REC_YML_SIZE: u64 = 150_579;

const DET_SHA256: &str = "d73e0058b7a8086bbd57f3d10b8bcd4ff95363f67e06e2762b5e814fe9c9410e";
const REC_SHA256: &str = "5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634";
/// 识别字典来源 `inference.yml` 的 SHA-256。字典决定识别输出，同样必须校验。
const REC_YML_SHA256: &str = "ab078671bb49f06228eadccd34f1bb501e157f7a047095ffb943ba81512c77d1";

const DET_URL: &str = "https://huggingface.co/PaddlePaddle/PP-OCRv6_small_det_onnx/resolve/28fe5895c24fd108c19eb3e8479f4ab385fbfc62/inference.onnx";
const REC_URL: &str = "https://huggingface.co/PaddlePaddle/PP-OCRv6_small_rec_onnx/resolve/b8f84f0b80c529de40b4fbb3544b84fa7233a513/inference.onnx";
const REC_YML_URL: &str = "https://huggingface.co/PaddlePaddle/PP-OCRv6_small_rec_onnx/resolve/b8f84f0b80c529de40b4fbb3544b84fa7233a513/inference.yml";

pub const TOTAL_DOWNLOAD_BYTES: u64 = DET_SIZE + REC_SIZE + REC_YML_SIZE;

/// 安装后的清单，用于快速判断模型是否完整、是否与当前引擎匹配。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledManifest {
    pub engine: String,
    pub det_sha256: String,
    pub det_size: u64,
    pub rec_sha256: String,
    pub rec_size: u64,
    pub dict_count: usize,
    pub installed_at: String,
}

pub fn model_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("models").join(MODEL_DIR_NAME)
}

pub fn det_path(data_dir: &Path) -> PathBuf {
    model_dir(data_dir).join("det.onnx")
}

pub fn rec_path(data_dir: &Path) -> PathBuf {
    model_dir(data_dir).join("rec.onnx")
}

pub fn dict_path(data_dir: &Path) -> PathBuf {
    model_dir(data_dir).join("rec_dict.json")
}

fn manifest_path(data_dir: &Path) -> PathBuf {
    model_dir(data_dir).join("manifest.json")
}

/// 模型是否已安装且与当前引擎匹配。
///
/// 先校验清单与文件大小（便宜），再按内置 SHA-256 校验 det.onnx / rec.onnx
/// 的内容；校验结果按文件元数据缓存，供启动/引擎加载与调度器复用。
pub fn verify_installed(data_dir: &Path) -> bool {
    verify_installed_with_hashes(data_dir, DET_SHA256, DET_SIZE, REC_SHA256, REC_SIZE)
}

fn verify_installed_with_hashes(
    data_dir: &Path,
    det_sha: &str,
    det_size: u64,
    rec_sha: &str,
    rec_size: u64,
) -> bool {
    let manifest = match read_manifest(data_dir) {
        Some(m) => m,
        None => return false,
    };
    // 模型文件完整性由下面的内置 SHA-256 保证；engine 字段记录的是索引/前后处理
    // 版本，前后处理升级不应要求用户重新下载同一份模型文件。
    if manifest.det_size != det_size
        || manifest.rec_size != rec_size
        || !manifest.det_sha256.eq_ignore_ascii_case(det_sha)
        || !manifest.rec_sha256.eq_ignore_ascii_case(rec_sha)
    {
        return false;
    }
    let det = det_path(data_dir);
    let rec = rec_path(data_dir);
    let dict = dict_path(data_dir);
    dict.exists()
        && verify_file_sha(&det, det_sha, det_size)
        && verify_file_sha(&rec, rec_sha, rec_size)
}

/// 校验单个文件的字节数与 SHA-256 是否与期望值一致。
///
/// 先比大小（廉价，可拒绝截断或替换成不同大小的文件），再流式计算 SHA-256，
/// 不把整个模型读入内存。不做基于 mtime 的缓存：文件被替换但保留原 mtime
/// 时，缓存会放过篡改。
fn verify_file_sha(path: &Path, expected_sha: &str, expected_size: u64) -> bool {
    let meta = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() == expected_size => meta,
        _ => return false,
    };
    let _ = meta;
    sha256_file(path)
        .map(|actual| actual.eq_ignore_ascii_case(expected_sha))
        .unwrap_or(false)
}

pub fn read_manifest(data_dir: &Path) -> Option<InstalledManifest> {
    let raw = std::fs::read_to_string(manifest_path(data_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// 下载并安装模型。`progress(downloaded, total)` 用于 UI 进度；
/// 失败时返回错误且不破坏已安装的旧版本。
pub fn download_and_install(
    data_dir: &Path,
    mut progress: impl FnMut(u64, u64),
) -> Result<InstalledManifest> {
    let base = data_dir.join("models");
    std::fs::create_dir_all(&base)?;

    let tmp = base.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&tmp)?;

    let result = (|| -> Result<InstalledManifest> {
        let det = tmp.join("det.onnx");
        let rec = tmp.join("rec.onnx");
        let yml = tmp.join("inference.yml");

        let mut downloaded = 0u64;
        download_verified(DET_URL, &det, DET_SHA256, DET_SIZE, &mut |n| {
            downloaded += n;
            progress(downloaded, TOTAL_DOWNLOAD_BYTES);
        })?;
        download_verified(REC_URL, &rec, REC_SHA256, REC_SIZE, &mut |n| {
            downloaded += n;
            progress(downloaded, TOTAL_DOWNLOAD_BYTES);
        })?;

        // 字典来自模型仓库自带的 inference.yml；同样按固定的 SHA-256 与大小校验，
        // 校验通过后才解析出识别字典。
        download_verified(REC_YML_URL, &yml, REC_YML_SHA256, REC_YML_SIZE, &mut |n| {
            downloaded += n;
            progress(downloaded, TOTAL_DOWNLOAD_BYTES);
        })?;
        let dict = parse_character_dict(&yml)?;
        if dict.len() < 1000 {
            return Err(AppError::Other(
                "OCR_MODEL_INVALID: character dictionary is unexpectedly small".into(),
            ));
        }
        std::fs::write(tmp.join("rec_dict.json"), serde_json::to_vec(&dict)?)?;

        let manifest = InstalledManifest {
            engine: OCR_ENGINE_ID.to_string(),
            det_sha256: DET_SHA256.to_string(),
            det_size: DET_SIZE,
            rec_sha256: REC_SHA256.to_string(),
            rec_size: REC_SIZE,
            dict_count: dict.len(),
            installed_at: chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        };
        std::fs::write(
            tmp.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest)?,
        )?;
        Ok(manifest)
    })();

    match result {
        Ok(manifest) => {
            let target = model_dir(data_dir);
            let old = base.join(format!(".old-{}", uuid::Uuid::new_v4().simple()));
            if target.exists() {
                let _ = std::fs::rename(&target, &old);
            }
            if let Err(e) = std::fs::rename(&tmp, &target) {
                // 安装失败时尽量恢复旧版本
                if old.exists() {
                    let _ = std::fs::rename(&old, &target);
                }
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(e.into());
            }
            let _ = std::fs::remove_dir_all(&old);
            Ok(manifest)
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp);
            Err(e)
        }
    }
}

fn download_verified(
    url: &str,
    dest: &Path,
    expected_sha: &str,
    expected_size: u64,
    on_bytes: &mut impl FnMut(u64),
) -> Result<()> {
    let size = download_to_file(url, dest, Some(expected_size), on_bytes)?;
    if size != expected_size {
        return Err(AppError::Other(format!(
            "OCR_MODEL_INVALID: size mismatch for {url} (got {size}, expected {expected_size})"
        )));
    }
    let sha = sha256_file(dest)?;
    if !sha.eq_ignore_ascii_case(expected_sha) {
        return Err(AppError::Other(format!(
            "OCR_MODEL_INVALID: sha256 mismatch for {url}"
        )));
    }
    Ok(())
}

/// 断点续传下载。
///
/// Hugging Face 的 CDN 在慢速/不稳定链路上会中途断开（`Peer disconnected`）。
/// 这里对每次尝试使用 `Range: bytes=<已下载>-` 续传；服务器忽略 Range（200）
/// 时从头重下。成功后返回文件字节数。
fn download_to_file(
    url: &str,
    dest: &Path,
    expected_size: Option<u64>,
    on_bytes: &mut impl FnMut(u64),
) -> Result<u64> {
    const MAX_ATTEMPTS: usize = 6;
    let mut last_error = String::from("download did not start");

    for attempt in 0..MAX_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(500 << attempt.min(5)));
        }
        let mut downloaded = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
        if let Some(expected) = expected_size {
            if downloaded == expected {
                return Ok(downloaded);
            }
            if downloaded > expected {
                let _ = std::fs::remove_file(dest);
                downloaded = 0;
            }
        }

        let request = ureq::get(url);
        let request = if downloaded > 0 {
            request.header("Range", format!("bytes={downloaded}-"))
        } else {
            request
        };

        let mut response = match request.call() {
            Ok(r) => r,
            Err(e) => {
                last_error = e.to_string();
                continue;
            }
        };

        let status = response.status().as_u16();
        if status == 416 {
            // 已到文件末尾：内容长度未知时按完成处理，已知时交由后续校验。
            if expected_size.is_none() || expected_size == Some(downloaded) {
                return Ok(downloaded);
            }
            last_error = "range not satisfiable".into();
            let _ = std::fs::remove_file(dest);
            continue;
        }
        if downloaded > 0 && status == 200 {
            // 服务器不支持 Range：从头开始。
            let _ = std::fs::remove_file(dest);
            downloaded = 0;
        } else if downloaded > 0 && status != 206 {
            last_error = format!("unexpected status {status}");
            continue;
        }

        let remaining = response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());

        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dest)?;
        let mut reader = response.body_mut().as_reader();
        let mut buf = [0u8; 64 * 1024];
        let mut read_ok = true;
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    std::io::Write::write_all(&mut file, &buf[..n])?;
                    downloaded += n as u64;
                    on_bytes(n as u64);
                }
                Err(e) => {
                    last_error = e.to_string();
                    read_ok = false;
                    break;
                }
            }
        }
        drop(file);

        if !read_ok {
            continue;
        }
        if let Some(expected) = expected_size {
            if downloaded < expected {
                last_error = format!("incomplete download ({downloaded}/{expected})");
                continue;
            }
        } else if let Some(remaining) = remaining {
            // 内容长度可用时，检查是否完整（避免 CDN 提前正常关闭）。
            if downloaded < remaining {
                last_error = "incomplete download".into();
                continue;
            }
        }
        return Ok(downloaded);
    }

    Err(AppError::Other(format!("OCR_MODEL_DOWNLOAD: {last_error}")))
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// 从模型仓库的 inference.yml 提取 `PostProcess.character_dict`。
///
/// 使用纯 Rust 的 `yaml-rust2`：旧依赖 `serde_yaml_ng` 会引入已停止维护的
/// `unsafe-libyaml`（RUSTSEC-2024-0449）。
fn parse_character_dict(yml_path: &Path) -> Result<Vec<String>> {
    use yaml_rust2::{Yaml, YamlLoader};

    let raw = std::fs::read_to_string(yml_path)?;
    let docs = YamlLoader::load_from_str(&raw)
        .map_err(|e| AppError::Other(format!("OCR_MODEL_INVALID: {e}")))?;
    let seq = docs
        .first()
        .and_then(|doc| doc["PostProcess"]["character_dict"].as_vec())
        .ok_or_else(|| AppError::Other("OCR_MODEL_INVALID: character_dict missing".into()))?;
    let mut dict = Vec::with_capacity(seq.len());
    for item in seq {
        match item {
            Yaml::String(s) => dict.push(s.clone()),
            Yaml::Integer(i) => dict.push(i.to_string()),
            Yaml::Real(s) => dict.push(s.clone()),
            Yaml::Boolean(b) => dict.push(b.to_string()),
            _ => {
                return Err(AppError::Other(
                    "OCR_MODEL_INVALID: character_dict entry is not a scalar string".into(),
                ))
            }
        }
    }
    Ok(dict)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_character_dict_reads_official_yaml_shape() {
        let dir = tempfile::tempdir().unwrap();
        let yml = dir.path().join("inference.yml");
        std::fs::write(
            &yml,
            "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n  - a\n  - 中\n  - b\n",
        )
        .unwrap();
        let dict = parse_character_dict(&yml).unwrap();
        assert_eq!(dict, vec!["a", "中", "b"]);
    }

    #[test]
    fn parse_character_dict_handles_quoted_and_plain_scalars() {
        let dir = tempfile::tempdir().unwrap();
        let yml = dir.path().join("inference.yml");
        std::fs::write(
            &yml,
            "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n  - '!'\n  - $\n  - ''''\n  - '\\'\n  - 🚲\n  - 中\nOther:\n  - ignored\n",
        )
        .unwrap();
        let dict = parse_character_dict(&yml).unwrap();
        assert_eq!(dict, vec!["!", "$", "'", "\\", "🚲", "中"]);
    }

    #[test]
    fn verify_installed_rejects_missing_or_mismatched_manifest() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!verify_installed(dir.path()));
    }

    #[test]
    fn verify_file_sha_rejects_same_size_modified_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("det.onnx");
        // SHA-256("abc")
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

        std::fs::write(&path, b"abc").unwrap();
        assert!(verify_file_sha(&path, expected, 3));

        // 内容改变但字节数不变，仍必须被拒绝。
        std::fs::write(&path, b"abd").unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 3);
        assert!(!verify_file_sha(&path, expected, 3));

        // 大小不一致时不读取内容，直接拒绝。
        std::fs::write(&path, b"abc").unwrap();
        assert!(!verify_file_sha(&path, expected, 4));
    }

    #[test]
    fn verify_installed_with_hashes_rejects_same_size_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let model = model_dir(dir.path());
        std::fs::create_dir_all(&model).unwrap();

        let det = model.join("det.onnx");
        let rec = model.join("rec.onnx");
        std::fs::write(&det, b"det-v1").unwrap();
        std::fs::write(&rec, b"rec-v1").unwrap();
        std::fs::write(model.join("rec_dict.json"), b"[]").unwrap();

        let det_sha = sha256_file(&det).unwrap();
        let rec_sha = sha256_file(&rec).unwrap();
        let manifest = InstalledManifest {
            engine: OCR_ENGINE_ID.to_string(),
            det_sha256: det_sha.clone(),
            det_size: 6,
            rec_sha256: rec_sha.clone(),
            rec_size: 6,
            dict_count: 0,
            installed_at: "2026-01-01T00:00:00Z".into(),
        };
        std::fs::write(
            manifest_path(dir.path()),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        assert!(verify_installed_with_hashes(
            dir.path(),
            &det_sha,
            6,
            &rec_sha,
            6
        ));

        // det.onnx 被替换为同样长度的其他内容，必须被拒绝。
        std::fs::write(&det, b"det-v2").unwrap();
        assert!(!verify_installed_with_hashes(
            dir.path(),
            &det_sha,
            6,
            &rec_sha,
            6
        ));
    }
}
