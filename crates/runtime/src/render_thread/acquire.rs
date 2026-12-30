//! 静止窗口可能只有一次首帧请求。短暂取不到表面时，给渲染线程有限的重试机会。
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct SurfaceRetry {
    attempts: usize,
    deadline: Option<Instant>,
}

impl SurfaceRetry {
    pub(super) fn blocked(&self) -> bool { self.attempts != 0 }

    /// 普通帧和系统消息不会打断退避。已经耗尽的重试等收到新工作后再启动。
    pub(super) fn message(&mut self) {
        if self.deadline.is_none() { self.attempts = 0; }
    }

    pub(super) fn ready(&self, now: Instant) -> bool {
        self.deadline.is_none_or(|at| now >= at)
    }

    /// 首次显示前，交换链可能先报遮挡，窗口系统只发送一次可见通知。
    /// 没有待重试的帧时，重复的可见通知无需重画。
    pub(super) fn visible(&mut self, was_occluded: bool) -> bool {
        if !was_occluded && !self.blocked() { return false; }
        *self = Self::default();
        true
    }

    pub(super) fn failed(&mut self, now: Instant) {
        // 最终仍失败时保留待重画内容，等窗口系统发来下一条消息。
        let delay = [16, 50, 150, 500].get(self.attempts).copied();
        self.deadline = delay.map(|ms| now + Duration::from_millis(ms));
        self.attempts += 1;
    }

    pub(super) fn wait(&self, now: Instant) -> Option<Duration> {
        self.deadline.map(|at| at.saturating_duration_since(now))
    }

    pub(super) fn take_due(&mut self, now: Instant) -> bool {
        self.deadline.take_if(|at| *at <= now).is_some()
    }
}
