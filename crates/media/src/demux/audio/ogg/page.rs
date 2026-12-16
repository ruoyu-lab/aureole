//! Ogg 页（RFC 3533）。页借用读取窗口，校验后才能拿分段表和数据。

use super::{Cursor, MediaError, Window};

const FIXED: usize = 27;
pub(super) const MAX_PAGE: usize = FIXED + 255 + 255 * 255;

const TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut value = (i as u32) << 24;
        let mut j = 0;
        while j < 8 {
            value = (value << 1) ^ if value & 0x8000_0000 != 0 { 0x04c1_1db7 } else { 0 };
            j += 1;
        }
        table[i] = value;
        i += 1;
    }
    table
};

pub(super) fn crc(page: &[u8]) -> u32 {
    let bytes = page[..22].iter().copied().chain([0; 4]).chain(page[26..].iter().copied());
    bytes.fold(0u32, |v, b| (v << 8) ^ TABLE[usize::from((v >> 24) as u8 ^ b)])
}

pub(super) struct Page<'a> {
    pub serial: u32,
    pub sequence: u32,
    pub granule: i64,
    pub first: bool,
    pub last: bool,
    pub continued: bool,
    pub laces: &'a [u8],
    pub body: &'a [u8],
    pub next: u64,
}

pub(super) fn read(input: &mut Window, at: u64) -> Result<Page<'_>, MediaError> {
    let left = input.len().saturating_sub(at);
    if left < FIXED as u64 {
        return Err(MediaError::invalid("Ogg 页头不完整"));
    }
    let head = input.at(at, FIXED)?;
    if !head.starts_with(b"OggS\0") || head[5] & !7 != 0 {
        return Err(MediaError::invalid("Ogg 页标记不对"));
    }
    let header = FIXED + usize::from(head[26]);
    let segments = &input.at(at, header)?[FIXED..header];
    let len = header + segments.iter().map(|&b| usize::from(b)).sum::<usize>();
    if len as u64 > left {
        return Err(MediaError::invalid("Ogg 页数据不完整"));
    }
    let bytes = &input.at(at, len)?[..len];
    let word = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    if crc(bytes) != word(22) {
        return Err(MediaError::invalid(format!("偏移 {at} 处的 Ogg 页校验失败")));
    }
    Ok(Page {
        serial: word(14),
        sequence: word(18),
        granule: i64::from_le_bytes(bytes[6..14].try_into().unwrap()),
        first: bytes[5] & 2 != 0,
        last: bytes[5] & 4 != 0,
        continued: bytes[5] & 1 != 0,
        laces: &bytes[FIXED..header],
        body: &bytes[header..],
        next: at + len as u64,
    })
}

impl Page<'_> {
    /// 页尾落在完整包边界时，下一页可以独立解码。末页的 granule 可能包含裁剪，不能作起点。
    pub(super) fn boundary(&self, origin: i64) -> Option<Cursor> {
        let sample = self.granule.saturating_sub(origin);
        if self.last || self.laces.last() == Some(&255) || sample < 0 {
            return None;
        }
        Some(Cursor { offset: self.next, sequence: self.sequence.wrapping_add(1), sample })
    }
}

/// 二分定位时从页中间开始读，至多跨过一页。包内同样可能有 OggS，候选页必须通过 CRC。
pub(super) fn find(input: &mut Window, start: u64, serial: u32, origin: i64) -> Result<Option<Cursor>, MediaError> {
    let len = input.len().saturating_sub(start).min((MAX_PAGE + 4) as u64) as usize;
    if len < 4 {
        return Ok(None);
    }
    let mut i = 0;
    while i + 4 <= len {
        let search = &input.at(start, len)?[i..len];
        let Some(delta) = search.windows(4).position(|s| s == b"OggS") else { break };
        i += delta;
        let at = start + i as u64;
        match read(input, at) {
            Ok(page) if page.serial == serial => return Ok(page.boundary(origin)),
            Err(error @ MediaError::Io(_)) => return Err(error),
            _ => {}
        }
        i += 1;
    }
    Ok(None)
}

pub(super) fn last_granule(input: &mut Window, serial: u32) -> Result<i64, MediaError> {
    let end = input.len();
    let at = end.saturating_sub(MAX_PAGE as u64);
    let len = (end - at) as usize;
    let mut until = len;
    while until >= FIXED {
        let bytes = &input.at(at, len)?[..until];
        let Some(i) = bytes.windows(4).rposition(|b| b == b"OggS") else { break };
        if let Ok(page) = read(input, at + i as u64) && page.last && page.next == end {
            if page.serial != serial {
                return Err(MediaError::invalid("不支持串接的 Ogg 音频流"));
            }
            return Ok(page.granule);
        }
        until = i;
    }
    Err(MediaError::invalid("找不到完整的 Ogg 结束页"))
}
