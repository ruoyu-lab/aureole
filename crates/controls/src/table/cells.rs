//! 表格的显示顺序、冻结单元格、区域选择和原地输入。
use super::*;
use aureole_core::{auto, px, text_field, theme::tone};

impl<K: Clone + Eq + Hash + 'static> TableState<K> {
    pub(super) fn columns(self, row: Element, build: impl Fn(usize) -> Element + 'static) -> Element {
        if self.grid.is_some_and(|g| g.get().reorder.is_some()) {
            row.each(move || self.column_order(), |&i| i, build)
        } else {
            row.children((0..self.column_count()).map(build))
        }
    }

    fn column_at(self, x: f32) -> usize {
        let viewport = self.viewport.get_untracked();
        let rtl = self.rtl();
        let local = if rtl { viewport.x + viewport.width - x } else { x - viewport.x };
        let offset = if rtl { (self.total_width() - viewport.width).max(0.) - self.horizontal.offset_x() } else { self.horizontal.offset_x() };
        let order = self.column_order();
        let mut edge = 0.;
        for (slot, &column) in order.iter().enumerate() {
            edge += self.column_width(column);
            let shift = if self.pinned(column).is_some() { 0. } else { offset };
            if local + shift < edge { return slot; }
        }
        order.len().saturating_sub(1)
    }
}

pub(super) fn position<K: Clone + Eq + Hash + 'static>(state: TableState<K>, mut cell: Element, index: usize, row: Option<&K>) -> Element {
    let Some(g) = state.grid else { return cell };
    let grid = g.get();
    let order = grid.order;
    let row = row.cloned();
    let rows = grid.indices;
    cell = cell.accessibility_grid_position(move || {
        let i = row.as_ref().and_then(|key| rows.with(|m| m.get(key).copied())).map_or(0, |i| i + 1);
        let j = order.with(|v| v.iter().position(|&k| k == index)).unwrap_or(index);
        [i, j]
    });
    if grid.frozen_columns > 0 {
        cell = cell
            .sticky_left(move || if state.rtl() { auto() } else { state.pinned(index).map_or_else(auto, px) })
            .sticky_right(move || if state.rtl() { state.pinned(index).map_or_else(auto, px) } else { auto() })
            .stack_order(move || if state.pinned(index).is_some() { 1 } else { 0 });
    }
    cell
}

pub(super) fn header<K: Clone + Eq + Hash + 'static>(state: TableState<K>, mut el: Element, index: usize) -> Element {
    if let Some(g) = state.grid {
        if g.get().frozen_columns > 0 {
            el = el.background(tone(|p| p.surface));
        }
        if g.get().reorder.is_some() {
            el = el.on_drag(move |e: &DragEvent| {
                if e.phase == GesturePhase::End {
                    state.move_column(index, state.column_at(e.window_position[0]));
                }
                e.stop_propagation();
            });
        }
    }
    position(state, el, index, None)
}

pub(super) fn grid_cell<T: Clone + PartialEq + 'static, K: Clone + Eq + Hash + 'static>(
    state: TableState<K>, index: usize, column: &LiveColumn<T>, data: Signal<T>, style: &Style, key: &K,
) -> Element {
    let grid = state.grid.expect("已启用格选区").get();
    let cell = reactive::stored_value(TableCell::new(key.clone(), index));
    let (area, indices, order) = (grid.area, grid.indices, grid.order);
    let selected = memo(move || {
        let Some(area) = area.get() else { return false };
        let slot = order.with(|v| v.iter().position(|&k| k == index));
        slot.is_some_and(|j| (area.left..=area.right).contains(&j))
            && cell.with(|c| indices.with(|m| m.get(&c.row).is_some_and(|i| (area.top..=area.bottom).contains(i))))
    });
    let active = memo(move || state.cell_selection().is_some_and(|r| cell.with(|c| r.focus == *c)));
    let editing = grid.editing;
    let input = memo(move || editing.with(|id| cell.with(|c| id.as_ref() == Some(c))));
    let value = column.content.clone();
    let align = column.align;
    let style = style.clone();
    let error = grid.error;
    let draft = grid.draft;
    let states = States::new().selected(selected).focused(active);
    let el = row().align(Align::Center).width(move || state.column_width(index)).height(pct(100)).shrink(0).clip(true)
        .accessibility_role(Role::GridCell).accessibility_selected(selected).accessibility_active(active)
        .style_with(&parts::table::GRID_CELL.style(), &states)
        .child_when(move || !input.get(), move || {
            let content = match &value {
                Content::Text(f) => {
                    let f = f.clone();
                    text(move || data.with(|r| f(r))).text_align(align).max_lines(1)
                }
                Content::View(view) => row().align(Align::Center).justify(justify_of(align)).child(view(data)),
            };
            content.style_with(&style, &states).width(pct(100)).min_width(0.)
        })
        .child_when(input, move || {
            let focus = FocusHandle::new();
            text_field(draft).width(pct(100)).height(pct(100)).min_width(0.).text_align(align).select_on_focus(true)
                .focus_handle(focus).on_mount(move || focus.focus())
                .accessibility_name(move || state.column_title(index))
                .accessibility_description(move || error.with(|err| err.as_ref().map(ToString::to_string).unwrap_or_default()))
                .on_submit(move |_| {
                    if state.commit_edit().is_ok() { state.focus.focus(); }
                })
                .on_key_down_capture(move |e: &KeyEvent| {
                    if e.composing { return; }
                    if e.key == Key::Named(NamedKey::Tab) {
                        let next = state.next_editable(e.modifiers.has_shift());
                        if state.commit_edit().is_err() {
                            e.prevent_builtin(Builtin::TAB);
                            e.stop_propagation();
                        } else if let Some(next) = next {
                            e.prevent_builtin(Builtin::TAB);
                            e.stop_propagation();
                            if state.select_cell(next.row, next.column, false) { state.begin_edit(); }
                        }
                    } else if e.key == Key::Named(NamedKey::Escape) {
                        state.cancel_edit();
                        state.focus.focus();
                        e.stop_propagation();
                    }
                })
                .on_focus(move |focused| {
                    if !focused && input.get_untracked() { let _ = state.commit_edit(); }
                })
        })
        .on_click(move |e: &ClickEvent| {
            if !input.get_untracked() && !e.is_builtin_prevented(Builtin::ACTIVATE) {
                state.focus.focus();
                state.select_cell(cell.get().row, index, e.modifiers.has_shift());
                if e.clicks == 2 || e.source == aureole_core::ClickSource::Accessibility { state.begin_edit(); }
            }
            e.stop_propagation();
        })
        .on_drag(move |e: &DragEvent| {
            if input.get_untracked() || state.is_disabled() { return; }
            if e.phase == GesturePhase::Start {
                state.focus.focus();
                state.select_cell(cell.get().row, index, e.modifiers.has_shift());
            }
            if matches!(e.phase, GesturePhase::Start | GesturePhase::Move | GesturePhase::End) {
                let Some(g) = state.grid else { return };
                let grid = g.get();
                let body = grid.body.get_untracked();
                let y = (e.window_position[1] - body.y).max(0.);
                let frozen = grid.frozen_rows.get_untracked();
                let offset = if y < frozen as f32 * state.row_height() { 0. } else { state.list.offset_y() };
                let i = (((y + offset) / state.row_height()).floor() as usize).min(state.row_count().saturating_sub(1));
                let slot = state.column_at(e.window_position[0]);
                if let Some(row) = state.row_key(i) {
                    state.select_cell(row, state.column_order()[slot], true);
                }
            }
            e.stop_propagation();
        });
    position(state, el, index, Some(key))
}
