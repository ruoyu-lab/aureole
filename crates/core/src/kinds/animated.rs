//! 给自定义元素种类（[`super::ElementKind`]）用的单值过渡轨道：内部基于 `CurveTrack`，
//! 与属性动画共用全局动画时钟、起算时刻、[`crate::without_animation`] 与减少动态效果规则。

use std::time::Duration;

use animation::{Curve, CurveTrack, Track, TrackState};

use super::{NextFrame, TickContext};

/// 给自定义元素种类（[`super::ElementKind`]）用的单值过渡轨道。
///
/// 内部封装 `CurveTrack`（弹簧或补间），时间走全局动画时钟（[`crate::animation_clock`] 的暂停、
/// 慢放、拖动都会生效），帧与帧之间改目标时从改的那一刻起算（且不早于最近一帧）；
/// 在 [`crate::without_animation`] 或系统开启"减少动态效果"（[`crate::is_motion_reduced`]）时直接跳到目标；
/// 静止或动画时钟暂停时 [`Self::next_frame`] 返回 [`NextFrame::Idle`]，不请求额外帧。
///
/// ```
/// use std::time::Duration;
///
/// use aureole::kinds::{AnimatedNumber, ElementKind, KindHooks, NextFrame, PaintContext, TickContext};
/// use aureole::prelude::*;
/// use aureole::property::Dirty;
///
/// struct ProgressDot {
///     x: AnimatedNumber,
/// }
///
/// impl ProgressDot {
///     fn new() -> Self {
///         Self { x: AnimatedNumber::new(0.0, Spring::snappy()) }
///     }
///
///     fn move_to(&mut self, target: f32) {
///         self.x.set_target(target);
///     }
/// }
///
/// impl ElementKind for ProgressDot {
///     fn name(&self) -> &'static str { "progress_dot" }
///     fn hooks(&self) -> KindHooks { KindHooks::TICK }
///     fn tick(&mut self, cx: &TickContext) -> Dirty {
///         if self.x.step(cx) { Dirty::PAINT } else { Dirty::empty() }
///     }
///     fn next_frame(&self, _: Duration) -> NextFrame { self.x.next_frame() }
///     fn paint(&mut self, _: &mut PaintContext) { let _ = self.x.value(); }
/// }
///
/// let mut dot = ProgressDot::new();
/// dot.move_to(120.0);
/// assert!(dot.x.is_moving());
/// ```
#[derive(Clone, Debug)]
pub struct AnimatedNumber {
    track: CurveTrack,
    value: f32,
    tolerance: f32,
    /// 轨道尚未停稳（动画时钟暂停时保持 `true`，恢复后继续走）
    active: bool,
    /// 刚改过目标、还没按新目标采样过第一帧：即使曲线带帧率上限也要立即出一帧
    dirty: bool,
    /// 最近一次 `step` 看到的宿主时刻（秒），供带帧率上限的曲线对齐到统一动画时钟下一格
    last_host: Option<f64>,
    /// 最近一次看到的动画时钟拖动计数：时钟被 `seek` 后重新采样一次
    seeks: u64,
}

impl AnimatedNumber {
    /// 弹簧默认停稳阈值（单位同值本身）
    pub const DEFAULT_TOLERANCE: f32 = 1e-3;

    /// 静止在 `initial`，使用指定过渡曲线
    pub fn new(initial: f32, curve: impl Into<Curve>) -> Self {
        Self::with_tolerance(initial, curve, Self::DEFAULT_TOLERANCE)
    }

    /// 静止在 `initial`，同时指定弹簧停稳阈值 `tolerance`（像素量可用 `1e-2`，比例/透明度可用 `1e-4`）
    pub fn with_tolerance(initial: f32, curve: impl Into<Curve>, tolerance: f32) -> Self {
        Self {
            track: CurveTrack::new(curve, &[initial], tolerance),
            value: initial,
            tolerance,
            active: false,
            dirty: false,
            last_host: None,
            seeks: crate::clock::seeks(),
        }
    }

    /// 此刻的值
    pub fn value(&self) -> f32 {
        self.value
    }

    /// 当前目标值
    pub fn target(&self) -> f32 {
        self.track.target()[0]
    }

    /// 当前使用的曲线
    pub fn curve(&self) -> Curve {
        self.track.curve()
    }

    /// 此刻的瞬时速度（每秒变化量，停稳后为 `0`）
    pub fn velocity(&self) -> f32 {
        let mut v = [0.0];
        self.track.velocity(crate::clock::now(), &mut v);
        v[0]
    }

    /// 轨道是否尚未停稳（动画时钟暂停期间仍为 `true`，判断是否要继续出帧请用 [`Self::next_frame`]）
    pub fn is_moving(&self) -> bool {
        self.active
    }

    /// 供 [`super::ElementKind::next_frame`] 使用，与属性动画的出帧策略一致：
    /// - 刚改目标还没出第一帧、时钟刚被拖动、或曲线无帧率上限且在动时返回 [`NextFrame::Continuous`]；
    /// - 曲线带帧率上限（`max_frame_rate`）且在动时返回对齐到统一动画时钟下一格的 [`NextFrame::At`]；
    /// - 静止或动画时钟暂停时返回 [`NextFrame::Idle`]。
    pub fn next_frame(&self) -> NextFrame {
        if self.seeks != crate::clock::seeks() {
            return NextFrame::Continuous;
        }
        if !self.active || !crate::clock::running() {
            return NextFrame::Idle;
        }
        if self.dirty {
            return NextFrame::Continuous;
        }
        match self.track.curve().max_frame_rate() {
            None => NextFrame::Continuous,
            Some(fps) => {
                let host = self.last_host.unwrap_or_else(crate::clock::host_now);
                let next_host = crate::clock::next_grid_host_time(host, fps);
                NextFrame::At(Duration::from_secs_f64(next_host.max(0.0)))
            }
        }
    }

    /// 直接停在 `value`（目标同步更新，不播放动画）
    pub fn jump(&mut self, value: f32) {
        self.track.jump(&[value]);
        self.value = value;
        self.active = false;
        self.dirty = false;
        self.seeks = crate::clock::seeks();
    }

    /// 设新目标：从此刻的动画时间（不早于最近一帧）出发过渡；弹簧打断时保留位置与速度，
    /// 处于 [`crate::without_animation`] 或开启"减少动态效果"时直接跳到目标
    pub fn set_target(&mut self, target: f32) {
        let t = crate::clock::now();
        self.seeks = crate::clock::seeks();
        if crate::tree::animations_disabled() || reactive::untracked(crate::system::is_motion_reduced) {
            self.jump(target);
            return;
        }
        if (target - self.track.target()[0]).abs() <= f32::EPSILON {
            return;
        }
        self.track.retarget(t, &[target]);
        let mut out = [self.value];
        let state = self.track.sample(t, &mut out);
        self.value = out[0];
        self.active = state == TrackState::Moving;
        self.dirty = self.active;
    }

    /// 换一条曲线并设新目标（保留此刻的位置与速度）
    pub fn set_target_with(&mut self, target: f32, curve: impl Into<Curve>) {
        let curve = curve.into();
        if curve == self.track.curve() {
            self.set_target(target);
            return;
        }
        let t = crate::clock::now();
        self.seeks = crate::clock::seeks();
        if crate::tree::animations_disabled() || reactive::untracked(crate::system::is_motion_reduced) {
            self.track = CurveTrack::new(curve, &[target], self.tolerance);
            self.value = target;
            self.active = false;
            self.dirty = false;
            return;
        }
        let (mut cur, mut vel) = ([self.value], [0.0]);
        if self.active {
            let _ = self.track.sample(t, &mut cur);
            self.track.velocity(t, &mut vel);
        }
        let mut next = CurveTrack::new(curve, &[target], self.tolerance);
        next.restart(t, &cur, &vel);
        let mut out = [cur[0]];
        let state = next.sample(t, &mut out);
        self.track = next;
        self.value = out[0];
        self.active = state == TrackState::Moving;
        self.dirty = self.active;
    }

    /// 按这一帧的动画时间推进一次；值有变化或刚停稳到终点时返回 `true`
    pub fn step(&mut self, cx: &TickContext) -> bool {
        self.last_host = Some(cx.seconds);
        self.dirty = false;
        self.step_at(cx.anim_seconds)
    }

    fn step_at(&mut self, t: f64) -> bool {
        let current_seeks = crate::clock::seeks();
        let seeked = current_seeks != self.seeks;
        self.seeks = current_seeks;
        if !self.active && !seeked {
            return false;
        }
        let prev = self.value;
        let was_active = self.active;
        let mut out = [self.value];
        let state = self.track.sample(t, &mut out);
        self.value = out[0];
        self.active = state == TrackState::Moving;
        (self.value - prev).abs() > f32::EPSILON || (was_active && !self.active)
    }
}
