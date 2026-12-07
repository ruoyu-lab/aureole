//! ⌘K：找元素、信号、代码行，或者输入一个命令。上下键选，回车做，Esc 关。

use aureole::prelude::*;
use aureole::{Key, NamedKey};

use super::theme::{self, float_shadow, hline, ink, ink3, mono, pane};
use crate::model::{Model, PaletteItem};

/// 最多列这么多项
const MAX: usize = 60;
/// 一项多高
const ROW: f32 = 36.0;

/// ⌘K 的浮层
pub fn view(model: Model) -> Element {
    let items = memo(move || {
        let mut all = model.palette_items();
        all.truncate(MAX);
        all
    });
    // 输入变了：回到第一项
    Effect::new(move || {
        model.palette_query.with(|_| ());
        model.palette_index.set(0);
    });
    let scroller = ScrollHandle::new();
    let field = text_field(model.palette_query)
        .name("palette-input")
        .full_width(true)
        .height(48)
        .padding_x(16)
        .font_size(15)
        .placeholder("找元素、信号、代码行，或者输入一个命令")
        .background(Color::TRANSPARENT)
        .border_width(0)
        .color(ink)
        .selection_color(move || theme::mark().with_alpha(0.25))
        .on_key_down(move |e: &KeyEvent| {
            let len = items.with_untracked(Vec::len);
            match &e.key {
                Key::Named(NamedKey::ArrowDown) => {
                    e.stop_propagation();
                    let next = (model.palette_index.get_untracked() + 1).min(len.saturating_sub(1));
                    model.palette_index.set(next);
                    scroller.scroll_to_index(next);
                }
                Key::Named(NamedKey::ArrowUp) => {
                    e.stop_propagation();
                    let next = model.palette_index.get_untracked().saturating_sub(1);
                    model.palette_index.set(next);
                    scroller.scroll_to_index(next);
                }
                Key::Named(NamedKey::Enter) => {
                    e.stop_propagation();
                    let chosen = items.with_untracked(|all| all.get(model.palette_index.get_untracked()).map(|i| i.action));
                    match chosen {
                        Some(action) => model.run_palette(action),
                        None => model.set_palette(false),
                    }
                }
                Key::Named(NamedKey::Escape) => {
                    e.stop_propagation();
                    model.set_palette(false);
                }
                _ => {}
            }
        });
    column()
        .name("palette")
        .width(560)
        .radius(12)
        .clip(true)
        .background(theme::float)
        .shadow(float_shadow)
        .color(ink)
        .child(super::element::focused(field))
        .child(hline())
        .child_when(move || items.with(Vec::is_empty), || row().height(ROW).padding_x(14).align(Align::Center).child(theme::empty("没有对得上的")))
        .child(
            virtual_list(items, |i: &PaletteItem| (i.kind, i.title.clone(), i.note.clone()), ROW, move |item: PaletteItem| palette_row(model, items, item))
                .name("palette-items")
                .height(move || px((items.with(Vec::len) as f32 * ROW + 12.0).min(340.0)))
                .padding_y(6)
                .scrollbar_color(theme::line2)
                .scroll_handle(scroller),
        )
}

/// 一项：种类、名字、右边淡色的
fn palette_row(model: Model, items: Memo<Vec<PaletteItem>>, item: PaletteItem) -> Element {
    let key = (item.kind, item.title.clone(), item.note.clone());
    let index = memo(move || items.with(|all| all.iter().position(|i| i.kind == key.0 && i.title == key.1 && i.note == key.2)));
    let chosen = move || index.get().is_some() && index.get() == Some(model.palette_index.get());
    let action = item.action;
    row()
        .name(format!("palette-{}", item.title))
        .focusable(true)
        .accessibility_role(Role::ListBoxOption)
        .accessibility_selected(chosen)
        .accessibility_name(item.title.clone())
        .height(ROW)
        .padding_x(14)
        .gap(10)
        .align(Align::Center)
        .font_size(13.5)
        .cursor(aureole::Cursor::Pointer)
        .background(move || if chosen() { ink() } else { Color::TRANSPARENT })
        .color(move || if chosen() { pane() } else { ink() })
        .on_hover(move |inside| {
            if inside && let Some(i) = index.get_untracked() {
                model.palette_index.set(i);
            }
        })
        .on_click(move || model.run_palette(action))
        .child(text(item.kind).width(40).shrink(0).font_size(11.5).color(move || if chosen() { pane().with_alpha(0.7) } else { ink3() }))
        .child(text(item.title).grow(1).min_width(0).max_lines(1))
        .child(text(item.note).shrink(0).font_family(mono()).font_size(12).color(move || if chosen() { pane().with_alpha(0.7) } else { ink3() }))
}
