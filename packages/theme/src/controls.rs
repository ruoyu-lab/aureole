//! 基础控件：描边的、填充的，胶囊形时两头的圆角和留白。

use aureole::parts;
use aureole::prelude::*;
use aureole::theme::tone;

use crate::{Controls, Corners, Groups, Look, pick};

pub(crate) fn apply(theme: Theme, look: Look) -> Theme {
    let theme = theme
        .part(&parts::checkbox::BOX, |s| s.radius(5))
        // 深色时选中的一块比槽亮
        .part(&parts::segmented::INDICATOR, |s| s.background(pick(Color::WHITE, Color::hex(0x4b4f54))).border_color(Color::TRANSPARENT).shadow(Shadow::new(0.0, 1.0, 3.0, Color::rgba(0, 0, 0, 0.14))));
    // 浅底的分组里，分段控件的槽深一档才看得出来
    let theme = if look.groups == Groups::Soft { theme.part(&parts::segmented::ROOT, |s| s.background(tone(|p| p.fill_pressed))) } else { theme };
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
    if look.corners == Corners::Pill { pill(theme) } else { theme }
}

fn filled(theme: Theme, groups: Groups) -> Theme {
    theme
        .part(&parts::field::ROOT, move |s| match groups {
            // 浅底的分组里填充色和底分不开：用表面色，加一圈很浅的边（放在白的内容区上也看得出来）
            Groups::Soft => s.background(tone(|p| p.surface)).border_color(tone(|p| p.fill_pressed)).hovered(|s| s.border_color(tone(|p| p.border))),
            _ => s.background(tone(|p| p.fill)).border_color(Color::TRANSPARENT).hovered(|s| s.background(tone(|p| p.fill_pressed)).border_color(Color::TRANSPARENT)),
        })
        // 有焦点时回到表面的底，描边换成强调色（描边是默认的样子给的）
        .part(&parts::text_field::ROOT, |s| s.focused(|s| s.background(tone(|p| p.surface))))
        .part(&parts::text_area::ROOT, |s| s.focused(|s| s.background(tone(|p| p.surface))))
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
fn pill(theme: Theme) -> Theme {
    theme
        .part(&parts::text_field::ROOT, |s| s.padding_x(14))
        .part(&parts::text_area::ROOT, |s| s.radius(12).padding_x(12))
        .part(&parts::button::ROOT, |s| s.padding_x(16))
        .part(&aureole_kit::parts::tag::ROOT, |s| s.radius(11).padding_x(10))
        .part(&aureole_kit::parts::search::ROOT, |s| s.padding_x(12))
        .part(&aureole_kit::parts::tree::ROW, |s| s.radius(10))
}
