//! 表格列宽集中式动画驱动：所有列共享同一份基于 [`AnimatedNumber`] 的时钟采样结果，
//! 再按累积边缘取整为整数像素，保证任意中间帧表头与所有行严格对齐、弹簧过冲时列宽不小于 0 且总宽不变，
//! 静止或动画时钟暂停时不请求帧。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use aureole_core::kinds::{
    AnimatedNumber, AvailableSpace, ElementKind, KindHooks, MeasureContext, NextFrame, PaintContext, TickContext,
    UpdateContext, combine_next_frame,
};
use aureole_core::property::Dirty;
use aureole_core::{Curve, Element, HitTest};
use reactive::{Signal, signal};

/// 列宽动画的弹簧停稳阈值（逻辑像素）
const WIDTH_TOLERANCE: f32 = 0.05;

/// 将连续浮点列宽安全归非负并按累积右边界取整为整数像素宽度：
/// 弹簧过冲导致单列小于 0 时夹到 0，同时按比例压回正宽列，保证每列不小于 0、相邻列边界严丝合缝、总宽不变
pub(super) fn round_edges(raw: &[f32]) -> Vec<f32> {
    let total: f32 = raw.iter().copied().sum::<f32>().max(0.0);
    let positive_sum: f32 = raw.iter().map(|&w| w.max(0.0)).sum();
    let scale = if positive_sum > total + 1e-4 && positive_sum > 0.0 {
        total / positive_sum
    } else {
        1.0
    };
    let mut out = Vec::with_capacity(raw.len());
    let mut edge = 0.0_f32;
    for &w in raw {
        let next = edge + w.max(0.0) * scale;
        out.push((next.round() - edge.round()).max(0.0));
        edge = next;
    }
    out
}

/// 共享给表格和时钟驱动器的列宽动画状态
pub(super) struct ColumnAnimatorState {
    curve: Curve,
    tracks: Vec<AnimatedNumber>,
    pub(super) shown: Signal<Vec<f32>>,
    pub(super) wake: Signal<u64>,
    initialized: bool,
    last_viewport_width: f32,
    pub(super) dragging: bool,
    staged: Option<Vec<f32>>,
}

impl ColumnAnimatorState {
    pub(super) fn new(curve: Curve, initial: Vec<f32>) -> Rc<RefCell<Self>> {
        let tracks = initial
            .iter()
            .map(|&w| AnimatedNumber::with_tolerance(w, curve, WIDTH_TOLERANCE))
            .collect();
        Rc::new(RefCell::new(Self {
            curve,
            tracks,
            shown: signal(initial),
            wake: signal(0),
            initialized: false,
            last_viewport_width: 0.0,
            dragging: false,
            staged: None,
        }))
    }

    pub(super) fn is_moving(&self) -> bool {
        self.staged.is_some() || self.tracks.iter().any(AnimatedNumber::is_moving)
    }

    fn next_frame(&self) -> NextFrame {
        if self.staged.is_some() {
            return NextFrame::Continuous;
        }
        self.tracks
            .iter()
            .fold(NextFrame::Idle, |acc, t| combine_next_frame(acc, t.next_frame()))
    }

    /// 立即跳到指定列宽，停止所有进行中的过渡
    pub(super) fn jump_all(&mut self, widths: &[f32]) {
        self.staged = None;
        if self.tracks.len() != widths.len() {
            self.tracks = widths
                .iter()
                .map(|&w| AnimatedNumber::with_tolerance(w, self.curve, WIDTH_TOLERANCE))
                .collect();
        } else {
            for (t, &w) in self.tracks.iter_mut().zip(widths) {
                t.jump(w);
            }
        }
    }

    /// 收到目标列宽更新：根据来源决定立即生效还是从此刻（动画时钟）启动过渡
    pub(super) fn on_target(&mut self, next: Vec<f32>, viewport_width: f32) -> Option<Vec<f32>> {
        let vp_changed = (viewport_width - self.last_viewport_width).abs() > 0.01;
        self.last_viewport_width = viewport_width;
        let first_layout = !self.initialized;
        if viewport_width > 0.0 {
            self.initialized = true;
        }
        let instant = first_layout
            || vp_changed
            || self.dragging
            || self.tracks.len() != next.len()
            || aureole_core::animations_disabled()
            || reactive::untracked(aureole_core::is_motion_reduced);

        if instant {
            self.jump_all(&next);
            return Some(next);
        }

        // 若目标与此刻静止的宽度完全一致则什么都不做
        if !self.tracks.iter().any(AnimatedNumber::is_moving)
            && self.tracks.iter().zip(&next).all(|(t, &w)| (t.value() - w).abs() <= WIDTH_TOLERANCE)
        {
            return None;
        }

        for (t, &w) in self.tracks.iter_mut().zip(&next) {
            t.set_target(w);
        }
        // 零时长等直接停稳的曲线无需额外动画帧
        if !self.tracks.iter().any(AnimatedNumber::is_moving) {
            return Some(round_edges(&next));
        }
        None
    }

    /// 开始拖动分隔线：立刻停止所有进行中的动画并返回此刻正在显示的各列宽（避免跳动）
    pub(super) fn interrupt_for_drag(&mut self) -> Vec<f32> {
        self.dragging = true;
        let current = self.shown.get_untracked();
        self.jump_all(&current);
        current
    }

    /// 结束拖动分隔线
    pub(super) fn finish_drag(&mut self) {
        self.dragging = false;
    }

    /// 按这一帧的动画时间推进所有轨道，返回新的整数列宽（若有变化）
    fn step(&mut self, cx: &TickContext) -> Option<Vec<f32>> {
        let mut changed = false;
        let mut any_moving = false;
        for t in &mut self.tracks {
            if t.step(cx) {
                changed = true;
            }
            any_moving |= t.is_moving();
        }
        if !changed {
            return None;
        }
        let rounded = if any_moving {
            let raw: Vec<f32> = self.tracks.iter().map(AnimatedNumber::value).collect();
            round_edges(&raw)
        } else {
            let targets: Vec<f32> = self.tracks.iter().map(AnimatedNumber::target).collect();
            round_edges(&targets)
        };
        Some(rounded)
    }
}

/// 挂在表格根元素里的零视觉、零交互时钟驱动器：只推进列宽动画，静止或时钟暂停时不请求帧
struct ColumnAnimator {
    state: Rc<RefCell<ColumnAnimatorState>>,
}

impl ElementKind for ColumnAnimator {
    fn name(&self) -> &'static str {
        "table_column_animator"
    }

    fn hooks(&self) -> KindHooks {
        KindHooks::TICK | KindHooks::UPDATE
    }

    fn measure(&mut self, _: &mut MeasureContext, known: [Option<f32>; 2], _: [AvailableSpace; 2]) -> [f32; 2] {
        [known[0].unwrap_or(1.0), known[1].unwrap_or(1.0)]
    }

    fn update(&mut self, _: &mut UpdateContext) {
        // 树外更新：先订阅 `wake`，再把 `tick` 暂存的列宽安全写进 `shown`（此时树未借用，不会重入）
        let (wake, staged, shown) = {
            let mut s = self.state.borrow_mut();
            (s.wake, s.staged.take(), s.shown)
        };
        let _ = wake.get();
        if let Some(widths) = staged
            && shown.with_untracked(|cur| *cur != widths)
        {
            shown.set(widths);
        }
    }

    fn tick(&mut self, cx: &TickContext) -> Dirty {
        let wake = {
            let mut s = self.state.borrow_mut();
            if let Some(widths) = s.step(cx) {
                s.staged = Some(widths);
                Some(s.wake)
            } else {
                None
            }
        };
        // `wake` 仅由树外 `Tracked` 副作用订阅（只设置 invalid 标志，不借用树），触发本帧写回 `shown`
        if let Some(wake) = wake {
            wake.update(|n| *n = n.wrapping_add(1));
        }
        Dirty::empty()
    }

    fn next_frame(&self, _: Duration) -> NextFrame {
        self.state.borrow().next_frame()
    }

    fn paint(&mut self, _: &mut PaintContext) {}
}

/// 构造不可见的列宽动画驱动节点（绝对定位 1×1、全透明、不拦截指针、隐藏于无障碍树）
pub(super) fn animator_element(state: Rc<RefCell<ColumnAnimatorState>>) -> Element {
    Element::from_kind(ColumnAnimator { state })
        .position(0, 0)
        .size(1, 1)
        .opacity(0.0)
        .hit_test(HitTest::None)
        .accessibility_hidden(true)
}
