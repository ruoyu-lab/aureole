//! MP4 / MOV（含分片的 MP4）：打开时读一遍顶层的盒子，把 `moov` 和各个 `moof` 读进内存展开成样本表，
//! 样本的数据播放时按位置去读。

mod describe;
mod reader;
#[cfg(feature = "network")]
mod buffer;
#[cfg(feature = "network")]
pub(crate) mod sidx;
mod samples;
mod track;

use std::sync::Arc;
use std::time::Duration;

use self::reader::{BoxHeader, Reader, children, find};
use self::samples::{FragmentDefaults, append_fragment};
use self::track::{Track, TrackMedia, chpl, parse_trak, tx3g_text};
use super::{DemuxedPacket, Demuxer};
use crate::error::MediaError;
use crate::info::{Chapter, MediaInfo};
use crate::io::ByteSource;
use crate::packet::{Packet, SubtitleFraming, TrackKind};
use crate::time::MediaTime;

/// `moov`、`moof` 最多读多大进内存（坏文件声明一个巨大的盒子时不跟着分配）
const MAX_HEADER_BOX: u64 = 512 * 1024 * 1024;

/// 文件开头像不像 MP4：第一个盒子是 `ftyp`、`moov`、`free`、`skip`、`mdat`、`wide`、`pnot` 之一
pub(crate) fn probe(head: &[u8]) -> bool {
    head.len() >= 8 && matches!(&head[4..8], b"ftyp" | b"moov" | b"free" | b"skip" | b"mdat" | b"wide" | b"pnot" | b"styp")
}

/// 选中的一条轨道和读到哪
struct Selected {
    track: Arc<Track>,
    next: usize,
}

impl Selected {
    fn time(&self, value: i64) -> MediaTime {
        MediaTime::from_rational(value, self.track.timescale)
    }

    /// 下一个样本的解码时间（统一成纳秒，两条轨道比先后）
    fn next_dts(&self) -> Option<MediaTime> {
        (self.next < self.track.samples.len()).then(|| self.time(self.track.dts(self.next)))
    }
}

pub(crate) struct Mp4Demuxer {
    source: Arc<dyn ByteSource>,
    info: MediaInfo,
    video: Option<Selected>,
    /// 所有声音轨道（按 `info.audio_tracks` 的顺序），放的是第 `audio` 条
    audios: Vec<Selected>,
    audio: Option<usize>,
    /// 文字字幕轨（按 `info.subtitles` 的顺序）
    subtitles: Vec<Selected>,
}

/// 下一个包从哪条轨道读
#[derive(Clone, Copy)]
enum Which {
    Video,
    Audio,
    Subtitle(usize),
}

impl Mp4Demuxer {
    pub(crate) fn open(source: Arc<dyn ByteSource>) -> Result<Self, MediaError> {
        let len = source.len();
        let mut moov: Option<Vec<u8>> = None;
        let mut moofs: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut pos = 0u64;
        while pos + 8 <= len {
            let mut head = [0u8; 16];
            let n = (len - pos).min(16) as usize;
            source.read_exact_at(pos, &mut head[..n])?;
            let header = BoxHeader::parse(&head[..n])?;
            let size = header.size.unwrap_or(len - pos);
            if size < header.header_len || pos.saturating_add(size) > len {
                // 截断的文件：后面的不读了（常见于还在写的录像），已经有 moov 就照样放
                if moov.is_some() {
                    break;
                }
                return Err(MediaError::invalid(format!("顶层的盒子 {} 超出了文件末尾", header.kind)));
            }
            match &header.kind.0 {
                b"moov" | b"moof" => {
                    let body_len = size - header.header_len;
                    if body_len > MAX_HEADER_BOX {
                        return Err(MediaError::invalid(format!("{} 盒子太大（{body_len} 字节）", header.kind)));
                    }
                    let body = source.read_vec(pos + header.header_len, body_len as usize)?;
                    if header.kind.0 == *b"moov" {
                        moov = Some(body);
                    } else {
                        moofs.push((pos, body));
                    }
                }
                _ => {}
            }
            pos += size;
        }
        let moov = moov.ok_or_else(|| MediaError::invalid("没有 moov（影片的信息）"))?;
        Self::from_boxes(source, &moov, &moofs)
    }

    fn from_boxes(source: Arc<dyn ByteSource>, moov: &[u8], moofs: &[(u64, Vec<u8>)]) -> Result<Self, MediaError> {
        let mvhd = find(moov, b"mvhd")?.ok_or_else(|| MediaError::invalid("moov 缺少 mvhd"))?;
        let mut r = Reader::new(mvhd);
        let (version, _) = r.full_box()?;
        r.u32_or_u64(version)?;
        r.u32_or_u64(version)?;
        let movie_timescale = r.u32()?;
        let movie_duration = r.u32_or_u64(version)?;

        let mut tracks = Vec::new();
        for child in children(moov) {
            let (kind, body) = child?;
            if kind.0 == *b"trak" {
                tracks.push(parse_trak(body, movie_timescale)?);
            }
        }

        // 分片：trex 给默认值，每个 moof 里的样本接到对应轨道后面
        if !moofs.is_empty() {
            let mut defaults = Vec::new();
            if let Some(mvex) = find(moov, b"mvex")? {
                for child in children(mvex) {
                    let (kind, body) = child?;
                    if kind.0 == *b"trex" {
                        let mut r = Reader::new(body);
                        r.full_box()?;
                        let id = r.u32()?;
                        r.skip(4)?;
                        defaults.push((id, FragmentDefaults { duration: r.u32()?, size: r.u32()?, flags: r.u32()? }));
                    }
                }
            }
            for track in tracks.iter_mut().filter(|t| !matches!(t.media, TrackMedia::Other)) {
                let trex = defaults.iter().find(|(id, _)| *id == track.id).map(|(_, d)| *d).unwrap_or_default();
                let mut next_dts = track.samples.last().map_or(0, |s| s.dts.saturating_add(i64::from(s.duration)));
                for (offset, moof) in moofs {
                    append_fragment(moof, *offset, track.id, trex, &mut next_dts, &mut track.samples)?;
                }
            }
        }

        // 画面选第一条启用的、有样本的；声音轨道都要（多语言、评论音轨），先放第一条启用的；
        // 字幕轨都要（常常标着"不启用"：默认不显示，由用户选）。别的轨道引用成章节轨的文字轨道是章名，不当字幕
        let chapter_ids: Vec<u32> = tracks.iter().flat_map(|t| t.chapter_refs.iter().copied()).collect();
        let mut video = None;
        let mut audios = Vec::new();
        let mut subtitles = Vec::new();
        let mut chapter_track = None;
        for track in tracks {
            if track.samples.is_empty() {
                continue;
            }
            match &track.media {
                TrackMedia::Subtitle(_) if chapter_ids.contains(&track.id) => chapter_track = chapter_track.or(Some(track)),
                TrackMedia::Video(_) if video.is_none() && track.enabled => video = Some(Selected { track: Arc::new(track), next: 0 }),
                TrackMedia::Audio(_) => audios.push(Selected { track: Arc::new(track), next: 0 }),
                TrackMedia::Subtitle(_) => subtitles.push(Selected { track: Arc::new(track), next: 0 }),
                _ => {}
            }
        }
        let audio = audios.iter().position(|a| a.track.enabled).or((!audios.is_empty()).then_some(0));
        if video.is_none() && audio.is_none() {
            return Err(MediaError::NothingToPlay);
        }

        let mut info = MediaInfo::default();
        if let Some(v) = &video {
            let t = &v.track;
            let total: u64 = t.samples.iter().map(|s| u64::from(s.duration)).sum();
            let rate = (total > 0).then(|| t.samples.len() as f64 * f64::from(t.timescale) / total as f64);
            if let TrackMedia::Video(vi) = &t.media {
                let mut vi = vi.clone();
                vi.frame_rate = rate;
                info.video = Some(vi);
            }
        }
        info.audio_tracks = audios.iter().filter_map(|a| if let TrackMedia::Audio(ai) = &a.track.media { Some(ai.clone()) } else { None }).collect();
        info.audio_track = audio;
        info.subtitles = subtitles.iter().filter_map(|s| if let TrackMedia::Subtitle(t) = &s.track.media { Some(t.clone()) } else { None }).collect();
        info.duration = Self::duration(movie_timescale, movie_duration, video.as_ref(), audio.map(|i| &audios[i]));
        // 章节：章节轨（每个样本一章，开始的时间就是样本的显示时间），没有时看 Nero 的章节表
        info.chapters = match &chapter_track {
            Some(t) => Self::chapter_titles(&*source, t)?,
            None => match find(moov, b"udta")?.map(|udta| find(udta, b"chpl")).transpose()?.flatten() {
                Some(body) => chpl(body).unwrap_or_default(),
                None => Vec::new(),
            },
        };
        info.chapters.sort_by_key(|c| c.start);
        Ok(Self { source, info, video, audios, audio, subtitles })
    }

    /// 章节轨里的章：每个样本是一章的名字（和字幕一样的两字节长度加文字）
    fn chapter_titles(source: &dyn ByteSource, t: &Track) -> Result<Vec<Chapter>, MediaError> {
        let mut out = Vec::with_capacity(t.samples.len());
        for (i, sample) in t.samples.iter().enumerate() {
            let data = source.read_vec(sample.offset, (sample.size as usize).min(4096))?;
            let start = MediaTime::from_rational(t.pts(i), t.timescale).max(MediaTime::ZERO).to_duration();
            out.push(Chapter { start, title: tx3g_text(&data).map(|s| s.trim().to_string()).unwrap_or_default() });
        }
        Ok(out)
    }

    fn audio_selected(&self) -> Option<&Selected> {
        self.audios.get(self.audio?)
    }

    /// 显示时间不晚于 `target` 的最后一个关键帧；目标在第一个关键帧之前时是第一个
    fn keyframe_index(&self, target: MediaTime) -> Option<usize> {
        let s = self.video.as_ref()?;
        let t = &s.track;
        let goal = target.to_rational(t.timescale);
        let mut best: Option<usize> = None;
        for i in (0..t.samples.len()).filter(|&i| t.samples[i].sync) {
            if t.pts(i) <= goal {
                best = Some(i);
            } else if best.is_some() {
                break;
            }
        }
        Some(best.or_else(|| t.samples.iter().position(|s| s.sync)).unwrap_or(0))
    }

    /// 总时长：影片头写了就用它，否则取两条轨道里最后一个样本结束得最晚的
    fn duration(movie_timescale: u32, movie_duration: u64, video: Option<&Selected>, audio: Option<&Selected>) -> Option<Duration> {
        let end_of = |s: &Selected| -> MediaTime {
            let t = &s.track;
            let ends = (0..t.samples.len()).map(|i| t.pts(i).saturating_add(i64::from(t.samples[i].duration)));
            s.time(ends.max().unwrap_or(0))
        };
        let from_tracks = video.map(end_of).into_iter().chain(audio.map(end_of)).max();
        let declared = (movie_timescale > 0 && movie_duration > 0 && movie_duration != u64::from(u32::MAX))
            .then(|| MediaTime::from_rational(i64::try_from(movie_duration).unwrap_or(i64::MAX), movie_timescale));
        // 分片的文件影片头里常写零：按样本算
        declared.or(from_tracks).map(MediaTime::to_duration)
    }

    fn selected(&self, which: Which) -> Option<&Selected> {
        match which {
            Which::Video => self.video.as_ref(),
            Which::Audio => self.audio_selected(),
            Which::Subtitle(i) => self.subtitles.get(i),
        }
    }

    fn selected_mut(&mut self, which: Which) -> Option<&mut Selected> {
        match which {
            Which::Video => self.video.as_mut(),
            Which::Audio => self.audios.get_mut(self.audio?),
            Which::Subtitle(i) => self.subtitles.get_mut(i),
        }
    }

    /// 读 `which` 的下一个样本（不往后挪）。tx3g 的样本换成纯文字；空档返回 `Ok(None)`
    fn read(&self, which: Which) -> Result<Option<DemuxedPacket>, MediaError> {
        let Some(s) = self.selected(which) else { return Ok(None) };
        let i = s.next;
        let Some(sample) = s.track.samples.get(i) else { return Ok(None) };
        let mut data = self.source.read_vec(sample.offset, sample.size as usize)?;
        let track = match which {
            Which::Video => TrackKind::Video,
            Which::Audio => TrackKind::Audio,
            Which::Subtitle(n) => {
                if self.info.subtitles.get(n).is_some_and(|t| t.format == crate::SubtitleFormat::Srt) {
                    let Some(text) = tx3g_text(&data) else { return Ok(None) };
                    data = text.into_bytes();
                    TrackKind::Subtitle(n, SubtitleFraming::Native)
                } else {
                    TrackKind::Subtitle(n, SubtitleFraming::Mp4Vtt)
                }
            }
        };
        let packet = Packet {
            pts: s.time(s.track.pts(i)),
            dts: s.time(s.track.dts(i)),
            duration: s.time(i64::from(sample.duration)),
            keyframe: sample.sync,
            data: data.into(),
        };
        Ok(Some(DemuxedPacket { track, packet }))
    }

    /// 字幕轨挪到第一句结束得比 `target` 晚的（跳转以后从那里接着读）
    fn seek_subtitles(&mut self, target: MediaTime) {
        for s in &mut self.subtitles {
            let goal = target.to_rational(s.track.timescale);
            s.next = (0..s.track.samples.len()).find(|&i| s.track.pts(i).saturating_add(i64::from(s.track.samples[i].duration)) > goal).unwrap_or(s.track.samples.len());
        }
    }
}

impl Demuxer for Mp4Demuxer {
    #[cfg(feature = "network")]
    fn timeline(&self) -> Option<crate::network::Timeline> { self.cached_time() }

    #[cfg(feature = "network")]
    fn origin(&self) -> MediaTime {
        let Some(s) = self.video.as_ref().or_else(|| self.audio_selected()) else { return MediaTime::ZERO };
        let first = (0..s.track.samples.len().min(32)).map(|i| s.track.pts(i)).min().unwrap_or(0);
        s.time(first).max(MediaTime::ZERO)
    }

    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, MediaError> {
        loop {
            // 各条轨道按解码时间交替读，解码器两边都喂得上，字幕在它该出现的地方
            let mut next: Option<(MediaTime, Which)> = None;
            let candidates = [Which::Video, Which::Audio].into_iter().chain((0..self.subtitles.len()).map(Which::Subtitle));
            for which in candidates {
                if let Some(dts) = self.selected(which).and_then(Selected::next_dts)
                    && next.is_none_or(|(best, _)| dts < best)
                {
                    next = Some((dts, which));
                }
            }
            let Some((_, which)) = next else { return Ok(None) };
            let packet = self.read(which)?;
            if let Some(s) = self.selected_mut(which) {
                s.next += 1;
            }
            // 字幕的空档不交出去，接着读
            if packet.is_some() {
                return Ok(packet);
            }
        }
    }

    fn seek_video(&mut self, target: MediaTime) -> Option<MediaTime> {
        let i = self.keyframe_index(target)?;
        let s = self.video.as_mut()?;
        s.next = i;
        let at = s.time(s.track.pts(i));
        self.seek_subtitles(at);
        Some(at)
    }

    fn video_keyframe_before(&self, target: MediaTime) -> Option<MediaTime> {
        let i = self.keyframe_index(target)?;
        let s = self.video.as_ref()?;
        Some(s.time(s.track.pts(i)))
    }

    fn select_audio(&mut self, index: usize) -> Result<(), MediaError> {
        self.info.select_audio(index)?;
        self.audio = Some(index);
        Ok(())
    }

    fn disable(&mut self, track: TrackKind) {
        match track {
            TrackKind::Video => self.video = None,
            TrackKind::Audio => self.audio = None,
            TrackKind::Subtitle(..) => {}
        }
    }

    fn seek_audio(&mut self, target: MediaTime) -> Result<(), MediaError> {
        if self.video.is_none() {
            self.seek_subtitles(target);
        }
        let Some(s) = self.audio.and_then(|i| self.audios.get_mut(i)) else { return Ok(()) };
        let t = &s.track;
        let goal = target.to_rational(t.timescale);
        // 含着目标的那个包，再往前一个（AAC 这类的解码要前一个包垫着，解出来的开头才对；多出来的按时间扔掉）
        // 声音的样本按时间排着：二分找第一个结束得比目标晚的
        let (mut lo, mut hi) = (0usize, t.samples.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if t.pts(mid).saturating_add(i64::from(t.samples[mid].duration)) > goal {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        s.next = lo.saturating_sub(1);
        Ok(())
    }
}
