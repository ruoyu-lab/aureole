//! 组件的动效：短、不弹跳，系统打开"减少动态效果"时全部立即到位。

use std::time::Duration;

use aureole::Curve;
use aureole::prelude::*;

/// 位置、大小变化（侧栏收起、标签下面那条滑过去）
pub(crate) fn slide() -> Curve {
    if aureole::is_motion_reduced() { Tween::new(Duration::ZERO).into() } else { Tween::new(Duration::from_millis(220)).ease_out().into() }
}

/// 淡入淡出
pub(crate) fn fade(ms: u64) -> Curve {
    if aureole::is_motion_reduced() { Tween::new(Duration::ZERO).into() } else { Tween::new(Duration::from_millis(ms)).ease_out().into() }
}

/// 挂上时从 `from` 的样子（透明、往下 `dy`、缩小到 `scale`）过渡到原样；卸载时退回去再卸载
pub(crate) fn enter(el: Element, dy: f32, scale: f32, ms: u64) -> Element {
    let shown = signal(false);
    el.opacity(move || if shown.get() { 1.0 } else { 0.0 })
        .translation_y(move || if shown.get() { 0.0 } else { dy })
        .scale(move || if shown.get() { 1.0 } else { scale })
        .transition(Property::Opacity, fade(ms))
        .transition(Property::TranslationY, fade(ms))
        .transition(Property::Scale, fade(ms))
        .on_mount(move || shown.set(true))
        .exit(Property::Opacity, 0.0)
        .exit(Property::TranslationY, dy)
        .exit(Property::Scale, scale)
}

/// 挂上时从右边 `dx` 处滑到原位；卸载时滑回去再卸载
pub(crate) fn slide_in(el: Element, dx: f32) -> Element {
    let shown = signal(false);
    el.translation_x(move || if shown.get() { 0.0 } else { dx }).transition(Property::TranslationX, slide()).on_mount(move || shown.set(true)).exit(Property::TranslationX, dx)
}
