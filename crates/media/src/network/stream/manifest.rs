//! 清单统一成绝对媒体时间轴。下载、选档、跳转只依赖这个模型。

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;
use reqwest::Url;

use crate::{MediaError, Variant};
use super::Result;

pub(super) const MAX_SEGMENTS: usize = 100_000;
pub(super) const MAX_TRACKS: usize = 128;

pub(super) fn bad(why: &str) -> MediaError { MediaError::invalid(format!("分段清单：{why}")) }

pub(super) fn seconds(s: &str) -> Result<Duration> {
    let n = s.trim().parse::<f64>().map_err(|_| bad("无效的时间"))?;
    Duration::try_from_secs_f64(n).map_err(|_| bad("时间越界"))
}

pub(super) fn timestamp(s: &str) -> Result<i128> {
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
        .map(|v| v.unix_timestamp_nanos()).map_err(|_| bad("日期时间格式不正确"))
}

pub(super) fn resolve(base: &Url, path: &str) -> Result<Url> {
    if path.len() > 8192 { return Err(bad("资源地址过长")); }
    let mut url = base.join(path.trim()).map_err(|_| bad("无法解析资源地址"))?;
    if url.as_str().len() > 8192 { return Err(bad("资源地址过长")); }
    url.set_fragment(None);
    Ok(url)
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Resource {
    pub url: Url,
    pub range: Option<Range<u64>>,
}

impl Resource {
    pub fn new(url: Url) -> Self { Self { url, range: None } }
}

#[derive(Clone)]
pub(super) struct Encryption {
    pub key: Url,
    pub iv: [u8; 16],
}

#[derive(Clone)]
pub(super) struct Init {
    pub resource: Resource,
    pub encryption: Option<Encryption>,
}

#[derive(Clone)]
pub(super) struct Segment {
    pub resource: Resource,
    pub init: Option<Arc<Init>>,
    pub encryption: Option<Encryption>,
    pub number: u64,
    pub start: Duration,
    pub duration: Duration,
    pub wall_time: Option<i128>,
    pub discontinuity: bool,
    pub gap: bool,
}

impl Segment {
    pub fn end(&self) -> Duration { self.start.saturating_add(self.duration) }
}

pub(super) struct SegmentIndex {
    pub resource: Resource,
    pub init: Option<Arc<Init>>,
    pub period: Duration,
    pub offset: Duration,
}

#[derive(Default)]
pub(super) struct Track {
    pub indexes: Vec<SegmentIndex>,
    pub id: String,
    pub description: Variant,
    pub playlist: Option<Url>,
    pub group: Option<String>,
    pub language: Option<String>,
    pub segments: Vec<Segment>,
}

impl Track {
    pub fn index(&self, at: Duration) -> usize {
        self.segments.partition_point(|s| s.end() <= at)
    }

    pub fn window(&self) -> Result<Range<Duration>> {
        let first = self.segments.iter().find(|s| !s.gap).ok_or_else(|| bad("没有已发布的完整分段"))?;
        let last = self.segments.iter().rfind(|s| !s.gap).unwrap_or(first);
        Ok(first.start..last.end())
    }

    pub fn check(&self) -> Result<()> {
        if self.segments.len() > MAX_SEGMENTS || self.segments.iter().any(|s| s.duration.is_zero() || s.end().as_nanos() > i64::MAX as u128)
            || self.segments.windows(2).any(|p| p[0].start >= p[1].start || p[0].end() > p[1].end())
        {
            return Err(bad("分段数量、长度或时间顺序不正确"));
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Catalog {
    pub main: Vec<Track>,
    pub audio: Vec<Track>,
    pub refresh: Option<Duration>,
    pub delay: Duration,
    pub duration: Option<Duration>,
}

impl Catalog {
    pub fn validate(&mut self) -> Result<()> {
        if self.main.is_empty() || self.main.len() + self.audio.len() > MAX_TRACKS {
            return Err(bad("没有可用的档位或轨道过多"));
        }
        for track in self.main.iter().chain(&self.audio) { track.check()?; }
        self.main.sort_by_key(|v| v.description.bitrate);
        Ok(())
    }

    pub fn variants(&self) -> Arc<[Variant]> {
        self.main.iter().map(|v| v.description.clone()).collect()
    }

    pub fn audio_for(&self, variant: usize) -> impl Iterator<Item = usize> + '_ {
        let group = &self.main[variant].group;
        self.audio.iter().enumerate().filter_map(move |(i, a)| (a.group == *group).then_some(i))
    }

    pub fn window(&self, variant: usize, audio: Option<usize>, delay: Option<Duration>) -> Result<Window> {
        let track = &self.main[variant];
        let mut range = track.window()?;
        // 两条直播清单可能在不同的时刻发布。只向外公开声音也已就绪的完整主分段。
        if self.refresh.is_some() && let Some(i) = audio {
            let sound = self.audio[i].window()?;
            let first = track.index(sound.start);
            let last = track.index(sound.end);
            let ready = track.segments.get(first..last).ok_or_else(|| bad("直播音视频时间不重叠"))?;
            let start = ready.iter().find(|s| !s.gap).ok_or_else(|| bad("直播音视频没有共同的完整分段"))?;
            let end = ready.iter().rfind(|s| !s.gap).unwrap_or(start);
            range = start.start..end.end();
        }
        let live_target = self.refresh.map(|_| {
            let at = range.end.saturating_sub(delay.unwrap_or(self.delay)).max(range.start);
            let ready = &track.segments[..track.index(range.end)];
            let index = ready.partition_point(|s| s.start <= at);
            ready[..index].iter().rfind(|s| !s.gap).map_or(range.start, |s| s.start)
        });
        let duration = if live_target.is_some() { None } else {
            range.end = self.duration.unwrap_or(range.end).max(range.start);
            Some(range.end)
        };
        Ok(Window { range, live_target, duration })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Window {
    pub range: Range<Duration>,
    pub live_target: Option<Duration>,
    pub duration: Option<Duration>,
}

impl Window {
    pub fn apply(&self, info: &mut crate::SourceInfo) {
        info.is_live = self.live_target.is_some();
        info.duration = self.duration;
        info.seekable = Some(std::iter::once(self.range.clone()).collect());
        if let Some(stream) = &mut info.stream { stream.live_target = self.live_target; }
    }
}
