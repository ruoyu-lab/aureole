//! DASH SegmentBase 按 sidx 声明的范围寻址。first_offset 从盒子末尾算起。

use std::ops::Range;
use std::time::Duration;
use super::reader::{BoxHeader, Reader};
use crate::{MediaError, MediaTime};

pub(crate) struct Reference {
    pub bytes: Range<u64>,
    pub start: Duration,
    pub duration: Duration,
}

pub(crate) fn references(mut bytes: &[u8], mut at: u64) -> Result<Vec<Reference>, MediaError> {
    let bad = || MediaError::invalid("sidx 索引长度、时间或引用无效");
    loop {
        let header = BoxHeader::parse(bytes)?;
        let len = header.size.unwrap_or(bytes.len() as u64);
        at = at.checked_add(len).ok_or_else(bad)?;
        let end = usize::try_from(len).map_err(|_| bad())?;
        if header.kind.0 != *b"sidx" {
            bytes = bytes.get(end..).ok_or_else(bad)?;
            continue;
        }
        let mut r = Reader::new(bytes.get(header.header_len as usize..end).ok_or_else(bad)?);
        let (version, _) = r.full_box()?;
        r.skip(4)?;
        let scale = r.u32()?;
        if version > 1 || scale == 0 { return Err(bad()); }
        let mut tick = r.u32_or_u64(version)?;
        at = at.checked_add(r.u32_or_u64(version)?).ok_or_else(bad)?;
        r.skip(2)?;
        let count = usize::from(r.u16()?);
        if count == 0 || count > r.remaining() / 12 { return Err(bad()); }
        let mut refs = Vec::with_capacity(count);
        for _ in 0..count {
            let size = r.u32()?;
            if size >> 31 != 0 { return Err(MediaError::invalid("不支持嵌套 sidx 索引")); }
            let d = u64::from(r.u32()?);
            r.skip(4)?;
            if size == 0 || d == 0 { return Err(bad()); }
            let end = at.checked_add(u64::from(size)).ok_or_else(bad)?;
            let time = |t: u64| MediaTime::from_rational(t.min(i64::MAX as u64) as i64, scale).to_duration();
            let start = time(tick);
            tick = tick.checked_add(d).ok_or_else(bad)?;
            refs.push(Reference { bytes: at..end, start, duration: time(tick).saturating_sub(start) });
            at = end;
        }
        return Ok(refs);
    }
}
