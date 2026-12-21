//! 渲染线程每帧分段的耗时：开发工具的时间线开着时，运行时的渲染线程量好交到这里（只有在看的那个窗口），
//! 代理按宿主时刻和主线程的帧对上。没在看时渲染线程每帧只多读一个原子量。

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::protocol::RenderPhases;

/// 最多攒这么多帧（工具一直没来取时丢掉最早的）
const MAX_SAMPLES: usize = 1200;

/// 在看的窗口的编号加一；0 是没在看
static WATCHED: AtomicU64 = AtomicU64::new(0);
static SAMPLES: Mutex<VecDeque<(u64, RenderSample)>> = Mutex::new(VecDeque::new());

/// 渲染线程上的一帧
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderSample {
    /// 宿主时刻（秒）：跟着主线程时是主线程那一帧的时刻
    pub time: f64,
    /// 各段
    pub phases: RenderPhases,
}

/// 工具在看这个窗口的帧：渲染线程才量
pub fn is_watched(window: u64) -> bool {
    WATCHED.load(Ordering::Relaxed) == window.wrapping_add(1)
}

/// 渲染线程画完一帧（在渲染线程上调用）
pub fn record(window: u64, time: f64, phases: RenderPhases) {
    if !is_watched(window) {
        return;
    }
    let mut samples = SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
    if samples.len() >= MAX_SAMPLES {
        samples.pop_front();
    }
    samples.push_back((window, RenderSample { time, phases }));
}

pub(crate) fn watch(window: Option<u64>) {
    WATCHED.store(window.map_or(0, |w| w.wrapping_add(1)), Ordering::Relaxed);
    if window.is_none() {
        SAMPLES.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

pub(crate) fn take(window: u64) -> Vec<RenderSample> {
    let mut samples = SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
    let (mine, others): (Vec<_>, Vec<_>) = samples.drain(..).partition(|(w, _)| *w == window);
    samples.extend(others);
    mine.into_iter().map(|(_, s)| s).collect()
}
