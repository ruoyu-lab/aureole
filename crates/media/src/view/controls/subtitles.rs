//! 两个字幕位置共用一份轨道列表，调整延迟时菜单保持打开。
use super::{Page, Player, SEPARATOR, back_item, check, list_height, menu_item, parts, separator, toggle_look};
use crate::{MediaTime, SubtitleSlot};
use aureole_core::{Align, Element, Justify, Role, Signal, column, rect, row, scroll_y_fit, spawn_local, text};
use reactive::signal;

pub(super) fn label(player: &Player) -> String {
    let primary = player.subtitle_track(SubtitleSlot::Primary);
    let secondary = player.subtitle_track(SubtitleSlot::Secondary);
    if primary.is_some() && secondary.is_some() {
        return "双语".into();
    }
    primary.or(secondary).and_then(|i| player.subtitle_tracks().get(i).map(|t| t.label(i))).unwrap_or_else(|| "关闭".into())
}

fn button(name: &'static str) -> Element {
    row()
        .name(name)
        .style(&parts::MENU_ITEM.style())
        .align(Align::Center)
        .justify(Justify::Center)
        .focusable(true)
        .accessibility_role(Role::MenuItem)
}

#[derive(Clone, Copy)]
enum Adjustment {
    Delay,
    Size,
}

fn stepper(player: &Player, slot: Signal<SubtitleSlot>, kind: Adjustment) -> Element {
    let (minus, reset, plus, title) = match kind {
        Adjustment::Delay => ("video-subtitle-earlier", "video-subtitle-reset", "video-subtitle-later", "重置字幕延迟"),
        Adjustment::Size => ("video-subtitle-smaller", "video-subtitle-size-reset", "video-subtitle-larger", "重置字幕字号"),
    };
    let adjust = |delta: i64| {
        let player = player.clone();
        move || {
            let slot = slot.get_untracked();
            let mut prefs = player.subtitle_preferences(slot);
            match kind {
                Adjustment::Delay => {
                    prefs.delay = if delta == 0 { MediaTime::ZERO } else { prefs.delay + MediaTime::from_millis(delta * 100) }
                }
                Adjustment::Size => {
                    prefs.font_scale = if delta == 0 { 1.0 } else { ((prefs.font_scale * 10.0).round() + delta as f32) / 10.0 }
                }
            }
            player.set_subtitle_preferences(slot, prefs);
        }
    };
    let p = player.clone();
    row()
        .child(button(minus).width(parts::MENU_ROW).child(text("−")).on_click(adjust(-1)))
        .child(
            button(reset)
                .grow(1)
                .min_width(0)
                .accessibility_name(title)
                .child(
                    text(move || {
                        let prefs = p.subtitle_preferences(slot.get());
                        match kind {
                            Adjustment::Delay => format!("延迟 {:+.1} s", prefs.delay.as_secs_f64()),
                            Adjustment::Size => format!("字号 {:.0}%", prefs.font_scale * 100.0),
                        }
                    })
                    .max_lines(1)
                    .font_size(12),
                )
                .on_click(adjust(0)),
        )
        .child(button(plus).width(parts::MENU_ROW).child(text("+")).on_click(adjust(1)))
}

fn appearance(player: &Player, slot: Signal<SubtitleSlot>) -> Element {
    let (read, write) = (player.clone(), player.clone());
    column().child(separator()).child(stepper(player, slot, Adjustment::Size)).child(
        menu_item("忽略原样式", toggle_look(move || read.subtitle_preferences(slot.get()).plain)).name("video-subtitle-plain").on_click(
            move || {
                let slot = slot.get_untracked();
                let mut prefs = write.subtitle_preferences(slot);
                prefs.plain = !prefs.plain;
                write.set_subtitle_preferences(slot, prefs);
            },
        ),
    )
}

pub(super) fn page(player: &Player, page: Signal<Page>) -> Element {
    let slot = signal(SubtitleSlot::Primary);
    let tab = |name, label, value| {
        button(name)
            .grow(1)
            .gap(4)
            .child(text(label).font_size(12))
            .child(check(move || slot.get() == value))
            .on_click(move || slot.set(value))
    };
    let (tracks, p) = (player.clone(), player.clone());
    let rows = column().child_keyed(
        move || tracks.subtitle_tracks(),
        move |list| {
            let item = |name: String, title: String, index| {
                let (a, b) = (p.clone(), p.clone());
                menu_item(title, check(move || a.subtitle_track(slot.get()) == index)).name(name).on_click(move || {
                    b.set_subtitle_track(slot.get_untracked(), index);
                    page.set(Page::Main);
                })
            };
            let mut col = column().child(item("video-subtitle-off".into(), "关闭".into(), None));
            for (i, track) in list.iter().enumerate() {
                col = col.child(item(format!("video-subtitle-{i}"), track.label(i), Some(i)));
            }
            let opener = p.clone();
            col.child(menu_item("打开字幕文件…", rect()).name("video-subtitle-open").on_click(move || {
                let (player, slot) = (opener.clone(), slot.get_untracked());
                spawn_local(async move {
                    if let Err(e) = player.pick_subtitles(slot).await {
                        tracing::warn!("字幕打不开：{e}");
                    }
                });
            }))
            .child(appearance(&p, slot))
        },
    );
    column()
        .child(back_item("字幕", page))
        .child(separator())
        .child(row().child(tab("video-subtitle-primary", "主字幕", SubtitleSlot::Primary)).child(tab(
            "video-subtitle-secondary",
            "副字幕",
            SubtitleSlot::Secondary,
        )))
        .child(stepper(player, slot, Adjustment::Delay))
        .child(separator())
        .child(scroll_y_fit(rows).max_height(|| (list_height() - 2.0 * parts::MENU_ROW - SEPARATOR).max(parts::MENU_ROW)))
}
