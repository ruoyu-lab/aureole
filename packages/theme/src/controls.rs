//! 基础控件：描边的、填充的，胶囊形时两头的圆角和留白。

use aureole::parts;
use aureole::prelude::*;
use aureole::theme::{palette, tone};
use aureole::{Appearance, appearance};

use crate::{Controls, Corners, Groups, Look, Size, pick};

pub(crate) fn apply(theme: Theme, look: Look) -> Theme {
    let checkbox_radius = match look.corners {
        Corners::None => 0.0,
        Corners::Small => 3.0,
        Corners::Medium => 4.0,
        Corners::Large | Corners::Pill => 5.0,
    };
    let theme = theme
        .part(&parts::checkbox::BOX, move |s| s.radius(checkbox_radius))
        // 深色时选中的一块温和抬升，不发灰刺眼
        .part(&parts::segmented::INDICATOR, |s| {
            s.background(pick(Color::WHITE, Color::hex(0x3a3a3a)))
                .border_color(Color::TRANSPARENT)
                .shadow(move || {
                    if appearance() == Appearance::Dark {
                        Shadow::new(0.0, 1.0, 3.0, Color::rgba(0, 0, 0, 0.34))
                    } else {
                        Shadow::new(0.0, 1.0, 3.0, Color::rgba(0, 0, 0, 0.14))
                    }
                })
        });
    // 浅底的分组里，分段控件的槽深一档才看得出来；深色下用微凹深槽拉开立体层次
    let theme = if look.groups == Groups::Soft {
        theme.part(&parts::segmented::ROOT, |s| {
            s.background(|| if appearance() == Appearance::Dark { Color::hex(0x1b1b1b) } else { palette().fill_pressed })
        })
    } else {
        theme
    };
    let theme = match look.controls {
        Controls::Outlined => theme.part(&parts::button::ROOT, |s| {
            s.background(tone(|p| p.surface))
                .border_color(tone(|p| p.border))
                .font_weight(500.0)
                .shadow(Shadow::new(0.0, 1.0, 1.5, Color::rgba(0, 0, 0, 0.04)))
                .hovered(|s| s.background(tone(|p| p.fill)))
                .pressed(|s| s.background(tone(|p| p.fill_pressed)))
        }),
        Controls::Filled => filled(theme, look.groups),
    };
    let theme = if look.size == Size::Small {
        theme.part(&parts::button::ROOT, |s| s.padding_x(10)).part(&parts::text_field::ROOT, |s| s.padding_x(8))
    } else {
        theme
    };
    let theme = if aureole::capabilities().touch_primary {
        theme.part(&parts::button::ROOT, |s| s.min_height(44).min_width(44))
    } else {
        theme
    };
    if look.corners == Corners::Pill { pill(theme, look.size) } else { theme }
}

fn filled(theme: Theme, groups: Groups) -> Theme {
    theme
        .part(&parts::field::ROOT, move |s| match groups {
            // 浅底分组里：浅色用纯白表面配淡边，深色用微凹暗槽配柔和细边，避免控件与组底融为一体
            Groups::Soft => s
                .background(|| if appearance() == Appearance::Dark { Color::hex(0x1c1c1c) } else { palette().surface })
                .border_color(|| if appearance() == Appearance::Dark { Color::hex(0x333333) } else { palette().fill_pressed })
                .hovered(|s| s.border_color(|| if appearance() == Appearance::Dark { Color::hex(0x464646) } else { palette().border })),
            _ => s.background(tone(|p| p.fill)).border_color(Color::TRANSPARENT).hovered(|s| s.background(tone(|p| p.fill_pressed)).border_color(Color::TRANSPARENT)),
        })
        // 有焦点时回到主底面，描边换成强调色（描边是默认的样子给的）
        .part(&parts::text_field::ROOT, |s| s.focused(|s| s.background(|| if appearance() == Appearance::Dark { palette().background } else { palette().surface })))
        .part(&parts::text_area::ROOT, |s| s.focused(|s| s.background(|| if appearance() == Appearance::Dark { palette().background } else { palette().surface })))
        // 次要按钮：强调色的淡底、强调色的字
        .part(&parts::button::ROOT, |s| {
            s.background(tone(|p| p.accent_soft))
                .color(tone(|p| p.accent_text))
                .border_color(Color::TRANSPARENT)
                .font_weight(500.0)
                .hovered(|s| s.background(tone(|p| p.accent_soft_pressed)).border_color(Color::TRANSPARENT))
                .pressed(|s| s.background(tone(|p| p.accent_soft_pressed)).border_color(Color::TRANSPARENT))
        })
        .part(&parts::select::LIST, |s| s.border_color(Color::TRANSPARENT))
        .part(&parts::calendar::ROOT, |s| s.border_color(Color::TRANSPARENT))
        .part(&parts::color::PANEL, |s| s.border_color(Color::TRANSPARENT))
}

/// 两头全圆：字离边远一点；多行的、弹出来的块不能跟着全圆
fn pill(theme: Theme, size: Size) -> Theme {
    let small = size == Size::Small;
    theme
        .part(&parts::text_field::ROOT, move |s| s.padding_x(if small { 12 } else { 14 }))
        .part(&parts::text_area::ROOT, |s| s.radius(12).padding_x(12))
        .part(&parts::button::ROOT, move |s| s.padding_x(if small { 14 } else { 16 }))
        .part(&aureole_kit::parts::tag::ROOT, move |s| s.radius(if small { 10 } else { 11 }).padding_x(if small { 8 } else { 10 }))
        .part(&aureole_kit::parts::search::ROOT, |s| s.padding_x(12))
        .part(&aureole_kit::parts::tree::ROW, |s| s.radius(10))
}
