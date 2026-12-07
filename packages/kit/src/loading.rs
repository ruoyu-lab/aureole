//! 加载中：转圈、整块"正在加载"、骨架（内容还没来时先占好位置）。
//! 转圈和骨架的呼吸是合成层上的动画（渲染线程推进，主线程不用每帧出帧）；"减少动态效果"时转圈慢下来、骨架不呼吸。

use std::f32::consts::TAU;
use std::time::Duration;

use aureole::prelude::*;

use crate::parts::loading as part;

/// 转圈：强调色的一段弧，一直转。直径 20，用 `.size(..)` 改
pub fn spinner() -> Element {
    let spinning = signal(false);
    let period = if aureole::is_motion_reduced() { 2400 } else { 800 };
    row()
        .style(&part::SPINNER.style())
        .accessibility_role(Role::ProgressIndicator)
        .accessibility_name(|| crate::texts::with_kit_texts(|t| t.loading.clone()))
        .child(crate::glyphs::arc())
        .rotation(move || rad(if spinning.get() { TAU } else { 0.0 }))
        .transition(Property::Rotation, Tween::new(Duration::from_millis(period)).linear().forever())
        .on_mount(move || spinning.set(true))
}

/// 整块的"正在加载"：转圈加一行字，在页面、列表的位置上居中
pub fn loading<S: Into<String> + 'static>(label: impl IntoProp<S>) -> Element {
    let spoken = crate::shared_text(label);
    let shown = spoken.clone();
    column()
        .style(&part::ROOT.style())
        .accessibility_role(Role::Status)
        .accessibility_live(Live::Polite)
        .accessibility_name(move || spoken())
        .child(spinner().accessibility_hidden(true))
        .child(text(move || shown()).style(&part::LABEL.style()))
}

/// 骨架的一块：内容还没来时占好位置（默认占满一行、高一行字），轻轻地呼吸。用 `.width(..)`、`.height(..)` 改大小
pub fn skeleton() -> Element {
    let shown = signal(false);
    let el = rect().style(&part::SKELETON.style()).accessibility_hidden(true);
    if aureole::is_motion_reduced() {
        return el;
    }
    el.opacity(move || if shown.get() { 0.45 } else { 1.0 })
        .transition(Property::Opacity, Tween::new(Duration::from_millis(900)).ease_in_out().alternate(true).forever())
        .on_mount(move || shown.set(true))
}

/// 几行字的骨架：最后一行短一些
pub fn skeleton_text(lines: usize) -> Element {
    (0..lines).fold(column().gap(8).accessibility_name(|| crate::texts::with_kit_texts(|t| t.loading.clone())), |el, i| {
        el.child(skeleton().width(pct(if i + 1 == lines && lines > 1 { 60.0 } else { 100.0 })))
    })
}
