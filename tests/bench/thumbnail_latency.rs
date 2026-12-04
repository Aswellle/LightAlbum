//! 缩略图生成延迟基准 — 原生解码路径（JPEG → WEBP）。
//!
//! 覆盖 S / M / L / XL 四档，输入为 4000×3000 的 12MP JPEG（接近常见的
//! 手机/相机照片）。测得的是一次完整调用：解码源图 + 缩放/裁切 + WEBP 编码。
//! HEIC / RAW 走 sidecar，不在本基准范围内。
//!
//! 运行：
//!   cargo bench --bench thumbnail_latency

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use image::{ImageBuffer, Rgb};
use light_album_lib::thumbnail::{encoder, ThumbSize};
use std::path::{Path, PathBuf};
use tempfile::tempdir;

fn make_source(dir: &Path) -> PathBuf {
    let path = dir.join("source.jpg");
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(4000, 3000, |x, y| {
        Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
    });
    img.save(&path).expect("write source jpeg");
    path
}

fn bench_thumbnail_generation(c: &mut Criterion) {
    let dir = tempdir().expect("tempdir");
    let source = make_source(dir.path());
    let quality = 80;

    let mut group = c.benchmark_group("thumbnail_generate_native");
    group.sample_size(20);

    for (label, size) in [
        ("s", ThumbSize::S),
        ("m", ThumbSize::M),
        ("l", ThumbSize::L),
        ("xl", ThumbSize::Xl),
    ] {
        group.bench_with_input(BenchmarkId::new("12mp_jpeg", label), &size, |b, size| {
            b.iter(|| {
                encoder::generate_thumbnail(std::hint::black_box(&source), *size, quality)
                    .expect("thumbnail")
            });
        });
    }

    group.finish();
}

criterion_group!(benches, bench_thumbnail_generation);
criterion_main!(benches);
