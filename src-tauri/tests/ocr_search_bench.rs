// OCR 检索的规模基准（默认忽略）。
//
//   cargo test --test ocr_search_bench -- --ignored --nocapture
//
// 生成 10 万张照片与 10 万条 OCR 结果，测量 FTS5 trigram 长查询与
// instr() 短查询的 keyset 首页耗时。只用于本机评估，不进入 CI。
use std::time::Instant;

use light_album_lib::db::schema;
use light_album_lib::query::filter::PhotoFilter;
use rusqlite::{params, Connection};
use tempfile::tempdir;

fn build_corpus(conn: &mut Connection, n: usize) {
    // 大批量写入时关闭同步与日志刷盘，只影响测试库。
    conn.execute_batch("PRAGMA synchronous = OFF;").unwrap();
    let tx = conn.transaction().unwrap();
    {
        let mut insert_photo = tx
            .prepare(
                "INSERT INTO photos
                 (id, file_path, file_name, file_size, file_hash, format,
                  created_at, modified_at, folder_path)
                 VALUES (?1, ?2, ?3, 100, ?4, 'jpeg', ?5, ?5, '/photos')",
            )
            .unwrap();
        let mut insert_ocr = tx
            .prepare(
                "INSERT INTO photo_ocr (photo_id, file_hash, status, text, engine, indexed_at)
                 VALUES (?1, ?2, 'done', ?3, 'bench', '2026-01-01T00:00:00Z')",
            )
            .unwrap();
        for i in 0..n {
            let id = format!("p{i}");
            let path = format!("/photos/{i}.jpg");
            let file_name = format!("{i}.jpg");
            let hash = format!("h{i}");
            // 每 50 张包含一次目标词，其余为干扰文本。
            let created = format!("2025-01-{:02}T00:00:00Z", (i % 28) + 1);
            insert_photo
                .execute(params![id, path, file_name, hash, created])
                .unwrap();
            let text = if i % 50 == 0 {
                format!("发票号码 {i} 合计 128 元 北京")
            } else {
                format!("普通照片文本 {i} 风景 上海 街景")
            };
            insert_ocr.execute(params![id, hash, text]).unwrap();
        }
    }
    tx.commit().unwrap();
}

fn measure(conn: &Connection, query: &str, reps: usize) -> (f64, usize) {
    let mut total = 0f64;
    let mut hits = 0usize;
    for _ in 0..reps {
        let filter = PhotoFilter {
            is_deleted: false,
            ocr_text: Some(query.to_string()),
            ..Default::default()
        };
        let start = Instant::now();
        let page = light_album_lib::db::photo::query_paged(conn, &filter, None, 100).unwrap();
        total += start.elapsed().as_secs_f64() * 1000.0;
        hits = page.total as usize;
    }
    (total / reps as f64, hits)
}

#[test]
#[ignore = "builds a 100k-row corpus; run manually"]
fn ocr_search_throughput_100k() {
    let dir = tempdir().unwrap();

    for &n in &[10_000usize, 50_000, 100_000] {
        let db_path = dir.path().join(format!("bench-{n}.db"));
        let mut conn = Connection::open(&db_path).unwrap();
        schema::run_migrations(&conn, &db_path).unwrap();

        let build = Instant::now();
        build_corpus(&mut conn, n);
        let build_s = build.elapsed().as_secs_f64();

        // 预热一次，避免首次 prepare/缓存冷启动混入平均值。
        let _ = measure(&conn, "发票号码", 1);
        let (fts_ms, fts_hits) = measure(&conn, "发票号码", 5);
        let (short_ms, short_hits) = measure(&conn, "发票", 5);
        let (miss_ms, miss_hits) = measure(&conn, "完全不存在的词", 3);

        let expected = n / 50;
        println!(
            "n={n}: build={build_s:.1}s  FTS={fts_ms:.2}ms ({fts_hits})  instr={short_ms:.2}ms ({short_hits})  miss={miss_ms:.2}ms ({miss_hits})"
        );
        assert_eq!(fts_hits, expected);
        assert_eq!(short_hits, expected);
        assert_eq!(miss_hits, 0);
    }
}
