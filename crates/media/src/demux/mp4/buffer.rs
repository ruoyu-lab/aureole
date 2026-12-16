//! 把已缓存的完整样本换成时间区间。查原有的样本表，不为网络输入再建一份逐帧索引。

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use super::{Mp4Demuxer, Selected, Track};
use crate::MediaTime;
use crate::network::Timeline;

// B 帧的解码顺序和显示顺序可能不同。一次求出重排的边界，后续查询只需两次二分。
struct Index {
    track: Arc<Track>,
    first: i64,
    end: i64,
    min_offset: i64,
    max_offset: i64,
}

impl Index {
    fn new(selected: &Selected) -> Option<Self> {
        let track = &selected.track;
        let mut index = Self {
            track: track.clone(), first: i64::MAX, end: i64::MIN, min_offset: i64::MAX, max_offset: i64::MIN,
        };
        let mut prev = 0;
        for (i, s) in track.samples.iter().enumerate() {
            // 样本在文件中逆序时没有可二分的索引，只报告解码队列。
            if s.offset < prev { return None; }
            prev = s.offset.checked_add(u64::from(s.size))?;
            index.first = index.first.min(track.pts(i));
            index.end = index.end.max(track.pts(i).saturating_add(i64::from(s.duration)));
            index.min_offset = index.min_offset.min(i64::from(s.cts));
            index.max_offset = index.max_offset.max(i64::from(s.cts));
        }
        Some(index)
    }

    fn span(&self, bytes: &Range<u64>) -> Option<Range<Duration>> {
        let track = &self.track;
        let samples = &track.samples;
        let first = samples.partition_point(|s| s.offset < bytes.start);
        let past = samples.partition_point(|s| s.offset + u64::from(s.size) <= bytes.end);
        if first >= past { return None; }
        let time = |value| MediaTime::from_rational(value, track.timescale).to_duration();
        // 只有区间外的样本不会再影响这一段画面时才报告为已缓存。
        let start = if first == 0 { self.first } else { track.dts(first).saturating_add(self.max_offset) };
        let end = if past == samples.len() { self.end } else { track.dts(past).saturating_add(self.min_offset) };
        (start < end).then(|| time(start)..time(end))
    }
}

impl Mp4Demuxer {
    pub(super) fn cached_time(&self) -> Option<Timeline> {
        let video = match &self.video { Some(t) => Some(Index::new(t)?), None => None };
        let audio = match self.audio_selected() { Some(t) => Some(Index::new(t)?), None => None };
        Some(Box::new(move |ranges| {
            let at = |index: &Index| ranges.iter().filter_map(|bytes| index.span(bytes)).collect::<Vec<_>>();
            match (&video, &audio) {
                (Some(v), Some(a)) => overlap(&at(v), &at(a)),
                (Some(t), None) | (None, Some(t)) => at(t),
                _ => Vec::new(),
            }
        }))
    }
}

fn overlap(video: &[Range<Duration>], audio: &[Range<Duration>]) -> Vec<Range<Duration>> {
    let (mut v, mut a) = (0, 0);
    let mut out = Vec::new();
    while v < video.len() && a < audio.len() {
        let (picture, sound) = (&video[v], &audio[a]);
        let shared = picture.start.max(sound.start)..picture.end.min(sound.end);
        if !shared.is_empty() { out.push(shared); }
        if picture.end < sound.end { v += 1; } else { a += 1; }
    }
    out
}
