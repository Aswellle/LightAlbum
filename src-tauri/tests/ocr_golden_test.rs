// PP-OCRv6 small 的 golden 图像推理测试。
//
// 默认忽略：需要真实的 31 MB 模型文件。手动运行：
//   set LIGHTALBUM_OCR_MODEL_DIR=<目录，内含 det.onnx / rec.onnx / rec_dict.json>
//   cargo test --test ocr_golden_test -- --ignored --nocapture
//
// 覆盖：
//   - 5 张合成图片的端到端识别（检测 + 识别），按字符错误率 CER 断言
//   - 将识别文本写入 SQLite v8 的真实 FTS5 索引，验证 5 条查询的
//     Recall@1 / Precision@1（微型语料，不作为真实图库的质量指标）
use std::path::{Path, PathBuf};
use std::time::Instant;

use light_album_lib::db::schema;
use light_album_lib::ocr::engine::PpOcrV6OnnxEngine;
use light_album_lib::query::filter::PhotoFilter;
use rusqlite::{params, Connection};
use serde::Deserialize;
use tempfile::tempdir;

#[derive(Deserialize)]
struct GoldenCase {
    file: String,
    lines: Vec<String>,
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ocr")
}

fn strip_ws(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn levenshtein(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[test]
#[ignore = "requires real ONNX models; set LIGHTALBUM_OCR_MODEL_DIR"]
fn ocr_golden_fixtures_cer_and_mini_corpus_retrieval() {
    let model_dir = std::env::var("LIGHTALBUM_OCR_MODEL_DIR")
        .expect("set LIGHTALBUM_OCR_MODEL_DIR to a dir with det.onnx/rec.onnx/rec_dict.json");
    let engine = PpOcrV6OnnxEngine::load_from_dir(Path::new(&model_dir))
        .expect("load PP-OCRv6 small engine");

    let cases: Vec<GoldenCase> = serde_json::from_str(
        &std::fs::read_to_string(fixtures_dir().join("expected.json")).unwrap(),
    )
    .unwrap();
    assert!(cases.len() >= 5, "at least 5 golden fixtures are required");

    // ── 识别质量：CER ──
    let mut recognized: Vec<String> = Vec::new();
    let mut total_chars = 0usize;
    let mut total_edits = 0usize;
    for case in &cases {
        let img = image::open(fixtures_dir().join(&case.file))
            .unwrap()
            .to_rgb8();
        let start = Instant::now();
        let result = engine.recognize(&img).expect("ocr inference");
        let ms = start.elapsed().as_secs_f64() * 1000.0;

        let expected: String = case.lines.concat();
        let expected_chars: Vec<char> = strip_ws(&expected).chars().collect();
        let actual_chars: Vec<char> = strip_ws(&result.text).chars().collect();
        let edits = levenshtein(&expected_chars, &actual_chars);
        let cer = edits as f64 / expected_chars.len().max(1) as f64;
        total_chars += expected_chars.len();
        total_edits += edits;

        println!(
            "{}: CER={:.2}% lines={} conf={:.3} {:.0} ms text={:?}",
            case.file,
            cer * 100.0,
            result.line_count,
            result.mean_conf,
            ms,
            result.text
        );
        assert_eq!(result.line_count, case.lines.len(), "{}", case.file);
        assert_eq!(edits, 0, "{}: {}", case.file, result.text);

        recognized.push(result.text);
    }
    println!(
        "overall CER = {:.2}% ({} edits / {} chars)",
        total_edits as f64 / total_chars.max(1) as f64 * 100.0,
        total_edits,
        total_chars
    );

    // ── 检索质量：把 5 张图的真实识别结果写入 v8 数据库，各查一条唯一文本 ──
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("golden.db");
    let conn = Connection::open(&db_path).unwrap();
    schema::run_migrations(&conn, &db_path).unwrap();
    for (i, text) in recognized.iter().enumerate() {
        let id = format!("g{i}");
        let path = format!("/golden/{i}.png");
        conn.execute(
            "INSERT INTO photos (id, file_path, file_name, file_size, file_hash, format,
                                 created_at, modified_at, folder_path)
             VALUES (?1, ?2, ?3, 100, ?4, 'png', '2026-01-01T00:00:00Z',
                     '2026-01-01T00:00:00Z', '/golden')",
            params![id, path, format!("{i}.png"), format!("gh{i}")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO photo_ocr (photo_id, file_hash, status, text, engine, indexed_at)
             VALUES (?1, ?2, 'done', ?3, 'golden', '2026-01-01T00:00:00Z')",
            params![id, format!("gh{i}"), text],
        )
        .unwrap();
    }

    let mut hits_at_1 = 0usize;
    let queries = cases.len();
    for (i, case) in cases.iter().enumerate() {
        // 每张图取第一行作为查询词（5 条查询均唯一命中目标图片）。
        let query = &case.lines[0];
        let filter = PhotoFilter {
            is_deleted: false,
            ocr_text: Some(query.clone()),
            ..Default::default()
        };
        let page = light_album_lib::db::photo::query_paged(&conn, &filter, None, 100).unwrap();
        let target = format!("g{i}");
        let top = page.items.first().map(|p| p.id.as_str());
        let only_target = page.items.len() == 1 && top == Some(target.as_str());
        if only_target {
            hits_at_1 += 1;
        }
        println!(
            "query {:?} -> {:?} (total={})",
            query,
            page.items.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            page.total
        );
    }
    let recall_at_1 = hits_at_1 as f64 / queries as f64;
    println!(
        "mini-corpus ({} images, {} queries): Recall@1 = {:.2}, Precision@1 = {:.2}",
        cases.len(),
        queries,
        recall_at_1,
        recall_at_1
    );
    assert_eq!(hits_at_1, queries);
}
