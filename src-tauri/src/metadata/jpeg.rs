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
//
// 导入时还要读像素尺寸，它也在同一段文件头里（第一个 SOF 段）。[`read_header`] 走的
// 是同一条路，顺路把两样都取出来：文件头只从磁盘读一遍。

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

/// 文件头走一遍的结论（[`read_header`]）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HeaderWalk {
    /// 见到了能用的帧头，尺寸就在里面。前一项是 `Exif\0\0` 之后的部分，没有 Exif
    /// 段时为 `None`。
    Frame(Option<Vec<u8>>, (u32, u32)),
    /// 扫描数据或文件结束先到，没有能用的帧头：尺寸交给完整解码。Exif 照常给出。
    NoFrame(Option<Vec<u8>>),
    /// 文件头超过 [`HEADER_LIMIT`]，没有走完：不下结论。
    Unfinished,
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
        match next_segment(reader, &mut walked, limit)? {
            Step::Standalone => continue,
            Step::End => return Ok(ExifSegment::None),
            Step::TooLarge => return Ok(ExifSegment::TooLarge),
            Step::Segment(marker, body) => {
                if marker == APP1 && body.starts_with(EXIF_ID) {
                    return Ok(ExifSegment::Found(body[EXIF_ID.len()..].to_vec()));
                }
            }
        }
    }
}

/// 把 JPEG 的文件头走一遍，同时取 Exif 段和帧头里的像素尺寸。`reader` 位于文件开头。
///
/// Exif 的判断与 [`exif_segment`] 相同（第一个 Exif 段算数，所以走到扫描数据才停）。
/// 尺寸的判断与 `dimensions::scan` 相同：第一个帧头段装不下精度、高、宽，或者高宽
/// 为 0（尺寸由后面的 DNL 段给出）时当作没有帧头，交给完整解码。
///
/// 文件在读到一半就没了时返回 `UnexpectedEof`，其它 I/O 错误原样返回。
pub(crate) fn read_header<R: BufRead>(reader: &mut R) -> io::Result<HeaderWalk> {
    walk(reader, HEADER_LIMIT)
}

fn walk<R: BufRead>(reader: &mut R, limit: u64) -> io::Result<HeaderWalk> {
    let mut signature = [0u8; 2];
    reader.read_exact(&mut signature)?;
    if signature != SOI {
        return Ok(HeaderWalk::NoFrame(None));
    }
    let (mut exif, mut frame, mut frame_seen) = (None, None, false);
    let mut walked = signature.len() as u64;
    loop {
        match next_segment(reader, &mut walked, limit)? {
            Step::Standalone => continue,
            Step::End => break,
            Step::TooLarge => return Ok(HeaderWalk::Unfinished),
            Step::Segment(marker, body) => {
                if marker == APP1 && exif.is_none() && body.starts_with(EXIF_ID) {
                    exif = Some(body[EXIF_ID.len()..].to_vec());
                } else if super::dimensions::SOF_MARKERS.contains(&marker) && !frame_seen {
                    frame_seen = true;
                    frame = frame_size(&body);
                }
            }
        }
    }
    Ok(match frame {
        Some(dims) => HeaderWalk::Frame(exif, dims),
        None => HeaderWalk::NoFrame(exif),
    })
}

/// 帧头段的段体里的宽高；段体装不下，或者高宽为 0 时为 `None`。
fn frame_size(body: &[u8]) -> Option<(u32, u32)> {
    // 段长（含它自己的 2 字节）不到 8：装不下精度、高、宽。
    if body.len() + 2 < 8 {
        return None;
    }
    let height = u32::from(u16::from_be_bytes([body[1], body[2]]));
    let width = u32::from(u16::from_be_bytes([body[3], body[4]]));
    (width > 0 && height > 0).then_some((width, height))
}

/// 文件头里走过一步之后遇到的东西。
enum Step {
    /// 不带长度的独立标记：TEM、RSTn。
    Standalone,
    /// 文件头到此为止：又一个 SOI、EOI，或者扫描数据开始了；段长连自己的长度字段
    /// 都装不下时也是它。
    End,
    /// 文件头超过上限，没有走完。
    TooLarge,
    /// 一个带长度的段：标记与段体（不含标记与长度字段）。
    Segment(u8, Vec<u8>),
}

/// 走到文件头的下一段。`walked` 是到目前为止走过的字节数。
fn next_segment<R: BufRead>(reader: &mut R, walked: &mut u64, limit: u64) -> io::Result<Step> {
    *walked += skip_to_prefix(reader)?;
    let marker = loop {
        let byte = read_byte(reader)?;
        *walked += 1;
        // 标记前面允许任意多个填充字节 0xFF。
        if byte != 0xFF {
            break byte;
        }
    };
    match marker {
        // TEM、RSTn：不带长度的独立标记。
        0x01 | 0xD0..=0xD7 => return Ok(Step::Standalone),
        // 又一个 SOI、EOI，或者扫描数据开始了：文件头到此为止。
        0xD8..=0xDA => return Ok(Step::End),
        _ => {}
    }

    // 长度含自身的两个字节。
    let length = u16::from_be_bytes([read_byte(reader)?, read_byte(reader)?]);
    *walked += 2;
    let Some(body) = length.checked_sub(2) else {
        return Ok(Step::End);
    };
    let body = u64::from(body);
    if *walked + body > limit {
        return Ok(Step::TooLarge);
    }
    let mut segment = vec![0u8; body as usize];
    reader.read_exact(&mut segment)?;
    *walked += body;
    Ok(Step::Segment(marker, segment))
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

    const EXIF_TIFF: &[u8] = b"II*\0\x08\0\0\0";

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
    fn the_exif_and_the_frame_come_from_the_same_walk() {
        // 4 MB 的图像数据：走一遍文件头不该碰它。
        let scan = 4 * 1024 * 1024;
        let bytes = jpeg_with(
            &[
                segment(0xE2, &[0u8; 40_000]),
                segment(0xE1, &exif_segment_body()),
                segment(0xDB, &[0]),
                sof(0xC2, 4032, 3024),
            ],
            scan,
        );
        let mut reader = Counted {
            bytes: &bytes,
            at: 0,
        };

        let walk = read_header(&mut reader).unwrap();

        assert_eq!(
            walk,
            HeaderWalk::Frame(Some(EXIF_TIFF.to_vec()), (4032, 3024))
        );
        assert!(reader.read_up_to() <= scan_starts_at(&bytes, scan) + 2);
    }

    #[test]
    fn a_jpeg_without_exif_still_has_a_frame() {
        let bytes = jpeg_with(&[sof(0xC0, 640, 480)], 16);
        let mut reader = bytes.as_slice();

        assert_eq!(
            read_header(&mut reader).unwrap(),
            HeaderWalk::Frame(None, (640, 480))
        );
    }

    #[test]
    fn an_exif_segment_after_the_frame_is_not_missed() {
        // exif_segment 在这种文件上找得到，走一遍的结果要一样。
        let bytes = jpeg_with(
            &[sof(0xC0, 640, 480), segment(0xE1, &exif_segment_body())],
            16,
        );
        let mut reader = bytes.as_slice();

        assert_eq!(
            read_header(&mut reader).unwrap(),
            HeaderWalk::Frame(Some(EXIF_TIFF.to_vec()), (640, 480))
        );
    }

    #[test]
    fn a_frame_that_cannot_hold_the_dimensions_is_left_to_the_full_decoder() {
        // 段长不到 8；高为 0（尺寸由 DNL 段给出）；扫描数据先到。XMP 不算 Exif。
        let xmp = segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>");
        for extra in [
            segment(0xC0, &[8, 0]),
            sof(0xC0, 640, 0),
            sof(0xC0, 0, 480),
            segment(0xDA, &[0]),
        ] {
            let bytes = jpeg_with(&[xmp.clone(), extra.clone()], 16);
            let mut reader = bytes.as_slice();
            assert_eq!(
                read_header(&mut reader).unwrap(),
                HeaderWalk::NoFrame(None),
                "{extra:?}"
            );
        }
    }

    #[test]
    fn a_header_that_cannot_be_walked_gives_no_answer() {
        // 比上限长；不是 JPEG；读了一半文件就没了。
        let padding = segment(0xE2, &[0u8; 60_000]);
        let bytes = jpeg_with(&[padding.clone(), padding], 0);
        let mut reader = bytes.as_slice();
        assert_eq!(walk(&mut reader, 100_000).unwrap(), HeaderWalk::Unfinished);

        let mut reader = b"\x89PNG\r\n\x1a\n".as_slice();
        assert_eq!(read_header(&mut reader).unwrap(), HeaderWalk::NoFrame(None));

        let bytes = jpeg_with(&[sof(0xC0, 640, 480)], 16);
        let mut reader = &bytes[..30];
        assert_eq!(
            read_header(&mut reader).err().map(|e| e.kind()),
            Some(io::ErrorKind::UnexpectedEof)
        );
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
