# 实机测试图片资产

本目录用于存放实机端到端 / 联调测试所需的真实图片。图片体积较大，`tests/assets/images/`
被 `.gitignore` 排除，不进入仓库；需要时按下面的清单重新获取。

## 目录结构

```
tests/assets/images/
├── sample.jpg            1200×800 JPEG（ffmpeg testsrc2 生成）
├── sample.avif           1200×800 AVIF（ffmpeg libaom-av1 生成）
├── sample.heic           1280×854 HEIC（libheif 官方示例）
├── sample.heif           同上，HEIF 扩展名
└── raw/
    ├── cr2-Canon.cr2     Canon EOS 40D sRAW2
    ├── cr3-Canon.cr3     Canon EOS R6
    ├── nef-Nikon-2.nef   Nikon D2H
    ├── arw-Sony.arw      Sony ILCE-7S
    ├── dng-Canon-5D3.dng Canon EOS 5D Mark III
    ├── orf-Olympus.orf   Olympus C5050Z
    ├── rw2-Panasonic.rw2 Panasonic DMC-LX7
    └── raf-Fujifilm.raf  Fujifilm FinePix S5000
```

额外保留的边界样本：`nef-Nikon.nef`（扫描仪文件，rawler 原生不支持，
但内嵌 JPEG 兜底可提取）、`dng-Samsung-2.dng`（rawler 无法识别，内嵌 JPEG
兜底可提取）、`dng-Sigma-fp.dng`（正常 DNG）。`dng-Blackmagic.dng` 是当前
唯一预期失败的样本（内嵌预览不是可解码的普通 JPEG），用于确认失败路径不会崩溃。

## 来源与许可

- RAW：<https://raw.pixls.us/>，CC0（Public Domain Dedication）。
  文件 ID：CR2 2102、CR3 4659、NEF 5227、ARW 1582、DNG 2204、ORF 254、
  RW2 7008、RAF 2726。
- HEIC/HEIF：<https://github.com/strukturag/libheif/blob/master/examples/example.heic>
  （libheif 示例文件，LGPL-3.0）。
- JPEG/AVIF：本地生成，无第三方版权。

## SHA-256

```
fbc80847139cb4c241d7685d8cdd4bd262b78fa9964ee7c6fd3880e41b564967  sample.avif
7f8b363e4936c0666a25f64f3a92fda10bd8e5453be4592530b65a55dd98f3f2  sample.heic
7f8b363e4936c0666a25f64f3a92fda10bd8e5453be4592530b65a55dd98f3f2  sample.heif
7c31ab6dceeacd87e630c5037319e147f87e83f9c62abc8e8dd88f2ad62b8747  sample.jpg
a35ebb2fbec929daa5beb20d1ce5c15a8aac7b1a7a231455387f3df8a7442e07  raw/arw-Sony.arw
ba644e7dd2abe74eca260e67f0206ff113bf0f62e710f8130611e964d6be5bf1  raw/cr2-Canon.cr2
74abb0a113d075ad9887a058082f40dd2a938c4813a08474d82356f11a027778  raw/cr3-Canon.cr3
1d77dcc6cdb839b10c1948f0b4471984ab48cf15e973fb77520584cee72b603e  raw/dng-Canon-5D3.dng
f4b013e78204ebaadd740d93416080856b3c51ec154760e2e2de0e552873044a  raw/orf-Olympus.orf
dabd5e74521a6980156be9fd4b88d0c37b0fe4d0e0e6f5c12db8cffff1b76297  raw/raf-Fujifilm.raf
d142a23aca836053ed53e9ce3cb3ed2d434541d734d71a94a6eefadcd08bd31b  raw/rw2-Panasonic.rw2
```

## 重新获取

RAW（示例）：

```bash
curl -L -A "Mozilla/5.0" -o tests/assets/images/raw/cr3-Canon.cr3 \
  "https://raw.pixls.us/getfile.php/4659/nice/Canon%20-%20EOS%20R6%20-%203%3A2.CR3"
```

HEIC：

```bash
curl -L -o tests/assets/images/sample.heic \
  "https://raw.githubusercontent.com/strukturag/libheif/master/examples/example.heic"
cp tests/assets/images/sample.heic tests/assets/images/sample.heif
```

JPEG / AVIF：

```bash
ffmpeg -f lavfi -i "testsrc2=size=1200x800:rate=1" -frames:v 1 -q:v 3 \
  tests/assets/images/sample.jpg
ffmpeg -i tests/assets/images/sample.jpg -c:v libaom-av1 -still-picture 1 -crf 30 \
  tests/assets/images/sample.avif
```

## OCR 实机测试

`ocr_image_source_test.rs`、`ocr_pipeline_test.rs`、`ocr_real_images_test.rs` 默认
`#[ignore]`，需要真实模型与图片：

```bash
# 模型目录（det.onnx / rec.onnx / rec_dict.json）
export LIGHTALBUM_OCR_MODEL_DIR=/path/to/model-dir
# 图片资产目录（sample.heic / sample.avif / raw/*）
export LIGHTALBUM_TEST_ASSETS=$PWD/tests/assets/images
# 真实截图目录（任意含文字的 jpg/png）
export LIGHTALBUM_TEST_IMAGES=/path/to/real-images

cargo test --test ocr_image_source_test -- --ignored --nocapture --test-threads=1
cargo test --test ocr_pipeline_test    -- --ignored --nocapture
cargo test --test ocr_real_images_test -- --ignored --nocapture --test-threads=1
```

`ocr_image_source_test` 覆盖三条解码分支：常规格式、HEIC/HEIF/AVIF（Sharp
sidecar，需要 `src-tauri/binaries/sharp-worker-*`）、相机 RAW（rawler 内嵌预览）。
其中「扩展名与内容不符」的用例会同时扫描 `LIGHTALBUM_TEST_ASSETS` 与
`LIGHTALBUM_TEST_IMAGES`（后者可选）。两个目录都只从环境变量读取，
测试代码里不硬编码任何本机路径。
`ocr_real_images_test` 对真实截图断言可验证的客观事实（能识别出文本、无控制
字符、耗时上限、写入后可被检索），不硬编码具体文案。

### sidecar 冒烟测试的 HEIC 夹具

`sidecar/test/smoke.js` 的 HEIC 用例需要 `sidecar/test/fixtures/sample.heic`。
该文件来自 libheif 示例（LGPL-3.0），**不随仓库分发**，本地验证时手动复制：

```bash
cp tests/assets/images/sample.heic sidecar/test/fixtures/sample.heic
```

没有该文件时冒烟测试会跳过 HEIC 用例并打印 `export HEIC skipped`。
