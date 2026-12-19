// src-tauri/src/metadata/jpeg.rs
//
// 在 JPEG 的文件头里走一遍，找 Exif 段。
//
// exif crate 的 `read_from_container` 对 JPEG 会一段一段往下读，直到遇到 Exif 段。
// 没有遇到时（不少软件导出的 JPEG 没有也不需要 EXIF）它不会停在扫描数据的开头，
// 而是把后面的图像数据整个读一遍去找下一个标记：一张 12 MP 的照片只为了确认
// “没有元数据”就被完整读了一遍，算哈希时再读一遍。
//
// 这里走到 SOS（扫描数据的开头）就停：按 JPEG 的结构，元数据段都在它之前。
// 对文件头的容忍方式与 exif crate 一致——段之间的杂散字节、填充字节、不带长度
// 的独立标记都放过，否则本来读得到元数据的文件会变成读不到。
//
// 拿不准的文件（文件头长得离谱、走到一半文件就没了）不在这里下结论，调用方会
// 退回 exif crate。

use std::io::{self, BufRead};

/// 文件头最多走这么多。相机直出的 JPEG 带 ICC、XMP、多张缩略图时文件头有几百 KB；
/// 超过这个量说明结构不对。
const HEADER_LIMIT: u64 = 16 * 1024 * 1024;

const SOI: [u8; 2] = [0xFF, 0xD8];
const APP1: u8 = 0xE1;
/// APP1 段体以它开头的才是 Exif；同样是 APP1 的 XMP 不算。
const EXIF_ID: &[u8] = b"Exif\0\0";

/// 在 JPEG 文件头里找 Exif 段的结果。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExifSegment {
    /// `Exif\0\0` 之后的部分（TIFF 结构）。
    Found(Vec<u8>),
    /// 文件头里没有 Exif 段：图像数据开始了，或者文件头结束了。
    None,
    /// 文件头超过 [`HEADER_LIMIT`]，没有走完。
    TooLarge,
}

/// 在 JPEG 的段里找 Exif。`reader` 位于文件开头。
///
/// 文件在读到一半就没了时返回 `UnexpectedEof`，其它 I/O 错误原样返回。
pub(crate) fn exif_segment<R: BufRead>(reader: &mut R) -> io::Result<ExifSegment> {
    find(reader, HEADER_LIMIT)
}

fn find<R: BufRead>(reader: &mut R, limit: u64) -> io::Result<ExifSegment> {
    let mut signature = [0u8; 2];
    reader.read_exact(&mut signature)?;
    if signature != SOI {
        return Ok(ExifSegment::None);
    }
    let mut walked = signature.len() as u64;
    loop {
        walked += skip_to_prefix(reader)?;
        let marker = loop {
            let byte = read_byte(reader)?;
            walked += 1;
            // 标记前面允许任意多个填充字节 0xFF。
            if byte != 0xFF {
                break byte;
            }
        };
        match marker {
            // TEM、RSTn：不带长度的独立标记。
            0x01 | 0xD0..=0xD7 => continue,
            // 又一个 SOI、EOI，或者扫描数据开始了：文件头到此为止。
            0xD8..=0xDA => return Ok(ExifSegment::None),
            _ => {}
        }

        // 长度含自身的两个字节。
        let length = u16::from_be_bytes([read_byte(reader)?, read_byte(reader)?]);
        walked += 2;
        let Some(body) = length.checked_sub(2) else {
            return Ok(ExifSegment::None);
        };
        let body = u64::from(body);
        if walked + body > limit {
            return Ok(ExifSegment::TooLarge);
        }
        let mut segment = vec![0u8; body as usize];
        reader.read_exact(&mut segment)?;
        walked += body;

        if marker == APP1 && segment.starts_with(EXIF_ID) {
            segment.drain(..EXIF_ID.len());
            return Ok(ExifSegment::Found(segment));
        }
    }
}

/// 跳到下一个 0xFF，停在它前面；返回跳过的字节数。
fn skip_to_prefix<R: BufRead>(reader: &mut R) -> io::Result<u64> {
    let mut skipped = 0u64;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "no marker prefix before the end of the file",
            ));
        }
        match buffer.iter().position(|&byte| byte == 0xFF) {
            Some(at) => {
                reader.consume(at);
                return Ok(skipped + at as u64);
            }
            None => {
                let len = buffer.len();
                reader.consume(len);
                skipped += len as u64;
            }
        }
    }
}

fn read_byte<R: BufRead>(reader: &mut R) -> io::Result<u8> {
    let mut byte = [0u8; 1];
    reader.read_exact(&mut byte)?;
    Ok(byte[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一个段：标记、长度（含自身的 2 字节）、段体。
    fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![0xFF, marker];
        out.extend(u16::try_from(body.len() + 2).unwrap().to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    fn exif_segment_body() -> Vec<u8> {
        let mut body = b"Exif\0\0".to_vec();
        body.extend_from_slice(b"II*\0\x08\0\0\0");
        body
    }

    /// SOI、APP0、`segments`、SOS，然后 `scan` 个字节的图像数据（里面没有 0xFF）和 EOI。
    fn jpeg_with(segments: &[Vec<u8>], scan: usize) -> Vec<u8> {
        let mut bytes = SOI.to_vec();
        bytes.extend(segment(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"));
        for extra in segments {
            bytes.extend_from_slice(extra);
        }
        bytes.extend(segment(0xDA, &[0]));
        bytes.extend(std::iter::repeat_n(0x5A, scan));
        bytes.extend_from_slice(&[0xFF, 0xD9]);
        bytes
    }

    /// 一段字节，顺便记下一共被读走多少。
    struct Counted<'a> {
        bytes: &'a [u8],
        at: usize,
    }

    impl Counted<'_> {
        fn read_up_to(&self) -> usize {
            self.at
        }
    }

    impl io::Read for Counted<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let rest = &self.bytes[self.at..];
            let n = rest.len().min(buf.len());
            buf[..n].copy_from_slice(&rest[..n]);
            self.at += n;
            Ok(n)
        }
    }

    impl io::BufRead for Counted<'_> {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            Ok(&self.bytes[self.at..])
        }

        fn consume(&mut self, n: usize) {
            self.at += n;
        }
    }

    /// 图像数据从哪里开始（SOS 标记的位置）。
    fn scan_starts_at(bytes: &[u8], scan: usize) -> usize {
        bytes.len() - scan - 2 - 4
    }

    #[test]
    fn the_exif_segment_is_found_without_reading_the_image_data() {
        let bytes = jpeg_with(&[segment(0xE1, &exif_segment_body())], 4 * 1024 * 1024);
        let mut reader = Counted {
            bytes: &bytes,
            at: 0,
        };

        let found = exif_segment(&mut reader).unwrap();

        assert_eq!(found, ExifSegment::Found(b"II*\0\x08\0\0\0".to_vec()));
        assert!(reader.read_up_to() < scan_starts_at(&bytes, 4 * 1024 * 1024));
    }

    #[test]
    fn a_jpeg_without_exif_stops_where_the_image_data_starts() {
        // exif crate 在这种文件上会把 4 MB 的图像数据读一遍。
        let scan = 4 * 1024 * 1024;
        let bytes = jpeg_with(&[segment(0xE2, &[0u8; 40_000])], scan);
        let mut reader = Counted {
            bytes: &bytes,
            at: 0,
        };

        let found = exif_segment(&mut reader).unwrap();

        assert_eq!(found, ExifSegment::None);
        assert!(
            reader.read_up_to() <= scan_starts_at(&bytes, scan) + 2,
            "read {} bytes; the image data starts at {}",
            reader.read_up_to(),
            scan_starts_at(&bytes, scan)
        );
    }

    #[test]
    fn stray_bytes_fill_bytes_and_standalone_markers_are_tolerated() {
        // 有的相机在段之间写填充。exif crate 容忍这些，这里也要容忍。
        let mut odd = SOI.to_vec();
        odd.extend_from_slice(&[0x00, 0x12, 0x34]);
        odd.extend_from_slice(&[0xFF, 0x01]);
        odd.extend_from_slice(&[0xFF, 0xFF, 0xD7]);
        odd.extend(segment(0xE1, &exif_segment_body()));
        odd.extend(segment(0xDA, &[0]));
        let mut reader = odd.as_slice();

        assert_eq!(
            exif_segment(&mut reader).unwrap(),
            ExifSegment::Found(b"II*\0\x08\0\0\0".to_vec())
        );
    }

    #[test]
    fn an_app1_that_is_not_exif_is_skipped() {
        // XMP 也放在 APP1 里。
        let xmp = segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>");
        let bytes = jpeg_with(&[xmp, segment(0xE1, &exif_segment_body())], 16);
        let mut reader = bytes.as_slice();

        assert_eq!(
            exif_segment(&mut reader).unwrap(),
            ExifSegment::Found(b"II*\0\x08\0\0\0".to_vec())
        );
    }

    #[test]
    fn anything_that_is_not_a_jpeg_has_no_exif_segment() {
        for bytes in [
            &b"GIF89a"[..],
            b"\x89PNG",
            &[0xD8, 0xFF],
            &[0xFF, 0xD7, 0x11],
        ] {
            let mut reader = bytes;
            assert!(
                matches!(exif_segment(&mut reader), Ok(ExifSegment::None)),
                "{bytes:?}"
            );
        }
        // 连两个字节都读不出来、或者只有一个 SOI：文件在读的过程中就没了。
        for bytes in [&b""[..], &b"\xFF"[..], &[0xFF, 0xD8][..]] {
            let mut reader = bytes;
            assert_eq!(
                exif_segment(&mut reader).err().map(|e| e.kind()),
                Some(io::ErrorKind::UnexpectedEof),
                "{bytes:?}"
            );
        }
    }

    #[test]
    fn a_header_longer_than_the_limit_is_not_judged() {
        let padding = segment(0xE2, &[0u8; 60_000]);
        let bytes = jpeg_with(&[padding, segment(0xE2, &[0u8; 60_000])], 0);
        let mut reader = bytes.as_slice();

        assert_eq!(find(&mut reader, 100_000).unwrap(), ExifSegment::TooLarge);
        let mut reader = bytes.as_slice();
        assert_eq!(find(&mut reader, 1 << 20).unwrap(), ExifSegment::None);
    }

    #[test]
    fn a_file_that_ends_inside_the_header_is_reported_as_cut() {
        let bytes = jpeg_with(&[segment(0xE1, &exif_segment_body())], 0);
        for cut in 1..bytes.len() {
            let mut reader = &bytes[..cut];
            let outcome = exif_segment(&mut reader);
            // 读到完整的 Exif 段之前，文件就没了。
            if outcome.is_ok() {
                assert!(matches!(outcome, Ok(ExifSegment::Found(_))), "cut at {cut}");
            } else {
                assert_eq!(
                    outcome.err().map(|e| e.kind()),
                    Some(io::ErrorKind::UnexpectedEof),
                    "cut at {cut}"
                );
            }
        }
    }

    #[test]
    fn a_length_that_cannot_hold_itself_ends_the_walk() {
        for length in [0u16, 1] {
            let mut bytes = SOI.to_vec();
            bytes.extend_from_slice(&[0xFF, 0xE1]);
            bytes.extend(length.to_be_bytes());
            let mut reader = bytes.as_slice();
            assert_eq!(exif_segment(&mut reader).unwrap(), ExifSegment::None);
        }
    }
}
