// src-tauri/src/scanner/source.rs
//
// 读一个源文件：只打开一次，文件头只读一遍。
//
// 导入与 watcher 同步要读三样东西：EXIF、像素尺寸、哈希。以前它们各开各的句柄，
// 再加上读前、读后各一次“是否有人开着它写”的独占探测，一个文件要打开五次；
// 读 EXIF 与读尺寸各建一个缓冲，同一段文件头要从磁盘读上两三遍。
//
// 现在整个读取只握着一个句柄，而且这个句柄同时回答“有没有人在写”：
//
//   - Windows 上以“允许别人读、不允许别人写”的共享方式打开。已经有人开着它写时
//     这次打开会被拒绝（共享冲突），取代读之前的探测；它和真正的读取是同一次
//     打开，中间没有空隙。句柄开着期间别的进程也打不开它写，读的过程中内容
//     不会变，读之后不必再探测。
//   - 允许删除共享：别的进程照常可以删除它，或者用“写临时文件再改名”的方式
//     替换它，编辑器的保存不会被我们挡住。读完之后按路径再采样一次，和句柄
//     上的采样对不上就说明它被替换或删除了，这一轮不采用读到的内容。
//   - 其它平台没有共享模式，就是普通的只读打开，读前读后的 stat 比对照旧。
//
// 文件头只从磁盘读一遍：EXIF 与像素尺寸共用 [`READ_BUFFER`] 这一段缓冲，JPEG 走一遍
// 文件头两样都取到（`metadata::exif::extract_head_from`）。每个文件读多少是有数的：
// 文件头最多一个缓冲，然后哈希把整个文件读一遍。
//
// 原图只读：这里永远以只读方式打开，不写、不移动、不删除用户的文件。

use std::fs::File;
use std::io::{BufReader, Seek, SeekFrom};
use std::path::Path;

use super::settle::Stamp;
use crate::error::Result;
use crate::metadata::exif::ExifData;
use crate::metadata::{exif as exif_meta, hasher};

/// 读文件头时一次读多少。相机 JPEG 的 EXIF 段和帧头几乎总在这一段里；比它长的段
/// 按实际长度读。它也是每个文件多读的上限：哈希随后要把整个文件读一遍，文件头
/// 这部分会读两次，缓冲越大浪费得越多（网络盘上是实打实的流量）。
const READ_BUFFER: usize = 32 * 1024;

/// 打开一个源文件失败的原因。
#[derive(Debug)]
pub enum OpenError {
    /// 有人开着它写（或者以别的不兼容的方式开着）：这次不读，稍后再试。
    Unstable,
    /// 打不开：权限、I/O 错误……
    Failed(std::io::Error),
}

impl From<OpenError> for crate::error::AppError {
    fn from(error: OpenError) -> Self {
        match error {
            OpenError::Unstable => Self::Other("file is open for writing".into()),
            OpenError::Failed(e) => Self::Io(e),
        }
    }
}

/// 一个打开了的源文件，连同打开那一刻的采样。
#[derive(Debug)]
pub struct Source {
    file: File,
    /// 文件的扩展名（小写）：快路径读不出尺寸时按它选解码器。
    extension: Option<String>,
    /// 从句柄取的采样：大小与 mtime 来自文件对象，读到的内容就对应它。
    pub stamp: Stamp,
}

impl Source {
    /// 以只读方式打开，见模块说明。
    pub fn open(path: &Path) -> std::result::Result<Self, OpenError> {
        let file = open_readonly(path).map_err(|e| {
            if refused_because_someone_writes(&e) {
                OpenError::Unstable
            } else {
                OpenError::Failed(e)
            }
        })?;
        let stamp = Stamp::of_file(&file).map_err(OpenError::Failed)?;
        Ok(Self {
            file,
            extension: path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_lowercase),
            stamp,
        })
    }

    /// EXIF 与像素尺寸。
    ///
    /// EXIF 解析不出来不算失败：那种文件照常入库，只是元数据为空。真正读不了
    /// （权限、I/O 错误）才返回错误。
    pub fn exif(&mut self) -> Result<ExifData> {
        let mut reader = Self::reader(&mut self.file)?;
        exif_meta::extract_head_from(&mut reader, self.extension.as_deref())
    }

    /// 从头读一遍，算 xxHash64。
    pub fn hash(&mut self) -> Result<String> {
        self.file.seek(SeekFrom::Start(0))?;
        hasher::hash_reader(&mut self.file)
    }

    /// EXIF、像素尺寸、哈希：都从这个句柄读。
    pub fn inspect(&mut self) -> Result<(ExifData, String)> {
        let data = self.exif()?;
        let hash = self.hash()?;
        Ok((data, hash))
    }

    /// 位于文件开头的带缓冲读取器。用完之前不要再从 `file` 读或定位。
    fn reader(file: &mut File) -> Result<BufReader<&'_ File>> {
        file.seek(SeekFrom::Start(0))?;
        Ok(BufReader::with_capacity(READ_BUFFER, file))
    }
}

/// Windows 上：共享冲突与锁冲突都说明别的进程正以不兼容的方式开着它。
#[cfg(windows)]
fn refused_because_someone_writes(error: &std::io::Error) -> bool {
    // ERROR_SHARING_VIOLATION = 32，ERROR_LOCK_VIOLATION = 33。
    matches!(error.raw_os_error(), Some(32 | 33))
}

/// 其它平台的错误码 32 是 EPIPE，与“有人在写”无关；那里也没有共享模式。
#[cfg(not(windows))]
fn refused_because_someone_writes(error: &std::io::Error) -> bool {
    let _ = error;
    false
}

fn open_readonly(path: &Path) -> std::io::Result<File> {
    #[cfg(windows)]
    {
        use std::fs::OpenOptions;
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_SHARE_DELETE: u32 = 0x4;
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .open(path)
    }
    #[cfg(not(windows))]
    {
        File::open(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::dimensions;
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;

    /// 一张真实的 JPEG（image crate 编码），带指定的扩展名。
    fn jpeg(dir: &Path, name: &str) -> PathBuf {
        let image = image::DynamicImage::new_rgb8(48, 32);
        let mut encoded = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut encoded, image::ImageFormat::Jpeg)
            .unwrap();
        let path = dir.join(name);
        std::fs::write(&path, encoded.get_ref()).unwrap();
        path
    }

    #[test]
    fn reads_the_same_as_the_path_based_helpers() {
        let dir = tempfile::tempdir().unwrap();
        let path = jpeg(dir.path(), "photo.JPG");

        let mut source = Source::open(&path).unwrap();
        let stamp = source.stamp;
        let (data, hash) = source.inspect().unwrap();

        assert_eq!(hash, hasher::hash_file(&path).unwrap());
        assert_eq!((data.width, data.height), (Some(48), Some(32)));
        assert_eq!(stamp, Stamp::of(&path).unwrap());
        // 同一个句柄可以反复从头读。
        assert_eq!(source.hash().unwrap(), hash);
        assert_eq!(source.exif().unwrap().width, Some(48));
    }

    #[test]
    fn other_formats_use_the_extension_to_pick_a_decoder() {
        let dir = tempfile::tempdir().unwrap();
        let image = image::DynamicImage::new_rgb8(20, 10);
        let mut encoded = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let path = dir.path().join("a.PNG");
        std::fs::write(&path, encoded.get_ref()).unwrap();

        let data = Source::open(&path).unwrap().exif().unwrap();
        assert_eq!((data.width, data.height), (Some(20), Some(10)));
        assert_eq!(
            dimensions::read(&path),
            Some((20, 10)),
            "the path based helper agrees"
        );
    }

    /// 一张没有 EXIF 的 JPEG，文件比缓冲大得多（噪声压缩不动）。
    fn big_jpeg(dir: &Path, name: &str) -> PathBuf {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut pixels = Vec::with_capacity(640 * 480 * 3);
        for _ in 0..640 * 480 * 3 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            pixels.push(state as u8);
        }
        let image =
            image::DynamicImage::ImageRgb8(image::RgbImage::from_raw(640, 480, pixels).unwrap());
        let mut encoded = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut encoded, image::ImageFormat::Jpeg)
            .unwrap();
        let path = dir.join(name);
        std::fs::write(&path, encoded.get_ref()).unwrap();
        path
    }

    /// 记下一共向底层读了多少字节。
    struct Tally<R> {
        inner: R,
        read: usize,
    }

    impl<R: std::io::Read> std::io::Read for Tally<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.read += n;
            Ok(n)
        }
    }

    impl<R: Seek> Seek for Tally<R> {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    #[test]
    fn the_head_is_read_from_the_file_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = big_jpeg(dir.path(), "a.jpg");
        let mut reader = BufReader::with_capacity(
            READ_BUFFER,
            Tally {
                inner: File::open(&path).unwrap(),
                read: 0,
            },
        );
        assert!(reader.get_ref().inner.metadata().unwrap().len() > 4 * READ_BUFFER as u64);

        let data = exif_meta::extract_head_from(&mut reader, Some("jpg")).unwrap();

        assert_eq!((data.width, data.height), (Some(640), Some(480)));
        assert!(
            reader.get_ref().read <= READ_BUFFER,
            "read {} bytes from the file; one buffer is {READ_BUFFER}",
            reader.get_ref().read
        );
    }

    #[test]
    fn a_missing_file_is_a_failure_not_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = Source::open(&dir.path().join("gone.jpg"));
        assert!(
            matches!(outcome, Err(OpenError::Failed(ref e)) if e.kind() == std::io::ErrorKind::NotFound),
            "{outcome:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_file_someone_is_writing_is_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let path = jpeg(dir.path(), "a.jpg");
        let mut writer = File::create(&path).unwrap();
        writer.write_all(b"half").unwrap();
        writer.flush().unwrap();

        assert!(
            matches!(Source::open(&path), Err(OpenError::Unstable)),
            "the file is open for writing"
        );

        drop(writer);
        assert!(
            Source::open(&path).is_ok(),
            "once the writer is gone it opens"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_file_with_an_old_timestamp_someone_still_writes_is_not_opened() {
        // 同步工具、相机导入工具会在写的时候就把 mtime 设成很久以前：时间戳说明
        // 不了什么，要看有没有人开着它写。
        let dir = tempfile::tempdir().unwrap();
        let path = jpeg(dir.path(), "a.jpg");
        let writer = File::options().write(true).open(&path).unwrap();
        writer
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
            .unwrap();

        assert!(matches!(Source::open(&path), Err(OpenError::Unstable)));

        drop(writer);
        assert!(Source::open(&path).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn readers_elsewhere_do_not_block_the_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = jpeg(dir.path(), "a.jpg");
        let _reader = File::open(&path).unwrap();
        assert!(Source::open(&path).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn writers_are_refused_while_the_source_is_open_but_replacement_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = jpeg(dir.path(), "a.jpg");
        let source = Source::open(&path).unwrap();

        // 读的过程中有人想改它：打不开。等我们读完再说。
        let refused = fs::OpenOptions::new().write(true).open(&path);
        assert_eq!(refused.err().and_then(|e| e.raw_os_error()), Some(32));

        // 编辑器保存的方式（写临时文件再改名覆盖）不受影响。
        let replacement = dir.path().join("a.jpg.tmp");
        fs::write(&replacement, b"new content").unwrap();
        fs::rename(&replacement, &path).unwrap();

        // 路径已经指向另一个文件：和句柄上的采样对不上，这一轮读到的内容不采用。
        assert_ne!(Stamp::of(&path).unwrap(), source.stamp);
        drop(source);

        // 手柄关掉之后又能写了。
        fs::write(&path, b"edited").unwrap();
    }
}
