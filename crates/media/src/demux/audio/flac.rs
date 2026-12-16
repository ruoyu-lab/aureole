//! `.flac` 文件：`fLaC`、元数据块（流信息、跳转表……），然后一帧接一帧。帧没有长度字段：
//! 从一帧的开头往后找下一个合法的帧头（同步码、帧头的 CRC-8 对），并且这一段的 CRC-16 对，才算一帧的边界。
//! 跳转按文件位置二分：找到某个位置往后的第一帧，看它的样本序号。

use super::{AudioFile, Stream, Window, packet};
use crate::decode::flac::{FrameHeader, StreamInfo, crc16, parse_header, parse_stream_info};
use crate::{AudioTrackInfo, Codec, MediaError, MediaTime, Packet};

/// STREAMINFO 的帧大小占 24 位，再留出下一帧的帧头，损坏的文件不会让窗口无限增大。
const MAX_HEADER: usize = 16;
const MAX_SCAN: usize = (1 << 24) + MAX_HEADER;

pub(super) struct Flac {
    input: Window,
    stream: StreamInfo,
    first_frame: u64,
    next: u64,
}

pub(super) fn open(input: Window) -> Result<AudioFile<Flac>, MediaError> {
    let source = &input.source;
    let end = input.len();
    let (mut at, mut stream, mut config) = (4u64, None, Vec::new());
    loop {
        if end.saturating_sub(at) < 4 {
            return Err(MediaError::invalid("FLAC 的元数据块不完整"));
        }
        let mut h = [0; 4];
        source.read_exact_at(at, &mut h)?;
        let (last, kind, len) = (h[0] & 0x80 != 0, h[0] & 0x7f, u64::from(u32::from_be_bytes([0, h[1], h[2], h[3]])));
        if len > end - at - 4 {
            return Err(MediaError::invalid("FLAC 的元数据块不完整"));
        }
        if kind == 0 {
            let body = source.read_vec(at + 4, len.min(64) as usize)?;
            stream = parse_stream_info(&body);
            config = body;
        }
        at += 4 + len;
        if last || at >= end {
            break;
        }
    }
    let stream = stream.ok_or_else(|| MediaError::invalid("FLAC 缺少流信息（STREAMINFO）"))?;
    let audio = AudioTrackInfo::new(Codec::Flac, config.into(), stream.sample_rate, stream.channels);
    let duration = (stream.total > 0).then(|| MediaTime::from_rational(stream.total as i64, stream.sample_rate));
    Ok(AudioFile::new(Flac { input, stream, first_frame: at, next: at }, audio, duration))
}

impl Flac {
    /// 找到帧尾后保留读过的字节，交包时不再读一遍。
    fn frame_at(&mut self, offset: u64) -> Result<Option<(FrameHeader, usize)>, MediaError> {
        let left = self.input.len().saturating_sub(offset);
        if left == 0 {
            return Ok(None);
        }
        let mut need = left.min(MAX_HEADER as u64) as usize;
        loop {
            let buf = self.input.at(offset, need)?;
            let Some(header) = parse_header(buf) else { return Ok(None) };
            let mut i = header.len + 2;
            while i + 1 < buf.len() {
                if buf[i] == 0xFF && buf[i + 1] & 0xFE == 0xF8 && parse_header(&buf[i..]).is_some() && crc16(&buf[..i]) == 0 {
                    return Ok(Some((header, i)));
                }
                i += 1;
            }
            if buf.len() as u64 == left {
                return Ok((crc16(buf) == 0).then_some((header, buf.len())));
            }
            if buf.len() >= MAX_SCAN {
                return Ok(None);
            }
            need = left.min((buf.len() * 2).clamp(Window::SIZE, MAX_SCAN) as u64) as usize;
        }
    }

    /// `offset` 往后的第一个帧头。跨窗口时保留可能不完整的帧头。
    fn header_from(&mut self, mut at: u64) -> Result<Option<(u64, FrameHeader)>, MediaError> {
        let end = self.input.len();
        while at < end {
            let buf = self.input.at(at, (end - at).min(Window::SIZE as u64) as usize)?;
            let scan = if at + buf.len() as u64 == end { buf.len() } else { buf.len() - MAX_HEADER };
            for i in 0..scan {
                if buf[i] == 0xFF && let Some(h) = parse_header(&buf[i..]) {
                    return Ok(Some((at + i as u64, h)));
                }
            }
            at += scan as u64;
        }
        Ok(None)
    }
}

impl Stream for Flac {
    fn next(&mut self) -> Result<Option<Packet>, MediaError> {
        while self.next < self.input.len() {
            if let Some((header, len)) = self.frame_at(self.next)? {
                let data = &self.input.at(self.next, len)?[..len];
                let first = header.first_sample(&self.stream);
                self.next += len as u64;
                return Ok(Some(packet(data, first as i64, header.block as u32, self.stream.sample_rate)));
            }
            let Some((at, _)) = self.header_from(self.next + 1)? else { break };
            tracing::warn!("FLAC 在 {} 处的帧坏了，跳过", self.next);
            self.next = at;
        }
        Ok(None)
    }

    fn seek(&mut self, target: MediaTime) -> Result<(), MediaError> {
        let target = target.to_rational(self.stream.sample_rate).max(0) as u64;
        // 按文件位置二分，找到开头不晚于目标的帧
        let (mut lo, mut hi, mut best) = (self.first_frame, self.input.len(), self.first_frame);
        while hi.saturating_sub(lo) > Window::SIZE as u64 {
            let mid = lo + (hi - lo) / 2;
            match self.header_from(mid)? {
                Some((at, h)) if h.first_sample(&self.stream) <= target => {
                    best = at;
                    lo = at + 1;
                }
                _ => hi = mid,
            }
        }
        // 再一帧一帧往后走到含着目标的那帧
        let mut at = best;
        while let Some((h, len)) = self.frame_at(at)? {
            if h.first_sample(&self.stream) + h.block as u64 > target || at + len as u64 >= self.input.len() {
                break;
            }
            at += len as u64;
        }
        self.next = at;
        Ok(())
    }
}
