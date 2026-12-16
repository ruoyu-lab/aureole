//! 用容器的时间索引和解码队列的时间戳计算缓冲区间。字节缓存可能包含文件尾的索引，不能按下载百分比换算进度。
//! 播放意图与预卷独立，断流期间仍能暂停，恢复时复用原时钟和输出队列。

use std::ops::Range;
use std::time::{Duration, Instant};

use super::{AUDIO_AHEAD, Event, Session, VIDEO_AHEAD};
use crate::{BufferPolicy, MediaTime};

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Buffered {
    pub waiting: bool,
    pub ranges: Vec<Range<Duration>>,
}

pub(super) struct Buffering {
    policy: BufferPolicy,
    pub pending: bool,
    opening: bool,
    stalled: Option<Instant>,
    extra: Duration,
    last: Buffered,
    report: Option<Instant>,
}

impl Buffering {
    pub fn new(policy: BufferPolicy) -> Self {
        Self { policy, pending: false, opening: true, stalled: None, extra: Duration::ZERO, last: Buffered::default(), report: None }
    }

    fn underrun(&mut self) {
        self.extra = match self.stalled {
            Some(t) if t.elapsed() < Duration::from_secs(10) => self.extra.saturating_add(Duration::from_millis(75)).min(Duration::from_millis(300)),
            _ => Duration::ZERO,
        };
        self.stalled = Some(Instant::now());
    }

    fn target(&self) -> Duration {
        if self.stalled.is_some() { self.policy.resume.saturating_add(self.extra) } else { self.policy.startup }
    }
}

impl Session {
    /// 队列自身的水位优先，避免在高帧率、极小区间或只有一条轨尚有内容时无限等待。
    pub(super) fn stream_ready(&self, buffer: &Buffering) -> bool {
        let target = buffer.target();
        let position = self.shared.clock.time_at(super::host_now());
        let video = !self.info.has_video() || self.shared.video.len() >= VIDEO_AHEAD
            || self.video_end > position && self.video_end - position >= MediaTime::from(target).scale(self.rate);
        let audio = !self.info.has_audio() || if self.audio_failed {
            self.silent_audio_end > position && self.silent_audio_end - position >= MediaTime::from_secs_f64(target.as_secs_f64().min(AUDIO_AHEAD))
        } else {
            self.audio.as_ref().is_some_and(|a| {
                let secs = a.buffered_secs();
                secs > 0.0 && secs >= target.as_secs_f64().min(AUDIO_AHEAD)
            })
        };
        video && audio
    }

    fn playable_end(&self) -> MediaTime {
        let audio = self.audio.as_ref().map_or(self.silent_audio_end, |a| a.next_time);
        if self.eof {
            self.video_end.max(audio)
        } else if self.info.has_audio() && self.info.has_video() && !self.audio_failed {
            if self.full() { self.video_end.max(audio) } else { self.video_end.min(audio) }
        } else if self.info.has_video() {
            self.video_end
        } else {
            audio
        }
    }

    pub(super) fn check_underrun(&mut self, position: MediaTime) {
        if !self.playing || self.preroll || self.eof || !self.buffer.as_ref().is_some_and(|b| b.pending) { return; }
        let end = self.playable_end();
        if end > position || self.full() { return; }
        if let Some(a) = &self.audio { a.shared.set_playing(false); }
        let at = if end == MediaTime::MIN { position } else { end };
        self.shared.clock.start_host(self.bounds.clamp(at), super::host_now(), false);
        self.shared.counters.rebuffer();
        if let Some(buffer) = &mut self.buffer { buffer.underrun(); }
        self.begin_preroll();
        self.shared.request_redraw();
    }

    pub(super) fn report_buffer(&mut self) {
        let Some(buffer) = &self.buffer else {
            // 本地源没有网络缓冲事件，只发布解码队列的末端。
            self.shared.counters.buffer_until(self.playable_end().min(self.bounds.end));
            return;
        };
        let opening = buffer.opening && !self.ready();
        let waiting = opening || self.preroll || self.seek_landing;
        if waiting == buffer.last.waiting && buffer.report.is_some_and(|t| t.elapsed() < Duration::from_millis(100)) { return; }
        let from = self.shared.clock.time_at(super::host_now()).to_duration();
        let end = self.playable_end().min(self.bounds.end).to_duration();
        let mut ranges = self.source.buffered_ranges();
        if from < end { ranges.push(from..end); }
        let mut start = self.bounds.start.to_duration();
        let mut limit = self.bounds.end.to_duration();
        if self.info.is_live && let Some(window) = self.info.seekable.as_ref().and_then(|r| r.first()) {
            start = start.max(window.start);
            limit = limit.min(window.end);
        }
        for r in &mut ranges {
            r.start = r.start.max(start);
            r.end = r.end.min(limit);
        }
        ranges.retain(|r| !r.is_empty());
        ranges.sort_unstable_by_key(|r| r.start);
        ranges.dedup_by(|next, prev| {
            if next.start > prev.end { return false; }
            prev.end = prev.end.max(next.end);
            true
        });
        let until = ranges.iter().find(|r| r.contains(&from)).map_or(from, |r| r.end);
        self.shared.counters.buffer_until(until.into());
        let next = Buffered { waiting, ranges };
        if let Some(buffer) = &mut self.buffer {
            buffer.opening = opening;
            let first = buffer.report.replace(Instant::now()).is_none();
            if first || next != buffer.last {
                buffer.last = next.clone();
                (self.notify)(Event::Buffer(next));
            }
        }
    }

    pub(super) fn reset_buffer(&mut self) {
        self.shared.counters.buffer_until(MediaTime::ZERO);
        if let Some(buffer) = &mut self.buffer {
            buffer.opening = true;
            buffer.stalled = None;
            buffer.pending = false;
            buffer.report = None;
        }
    }
}
