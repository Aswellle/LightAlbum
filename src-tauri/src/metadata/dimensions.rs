// src-tauri/src/metadata/dimensions.rs
//
// 读取图片的像素尺寸。
//
// JPEG 只读文件头。`image::image_dimensions` 对 JPEG 会先把整个文件读进内存再解析
// 文件头（image 0.25 的 `JpegDecoder::new` 以 `read_to_end` 开头）：12 MP 的 JPEG
// 读一次尺寸比算一遍哈希还慢，拼接了额外数据的大文件则会整个进内存。导入时每个
// 新文件都要读一次尺寸，大图冷导入里这一步占了四成左右的 CPU。
//
// 这里按标记顺序跳过 SOI 之后的各段（APPn、DQT、DHT……），在第一个 SOF 段里取
// 宽高，只读文件头的前缀，最多读到 [`MAX_HEADER_BYTES`]。文件头不是这个结构、
// 读到上限还没遇到 SOF、或者尺寸为 0（由后面的 DNL 段定义）时，退回
// `image::image_dimensions`：结果与原来一致，只是慢。
//
// 其它格式（PNG、WebP、BMP、TIFF、GIF）的解码器本来就只读文件头，照旧走 image。

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// 第一次读取的文件头长度。常见的 JPEG 在几十 KB 之内就能遇到 SOF。
const FIRST_PREFIX: usize = 64 * 1024;
/// 文件头最多读这么多。相机直出的 JPEG 带 ICC、XMP、多图时，APP 段可以有几百 KB。
const MAX_HEADER_BYTES: usize = 1024 * 1024;

/// 帧头标记（Start Of Frame）。C4（DHT）、C8（JPG）、CC（DAC）不是帧头。
pub(super) const SOF_MARKERS: [u8; 13] = [
    0xC0, 0xC1, 0xC2, 0xC3, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF,
];

/// 图片的像素尺寸。读不出来（格式不支持、文件损坏）时为 `None`。
pub fn read(path: &Path) -> Option<(u32, u32)> {
    let extension = path.extension().and_then(|e| e.to_str());
    let file = File::open(path).ok()?;
    read_from(&mut BufReader::with_capacity(FIRST_PREFIX, file), extension)
}

/// 同 [`read`]，从一个位于文件开头的读取器里读。`extension` 是文件的扩展名：
/// JPEG 的快路径走不通时按它选解码器，与 `image::image_dimensions` 的做法一致。
/// 导入与 watcher 同步用它，整个文件只打开一次（`scanner::source::Source`）。
pub fn read_from<R: BufRead + Seek>(reader: &mut R, extension: Option<&str>) -> Option<(u32, u32)> {
    if let Some(dims) = jpeg_dimensions_from(reader) {
        return Some(dims);
    }
    let format = extension.and_then(image::ImageFormat::from_extension)?;
    reader.seek(SeekFrom::Start(0)).ok()?;
    image::ImageReader::with_format(reader, format)
        .into_dimensions()
        .ok()
}

/// 文件头扫描到某一步的结论。
#[derive(Debug, PartialEq, Eq)]
enum Scan {
    /// 在 SOF 段里读到了宽高。
    Found((u32, u32)),
    /// 已读到的部分还没到能下结论的地方，需要更多字节。
    NeedMore,
    /// 不是按这个结构组织的 JPEG，或者已经能断定文件头里没有可用的 SOF。
    Invalid,
}

/// 只读文件头取 JPEG 的尺寸。拿不到时返回 `None`，由调用方退回完整解码。
#[cfg(test)]
fn jpeg_dimensions(path: &Path) -> Option<(u32, u32)> {
    let file = File::open(path).ok()?;
    jpeg_dimensions_from(&mut BufReader::with_capacity(FIRST_PREFIX, file))
}

/// 同 [`jpeg_dimensions`]，读一个已经打开的读取器。返回时读取器的位置没有定义。
///
/// 先扫缓冲里已有的字节：帧头就在眼前时不再读。导入时这个读取器刚读完 EXIF，缓冲
/// 里就是文件头，于是 JPEG 的元数据、尺寸、EXIF 加起来只读这一段。
fn jpeg_dimensions_from<R: BufRead + ?Sized>(reader: &mut R) -> Option<(u32, u32)> {
    match scan(reader.fill_buf().ok()?) {
        Scan::Found(dims) => return Some(dims),
        Scan::Invalid => return None,
        Scan::NeedMore => {}
    }
    let mut buf = Vec::with_capacity(FIRST_PREFIX);
    loop {
        let target = if buf.is_empty() {
            FIRST_PREFIX
        } else {
            buf.len().saturating_mul(2)
        };
        if target > MAX_HEADER_BYTES {
            return None;
        }
        let wanted = (target - buf.len()) as u64;
        // 读满这一段，或者读到文件结束。
        if (&mut *reader).take(wanted).read_to_end(&mut buf).is_err() {
            return None;
        }
        match scan(&buf) {
            Scan::Found(dims) => return Some(dims),
            Scan::Invalid => return None,
            // 没读满就是文件已经到头，再读也没有了。
            Scan::NeedMore if buf.len() < target => return None,
            Scan::NeedMore => {}
        }
    }
}

/// 扫描一个 JPEG 文件头。
///
/// 所有下标都经过边界检查；每处理一个标记至少前进 2 字节，循环由缓冲区长度封顶。
fn scan(buf: &[u8]) -> Scan {
    if buf.len() < 2 {
        return Scan::NeedMore;
    }
    if buf[0] != 0xFF || buf[1] != 0xD8 {
        return Scan::Invalid;
    }
    let mut i = 2;
    loop {
        // 标记以 0xFF 开头，前面允许任意多个填充字节 0xFF。
        loop {
            match buf.get(i) {
                None => return Scan::NeedMore,
                Some(0xFF) => i += 1,
                Some(_) => break,
            }
        }
        let marker = match buf.get(i) {
            Some(marker) => *marker,
            None => return Scan::NeedMore,
        };
        // 0xFF00 只出现在熵编码数据里；在文件头里遇到说明结构不对。
        if marker == 0x00 {
            return Scan::Invalid;
        }
        i += 1;
        match marker {
            // 不带长度字段的独立标记。
            0x01 | 0xD0..=0xD7 => continue,
            // 还没读到帧头就又遇到 SOI 或者文件结束。
            0xD8 | 0xD9 => return Scan::Invalid,
            _ => {}
        }

        // 长度字段：2 字节，大端，含自身。
        let (Some(hi), Some(lo)) = (buf.get(i), buf.get(i + 1)) else {
            return Scan::NeedMore;
        };
        let len = usize::from(u16::from_be_bytes([*hi, *lo]));
        if len < 2 {
            return Scan::Invalid;
        }

        if SOF_MARKERS.contains(&marker) {
            // 段体：精度 1 字节、高 2 字节、宽 2 字节，之后是分量表。
            if len < 8 {
                return Scan::Invalid;
            }
            let Some(body) = buf.get(i..i + 7) else {
                return Scan::NeedMore;
            };
            let height = u32::from(u16::from_be_bytes([body[3], body[4]]));
            let width = u32::from(u16::from_be_bytes([body[5], body[6]]));
            // 高或宽为 0 表示尺寸由扫描数据之后的 DNL 段给出，交给完整解码。
            return if width == 0 || height == 0 {
                Scan::Invalid
            } else {
                Scan::Found((width, height))
            };
        }

        let end = i + len;
        if buf.len() < end {
            return Scan::NeedMore;
        }
        // 扫描数据开始了还没见到帧头：文件头里没有尺寸。
        if marker == 0xDA {
            return Scan::Invalid;
        }
        i = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一个段：标记、长度字段（含自身的 2 字节）、段体。段体不能超过 65 533 字节——
    /// 长度是 16 位字段，真实文件里更大的元数据都是拆成多段写的。
    fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
        assert!(body.len() <= 65_533, "a JPEG segment cannot hold more");
        let mut out = vec![0xFF, marker];
        out.extend_from_slice(&u16::try_from(body.len() + 2).unwrap().to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    /// 帧头段：精度 8 位、高、宽、三个分量。
    fn sof(marker: u8, width: u16, height: u16) -> Vec<u8> {
        segment(
            marker,
            &[
                8,
                (height >> 8) as u8,
                height as u8,
                (width >> 8) as u8,
                width as u8,
                3,
                1,
                0x11,
                0,
                2,
                0x11,
                1,
                3,
                0x11,
                1,
            ],
        )
    }

    /// 最小结构的 JPEG：SOI、APP0、DQT、帧头、SOS、EOI。
    fn jpeg_bytes(marker: u8, width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8];
        bytes.extend(segment(
            0xE0,
            &[0x4A, 0x46, 0x49, 0x46, 0, 1, 1, 0, 0, 1, 0, 1, 0, 0],
        ));
        bytes.extend(segment(0xDB, &[0]));
        bytes.extend(sof(marker, width, height));
        bytes.extend(segment(0xDA, &[0]));
        bytes.extend_from_slice(&[0xFF, 0xD9]);
        bytes
    }

    /// 把字节写进一个临时目录里的文件，文件名带指定的扩展名（`image_dimensions`
    /// 退回完整解码时按扩展名判断格式）。目录在返回值存活期间保持存在。
    fn temp_file(bytes: &[u8], ext: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("image.{ext}"));
        std::fs::write(&path, bytes).unwrap();
        (dir, path)
    }

    #[test]
    fn reads_width_and_height_from_the_frame_header() {
        assert_eq!(
            scan(&jpeg_bytes(0xC0, 4032, 3024)),
            Scan::Found((4032, 3024))
        );
        assert_eq!(scan(&jpeg_bytes(0xC0, 1, 65535)), Scan::Found((1, 65535)));
    }

    #[test]
    fn accepts_every_frame_header_marker() {
        for marker in SOF_MARKERS {
            assert_eq!(
                scan(&jpeg_bytes(marker, 640, 480)),
                Scan::Found((640, 480)),
                "marker {marker:#04x}"
            );
        }
    }

    #[test]
    fn skips_fill_bytes_and_standalone_markers() {
        let mut bytes = vec![0xFF, 0xD8];
        bytes.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0x01]); // 填充字节 + TEM
        bytes.extend_from_slice(&[0xFF, 0xD7]); // RST7
        bytes.extend(sof(0xC2, 1024, 768));
        assert_eq!(scan(&bytes), Scan::Found((1024, 768)));
    }

    #[test]
    fn a_scan_or_the_end_before_a_frame_header_is_invalid() {
        let mut scan_first = vec![0xFF, 0xD8];
        scan_first.extend(segment(0xDA, &[0]));
        scan_first.extend(sof(0xC0, 10, 10));
        assert_eq!(scan(&scan_first), Scan::Invalid);

        assert_eq!(scan(&[0xFF, 0xD8, 0xFF, 0xD9]), Scan::Invalid);
        assert_eq!(scan(&[0xFF, 0xD8, 0xFF, 0xD8]), Scan::Invalid);
    }

    #[test]
    fn a_header_cut_before_the_dimensions_needs_more_bytes() {
        let bytes = jpeg_bytes(0xC0, 800, 600);
        let sof_at = bytes.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        // 帧头一共 9 个字节（标记 2、长度 2、精度 1、高 2、宽 2）：少一个字节都读不出宽。
        for cut in [0, 1, 2, 3, 20, sof_at + 1, sof_at + 8] {
            assert_eq!(scan(&bytes[..cut]), Scan::NeedMore, "cut at {cut}");
        }
        // 正好读到帧头的最后一个字节就够了，后面的扫描数据无关。
        for cut in [sof_at + 9, sof_at + 10, bytes.len() - 1, bytes.len()] {
            assert_eq!(scan(&bytes[..cut]), Scan::Found((800, 600)), "cut at {cut}");
        }
    }

    #[test]
    fn malformed_lengths_are_invalid_rather_than_an_endless_loop() {
        // 长度为 0 或 1：段连自己的长度字段都装不下。
        assert_eq!(scan(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x00]), Scan::Invalid);
        assert_eq!(scan(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x01]), Scan::Invalid);
        // 帧头段装不下精度、高、宽。
        assert_eq!(
            scan(&[0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x05, 8, 0, 1]),
            Scan::Invalid
        );
        // 文件头里出现转义的数据字节。
        assert_eq!(scan(&[0xFF, 0xD8, 0xFF, 0x00]), Scan::Invalid);
    }

    #[test]
    fn zero_dimensions_are_left_to_the_full_decoder() {
        assert_eq!(scan(&jpeg_bytes(0xC0, 640, 0)), Scan::Invalid);
        assert_eq!(scan(&jpeg_bytes(0xC0, 0, 480)), Scan::Invalid);
    }

    #[test]
    fn anything_else_is_not_a_jpeg_header() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        assert_eq!(scan(&png), Scan::Invalid);
        assert_eq!(scan(&[]), Scan::NeedMore);
        assert_eq!(scan(&[0xFF]), Scan::NeedMore);
        assert_eq!(scan(&[0xFF, 0xD8]), Scan::NeedMore);
        // 只剩填充字节，标记码还没读到。
        assert_eq!(scan(&[0xFF, 0xD8, 0xFF, 0xFF]), Scan::NeedMore);
    }

    #[test]
    fn a_file_that_ends_inside_the_header_has_no_fast_answer() {
        let bytes = jpeg_bytes(0xC0, 800, 600);
        let sof_at = bytes.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        for cut in [0, 2, 20, sof_at + 8] {
            let (_dir, path) = temp_file(&bytes[..cut], "jpg");
            assert_eq!(jpeg_dimensions(&path), None, "cut at {cut}");
        }
        // 读完整个帧头就能回答，哪怕后面的扫描数据是坏的。
        let (_dir, path) = temp_file(&bytes[..sof_at + 9], "jpg");
        assert_eq!(jpeg_dimensions(&path), Some((800, 600)));
    }

    #[test]
    fn a_large_header_is_read_in_stages() {
        // 240 KB 的元数据拆成四个 60 KB 的段，超过第一次读取的 64 KB：
        // 需要继续读才能见到帧头。
        let mut bytes = vec![0xFF, 0xD8];
        for _ in 0..4 {
            bytes.extend(segment(0xE2, &vec![0u8; 60_000]));
        }
        bytes.extend(sof(0xC2, 1024, 768));
        let (_dir, path) = temp_file(&bytes, "jpg");
        assert_eq!(jpeg_dimensions(&path), Some((1024, 768)));
        assert_eq!(read(&path), Some((1024, 768)));
    }

    #[test]
    fn a_header_beyond_the_limit_falls_back_to_the_full_decoder() {
        // 帧头在 1 MB 之后：快路径放弃，由 image crate 给出同样的尺寸。
        let mut bytes = vec![0xFF, 0xD8];
        let segments = MAX_HEADER_BYTES / 60_000 + 1;
        for _ in 0..segments {
            bytes.extend(segment(0xE2, &vec![0u8; 60_000]));
        }
        bytes.extend(segment(0xDB, &[0]));
        bytes.extend(sof(0xC0, 320, 240));
        bytes.extend(segment(0xDA, &[0]));
        bytes.extend_from_slice(&[0xFF, 0xD9]);
        let (_dir, path) = temp_file(&bytes, "jpg");
        assert_eq!(jpeg_dimensions(&path), None);
        assert_eq!(read(&path), image::image_dimensions(&path).ok());
    }

    #[test]
    fn agrees_with_the_image_crate_on_the_tracked_jpeg() {
        let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/orientation-6.jpg");
        let expected = image::image_dimensions(&sample).ok();
        assert!(expected.is_some(), "fixture is a decodable JPEG");
        assert_eq!(jpeg_dimensions(&sample), expected);
        assert_eq!(read(&sample), expected);
    }

    #[test]
    fn agrees_with_jpegs_written_by_the_image_crate() {
        for (width, height) in [(321u32, 123u32), (1, 1), (17, 4096)] {
            let image = image::DynamicImage::new_rgb8(width, height);
            let mut encoded = std::io::Cursor::new(Vec::new());
            image
                .write_to(&mut encoded, image::ImageFormat::Jpeg)
                .unwrap();
            let (_dir, path) = temp_file(encoded.get_ref(), "jpg");
            let expected = image::image_dimensions(&path)
                .unwrap_or_else(|e| panic!("image crate cannot read its own file: {e:?}"));
            assert_eq!(read(&path), Some(expected));
            assert_eq!(expected, (width, height));
        }
    }

    /// 对一个目录里的全部 JPEG 与 image crate 逐个比对。仓库里跟踪的 JPEG 样本
    /// 只有一个，大量样本（基准数据集）不在版本库里，所以用环境变量指定目录：
    /// `LA_JPEG_SAMPLE_DIR=<目录> cargo test dimensions`。没设变量时不做任何事。
    #[test]
    fn agrees_with_the_image_crate_on_a_sample_directory() {
        let Ok(dir) = std::env::var("LA_JPEG_SAMPLE_DIR") else {
            return;
        };
        let mut checked = 0usize;
        let mut mismatches = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(dir)];
        while let Some(dir) = stack.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let is_jpeg = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg")
                });
                if !is_jpeg {
                    continue;
                }
                let expected = image::image_dimensions(&path).ok();
                let actual = read(&path);
                checked += 1;
                if actual != expected {
                    mismatches.push(format!(
                        "{}: fast {actual:?}, image crate {expected:?}",
                        path.display()
                    ));
                }
            }
        }
        assert!(
            checked > 0,
            "no JPEG found under {}",
            std::env::var("LA_JPEG_SAMPLE_DIR").unwrap()
        );
        assert!(
            mismatches.is_empty(),
            "{} of {checked} JPEG(s) disagree:\n{}",
            mismatches.len(),
            mismatches.join("\n")
        );
    }

    #[test]
    fn other_formats_keep_their_dimensions() {
        let image = image::DynamicImage::new_rgb8(64, 48);
        let mut encoded = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let (_dir, path) = temp_file(encoded.get_ref(), "png");
        assert_eq!(read(&path), Some((64, 48)));
        // 不是图片的文件：两种读法都读不出来，不 panic。
        let (_dir, text) = temp_file(b"not an image at all", "txt");
        assert_eq!(read(&text), None);
    }
}
