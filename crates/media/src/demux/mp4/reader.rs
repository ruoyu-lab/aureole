//! 读盒子：按大端读整数、定点数，逐个列出子盒子。越界一律返回"文件不对"的错误，坏文件不会让程序崩

use crate::error::MediaError;
use crate::info::FourCc;

/// 在一段字节里往前读
pub(super) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub(super) fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    pub(super) fn rest(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    pub(super) fn bytes(&mut self, n: usize) -> Result<&'a [u8], MediaError> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.data.len()).ok_or_else(|| MediaError::invalid("盒子比声明的短"))?;
        let out = &self.data[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    pub(super) fn skip(&mut self, n: usize) -> Result<(), MediaError> {
        self.bytes(n).map(|_| ())
    }

    pub(super) fn u8(&mut self) -> Result<u8, MediaError> {
        Ok(self.bytes(1)?[0])
    }

    pub(super) fn u16(&mut self) -> Result<u16, MediaError> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    pub(super) fn u32(&mut self) -> Result<u32, MediaError> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    pub(super) fn i32(&mut self) -> Result<i32, MediaError> {
        Ok(i32::from_be_bytes(self.array()?))
    }

    pub(super) fn u64(&mut self) -> Result<u64, MediaError> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    pub(super) fn i64(&mut self) -> Result<i64, MediaError> {
        Ok(i64::from_be_bytes(self.array()?))
    }

    pub(super) fn f64(&mut self) -> Result<f64, MediaError> {
        Ok(f64::from_be_bytes(self.array()?))
    }

    pub(super) fn fourcc(&mut self) -> Result<FourCc, MediaError> {
        Ok(FourCc(self.array()?))
    }

    /// 全盒子的版本和标志（一个字节的版本，三个字节的标志）
    pub(super) fn full_box(&mut self) -> Result<(u8, u32), MediaError> {
        let v = self.u32()?;
        Ok(((v >> 24) as u8, v & 0x00ff_ffff))
    }

    /// 版本 1 时读 64 位，否则读 32 位
    pub(super) fn u32_or_u64(&mut self, version: u8) -> Result<u64, MediaError> {
        if version == 1 { self.u64() } else { self.u32().map(u64::from) }
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], MediaError> {
        let b = self.bytes(N)?;
        let mut out = [0; N];
        out.copy_from_slice(b);
        Ok(out)
    }
}

/// 一个盒子的头：类型、头有多长、整个盒子多长（`None` 是一直到末尾）
#[derive(Clone, Copy, Debug)]
pub(super) struct BoxHeader {
    pub(super) kind: FourCc,
    pub(super) header_len: u64,
    pub(super) size: Option<u64>,
}

impl BoxHeader {
    /// 从开头的字节读盒子头（至少给 8 个字节，64 位长度时 16 个）
    pub(super) fn parse(head: &[u8]) -> Result<Self, MediaError> {
        let mut r = Reader::new(head);
        let size = r.u32()?;
        let kind = r.fourcc()?;
        match size {
            0 => Ok(Self { kind, header_len: 8, size: None }),
            1 => {
                let large = r.u64()?;
                if large < 16 {
                    return Err(MediaError::invalid(format!("盒子 {kind} 的长度 {large} 太小")));
                }
                Ok(Self { kind, header_len: 16, size: Some(large) })
            }
            2..8 => Err(MediaError::invalid(format!("盒子 {kind} 的长度 {size} 太小"))),
            n => Ok(Self { kind, header_len: 8, size: Some(u64::from(n)) }),
        }
    }
}

/// 一段字节里的子盒子：`(类型, 内容)`，内容不含盒子头
pub(super) fn children(data: &[u8]) -> impl Iterator<Item = Result<(FourCc, &[u8]), MediaError>> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        if pos + 8 > data.len() {
            return None;
        }
        let head = &data[pos..data.len().min(pos + 16)];
        let header = match BoxHeader::parse(head) {
            Ok(h) => h,
            Err(e) => {
                pos = data.len();
                return Some(Err(e));
            }
        };
        let end = match header.size {
            None => data.len(),
            Some(size) => match usize::try_from(size).ok().and_then(|s| pos.checked_add(s)).filter(|&e| e <= data.len()) {
                Some(end) => end,
                None => {
                    pos = data.len();
                    return Some(Err(MediaError::invalid(format!("盒子 {} 超出了外面的盒子", header.kind))));
                }
            },
        };
        let body = &data[pos + header.header_len as usize..end];
        pos = end;
        Some(Ok((header.kind, body)))
    })
}

/// 子盒子里第一个类型是 `kind` 的内容
pub(super) fn find<'a>(data: &'a [u8], kind: &[u8; 4]) -> Result<Option<&'a [u8]>, MediaError> {
    for child in children(data) {
        let (k, body) = child?;
        if k.0 == *kind {
            return Ok(Some(body));
        }
    }
    Ok(None)
}
