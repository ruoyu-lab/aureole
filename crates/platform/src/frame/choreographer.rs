//! Android 的显示同步：系统的 `Choreographer`。
//!
//! 它的帧回调只能在带消息循环的线程上收（活动的界面线程），框架的主线程上没有。所以活动在界面线程上接回调
//! （开着时每次回调里再要下一次，暂停时不要），把这次刷新的时刻（`frameTimeNanos`，`System.nanoTime` 的时钟，
//! 就是统一时钟域用的 `CLOCK_MONOTONIC`）交过来（[`vsync`]）；时钟线程在 [`ChoreographerSource::wait`] 里等到它，
//! 照 [`super::BlockingClock`] 的规矩放进信箱、叫醒主线程。
#![cfg(target_os = "android")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use super::{BlockingSource, ClockAnchor, IntervalEstimate, SourceTick};

/// 等一次刷新的上限：超时了回去看一眼时钟的状态再等
const WAIT: Duration = Duration::from_millis(100);

/// 最近一次刷新：时刻（纳秒，统一时钟域）、第几次、系统预计这一帧上屏的时刻（纳秒，没有时是 0）
static LATEST: Mutex<(i64, u64, i64)> = Mutex::new((0, 0, 0));
static ARRIVED: Condvar = Condvar::new();

/// 到现在交来了几次刷新：渲染线程拿它数一次刷新里呈现了几帧
pub fn vsync_count() -> u64 {
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).1
}

/// 下一次刷新不出帧（渲染线程发现系统的缓冲队列里多压了一帧时要：空一次刷新，队列排掉一帧）
static SKIP_NEXT: AtomicBool = AtomicBool::new(false);

/// 让帧时钟空过下一次刷新：这一次不交给主线程，该出的帧挪到再下一次刷新
pub fn skip_next_vsync() {
    SKIP_NEXT.store(true, Ordering::Release);
}

/// 活动交来一次刷新（界面线程上 `Choreographer` 的帧回调）。`present_nanos`：系统推荐的时间线上这一帧预计上屏的时刻
/// （Android 13 起有，动画按它推进；没有时是 0，按这次刷新加一个刷新间隔算）
pub fn vsync(frame_nanos: i64, present_nanos: i64) {
    let mut latest = LATEST.lock().unwrap_or_else(|e| e.into_inner());
    *latest = (frame_nanos, latest.1.wrapping_add(1), present_nanos);
    ARRIVED.notify_all();
}

pub(crate) struct ChoreographerSource {
    /// 已经交出去的那一次
    seen: u64,
    interval: IntervalEstimate,
}

impl ChoreographerSource {
    pub(crate) fn new(initial: Duration) -> Self {
        let seen = LATEST.lock().unwrap_or_else(|e| e.into_inner()).1;
        Self { seen, interval: IntervalEstimate::new(initial) }
    }
}

impl BlockingSource for ChoreographerSource {
    fn wait(&mut self) -> Result<Option<SourceTick>, String> {
        let latest = LATEST.lock().unwrap_or_else(|e| e.into_inner());
        let (latest, _) = ARRIVED.wait_timeout_while(latest, WAIT, |l| l.1 == self.seen).unwrap_or_else(|e| e.into_inner());
        if latest.1 == self.seen {
            return Ok(None);
        }
        self.seen = latest.1;
        let (frame, present) = (latest.0, latest.2);
        let seconds = frame as f64 * 1e-9;
        drop(latest);
        if SKIP_NEXT.swap(false, Ordering::AcqRel) {
            return Ok(None);
        }
        let at: Instant = ClockAnchor::process().to_instant(seconds);
        self.interval.observe(at);
        let period = self.interval.get();
        let mut tick = SourceTick::after(seconds, period);
        // 系统给了预计上屏的时刻（比这次刷新晚）：动画按它推进，上一帧上屏的时刻往前一个刷新间隔（间隔照旧是刷新间隔）
        if present > frame {
            let target = present as f64 * 1e-9;
            tick.frame = super::FrameTime::from_seconds(target - period.as_secs_f64(), target);
        }
        Ok(Some(tick))
    }

    fn set_active(&mut self, active: bool) {
        crate::android::request_vsync(active);
    }
}
