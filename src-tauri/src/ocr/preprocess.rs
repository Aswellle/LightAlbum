// src-tauri/src/ocr/preprocess.rs
//
// PP-OCRv6 small det/rec 的前后处理。
//
// 契约来源（逐项对照官方实现，不靠猜测）：
//   - PaddlePaddle/PP-OCRv6_small_det/rec 仓库内的 inference.yml
//   - PaddleX release/3.8:
//       paddlex/inference/models/text_detection/processors.py
//       paddlex/inference/models/text_recognition/processors.py
//   - PaddleOCR v3.8.0 tools/infer/utility.py::get_rotate_crop_image
//
// det：短边不足 736 时等比放大，两维 round(x/32)*32，最长边 4000；
//      BGR、(x/255 - mean)/std（ImageNet mean/std）；DB 后处理
//      thresh=0.2 / box_thresh=0.45 / unclip_ratio=1.4 / max_candidates=3000。
// rec：高 48，宽度 max(320, ceil(48*w/h)) 上限 3200，右侧零填充；
//      BGR、(x/255 - 0.5)/0.5；CTC greedy 解码。
//
// 与官方的已知差异（记录在案，不在文档外宣称等价）：
//   - 检测框使用轴对齐包围盒近似官方 minAreaRect 四边形；对水平文字
//     无差异，对旋转文字会带入少量背景。后续如需四边形可在此模块替换，
//     不影响队列/检索契约。

use image::RgbImage;

pub const DET_LIMIT_SIDE: usize = 736;
pub const DET_MAX_SIDE: usize = 4000;
pub const DET_THRESH: f32 = 0.2;
pub const DET_BOX_THRESH: f32 = 0.45;
pub const DET_UNCLIP: f32 = 1.4;
pub const DET_MIN_SIZE: f32 = 3.0;
pub const DET_MAX_CANDIDATES: usize = 3000;

pub const REC_H: usize = 48;
pub const REC_MIN_W: usize = 320;
pub const REC_MAX_W: usize = 3200;

/// OCR 文本落库前的长度上限（防止极端海报把索引撑爆）。
pub const MAX_OCR_TEXT_CHARS: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

#[derive(Debug)]
pub struct DetInput {
    pub data: Vec<f32>,
    pub width: usize,
    pub height: usize,
}

#[derive(Debug)]
pub struct DetOutput {
    pub boxes: Vec<BoxRect>,
}

#[derive(Debug)]
pub struct RecInput {
    pub data: Vec<f32>,
    pub width: usize,
    pub height: usize,
}

/// 计算 DetResizeForTest 的目标尺寸（limit_type = min，max_side_limit = 4000）。
pub fn det_resize_dims(orig_w: usize, orig_h: usize) -> (usize, usize) {
    let min_side = orig_w.min(orig_h).max(1);
    let ratio = if min_side < DET_LIMIT_SIDE {
        DET_LIMIT_SIDE as f64 / min_side as f64
    } else {
        1.0
    };
    let mut rw = (orig_w as f64 * ratio) as usize;
    let mut rh = (orig_h as f64 * ratio) as usize;
    if rw.max(rh) > DET_MAX_SIDE {
        let r = DET_MAX_SIDE as f64 / rw.max(rh) as f64;
        rw = (rw as f64 * r) as usize;
        rh = (rh as f64 * r) as usize;
    }
    let rw = (((rw as f64 / 32.0).round() as usize) * 32).max(32);
    let rh = (((rh as f64 / 32.0).round() as usize) * 32).max(32);
    (rw, rh)
}

/// det 预处理：BGR、ImageNet 归一化、CHW float32。
pub fn det_preprocess(img: &RgbImage) -> DetInput {
    let (w, h) = det_resize_dims(img.width() as usize, img.height() as usize);
    let resized = image::imageops::resize(
        img,
        w as u32,
        h as u32,
        image::imageops::FilterType::Triangle,
    );

    let mean = [0.485f32, 0.456, 0.406];
    let std = [0.229f32, 0.224, 0.225];
    let mut data = vec![0f32; 3 * h * w];
    for (x, y, px) in resized.enumerate_pixels() {
        let bgr = [px[2] as f32, px[1] as f32, px[0] as f32];
        for c in 0..3 {
            data[c * h * w + y as usize * w + x as usize] = (bgr[c] / 255.0 - mean[c]) / std[c];
        }
    }
    DetInput {
        data,
        width: w,
        height: h,
    }
}

/// DB 后处理：连通域 → 阈值过滤 → unclip（轴对齐近似）→ 映射回原图。
pub fn db_postprocess(
    prob: &[f32],
    map_w: usize,
    map_h: usize,
    orig_w: usize,
    orig_h: usize,
    resize_w: usize,
    resize_h: usize,
) -> DetOutput {
    let mut visited = vec![false; map_w.saturating_mul(map_h)];
    let mut boxes = Vec::new();
    let mut stack: Vec<usize> = Vec::new();

    for start in 0..map_w * map_h {
        if visited[start] || prob[start] <= DET_THRESH {
            continue;
        }
        visited[start] = true;
        stack.clear();
        stack.push(start);
        let (mut minx, mut maxx, mut miny, mut maxy) = (map_w, 0usize, map_h, 0usize);
        let mut area = 0usize;
        let mut prob_sum = 0f32;
        while let Some(idx) = stack.pop() {
            let x = idx % map_w;
            let y = idx / map_w;
            area += 1;
            prob_sum += prob[idx];
            minx = minx.min(x);
            maxx = maxx.max(x);
            miny = miny.min(y);
            maxy = maxy.max(y);
            for dy in -1i64..=1 {
                for dx in -1i64..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = x as i64 + dx;
                    let ny = y as i64 + dy;
                    if nx < 0 || ny < 0 || nx >= map_w as i64 || ny >= map_h as i64 {
                        continue;
                    }
                    let n = ny as usize * map_w + nx as usize;
                    if !visited[n] && prob[n] > DET_THRESH {
                        visited[n] = true;
                        stack.push(n);
                    }
                }
            }
        }
        if area == 0 || boxes.len() >= DET_MAX_CANDIDATES {
            continue;
        }
        let score = prob_sum / area as f32;
        if score < DET_BOX_THRESH {
            continue;
        }
        let bw = (maxx - minx + 1) as f32;
        let bh = (maxy - miny + 1) as f32;
        let distance = bw * bh * DET_UNCLIP / (2.0 * (bw + bh));
        let mut x0 = minx as f32 - distance;
        let mut y0 = miny as f32 - distance;
        let mut x1 = maxx as f32 + 1.0 + distance;
        let mut y1 = maxy as f32 + 1.0 + distance;
        if (x1 - x0).min(y1 - y0) < DET_MIN_SIZE + 2.0 {
            continue;
        }
        let sx = orig_w as f32 / resize_w as f32;
        let sy = orig_h as f32 / resize_h as f32;
        x0 = (x0 * sx).max(0.0);
        y0 = (y0 * sy).max(0.0);
        x1 = (x1 * sx).min(orig_w as f32);
        y1 = (y1 * sy).min(orig_h as f32);
        if x1 - x0 < 2.0 || y1 - y0 < 2.0 {
            continue;
        }
        boxes.push(BoxRect { x0, y0, x1, y1 });
    }

    boxes.sort_by(|a, b| {
        let ay = (a.y0 + a.y1) / 2.0;
        let by = (b.y0 + b.y1) / 2.0;
        ay.partial_cmp(&by)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.x0.partial_cmp(&b.x0).unwrap_or(std::cmp::Ordering::Equal))
    });
    DetOutput { boxes }
}

/// rec 预处理：高 48、宽度上限 3200、右侧零填充。
pub fn rec_preprocess(crop: &RgbImage) -> RecInput {
    let (cw, ch) = (crop.width() as usize, crop.height() as usize);
    if cw == 0 || ch == 0 {
        return RecInput {
            data: vec![0f32; 3 * REC_H * REC_MIN_W],
            width: REC_MIN_W,
            height: REC_H,
        };
    }
    // 等比缩放到高 48，再在右侧补零到至少 320 宽：窄裁剪不能被横向拉伸。
    let resized_w = ((REC_H as f64 * cw as f64 / ch as f64).ceil() as usize).clamp(1, REC_MAX_W);
    let img_w = resized_w.max(REC_MIN_W);
    let resized = image::imageops::resize(
        crop,
        resized_w as u32,
        REC_H as u32,
        image::imageops::FilterType::Triangle,
    );
    let mut data = vec![0f32; 3 * REC_H * img_w];
    for (x, y, px) in resized.enumerate_pixels() {
        let bgr = [px[2] as f32, px[1] as f32, px[0] as f32];
        for c in 0..3 {
            data[c * REC_H * img_w + y as usize * img_w + x as usize] =
                (bgr[c] / 255.0 - 0.5) / 0.5;
        }
    }
    RecInput {
        data,
        width: img_w,
        height: REC_H,
    }
}

/// CTC greedy 解码。`pred` 形状为 `[steps, classes]`。
///
/// 类别 0 = blank；1..=dict.len() 对应字典；`dict.len()+1` 为空格。
pub fn ctc_decode(pred: &[f32], steps: usize, classes: usize, dict: &[String]) -> (String, f32) {
    if classes == 0 || pred.len() < steps * classes {
        return (String::new(), 0.0);
    }
    let mut text = String::new();
    let mut score_sum = 0f32;
    let mut score_count = 0usize;
    let mut prev = usize::MAX;
    for t in 0..steps {
        let row = &pred[t * classes..(t + 1) * classes];
        let (mut best, mut best_p) = (0usize, f32::MIN);
        for (c, p) in row.iter().enumerate() {
            if *p > best_p {
                best_p = *p;
                best = c;
            }
        }
        if best != 0 && best != prev {
            if best <= dict.len() {
                text.push_str(&dict[best - 1]);
            } else if best == dict.len() + 1 {
                text.push(' ');
            }
            score_sum += best_p;
            score_count += 1;
        }
        prev = best;
    }
    let score = if score_count > 0 {
        score_sum / score_count as f32
    } else {
        0.0
    };
    (text, score)
}

/// OCR 文本规范化：统一换行、逐行去首尾空白、丢弃空行、压缩连续空格。
///
/// 不做大小写折叠（大小写折叠在 SQL 查询时处理），也不做繁简转换。
pub fn normalize_ocr_text(raw: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in raw.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut out = String::with_capacity(trimmed.len());
        let mut last_space = false;
        for ch in trimmed.chars() {
            if ch.is_whitespace() {
                if !last_space {
                    out.push(' ');
                }
                last_space = true;
            } else if !ch.is_control() {
                out.push(ch);
                last_space = false;
            }
        }
        if !out.is_empty() {
            lines.push(out);
        }
    }
    let mut text = lines.join("\n");
    if text.chars().count() > MAX_OCR_TEXT_CHARS {
        text = text.chars().take(MAX_OCR_TEXT_CHARS).collect();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn det_dims_upscale_small_images_to_736_and_multiple_of_32() {
        let (w, h) = det_resize_dims(200, 100);
        // min side 100 → ratio 7.36 → 1472x736 → round to 32 → 1472x736
        assert_eq!(h, 736);
        assert_eq!(w % 32, 0);
        assert_eq!(w, 1472);
    }

    #[test]
    fn det_dims_keep_large_images_but_round_to_32() {
        let (w, h) = det_resize_dims(1000, 1000);
        assert_eq!((w, h), (992, 992));
    }

    #[test]
    fn det_dims_cap_max_side_at_4000() {
        let (w, h) = det_resize_dims(100, 10_000);
        assert_eq!(h, 4000);
        assert_eq!(w, 32);
        assert!(h <= 4000);
        assert!(w <= 4000);
    }

    #[test]
    fn ctc_decode_skips_blank_and_repeats() {
        let dict = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let classes = dict.len() + 2;
        // steps: blank, a, a, b, space, c
        let seq = [0usize, 1, 1, 2, dict.len() + 1, 3];
        let mut pred = vec![0f32; seq.len() * classes];
        for (t, cls) in seq.iter().enumerate() {
            pred[t * classes + cls] = 1.0;
        }
        let (text, score) = ctc_decode(&pred, seq.len(), classes, &dict);
        assert_eq!(text, "ab c");
        assert!((score - 1.0).abs() < 1e-6);
    }

    #[test]
    fn normalize_text_drops_blank_lines_and_control_chars() {
        let raw = "  hello   world \r\n\r\n\u{0007}第二行\tTab  ";
        assert_eq!(normalize_ocr_text(raw), "hello world\n第二行 Tab");
    }

    #[test]
    fn rec_input_width_is_at_least_320_and_padded() {
        let crop = image::RgbImage::from_pixel(100, 48, image::Rgb([255, 255, 255]));
        let input = rec_preprocess(&crop);
        assert_eq!(input.height, REC_H);
        assert_eq!(input.width, REC_MIN_W);
        assert_eq!(input.data.len(), 3 * input.height * input.width);
        // 100 列图像数据 + 220 列零填充，而不是把 100 列拉伸到 320 列。
        assert!((input.data[99] - 1.0).abs() < 1e-6);
        assert!(input.data[100].abs() < 1e-6);
    }
}
