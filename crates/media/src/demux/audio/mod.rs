//! 单音轨文件共用按位置读取的缓冲、时间戳和轨道管理。格式只管拆包与定位。

mod flac;
pub(super) mod mpeg;
mod ogg;
mod wav;

use std::io;
use std::sync::Arc;

use super::{DemuxedPacket, Demuxer};
use crate::io::ByteSource;
use crate::packet::TrackKind;
use crate::{AudioTrackInfo, MediaError, MediaInfo, MediaTime, Packet};

pub(super) fn open(source: Arc<dyn ByteSource>, head: &[u8]) -> Result<Box<dyn Demuxer>, MediaError> {
    let input = Window::new(source);
    if head.starts_with(b"fLaC") {
        return Ok(Box::new(flac::open(input)?));
    }
    if wav::probe(head) {
        return Ok(Box::new(wav::open(input, head)?));
    }
    if head.starts_with(b"OggS") {
        return Ok(Box::new(ogg::open(input)?));
    }
    if head.starts_with(b"ID3") || head.starts_with(&[0xff]) {
        return Ok(Box::new(mpeg::open(input)?));
    }
    Err(MediaError::UnknownFormat)
}

/// 帧头、包内容共用同一窗口，避免每帧一次系统调用。遇到大于窗口的帧才按需扩容。
struct Window {
    source: Arc<dyn ByteSource>,
    len: u64,
    start: u64,
    data: Vec<u8>,
}

impl Window {
    const SIZE: usize = 64 * 1024;

    fn new(source: Arc<dyn ByteSource>) -> Self {
        Self { len: source.len(), source, start: 0, data: Vec::new() }
    }

    fn len(&self) -> u64 {
        self.len
    }

    /// 从 at 开始至少读 need 字节，返回窗口内剩余的数据。只接受已知大小的帧和页。
    fn at(&mut self, at: u64, need: usize) -> io::Result<&[u8]> {
        if at > self.len || need as u64 > self.len - at {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if at < self.start || at + need as u64 > self.start + self.data.len() as u64 {
            self.data.resize((self.len - at).min(need.max(Self::SIZE) as u64) as usize, 0);
            if let Err(error) = self.source.read_exact_at(at, &mut self.data) {
                // 自定义读取器失败时可能已经写了一部分，下次不能再命中旧窗口。
                self.data.clear();
                return Err(error);
            }
            self.start = at;
        }
        Ok(&self.data[(at - self.start) as usize..])
    }
}

trait Stream: Send {
    #[cfg(feature = "network")]
    fn timeline(&self) -> Option<crate::network::Timeline> { None }

    /// 缺少时长索引的帧流读到末尾后能给出准确时长。
    fn end_time(&self) -> Option<MediaTime> { None }

    fn next(&mut self) -> Result<Option<Packet>, MediaError>;
    fn seek(&mut self, time: MediaTime) -> Result<(), MediaError>;
}

struct AudioFile<S> {
    info: MediaInfo,
    stream: S,
    disabled: bool,
}

impl<S> AudioFile<S> {
    fn new(stream: S, audio: AudioTrackInfo, duration: Option<MediaTime>) -> Self {
        Self { info: MediaInfo::single_audio(audio, duration.map(MediaTime::to_duration)), stream, disabled: false }
    }
}

impl<S: Stream> Demuxer for AudioFile<S> {
    #[cfg(feature = "network")]
    fn timeline(&self) -> Option<crate::network::Timeline> { self.stream.timeline() }

    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, MediaError> {
        if self.disabled {
            return Ok(None);
        }
        let next = self.stream.next()?;
        if next.is_none() && self.info.duration.is_none() {
            self.info.duration = self.stream.end_time().map(MediaTime::to_duration);
        }
        Ok(next.map(|packet| DemuxedPacket { track: TrackKind::Audio, packet }))
    }

    fn seek_audio(&mut self, time: MediaTime) -> Result<(), MediaError> {
        self.stream.seek(time)
    }

    fn seek_video(&mut self, _: MediaTime) -> Option<MediaTime> {
        None
    }

    fn video_keyframe_before(&self, _: MediaTime) -> Option<MediaTime> {
        None
    }

    fn disable(&mut self, track: TrackKind) {
        self.disabled |= track == TrackKind::Audio;
    }
}

fn packet(data: &[u8], first: i64, frames: u32, rate: u32) -> Packet {
    let pts = MediaTime::from_rational(first, rate);
    let duration = MediaTime::from_rational(i64::from(frames), rate);
    Packet { data: data.into(), pts, dts: pts, duration, keyframe: true }
}
