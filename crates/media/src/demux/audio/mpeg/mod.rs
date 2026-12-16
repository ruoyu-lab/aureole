//! 独立 MP3、ADTS AAC 的帧流。两者都是固定样本数、可变字节数。
//! 有 Xing 帧数时直接得到时长，播放或跳转时延伸索引；没有时按窗口扫帧头，不分配每帧的表项。

mod header;

/// TS 内的帧沿用独立音频文件的头解析，只在首包分配解码配置。
#[cfg(feature = "network")]
pub(crate) fn parse_frame(bytes: &[u8], track: &mut Option<crate::AudioTrackInfo>) -> Option<(usize, usize, MediaTime)> {
    let h = header::parse(bytes)?;
    let info = track.get_or_insert_with(|| h.format.track());
    if info.sample_rate != h.format.rate || info.channels != h.format.channels { return None; }
    Some((h.bytes, h.skip, MediaTime::from_rational(i64::from(h.format.samples), h.format.rate)))
}

use super::{AudioFile, Stream, Window, packet};
use crate::{MediaError, MediaTime, Packet};
use header::{Format, Header};

/// 每 128 帧一个文件位置，44.1 kHz MP3 每小时约 9 KiB。跳转时从最近的索引点精确走到目标。
const STRIDE: u64 = 128;

pub(super) struct Mpeg {
    input: Window,
    format: Format,
    end: u64,
    offset: u64,
    frame: u64,
    index: Vec<u64>,
    /// 首个解码样本比时间零早多少个样本
    lead: i64,
}

/// 跳过 ID3v2 标签，含大封面也不把它读进内存。长度每字节只用低七位。
fn audio_start(input: &mut Window) -> Result<u64, MediaError> {
    let mut offset = 0;
    while input.len() - offset >= 10 {
        let b = input.at(offset, 10)?;
        if !b.starts_with(b"ID3") {
            break;
        }
        if !matches!(b[3], 2..=4) || b[6..10].iter().any(|b| *b >= 128) {
            return Err(MediaError::invalid("ID3 标签头不合法"));
        }
        let size = b[6..10].iter().fold(0u64, |n, b| n << 7 | u64::from(*b));
        let footer = b[3] == 4 && b[5] & 0x10 != 0;
        let skip = 10 + size + if footer { 10 } else { 0 };
        if skip > input.len() - offset {
            return Err(MediaError::invalid("ID3 标签不完整"));
        }
        offset += skip;
    }
    Ok(offset)
}

fn audio_end(input: &Window) -> Result<u64, MediaError> {
    let mut end = input.len();
    let mut tag = [0; 32];
    if end >= 128 {
        input.source.read_exact_at(end - 128, &mut tag[..3])?;
        if &tag[..3] == b"TAG" {
            end -= 128;
        }
    }
    if end >= 32 {
        input.source.read_exact_at(end - 32, &mut tag)?;
        if tag.starts_with(b"APETAGEX") {
            let size = u64::from(u32::from_le_bytes(tag[12..16].try_into().unwrap()));
            if (32..=end).contains(&size) {
                end -= size;
            }
        }
    }
    Ok(end)
}

fn header_at(input: &mut Window, at: u64, end: u64) -> Result<Option<Header>, MediaError> {
    let left = end.saturating_sub(at);
    if left < 7 {
        return Ok(None);
    }
    Ok(header::parse(input.at(at, 7)?).filter(|h| h.bytes as u64 <= left))
}

/// 开头和损坏之后用下一帧交叉验证同步字，最多在一个窗口内找回同步。
fn sync(input: &mut Window, start: u64, end: u64, expected: Option<Format>) -> Result<Option<(u64, Header)>, MediaError> {
    let limit = end.min(start.saturating_add(Window::SIZE as u64));
    let mut at = start;
    while at < limit {
        let bytes = input.at(at, 1)?;
        let Some(i) = bytes[..bytes.len().min((limit - at) as usize)].iter().position(|b| *b == 0xff) else {
            at += bytes.len() as u64;
            continue;
        };
        at += i as u64;
        if let Some(h) = header_at(input, at, end)? && expected.is_none_or(|f| f == h.format) {
            let next = at + h.bytes as u64;
            if next == end || header_at(input, next, end)?.is_some_and(|n| n.format == h.format) {
                return Ok(Some((at, h)));
            }
        }
        at += 1;
    }
    Ok(None)
}

pub(super) fn open(mut input: Window) -> Result<AudioFile<Mpeg>, MediaError> {
    let first = audio_start(&mut input)?;
    // 顺序服务器读文件尾要等整首下载完。远程标签推迟到遇到非帧数据时验证。
    let end = if input.source.is_remote() { input.len() } else { audio_end(&input)? };
    let (mut offset, header) = sync(&mut input, first, end, None)?.ok_or(MediaError::UnknownFormat)?;
    let format = header.format;
    let mut tag = header::Xing::default();
    if format.asc.is_none()
        && let Some(metadata) = header::xing(&input.at(offset, header.bytes)?[..header.bytes], format)
    {
        tag = metadata;
        offset += header.bytes as u64;
    }
    // LAME 写的是编码延迟，解码滤波器再延迟 529 个样本，从末尾填充里借。
    let lead = i64::from(tag.delay + tag.padding.min(529));
    let mut stream = Mpeg { input, format, end, offset, frame: 0, index: vec![offset], lead };
    let count = match tag.count {
        Some(n) if u64::from(n) <= (end - offset) / 24 => u64::from(n),
        _ if stream.input.source.is_remote() => return Ok(AudioFile::new(stream, format.track(), None)),
        _ => {
            while stream.advance()?.is_some() {}
            let count = stream.frame;
            stream.rewind(0);
            count
        }
    };
    let samples = count.saturating_mul(u64::from(format.samples)).saturating_sub(u64::from(tag.delay + tag.padding));
    if samples == 0 || samples > i64::MAX as u64 {
        return Err(MediaError::invalid("声音帧数不对"));
    }
    let duration = MediaTime::from_rational(samples as i64, format.rate);
    Ok(AudioFile::new(stream, format.track(), Some(duration)))
}

impl Mpeg {
    fn rewind(&mut self, index: usize) {
        self.frame = index as u64 * STRIDE;
        self.offset = self.index[index];
    }

    fn advance(&mut self) -> Result<Option<(u64, Header)>, MediaError> {
        if self.offset >= self.end {
            return Ok(None);
        }
        let (at, h) = match header_at(&mut self.input, self.offset, self.end)? {
            Some(h) if h.format == self.format => (self.offset, h),
            Some(_) => return Err(MediaError::invalid("声音帧中途更换了编码配置")),
            None => {
                if self.input.source.is_remote() && self.offset == audio_end(&self.input)? {
                    self.end = self.offset;
                    return Ok(None);
                }
                let Some(pair) = sync(&mut self.input, self.offset + 1, self.end, Some(self.format))? else {
                    return Err(MediaError::invalid(format!("偏移 {} 处的声音帧不完整", self.offset)));
                };
                pair
            }
        };
        if self.frame == self.index.len() as u64 * STRIDE {
            self.index.push(at);
        }
        self.frame += 1;
        self.offset = at + h.bytes as u64;
        Ok(Some((at, h)))
    }
}

impl Stream for Mpeg {
    fn end_time(&self) -> Option<MediaTime> {
        let samples = self.frame.saturating_mul(u64::from(self.format.samples));
        Some(MediaTime::from_rational(i64::try_from(samples).ok()?.saturating_sub(self.lead), self.format.rate))
    }

    fn next(&mut self) -> Result<Option<Packet>, MediaError> {
        let Some((at, h)) = self.advance()? else { return Ok(None) };
        let first = (self.frame - 1) as i64 * i64::from(self.format.samples) - self.lead;
        let bytes = &self.input.at(at, h.bytes)?[h.skip..h.bytes];
        Ok(Some(packet(bytes, first, self.format.samples, self.format.rate)))
    }

    fn seek(&mut self, time: MediaTime) -> Result<(), MediaError> {
        let sample = time.to_rational(self.format.rate).saturating_add(self.lead).max(0) as u64;
        // MP3 位储备可能跨越多帧，AAC 的重叠窗只需前一帧。
        let preroll = if self.format.asc.is_none() { 10 } else { 1 };
        let target = (sample / u64::from(self.format.samples)).saturating_sub(preroll);
        let checkpoint = (target / STRIDE).min(self.index.len() as u64 - 1) as usize;
        if self.frame > target || self.frame < checkpoint as u64 * STRIDE {
            self.rewind(checkpoint);
        }
        while self.frame < target && self.advance()?.is_some() {}
        Ok(())
    }
}
