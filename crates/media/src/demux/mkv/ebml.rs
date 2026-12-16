//! EBML：Matroska 的底层写法。每个元素是"编号 + 长度 + 内容"，编号和长度都是变长整数（第一个字节里头一个 1 的位置说总共几个字节）。

use crate::error::MediaError;
use crate::io::ByteSource;

/// 长度未知（直播流的簇、段）
pub(crate) const UNKNOWN: u64 = u64::MAX;

/// 元素头：编号、内容长度（[`UNKNOWN`] 是未知）、头本身几个字节
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Header {
    pub(crate) id: u32,
    pub(crate) size: u64,
    pub(crate) len: u64,
}

/// 从 `b` 的开头读一个变长整数：值、几个字节。`keep_marker` 为真时保留开头的标记位（元素编号就是这样写的）
pub(crate) fn vint(b: &[u8], keep_marker: bool) -> Option<(u64, usize)> {
    let first = *b.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || b.len() < len {
        return None;
    }
    // 去掉标记位：长度 8 时第一个字节里没有值
    let mut v = u64::from(if keep_marker { first } else { first & 0xFFu8.checked_shr(len as u32).unwrap_or(0) });
    for &x in &b[1..len] {
        v = v << 8 | u64::from(x);
    }
    Some((v, len))
}

/// 从内存里读元素头
pub(crate) fn header(b: &[u8]) -> Option<Header> {
    let (id, id_len) = vint(b, true)?;
    if id_len > 4 {
        return None;
    }
    let (size, size_len) = vint(&b[id_len..], false)?;
    // 全是 1 的长度表示未知
    let all_ones = (1u64 << (7 * size_len)) - 1;
    let size = if size == all_ones { UNKNOWN } else { size };
    Some(Header { id: id as u32, size, len: (id_len + size_len) as u64 })
}

/// 从文件的 `offset` 读元素头
pub(crate) fn header_at(source: &dyn ByteSource, offset: u64, end: u64) -> Result<Option<Header>, MediaError> {
    if offset >= end {
        return Ok(None);
    }
    let buf = source.read_vec(offset, (end - offset).min(12) as usize)?;
    Ok(header(&buf))
}

/// 内存里一串元素：逐个交出（编号、内容）。坏了的地方停下
pub(crate) struct Children<'a> {
    data: &'a [u8],
}

pub(crate) fn children(data: &[u8]) -> Children<'_> {
    Children { data }
}

impl<'a> Iterator for Children<'a> {
    type Item = (u32, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let h = header(self.data)?;
        let start = h.len as usize;
        // 内存里的子元素长度一定已知；未知的当作到末尾
        let end = if h.size == UNKNOWN { self.data.len() } else { start.checked_add(h.size as usize)?.min(self.data.len()) };
        let body = self.data.get(start..end)?;
        self.data = &self.data[end..];
        Some((h.id, body))
    }
}

/// 无符号整数（大端，0 到 8 个字节）
pub(crate) fn uint(b: &[u8]) -> u64 {
    b.iter().take(8).fold(0, |acc, &x| acc << 8 | u64::from(x))
}

/// 浮点（4 或 8 个字节）
pub(crate) fn float(b: &[u8]) -> f64 {
    match b.len() {
        4 => f64::from(f32::from_be_bytes([b[0], b[1], b[2], b[3]])),
        8 => f64::from_be_bytes(b.try_into().unwrap_or_default()),
        _ => 0.0,
    }
}

/// 字符串（去掉末尾的零）
pub(crate) fn string(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim_end_matches('\0').to_string()
}
