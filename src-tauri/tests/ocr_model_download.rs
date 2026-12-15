// 模型下载与安装的网络集成测试。
//
// 默认忽略：CI 不执行网络下载。需要验证模型清单/URL/SHA-256 时手动运行：
//   cargo test --test ocr_model_download -- --ignored --nocapture
use light_album_lib::ocr::models;
use tempfile::tempdir;

#[test]
#[ignore = "downloads ~31 MB from Hugging Face; run manually"]
fn downloads_and_installs_verified_models() {
    let dir = tempdir().unwrap();
    let mut last_pct = 0u64;
    let manifest = models::download_and_install(dir.path(), |done, total| {
        let pct = done * 100 / total.max(1);
        if pct >= last_pct + 20 {
            last_pct = pct;
            println!("download {pct}% ({done}/{total})");
        }
    })
    .expect("model download failed");

    assert_eq!(manifest.engine, light_album_lib::ocr::OCR_ENGINE_ID);
    assert_eq!(manifest.dict_count, 18_708);
    assert!(models::verify_installed(dir.path()));

    let det = std::fs::metadata(models::det_path(dir.path())).unwrap();
    let rec = std::fs::metadata(models::rec_path(dir.path())).unwrap();
    assert_eq!(det.len(), 9_880_512);
    assert_eq!(rec.len(), 21_159_378);

    let dict: Vec<String> =
        serde_json::from_str(&std::fs::read_to_string(models::dict_path(dir.path())).unwrap())
            .unwrap();
    assert!(dict.iter().any(|c| c == "中"));
}
