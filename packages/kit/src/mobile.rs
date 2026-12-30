//! 移动端与触摸设备适配辅助：安全区与软键盘留白、触摸热区扩展、窄屏底部弹出面板（支持跟手下拉关闭）。

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use aureole::prelude::*;
use aureole::theme::tone;
use aureole::{Curve, GesturePhase, capabilities, keyboard_inset, safe_area, window_size, without_animation};

/// 触摸设备最小点按目标边长（逻辑像素）
pub(crate) const TOUCH_TARGET: f32 = 44.0;
/// 窄屏断点（逻辑像素），与 `Shell` 窄屏侧栏断点保持一致
pub(crate) const NARROW_WIDTH: f32 = 640.0;
/// 下拉关闭的位移阈值（逻辑像素）
const DISMISS_DISTANCE: f32 = 96.0;
/// 下拉关闭的速度阈值（逻辑像素/秒）
const DISMISS_VELOCITY: f32 = 420.0;

thread_local! {
    /// 标记当前处于已统一处理底部安全区与键盘偏移的 `Shell` 内部，避免 `Page::actions` 重复留白
    static IN_SHELL_BOTTOM: Cell<bool> = const { Cell::new(false) };
}

/// 在 `f` 期间标记外层外壳已经处理了底部安全区与键盘偏移
pub(crate) fn with_shell_bottom<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            let _ = IN_SHELL_BOTTOM.try_with(|flag| flag.set(self.0));
        }
    }
    let prev = IN_SHELL_BOTTOM.with(|flag| flag.replace(true));
    let _reset = Reset(prev);
    f()
}

/// 外层是否已统一处理底部安全区与键盘
pub(crate) fn shell_handles_bottom() -> bool {
    IN_SHELL_BOTTOM.with(Cell::get)
}

/// 当前平台是否以手指触摸为主要交互方式（iOS 等移动设备）
pub(crate) fn is_touch() -> bool {
    capabilities().touch_primary
}

/// 当前窗口是否处于窄屏（手机）宽度
pub(crate) fn is_narrow() -> bool {
    window_size()[0] < NARROW_WIDTH
}

/// 软键盘弹出/收起过渡曲线（约 0.25 秒；开启减少动态效果时立即到位）
pub(crate) fn keyboard_curve() -> Curve {
    if aureole::is_motion_reduced() {
        Tween::new(Duration::ZERO).into()
    } else {
        Tween::new(Duration::from_millis(250)).ease_out().into()
    }
}

/// 底部需要让开的高度：底部安全区（Home 横条）与软键盘高度取较大值
pub(crate) fn bottom_clearance() -> f32 {
    safe_area().bottom.max(keyboard_inset())
}

/// 在触摸设备上把尺寸小于 44×44 的交互元素扩出透明 44×44 点按热区，视觉尺寸和周围排版间距保持不变；
/// 桌面设备上原样返回 `visual`
pub(crate) fn touch_hit_box(visual: Element, visual_w: f32, visual_h: f32) -> Element {
    if !is_touch() {
        return visual;
    }
    let dx = ((TOUCH_TARGET - visual_w) * 0.5).max(0.0);
    let dy = ((TOUCH_TARGET - visual_h) * 0.5).max(0.0);
    if dx == 0.0 && dy == 0.0 {
        return visual;
    }
    row()
        .size(visual_w.max(TOUCH_TARGET), visual_h.max(TOUCH_TARGET))
        .margin_left(-dx)
        .margin_right(-dx)
        .margin_top(-dy)
        .margin_bottom(-dy)
        .shrink(0)
        .align(Align::Center)
        .justify(Justify::Center)
        .child(visual)
}

/// 判断下拉关闭手势在松手时是否应关闭面板（纯函数，供单元测试覆盖）
pub(crate) fn should_dismiss_sheet(translation_y: f32, velocity_y: f32) -> bool {
    velocity_y > DISMISS_VELOCITY || (translation_y > DISMISS_DISTANCE && velocity_y >= -80.0)
}

/// 计算跟手下拉位移：向下拖动一比一跟手，向上反拉给克制的阻尼
pub(crate) fn sheet_drag_offset(translation_y: f32) -> f32 {
    if translation_y >= 0.0 {
        translation_y
    } else {
        (translation_y * 0.12).max(-18.0)
    }
}

/// 窄屏（手机）底部弹出面板：
/// - 宽度铺满窗口，顶部带圆角、底边紧贴屏幕边缘（不露底部圆角缝）；
/// - 底部内边距自动让开 `safe_area().bottom` 与 `keyboard_inset()`（0.25 秒过渡）；
/// - 顶部带克制把手条，支持核心拖动手势跟手下拉，松手按速度与位移决定关闭或平滑弹回；
/// - 原地从下方滑入、原地向下滑出，退场不抖动不瞬移。
pub(crate) fn bottom_sheet(content: Element, on_dismiss: Rc<dyn Fn()>) -> Element {
    let m = aureole::theme::metrics();
    let plain = aureole::theme::is_unstyled();
    let top_radius = if plain || m.radius <= 0.0 { 0.0 } else { m.panel_radius.max(14.0) };
    let shown = signal(false);
    let drag_y = signal(0.0f32);
    let measured_h = signal(Rect::default());

    let hide_offset = move || {
        let h = measured_h.get().height;
        if h > 0.0 { h + 24.0 } else { 360.0 }
    };

    // 把手指示条（居中 36×4 胶囊）
    let handle = row()
        .width(pct(100))
        .height(20)
        .shrink(0)
        .align(Align::Center)
        .justify(Justify::Center)
        .child(rect().size(36, 4).radius(2).background(tone(|p| p.border)));

    // 内层卡片：底部多延出 top_radius 并被外层 clip(true) 裁掉，视觉上仅上方两角圆角、底部贴齐底边；
    // 拖动期间用 without_animation 实时跟手，松手未关闭时由 slide() 平滑弹回
    let card = column().width(pct(100)).background(tone(|p| p.surface));
    let card = if plain { card } else { card.radius(top_radius).border(1, tone(|p| p.line)).shadow(m.overlay_shadow) };
    let card = card
        .margin_bottom(-top_radius)
        .padding_bottom(top_radius)
        .child(handle)
        .child(content)
        .child(rect().height(bottom_clearance).shrink(0).transition(Property::Height, keyboard_curve()));

    let dismiss = on_dismiss.clone();
    let draggable = column()
        .width(pct(100))
        .translation_y(move || drag_y.get())
        .transition(Property::TranslationY, crate::motion::slide())
        .on_drag(move |e: &DragEvent| match e.phase {
            GesturePhase::Start => {
                // 仅在竖直向下拖动时接管手势，横向或向上滚动留给内部列表/滚动容器
                if e.delta[1] > 0.0 && e.delta[1].abs() >= e.delta[0].abs() {
                    e.claim_gesture();
                    without_animation(|| drag_y.set(sheet_drag_offset(e.translation[1])));
                } else {
                    e.decline_gesture();
                }
            }
            GesturePhase::Move => {
                without_animation(|| drag_y.set(sheet_drag_offset(e.translation[1])));
            }
            GesturePhase::End => {
                if should_dismiss_sheet(e.translation[1], e.velocity[1]) {
                    dismiss();
                } else {
                    drag_y.set(0.0);
                }
            }
            GesturePhase::Cancel => {
                drag_y.set(0.0);
            }
        })
        .child(card);

    column()
        .name("bottom_sheet")
        .width(move || window_size()[0])
        .max_height(move || (window_size()[1] - safe_area().top - 24.0).max(200.0))
        .clip(true)
        .report_bounds(measured_h)
        .translation_y(move || if shown.get() { 0.0 } else { hide_offset() })
        .transition(Property::TranslationY, crate::motion::slide())
        .on_mount(move || shown.set(true))
        .exit(Property::TranslationY, 360.0)
        .child(draggable)
}
