//! 队列操作复用设置菜单。单项仍用一行开关，切换条目时不改变控件条的宽度。
use super::{Page, back_item, parts, drill, list_height, menu_item, separator, toggle_look};
use crate::{Player, RepeatMode};
use aureole_core::theme::palette;
use aureole_core::{Align, Color, Element, Justify, Role, Signal, column, rect, row, scroll_y_fit, text};

pub(super) fn entry(player: &Player, page: Signal<Page>) -> Element {
    let (count, p) = (player.clone(), player.clone());
    rect().child_keyed(move || count.queue_len() > 1, move |multiple| {
        let read = p.clone();
        if multiple {
            return menu_item("播放队列", drill(move || format!("{} / {}", read.queue_index().map_or(0, |i| i + 1), read.queue_len())))
                .name("video-menu-queue")
                .on_click(move || page.set(Page::Queue));
        }
        let (checked, set) = (p.clone(), p.clone());
        menu_item("循环播放", toggle_look(move || read.repeat_mode() != RepeatMode::Off))
            .name("video-loop")
            .accessibility_checked(move || checked.repeat_mode() != RepeatMode::Off)
            .on_click(move || set.set_repeat_mode(if set.repeat_mode() == RepeatMode::Off { RepeatMode::One } else { RepeatMode::Off }))
    })
}

pub(super) fn page(player: &Player, page: Signal<Page>) -> Element {
    let button = |label: &'static str| {
        row().style(&parts::MENU_ITEM.style()).align(Align::Center).justify(Justify::Center)
            .focusable(true).accessibility_role(Role::MenuItem).width(0).grow(1)
            .child(text(label).font_size(12))
    };
    let skip = |label: &'static str, name, available: fn(&Player) -> bool, action: fn(&Player) -> bool| {
        let (enabled, visible, p) = (player.clone(), player.clone(), player.clone());
        button(label).name(name)
            .disabled(move || !available(&enabled))
            .opacity(move || if available(&visible) { 1.0 } else { 0.45 })
            .on_click(move || { action(&p); })
    };
    let (read, checked, set) = (player.clone(), player.clone(), player.clone());
    let modes = [("不循环", RepeatMode::Off, "off"), ("单曲循环", RepeatMode::One, "one"), ("列表循环", RepeatMode::All, "all")];
    let list = column()
        .child(row().gap(parts::MENU_PADDING)
            .child(skip("上一项", "video-previous", Player::has_previous, Player::previous))
            .child(skip("下一项", "video-next", Player::has_next, Player::next)))
        .child(separator())
        .child(menu_item("随机播放", toggle_look(move || read.is_shuffled()))
            .name("video-shuffle")
            .accessibility_checked(move || checked.is_shuffled())
            .on_click(move || set.set_shuffle(!set.is_shuffled())))
        .child(row().gap(parts::MENU_PADDING).children(modes.map(|(label, mode, name)| {
            let (read, tint, checked, set) = (player.clone(), player.clone(), player.clone(), player.clone());
            button(label)
                .background(move || if read.repeat_mode() == mode { palette().fill } else { Color::TRANSPARENT })
                .color(move || if tint.repeat_mode() == mode { palette().accent } else { palette().text })
                .name(format!("video-repeat-{name}"))
                .accessibility_checked(move || checked.repeat_mode() == mode)
                .on_click(move || set.set_repeat_mode(mode))
        })));
    column().child(back_item("播放队列", page)).child(separator()).child(scroll_y_fit(list).max_height(list_height))
}
