// OCR 图像输入分支的实机测试（默认忽略）。
//
//   set LIGHTALBUM_TEST_ASSETS=<含 sample.heic / sample.avif / raw/*.cr2 … 的目录>
//   set LIGHTALBUM_TEST_IMAGES=<可选：额外的真实截图目录>
//   cargo test --test ocr_image_source_test -- --ignored --nocapture
//
// 图片目录只从环境变量读取，代码里不出现任何本机路径。
//
// `image_source::load_ocr_image` 按扩展名分流到三条不同的解码路径：
//   1. 常规格式 → thumbnail::encoder::open_image
//   2. HEIC/HEIF/AVIF → Sharp sidecar 导出临时 PNG
//   3. 相机 RAW → thumbnail::raw_preview::extract_preview
// 这里逐条驱动真实文件，确认输出是 RGB、最长边受限、且宽高比未被裁剪。
//
// sidecar 分支需要打包好的 `src-tauri/binaries/sharp-worker-<triple>`；
// 找不到时该分支会被跳过（并打印原因），而不是伪装成通过。
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use light_album_lib::ocr::image_source;
use light_album_lib::thumbnail::sidecar::SidecarHandle;

fn assets_dir() -> PathBuf {
    PathBuf::from(
        std::env::var("LIGHTALBUM_TEST_ASSETS")
            .expect("set LIGHTALBUM_TEST_ASSETS to the tests/assets/images directory"),
    )
}

/// 可选的额外图片目录（真实截图等）。只从环境变量读取，不在代码里写任何本机路径。
fn extra_images_dir() -> Option<PathBuf> {
    std::env::var_os("LIGHTALBUM_TEST_IMAGES").map(PathBuf::from)
}

fn sidecar_handle() -> (Arc<Mutex<SidecarHandle>>, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    // 二进制必须叫 `sharp-worker[.exe]` 且位于 data_dir 下，与
    // sidecar_binary_path 的查找规则一致；仓库里带 triple 后缀，这里暂存一份。
    let src = std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("binaries"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().starts_with("sharp-worker-"))
                .unwrap_or(false)
        })
        .expect("packaged sidecar binary");
    let dst = tmp.path().join(if cfg!(windows) {
        "sharp-worker.exe"
    } else {
        "sharp-worker"
    });
    std::fs::copy(&src, &dst).unwrap();

    let mut handle = SidecarHandle::new(tmp.path().to_path_buf());
    // 打包后的 sharp 运行时位于 src-tauri/binaries/sharp。
    handle.set_resource_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("binaries"));
    (Arc::new(Mutex::new(handle)), tmp)
}

fn sidecar_binary_present() -> bool {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("binaries");
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .any(|e| e.file_name().to_string_lossy().starts_with("sharp-worker-"))
        })
        .unwrap_or(false)
}

#[test]
#[ignore = "requires tests/assets/images; set LIGHTALBUM_TEST_ASSETS"]
fn regular_formats_decode_to_bounded_rgb() {
    let root = assets_dir();
    let sidecar = Arc::new(Mutex::new(SidecarHandle::new(std::env::temp_dir())));

    let jpeg = root.join("sample.jpg");
    assert!(jpeg.exists(), "missing {}", jpeg.display());
    let img = image_source::load_ocr_image(&jpeg, 1024, &sidecar).expect("decode JPEG");
    assert!(
        img.width() <= 1024 && img.height() <= 1024,
        "longest side capped"
    );
    // 1200×800 → 1024×683（等比，不裁剪）
    assert_eq!(img.width(), 1024);
    assert!(
        (i64::from(img.height()) - 683).abs() <= 1,
        "aspect ratio kept"
    );
    println!("JPEG 1200x800 -> {}x{}", img.width(), img.height());
}

#[test]
#[ignore = "requires a packaged sidecar and tests/assets/images"]
fn heic_and_avif_decode_through_the_sidecar() {
    if !sidecar_binary_present() {
        eprintln!(
            "SKIP: src-tauri/binaries/sharp-worker-* not found; run sidecar/scripts/bundle.js"
        );
        return;
    }
    let root = assets_dir();
    let (sidecar, _tmp) = sidecar_handle();

    for name in ["sample.heic", "sample.heif", "sample.avif"] {
        let path = root.join(name);
        assert!(path.exists(), "missing {}", path.display());
        let img = image_source::load_ocr_image(&path, 2048, &sidecar)
            .unwrap_or_else(|e| panic!("decode {name} via sidecar failed: {e}"));
        assert!(
            img.width() > 0 && img.height() > 0,
            "{name} produced empty image"
        );
        assert!(
            img.width().max(img.height()) <= 2048,
            "{name} longest side must be capped"
        );
        println!("{name} -> {}x{}", img.width(), img.height());
    }
}

#[test]
#[ignore = "requires tests/assets/images; set LIGHTALBUM_TEST_ASSETS"]
fn raw_formats_extract_an_embedded_preview() {
    let root = assets_dir().join("raw");
    assert!(root.is_dir(), "missing raw fixtures at {}", root.display());
    let sidecar = Arc::new(Mutex::new(SidecarHandle::new(std::env::temp_dir())));

    // dng-Blackmagic.dng 的内嵌预览不是可解码的普通 JPEG，按 README 是预期失败样本。
    let expected_failure = "dng-Blackmagic.dng";
    let mut ok = 0;
    let mut failures = Vec::new();

    let mut entries: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    entries.sort();

    for path in entries {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        match image_source::load_ocr_image(&path, 2048, &sidecar) {
            Ok(img) => {
                assert!(
                    img.width() > 0 && img.height() > 0,
                    "{name} produced empty image"
                );
                assert!(
                    img.width().max(img.height()) <= 2048,
                    "{name} longest side must be capped"
                );
                println!("{name} -> {}x{}", img.width(), img.height());
                ok += 1;
            }
            Err(e) => {
                println!("{name} FAILED: {e}");
                failures.push(name.clone());
                assert_eq!(
                    name, expected_failure,
                    "unexpected RAW decode failure for {name}: {e}"
                );
            }
        }
    }

    assert!(ok >= 8, "most RAW fixtures must decode, got {ok}");
    assert_eq!(failures, vec![expected_failure.to_string()]);
}

#[test]
#[ignore = "requires tests/assets/images; set LIGHTALBUM_TEST_ASSETS"]
fn unknown_extension_falls_back_to_the_regular_decoder() {
    // 真实语料里常见「扩展名与内容不符」：PNG 扩展名实际是 JPEG。
    // load_ocr_image 按扩展名选解码器，PNG 扩展名会走 image crate 的格式探测，
    // 仍应成功解出像素。
    //
    // 目录只来自环境变量，不在代码里硬编码任何本机路径：
    //   LIGHTALBUM_TEST_ASSETS  必填，仓库测试资产目录
    //   LIGHTALBUM_TEST_IMAGES  可选，额外的真实截图目录
    let mut roots = vec![assets_dir()];
    if let Some(extra) = extra_images_dir() {
        roots.push(extra);
    }
    let mut checked = 0;
    for root in roots.iter().filter(|r| r.is_dir()) {
        for entry in std::fs::read_dir(root).unwrap().filter_map(|e| e.ok()) {
            let path = entry.path();
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if ext != "png" {
                continue;
            }
            let sidecar = Arc::new(Mutex::new(SidecarHandle::new(std::env::temp_dir())));
            match image_source::load_ocr_image(&path, 2048, &sidecar) {
                Ok(img) => {
                    assert!(img.width() > 0 && img.height() > 0);
                    checked += 1;
                }
                Err(e) => panic!("{}: {e}", path.display()),
            }
        }
    }
    // 这个用例依赖「扩展名与内容不符」的样本，属于可选夹具：
    // tests/assets/images 里没有 .PNG 时不应判失败，只打印跳过原因。
    if checked == 0 {
        eprintln!("SKIP: no .PNG-extension fixtures found under {roots:?}");
        return;
    }
    println!("decoded {checked} .PNG-extension fixtures");
}
