//! 官方基础图表包（`aureole-charts`）在 [`Look`] 下的外观调优：
//! 浮卡采用无边框柔和投影，图例与缩略滑块自动联动当前 `Look` 的强调色、圆角与疏密大小。

use aureole::prelude::*;
use aureole::theme::tone;
use aureole_charts::parts as charts;

use crate::{Look, pick};

pub(crate) fn apply(theme: Theme, look: Look) -> Theme {
    let [radius, panel_radius] = look.corners.radii(look.size);
    let tooltip_shadow = [
        Shadow::new(0.0, 2.0, 8.0, Color::rgba(0, 0, 0, 0.12)),
        Shadow::new(0.0, 10.0, 28.0, Color::rgba(0, 0, 0, 0.20)),
    ];
    let tooltip_radius = if panel_radius <= 0.0 { 0.0 } else { panel_radius.min(10.0) };
    let zoom_radius = if radius <= 0.0 { 0.0 } else { radius.min(8.0) };

    theme
        .part(&charts::TOOLTIP, move |s| {
            s.radius(tooltip_radius)
                .background(pick(Color::WHITE, Color::hex(0x2a2e36)))
                .shadow(tooltip_shadow)
        })
        .part(&charts::LEGEND_ITEM, |s| {
            s.hovered(|h| {
                h.background(pick(Color::rgba(15, 23, 42, 0.045), Color::rgba(255, 255, 255, 0.06)))
                    .color(tone(|p| p.text))
            })
        })
        .part(&charts::ZOOM_TRACK, move |s| {
            s.radius(zoom_radius)
                .background(pick(Color::hex(0xf4f6f9), Color::hex(0x191b1f)))
                .border(1, pick(Color::rgba(15, 23, 42, 0.07), Color::rgba(255, 255, 255, 0.08)))
        })
        .part(&charts::ZOOM_SELECTION, |s| {
            s.background(tone(|p| p.accent.with_alpha(0.14)))
                .border(1, tone(|p| p.accent.with_alpha(0.50)))
        })
        .part(&charts::ZOOM_HANDLE, |s| {
            s.background(pick(Color::WHITE, Color::hex(0x2b2e35)))
                .border(1, tone(|p| p.accent))
        })
        .part(&charts::VISUAL_MAP, |s| s.color(tone(|p| p.muted)))
        .part(&charts::GAUGE_VALUE, |s| s.color(tone(|p| p.text)))
        .part(&charts::GAUGE_LABEL, |s| s.color(tone(|p| p.muted)))
        .part(&charts::BREADCRUMB_ITEM, |s| {
            s.hovered(|h| {
                h.background(pick(Color::rgba(15, 23, 42, 0.05), Color::rgba(255, 255, 255, 0.07)))
                    .color(tone(|p| p.text))
            })
        })
}
