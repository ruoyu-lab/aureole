//! WAV：RIFF（还有超过 4 GB 的 RF64 / BW64）里放的不压缩 PCM 和浮点。按块交出包（每块至多 [`CHUNK_FRAMES`] 帧），
//! 跳转直接按帧号算位置。

use super::{AudioFile, Stream, Window, packet};
use crate::{AudioTrackInfo, Codec, FourCc, MediaError, MediaTime, Packet, PcmFormat};

/// 一个包多少帧（约 85 毫秒 @ 48 kHz）
const CHUNK_FRAMES: u64 = 4096;

pub(super) fn probe(head: &[u8]) -> bool {
    head.len() >= 12 && matches!(&head[..4], b"RIFF" | b"RF64" | b"BW64") && &head[8..12] == b"WAVE"
}

pub(super) struct Wav {
    input: Window,
    /// 声音数据从文件的哪开始、一帧几个字节、一共几帧
    data_offset: u64,
    frame_bytes: u64,
    frames: u64,
    sample_rate: u32,
    next_frame: u64,
}

/// `fmt ` 块里要的
struct Format {
    channels: u16,
    sample_rate: u32,
    frame_bytes: u16,
    pcm: PcmFormat,
}

pub(super) fn open(input: Window, head: &[u8]) -> Result<AudioFile<Wav>, MediaError> {
    let source = &input.source;
    let len = input.len();
    let big = &head[..4] != b"RIFF";
    let (mut format, mut data, mut big_data_size) = (None, None, None);
    let mut at = 12u64;
    while len.saturating_sub(at) >= 8 {
        let mut header = [0; 8];
        source.read_exact_at(at, &mut header)?;
        let id = [header[0], header[1], header[2], header[3]];
        let size = u64::from(u32::from_le_bytes([header[4], header[5], header[6], header[7]]));
        let body = at + 8;
        match &id {
            // RF64：真正的大小写在 ds64 里，块头里是 0xFFFFFFFF
            b"ds64" if big => {
                let d = source.read_vec(body, 24.min(size as usize))?;
                if d.len() >= 16 {
                    big_data_size = Some(u64::from_le_bytes(d[8..16].try_into().unwrap_or_default()));
                }
            }
            b"fmt " => format = Some(parse_format(&source.read_vec(body, size.min(64) as usize)?)?),
            b"data" => {
                let size = if size == u64::from(u32::MAX) { big_data_size.unwrap_or(len - body) } else { size };
                data = Some((body, size.min(len - body)));
                // data 一般是最后一块；后面再有块（LIST 之类）也用不上
                break;
            }
            _ => {}
        }
        // 块按偶数字节对齐
        at = body.saturating_add(size + (size & 1));
    }
    let format = format.ok_or_else(|| MediaError::invalid("WAV 缺少 fmt 块"))?;
    let (data_offset, data_len) = data.ok_or_else(|| MediaError::invalid("WAV 缺少 data 块"))?;
    let frame_bytes = u64::from(format.frame_bytes);
    let frames = data_len / frame_bytes;
    let audio = AudioTrackInfo { pcm: Some(format.pcm), ..AudioTrackInfo::new(Codec::Pcm, [].into(), format.sample_rate, format.channels) };
    let duration = MediaTime::from_rational(frames.min(i64::MAX as u64) as i64, format.sample_rate);
    let stream = Wav { input, data_offset, frame_bytes, frames, sample_rate: format.sample_rate, next_frame: 0 };
    Ok(AudioFile::new(stream, audio, Some(duration)))
}

/// `fmt ` 块：1 是整数 PCM，3 是浮点，0xFFFE 是扩展格式（真正的格式码在子格式 GUID 的头两个字节）
fn parse_format(b: &[u8]) -> Result<Format, MediaError> {
    if b.len() < 16 {
        return Err(MediaError::invalid("WAV 的 fmt 块太短"));
    }
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let mut code = u16_at(0);
    let channels = u16_at(2);
    let sample_rate = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    let frame_bytes = u16_at(12);
    if code == 0xFFFE && b.len() >= 26 {
        code = u16_at(24);
    }
    if channels == 0 || sample_rate == 0 || frame_bytes == 0 || frame_bytes % channels != 0 {
        return Err(MediaError::invalid("WAV 的声道数、采样率或者帧大小不对"));
    }
    // 按每个样本实际占的字节算（24 位放在 32 位容器里时是 32；有效位靠高位放，按容器的位数换算就对）
    let bits = (frame_bytes / channels).checked_mul(8).ok_or_else(|| MediaError::invalid("WAV 样本过大"))?;
    let pcm = match (code, bits) {
        (1, 8 | 16 | 24 | 32) => PcmFormat { bits, float: false, little_endian: true },
        (3, 32 | 64) => PcmFormat { bits, float: true, little_endian: true },
        _ => {
            let tag = code.to_be_bytes();
            return Err(MediaError::unsupported(Codec::Other(FourCc([b'w', b'v', tag[0], tag[1]])), format!("WAV 里的这种编码（格式码 {code:#06x}、{bits} 位）不支持")));
        }
    };
    Ok(Format { channels, sample_rate, frame_bytes, pcm })
}

impl Stream for Wav {
    #[cfg(feature = "network")]
    fn timeline(&self) -> Option<crate::network::Timeline> {
        let (start, bytes, frames, rate) = (self.data_offset, self.frame_bytes, self.frames, self.sample_rate);
        Some(Box::new(move |ranges| {
            let time = |n: u64| MediaTime::from_rational(n.min(frames).min(i64::MAX as u64) as i64, rate).to_duration();
            ranges.iter().filter_map(|range| {
                let first = range.start.saturating_sub(start).div_ceil(bytes);
                let past = range.end.saturating_sub(start) / bytes;
                let span = time(first)..time(past);
                (!span.is_empty()).then_some(span)
            }).collect()
        }))
    }

    fn next(&mut self) -> Result<Option<Packet>, MediaError> {
        if self.next_frame >= self.frames {
            return Ok(None);
        }
        // 很多声道时也把单次读取限制在一个窗口里。
        let count = CHUNK_FRAMES.min(Window::SIZE as u64 / self.frame_bytes).min(self.frames - self.next_frame);
        let offset = self.data_offset + self.next_frame * self.frame_bytes;
        let len = (count * self.frame_bytes) as usize;
        let bytes = &self.input.at(offset, len)?[..len];
        let first = self.next_frame.min(i64::MAX as u64) as i64;
        self.next_frame += count;
        Ok(Some(packet(bytes, first, count as u32, self.sample_rate)))
    }

    fn seek(&mut self, target: MediaTime) -> Result<(), MediaError> {
        self.next_frame = (target.to_rational(self.sample_rate).max(0) as u64).min(self.frames);
        Ok(())
    }
}
