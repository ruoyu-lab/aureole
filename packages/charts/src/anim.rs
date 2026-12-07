//! 图表动效驱动与缓动工具：
//! - 统一读取 [`aureole::animation_clock`]，自动支持动画慢放、暂停与测试虚拟时间；
//! - 仅在动效进行期间按约 120Hz（`8ms`）驱动帧步进，停稳或组件卸载后立刻取消定时器，静止时零唤醒；
//! - 自动遵循 `.animated(false)` 与系统「减少动态效果」（[`aureole::is_motion_reduced`]）。

use std::cell::Cell;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{Timer, animation_clock, detached, every, is_motion_reduced, ms, on_cleanup, signal};

/// 读取当前动画时钟时间（秒）。
#[inline]
pub(crate) fn clock_secs() -> f64 {
    animation_clock().time().as_secs_f64()
}

/// 当前图表实例是否允许开启动效。
#[inline]
pub(crate) fn motion_enabled(animated: bool) -> bool {
    animated && !is_motion_reduced()
}

/// 三次缓出：`1 - (1 - t)^3`。
#[inline]
pub(crate) fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

/// 四次缓出：`1 - (1 - t)^4`（起步轻快、收尾细腻丝滑）。
#[inline]
pub(crate) fn ease_out_quart(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    let u2 = u * u;
    1.0 - u2 * u2
}

/// 带轻微弹性回弹的缓出（约 6% 柔和过冲，适合散点/气泡弹出）。
#[inline]
pub(crate) fn ease_out_back(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    let c1 = 1.35_f32;
    let c3 = c1 + 1.0;
    let u = x - 1.0;
    1.0 + c3 * u * u * u + c1 * u * u
}

/// 计算交错入场的单元素归一化进度（`0.0..=1.0`），让柱组或气泡形成自左向右生长、关闭时自右向左收起的双向波浪感。
#[inline]
pub(crate) fn stagger_t(global_t: f32, index: usize, count: usize, max_delay_ratio: f32) -> f32 {
    if count <= 1 {
        return global_t.clamp(0.0, 1.0);
    }
    stagger_by_ratio(global_t, (index as f32) / ((count - 1) as f32), max_delay_ratio)
}

/// 按元素水平归一化位置 `pos_ratio`（`0.0` 最左 ~ `1.0` 最右）计算对称双向波浪进度：
/// - 显示时（`reveal: 0.0 -> 1.0`）从最左依次画到最右；
/// - 隐藏时（`reveal: 1.0 -> 0.0`）正好相反，从最右依次收回到最左。
#[inline]
pub(crate) fn stagger_by_ratio(reveal: f32, pos_ratio: f32, max_delay_ratio: f32) -> f32 {
    let g = reveal.clamp(0.0, 1.0);
    if g <= 0.0001 {
        return 0.0;
    }
    if g >= 0.9999 {
        return 1.0;
    }
    let ratio = max_delay_ratio.clamp(0.0, 0.65);
    let delay = pos_ratio.clamp(0.0, 1.0) * ratio;
    let span = (1.0 - ratio).max(0.1);
    ((g - delay) / span).clamp(0.0, 1.0)
}

/// 单条系列的双向显现/收起进度轨道（显示 `0.0 -> 1.0` 左→右绘制，关闭 `1.0 -> 0.0` 右→左收回；支持半途平滑反向）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct RevealTrack {
    pub cur: f32,
    from: f32,
    to: f32,
    start_time: f64,
    duration: f64,
    active: bool,
}

impl RevealTrack {
    /// 创建已停稳在 `value` 的静态轨道。
    pub(crate) fn settled(value: f32) -> Self {
        let v = value.clamp(0.0, 1.0);
        Self { cur: v, from: v, to: v, start_time: 0.0, duration: 0.0, active: false }
    }

    /// 目标值（`1.0` 显示 / `0.0` 隐藏）。
    #[inline]
    pub(crate) fn target(&self) -> f32 {
        self.to
    }

    /// 朝目标值启动双向平滑过渡；若半途反向则按剩余路程比例自动缩放时长。
    pub(crate) fn animate_to(&mut self, now: f64, target: f32, full_duration_secs: f64) {
        let tgt = target.clamp(0.0, 1.0);
        if (self.to - tgt).abs() < 1e-4 && (self.active || (self.cur - tgt).abs() < 1e-4) {
            return;
        }
        let dist = (tgt - self.cur).abs();
        if dist < 1e-4 || full_duration_secs <= 1e-4 {
            *self = Self::settled(tgt);
            return;
        }
        self.from = self.cur;
        self.to = tgt;
        self.start_time = now;
        self.duration = (full_duration_secs * f64::from(dist.max(0.25))).max(0.08);
        self.active = true;
    }

    /// 推进到时刻 `now`，返回是否仍在运动中。
    pub(crate) fn step(&mut self, now: f64) -> bool {
        if !self.active {
            return false;
        }
        let raw = ((now - self.start_time) / self.duration).clamp(0.0, 1.0) as f32;
        let eased = ease_out_cubic(raw);
        self.cur = self.from + (self.to - self.from) * eased;
        if raw >= 1.0 {
            self.cur = self.to;
            self.active = false;
            false
        } else {
            true
        }
    }
}

/// 与帧率无关的指数平滑逼近（`half_life_secs` 为半衰期，逼近误差小于 `eps` 时精准落定）。
#[inline]
pub(crate) fn exp_approach(current: f32, target: f32, dt: f32, half_life_secs: f32, eps: f32) -> (f32, bool) {
    let diff = target - current;
    if diff.abs() <= eps {
        return (target, false);
    }
    if dt <= 0.0 || half_life_secs <= 1e-5 {
        return (target, false);
    }
    let decay = 0.5_f32.powf(dt / half_life_secs);
    let next = target - diff * decay;
    if (target - next).abs() <= eps {
        (target, false)
    } else {
        (next, true)
    }
}

/// 只改明暗（OKLab 的 L 加 `dl`，最亮到 0.96），色相、饱和度、透明度不变：悬停、聚焦时提亮扇区和色块
#[inline]
pub(crate) fn brighten(c: Color, dl: f32) -> Color {
    let [l, a, b, alpha] = c.to_oklab();
    Color::from_oklab([(l + dl).clamp(0.0, 0.96), a, b, alpha])
}

/// 按需启动的 120Hz 帧步进器：仅在回调返回 `true`（仍有未停稳动效）时保持运行，
/// 一旦停稳立刻取消底层定时器；组件卸载时由 `on_cleanup` 与 `alive` 标志双重兜底清理。
#[derive(Clone)]
pub(crate) struct AnimLoop {
    tick: Signal<u64>,
    timer: Rc<Cell<Option<Timer>>>,
    alive: Rc<Cell<bool>>,
    enabled: bool,
}

impl AnimLoop {
    /// 创建帧步进器（绑定当前组件作用域生命周期）。
    pub(crate) fn new(animated: bool) -> Self {
        let tick = signal(0u64);
        let timer: Rc<Cell<Option<Timer>>> = Rc::new(Cell::new(None));
        let alive = Rc::new(Cell::new(true));
        let timer_cleanup = Rc::clone(&timer);
        let alive_cleanup = Rc::clone(&alive);
        on_cleanup(move || {
            alive_cleanup.set(false);
            if let Some(t) = timer_cleanup.take() {
                t.cancel();
            }
        });
        Self { tick, timer, alive, enabled: motion_enabled(animated) }
    }

    /// 订阅当前帧计数（供 `canvas` 绘制闭包调用，触发 120Hz 重绘）。
    #[inline]
    pub(crate) fn subscribe(&self) -> u64 {
        self.tick.get()
    }

    /// 是否开启动效。
    #[inline]
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// 当前 120Hz 步进定时器是否已在运行中。
    #[inline]
    pub(crate) fn is_running(&self) -> bool {
        self.timer.get().is_some()
    }

    /// 立刻触发一次重绘（不启动持续定时器）。
    #[inline]
    pub(crate) fn invalidate(&self) {
        if self.alive.get() {
            self.tick.update(|n| *n = n.wrapping_add(1));
        }
    }

    /// 若当前尚未运行步进定时器，则按约 120Hz（`8ms`）启动，直到 `step` 返回 `false` 后自动停止。
    /// 定时器在 [`detached`] 中创建，防止在 `effect` 重跑时被 `effect` 的临时清理误杀导致动画卡死。
    pub(crate) fn ensure_running(&self, step: impl Fn() -> bool + 'static) {
        if !self.alive.get() {
            return;
        }
        if !self.enabled {
            // 动画关闭时直接跑一步落到终态并刷新画布
            let _ = step();
            self.invalidate();
            return;
        }
        if self.timer.get().is_some() {
            return;
        }
        let tick = self.tick;
        let timer_in_cb = Rc::clone(&self.timer);
        let alive_in_cb = Rc::clone(&self.alive);
        let handle = detached(|| {
            every(ms(8), move || {
                if !alive_in_cb.get() {
                    if let Some(t) = timer_in_cb.take() {
                        t.cancel();
                    }
                    return;
                }
                let keep_going = step();
                tick.update(|n| *n = n.wrapping_add(1));
                if !keep_going
                    && let Some(t) = timer_in_cb.take()
                {
                    t.cancel();
                }
            })
        });
        self.timer.set(Some(handle));
    }
}

/// 延迟至挂载时刻（`on_mount`）才正式计时的入场线性进度（`0.0..=1.0`），
/// 避免窗口冷启动或页面切换构建期间就把入场时间提前消耗掉。
#[derive(Clone)]
pub(crate) struct MountIntro {
    raw: Signal<f32>,
    timer: Rc<Cell<Option<Timer>>>,
    alive: Rc<Cell<bool>>,
    duration_secs: f64,
    enabled: bool,
    started: Rc<Cell<bool>>,
}

impl MountIntro {
    /// 创建挂载触发的入场进度驱动器。
    pub(crate) fn new(animated: bool, duration_ms: u64) -> Self {
        let enabled = motion_enabled(animated) && duration_ms > 0;
        let raw = signal(if enabled { 0.0_f32 } else { 1.0_f32 });
        let timer: Rc<Cell<Option<Timer>>> = Rc::new(Cell::new(None));
        let alive = Rc::new(Cell::new(true));
        let timer_cleanup = Rc::clone(&timer);
        let alive_cleanup = Rc::clone(&alive);
        on_cleanup(move || {
            alive_cleanup.set(false);
            if let Some(t) = timer_cleanup.take() {
                t.cancel();
            }
        });
        Self {
            raw,
            timer,
            alive,
            duration_secs: (duration_ms as f64) / 1000.0,
            enabled,
            started: Rc::new(Cell::new(false)),
        }
    }

    /// 在元素的 `.on_mount(..)` 中调用，自真正挂载上屏那一刻起以 120Hz 推进 `0.0 -> 1.0`。
    pub(crate) fn start(&self) {
        if !self.enabled || !self.alive.get() || self.started.replace(true) {
            return;
        }
        let t0 = clock_secs();
        let dur = self.duration_secs.max(1e-3);
        let raw = self.raw;
        let timer_in_cb = Rc::clone(&self.timer);
        let alive_in_cb = Rc::clone(&self.alive);
        let handle = detached(|| {
            every(ms(8), move || {
                if !alive_in_cb.get() {
                    if let Some(timer) = timer_in_cb.take() {
                        timer.cancel();
                    }
                    return;
                }
                let t = ((clock_secs() - t0) / dur).clamp(0.0, 1.0) as f32;
                raw.set_if_changed(t);
                if t >= 1.0
                    && let Some(timer) = timer_in_cb.take()
                {
                    timer.cancel();
                }
            })
        });
        self.timer.set(Some(handle));
    }

    /// 响应式读取当前线性进度（`0.0..=1.0`）。
    #[inline]
    pub(crate) fn raw(&self) -> f32 {
        self.raw.get()
    }
}
