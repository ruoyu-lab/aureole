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
});
