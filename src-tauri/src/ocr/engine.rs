// src-tauri/src/ocr/engine.rs
//
// PP-OCRv6 small 的 ONNX Runtime 推理引擎。
//
// - 每个进程只初始化一个 ort::Environment（ORT 的硬约束）。
// - det/rec 各一个 Session，由 Mutex 串行化推理；scheduler 默认 1 个 worker。
// - 模型不随每张图片重新加载：引擎在首次任务前构建一次，随后复用。

use std::path::Path;
use std::sync::{Mutex, OnceLock};

use image::RgbImage;
use ort::environment::Environment;
use ort::session::Session;
use ort::value::{Tensor, TensorValueType};

use crate::error::{AppError, Result};
use crate::ocr::models::{det_path, dict_path, rec_path};
use crate::ocr::preprocess::{
    ctc_decode, db_postprocess, det_preprocess, normalize_ocr_text, rec_preprocess, BoxRect,
};

const MAX_LINES_PER_IMAGE: usize = 200;

#[derive(Debug, Clone)]
pub struct OcrImageResult {
    pub text: String,
    pub line_count: usize,
    pub mean_conf: f32,
    pub boxes: Vec<BoxRect>,
}

/// OCR 引擎抽象。调度器只依赖这个 trait，便于替换引擎或在测试中注入假实现。
pub trait OcrEngine: Send + Sync {
    /// 对一张已解码、已纠正方向、已限制最长边的 RGB 图片做 OCR。
    fn recognize(&self, img: &RgbImage) -> Result<OcrImageResult>;
    fn dict_len(&self) -> usize;
}

pub struct PpOcrV6OnnxEngine {
    det: Mutex<Session>,
    rec: Mutex<Session>,
    det_input: String,
    det_output: String,
    rec_input: String,
    rec_output: String,
    dict: Vec<String>,
}

impl OcrEngine for PpOcrV6OnnxEngine {
    fn recognize(&self, img: &RgbImage) -> Result<OcrImageResult> {
        PpOcrV6OnnxEngine::recognize(self, img)
    }

    fn dict_len(&self) -> usize {
        self.dict.len()
    }
}

impl PpOcrV6OnnxEngine {
    /// 从已校验的 `data_dir/models/ppocrv6_small/` 加载。
    pub fn load(data_dir: &Path) -> Result<Self> {
        if !crate::ocr::models::verify_installed(data_dir) {
            return Err(AppError::Other("OCR_MODEL_MISSING".into()));
        }
        Self::load_files(
            &det_path(data_dir),
            &rec_path(data_dir),
            &dict_path(data_dir),
        )
    }

    /// 直接从三个模型文件加载（供 golden 测试指定模型目录）。
    pub fn load_from_dir(model_dir: &Path) -> Result<Self> {
        Self::load_files(
            &model_dir.join("det.onnx"),
            &model_dir.join("rec.onnx"),
            &model_dir.join("rec_dict.json"),
        )
    }

    fn load_files(det_path: &Path, rec_path: &Path, dict_path: &Path) -> Result<Self> {
        let env = ort_environment()?;

        let det = Session::builder(env)
            .and_then(|mut b| b.commit_from_file(det_path))
            .map_err(ort_err)?;
        let rec = Session::builder(env)
            .and_then(|mut b| b.commit_from_file(rec_path))
            .map_err(ort_err)?;

        let dict: Vec<String> = serde_json::from_str(
            &std::fs::read_to_string(dict_path)
                .map_err(|e| AppError::Other(format!("OCR_MODEL_INVALID: dictionary: {e}")))?,
        )
        .map_err(|e| AppError::Other(format!("OCR_MODEL_INVALID: dictionary: {e}")))?;
        if dict.is_empty() {
            return Err(AppError::Other(
                "OCR_MODEL_INVALID: empty character dictionary".into(),
            ));
        }

        let det_input = det
            .inputs()
            .first()
            .map(|i| i.name().to_string())
            .ok_or_else(|| AppError::Other("OCR_MODEL_INVALID: detector has no inputs".into()))?;
        let det_output = det
            .outputs()
            .first()
            .map(|o| o.name().to_string())
            .ok_or_else(|| AppError::Other("OCR_MODEL_INVALID: detector has no outputs".into()))?;
        let rec_input = rec
            .inputs()
            .first()
            .map(|i| i.name().to_string())
            .ok_or_else(|| AppError::Other("OCR_MODEL_INVALID: recognizer has no inputs".into()))?;
        let rec_output = rec
            .outputs()
            .first()
            .map(|o| o.name().to_string())
            .ok_or_else(|| {
                AppError::Other("OCR_MODEL_INVALID: recognizer has no outputs".into())
            })?;

        tracing::info!(
            "OCR engine loaded: det={det_input}->{det_output}, rec={rec_input}->{rec_output}, dict={}",
            dict.len()
        );

        Ok(Self {
            det: Mutex::new(det),
            rec: Mutex::new(rec),
            det_input,
            det_output,
            rec_input,
            rec_output,
            dict,
        })
    }

    /// 对一张已解码、已按 EXIF 方向纠正、已限制最长边的 RGB 图片做 OCR。
    pub fn recognize(&self, img: &RgbImage) -> Result<OcrImageResult> {
        let det = det_preprocess(img);
        let input =
            Tensor::from_array((vec![1i64, 3, det.height as i64, det.width as i64], det.data))
                .map_err(ort_err)?;

        let (shape, prob) = {
            let mut session = self.det.lock().unwrap_or_else(|p| p.into_inner());
            let mut outputs = session
                .run(ort::inputs![self.det_input.as_str() => input])
                .map_err(ort_err)?;
            let out = outputs
                .remove(&self.det_output)
                .ok_or_else(|| AppError::Other("OCR_ORT_ERROR: missing detector output".into()))?;
            let tensor = out.downcast::<TensorValueType<f32>>().map_err(ort_err)?;
            let (shape, prob) = tensor.try_extract_tensor::<f32>().map_err(ort_err)?;
            (
                shape.iter().map(|d| *d as usize).collect::<Vec<_>>(),
                prob.to_vec(),
            )
        };
        if shape.len() != 4 {
            return Err(AppError::Other(format!(
                "OCR_ORT_ERROR: unexpected detector output shape {shape:?}"
            )));
        }
        let map_h = shape[2];
        let map_w = shape[3];
        let det_out = db_postprocess(
            &prob,
            map_w,
            map_h,
            img.width() as usize,
            img.height() as usize,
            det.width,
            det.height,
        );

        let mut texts: Vec<String> = Vec::new();
        let mut conf_sum = 0f32;
        let mut char_count = 0usize;
        for rect in det_out.boxes.iter().take(MAX_LINES_PER_IMAGE) {
            let x0 = rect.x0.floor().max(0.0) as u32;
            let y0 = rect.y0.floor().max(0.0) as u32;
            let x1 = (rect.x1.ceil() as u32).min(img.width());
            let y1 = (rect.y1.ceil() as u32).min(img.height());
            if x1 <= x0 + 1 || y1 <= y0 + 1 {
                continue;
            }
            let crop = image::imageops::crop_imm(img, x0, y0, x1 - x0, y1 - y0).to_image();
            let rec = rec_preprocess(&crop);
            let input =
                Tensor::from_array((vec![1i64, 3, rec.height as i64, rec.width as i64], rec.data))
                    .map_err(ort_err)?;

            let (shape, pred) = {
                let mut session = self.rec.lock().unwrap_or_else(|p| p.into_inner());
                let mut outputs = session
                    .run(ort::inputs![self.rec_input.as_str() => input])
                    .map_err(ort_err)?;
                let out = outputs.remove(&self.rec_output).ok_or_else(|| {
                    AppError::Other("OCR_ORT_ERROR: missing recognizer output".into())
                })?;
                let tensor = out.downcast::<TensorValueType<f32>>().map_err(ort_err)?;
                let (shape, pred) = tensor.try_extract_tensor::<f32>().map_err(ort_err)?;
                (
                    shape.iter().map(|d| *d as usize).collect::<Vec<_>>(),
                    pred.to_vec(),
                )
            };
            if shape.len() != 3 {
                return Err(AppError::Other(format!(
                    "OCR_ORT_ERROR: unexpected recognizer output shape {shape:?}"
                )));
            }
            let steps = shape[1];
            let classes = shape[2];
            if classes < self.dict.len() + 2 {
                return Err(AppError::Other(
                    "OCR_MODEL_INVALID: recognizer classes do not match the dictionary".into(),
                ));
            }
            let (text, score) = ctc_decode(&pred, steps, classes, &self.dict);
            if !text.trim().is_empty() {
                char_count += text.chars().count();
                conf_sum += score * text.chars().count() as f32;
                texts.push(text);
            }
        }

        let text = normalize_ocr_text(&texts.join("\n"));
        let mean_conf = if char_count > 0 {
            conf_sum / char_count as f32
        } else {
            0.0
        };
        Ok(OcrImageResult {
            text,
            line_count: texts.len(),
            mean_conf,
            boxes: det_out.boxes,
        })
    }

    pub fn dict_len(&self) -> usize {
        self.dict.len()
    }
}

fn ort_environment() -> Result<&'static Environment> {
    static ENV: OnceLock<std::result::Result<Environment, String>> = OnceLock::new();
    match ENV.get_or_init(|| {
        // 预编译包静态链接 ONNX Runtime（Windows 上 DirectML.dll 由系统提供），
        // 不需要额外分发动态库；初始化失败只影响 OCR 功能。
        ort::init().build().map_err(|e| e.to_string())
    }) {
        Ok(env) => Ok(env),
        Err(e) => Err(AppError::Other(format!("OCR_ORT_INIT: {e}"))),
    }
}

fn ort_err(e: ort::Error) -> AppError {
    AppError::Other(format!("OCR_ORT_ERROR: {e}"))
}
