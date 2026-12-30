//! 数字滚动组件（[`rolling_number`]）：以里程表风格平滑滚动数字位。
//!
//! - 从右往左编号，位数增减时已有位保持不动；新位淡入、旧位淡出且宽度平滑变化。
//! - 变大往上滚、变小往下滚（可比较大小时）；非数字字符（货币符号、逗号、小数点、冒号等）直接替换不滚。
//! - 始终以等宽数字排版，字号、行高、字体与文字颜色从上下文继承，基线与同行普通文字对齐。
//! - 快速连续变化（例如每 50ms 更新一次）不堆积旧数字、不闪、不跳；首次出现不滚；减少动态效果时直接替换。
//! - 静止或动画时钟暂停时不请求帧；无障碍树与测试文本查询均暴露整串当前值。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use aureole::accessibility::accesskit;
use aureole::kinds::{
    AccessibilityContext, AccessibilityProvider, AnimatedNumber, AvailableSpace, Drawing, ElementKind, KindHooks,
    KindInfo, MeasureContext, NextFrame, PaintContext, StyleContext, TickContext, UnmountContext, UpdateContext,
    combine_next_frame,
};
use aureole::prelude::*;
use aureole::property::Dirty;
use aureole::{CanvasTextStyle, Curve, Effect, Prop, Signal, Tween, memo, signal, untracked};

use crate::parts::rolling_number as part;

/// 数字滚动构建器，见 [`rolling_number`]。
///
/// ```no_run
/// use aureole::prelude::*;
/// use aureole_kit::prelude::*;
///
/// let count = signal(1234.5_f64);
/// row()
///     .align(Align::Baseline)
///     .gap(4)
///     .child(text("合计"))
///     .child(rolling_number(move || format!("¥{:.2}", count.get())).font_size(20).font_weight(600));
/// ```
pub struct RollingNumber {
    value: Prop<String>,
    curve: Option<Curve>,
    after: crate::ElementCalls,
}

/// 创建一个数字滚动元素：`value` 是静态文字、信号或返回 `String` 的闭包。
///
/// 格式完全由调用方控制（千分位、小数、货币、时间等）；字号、字体、字重、颜色、行高直接从父元素继承，
/// 也可以通过元素方法（`.font_size(..)`、`.color(..)`、`.font_family(..)` 等）像普通文字一样设置。
pub fn rolling_number<S: Into<String> + 'static>(value: impl IntoProp<S>) -> RollingNumber {
    RollingNumber { value: crate::text_prop(value), curve: None, after: Vec::new() }
}

impl RollingNumber {
    /// 覆盖滚动和宽度过渡曲线（默认使用组件包统一曲线，系统打开"减少动态效果"时始终立即到位）
    pub fn curve(mut self, curve: impl Into<Curve>) -> Self {
        self.curve = Some(curve.into());
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let RollingNumber { value, curve, after } = self;
        let latest = match value {
            Prop::Static(s) => memo(move || s.clone()),
            Prop::Dynamic(f) => memo(f),
        };
        let initial = untracked(|| latest.get());
        let state = Rc::new(RefCell::new(RollingState::new(initial, curve)));
        let wake = signal(0u64);
        // 在组件值变化的那一刻立即按全局动画时钟重设目标，确保静止很久后变值或 `without_animation` 与属性动画完全一致
        let state_for_effect = state.clone();
        let first = Cell::new(true);
        let watcher = Effect::new(move || {
            let next = latest.get();
            if first.replace(false) {
                return;
            }
            if state_for_effect.borrow_mut().sync_text(next) {
                wake.update(|n| *n = n.wrapping_add(1));
            }
        });
        let el = Element::from_kind(RollingNumberKind {
            state,
            wake,
            watcher: Some(watcher),
            drawing: Drawing::new(),
        })
        .style(&part::ROOT.style())
        .accessibility_role(Role::Label)
        .accessibility_name(move || latest.get());
        crate::apply_after(el, after)
    }
}

impl View for RollingNumber {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] RollingNumber);

// ---- 数值比较（决定变大往上滚、变小往下滚） ----

/// 尝试从格式化字符串提取单个有符号浮点数（允许货币前缀、单位后缀、千分位逗号、最多一个小数点）
fn parse_single_number(s: &str) -> Option<f64> {
    let mut started = false;
    let mut ended = false;
    let mut negative = false;
    let mut dots = 0u8;
    let mut digits = 0usize;
    let mut buf = String::with_capacity(s.len());
    for ch in s.chars() {
        if !started {
            if ch == '-' || ch == '−' {
                negative = true;
            } else if ch == '+' {
                negative = false;
            } else if ch.is_ascii_digit() {
                started = true;
                digits += 1;
                if negative {
                    buf.push('-');
                }
                buf.push(ch);
            } else if ch == '.' {
                started = true;
                dots = 1;
                if negative {
                    buf.push('-');
                }
                buf.push_str("0.");
            }
        } else if !ended {
            if ch.is_ascii_digit() {
                digits += 1;
                buf.push(ch);
            } else if ch == ',' || ch == '_' {
                continue;
            } else if ch == '.' && dots == 0 {
                dots = 1;
                buf.push('.');
            } else if ch == ':' || ch == '.' || ch == '/' || ch == '-' {
                // 多段格式（如时间 03:21、日期、版本号），交给多段比较
                return None;
            } else {
                ended = true;
            }
        } else if ch.is_ascii_digit() {
            // 后面还有第二段数字，交给多段比较
            return None;
        }
    }
    if digits == 0 {
        return None;
    }
    buf.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// 提取多段无符号数字序列（用于 `03:21`、`1:02:03` 等时间/分段格式比较）
fn parse_segments(s: &str) -> Vec<u64> {
    let mut out = Vec::new();
    let mut cur: Option<u64> = None;
    for ch in s.chars() {
        if let Some(d) = ch.to_digit(10) {
            cur = Some(cur.unwrap_or(0).saturating_mul(10).saturating_add(u64::from(d)));
        } else if let Some(v) = cur.take() {
            out.push(v);
        }
    }
    if let Some(v) = cur {
        out.push(v);
    }
    out
}

/// 比较两串格式化数字的大小：`+1` 表示变大（往上滚），`-1` 表示变小（往下滚），`0` 表示相等或无法比较
fn compare_value(old: &str, new: &str) -> i8 {
    if old == new {
        return 0;
    }
    if let (Some(a), Some(b)) = (parse_single_number(old), parse_single_number(new)) {
        return if b > a { 1 } else if b < a { -1 } else { 0 };
    }
    let a = parse_segments(old);
    let b = parse_segments(new);
    if !a.is_empty() && !b.is_empty() {
        if a.len() == b.len() {
            return match b.cmp(&a) {
                std::cmp::Ordering::Greater => 1,
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
            };
        }
        return if b.len() > a.len() { 1 } else { -1 };
    }
    0
}

// ---- 按从右往左编号的位槽 ----

#[derive(Clone, Debug)]
enum SlotKind {
    Digit { reel: Box<AnimatedNumber>, target: u8 },
    Static(char),
}

#[derive(Clone, Debug)]
struct Slot {
    kind: SlotKind,
    target_char: char,
    opacity: AnimatedNumber,
    width: AnimatedNumber,
    width_pending: bool,
    leaving: bool,
}

impl Slot {
    fn initial(ch: char, width: f32, roll_curve: Curve, fade_curve: Curve) -> Self {
        let kind = match ch.to_digit(10) {
            Some(d) => SlotKind::Digit {
                reel: Box::new(AnimatedNumber::with_tolerance(d as f32, roll_curve, 1e-3)),
                target: d as u8,
            },
            None => SlotKind::Static(ch),
        };
        Self {
            kind,
            target_char: ch,
            opacity: AnimatedNumber::with_tolerance(1.0, fade_curve, 1e-3),
            width: AnimatedNumber::with_tolerance(width, roll_curve, 0.05),
            width_pending: false,
            leaving: false,
        }
    }

    fn entering(ch: char, target_width: Option<f32>, roll_curve: Curve, fade_curve: Curve) -> Self {
        let kind = match ch.to_digit(10) {
            Some(d) => SlotKind::Digit {
                reel: Box::new(AnimatedNumber::with_tolerance(d as f32, roll_curve, 1e-3)),
                target: d as u8,
            },
            None => SlotKind::Static(ch),
        };
        let mut opacity = AnimatedNumber::with_tolerance(0.0, fade_curve, 1e-3);
        opacity.set_target(1.0);
        let mut width = AnimatedNumber::with_tolerance(0.0, roll_curve, 0.05);
        let width_pending = match target_width {
            Some(w) => {
                width.set_target(w);
                false
            }
            None => true,
        };
        Self { kind, target_char: ch, opacity, width, width_pending, leaving: false }
    }

    fn is_moving(&self) -> bool {
        let reel_moving = matches!(&self.kind, SlotKind::Digit { reel, .. } if reel.is_moving());
        reel_moving || self.opacity.is_moving() || self.width.is_moving()
    }

    fn next_frame(&self) -> NextFrame {
        let reel_next = match &self.kind {
            SlotKind::Digit { reel, .. } => reel.next_frame(),
            SlotKind::Static(_) => NextFrame::Idle,
        };
        combine_next_frame(
            reel_next,
            combine_next_frame(self.opacity.next_frame(), self.width.next_frame()),
        )
    }
}

/// 依据自定义曲线派生淡入淡出曲线：同步继承用户设置的延迟与帧率上限，避免淡入淡出把限帧动画拉回满帧
fn fade_curve_for(custom: Option<Curve>) -> Curve {
    let mut fade = match custom {
        Some(Curve::Tween(t)) => Tween::new(t.duration).ease_out(),
        _ => match crate::motion::fade(160) {
            Curve::Tween(t) => t,
            other => return other,
        },
    };
    if let Some(c) = custom {
        if !c.delay().is_zero() {
            fade = fade.delay(c.delay());
        }
        if let Some(fps) = c.max_frame_rate() {
            fade = fade.max_frame_rate(fps);
        }
    }
    fade.into()
}

// ---- 共享滚动状态 ----

struct RollingState {
    /// 已同步到槽位的最新整串
    text: String,
    /// 从右往左编号的槽位：`slots[0]` 是最右位
    slots: Vec<Slot>,
    custom_curve: Option<Curve>,
    digit_width: f32,
    line_height: f32,
    baseline: f32,
    char_widths: HashMap<char, f32>,
    metrics_ready: bool,
    metrics_dirty: bool,
    pending_dirty: Dirty,
}

impl RollingState {
    fn new(initial: String, custom_curve: Option<Curve>) -> Self {
        let roll_curve = custom_curve.unwrap_or_else(crate::motion::slide);
        let fade_curve = fade_curve_for(custom_curve);
        let slots: Vec<Slot> = initial
            .chars()
            .rev()
            .map(|ch| Slot::initial(ch, 0.0, roll_curve, fade_curve))
            .collect();
        Self {
            text: initial,
            slots,
            custom_curve,
            digit_width: 0.0,
            line_height: 0.0,
            baseline: 0.0,
            char_widths: HashMap::new(),
            metrics_ready: false,
            metrics_dirty: true,
            pending_dirty: Dirty::empty(),
        }
    }

    fn roll_curve(&self) -> Curve {
        self.custom_curve.unwrap_or_else(crate::motion::slide)
    }

    fn fade_curve(&self) -> Curve {
        fade_curve_for(self.custom_curve)
    }

    fn cached_width(&self, ch: char) -> Option<f32> {
        if !self.metrics_ready {
            return None;
        }
        if ch.is_ascii_digit() {
            Some(self.digit_width)
        } else {
            self.char_widths.get(&ch).copied()
        }
    }

    fn next_frame(&self) -> NextFrame {
        self.slots
            .iter()
            .fold(NextFrame::Idle, |acc, s| combine_next_frame(acc, s.next_frame()))
    }

    /// 同步新字符串到从右往左编号的槽位；返回是否需要通过 `wake` 立即唤醒一次树外更新（无动画时立刻重绘/重排）
    fn sync_text(&mut self, next: String) -> bool {
        if next == self.text {
            return false;
        }
        let dir = compare_value(&self.text, &next);
        self.text = next;
        let roll_curve = self.roll_curve();
        let fade_curve = self.fade_curve();

        let chars: Vec<char> = self.text.chars().rev().collect();
        let new_len = chars.len();
        let mut layout_changed = false;

        // 1. 更新已有槽位 & 新增高位（淡入）
        for (pos, ch) in chars.into_iter().enumerate() {
            let target_w = self.cached_width(ch);
            if pos < self.slots.len() {
                let slot = &mut self.slots[pos];
                let was_leaving = slot.leaving;
                slot.leaving = false;
                if was_leaving {
                    slot.opacity.set_target_with(1.0, fade_curve);
                }
                let old_char = slot.target_char;
                slot.target_char = ch;
                match (&mut slot.kind, ch.to_digit(10)) {
                    (SlotKind::Digit { reel, target }, Some(d)) => {
                        let d = d as u8;
                        if d != *target {
                            let step_dir = if dir != 0 {
                                dir
                            } else if d > *target {
                                1
                            } else {
                                -1
                            };
                            let next_reel = next_reel_target(reel.value(), d, step_dir);
                            *target = d;
                            reel.set_target_with(next_reel, roll_curve);
                        }
                    }
                    // 非数字字符不滚，直接换；数字与非数字互换也不滚
                    (_, Some(d)) => {
                        slot.kind = SlotKind::Digit {
                            reel: Box::new(AnimatedNumber::with_tolerance(d as f32, roll_curve, 1e-3)),
                            target: d as u8,
                        };
                    }
                    (_, None) => {
                        slot.kind = SlotKind::Static(ch);
                    }
                }
                if old_char != ch || was_leaving {
                    match target_w {
                        Some(w) => {
                            slot.width_pending = false;
                            if (slot.width.target() - w).abs() > 0.05 {
                                slot.width.set_target_with(w, roll_curve);
                                layout_changed = true;
                            }
                        }
                        None => {
                            slot.width_pending = true;
                            layout_changed = true;
                        }
                    }
                }
            } else {
                self.slots.push(Slot::entering(ch, target_w, roll_curve, fade_curve));
                layout_changed = true;
            }
        }

        // 2. 多出的旧高位淡出并平滑收缩宽度
        for slot in self.slots.iter_mut().skip(new_len) {
            if !slot.leaving {
                slot.leaving = true;
                slot.opacity.set_target_with(0.0, fade_curve);
                slot.width.set_target_with(0.0, roll_curve);
                layout_changed = true;
            }
        }

        // 在减少动态效果、without_animation 或零时长曲线下各轨道会立刻停稳，顺手清理尾部退场槽位
        self.settle_slots();

        self.pending_dirty |= Dirty::PAINT | Dirty::ACCESSIBILITY;
        if layout_changed {
            self.pending_dirty |= Dirty::LAYOUT;
        }
        // 如果没有任何轨道在动（例如纯非数字等宽字符替换、减少动态效果或 without_animation），唤醒一次 update 立即生效；
        // 有轨道在动时由 `next_frame` 决定是否要帧（动画时钟暂停时不唤醒）
        !self.slots.iter().any(Slot::is_moving)
    }

    /// 清理已经完全淡出并缩宽完成的尾部槽位，并将静止的数字滚轮归一化到 `[0, 10)`
    fn settle_slots(&mut self) {
        while self.slots.last().is_some_and(|s| s.leaving && !s.is_moving()) {
            self.slots.pop();
        }
        for slot in &mut self.slots {
            if let SlotKind::Digit { reel, target } = &mut slot.kind
                && !reel.is_moving()
            {
                reel.jump(*target as f32);
            }
        }
    }
}

// ---- ElementKind 实现 ----

struct RollingNumberKind {
    state: Rc<RefCell<RollingState>>,
    wake: Signal<u64>,
    watcher: Option<Effect>,
    drawing: Drawing,
}

impl Drop for RollingNumberKind {
    fn drop(&mut self) {
        if let Some(effect) = self.watcher.take() {
            effect.dispose();
        }
    }
}

impl RollingNumberKind {
    fn text_style() -> CanvasTextStyle {
        CanvasTextStyle::default().tabular_numbers(true).align(Align::Center, Align::Baseline)
    }
}

/// 基于当前滚轮位置 `current` 和滚动方向 `dir`（`+1` 往上 / `-1` 往下），找最近的同余目标整数。
/// 保证 `|target - current| <= 10`，快速连续变化时不会堆积滞后圈数。
fn next_reel_target(current: f32, digit: u8, dir: i8) -> f32 {
    let d = i64::from(digit);
    if dir >= 0 {
        let base = current.floor() as i64;
        let rem = base.rem_euclid(10);
        let mut candidate = base + (d - rem).rem_euclid(10);
        if (candidate as f32) <= current + 1e-4 {
            candidate += 10;
        }
        candidate as f32
    } else {
        let base = current.ceil() as i64;
        let rem = base.rem_euclid(10);
        let mut candidate = base - (rem - d).rem_euclid(10);
        if (candidate as f32) >= current - 1e-4 {
            candidate -= 10;
        }
        candidate as f32
    }
}

impl ElementKind for RollingNumberKind {
    fn name(&self) -> &'static str {
        "rolling_number"
    }

    fn hooks(&self) -> KindHooks {
        KindHooks::TICK | KindHooks::UPDATE
    }

    fn restyle(&mut self, cx: &StyleContext) -> Dirty {
        if self.drawing.restyle(cx) {
            let mut s = self.state.borrow_mut();
            s.char_widths.clear();
            s.metrics_ready = false;
            s.metrics_dirty = true;
            Dirty::LAYOUT | Dirty::PAINT
        } else {
            Dirty::empty()
        }
    }

    fn refresh_fonts(&mut self) -> Dirty {
        let mut s = self.state.borrow_mut();
        s.char_widths.clear();
        s.metrics_ready = false;
        s.metrics_dirty = true;
        Dirty::LAYOUT | Dirty::PAINT
    }

    fn update(&mut self, cx: &mut UpdateContext) {
        let _ = self.wake.get();
        let pending = {
            let mut s = self.state.borrow_mut();
            std::mem::replace(&mut s.pending_dirty, Dirty::empty())
        };
        if pending.contains(Dirty::LAYOUT) {
            cx.request_layout();
        }
        if pending.contains(Dirty::ACCESSIBILITY) {
            cx.request_accessibility();
        }
    }

    fn tick(&mut self, cx: &TickContext) -> Dirty {
        let mut s = self.state.borrow_mut();
        let mut dirty = std::mem::replace(&mut s.pending_dirty, Dirty::empty());
        let mut any_paint = false;
        let mut any_layout = false;
        for slot in &mut s.slots {
            if let SlotKind::Digit { reel, .. } = &mut slot.kind
                && reel.step(cx)
            {
                any_paint = true;
            }
            if slot.opacity.step(cx) {
                any_paint = true;
            }
            if slot.width.step(cx) {
                any_layout = true;
                any_paint = true;
            }
        }
        s.settle_slots();

        if any_layout {
            dirty |= Dirty::LAYOUT;
        }
        if any_paint {
            dirty |= Dirty::PAINT;
        }
        dirty
    }

    fn next_frame(&self, _now: Duration) -> NextFrame {
        self.state.borrow().next_frame()
    }

    fn measure(&mut self, cx: &mut MeasureContext, known: [Option<f32>; 2], _available: [AvailableSpace; 2]) -> [f32; 2] {
        let mut s = self.state.borrow_mut();
        let style = Self::text_style();
        let was_dirty = s.metrics_dirty || !s.metrics_ready;
        if was_dirty {
            let mut max_w = 0.0_f32;
            let mut line_h = 0.0_f32;
            let mut base = 0.0_f32;
            let mut buf = [0u8; 4];
            for d in '0'..='9' {
                let text = d.encode_utf8(&mut buf);
                let m = cx.measure_text_in(&self.drawing, text, &style, None);
                max_w = max_w.max(m.width);
                line_h = line_h.max(m.height);
                base = base.max(m.baseline);
            }
            s.digit_width = max_w;
            s.line_height = line_h;
            s.baseline = base;
            s.metrics_ready = true;
            s.metrics_dirty = false;
        }

        let roll_curve = s.roll_curve();
        let digit_width = s.digit_width;
        let mut buf = [0u8; 4];
        let RollingState { slots, char_widths, .. } = &mut *s;
        for slot in slots.iter_mut() {
            let ch = slot.target_char;
            let ch_w = if ch.is_ascii_digit() {
                digit_width
            } else {
                *char_widths.entry(ch).or_insert_with(|| {
                    let text = ch.encode_utf8(&mut buf);
                    cx.measure_text_in(&self.drawing, text, &style, None).width
                })
            };
            if was_dirty {
                if !slot.leaving {
                    slot.width.jump(ch_w);
                }
                slot.width_pending = false;
            } else if slot.width_pending {
                slot.width_pending = false;
                if !slot.leaving {
                    slot.width.set_target_with(ch_w, roll_curve);
                }
            }
        }

        let total_width: f32 = s.slots.iter().map(|slot| slot.width.value().max(0.0)).sum();
        let width = known[0].unwrap_or_else(|| total_width.ceil());
        let height = known[1].unwrap_or_else(|| s.line_height.ceil());
        [width, height]
    }

    fn baselines(&self) -> Option<(f32, f32)> {
        let s = self.state.borrow();
        (s.line_height > 0.0).then_some((s.baseline, s.baseline))
    }

    fn paint(&mut self, cx: &mut PaintContext) {
        let s = self.state.borrow();
        let content = cx.content_rect();
        if content.width <= 0.0 || content.height <= 0.0 || s.line_height <= 0.0 {
            return;
        }
        let style = Self::text_style();
        let line_h = s.line_height;
        let base_y = content.y + s.baseline;
        let slots = &s.slots;
        self.drawing.record(cx.size(), cx.scale_factor(), |canvas| {
            canvas.clip_rect(content.x, content.y, content.width, content.height);
            let mut x = content.x;
            let mut buf = [0u8; 4];
            for slot in slots.iter().rev() {
                let w = slot.width.value().max(0.0);
                let alpha = slot.opacity.value().clamp(0.0, 1.0);
                if w > 0.01 && alpha > 1e-3 {
                    canvas.save();
                    canvas.clip_rect(x, content.y, w, line_h);
                    canvas.opacity(alpha);
                    let cx_x = x + w * 0.5;
                    match &slot.kind {
                        SlotKind::Digit { reel, .. } => {
                            let pos = reel.value();
                            let k = pos.floor() as i64;
                            let frac = pos - pos.floor();
                            let d0 = (b'0' + k.rem_euclid(10) as u8) as char;
                            let s0 = d0.encode_utf8(&mut buf);
                            canvas.text(cx_x, base_y - frac * line_h, s0, &style);
                            if frac > 1e-3 {
                                let d1 = (b'0' + (k + 1).rem_euclid(10) as u8) as char;
                                let s1 = d1.encode_utf8(&mut buf);
                                canvas.text(cx_x, base_y + (1.0 - frac) * line_h, s1, &style);
                            }
                        }
                        SlotKind::Static(ch) => {
                            let s0 = ch.encode_utf8(&mut buf);
                            canvas.text(cx_x, base_y, s0, &style);
                        }
                    }
                    canvas.restore();
                }
                x += w;
            }
        });
        self.drawing.paint(cx);
    }

    fn unmount(&mut self, cx: &mut UnmountContext) {
        if let Some(effect) = self.watcher.take() {
            effect.dispose();
        }
        self.drawing.release(cx);
    }

    fn describe(&self, info: &mut KindInfo) {
        let s = self.state.borrow();
        let current = s.text.clone();
        let animating = s.slots.iter().any(Slot::is_moving);
        info.summary = Some(current.clone());
        info.text = Some(current);
        info.fields.push(("slots", s.slots.len().to_string()));
        info.fields.push(("animating", animating.to_string()));
    }

    fn accessibility_provider(&self) -> Option<&dyn AccessibilityProvider> {
        Some(self)
    }
}

impl AccessibilityProvider for RollingNumberKind {
    fn role(&self) -> Option<accesskit::Role> {
        Some(accesskit::Role::Label)
    }

    fn write_node(&self, node: &mut accesskit::Node, _cx: &AccessibilityContext) {
        node.set_label(self.state.borrow().text.clone());
    }
}
