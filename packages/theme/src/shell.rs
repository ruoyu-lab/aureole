//! 应用的骨架：侧栏的底、内容区的放法、分组和列表的边界。

use aureole::prelude::*;
use aureole::theme::{palette, tone};
use aureole::{Appearance, appearance};
use aureole_kit::parts;

use crate::{Content, Groups, Look, Sidebar, over_backdrop, pick};

/// 浮着的内容区离窗口边多远：很近，只露出一条边
const MARGIN: f32 = 6.0;

const CLEAR: Color = Color::TRANSPARENT;

/// 深色透明叠层用的纯中性灰半透明基色（在线性空间混色，用低 alpha 中性灰避免发白或偏蓝）
const fn dark_tint(a: f32) -> Color {
    Color::rgba(180, 180, 180, a)
}

pub(crate) fn apply(theme: Theme, look: Look) -> Theme {
    let theme = sidebar(theme, look.sidebar);
    let theme = top_bar(theme, look);
    let theme = status_bar(theme, look);
    let theme = content(theme, look);
    groups(theme, look.groups)
}

/// 手机等无桌面窗口外框的触摸平台上，浮起内容区自动贴边铺满全屏（桌面保持原样）
fn effective_content(look: Look) -> Content {
    if aureole::capabilities().touch_primary { Content::Flush } else { look.content }
}

/// 顶上的标题栏和侧栏是一整块底；深色的侧栏除外，标题栏跟内容区（上面的字和按钮是按浅底配的）
fn top_bar(theme: Theme, look: Look) -> Theme {
    if look.sidebar == Sidebar::Dark {
        return theme.part(&parts::top_bar::ROOT, |s| s.background(tone(|p| p.background)));
    }
    let theme = theme.part(&parts::top_bar::ROOT, |s| s.background(CLEAR));
    match (look.sidebar, effective_content(look)) {
        // 浮起的内容区自己有边，淡彩的底和内容区分得开，都不用线
        (Sidebar::Tinted, _) | (_, Content::Floating) => theme.part(&parts::top_bar::LINE, |s| s.height(0)),
        _ => theme.part(&parts::top_bar::LINE, |s| s.background(pick(Color::rgba(0, 0, 0, 0.07), dark_tint(0.032)))),
    }
}

/// 底部系统材质状态栏与左侧栏、顶栏保持同一块底；深色侧栏时跟内容区走，保证浅色控件清晰可读
fn status_bar(theme: Theme, look: Look) -> Theme {
    if look.sidebar == Sidebar::Dark {
        return theme
            .part(&parts::status_bar::TRANSLUCENT, |s| s.background(tone(|p| p.background)))
            .part(&parts::status_bar::TRANSLUCENT_LINE, |s| s.background(tone(|p| p.line)));
    }
    let theme = theme
        .part(&parts::status_bar::TRANSLUCENT, |s| s.background(CLEAR))
        .part(&parts::status_bar::INTERACTIVE, |s| {
            s.color(tone(|p| p.muted))
                .hovered(|s| s.background(pick(Color::rgba(0, 0, 0, 0.06), dark_tint(0.04))).color(tone(|p| p.text)))
                .pressed(|s| s.background(pick(Color::rgba(0, 0, 0, 0.10), dark_tint(0.068))).color(tone(|p| p.text)))
        });
    match (look.sidebar, effective_content(look)) {
        // 浮起内容区底部已经自带圆角边与留白，淡彩底与内容区分得开，不再额外画细线
        (Sidebar::Tinted, _) | (_, Content::Floating) => theme.part(&parts::status_bar::TRANSLUCENT_LINE, |s| s.height(0)),
        _ => theme.part(&parts::status_bar::TRANSLUCENT_LINE, |s| s.background(pick(Color::rgba(0, 0, 0, 0.07), dark_tint(0.032)))),
    }
}

fn sidebar(theme: Theme, sidebar: Sidebar) -> Theme {
    const WHITE: fn(f32) -> Color = |a| Color::rgba(255, 255, 255, a);
    const BLACK: fn(f32) -> Color = |a| Color::rgba(0, 0, 0, a);
    let none = Shadow::new(0.0, 0.0, 0.0, CLEAR);
    // 左上角收起侧栏和工具按钮悬停时铺半透明灰底，在透明材质和纯白底上都看得清
    let theme = theme
        .part(&parts::shell::TOGGLE, |s| {
            s.hovered(|s| s.background(pick(BLACK(0.07), dark_tint(0.042))).color(tone(|p| p.text)))
                .pressed(|s| s.background(pick(BLACK(0.11), dark_tint(0.07))).color(tone(|p| p.text)))
        })
        .part(&parts::top_bar::LEADING_ITEM, |s| {
            s.hovered(|s| s.background(pick(BLACK(0.07), dark_tint(0.042))).color(tone(|p| p.text)))
                .pressed(|s| s.background(pick(BLACK(0.11), dark_tint(0.07))).color(tone(|p| p.text)))
        });
    match sidebar {
        Sidebar::Light => theme
            .part(&parts::shell::ROOT, |s| s.background(over_backdrop(WHITE(0.5), Color::rgba(14, 14, 14, 0.74))))
            // 窗口窄时盖在内容上面：选中的一项亮一档，底和主面一致
            .part(&parts::shell::SIDEBAR, |s| s.background(CLEAR).open(|s| s.background(pick(Color::hex(0xf3f4f5), Color::hex(0x1f1f1f)))))
            .part(&parts::shell::LINE, |s| s.background(pick(BLACK(0.06), dark_tint(0.026))))
            .part(&parts::shell::ITEM, |s| {
                s.hovered(|s| s.background(pick(BLACK(0.035), dark_tint(0.016))))
                    .selected(|s| {
                        s.background(pick(WHITE(0.95), dark_tint(0.032)))
                            .shadow(move || {
                                if appearance() == Appearance::Dark {
                                    Shadow::new(0.0, 1.0, 4.0, Color::rgba(0, 0, 0, 0.24))
                                } else {
                                    Shadow::new(0.0, 1.0, 4.0, Color::rgba(16, 24, 32, 0.1))
                                }
                            })
                    })
            }),
        Sidebar::Translucent => theme
            .part(&parts::shell::ROOT, |s| s.background(over_backdrop(CLEAR, CLEAR)))
            .part(&parts::shell::SIDEBAR, |s| s.background(CLEAR))
            .part(&parts::shell::LINE, |s| s.background(pick(BLACK(0.08), dark_tint(0.034))))
            .part(&parts::shell::ITEM, move |s| s.hovered(|s| s.background(pick(BLACK(0.05), dark_tint(0.02)))).selected(|s| s.background(pick(BLACK(0.085), dark_tint(0.038))).shadow(none))),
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
                .part(&parts::top_bar::LEADING_ITEM, move |s| s.open(|s| s.color(faint).hovered(|s| s.background(Color::hex(0x323c42)).color(Color::WHITE))))
        }
    }
}

fn content(theme: Theme, look: Look) -> Theme {
    match effective_content(look) {
        Content::Flush => theme.part(&parts::shell::CONTENT, |s| s.background(tone(|p| p.background))),
        Content::Floating => {
            let [_, radius] = look.corners.radii(look.size);
            theme
                .part(&parts::shell::LINE, |s| s.width(0))
                // 浮起模式下拖动侧栏边界不画提示线，只切换鼠标光标
                .part(&parts::shell::RESIZE_LINE, |s| s.background(CLEAR).hovered(|s| s.background(CLEAR)).selected(|s| s.background(CLEAR)))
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
                        .shadow(move || {
                            if appearance() == Appearance::Dark {
                                Shadow::new(0.0, 2.0, 10.0, Color::rgba(0, 0, 0, 0.42))
                            } else {
                                Shadow::new(0.0, 1.0, 6.0, Color::rgba(16, 24, 32, 0.14))
                            }
                        })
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
            let soft = || pick(Color::hex(0xf7f8fa), Color::hex(0x262626));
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
