use std::time::Duration;

use crate::DVec3;

/// 固定步时钟参数。默认每秒 60 步，每帧最多追 8 步，显示时插值。
#[derive(Clone, Copy, Debug)]
pub struct SimulationOptions {
    pub(super) hz: u32,
    max_steps: u32,
    pub(super) interpolate: bool,
}

impl Default for SimulationOptions {
    fn default() -> Self {
        Self::new(60)
    }
}

impl SimulationOptions {
    /// 每秒模拟的步数。零频率无意义，会触发断言。
    pub const fn new(hz: u32) -> Self {
        assert!(hz > 0);
        Self { hz, max_steps: 8, interpolate: true }
    }

    /// 每次自动推进最多执行几步，必须大于零。超出的整步时间计入丢弃量。
    pub const fn max_steps(mut self, limit: u32) -> Self {
        assert!(limit > 0);
        self.max_steps = limit;
        self
    }

    /// 在最近两步间插值，代价是落后一步。关闭后直接显示最新解。
    pub const fn interpolate(mut self, enabled: bool) -> Self {
        self.interpolate = enabled;
        self
    }
}

/// 求解器的时间和坐标基准，独立于帧率。
#[derive(Clone, Copy, Debug)]
pub struct FixedStep {
    /// 从 1 开始连续编号。按此编号采样输入可重放同一条时间线。
    pub tick: u64,
    /// 恒定步长（秒）。
    pub delta_seconds: f64,
    /// 本步完成后的仿真秒数，由步号直接计算。
    pub elapsed_seconds: f64,
    /// 根节点和独立实例的坐标原点（双精度世界坐标）。
    pub origin: DVec3,
}

/// 一次调用的推进情况。多个观察者提交同一时间时，只有首个调用能推进。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SimulationFrame {
    /// 已完成的总步数。
    pub tick: u64,
    /// 本次实际执行的步数。
    pub steps: u32,
    /// 本次因追帧上限丢弃的整步时间，不会跳过求解器步号。
    pub dropped_steps: u128,
    /// 本次显示在上一步与当前步之间的比例，直接显示最新解时为 1。
    pub alpha: f64,
    /// 已删除的节点、批次或越界的槽位数量。
    pub missing_targets: usize,
    /// 是否继续自动推进。
    pub playing: bool,
}

pub(super) struct Clock {
    config: SimulationOptions,
    last: Option<Duration>,
    phase: u128,
    tick: u64,
    playing: bool,
}

const NANOS: u128 = 1_000_000_000;

impl Clock {
    pub(super) fn new(config: SimulationOptions) -> Self {
        Self { config, last: None, phase: 0, tick: 0, playing: true }
    }

    pub(super) fn frame(&self) -> SimulationFrame {
        SimulationFrame {
            tick: self.tick,
            steps: 0,
            dropped_steps: 0,
            alpha: if self.playing && self.config.interpolate { self.phase as f64 / NANOS as f64 } else { 1.0 },
            missing_targets: 0,
            playing: self.playing,
        }
    }

    pub(super) fn set_playing(&mut self, playing: bool) {
        self.playing = playing;
        self.phase = 0;
        self.last = None;
    }

    // 用纳秒乘频率，避免把 1/60 取整再反复相加。Duration::MAX * u32::MAX 仍在 u128 内。
    pub(super) fn advance(&mut self, now: Duration) -> Option<SimulationFrame> {
        if !self.playing || self.last.is_some_and(|t| t >= now) {
            return None;
        }
        let last = self.last.replace(now)?;
        let scaled = self.phase + (now - last).as_nanos() * u128::from(self.config.hz);
        self.phase = scaled % NANOS;
        let due = scaled / NANOS;
        let steps = due.min(u128::from(self.config.max_steps)) as u32;
        Some(SimulationFrame { steps, dropped_steps: due - u128::from(steps), ..self.frame() })
    }

    pub(super) fn next(&mut self, origin: DVec3) -> FixedStep {
        self.tick += 1;
        let hz = f64::from(self.config.hz);
        FixedStep { tick: self.tick, delta_seconds: 1.0 / hz, elapsed_seconds: self.tick as f64 / hz, origin }
    }
}
