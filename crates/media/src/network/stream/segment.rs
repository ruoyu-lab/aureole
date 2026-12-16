//! 把一个视频时间段和与之相交的独立音频分段合并为按解码时间交错的包流。
//! 初始化段与媒体段是两个共享切片，不复制整个 mdat。

use std::collections::VecDeque;
use std::io;
use std::sync::Arc;

use crate::demux::{self, DemuxedPacket, Demuxer};
use crate::packet::TrackKind;
use crate::{ByteSource, MediaError, MediaInfo, MediaTime};
use super::fetch::Part;
use super::scheduler::Bundle;
use super::Result;

impl ByteSource for Part {
    fn len(&self) -> u64 { self.init.len() as u64 + self.data.len() as u64 }

    fn read_exact_at(&self, offset: u64, dst: &mut [u8]) -> io::Result<()> {
        if offset > self.len() || dst.len() as u64 > self.len() - offset { return Err(io::ErrorKind::UnexpectedEof.into()); }
        let offset = offset as usize;
        let prefix = self.init.len().saturating_sub(offset).min(dst.len());
        if prefix != 0 { dst[..prefix].copy_from_slice(&self.init[offset..offset + prefix]); }
        let start = offset.saturating_sub(self.init.len());
        let end = start + dst.len() - prefix;
        dst[prefix..].copy_from_slice(&self.data[start..end]);
        Ok(())
    }
}

struct Cursor {
    demux: Box<dyn Demuxer>,
    shift: MediaTime,
}

impl Cursor {
    fn new(part: Part) -> Result<Self> {
        let start = MediaTime::from(part.start);
        let demux: Box<dyn Demuxer> = if part.init.is_empty() && demux::ts::probe(&part.data) {
            Box::new(demux::ts::open(&part.data)?)
        } else {
            demux::open(Arc::new(part))?
        };
        Ok(Self { shift: start - demux.origin(), demux })
    }

    fn next(&mut self) -> Result<Option<DemuxedPacket>> {
        let Some(mut p) = self.demux.next_packet()? else { return Ok(None) };
        p.packet.pts += self.shift;
        p.packet.dts += self.shift;
        Ok(Some(p))
    }
}

pub(super) struct Parts {
    main: Cursor,
    sound: VecDeque<Cursor>,
    video_next: Option<DemuxedPacket>,
    audio_next: Option<DemuxedPacket>,
    end: MediaTime,
    info: MediaInfo,
}

impl Parts {
    pub fn open(bundle: Bundle) -> Result<Self> {
        let start = MediaTime::from(bundle.main.start);
        let mut main = Cursor::new(bundle.main)?;
        let mut sound: VecDeque<_> = bundle.audio.into_iter().map(Cursor::new).collect::<Result<_>>()?;
        let mut info = main.demux.info().clone();
        info.duration = bundle.window.duration;
        info.is_live = bundle.window.live_target.is_some();
        info.stream = Some(bundle.stream);
        if let Some(first) = sound.front() {
            let track = first.demux.info().audio().cloned().ok_or_else(|| MediaError::invalid("独立音频段缺少音轨"))?;
            main.demux.disable(TrackKind::Audio);
            // 音频分段可能跨多个视频段。保留解码预卷，跳过已经播过的包。
            for s in &mut sound {
                s.demux.disable(TrackKind::Video);
                if start > s.shift + s.demux.origin() { s.demux.seek_audio(start - s.shift)?; }
            }
            info.audio_tracks = bundle.tracks.into_iter().map(|(name, language)| {
                let mut t = track.clone();
                t.name = Some(name);
                t.language = language;
                t
            }).collect();
            info.audio_track = Some(bundle.track);
        } else if bundle.track < info.audio_tracks.len() && info.audio_track != Some(bundle.track) {
            main.demux.select_audio(bundle.track)?;
            info.select_audio(bundle.track)?;
        }
        Ok(Self { main, sound, video_next: None, audio_next: None, end: bundle.end.into(), info })
    }
}

impl Demuxer for Parts {
    fn info(&self) -> &MediaInfo { &self.info }

    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>> {
        if self.video_next.is_none() { self.video_next = self.main.next()?; }
        while self.audio_next.is_none() {
            let Some(cursor) = self.sound.front_mut() else { break };
            match cursor.next()? {
                Some(p) if p.track == TrackKind::Audio && p.packet.pts >= self.end => self.sound.clear(),
                Some(p) if p.track == TrackKind::Audio => self.audio_next = Some(p),
                Some(_) => continue,
                None => { self.sound.pop_front(); }
            }
        }
        match (&self.video_next, &self.audio_next) {
            (Some(v), Some(a)) if v.packet.dts > a.packet.dts => Ok(self.audio_next.take()),
            _ => Ok(self.video_next.take().or_else(|| self.audio_next.take())),
        }
    }

    fn disable(&mut self, track: TrackKind) {
        self.main.demux.disable(track);
        if track == TrackKind::Audio { self.sound.clear(); }
    }

    // 跳转由分段调度器完成。单个分段只需要顺序解码。
    fn seek_audio(&mut self, _: MediaTime) -> Result<()> { Ok(()) }
    fn seek_video(&mut self, _: MediaTime) -> Option<MediaTime> { None }
    fn video_keyframe_before(&self, _: MediaTime) -> Option<MediaTime> { None }
}
