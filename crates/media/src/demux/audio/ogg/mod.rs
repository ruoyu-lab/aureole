//! Ogg Opus 单逻辑流（RFC 7845）。用第一页和末页定时间轴，跳转按页的 granule 二分。
//! 音频包跨页时才拼接，OpusTags 只检查包边界，封面和注释不进解码队列。

mod page;

use std::collections::VecDeque;

use super::{AudioFile, Stream, Window, packet};
use crate::{AudioTrackInfo, Codec, FourCc, MediaError, MediaTime, Packet};

const RATE: u32 = 48000;
const PREROLL: i64 = 3840;
const MAX_PACKET: usize = 1024 * 1024;

/// 包里的所有帧用同一档时长。TOC 的低两位定帧数，最高五位定每帧样本数（RFC 6716）。
fn samples(data: &[u8]) -> Result<u32, MediaError> {
    let toc = data.first().copied().ok_or_else(|| MediaError::invalid("空的 Opus 包"))?;
    let config = toc >> 3;
    let per_frame = match config {
        0..=11 => [480, 960, 1920, 2880][usize::from(config & 3)],
        12..=15 => 480 << (config & 1),
        _ => 120 << (config & 3),
    };
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u32::from(data.get(1).copied().unwrap_or(0) & 63),
    };
    let total = count * per_frame;
    if total == 0 || total > 5760 {
        return Err(MediaError::invalid("Opus 包时长不合法"));
    }
    Ok(total)
}

#[derive(Clone, Copy)]
struct Cursor {
    offset: u64,
    sequence: u32,
    /// 此处要解出的第一个样本，从解码起点开始数，含预跳过的样本
    sample: i64,
}

pub(super) struct Opus {
    input: Window,
    serial: u32,
    start: Cursor,
    cursor: Cursor,
    skip: i64,
    /// 第一页可能从非零 granule 开始（截取出来的流）
    origin: Option<i64>,
    partial: Vec<u8>,
    ready: VecDeque<Packet>,
}

pub(super) fn open(mut input: Window) -> Result<AudioFile<Opus>, MediaError> {
    let head = page::read(&mut input, 0)?;
    if !head.first || head.continued || head.last || head.granule != 0 || head.laces.iter().filter(|&&n| n < 255).count() != 1 || head.laces.last() == Some(&255) {
        return Err(MediaError::invalid("Ogg 起始页不合法"));
    }
    if head.body.starts_with(b"\x01vorbis") {
        return Err(MediaError::unsupported(Codec::Other(FourCc(*b"VORB")), "Ogg 目前只读取 Opus 音轨"));
    }
    if !head.body.starts_with(b"OpusHead") {
        return Err(MediaError::UnknownFormat);
    }
    if head.body.len() < 19 || head.body[8] >> 4 != 0 {
        return Err(MediaError::invalid("OpusHead 不完整或版本不支持"));
    }
    let channels = head.body[9];
    let family = head.body[18];
    if channels == 0 || (family == 0 && channels > 2) || (family != 0 && head.body.len() < 21 + usize::from(channels)) {
        return Err(MediaError::invalid("Opus 声道映射不合法"));
    }
    let skip = i64::from(u16::from_le_bytes([head.body[10], head.body[11]]));
    let track = AudioTrackInfo::new(Codec::Opus, head.body.into(), RATE, u16::from(channels));
    let serial = head.serial;
    let mut start = Cursor { offset: head.next, sequence: head.sequence.wrapping_add(1), sample: 0 };
    let mut continued = false;
    loop {
        let tags = page::read(&mut input, start.offset)?;
        if tags.serial != serial || tags.sequence != start.sequence || tags.first || tags.last || tags.continued != continued
            || !continued && !tags.body.starts_with(b"OpusTags")
        {
            return Err(MediaError::invalid("OpusTags 页不合法"));
        }
        start.offset = tags.next;
        start.sequence = start.sequence.wrapping_add(1);
        if let Some(i) = tags.laces.iter().position(|&n| n < 255) {
            if i + 1 != tags.laces.len() {
                return Err(MediaError::invalid("OpusTags 必须在页末结束"));
            }
            break;
        }
        continued = true;
    }
    let last = page::last_granule(&mut input, serial)?;
    let mut stream = Opus { input, serial, start, cursor: start, skip, origin: None, partial: Vec::new(), ready: VecDeque::new() };
    while stream.ready.is_empty() {
        stream.read_page()?;
    }
    let duration = last.saturating_sub(stream.origin.unwrap_or(0)).saturating_sub(skip);
    if duration <= 0 {
        return Err(MediaError::invalid("Opus 时长不合法"));
    }
    let duration = MediaTime::from_rational(duration, RATE);
    Ok(AudioFile::new(stream, track, Some(duration)))
}

impl Opus {
    fn read_page(&mut self) -> Result<(), MediaError> {
        let end = self.input.len();
        let page = page::read(&mut self.input, self.cursor.offset)?;
        if page.first || page.serial != self.serial || page.sequence != self.cursor.sequence || page.last != (page.next == end)
            || page.continued == self.partial.is_empty()
        {
            return Err(MediaError::invalid("Ogg 页序号或续包标志不对"));
        }
        let mut at = 0;
        let before = self.cursor.sample;
        for &lace in page.laces {
            let next = at + usize::from(lace);
            let fragment = &page.body[at..next];
            at = next;
            let data = if self.partial.is_empty() && lace < 255 {
                fragment
            } else {
                if self.partial.len() + fragment.len() > MAX_PACKET {
                    return Err(MediaError::invalid("Opus 包太大"));
                }
                self.partial.extend_from_slice(fragment);
                if lace == 255 {
                    continue;
                }
                &self.partial
            };
            let frames = samples(data)?;
            self.ready.push_back(packet(data, self.cursor.sample - self.skip, frames, RATE));
            self.cursor.sample = self.cursor.sample.checked_add(i64::from(frames)).ok_or_else(|| MediaError::invalid("Opus 样本位置溢出"))?;
            self.partial.clear();
        }
        if page.last && !self.partial.is_empty() {
            return Err(MediaError::invalid("最后一个 Opus 包不完整"));
        }
        if self.cursor.sample > before {
            let origin = *self.origin.get_or_insert_with(|| page.granule.saturating_sub(self.cursor.sample).max(0));
            let granule = page.granule.saturating_sub(origin);
            // 最后一页可以裁掉编码器的尾部填充；其余页必须给出完整样本的位置。
            if granule > self.cursor.sample || granule < before || (!page.last && granule != self.cursor.sample) {
                return Err(MediaError::invalid("Ogg 页位置和 Opus 样本数不符"));
            }
        }
        self.cursor.offset = page.next;
        self.cursor.sequence = page.sequence.wrapping_add(1);
        Ok(())
    }

    /// 找到不晚于目标的完整包边界，整页预读。跨页包前宁可多读一页，也不能从半个包开始。
    fn locate(&mut self, goal: i64) -> Result<Cursor, MediaError> {
        let mut best = self.start;
        let mut hi = self.input.len();
        let origin = self.origin.unwrap_or(0);
        while best.offset < hi && best.sample < goal {
            // 进入同一读取窗口后顺着页边界找，避免在同一页内反复二分、读盘和校验。
            let near = hi - best.offset <= Window::SIZE as u64;
            let mid = best.offset + (hi - best.offset) / 2;
            let next = if near {
                let page = page::read(&mut self.input, best.offset)?;
                if page.serial != self.serial || page.sequence != best.sequence || page.continued || page.first {
                    return Err(MediaError::invalid("Ogg 跳转位置的页序号或续包标志不对"));
                }
                page.boundary(origin)
            } else {
                page::find(&mut self.input, mid, self.serial, origin)?
            };
            if let Some(cursor) = next.filter(|c| (best.sample..=goal).contains(&c.sample)) {
                best = cursor;
            } else if near {
                break;
            } else {
                hi = mid;
            }
        }
        Ok(best)
    }
}

impl Stream for Opus {
    fn next(&mut self) -> Result<Option<Packet>, MediaError> {
        while self.ready.is_empty() && self.cursor.offset < self.input.len() {
            self.read_page()?;
        }
        Ok(self.ready.pop_front())
    }

    fn seek(&mut self, time: MediaTime) -> Result<(), MediaError> {
        let goal = time.to_rational(RATE).saturating_sub(PREROLL).saturating_add(self.skip);
        self.cursor = self.locate(goal)?;
        self.partial.clear();
        self.ready.clear();
        Ok(())
    }
}
