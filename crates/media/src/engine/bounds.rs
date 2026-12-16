//! 主线程的即时反馈和引擎的实际播放共用同一个时间范围。段尾是停止位置，不包含段尾的样本。

use std::time::Duration;

use crate::time::MediaTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Bounds {
    pub(crate) start: MediaTime,
    pub(crate) end: MediaTime,
}

impl Bounds {
    pub(crate) fn new(range: Option<(MediaTime, MediaTime)>, duration: Option<Duration>) -> Self {
        let end = duration.map_or(MediaTime::MAX, MediaTime::from);
        if let Some((start, stop)) = range {
            let start = start.max(MediaTime::ZERO);
            let end = stop.min(end);
            if start < end {
                return Self { start, end };
            }
        }
        Self { start: MediaTime::ZERO, end }
    }

    pub(crate) fn clamp(self, time: MediaTime) -> MediaTime {
        time.clamp(self.start, self.end)
    }
}
