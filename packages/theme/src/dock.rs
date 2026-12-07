//! 工作台停靠布局（`aureole-dock`）在 [`Look`] 下的外观调优：
//! 浮岛卡片与系统通透材质底板自然分离（纯白无边框卡面 + 柔和微投影），
//! 胶囊 / 极简下划线 / 连接式 / 弧角曲面四种标签形态均与当前 `Look` 的圆角、字号与浅深色调色板联动。

use aureole::prelude::*;
use aureole::theme::tone;
use aureole::{Appearance, appearance};
use aureole_dock::parts as dock;

use crate::{Look, Sidebar, pick};

/// 深色面板卡片主面（纯中性炭灰，与 `Look` 深色 `p.background` 严格同色，保证头部、弧角活动标签与内嵌 `page` 无缝融合）
const DARK_PANEL: Color = Color::hex(0x1f1f1f);

pub(crate) fn apply(theme: Theme, look: Look) -> Theme {
    let [radius, panel_radius] = look.corners.radii(look.size);
    let tab_font = (look.size.font_size() - 1.0).max(11.0);

    let card_shadow_light = [
        Shadow::new(0.0, 1.0, 2.0, Color::rgba(15, 23, 42, 0.045)),
        Shadow::new(0.0, 2.0, 6.0, Color::rgba(15, 23, 42, 0.025)),
    ];
    let card_shadow_dark = [
        Shadow::new(0.0, 1.0, 2.0, Color::rgba(0, 0, 0, 0.36)),
        Shadow::new(0.0, 3.0, 10.0, Color::rgba(0, 0, 0, 0.26)),
    ];
    let float_idle_shadow = [
        Shadow::new(0.0, 2.0, 8.0, Color::rgba(0, 0, 0, 0.12)),
        Shadow::new(0.0, 14.0, 36.0, Color::rgba(0, 0, 0, 0.28)),
    ];
    let float_active_shadow = [
        Shadow::new(0.0, 4.0, 12.0, Color::rgba(0, 0, 0, 0.18)),
        Shadow::new(0.0, 20.0, 48.0, Color::rgba(0, 0, 0, 0.36)),
    ];

    let root_bg = match look.sidebar {
        Sidebar::Dark => theme.part(&dock::ROOT, |s| s.background(pick(Color::hex(0xf0f2f5), Color::hex(0x111111)))),
        Sidebar::Tinted => theme.part(&dock::ROOT, |s| s.background(tone(|p| p.accent_soft))),
        _ => theme.part(&dock::ROOT, |s| {
            let opaque_canvas = pick(Color::hex(0xe2e6ee), Color::hex(0x0e0e0e));
            s.background(move || {
                if aureole::current_window().is_some_and(|w| !w.backdrop().is_opaque()) {
                    Color::TRANSPARENT
                } else {
                    opaque_canvas()
                }
            })
        }),
    };

    root_bg
        .part(&dock::GROUP, move |s| {
            s.background(pick(Color::WHITE, DARK_PANEL))
                .shadow(move || if appearance() == Appearance::Dark { card_shadow_dark } else { card_shadow_light })
        })
        .part(&dock::GROUP_BORDER, |s| {
            s.border_color(pick(Color::rgba(15, 23, 42, 0.075), Color::hex(0x303030)))
        })
        .part(&dock::HEADER, |s| s.background(pick(Color::WHITE, DARK_PANEL)))
        .part(&dock::HEADER_ATTACHED, |s| s.background(pick(Color::hex(0xf3f5f8), Color::hex(0x161616))))
        .part(&dock::HEADER_CURVED, |s| s.background(pick(Color::hex(0xe8ecf2), Color::hex(0x141414))))
        .part(&dock::HEADER_LINE, |s| {
            s.background(pick(Color::rgba(15, 23, 42, 0.065), Color::hex(0x292929)))
        })
        .part(&dock::TAB, move |s| {
            s.font_size(tab_font)
                .hovered(|h| h.background(pick(Color::rgba(15, 23, 42, 0.045), Color::hex(0x282828))).color(tone(|p| p.text)))
        })
        .part(&dock::TAB_CURVED, move |s| {
            s.font_size(tab_font).hovered(|h| h.color(tone(|p| p.text)))
        })
        .part(&dock::TAB_CURVED_HOVER, |s| {
            let fill = pick(Color::hex(0xf4f6f9), Color::hex(0x1a1a1a));
            s.background(fill.clone()).color(fill)
        })
        .part(&dock::TAB_PILL_ACTIVE, move |s| {
            s.font_size(tab_font)
                .font_weight(500.0)
                .background(pick(Color::hex(0xeef2f7), Color::hex(0x2e2e2e)))
                .color(tone(|p| p.text))
        })
        .part(&dock::TAB_UNDERLINE_ACTIVE, move |s| s.font_size(tab_font).font_weight(500.0).color(tone(|p| p.text)))
        .part(&dock::TAB_ACTIVE, move |s| {
            s.font_size(tab_font).font_weight(500.0).background(pick(Color::WHITE, DARK_PANEL)).color(tone(|p| p.text))
        })
        .part(&dock::TAB_CURVED_ACTIVE, move |s| {
            s.font_size(tab_font).font_weight(500.0).background(pick(Color::WHITE, DARK_PANEL)).color(tone(|p| p.text))
        })
        .part(&dock::TAB_CURVED_EAR, |s| s.color(pick(Color::WHITE, DARK_PANEL)))
        .part(&dock::TAB_DIVIDER, |s| {
            s.background(pick(Color::rgba(15, 23, 42, 0.24), Color::hex(0x363636)))
        })
        .part(&dock::TAB_CLOSE, |s| {
            s.hovered(|h| h.background(pick(Color::rgba(15, 23, 42, 0.06), Color::hex(0x343434))).color(tone(|p| p.text)))
                .pressed(|p| p.background(pick(Color::rgba(15, 23, 42, 0.11), Color::hex(0x3e3e3e))).color(tone(|t| t.text)))
        })
        .part(&dock::ACTION_BUTTON, |s| {
            s.hovered(|h| h.background(pick(Color::rgba(15, 23, 42, 0.06), Color::hex(0x343434))).color(tone(|p| p.text)))
                .pressed(|p| p.background(pick(Color::rgba(15, 23, 42, 0.11), Color::hex(0x3e3e3e))).color(tone(|t| t.text)))
        })
        .part(&dock::SASH, |s| {
            s.background(pick(Color::rgba(15, 23, 42, 0.08), Color::hex(0x2b2b2b)))
                .hovered(|h| h.background(tone(|p| p.accent)))
                .selected(|sel| sel.background(tone(|p| p.accent)))
        })
        .part(&dock::FLOATING, move |s| {
            s.radius(panel_radius)
                .background(pick(Color::WHITE, Color::hex(0x242424)))
                .shadow(float_idle_shadow)
                .selected(move |sel| sel.shadow(float_active_shadow))
        })
        .part(&dock::FLOATING_BORDER, |s| {
            s.border_color(pick(Color::rgba(15, 23, 42, 0.09), Color::hex(0x383838)))
                .selected(|sel| sel.border_color(tone(|p| p.accent)))
        })
        .part(&dock::DROP_PREVIEW, move |s| s.radius(radius.min(8.0)))
        .part(&dock::GHOST, move |s| s.radius(radius.min(8.0)).font_size(tab_font))
}
