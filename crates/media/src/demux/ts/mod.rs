//! HLS 的独立 MPEG-TS 分段。按 PAT / PMT 选节目，汇合 PES，再交给已有的 AVC 和声音解码器。
mod avc;

use std::collections::VecDeque;
use super::{DemuxedPacket, Demuxer};
use crate::packet::TrackKind;
use crate::{AudioTrackInfo, MediaError, MediaInfo, MediaTime, Packet};

type Result<T> = std::result::Result<T, MediaError>;
const SIZE: usize = 188;

pub(crate) fn probe(data: &[u8]) -> bool {
    data.len() >= SIZE * 2 && data[0] == 0x47 && data[SIZE] == 0x47
}

fn word(data: &[u8]) -> usize { usize::from(u16::from_be_bytes([data[0], data[1]])) }
fn bad() -> MediaError { MediaError::invalid("MPEG-TS 包不完整或编码不支持") }

fn section(data: &[u8], tag: u8) -> Option<&[u8]> {
    let bytes = data.get(usize::from(*data.first()?) + 1..)?;
    if bytes.len() < 8 || bytes[0] != tag { return None; }
    let size = word(&bytes[1..]) & 0xfff;
    bytes.get(..(size + 3).checked_sub(4)?)
}

fn pts(bytes: &[u8]) -> Option<i64> {
    let b = bytes.get(..5)?;
    if b[0] & b[2] & b[4] & 1 != 1 { return None; }
    Some((i64::from(b[0] & 14) << 29) | (((word(&b[1..]) >> 1) as i64) << 15) | (word(&b[3..]) >> 1) as i64)
}

// 33 位 PTS 大约每 26.5 小时绕回一次。在每个独立分段里用首个时间戳作为参考。
fn time(value: i64, anchor: i64) -> MediaTime {
    let delta = (value - anchor + (1 << 32)).rem_euclid(1 << 33) - (1 << 32);
    MediaTime::from_rational(delta, 90000)
}

#[derive(Default)]
struct Pes {
    pid: Option<usize>,
    data: Vec<u8>,
    cc: Option<u8>,
}

#[derive(Default)]
struct Program {
    avc: avc::Avc,
    audio: Option<AudioTrackInfo>,
    anchor: Option<i64>,
    packets: Vec<DemuxedPacket>,
    last_video: Option<usize>,
    frame_time: MediaTime,
}

impl Program {
    fn flush(&mut self, pes: &mut Pes, video: bool) -> Result<()> {
        let data = &pes.data;
        if data.is_empty() { return Ok(()); }
        if data.len() < 14 || !data.starts_with(&[0, 0, 1]) || data[7] & 0x80 == 0 { return Err(bad()); }
        let size = word(&data[4..]);
        let end = if size == 0 { data.len() } else { size + 6 };
        let raw = pts(&data[9..]).ok_or_else(bad)?;
        let anchor = *self.anchor.get_or_insert(raw);
        let presentation = time(raw, anchor);
        let mut payload = data.get(9 + usize::from(data[8])..end).ok_or_else(bad)?;
        if video {
            let dts = if data[7] & 0x40 != 0 { time(pts(&data[14..]).ok_or_else(bad)?, anchor) } else { presentation };
            if let Some((bytes, keyframe)) = self.avc.convert(payload) {
                if let Some(previous) = self.last_video {
                    let prev = &mut self.packets[previous].packet;
                    let delta = dts - prev.dts;
                    if delta > MediaTime::ZERO && delta < MediaTime::from_millis(500) {
                        prev.duration = delta;
                        if self.frame_time == MediaTime::ZERO { self.frame_time = delta; }
                    }
                }
                self.last_video = Some(self.packets.len());
                let packet = Packet { pts: presentation, dts, duration: self.frame_time, keyframe, data: bytes.into() };
                self.packets.push(DemuxedPacket { track: TrackKind::Video, packet });
            }
        } else {
            let mut at = presentation;
            while !payload.is_empty() {
                let (bytes, skip, duration) = super::audio::mpeg::parse_frame(payload, &mut self.audio).ok_or_else(bad)?;
                let data = payload.get(skip..bytes).ok_or_else(bad)?.into();
                let packet = Packet { pts: at, dts: at, duration, data, keyframe: true };
                self.packets.push(DemuxedPacket { track: TrackKind::Audio, packet });
                payload = &payload[bytes..];
                at += duration;
            }
        }
        pes.data.clear();
        Ok(())
    }
}

pub(crate) fn open(bytes: &[u8]) -> Result<Ts> {
    if !bytes.len().is_multiple_of(SIZE) { return Err(bad()); }
    let mut program = Program::default();
    let (mut video, mut audio) = (Pes::default(), Pes::default());
    let mut pmt = None;
    for packet in bytes.as_chunks::<SIZE>().0 {
        if packet[0] != 0x47 || packet[1] & 0x80 != 0 || packet[3] & 0xc0 != 0 { return Err(bad()); }
        if packet[3] & 16 == 0 { continue; }
        let pid = word(&packet[1..]) & 0x1fff;
        let start = packet[1] & 64 != 0;
        let skip = if packet[3] & 32 != 0 { 5 + usize::from(packet[4]) } else { 4 };
        let data = packet.get(skip..).ok_or_else(bad)?;
        if pid == 0 && start {
            let pat = section(data, 0).and_then(|s| s.get(8..)).ok_or_else(bad)?;
            pmt = pat.as_chunks::<4>().0.iter().find(|e| word(*e) != 0).map(|e| word(&e[2..]) & 0x1fff);
        } else if Some(pid) == pmt && start {
            let table = section(data, 2).filter(|s| s.len() >= 12).ok_or_else(bad)?;
            let mut at = 12 + (word(&table[10..]) & 0xfff);
            while at + 5 <= table.len() {
                let id = word(&table[at + 1..]) & 0x1fff;
                match table[at] {
                    0x1b => { video.pid.get_or_insert(id); }
                    0x0f | 3 | 4 => { audio.pid.get_or_insert(id); }
                    _ => {}
                }
                at += 5 + (word(&table[at + 3..]) & 0xfff);
            }
        } else {
            let is_video = Some(pid) == video.pid;
            let pes = if is_video { &mut video } else if Some(pid) == audio.pid { &mut audio } else { continue };
            let cc = packet[3] & 15;
            if pes.cc == Some(cc) { continue; }
            if !start && pes.cc.is_some_and(|last| (last + 1) % 16 != cc) { return Err(bad()); }
            pes.cc = Some(cc);
            if start { program.flush(pes, is_video)?; } else if pes.data.is_empty() { continue; }
            pes.data.extend_from_slice(data);
        }
    }
    program.flush(&mut video, true)?;
    program.flush(&mut audio, false)?;
    let mut info = MediaInfo::default();
    if program.last_video.is_some() {
        let mut track = program.avc.track().ok_or_else(bad)?;
        if program.frame_time > MediaTime::ZERO { track.frame_rate = Some(1.0 / program.frame_time.as_secs_f64()); }
        info.video = Some(track);
    }
    if let Some(track) = program.audio {
        info.audio_tracks.push(track);
        info.audio_track = Some(0);
    }
    let origin = program.packets.iter().filter(|p| info.video.is_none() || p.track == TrackKind::Video)
        .map(|p| p.packet.pts).min().ok_or_else(bad)?;
    program.packets.sort_by_key(|p| p.packet.dts);
    Ok(Ts { info, packets: program.packets.into(), origin })
}

pub(crate) struct Ts {
    info: MediaInfo,
    packets: VecDeque<DemuxedPacket>,
    origin: MediaTime,
}

impl Demuxer for Ts {
    fn info(&self) -> &MediaInfo { &self.info }
    fn origin(&self) -> MediaTime { self.origin }
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>> { Ok(self.packets.pop_front()) }
    fn seek_audio(&mut self, _: MediaTime) -> Result<()> { Ok(()) }
    fn seek_video(&mut self, _: MediaTime) -> Option<MediaTime> { None }
    fn video_keyframe_before(&self, _: MediaTime) -> Option<MediaTime> { None }
    fn disable(&mut self, track: TrackKind) { self.packets.retain(|p| p.track != track); }
}
