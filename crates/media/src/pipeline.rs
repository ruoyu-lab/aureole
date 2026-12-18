//! 文件播放的媒体源：解封装读包、交给各自的解码器，解出来的画面和声音按读出的顺序交给引擎。
//! 引擎只认 [`MediaSource`]，所以文件和应用自己的源走的是同一条路。

use std::collections::VecDeque;
use std::sync::Arc;

mod selection;
pub use selection::{PlaybackSupport, can_play};
use selection::Selection;

use crate::decode::{AudioDecoder, VideoDecoder, audio_decoder};
use crate::demux::{self, Demuxer};
use crate::error::MediaError;
use crate::frame::VideoFrame;
use crate::info::{Codec, MediaInfo};
use crate::io::{ByteSource, FileSource, MediaInput};
use crate::packet::TrackKind;
use crate::source::{MediaSource, SourceInfo, SourceItem};
use crate::subtitle::Decoder as SubtitleDecoder;
use crate::time::MediaTime;

/// 输入换成媒体源：文件和内存里的数据走自己的解封装和解码，应用的源原样用
pub(crate) fn open_input(
    input: MediaInput,
    #[cfg(feature = "network")] control: Option<Arc<crate::network::Control>>,
) -> Result<Box<dyn MediaSource>, MediaError> {
    match input {
        MediaInput::Source(open) => open(),
        #[cfg(feature = "network")]
        MediaInput::Network(n) => crate::network::open(*n, control.expect("网络输入的取消句柄")),
        MediaInput::File(path) => Ok(Box::new(FilePipeline::open(Arc::new(FileSource::open(&path)?))?)),
        MediaInput::Reader(reader) => Ok(Box::new(FilePipeline::open(reader)?)),
    }
}

/// 同步读取时长、轨道、编码和画面尺寸，不解码。本地 MP3 和 ADTS 缺少时长信息时会扫帧头，远程文件则保留未知时长，
/// 大文件建议在后台调用。直接播放时无须先探测，[`crate::Player::open`] 会自行在后台打开。
/// 应用自己的媒体源（[`MediaInput::Source`]）没有文件头，报 [`MediaError::UnknownFormat`]
pub fn probe(input: impl Into<MediaInput>) -> Result<MediaInfo, MediaError> {
    let reader: Arc<dyn ByteSource> = match input.into() {
        #[cfg(feature = "network")]
        MediaInput::Network(n) => return crate::network::probe(*n),
        MediaInput::Source(_) => return Err(MediaError::UnknownFormat),
        MediaInput::File(path) => Arc::new(FileSource::open(&path)?),
        MediaInput::Reader(reader) => reader,
    };
    Ok(demux::open(reader)?.info().clone())
}

pub(crate) struct FilePipeline {
    demuxer: Box<dyn Demuxer>,
    video: Option<Box<dyn VideoDecoder>>,
    audio: Option<Box<dyn AudioDecoder>>,
    /// 解出来还没交出去的
    pending: VecDeque<SourceItem>,
    /// 读完以后已经把解码器里压着的倒出来了
    drained: bool,
    info: SourceInfo,
    /// 画面的编码和 NAL 长度前缀的字节数（判断一帧有没有别的帧参考它）
    video_format: Option<(Codec, u8)>,
    /// 精确跳转的目标：在它之前结束、又没有别的帧参考的画面不解
    discard_before: Option<MediaTime>,
    /// 最近一个画面包的时长：解码器读完时倒出来的帧没有时长，用它补上（不然精确跳转会把目标那一帧当成目标以前的扔掉）
    frame_duration: MediaTime,
    /// 轨道独立持有样式和分片状态。
    subtitles: Vec<SubtitleDecoder>,
    /// 从哪个关键帧开始解的、读到了哪（显示时间最大的画面包）：判断往后跳时能不能接着读
    segment_key: Option<MediaTime>,
    read_to: Option<MediaTime>,
}

impl FilePipeline {
    #[cfg(feature = "network")]
    pub(crate) fn current_info(&self) -> &SourceInfo { &self.info }

    #[cfg(feature = "network")]
    pub(crate) fn timeline(&self) -> Option<crate::network::Timeline> {
        self.demuxer.timeline()
    }

    /// 能力查询和打开共用一次选择。只在默认轨无法解码时尝试备用音轨。
    pub(crate) fn open(source: Arc<dyn ByteSource>) -> Result<Self, MediaError> {
        Self::from_demuxer(demux::open(source)?)
    }

    pub(crate) fn from_demuxer(mut demuxer: Box<dyn Demuxer>) -> Result<Self, MediaError> {
        let Selection { video, audio, support } = Selection::new(demuxer.info())?;
        if let Some(index) = support.audio_track && demuxer.info().audio_track != Some(index) {
            demuxer.select_audio(index)?;
        }
        if let Some(error) = support.video_error {
            tracing::warn!("画面解码不可用：{error}");
        }
        if let Some(error) = support.audio_error {
            tracing::warn!("默认音轨解码不可用，选用音轨 {:?}：{error}", support.audio_track);
        }
        if video.is_none() {
            demuxer.disable(TrackKind::Video);
        }
        if audio.is_none() {
            demuxer.disable(TrackKind::Audio);
        }
        let media = demuxer.info();
        let info = source_info(media, video.as_deref(), audio.as_deref());
        let video_format = media.video.as_ref().filter(|_| video.is_some()).map(|v| (v.codec, v.nal_length_size));
        let subtitles = media.subtitles.iter().map(SubtitleDecoder::new).collect();
        Ok(Self { demuxer, video, audio, pending: VecDeque::new(), drained: false, info, video_format, discard_before: None, frame_duration: MediaTime::ZERO, subtitles, segment_key: None, read_to: None })
    }

    /// 相邻分段的解码配置不变时保留系统解码会话。旧段已经 drain，清除定位提示和队列。
    #[cfg(feature = "network")]
    pub(crate) fn advance(&mut self, mut next: Box<dyn Demuxer>, reset: bool) -> Result<(), MediaError> {
        let old = self.demuxer.info();
        let new = next.info();
        if reset || old.video != new.video || old.audio() != new.audio() || old.subtitles != new.subtitles {
            *self = Self::from_demuxer(next)?;
        } else {
            if let Some(v) = &mut self.video { v.reset(); } else { next.disable(TrackKind::Video); }
            if let Some(a) = &mut self.audio { a.reset(); } else { next.disable(TrackKind::Audio); }
            self.info = source_info(next.info(), self.video.as_deref(), self.audio.as_deref());
            self.demuxer = next;
            self.drained = false;
            self.pending.clear();
            self.read_to = None;
            self.segment_key = None;
            self.discard_before = None;
        }
        Ok(())
    }

    /// 解一个包（没有对应解码器的轨道的包扔掉）。读完了返回 `false`
    fn pump(&mut self) -> Result<bool, MediaError> {
        let Some(item) = self.demuxer.next_packet()? else {
            if !self.drained {
                self.drained = true;
                let pending = &mut self.pending;
                let duration = self.frame_duration;
                if let Some(v) = &mut self.video {
                    v.drain(&mut |f| {
                        let f = if f.duration() == MediaTime::ZERO { f.with_duration(duration) } else { f };
                        pending.push_back(SourceItem::Video(f));
                    })?;
                }
                if let Some(a) = &mut self.audio {
                    a.drain(&mut |b| pending.push_back(SourceItem::Audio(b)))?;
                }
                if self.info.duration.is_none() && let Some(end) = self.demuxer.info().duration {
                    self.info.duration = Some(end);
                    pending.push_back(SourceItem::InfoChanged);
                }
                return Ok(true);
            }
            return Ok(false);
        };
        let pending = &mut self.pending;
        match (item.track, &mut self.video, &mut self.audio) {
            (TrackKind::Video, Some(v), _) => {
                let packet = &item.packet;
                if packet.keyframe {
                    self.segment_key = Some(packet.pts);
                }
                self.read_to = Some(self.read_to.map_or(packet.pts, |t| t.max(packet.pts)));
                // 精确跳转的目标以前、显示不到的帧：没有别的帧参考的不解；要参考的只解码、不出画面
                let mut hidden = false;
                if let Some(before) = self.discard_before {
                    if packet.dts >= before {
                        // 解码顺序到了目标：后面的都要
                        self.discard_before = None;
                    } else if packet.pts + packet.duration <= before {
                        if self.video_format.is_some_and(|(codec, nal)| crate::bitstream::is_disposable(codec, nal, &packet.data)) {
                            return Ok(true);
                        }
                        hidden = true;
                    }
                }
                let duration = item.packet.duration;
                self.frame_duration = duration;
                let mut out = |f: VideoFrame| {
                    let f = if f.duration() == MediaTime::ZERO { f.with_duration(duration) } else { f };
                    pending.push_back(SourceItem::Video(f));
                };
                if hidden {
                    v.decode_hidden(&item.packet, &mut out)?;
                } else {
                    v.decode(&item.packet, &mut out)?;
                }
                // 某些系统后端等渲染设备就绪后才在关键帧切换到硬件解码。
                if packet.keyframe {
                    let previous = (self.info.video_decoder, self.info.video_color);
                    self.info.video_decoder = Some(v.info());
                    if let (Some((codec, width)), Some(color)) = (self.video_format, &mut self.info.video_color) {
                        crate::bitstream::video::supplement_packet(color, codec, width, &packet.data);
                    }
                    if previous != (self.info.video_decoder, self.info.video_color) {
                        pending.push_front(SourceItem::InfoChanged);
                    }
                }
            }
            (TrackKind::Audio, _, Some(a)) => a.decode(&item.packet, &mut |b| pending.push_back(SourceItem::Audio(b)))?,
            (TrackKind::Subtitle(track, framing), _, _) => {
                if let Some(decoder) = self.subtitles.get_mut(track) {
                    decoder.decode(&item.packet, framing, |cue| pending.push_back(SourceItem::Subtitle { track, cue }));
                }
            }
            _ => {}
        }
        Ok(true)
    }
}

fn source_info(media: &MediaInfo, video: Option<&dyn VideoDecoder>, audio: Option<&dyn AudioDecoder>) -> SourceInfo {
    let video_decoder = video.map(VideoDecoder::info);
    let audio_decoder = audio.map(AudioDecoder::info);
    let (video, audio) = (video.is_some(), audio.is_some());
    let v = media.video.as_ref().filter(|_| video);
    SourceInfo {
        stream: media.stream.clone(),
        is_live: media.is_live,
        seekable: None,
        duration: media.duration,
        video_size: v.map(|v| v.display_size()),
        video_color: v.map(|v| v.color),
        video_decoder,
        audio_decoder,
        rotation: v.map_or(0, |v| v.rotation),
        frame_rate: v.and_then(|v| v.frame_rate),
        audio: media.audio().filter(|_| audio).map(|a| (a.sample_rate, a.channels)),
        subtitles: media.subtitles.clone(),
        audio_tracks: media.audio_tracks.iter().map(|a| a.track()).collect(),
        audio_track: media.audio_track.filter(|_| audio),
        chapters: media.chapters.clone(),
    }
}

impl MediaSource for FilePipeline {
    fn info(&self) -> SourceInfo {
        self.info.clone()
    }

    fn discard_video_before(&mut self, time: MediaTime) {
        self.discard_before = Some(time);
    }

    fn can_continue_to(&self, target: MediaTime) -> bool {
        // 目标在已经读到的地方之后，并且它前面最近的关键帧就是正在解的这一段的（中间没有更近的关键帧可以跳）
        self.video.is_some()
            && !self.drained
            && self.read_to.is_some_and(|t| target >= t)
            && self.segment_key.is_some_and(|key| self.demuxer.video_keyframe_before(target) == Some(key))
    }

    fn select_audio_track(&mut self, index: usize, at: MediaTime) -> Result<(), MediaError> {
        let media = self.demuxer.info();
        if media.audio_track == Some(index) && self.audio.is_some() {
            return Ok(());
        }
        let track = media.audio_tracks.get(index).ok_or_else(|| MediaError::invalid(format!("没有第 {index} 条声音轨")))?;
        // 先找好解码器：放不了的话还放原来那条
        let decoder = audio_decoder(track)?;
        self.demuxer.select_audio(index)?;
        // 新那条从此刻读（声音和画面交错在一起的 Matroska 另开位置补读到读到的地方）；排着的旧声音扔掉，画面不动
        self.demuxer.seek_audio(at)?;
        self.pending.retain(|item| !matches!(item, SourceItem::Audio(_)));
        self.audio = Some(decoder);
        self.drained = false;
        self.info = source_info(self.demuxer.info(), self.video.as_deref(), self.audio.as_deref());
        Ok(())
    }

    fn next(&mut self) -> Result<Option<SourceItem>, MediaError> {
        loop {
            if let Some(mut item) = self.pending.pop_front() {
                if let (SourceItem::Video(frame), Some(color)) = (&mut item, self.info.video_color) {
                    frame.supplement_hdr(color.hdr);
                }
                return Ok(Some(item));
            }
            if !self.pump()? {
                return Ok(None);
            }
        }
    }

    fn seek(&mut self, target: MediaTime) -> Result<MediaTime, MediaError> {
        self.pending.clear();
        self.drained = false;
        self.discard_before = None;
        self.segment_key = None;
        self.read_to = None;
        for decoder in &mut self.subtitles { decoder.reset(); }
        if let Some(v) = &mut self.video {
            v.reset();
        }
        if let Some(a) = &mut self.audio {
            a.reset();
        }
        // 有画面时从不晚于目标的关键帧开始，声音也从那里开始（快速跳转时音画对得上）；只有声音时直接从目标开始
        let start = match self.video.is_some().then(|| self.demuxer.seek_video(target)).flatten() {
            Some(key) => key,
            None => target,
        };
        self.demuxer.seek_audio(start)?;
        Ok(start)
    }
}
