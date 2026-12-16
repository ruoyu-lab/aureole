//! 文件、内存和渐进下载共用按字节位置读取的接口。分段网络输入按清单调度。

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::source::MediaSource;

/// 已知长度、能按字节位置读取的媒体文件，用 [`MediaInput::reader`] 打开。
///
/// 适用于资源包中的一个区间、分块缓存等。整个播放期间长度与内容应保持不变。
/// [`crate::Player::open`] 在后台线程读，[`crate::probe`] 在调用线程同步读。
/// 如果应用直接提供解码后的样本和画面，请实现 [`MediaSource`]。
pub trait ByteSource: Send + Sync {
    /// 远程文件可按需建立索引，避免为获得时长而在打开时扫描全部内容。
    fn is_remote(&self) -> bool { false }

    /// 文件总字节数
    fn len(&self) -> u64;

    /// 文件是否为空
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 从 `offset` 开始读满 `buf`；不够时报错
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
}

impl dyn ByteSource + '_ {
    /// 从 `offset` 开始读 `len` 个字节
    pub(crate) fn read_vec(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let available = self.len().checked_sub(offset).ok_or(io::ErrorKind::UnexpectedEof)?;
        if len as u64 > available {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut buf = vec![0; len];
        self.read_exact_at(offset, &mut buf)?;
        Ok(buf)
    }
}

/// 文件：用按位置读的系统调用，不改文件的读写位置
pub(crate) struct FileSource {
    file: File,
    len: u64,
}

impl FileSource {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(Self { file, len })
    }
}

impl ByteSource for FileSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::read_exact_at(&self.file, buf, offset)
        }
        #[cfg(windows)]
        {
            let mut done = 0;
            while done < buf.len() {
                let n = std::os::windows::fs::FileExt::seek_read(&self.file, &mut buf[done..], offset + done as u64)?;
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                done += n;
            }
            Ok(())
        }
    }
}

/// 内存里的字节
pub(crate) struct BytesSource<T>(pub(crate) T);

impl<T: AsRef<[u8]> + Send + Sync> ByteSource for BytesSource<T> {
    fn len(&self) -> u64 {
        self.0.as_ref().len() as u64
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let start = usize::try_from(offset).map_err(|_| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        let end = start.checked_add(buf.len()).ok_or(io::ErrorKind::UnexpectedEof)?;
        let src = self.0.as_ref().get(start..end).ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

/// 播放输入，包括文件、内存、可选的网络输入和应用自己的媒体源（[`MediaSource`]）
#[derive(Clone)]
pub enum MediaInput {
    /// 可取消的网络输入。传入 [`crate::NetworkInput`] 可设置请求头、缓存与传输。
    #[cfg(feature = "network")]
    Network(Box<crate::NetworkInput>),
    /// 文件路径
    File(PathBuf),
    /// 按位置读取的文件。传入 Vec、共享字节或静态字节切片时复用原存储。
    Reader(Arc<dyn ByteSource>),
    /// 应用自己交出画面和声音（自带解码、网络流、程序生成的画面）
    Source(Arc<dyn Fn() -> Result<Box<dyn MediaSource>, crate::MediaError> + Send + Sync>),
}

impl MediaInput {
    /// 按需读取 HTTP/HTTPS 文件、HLS 或 DASH，构造时不联网。普通字符串始终按文件路径处理。
    #[cfg(feature = "network")]
    pub fn url(url: impl Into<String>) -> Self {
        crate::NetworkInput::new(url).into()
    }

    /// 只替换文件的读取方式。格式识别、解封装、跳转、解码均由框架完成。
    pub fn reader(reader: impl ByteSource + 'static) -> Self {
        Self::Reader(Arc::new(reader))
    }

    /// 在后台创建应用自己的媒体源。每次打开或预加载都应交出独立的读取位置，队列回退时可以重新打开。
    pub fn source<S: MediaSource>(open: impl Fn() -> Result<S, crate::MediaError> + Send + Sync + 'static) -> Self {
        Self::Source(Arc::new(move || Ok(Box::new(open()?))))
    }
}

impl std::fmt::Debug for MediaInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(feature = "network")]
            Self::Network(_) => f.write_str("Network(..)"),
            Self::File(p) => f.debug_tuple("File").field(p).finish(),
            Self::Reader(_) => f.write_str("Reader(..)"),
            Self::Source(_) => f.write_str("Source(..)"),
        }
    }
}

impl From<&str> for MediaInput {
    fn from(path: &str) -> Self {
        Self::File(path.into())
    }
}

impl From<String> for MediaInput {
    fn from(path: String) -> Self {
        Self::File(path.into())
    }
}

impl From<&Path> for MediaInput {
    fn from(path: &Path) -> Self {
        Self::File(path.to_owned())
    }
}

impl From<PathBuf> for MediaInput {
    fn from(path: PathBuf) -> Self {
        Self::File(path)
    }
}

impl From<Vec<u8>> for MediaInput {
    fn from(bytes: Vec<u8>) -> Self {
        Self::reader(BytesSource(bytes))
    }
}

impl From<Arc<[u8]>> for MediaInput {
    fn from(bytes: Arc<[u8]>) -> Self {
        Self::reader(BytesSource(bytes))
    }
}

impl From<&'static [u8]> for MediaInput {
    fn from(bytes: &'static [u8]) -> Self {
        Self::reader(BytesSource(bytes))
    }
}

impl<const N: usize> From<&'static [u8; N]> for MediaInput {
    fn from(bytes: &'static [u8; N]) -> Self {
        Self::from(bytes.as_slice())
    }
}
