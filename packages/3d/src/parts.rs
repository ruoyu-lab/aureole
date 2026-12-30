//! `aureole-3d` 第 1 层全局外观定制部位（[`Part`]）：
//! 自动与当前 [`Theme`] 及 `aureole-theme` 浅深色调色板、圆角体系联动。

use aureole::prelude::*;
use aureole::theme::{Metrics, Part, tone};

/// 3D 视口外框容器（默认无硬框、支持随主题圆角裁剪与占满父容器）
pub static VIEWPORT: Part = Part::new("3d.viewport", |m: &Metrics| {
    Style::new().grow(1).min_width(0).min_height(0).radius(m.panel_radius).clip(true)
});

/// 叠加在 3D 视口角落的轻量悬浮状态胶囊（视角名/操作提示）
pub static HUD_PILL: Part = Part::new("3d.hud.pill", |m: &Metrics| {
    Style::new()
        .padding_x(10)
        .padding_y(4)
        .gap(6)
        .align(Align::Center)
        .radius(999)
        .background(|| {
            if aureole::appearance() == aureole::Appearance::Dark {
                Color::rgba(28, 28, 28, 0.80)
            } else {
                Color::rgba(255, 255, 255, 0.82)
            }
        })
        .border(1, tone(|p| p.line))
        .color(tone(|p| p.text))
        .font_size(m.small_font_size)
}).unstyled(|s, _| s.background(tone(|p| p.surface)).color(tone(|p| p.text)));

/// 框选矩形。无装饰时仅描出鼠标拖选边界。
pub static MARQUEE: Part = Part::new("3d.marquee", |_| {
    Style::new()
        .radius(4)
        .background(Color::rgba(59, 130, 246, 0.16))
        .border(1.5, Color::rgba(96, 165, 250, 0.92))
}).unstyled(|s, _| s.border(1.0, tone(|p| p.text)));

/// 编辑工具的测量标注。最小表面遮挡下方的场景内容。
#[cfg(feature = "editing")]
pub static MEASUREMENT: Part = Part::new("3d.measurement", |_| {
    Style::new()
        .radius(6)
        .background(Color::rgba(15, 23, 42, 0.86))
        .border(1.0, Color::rgba(148, 163, 184, 0.35))
        .color(Color::rgb(241, 245, 249))
}).unstyled(|s, _| s.background(tone(|p| p.surface)).color(tone(|p| p.text)));
