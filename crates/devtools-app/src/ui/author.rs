//! 视图声明定位、现场调节与显式确认的源码差异。
use super::{
    color_picker::{self, ColorEdit},
    theme,
};
use crate::{model::Model, writeback::Action};
use aureole::prelude::*;
use devtools::protocol::{DeclarationSite, PropInfo, Source};
use std::rc::Rc;

pub(super) fn sources(model: Model, id: u64) -> Element {
    let expanded = signal(false);
    let sites =
        memo(move || model.detail.with(|d| d.as_ref().filter(|d| d.id == id).map(|d| d.sources.clone()).unwrap_or_default()));
    let header = row()
        .align(Align::Center)
        .gap(8)
        .child(
            theme::button("source-toggle", "声明来源", move || expanded.get(), move || expanded.update(|v| *v = !*v))
                .height(24)
                .font_size(12)
                .padding_x(8),
        )
        .child(
            theme::link(
                "source-origin",
                move || sites.with(|s| s.first().map(|m| m.location.short()).unwrap_or_default()),
                move || {
                    if let Some(at) = sites.with_untracked(|s| s.first().map(|m| m.location.clone())) {
                        model.open_source(&at);
                    }
                },
            )
            .font_size(12)
            .min_width(0)
            .grow(1),
        )
        .child_when(
            move || model.history.with(|h| !h.undo.is_empty()),
            move || theme::small_button("source-undo", "撤销", move || model.write_source(Action::Undo)),
        )
        .child_when(
            move || model.history.with(|h| !h.redo.is_empty()),
            move || theme::small_button("source-redo", "重做", move || model.write_source(Action::Redo)),
        );
    let draft = memo(move || {
        model.history.with(|h| {
            h.draft.as_ref().filter(|p| p.node == id).map(|p| {
                (
                    format!("{} · {}", p.site.location.file, p.site.location.line),
                    p.site.property.clone(),
                    p.before.clone(),
                    p.after.clone(),
                )
            })
        })
    });
    column()
        .gap(6)
        .padding_y(8)
        .child(header)
        .child_when(expanded, move || {
            column().gap(4).child(text("选择一条声明。先现场改值，再预览差异。").color(theme::ink2).font_size(12)).child(
                column().child_keyed(
                    move || sites.get(),
                    move |list| {
                        column().children(
                            list.into_iter().filter(|s| !s.property.is_empty()).enumerate().map(|(i, s)| site_row(model, id, i, s)),
                        )
                    },
                ),
            )
        })
        .child_keyed(
            move || draft.get(),
            move |p| {
                let Some((file, name, before, after)) = p else {
                    return rect().height(0);
                };
                column()
                    .gap(5)
                    .padding(9)
                    .radius(7)
                    .background(theme::chrome)
                    .child(text(file).font_size(12).color(theme::ink2))
                    .child(text(format!("- {name}  {before}")).font_family(theme::mono).font_size(12).color(theme::warn))
                    .child(text(format!("+ {name}  {after}")).font_family(theme::mono).font_size(12).color(theme::ink))
                    .child(
                        row()
                            .gap(6)
                            .justify(Justify::End)
                            .child(theme::small_button("source-cancel", "取消", move || model.history.update(|h| h.draft = None)))
                            .child(
                                theme::button("source-confirm", "确认写入", || true, move || model.write_source(Action::Confirm))
                                    .height(26)
                                    .font_size(12),
                            ),
                    )
            },
        )
}

fn site_row(model: Model, id: u64, index: usize, site: DeclarationSite) -> Element {
    let at = site.location.clone();
    let key = site.property.clone();
    let changed = memo(move || model.detail.with(|d| d.as_ref().is_some_and(|d| crate::writeback::changed(d, &key).is_some())));
    let mut line = row()
        .gap(8)
        .height(26)
        .align(Align::Center)
        .child(text(site.property.clone()).font_family(theme::mono).font_size(12).color(theme::ink))
        .child(
            theme::link(format!("source-location-{index}"), at.short(), move || model.open_source(&at))
                .font_size(12)
                .min_width(0)
                .grow(1)
                .color(theme::ink2),
        );
    if site.writable {
        line = line.child_when(changed, move || {
            let site = site.clone();
            theme::small_button(format!("source-preview-{index}"), "预览差异", move || model.preview(id, site.clone()))
                .height(22)
                .font_size(11.5)
        });
    } else {
        line = line.child(text("只读").font_size(11).color(theme::ink3));
    }
    line
}

pub(super) fn drag_label(model: Model, name: String, prop: Memo<Option<PropInfo>>) -> Element {
    let label = text(name.clone()).color(theme::ink).shrink(0);
    if !matches!(
        name.as_str(),
        "width"
            | "height"
            | "min_width"
            | "min_height"
            | "max_width"
            | "max_height"
            | "gap_x"
            | "gap_y"
            | "padding_left"
            | "padding_top"
            | "padding_right"
            | "padding_bottom"
            | "margin_left"
            | "margin_top"
            | "margin_right"
            | "margin_bottom"
            | "inset_left"
            | "inset_top"
            | "inset_right"
            | "inset_bottom"
            | "translation_x"
            | "translation_y"
            | "radius"
            | "radius_top_left"
            | "radius_top_right"
            | "radius_bottom_right"
            | "radius_bottom_left"
            | "border_width"
            | "font_size"
            | "blur"
    ) {
        return label;
    }
    let start = signal(None::<(u64, f32, String, bool)>);
    label.name(format!("scrub-{name}")).cursor(Cursor::ResizeHorizontal).tooltip("水平拖动调节数值，取消手势还原").on_drag(
        move |e: &DragEvent| {
            if e.phase == GesturePhase::Start {
                let (Some(p), Some(d)) = (prop.get_untracked(), model.detail.get_untracked()) else { return };
                if !p.editable {
                    return;
                }
                let initial =
                    p.value.trim_end_matches("px").parse::<f32>().ok().or_else(|| match (p.value.as_str(), name.as_str()) {
                        ("auto", "width") => Some(d.bounds[2]),
                        ("auto", "height") => Some(d.bounds[3]),
                        _ => None,
                    });
                let Some(initial) = initial else {
                    return;
                };
                start.set(Some((d.id, initial, p.value, p.source == Source::Edited)));
            }
            let Some((node, base, old, edited)) = start.get_untracked() else {
                return;
            };
            if e.phase == GesturePhase::Cancel {
                if edited {
                    model.set_property(node, &name, &old);
                } else {
                    model.restore_property(node, Some(&name));
                }
                start.set(None);
                return;
            }
            let mut next = base + e.translation[0].round();
            if !name.starts_with("margin_") && !name.starts_with("translation_") && !name.starts_with("inset_") {
                next = next.max(0.);
            }
            model.set_property(node, &name, &next.to_string());
            if e.phase == GesturePhase::End {
                start.set(None);
            }
        },
    )
}

// 属性注册表将渐变规范化为十六进制色标。仅替换目标颜色，保留方向、插值空间和其他色标。
fn stops(value: &str) -> Vec<std::ops::Range<usize>> {
    if !["linear(", "radial(", "conic("].iter().any(|p| value.starts_with(p)) {
        return Vec::new();
    }
    value
        .match_indices('#')
        .filter_map(|(i, _)| {
            let len = value[i + 1..].bytes().take_while(u8::is_ascii_hexdigit).count();
            matches!(len, 6 | 8).then_some(i..i + len + 1)
        })
        .collect()
}

pub(super) fn gradient(model: Model, prop: Memo<Option<PropInfo>>) -> Element {
    row()
        .gap(3)
        .align(Align::Center)
        .child_when(
            move || prop.with(|p| p.as_ref().is_some_and(|p| !stops(&p.value).is_empty())),
            move || {
                rect()
                    .width(52)
                    .height(14)
                    .radius(3)
                    .shrink(0)
                    .background(move || {
                        prop.with(|p| {
                            p.as_ref()
                                .and_then(|p| {
                                    aureole::property::PropId::BACKGROUND.metadata().parse(&p.value).ok()?.get::<Fill>().cloned()
                                })
                                .unwrap_or(Fill::Color(Color::TRANSPARENT))
                        })
                    })
                    .tooltip("点击相邻色标分别调整颜色")
            },
        )
        .each(
            move || {
                let n = prop.with(|v| v.as_ref().map_or(0, |p| stops(&p.value).len()));
                (0..n).collect::<Vec<_>>()
            },
            |i| *i,
            move |i| {
                let read = move || {
                    prop.with(|v| {
                        let p = v.as_ref()?;
                        Some(p.value[stops(&p.value).get(i)?.clone()].to_owned())
                    })
                };
                let key = format!("渐变 {i}");
                color_picker::swatch_with(model, key.clone(), read, move || {
                    let p = prop.get_untracked()?;
                    if !p.editable {
                        return None;
                    }
                    let node = model.detail.get_untracked()?.id;
                    let (name, original) = (p.name.clone(), p.value.clone());
                    let edited = p.source == Source::Edited;
                    Some(ColorEdit {
                        node,
                        line: key.clone(),
                        label: format!("{} · 色标 {}", p.name, i + 1),
                        original: read()?,
                        was_edited: edited,
                        code: Rc::new(str::to_owned),
                        write: Rc::new(move |color| {
                            let Some(mut p) = prop.get_untracked() else {
                                return;
                            };
                            if let Some(range) = stops(&p.value).get(i) {
                                p.value.replace_range(range.clone(), color);
                                model.set_property(node, &p.name, &p.value);
                            }
                        }),
                        revert: Rc::new(move || {
                            if edited {
                                model.set_property(node, &name, &original)
                            } else {
                                model.restore_property(node, Some(&name))
                            }
                        }),
                    })
                })
            },
        )
}
