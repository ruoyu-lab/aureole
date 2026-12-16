//! 先以 timescale 的整数刻度展开，再换算到媒体时间。长时间运行的直播只展开活动窗口。
use std::time::Duration;

use super::{Node, Result, attr_num, bad, children};
use super::super::manifest::MAX_SEGMENTS;

#[derive(Clone, Copy)]
pub(super) struct Timing {
    pub scale: u64,
    pub offset: u64,
    pub number: u64,
    pub period: Duration,
    pub length: Option<Duration>,
    pub available: Option<Duration>,
    pub depth: Option<Duration>,
}

pub(super) struct Point {
    pub number: u64,
    pub tick: u64,
    pub start: Duration,
    pub duration: Duration,
}

impl Timing {
    fn ticks(&self, time: Duration) -> u64 {
        (time.as_nanos().saturating_mul(u128::from(self.scale)) / 1_000_000_000).min(u128::from(u64::MAX)) as u64
    }

    fn time(&self, tick: u64) -> Result<Duration> {
        let ns = u128::from(tick.saturating_sub(self.offset)) * 1_000_000_000 / u128::from(self.scale);
        let delta = Duration::from_nanos(u64::try_from(ns).map_err(|_| bad("DASH 时间越界"))?);
        Ok(self.period.saturating_add(self.length.map_or(delta, |len| len.min(delta))))
    }

    fn until(&self) -> Option<u64> {
        self.length.or(self.available).map(|d| self.offset.saturating_add(self.ticks(d)))
    }

    fn append(&self, out: &mut Vec<Point>, tick: u64, step: u64, number: u64, count: u64) -> Result<()> {
        let first = self.available.zip(self.depth).map_or(0, |(now, depth)| {
            self.ticks(now.saturating_sub(depth)).saturating_add(self.offset).saturating_sub(tick) / step
        });
        let count = if let Some(now) = self.available {
            count.min(self.offset.saturating_add(self.ticks(now)).saturating_sub(tick) / step)
        } else { count };
        let first = if self.available.is_some() { first.max(count.saturating_sub(MAX_SEGMENTS as u64)) } else { first };
        if count.saturating_sub(first) > (MAX_SEGMENTS - out.len()) as u64 { return Err(bad("时间线展开超出上限")); }
        for i in first..count {
            let tick = step.checked_mul(i).and_then(|n| n.checked_add(tick)).ok_or_else(|| bad("时间刻度越界"))?;
            let start = self.time(tick)?;
            let duration = self.time(tick.saturating_add(step))?.saturating_sub(start);
            if duration.is_zero() { continue; }
            let number = number.checked_add(i).ok_or_else(|| bad("DASH 序号越界"))?;
            out.push(Point { number, tick, start, duration });
        }
        Ok(())
    }

    pub fn expand(&self, timeline: Option<Node<'_>>, step: Option<u64>, count: Option<u64>) -> Result<Vec<Point>> {
        if self.scale == 0 || self.scale > u32::MAX as u64 { return Err(bad("无效的 timescale")); }
        let mut out = Vec::new();
        if let Some(timeline) = timeline {
            let mut rows = children(timeline, "S").peekable();
            let mut tick = 0u64;
            let mut number = self.number;
            while let Some(s) = rows.next() {
                tick = attr_num(s, "t")?.unwrap_or(tick);
                let d = attr_num(s, "d")?.filter(|&v| v > 0).ok_or_else(|| bad("无效的 S@d"))?;
                let n = match s.attribute("r") {
                    Some("-1") => {
                        let next = rows.peek().map(|s| attr_num(*s, "t")).transpose()?.flatten();
                        let until = next.or_else(|| self.until()).ok_or_else(|| bad("开放重复缺少结束时间"))?;
                        until.saturating_sub(tick).div_ceil(d)
                    }
                    _ => attr_num(s, "r")?.unwrap_or(0).checked_add(1).ok_or_else(|| bad("重复次数越界"))?,
                };
                self.append(&mut out, tick, d, number, n)?;
                tick = n.checked_mul(d).and_then(|n| tick.checked_add(n)).ok_or_else(|| bad("时间线越界"))?;
                number = number.checked_add(n).ok_or_else(|| bad("序号越界"))?;
            }
        } else {
            let step = step.filter(|&n| n > 0).ok_or_else(|| bad("分段缺少 duration 或 SegmentTimeline"))?;
            let n = count.or_else(|| self.until().map(|v| v.saturating_sub(self.offset).div_ceil(step)))
                .ok_or_else(|| bad("缺少分段总时长或直播起点"))?;
            self.append(&mut out, self.offset, step, self.number, n)?;
        }
        Ok(out)
    }
}
