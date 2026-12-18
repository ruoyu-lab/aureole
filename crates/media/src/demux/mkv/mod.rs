//! Matroska（`.mkv`、`.mka`）和 WebM：EBML 写的树。段（Segment）里有 Info（时间单位、时长）、Tracks、Cues（跳转索引），
//! 然后一个个簇（Cluster：一个时间戳加一串块）。
//!
//! 读的时候不把簇整个读进来：一个元素一个元素往后走（簇的长度未知也能读，直播的 WebM 就是这样），块按文件里的顺序交出去。
//! 跳转用 Cues；没有 Cues 时第一次跳转扫一遍簇头建个索引，跳过去以后画面从下一个关键帧开始交。
//!
//! 换声音轨：声音和画面在同一串簇里，主读取位置不能退回去（画面会重来）。另开一个补读位置（[`CatchUp`]），
//! 从此刻所在的簇起只读新那条的块，补到主读取位置为止，再接着主读取位置往下读。

mod ebml;
mod tracks;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use self::ebml::{Header, UNKNOWN, children, float, header_at, uint};
use self::tracks::{Kind, Track};
use super::{DemuxedPacket, Demuxer};
use crate::error::MediaError;
use crate::info::{Chapter, MediaInfo};
use crate::io::ByteSource;
use crate::packet::{Packet, SubtitleFraming, TrackKind};
use crate::time::MediaTime;

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const INFO: u32 = 0x1549_A966;
const TRACKS: u32 = 0x1654_AE6B;
const CUES: u32 = 0x1C53_BB6B;
const CHAPTERS: u32 = 0x1043_A770;
const CLUSTER: u32 = 0x1F43_B675;
const TIMESTAMP: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;

pub(crate) fn probe(head: &[u8]) -> bool {
    head.starts_with(&EBML.to_be_bytes())
}

/// 要放的一条轨道
#[derive(Clone, Debug)]
struct Selected {
    number: u64,
    /// 每帧的时长（合包时一个块里的后几帧按它往后排）
    default_duration: MediaTime,
}

pub(crate) struct MkvDemuxer {
    source: Arc<dyn ByteSource>,
    info: MediaInfo,
    /// 时间单位（纳秒）：块和簇里的时间乘它
    scale: u64,
    /// 段的内容到哪结束
    segment_end: u64,
    first_cluster: u64,
    video: Option<Selected>,
    /// 所有声音轨道（按 `info.audio_tracks` 的顺序），放的是第 `audio` 条
    audios: Vec<Selected>,
    audio: Option<usize>,
    /// 字幕轨的编号与封包方式（按 `info.subtitles` 的顺序）
    subtitles: Vec<(u64, SubtitleFraming)>,
    /// 跳转索引：（时间，簇的位置），按时间排好。画面轨道的；没有画面时是声音的
    cues: Vec<(MediaTime, u64)>,
    /// 没有 Cues 时扫簇头建的索引
    scanned: bool,
    /// 读到哪了、当前簇的时间戳
    cursor: u64,
    cluster_time: i64,
    /// 一个块里合在一起的几帧：交出去之前排在这里
    pending: VecDeque<DemuxedPacket>,
    /// 跳转以后画面要等关键帧
    need_key: bool,
    /// 刚换了声音轨、还没定从哪补读
    switched: bool,
    /// 换声音轨以后的补读
    catch_up: Option<CatchUp>,
    /// 补读时不晚于那一刻开始的最后一包：等到下一包（或者补完）才知道它就是盖住那一刻的
    held: Option<DemuxedPacket>,
}

/// 换声音轨以后的补读：从此刻所在的簇读到换轨时主读取位置所在的地方，只交新那条声音轨的包，从盖住 `from` 的那包起
#[derive(Clone, Copy, Debug)]
struct CatchUp {
    cursor: u64,
    cluster_time: i64,
    /// 补到这里（换轨时主读取位置）为止
    until: u64,
    from: MediaTime,
}

impl MkvDemuxer {
    pub(crate) fn open(source: Arc<dyn ByteSource>) -> Result<Self, MediaError> {
        let end = source.len();
        let head = header_at(&*source, 0, end)?.filter(|h| h.id == EBML).ok_or(MediaError::UnknownFormat)?;
        let doc = source.read_vec(head.len, head.size.min(256) as usize)?;
        let doc_type = children(&doc).find(|(id, _)| *id == 0x4282).map(|(_, v)| ebml::string(v)).unwrap_or_default();
        if !matches!(doc_type.as_str(), "matroska" | "webm") {
            return Err(MediaError::UnknownFormat);
        }
        // 段
        let mut at = head.len.checked_add(head.size).ok_or_else(|| MediaError::invalid("Matroska 头部偏移溢出"))?;
        let segment = loop {
            let h = header_at(&*source, at, end)?.ok_or_else(|| MediaError::invalid("Matroska 里没有段"))?;
            if h.id == SEGMENT {
                break h;
            }
            at = at.checked_add(h.len).and_then(|v| v.checked_add(h.size)).ok_or_else(|| MediaError::invalid("Matroska 元素偏移溢出"))?;
        };
        let segment_start = at.checked_add(segment.len).ok_or_else(|| MediaError::invalid("Matroska 段偏移溢出"))?;
        let segment_end = if segment.size == UNKNOWN { end } else { segment_start.saturating_add(segment.size).min(end) };

        // 段里第一个簇之前的元素：Info、Tracks、SeekHead（找 Cues 在哪）、可能还有 Cues
        let (mut scale, mut duration, mut tracks, mut cues_at, mut chapters_at) = (1_000_000u64, None, Vec::new(), None, None);
        let (mut cues_body, mut chapters_body) = (None, None);
        let mut at = segment_start;
        let first_cluster = loop {
            let Some(h) = header_at(&*source, at, segment_end)? else { break segment_end };
            if h.id == CLUSTER {
                break at;
            }
            if h.size == UNKNOWN {
                return Err(MediaError::invalid("Matroska 的头部元素长度未知"));
            }
            let body_at = at.checked_add(h.len).ok_or_else(|| MediaError::invalid("Matroska 元素偏移溢出"))?;
            let body = |max: u64| source.read_vec(body_at, h.size.min(max) as usize);
            match h.id {
                INFO => {
                    for (id, v) in children(&body(1 << 20)?) {
                        match id {
                            0x2AD7B1 => scale = uint(v).max(1),
                            0x4489 => duration = Some(float(v)),
                            _ => {}
                        }
                    }
                }
                TRACKS => tracks = tracks::parse(&body(16 << 20)?),
                SEEK_HEAD => {
                    let b = body(1 << 20)?;
                    cues_at = seek_head(&b, CUES).and_then(|p| segment_start.checked_add(p));
                    chapters_at = seek_head(&b, CHAPTERS).and_then(|p| segment_start.checked_add(p));
                }
                CUES => cues_body = Some(body(64 << 20)?),
                CHAPTERS => chapters_body = Some(body(4 << 20)?),
                _ => {}
            }
            at = body_at.checked_add(h.size).ok_or_else(|| MediaError::invalid("Matroska 元素偏移溢出"))?;
        };
        if cues_body.is_none()
            && let Some(at) = cues_at
            && let Some(h) = header_at(&*source, at, segment_end)?.filter(|h| h.id == CUES && h.size != UNKNOWN)
            && let Some(body_at) = at.checked_add(h.len)
        {
            cues_body = Some(source.read_vec(body_at, h.size.min(64 << 20) as usize)?);
        }
        // 章节一般在簇前面；写在文件末尾的按 SeekHead 找
        if chapters_body.is_none()
            && let Some(at) = chapters_at
            && let Some(h) = header_at(&*source, at, segment_end)?.filter(|h| h.id == CHAPTERS && h.size != UNKNOWN)
            && let Some(body_at) = at.checked_add(h.len)
        {
            chapters_body = Some(source.read_vec(body_at, h.size.min(4 << 20) as usize)?);
        }

        let mut info = MediaInfo {
            duration: duration.map(|d| Duration::from_nanos((d * scale as f64).max(0.0) as u64)),
            ..MediaInfo::default()
        };
        let pick = |kind: Kind| tracks.iter().filter(|t| t.kind == kind && t.enabled && !t.encoded).max_by_key(|t| t.default);
        let selected = |t: &Track| Selected { number: t.number, default_duration: MediaTime::from_nanos(t.default_duration.min(i64::MAX as u64) as i64) };
        let video = pick(Kind::Video).and_then(|t| Some((selected(t), t.video_info()?)));
        // 声音轨道都要（多语言、评论音轨），先放标了默认的（都没标时第一条）
        let audios: Vec<(Selected, crate::info::AudioTrackInfo, bool)> =
            tracks.iter().filter(|t| t.kind == Kind::Audio && t.enabled && !t.encoded).filter_map(|t| Some((selected(t), t.audio_info()?, t.default))).collect();
        let audio = audios.iter().position(|(_, _, default)| *default).or((!audios.is_empty()).then_some(0));
        info.video = video.as_ref().map(|(_, v)| v.clone());
        info.audio_tracks = audios.iter().map(|(_, a, _)| a.clone()).collect();
        info.audio_track = audio;
        info.chapters = chapters_body.map(|b| parse_chapters(&b)).unwrap_or_default();
        let subtitles: Vec<_> = tracks.iter().filter(|t| t.kind == Kind::Subtitle && !t.encoded).filter_map(|t| {
            let framing = match t.codec_id.as_str() {
                "S_TEXT/WEBVTT" => SubtitleFraming::MatroskaVtt,
                id if id.starts_with("D_WEBVTT/") => SubtitleFraming::WebmVtt,
                _ => SubtitleFraming::Native,
            };
            Some(((t.number, framing), t.subtitle_info()?))
        }).collect();
        info.subtitles = subtitles.iter().map(|(_, s)| s.clone()).collect();
        if info.video.is_none() && info.audio_tracks.is_empty() {
            return Err(MediaError::NothingToPlay);
        }
        let index_track = video.as_ref().map(|(s, _)| s.number).or(audio.map(|i| audios[i].0.number));
        let cues = cues_body.map(|b| parse_cues(&b, index_track, scale, segment_start)).unwrap_or_default();
        Ok(Self {
            source,
            info,
            scale,
            segment_end,
            first_cluster,
            video: video.map(|(s, _)| s),
            audios: audios.into_iter().map(|(s, _, _)| s).collect(),
            audio,
            subtitles: subtitles.into_iter().map(|(n, _)| n).collect(),
            scanned: !cues.is_empty(),
            cues,
            cursor: first_cluster,
            cluster_time: 0,
            pending: VecDeque::new(),
            need_key: false,
            switched: false,
            catch_up: None,
            held: None,
        })
    }

    fn time(&self, ticks: i64) -> MediaTime {
        MediaTime::from_nanos(ticks.saturating_mul(self.scale.min(i64::MAX as u64) as i64))
    }

    /// 没有 Cues：扫一遍簇头（只读头和簇的时间戳），建索引
    fn scan_clusters(&mut self) {
        self.scanned = true;
        let mut at = self.first_cluster;
        while let Ok(Some(h)) = header_at(&*self.source, at, self.segment_end) {
            let Some(body_at) = at.checked_add(h.len) else { break };
            if h.id == CLUSTER {
                // 簇的第一个子元素一般就是时间戳
                let avail = self.segment_end.saturating_sub(body_at).min(16) as usize;
                if let Ok(head) = self.source.read_vec(body_at, avail)
                    && let Some(t) = ebml::header(&head).filter(|t| t.id == TIMESTAMP)
                    && let Some(slice) = head.get(t.len as usize..t.len.saturating_add(t.size).min(head.len() as u64) as usize)
                {
                    let v = uint(slice);
                    self.cues.push((self.time(v as i64), at));
                }
            }
            if h.size == UNKNOWN {
                // 长度未知的簇：扫不过去，到此为止
                break;
            }
            let Some(next) = body_at.checked_add(h.size) else { break };
            at = next;
        }
    }

    /// 跳到时间不晚于 `target` 的那个索引点的簇；返回它的时间
    fn jump(&mut self, target: MediaTime) -> MediaTime {
        if !self.scanned {
            self.scan_clusters();
        }
        let i = self.cues.partition_point(|(t, _)| *t <= target);
        let (time, at) = if i == 0 { (MediaTime::ZERO, self.first_cluster) } else { self.cues[i - 1] };
        self.cursor = at;
        self.cluster_time = 0;
        self.pending.clear();
        self.need_key = self.video.is_some();
        self.switched = false;
        self.catch_up = None;
        self.held = None;
        time
    }

    /// 时间不晚于 `target` 的那个索引点的簇的位置（不挪读取位置）。没有索引（长度未知的簇，比如直播）时 `None`：
    /// 不从头重读
    fn cluster_before(&mut self, target: MediaTime) -> Option<u64> {
        if !self.scanned {
            self.scan_clusters();
        }
        if self.cues.is_empty() {
            return None;
        }
        let i = self.cues.partition_point(|(t, _)| *t <= target);
        Some(if i == 0 { self.first_cluster } else { self.cues[i - 1].1 })
    }

    /// 读读取位置上的一个元素，往后挪；块拆成的包排进 `pending`。读完了返回 `false`
    fn element(&mut self, audio_from: Option<MediaTime>) -> Result<bool, MediaError> {
        let Some(h): Option<Header> = header_at(&*self.source, self.cursor, self.segment_end)? else { return Ok(false) };
        let body_at = self.cursor.checked_add(h.len).ok_or_else(|| MediaError::invalid("Matroska 元素偏移溢出"))?;
        match h.id {
            // 进到簇里：接着读它的子元素
            CLUSTER => {
                self.cluster_time = 0;
                self.cursor = body_at;
                return Ok(true);
            }
            _ if h.size == UNKNOWN => return Err(MediaError::invalid("Matroska 里有长度未知的元素")),
            TIMESTAMP => self.cluster_time = uint(&self.source.read_vec(body_at, h.size.min(8) as usize)?) as i64,
            SIMPLE_BLOCK => {
                let size = usize::try_from(h.size).map_err(|_| MediaError::invalid("Matroska 块长度超限"))?;
                let b = self.source.read_vec(body_at, size)?;
                if self.block(&b, None, None, &[], audio_from).is_none() {
                    tracing::warn!("Matroska 在 {} 处的块坏了，跳过", self.cursor);
                }
            }
            BLOCK_GROUP => {
                let size = usize::try_from(h.size).map_err(|_| MediaError::invalid("Matroska 块组长度超限"))?;
                let g = self.source.read_vec(body_at, size)?;
                let (mut block, mut duration, mut referenced) = (None, None, false);
                let mut additions = &[][..];
                for (id, v) in children(&g) {
                    match id {
                        0xA1 => block = Some(v),
                        0x75A1 => additions = v,
                        0x9B => duration = Some(uint(v)),
                        0xFB => referenced = true,
                        _ => {}
                    }
                }
                if let Some(b) = block
                    && self.block(b, Some(!referenced), duration, additions, audio_from).is_none()
                {
                    tracing::warn!("Matroska 在 {} 处的块坏了，跳过", self.cursor);
                }
            }
            // 别的（Cues、Tags、附件、簇里的位置信息……）跳过
            _ => {}
        }
        self.cursor = body_at.checked_add(h.size).ok_or_else(|| MediaError::invalid("Matroska 元素偏移溢出"))?;
        Ok(true)
    }

    /// 一个块（SimpleBlock 或者 BlockGroup 里的 Block）拆成包
    /// 补读时（`audio_from` 是 `Some`）只交声音轨，从盖住那一刻的那包起（块里不一定写了时长，按开始的时间判断）
    fn block(&mut self, b: &[u8], keyframe_hint: Option<bool>, duration: Option<u64>, additions: &[u8], audio_from: Option<MediaTime>) -> Option<()> {
        let (track, n) = ebml::vint(b, false)?;
        let rel = i16::from_be_bytes([*b.get(n)?, *b.get(n + 1)?]);
        let flags = *b.get(n + 2)?;
        let (kind, selected) = match (&self.video, self.audio.and_then(|i| self.audios.get(i))) {
            (Some(v), _) if v.number == track => (TrackKind::Video, v.clone()),
            (_, Some(a)) if a.number == track => (TrackKind::Audio, a.clone()),
            _ => match self.subtitles.iter().position(|(n, _)| *n == track) {
                Some(i) => (TrackKind::Subtitle(i, self.subtitles[i].1), Selected { number: track, default_duration: MediaTime::ZERO }),
                None => return Some(()),
            },
        };
        if audio_from.is_some() && kind != TrackKind::Audio {
            return Some(());
        }
        let keyframe = keyframe_hint.unwrap_or(flags & 0x80 != 0);
        if kind == TrackKind::Video {
            if self.need_key && !keyframe {
                return Some(());
            }
            self.need_key = false;
        }
        let frames = lace(b.get(n + 3..)?, (flags >> 1) & 3)?;
        let pts = self.time(self.cluster_time.saturating_add(i64::from(rel)));
        let count = frames.len() as i64;
        let per = match duration {
            Some(d) if count > 0 => MediaTime::from_nanos(self.time(d as i64).as_nanos() / count),
            _ => selected.default_duration,
        };
        for (i, data) in frames.into_iter().enumerate() {
            let t = pts + MediaTime::from_nanos(per.as_nanos().saturating_mul(i as i64));
            let data = if matches!(kind, TrackKind::Subtitle(_, SubtitleFraming::MatroskaVtt)) {
                let settings = vtt_settings(additions);
                [settings, b"\n", data].concat().into()
            } else { data.into() };
            let packet = Packet { pts: t, dts: t, duration: per, keyframe: keyframe || kind == TrackKind::Audio, data };
            if let Some(from) = audio_from {
                if t <= from {
                    self.held = Some(DemuxedPacket { track: kind, packet });
                    continue;
                }
                self.pending.extend(self.held.take());
            }
            self.pending.push_back(DemuxedPacket { track: kind, packet });
        }
        Some(())
    }
}

/// Matroska 把 WebVTT 的位置设置存在编号 1 的 BlockAdditional 的第一行。
fn vtt_settings(additions: &[u8]) -> &[u8] {
    for (_, more) in children(additions).filter(|(id, _)| *id == 0xA6) {
        let mut id = 1;
        let mut data = None;
        for (tag, value) in children(more) {
            match tag {
                0xEE => id = uint(value),
                0xA5 => data = Some(value),
                _ => {}
            }
        }
        if id == 1 && let Some(data) = data { return data.split(|&b| b == b'\n').next().unwrap_or_default(); }
    }
    &[]
}

/// SeekHead 里元素 `target` 的位置（相对段的开头）
fn seek_head(b: &[u8], target: u32) -> Option<u64> {
    children(b).filter(|(id, _)| *id == 0x4DBB).find_map(|(_, seek)| {
        let (mut id, mut pos) = (None, None);
        for (k, v) in children(seek) {
            match k {
                0x53AB => id = Some(uint(v) as u32),
                0x53AC => pos = Some(uint(v)),
                _ => {}
            }
        }
        (id == Some(target)).then_some(pos).flatten()
    })
}

/// Chapters：用标了默认的那一版（都没标时第一版），里面最上一层的章（不隐藏的），名字取第一个显示的写法。
/// 时间是纳秒，不跟着段的时间单位
fn parse_chapters(b: &[u8]) -> Vec<Chapter> {
    let editions: Vec<&[u8]> = children(b).filter(|(id, _)| *id == 0x45B9).map(|(_, e)| e).collect();
    let is_default = |e: &[u8]| children(e).any(|(id, v)| id == 0x45DB && uint(v) != 0);
    let Some(edition) = editions.iter().find(|e| is_default(e)).or(editions.first()) else { return Vec::new() };
    let mut out: Vec<Chapter> = children(edition)
        .filter(|(id, _)| *id == 0xB6)
        .filter_map(|(_, atom)| {
            let (mut start, mut title, mut hidden, mut enabled) = (None, String::new(), false, true);
            for (id, v) in children(atom) {
                match id {
                    0x91 => start = Some(uint(v)),
                    0x98 => hidden = uint(v) != 0,
                    0x4598 => enabled = uint(v) != 0,
                    0x80 if title.is_empty() => {
                        title = children(v).find(|(k, _)| *k == 0x85).map(|(_, s)| ebml::string(s)).unwrap_or_default();
                    }
                    _ => {}
                }
            }
            (!hidden && enabled).then_some(Chapter { start: Duration::from_nanos(start?), title: title.trim().to_string() })
        })
        .collect();
    out.sort_by_key(|c| c.start);
    out
}

/// Cues：每个点的时间和簇的位置（只要 `track` 的）
fn parse_cues(b: &[u8], track: Option<u64>, scale: u64, segment_start: u64) -> Vec<(MediaTime, u64)> {
    let mut out: Vec<(MediaTime, u64)> = children(b)
        .filter(|(id, _)| *id == 0xBB)
        .filter_map(|(_, point)| {
            let mut time = None;
            let mut at = None;
            for (id, v) in children(point) {
                match id {
                    0xB3 => time = Some(uint(v)),
                    0xB7 => {
                        let (mut t, mut pos) = (None, None);
                        for (k, x) in children(v) {
                            match k {
                                0xF7 => t = Some(uint(x)),
                                0xF1 => pos = Some(uint(x)),
                                _ => {}
                            }
                        }
                        if at.is_none() && (track.is_none() || t == track) {
                            at = pos;
                        }
                    }
                    _ => {}
                }
            }
            Some((MediaTime::from_nanos(time?.saturating_mul(scale).min(i64::MAX as u64) as i64), segment_start.checked_add(at?)?))
        })
        .collect();
    out.sort_by_key(|(t, _)| *t);
    out
}

/// 一个块里合在一起的几帧（lacing）：0 没合、1 Xiph 写法、2 等长、3 EBML 写法
fn lace(b: &[u8], mode: u8) -> Option<Vec<&[u8]>> {
    if mode == 0 {
        return Some(vec![b]);
    }
    let count = usize::from(*b.first()?) + 1;
    let mut at = 1usize;
    let mut sizes = Vec::with_capacity(count);
    match mode {
        1 => {
            for _ in 0..count - 1 {
                let mut size = 0usize;
                loop {
                    let x = *b.get(at)?;
                    at = at.checked_add(1)?;
                    size = size.checked_add(usize::from(x))?;
                    if x != 255 {
                        break;
                    }
                }
                sizes.push(size);
            }
        }
        3 => {
            let (first, n) = ebml::vint(b.get(at..)?, false)?;
            at = at.checked_add(n)?;
            sizes.push(usize::try_from(first).ok()?);
            for _ in 1..count - 1 {
                let (raw, n) = ebml::vint(b.get(at..)?, false)?;
                at = at.checked_add(n)?;
                // 后面的是和前一个的差，有符号（减去一半的范围）
                let delta = i64::try_from(raw).ok()?.checked_sub((1i64 << (7 * n - 1)) - 1)?;
                let prev = i64::try_from(*sizes.last()?).ok()?;
                sizes.push(usize::try_from(prev.checked_add(delta)?).ok()?);
            }
        }
        _ => {
            let each = b.len().checked_sub(1)? / count;
            sizes = vec![each; count - 1];
        }
    }
    let used = sizes.iter().try_fold(0usize, |acc, &s| acc.checked_add(s))?;
    let last = b.len().checked_sub(at.checked_add(used)?)?;
    sizes.push(last);
    let mut frames = Vec::with_capacity(count);
    for size in sizes {
        let end = at.checked_add(size)?;
        frames.push(b.get(at..end)?);
        at = end;
    }
    Some(frames)
}

impl Demuxer for MkvDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, MediaError> {
        loop {
            if let Some(p) = self.pending.pop_front() {
                return Ok(Some(p));
            }
            if let Some(c) = self.catch_up {
                // 补读：借用读取位置读一个元素，再换回来
                let (cursor, cluster_time) = (self.cursor, self.cluster_time);
                (self.cursor, self.cluster_time) = (c.cursor, c.cluster_time);
                let more = self.element(Some(c.from));
                let (read, time) = (self.cursor, self.cluster_time);
                (self.cursor, self.cluster_time) = (cursor, cluster_time);
                self.catch_up = match more {
                    Ok(true) if read < c.until => Some(CatchUp { cursor: read, cluster_time: time, ..c }),
                    // 补完了：扣着的那包是补读的最后一包
                    _ => {
                        self.pending.extend(self.held.take());
                        None
                    }
                };
                more?;
                continue;
            }
            if !self.element(None)? {
                return Ok(None);
            }
        }
    }

    fn seek_video(&mut self, target: MediaTime) -> Option<MediaTime> {
        self.video.as_ref()?;
        Some(self.jump(target))
    }

    fn video_keyframe_before(&self, target: MediaTime) -> Option<MediaTime> {
        self.video.as_ref()?;
        if !self.scanned {
            return None;
        }
        let i = self.cues.partition_point(|(t, _)| *t <= target);
        Some(if i == 0 { MediaTime::ZERO } else { self.cues[i - 1].0 })
    }

    fn seek_audio(&mut self, target: MediaTime) -> Result<(), MediaError> {
        if self.video.is_none() {
            self.jump(target);
        } else if std::mem::take(&mut self.switched) {
            // 刚换了声音轨：从此刻所在的簇补读新那条，补到现在读到的地方
            self.catch_up = self.cluster_before(target).filter(|at| *at < self.cursor).map(|cursor| CatchUp { cursor, cluster_time: 0, until: self.cursor, from: target });
        }
        // 别的时候画面和声音在同一串簇里，已经跟着画面跳过了
        Ok(())
    }

    fn select_audio(&mut self, index: usize) -> Result<(), MediaError> {
        self.info.select_audio(index)?;
        self.audio = Some(index);
        self.switched = true;
        self.catch_up = None;
        self.held = None;
        // 一个块里合在一起、还没交出去的几包是原来那条的
        self.pending.retain(|p| p.track != TrackKind::Audio);
        Ok(())
    }

    fn disable(&mut self, track: TrackKind) {
        match track {
            TrackKind::Video => self.video = None,
            TrackKind::Audio => self.audio = None,
            TrackKind::Subtitle(..) => {}
        }
    }
}
