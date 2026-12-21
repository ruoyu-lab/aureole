//! 帧检查器里的局部布局对比，按代际 ID 配对，不从宽度差推断 Flex 原因。
use super::{Model, element_row, ink2, ink3, mono, section, theme};
use aureole::prelude::*;
use devtools::protocol::{LayoutBox, LayoutSnapshot};

pub(super) fn view(model: Model, n: u64, current: Option<LayoutSnapshot>) -> Element {
    column().child_keyed(
        move || {
            (
                model.layout_watch.get(),
                model.layout_base.with(|b| b.as_ref().map(|(n, _)| *n)),
            )
        },
        move |(watch, _)| {
            let Some(snapshot) = current.as_ref().filter(|s| !s.boxes.is_empty()) else {
                return if watch.is_some() {
                    section(
                        "布局对比",
                        "",
                        column()
                            .gap(8)
                            .child(theme::empty(
                                "此帧没有样本，请选择开启跟踪后记录的主线程帧。",
                            ))
                            .child(row().child(stop_button(model))),
                    )
                } else {
                    rect()
                };
            };
            let base = model.layout_base.get_untracked();
            let id = snapshot.boxes[0].id;
            let pinned = base.as_ref().is_some_and(|(m, _)| *m == n);
            let saved = snapshot.clone();
            let mut actions = row().gap(8).align(Align::Center).child(theme::small_button(
                "layout-pin",
                if pinned {
                    "取消基准"
                } else {
                    "设为基准"
                },
                move || {
                    model.layout_base.set((!pinned).then(|| (n, saved.clone())));
                },
            ));
            if watch.is_some() {
                actions = actions.child(stop_button(model));
            }
            let mut rows = column().gap(8).child(actions);
            let mut note = "设为基准后，在时间线上选择另一帧".to_owned();
            let previous = match &base {
                Some((m, _)) if *m == n => {
                    note = format!("基准帧 {n} · 请选择另一帧");
                    None
                }
                Some((m, old)) if old.boxes.first().is_some_and(|b| b.id == id) => {
                    note = format!("第 {m} 帧 → 第 {n} 帧 · 相对父节点，单位为点");
                    Some(old)
                }
                Some(_) => {
                    note = "跟踪目标不同，请重新选择基准帧".into();
                    None
                }
                None => None,
            };
            for b in &snapshot.boxes {
                let old = previous.and_then(|s| s.boxes.iter().find(|o| o.id == b.id));
                let role = if b.id == id {
                    "目标"
                } else if Some(b.id) == snapshot.parent {
                    "父级"
                } else {
                    "同级"
                };
                if role == "同级" && old == Some(b) {
                    continue;
                }
                rows = rows.child(box_row(model, role, b, old, previous.is_some()));
            }
            if let Some(old) = previous {
                for b in &old.boxes {
                    if !snapshot.boxes.iter().any(|item| item.id == b.id) {
                        rows = rows.child(
                            text(format!("#{} 本帧未采样", b.id))
                                .font_size(12)
                                .color(ink3),
                        );
                    }
                }
            }
            if snapshot.omitted > 0 {
                rows = rows.child(
                    text(format!("另有 {} 个同级节点未采样", snapshot.omitted))
                        .font_size(12)
                        .color(ink3),
                );
            }
            section("布局对比", note, rows)
        },
    )
}

fn stop_button(model: Model) -> Element {
    theme::small_button("layout-stop", "停止跟踪", move || {
        model.watch_layout(None)
    })
}

fn delta(b: &LayoutBox) -> Option<String> {
    let [before, after] = b.allocation?;
    let diff = after - before;
    if diff.abs() < 0.001 {
        return None;
    }
    let axis = if b.row { "横向" } else { "纵向" };
    let action = if diff < 0. { "收缩" } else { "增长" };
    Some(format!(
        "Flex {axis}{action} {:.2}（{before:.2} → {after:.2}，取整前）",
        diff.abs()
    ))
}

fn pair(now: &LayoutBox, old: Option<&LayoutBox>, label: impl Fn(&LayoutBox) -> String) -> String {
    let value = label(now);
    if let Some(before) = old.map(label).filter(|s| *s != value) {
        format!("{before} → {value}")
    } else {
        value
    }
}

fn box_row(
    model: Model,
    role: &str,
    b: &LayoutBox,
    old: Option<&LayoutBox>,
    comparing: bool,
) -> Element {
    let id = b.id;
    let mut header = row()
        .align(Align::Center)
        .gap(8)
        .child(
            element_row(model, format!("layout-node-{id}"), Some(id))
                .child(text(format!("{role} #{id}")).font_weight(600).max_lines(1)),
        )
        .child(rect().grow(1));
    if let Some(at) = b.source.clone() {
        header = header.child(
            theme::link(format!("layout-source-{id}"), at.short(), move || {
                model.open_source(&at)
            })
            .font_size(12),
        );
    }
    let actual = pair(b, old, |b| {
        format!(
            "{} × {}  @ ({}, {})",
            b.rect[2], b.rect[3], b.rect[0], b.rect[1]
        )
    });
    let style = pair(b, old, |b| {
        format!(
            "{} × {}   basis {}   grow {}   shrink {}",
            b.size[0], b.size[1], b.basis, b.factors[0], b.factors[1]
        )
    });
    let changed = old.is_some_and(|o| o.rect != b.rect);
    let mut row = column()
        .gap(3)
        .child(header)
        .child(
            text(format!("实际  {actual}"))
                .name(format!("layout-actual-{id}"))
                .font_family(mono())
                .font_size(12)
                .color(if changed { theme::mark() } else { ink2() }),
        )
        .child(text(format!("样式  {style}")).font_size(12).color(ink3));
    if comparing && old.is_none() {
        row = row.child(text("基准帧未采样").font_size(12).color(ink3));
    }
    if delta(b).is_some() || old.and_then(delta).is_some() {
        let allocation = pair(b, old, |b| {
            delta(b).unwrap_or_else(|| {
                if b.allocation.is_some() {
                    "未调整".into()
                } else {
                    "无分配记录".into()
                }
            })
        });
        row = row.child(
            text(allocation)
                .name(format!("layout-flex-{id}"))
                .font_size(12)
                .color(theme::mark),
        );
    }
    row
}
