// OCR 完整管线的实机集成测试（默认忽略，需要真实模型）。
//
//   set LIGHTALBUM_OCR_MODEL_DIR=<目录，内含 det.onnx / rec.onnx / rec_dict.json>
//   cargo test --test ocr_pipeline_test -- --ignored --nocapture
//
// 与 `ocr_golden_test` 的区别：这里走的是**生产路径**——
//   image_source::load_ocr_image（按扩展名选择解码器 + 长边限制）
//   → PpOcrV6OnnxEngine::recognize
//   → queue::claim_next / queue::finish（写回真实队列）
//   → db::photo::query_paged 的 OCR 条件（FTS 与 instr 两种）
// 覆盖「识别结果真的能被搜到」而不只是引擎单点输出。
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use light_album_lib::db::schema;
use light_album_lib::ocr::engine::PpOcrV6OnnxEngine;
use light_album_lib::ocr::image_source;
use light_album_lib::ocr::{queue, search};
use light_album_lib::query::filter::PhotoFilter;
use light_album_lib::thumbnail::sidecar::SidecarHandle;
use rusqlite::{params, Connection};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ocr")
}

fn model_dir() -> PathBuf {
    PathBuf::from(
        std::env::var("LIGHTALBUM_OCR_MODEL_DIR")
            .expect("set LIGHTALBUM_OCR_MODEL_DIR to a dir with det.onnx/rec.onnx/rec_dict.json"),
    )
}

fn migrated_conn(dir: &Path) -> Connection {
    let db_path = dir.join("pipeline.db");
    let conn = Connection::open(&db_path).unwrap();
    schema::run_migrations(&conn, &db_path).unwrap();
    conn
}

fn insert_photo(conn: &Connection, id: &str, path: &Path, hash: &str) {
    conn.execute(
        "INSERT INTO photos
         (id, file_path, file_name, file_size, file_hash, format,
          created_at, modified_at, folder_path)
         VALUES (?1, ?2, ?3, 1024, ?4, 'png',
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', ?5)",
        params![
            id,
            path.to_string_lossy(),
            path.file_name().unwrap().to_string_lossy(),
            hash,
            path.parent().unwrap().to_string_lossy()
        ],
    )
    .unwrap();
}

fn ocr_ids(conn: &Connection, query: &str) -> Vec<String> {
    let filter = PhotoFilter {
        is_deleted: false,
        ocr_text: Some(query.to_string()),
        ..Default::default()
    };
    let page = light_album_lib::db::photo::query_paged(conn, &filter, None, 100).unwrap();
    page.items.into_iter().map(|p| p.id).collect()
}

#[test]
#[ignore = "requires real ONNX models; set LIGHTALBUM_OCR_MODEL_DIR"]
fn real_engine_output_flows_through_the_queue_into_search() {
    let engine =
        PpOcrV6OnnxEngine::load_from_dir(&model_dir()).expect("load PP-OCRv6 small engine");
    let tmp = tempfile::tempdir().unwrap();
    let conn = migrated_conn(tmp.path());
    // 生产路径里 sidecar 句柄只用于 HEIC/AVIF；PNG 夹具不会触发它。
    let sidecar = Arc::new(Mutex::new(SidecarHandle::new(tmp.path().to_path_buf())));

    let fixtures = ["fixture_text.png", "fixture_receipt.png"];
    let mut paths = Vec::new();
    for (i, name) in fixtures.iter().enumerate() {
        let path = fixture_dir().join(name);
        assert!(path.exists(), "missing fixture {name}");
        insert_photo(&conn, &format!("p{i}"), &path, &format!("h{i}"));
        paths.push(path);
    }

    queue::enqueue_paths(
        &conn,
        &paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>(),
    )
    .unwrap();

    let mut recognized = Vec::new();
    while let Some(job) = queue::claim_next(&conn).unwrap() {
        let img = image_source::load_ocr_image(Path::new(&job.file_path), 2048, &sidecar)
            .expect("decode fixture for OCR");
        let result = engine.recognize(&img).expect("ocr inference");
        let status = if result.text.is_empty() {
            queue::STATUS_EMPTY
        } else {
            queue::STATUS_DONE
        };
        assert!(
            queue::finish(
                &conn,
                &job,
                status,
                (!result.text.is_empty()).then_some(result.text.as_str()),
                result.line_count as i64,
                result.mean_conf,
            )
            .unwrap(),
            "hash must still match at write-back"
        );
        recognized.push((job.photo_id, result.text));
    }
    assert_eq!(
        recognized.len(),
        fixtures.len(),
        "every job must be processed"
    );

    // 真实识别文本必须能通过生产检索条件（FTS 长查询 / instr 短查询）找回。
    let text_fixture = &recognized[0].1;
    assert!(text_fixture.contains("LightAlbum"), "got: {text_fixture}");
    assert_eq!(ocr_ids(&conn, "LightAlbum"), vec!["p0".to_string()]);
    assert_eq!(ocr_ids(&conn, "发票号码"), vec!["p1".to_string()]);
    // 2 个字符走 instr 回退
    assert_eq!(ocr_ids(&conn, "合计"), vec!["p1".to_string()]);

    // 建议接口同样命中，并且片段包含查询词
    let hits = search::suggestions(&conn, "发票", 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].photo_id, "p1");
    assert!(hits[0].snippet.contains("发票"));

    // 转入私密相册后，同一查询必须立即不再返回该照片
    conn.execute(
        "INSERT INTO albums (id, name, is_private) VALUES ('a1', 'Private', 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO album_photos (album_id, photo_id) VALUES ('a1', 'p1')",
        [],
    )
    .unwrap();
    assert!(ocr_ids(&conn, "发票号码").is_empty());
    assert!(search::suggestions(&conn, "发票", 5).unwrap().is_empty());

    let counts = queue::counts(&conn).unwrap();
    assert_eq!(
        counts.done + counts.empty,
        1,
        "counts exclude private photos"
    );
}
