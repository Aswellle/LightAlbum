// 真实语料上的 OCR 实机测试（默认忽略）。
//
//   set LIGHTALBUM_OCR_MODEL_DIR=<det.onnx / rec.onnx / rec_dict.json 目录>
//   set LIGHTALBUM_TEST_IMAGES=<真实测试图片目录>
//   cargo test --test ocr_real_images_test -- --ignored --nocapture --test-threads=1
//
// 与 golden fixture 不同，这里用的是手机截图与真实照片：中文、英文、日文混排，
// 大字号标题、小字号正文、深色背景、聊天界面等。测试只断言**可验证的客观事实**
// （能识别出非空文本、无控制字符、耗时上限、写入后能被搜到），不预设具体
// 文案——真实图片的识别结果不应当硬编码成断言。
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use light_album_lib::db::schema;
use light_album_lib::ocr::engine::PpOcrV6OnnxEngine;
use light_album_lib::ocr::image_source;
use light_album_lib::ocr::{preprocess, queue};
use light_album_lib::query::filter::PhotoFilter;
use light_album_lib::thumbnail::sidecar::SidecarHandle;
use rusqlite::{params, Connection};

fn model_dir() -> PathBuf {
    PathBuf::from(
        std::env::var("LIGHTALBUM_OCR_MODEL_DIR")
            .expect("set LIGHTALBUM_OCR_MODEL_DIR to a dir with det.onnx/rec.onnx/rec_dict.json"),
    )
}

fn images_dir() -> PathBuf {
    PathBuf::from(
        std::env::var("LIGHTALBUM_TEST_IMAGES")
            .expect("set LIGHTALBUM_TEST_IMAGES to the directory with real test images"),
    )
}

fn image_paths() -> Vec<PathBuf> {
    let mut paths: Vec<_> = std::fs::read_dir(images_dir())
        .expect("read test image directory")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .map(|e| {
                        matches!(
                            e.to_string_lossy().to_ascii_lowercase().as_str(),
                            "jpg" | "jpeg" | "png"
                        )
                    })
                    .unwrap_or(false)
        })
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no images in {}", images_dir().display());
    paths
}

#[test]
#[ignore = "requires real ONNX models and real test images"]
fn real_screenshots_are_recognized_and_searchable() {
    let engine =
        PpOcrV6OnnxEngine::load_from_dir(&model_dir()).expect("load PP-OCRv6 small engine");
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("real.db");
    let conn = Connection::open(&db_path).unwrap();
    schema::run_migrations(&conn, &db_path).unwrap();
    let sidecar = Arc::new(Mutex::new(SidecarHandle::new(tmp.path().to_path_buf())));

    let paths = image_paths();
    let mut total_lines = 0usize;
    let mut slowest = (0u128, String::new());

    for (i, path) in paths.iter().enumerate() {
        let id = format!("img{i}");
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        conn.execute(
            "INSERT INTO photos
             (id, file_path, file_name, file_size, file_hash, format,
              created_at, modified_at, folder_path)
             VALUES (?1, ?2, ?3, 1024, ?4, 'jpeg',
                     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', ?5)",
            params![
                id,
                path.to_string_lossy(),
                name,
                format!("hash-{i}"),
                images_dir().to_string_lossy()
            ],
        )
        .unwrap();

        let started = Instant::now();
        let img = image_source::load_ocr_image(path, 2048, &sidecar)
            .unwrap_or_else(|e| panic!("{name}: decode failed: {e}"));
        let result = engine
            .recognize(&img)
            .unwrap_or_else(|e| panic!("{name}: inference failed: {e}"));
        let elapsed = started.elapsed().as_millis();

        // 客观约束：真实文字截图应当至少识别出一行；文本不含控制字符；
        // 长度不超过落库上限。
        assert!(
            !result.text.is_empty(),
            "{name}: expected text in a text-heavy screenshot, got nothing"
        );
        assert!(
            !result
                .text
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t'),
            "{name}: control characters leaked into OCR text"
        );
        assert!(
            result.text.chars().count() <= preprocess::MAX_OCR_TEXT_CHARS,
            "{name}: text exceeds the storage cap"
        );
        assert!(
            (0.0..=1.0).contains(&result.mean_conf),
            "{name}: confidence out of range: {}",
            result.mean_conf
        );

        if elapsed > slowest.0 {
            slowest = (elapsed, name.clone());
        }
        total_lines += result.line_count;
        println!(
            "{name}: {} lines, {} chars, conf {:.3}, {elapsed} ms\n  {}",
            result.line_count,
            result.text.chars().count(),
            result.mean_conf,
            result.text.replace('\n', " / ")
        );

        conn.execute(
            "INSERT INTO photo_ocr (photo_id, file_hash, status, text, engine, indexed_at)
             VALUES (?1, ?2, 'done', ?3, 'test-engine', '2026-01-01T00:00:00Z')",
            params![id, format!("hash-{i}"), result.text],
        )
        .unwrap();
    }

    println!(
        "\n{} images, {total_lines} lines total, slowest {} ms ({})",
        paths.len(),
        slowest.0,
        slowest.1
    );
    // 单张上限：2048px 截图在 CPU EP 上应在数秒内完成，超过 30 s 说明退化了。
    assert!(slowest.0 < 30_000, "slowest image took {} ms", slowest.0);

    // 从识别结果里取一段真实文字回查，验证「识别结果确实能被检索到」。
    let sample: String = conn
        .query_row(
            "SELECT text FROM photo_ocr WHERE status = 'done' AND text IS NOT NULL
             ORDER BY text_len DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let needle: String = sample
        .split(|c: char| c.is_whitespace() || c.is_ascii_punctuation())
        .find(|w| w.chars().count() >= 3)
        .expect("a searchable token in the recognized text")
        .to_string();
    let filter = PhotoFilter {
        is_deleted: false,
        ocr_text: Some(needle.clone()),
        ..Default::default()
    };
    let page = light_album_lib::db::photo::query_paged(&conn, &filter, None, 100).unwrap();
    assert!(
        !page.items.is_empty(),
        "recognized token {needle:?} must be findable through the OCR filter"
    );
    println!(
        "round-trip search for {needle:?} -> {} photo(s)",
        page.items.len()
    );

    // 队列计数覆盖全部图片（本测试直接写结果，队列为空）。
    let counts = queue::counts(&conn).unwrap();
    assert_eq!(counts.done, paths.len() as i64);
    assert_eq!(counts.total_photos, paths.len() as i64);
}

#[test]
#[ignore = "requires real ONNX models and real test images"]
fn recognition_is_stable_across_repeated_runs() {
    // 同一张图连续识别两次：文本必须完全一致（无随机性/状态泄漏）。
    let engine =
        PpOcrV6OnnxEngine::load_from_dir(&model_dir()).expect("load PP-OCRv6 small engine");
    let tmp = tempfile::tempdir().unwrap();
    let sidecar = Arc::new(Mutex::new(SidecarHandle::new(tmp.path().to_path_buf())));
    let path = image_paths().into_iter().next().unwrap();
    let name = path.file_name().unwrap().to_string_lossy().to_string();

    let img = image_source::load_ocr_image(&path, 2048, &sidecar).unwrap();
    let first = engine.recognize(&img).unwrap();
    let second = engine.recognize(&img).unwrap();

    assert_eq!(
        first.text, second.text,
        "{name}: output must be deterministic"
    );
    assert_eq!(first.line_count, second.line_count);
    println!(
        "{name}: repeated run identical ({} lines)",
        first.line_count
    );
}
