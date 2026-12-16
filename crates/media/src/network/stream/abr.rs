//! 双时间尺度的吞吐估计。下降跟随快估计，上升受慢估计、连续成功次数和缓冲水位约束。

use std::time::Duration;
use crate::{Quality, Variant};

pub(super) struct Controller {
    fast: f64,
    slow: f64,
    pub current: usize,
    stable: u8,
}

impl Controller {
    pub fn new(seed: Option<u64>) -> Self {
        let initial = seed.unwrap_or(0) as f64;
        Self { fast: initial, slow: initial, current: 0, stable: 0 }
    }

    pub fn bandwidth(&self) -> Option<u64> {
        (self.fast > 0.0).then_some(self.fast.min(self.slow) as u64)
    }

    pub fn sample(&mut self, bytes: usize, elapsed: Duration) {
        if bytes == 0 { return; } // 命中缓存不计作下载
        let seconds = elapsed.as_secs_f64().max(0.001);
        let rate = bytes as f64 * 8.0 / seconds;
        let update = |old: f64, half: f64| {
            if old == 0.0 { rate } else { rate + (old - rate) * (-seconds.max(0.35) / half).exp2() }
        };
        self.fast = update(self.fast, 1.5);
        self.slow = update(self.slow, 6.0);
        if rate < self.fast * 0.6 { self.fast = rate; }
        self.stable = self.stable.saturating_add(1);
    }

    pub fn failed(&mut self) {
        self.fast *= 0.5;
        self.stable = 0;
    }

    pub fn choose(&self, variants: &[Variant], quality: Quality, ahead: Duration, initial: bool) -> usize {
        let cap = match quality {
            Quality::Fixed(index) => return index.min(variants.len() - 1),
            Quality::MaxBitrate(rate) => rate,
            Quality::Auto => u64::MAX,
        };
        let low = !initial && ahead < Duration::from_millis(350);
        let safe = self.bandwidth().unwrap_or(0) as f64 * if low { 0.55 } else { 0.82 };
        let desired = if safe < 1.0 { 0 } else {
            variants.partition_point(|v| v.bitrate <= cap.min(safe as u64)).saturating_sub(1)
        };
        if initial || desired <= self.current { return desired; }
        if self.stable < 2 || low { return self.current; }
        desired.min(self.current + 1)
    }

    pub fn selected(&mut self, index: usize) {
        if index != self.current { self.stable = 0; }
        self.current = index;
    }
}
