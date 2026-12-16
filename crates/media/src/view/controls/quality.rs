//! 清晰度选择复用播放器菜单的行度量、勾选位和返回行为。
use super::{Page, Player, back_item, check, drill, list_height, menu_item, separator};
use aureole_core::{Element, Signal, column, scroll_y_fit};
use crate::{Quality, Variant};

fn label(v: &Variant) -> String {
    let rate = if v.bitrate >= 1_000_000 {
        format!("{:.1} Mbps", v.bitrate as f64 / 1_000_000.0)
    } else { format!("{} kbps", v.bitrate / 1000) };
    v.resolution.map_or_else(|| rate.clone(), |[_, height]| format!("{height}p · {rate}"))
}

pub(super) fn entry(player: &Player, page: Signal<Page>) -> Element {
    let p = player.clone();
    menu_item("清晰度", drill(move || {
        let Some(s) = p.stream_info() else { return String::new() };
        let height = s.variants.get(s.current).and_then(|v| v.resolution).map(|[_, h]| format!("{h}p"));
        match s.quality {
            Quality::Fixed(i) => height.unwrap_or_else(|| format!("档位 {}", i + 1)),
            Quality::Auto => height.map_or_else(|| "自动".into(), |h| format!("自动 · {h}")),
            Quality::MaxBitrate(_) => "自动限速".into(),
        }
    })).name("video-menu-quality").on_click(move || page.set(Page::Quality))
}

pub(super) fn page(player: &Player, page: Signal<Page>) -> Element {
    let row = |label: String, choice: Quality, name: String| {
        let (read, set) = (player.clone(), player.clone());
        menu_item(label, check(move || read.stream_info().is_some_and(|s| s.quality == choice)))
            .name(name)
            .on_click(move || {
                if set.set_quality(choice).is_ok() { page.set(Page::Main); }
            })
    };
    let mut list = column().child(row("自动".into(), Quality::Auto, "video-quality-auto".into()));
    if let Some(Quality::MaxBitrate(cap)) = player.stream_info().map(|s| s.quality) {
        list = list.child(row(format!("自动 · ≤ {} kbps", cap / 1000), Quality::MaxBitrate(cap), "video-quality-cap".into()));
    }
    for (i, v) in player.variants().iter().enumerate().rev() {
        list = list.child(row(label(v), Quality::Fixed(i), format!("video-quality-{i}")));
    }
    column().child(back_item("清晰度", page)).child(separator()).child(scroll_y_fit(list).max_height(list_height))
}
