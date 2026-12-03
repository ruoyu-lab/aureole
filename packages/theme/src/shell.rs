//! 应用的骨架：侧栏的底、内容区的放法、分组和列表的边界。

use aureole::prelude::*;
use aureole::theme::{palette, tone};
use aureole_kit::parts;

use crate::{Content, Groups, Look, Sidebar, over_backdrop, pick};

/// 浮着的内容区离窗口边多远：很近，只露出一条边
const MARGIN: f32 = 6.0;

const CLEAR: Color = Color::TRANSPARENT;

pub(crate) fn apply(theme: Theme, look: Look) -> Theme {
    let theme = sidebar(theme, look.sidebar);
    let theme = top_bar(theme, look);
    let theme = content(theme, look);
    groups(theme, look.groups)
}

/// 顶上的标题栏和侧栏是一整块底；深色的侧栏除外，标题栏跟内容区（上面的字和按钮是按浅底配的）
fn top_bar(theme: Theme, look: Look) -> Theme {
    if look.sidebar == Sidebar::Dark {
        return theme.part(&parts::top_bar::ROOT, |s| s.background(tone(|p| p.background)));
    }
    let theme = theme.part(&parts::top_bar::ROOT, |s| s.background(CLEAR));
    match (look.sidebar, look.content) {
        // 浮起的内容区自己有边，淡彩的底和内容区分得开，都不用线
        (Sidebar::Tinted, _) | (_, Content::Floating) => theme.part(&parts::top_bar::LINE, |s| s.height(0)),
        _ => theme.part(&parts::top_bar::LINE, |s| s.background(pick(Color::rgba(0, 0, 0, 0.07), Color::rgba(255, 255, 255, 0.07)))),
    }
}

fn sidebar(theme: Theme, sidebar: Sidebar) -> Theme {
    const WHITE: fn(f32) -> Color = |a| Color::rgba(255, 255, 255, a);
    const BLACK: fn(f32) -> Color = |a| Color::rgba(0, 0, 0, a);
    let none = Shadow::new(0.0, 0.0, 0.0, CLEAR);
    match sidebar {
        Sidebar::Light => theme
            .part(&parts::shell::ROOT, |s| s.background(over_backdrop(WHITE(0.5), Color::rgba(22, 23, 25, 0.62))))
            // 窗口窄时盖在内容上面：选中的一项是白的，底要深一点
            .part(&parts::shell::SIDEBAR, |s| s.background(CLEAR).open(|s| s.background(pick(Color::hex(0xf3f4f5), Color::hex(0x242628)))))
            .part(&parts::shell::LINE, |s| s.background(pick(BLACK(0.06), WHITE(0.06))))
            .part(&parts::shell::ITEM, |s| {
                s.hovered(|s| s.background(pick(BLACK(0.035), WHITE(0.03))))
                    .selected(|s| s.background(pick(WHITE(0.95), WHITE(0.065))).shadow(Shadow::new(0.0, 1.0, 4.0, Color::rgba(16, 24, 32, 0.1))))
            }),
        Sidebar::Translucent => theme
            .part(&parts::shell::ROOT, |s| s.background(over_backdrop(CLEAR, CLEAR)))
            .part(&parts::shell::SIDEBAR, |s| s.background(CLEAR))
            .part(&parts::shell::LINE, |s| s.background(pick(BLACK(0.08), WHITE(0.08))))
            .part(&parts::shell::ITEM, move |s| s.hovered(|s| s.background(pick(BLACK(0.05), WHITE(0.035)))).selected(|s| s.background(pick(BLACK(0.085), WHITE(0.075))).shadow(none))),
        Sidebar::Tinted => theme
            .part(&parts::shell::ROOT, |s| s.background(tone(|p| p.accent_soft)))
            .part(&parts::shell::SIDEBAR, |s| s.background(tone(|p| p.accent_soft)).open(|s| s.background(tone(|p| p.accent_soft))))
            .part(&parts::shell::LINE, |s| s.background(CLEAR))
            .part(&parts::shell::ITEM, move |s| {
                s.hovered(|s| s.background(tone(|p| p.accent_soft_pressed)))
                    .selected(|s| s.background(tone(|p| p.accent)).color(tone(|p| p.on_accent)).shadow(none).hovered(|s| s.background(tone(|p| p.accent))))
            })
            .part(&parts::shell::ICON, |s| s.selected(|s| s.color(tone(|p| p.on_accent))))
            .part(&parts::shell::BADGE, |s| s.selected(|s| s.background(tone(|p| p.on_accent)).color(tone(|p| p.accent)))),
        Sidebar::Dark => {
            let (base, faint) = (Color::hex(0x1b2226), Color::hex(0x96a1a6));
            theme
                .part(&parts::shell::ROOT, move |s| s.background(base))
                .part(&parts::shell::SIDEBAR, move |s| s.background(base).open(|s| s.background(base)))
                .part(&parts::shell::LINE, |s| s.background(CLEAR))
                .part(&parts::shell::ITEM, move |s| {
                    s.color(Color::hex(0xd0d7da)).hovered(|s| s.background(Color::hex(0x262e33))).selected(|s| s.background(Color::hex(0x323c42)).color(Color::WHITE).shadow(none))
                })
                .part(&parts::shell::ICON, move |s| s.color(faint).selected(|s| s.color(Color::WHITE)))
                .part(&parts::shell::SECTION, move |s| s.color(Color::hex(0x7d898e)))
                .part(&parts::shell::FOOTER, move |s| s.color(faint))
                // 侧栏开着时按钮在深色的底上
                .part(&parts::shell::TOGGLE, move |s| s.open(|s| s.color(faint).hovered(|s| s.background(Color::hex(0x323c42)).color(Color::WHITE))))
        }
    }
}

fn content(theme: Theme, look: Look) -> Theme {
    match look.content {
        Content::Flush => theme.part(&parts::shell::CONTENT, |s| s.background(tone(|p| p.background))),
        Content::Floating => {
            let [_, radius] = look.corners.radii();
            theme
                .part(&parts::shell::LINE, |s| s.width(0))
                // 侧栏在旁边时它自己留了边；藏起来以后左边也留一条
                .part(&parts::shell::EDGE, |s| s.width(MARGIN).open(|s| s.width(0)))
                .part(&parts::shell::CONTENT, move |s| {
                    // 上面有标题栏时已经隔开了
                    s.margin_top(MARGIN)
                        .open(|s| s.margin_top(0))
                        .margin_right(MARGIN)
                        .margin_bottom(MARGIN)
                        .radius(radius)
                        .clip(true)
                        .background(tone(|p| p.background))
                        .shadow(Shadow::new(0.0, 1.0, 6.0, Color::rgba(16, 24, 32, 0.14)))
                })
        }
    }
}

fn groups(theme: Theme, groups: Groups) -> Theme {
    match groups {
        // 列表的行会盖住画在里面的描边，线画在外面一圈
        Groups::Outlined => [&parts::group::BOX, &parts::list::ROOT, &parts::sortable::ROOT, &parts::tree::BOX, &parts::empty::ROOT]
            .into_iter()
            .fold(theme, |theme, part| theme.part(part, |s| s.shadow(|| Shadow::new(0.0, 0.0, 0.0, palette().line).spread(1.0)))),
        Groups::Soft => {
            let soft = || pick(Color::hex(0xf7f8fa), Color::hex(0x242628));
            let theme = [&parts::group::BOX, &parts::check_list::HEADER, &parts::tree::BOX, &parts::empty::ROOT].into_iter().fold(theme, |theme, part| theme.part(part, move |s| s.background(soft())));
            theme.part(&parts::list::ROW, move |s| s.background(soft()).hovered(|s| s.background(tone(|p| p.fill_pressed))))
        }
        Groups::Lines => theme
            .part(&parts::group::BOX, |s| s.radius(0).padding_x(4).background(CLEAR))
            .part(&parts::tree::BOX, |s| s.radius(0).padding(0).background(CLEAR))
            .part(&parts::empty::ROOT, |s| s.background(CLEAR))
            .part(&parts::list::ROOT, |s| s.radius(0))
            .part(&parts::sortable::ROOT, |s| s.radius(0))
            .part(&parts::list::ROW, |s| s.padding_x(4).background(tone(|p| p.background)))
            .part(&parts::check_list::HEADER, |s| s.padding_x(4).background(tone(|p| p.background))),
    }
}
