//! 表格的显示顺序、冻结单元格、区域选择和原地输入。
use std::time::Duration;

use super::*;
use aureole_core::{Color, HitTest, Timer, auto, every, px, text_field};

/// 网格模式下的细线颜色：浅色直接取 `line` / `border`；深色下 `line` 与 `surface` 过于接近，按调色板向 `border` / `border_hover` 提亮一档保持清晰层次。
fn rule_color(frozen_edge: bool) -> Color {
    let p = aureole_core::theme::palette();
    let low_contrast = (p.surface.to_oklab()[0] - p.line.to_oklab()[0]).abs() < 0.05;
    if low_contrast {
        if frozen_edge { p.border.mix(p.border_hover, 0.65) } else { p.line.mix(p.border, 0.65) }
    } else if frozen_edge {
        p.border
    } else {
        p.line
    }
}

/// 网格模式下的纵向列分隔细线（1 像素，位于当前列尾边，不占布局空间、不拦事件）。
/// 贴着外框右沿的最后一列隐藏以免形成双线；冻结列边界改用略深的分隔色。
pub(super) fn column_rule<K: Clone + Eq + Hash + 'static>(state: TableState<K>, index: usize, hide: Option<Memo<bool>>) -> Element {
    let grid = state.grid.expect("已启用格选区").get();
    let order = grid.order;
    let frozen_columns = grid.frozen_columns;
    rect()
        .inset_top(0)
        .inset_bottom(0)
        .inset_left(move || if state.rtl() { px(0.) } else { auto() })
        .inset_right(move || if state.rtl() { auto() } else { px(0.) })
        .width(1)
        .hit_test(HitTest::None)
        .accessibility_hidden(true)
        .background(move || {
            if hide.is_some_and(|h| h.get()) {
                return Color::TRANSPARENT;
            }
            let (slot, len) = order.with(|v| (v.iter().position(|&k| k == index), v.len()));
            if slot == Some(len.saturating_sub(1)) && state.total_width() >= state.viewport.get().width - 0.5 {
                return Color::TRANSPARENT;
            }
            rule_color(frozen_columns > 0 && slot == Some(frozen_columns - 1))
        })
}

/// 网格模式下的横向行分隔细线（1 像素，位于单元格底边，冻结行底边用略深的分隔色）。
fn row_rule<K: Clone + Eq + Hash + 'static>(state: TableState<K>, cell: reactive::StoredValue<TableCell<K>>, hide: Memo<bool>) -> Element {
    let grid = state.grid.expect("已启用格选区").get();
    let indices = grid.indices;
    let frozen_rows = grid.frozen_rows;
    rect()
        .inset_left(0)
        .inset_right(0)
        .inset_bottom(0)
        .height(1)
        .hit_test(HitTest::None)
        .accessibility_hidden(true)
        .background(move || {
            if hide.get() {
                return Color::TRANSPARENT;
            }
            let frozen = frozen_rows.get();
            let row_index = cell.with(|c| indices.with(|m| m.get(&c.row).copied()));
            rule_color(frozen > 0 && row_index == Some(frozen - 1))
        })
}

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

/// 只有悬在滚动内容上方的单元格需要不透明的衬底。先设置衬底，再叠加部位和实例样式。
pub(super) fn frozen_backing<K: Clone + Eq + Hash + 'static>(
    state: TableState<K>, el: Element, index: usize, selected: Option<Memo<bool>>,
) -> Element {
    if state.grid.is_none_or(|g| g.get().frozen_columns == 0) { return el; }
    let plain = aureole_core::theme::is_unstyled();
    el.height(pct(100)).background(move || {
        if state.pinned(index).is_none() { return Color::TRANSPARENT; }
        let palette = aureole_core::theme::palette();
        if selected.is_some_and(|s| s.get()) {
            if plain { palette.fill_pressed } else { palette.accent_soft }
        } else if plain {
            palette.background
        } else {
            palette.surface
        }
    })
}

pub(super) fn header<K: Clone + Eq + Hash + 'static>(state: TableState<K>, mut el: Element, index: usize) -> Element {
    if state.grid.is_some_and(|g| g.get().reorder.is_some()) {
        el = el.on_drag(move |e: &DragEvent| {
            if e.phase == GesturePhase::End {
                state.move_column(index, state.column_at(e.window_position[0]));
            }
            e.stop_propagation();
        });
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
    let plain = aureole_core::theme::is_unstyled();
    let value = column.content.clone();
    let align = column.align;
    let style = style.clone();
    let error = grid.error;
    let draft = grid.draft;
    let states = States::new().selected(selected).focused(active);
    let el = row().align(Align::Center).width(move || state.column_width(index)).height(pct(100)).shrink(0).clip(true)
        .accessibility_role(Role::GridCell).accessibility_selected(selected).accessibility_active(active);
    // 冻结区域覆盖滚动内容，需遮住从下层经过的字。其余格子不铺底。
    let el = if plain && (grid.frozen_columns > 0 || grid.frozen_rows.get_untracked() > 0) {
        let frozen = grid.frozen_rows;
        el.background(move || {
            let pinned_row = cell.with(|c| indices.with(|m| m.get(&c.row).is_some_and(|&i| i < frozen.get())));
            if pinned_row || state.pinned(index).is_some() { aureole_core::theme::palette().background } else { Color::TRANSPARENT }
        })
    } else {
        el
    };
    let el = el.style_with(&parts::table::GRID_CELL.style(), &states);
    let el = if column.collapsible {
        let collapsed = memo(move || state.column_width(index) <= 0.0);
        el.disabled(collapsed).accessibility_hidden(collapsed)
    } else {
        el
    };
    let el = el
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
        });
    let el = if plain {
        el
    } else {
        let hide_rules = memo(move || active.get() || input.get());
        el.child(column_rule(state, index, Some(hide_rules))).child(row_rule(state, cell, hide_rules))
    };
    let el = el.on_click(move |e: &ClickEvent| {
        if !input.get_untracked() && !e.is_builtin_prevented(Builtin::ACTIVATE) {
            state.focus.focus();
            state.select_cell(cell.get().row, index, e.modifiers.has_shift());
            if e.clicks == 2 || e.source == aureole_core::ClickSource::Accessibility { state.begin_edit(); }
        }
        e.stop_propagation();
    });
    position(state, el, index, Some(key))
}

/// 根据指针纵坐标计算拖动目标行；向上越过滚动区顶沿（或进入冻结区）时优先向上滚动而非卡在冻结行。
fn drag_row<K: Clone + Eq + Hash + 'static>(
    state: TableState<K>,
    grid: &grid::Grid<K>,
    window_y: f32,
    start: bool,
    started_frozen: &Cell<bool>,
) -> Option<usize> {
    let count = state.row_count();
    if count == 0 {
        return None;
    }
    let body = grid.body.get_untracked();
    let row_h = state.row_height().max(1.0);
    let frozen = grid.frozen_rows.get_untracked();
    let frozen_h = frozen as f32 * row_h;
    let raw_y = window_y - body.y;
    let offset = state.list.offset_y();
    if start {
        started_frozen.set(frozen > 0 && raw_y < frozen_h);
        let i = if frozen > 0 && raw_y < frozen_h {
            (raw_y.max(0.0) / row_h).floor() as usize
        } else {
            ((raw_y.max(0.0) + offset) / row_h).floor() as usize
        };
        return Some(i.min(count - 1));
    }
    if raw_y >= frozen_h {
        started_frozen.set(false);
        let i = ((raw_y + offset) / row_h).floor() as usize;
        return Some(i.min(count - 1));
    }
    if offset > 0.0 && (!started_frozen.get() || raw_y < 0.0) {
        let content_y = raw_y + offset;
        if content_y < frozen_h {
            state.list.jump_to(0.0, 0.0);
            let i = if raw_y < 0.0 { 0 } else { (raw_y / row_h).floor() as usize };
            return Some(i.min(count - 1));
        }
        let i = (content_y / row_h).floor() as usize;
        return Some(i.min(count - 1));
    }
    let i = (raw_y.max(0.0) / row_h).floor() as usize;
    Some(i.min(count - 1))
}

/// 将格选区拖动绑在持久存在的表体容器上，避免虚拟列表滚出起始行后卸载单元格导致拖动事件中断；
/// 同时支持拖出表体上下沿时的双向自动滚动。
pub(super) fn attach_body_drag<K: Clone + Eq + Hash + 'static>(state: TableState<K>, body: Element) -> Element {
    let dragging = Rc::new(Cell::new(false));
    let started_frozen = Rc::new(Cell::new(false));
    let pointer = Rc::new(Cell::new([0.0f32; 2]));
    let auto_scroll: Rc<Cell<Option<Timer>>> = Rc::new(Cell::new(None));

    let stop_scroll = {
        let auto_scroll = auto_scroll.clone();
        move || {
            if let Some(t) = auto_scroll.take() {
                t.cancel();
            }
        }
    };
    {
        let stop_scroll = stop_scroll.clone();
        on_cleanup(stop_scroll);
    }

    let select_at = move |pos: [f32; 2], start: bool, extend: bool, started_frozen: &Cell<bool>| {
        let Some(g) = state.grid else { return };
        let grid = g.get();
        let Some(i) = drag_row(state, &grid, pos[1], start, started_frozen) else { return };
        let slot = state.column_at(pos[0]);
        let order = state.column_order();
        let Some(&col) = order.get(slot) else { return };
        if let Some(row) = state.row_key(i) {
            state.select_cell(row, col, extend);
        }
    };

    let sync_auto_scroll = {
        let dragging = dragging.clone();
        let started_frozen = started_frozen.clone();
        let pointer = pointer.clone();
        let auto_scroll = auto_scroll.clone();
        let stop_scroll = stop_scroll.clone();
        move || {
            if !dragging.get() || state.is_disabled_untracked() {
                stop_scroll();
                return;
            }
            let Some(g) = state.grid else {
                stop_scroll();
                return;
            };
            let grid = g.get();
            let rect = grid.body.get_untracked();
            let frozen_h = grid.frozen_rows.get_untracked() as f32 * state.row_height().max(1.0);
            let raw_y = pointer.get()[1] - rect.y;
            let offset = state.list.offset_y();
            let max_y = state.list.max_offset()[1];
            let wants_up = raw_y < frozen_h && offset > 0.0 && (!started_frozen.get() || raw_y < 0.0);
            let wants_down = rect.height > 0.0 && raw_y > rect.height && offset < max_y;
            if !wants_up && !wants_down {
                stop_scroll();
                return;
            }
            if auto_scroll.get().is_some() {
                return;
            }
            let dragging_t = dragging.clone();
            let started_frozen_t = started_frozen.clone();
            let pointer_t = pointer.clone();
            let auto_scroll_t = auto_scroll.clone();
            let handle = every(Duration::from_millis(32), move || {
                if !dragging_t.get() || state.is_disabled_untracked() {
                    if let Some(t) = auto_scroll_t.take() { t.cancel(); }
                    return;
                }
                let Some(g) = state.grid else {
                    if let Some(t) = auto_scroll_t.take() { t.cancel(); }
                    return;
                };
                let grid = g.get();
                let rect = grid.body.get_untracked();
                let row_h = state.row_height().max(1.0);
                let frozen_h = grid.frozen_rows.get_untracked() as f32 * row_h;
                let pos = pointer_t.get();
                let raw_y = pos[1] - rect.y;
                let offset = state.list.offset_y();
                let max_y = state.list.max_offset()[1];
                let (next, sample_y) = if raw_y < frozen_h && offset > 0.0 && (!started_frozen_t.get() || raw_y < 0.0) {
                    let step = ((frozen_h - raw_y) * 0.35).clamp(8.0, row_h * 2.0);
                    let next = (offset - step).max(0.0);
                    let sample = if next == 0.0 && raw_y < frozen_h { rect.y + raw_y.max(0.0) } else { rect.y + frozen_h };
                    (next, sample)
                } else if rect.height > 0.0 && raw_y > rect.height && offset < max_y {
                    let step = ((raw_y - rect.height) * 0.35).clamp(8.0, row_h * 2.0);
                    let next = (offset + step).min(max_y);
                    (next, rect.y + (rect.height - 1.0).max(frozen_h))
                } else {
                    if let Some(t) = auto_scroll_t.take() { t.cancel(); }
                    return;
                };
                if (next - offset).abs() < 0.5 {
                    if let Some(t) = auto_scroll_t.take() { t.cancel(); }
                    return;
                }
                state.list.jump_to(0.0, next);
                select_at([pos[0], sample_y], false, true, &started_frozen_t);
            });
            auto_scroll.set(Some(handle));
        }
    };

    body.on_drag(move |e: &DragEvent| {
        if state.is_disabled_untracked() {
            dragging.set(false);
            stop_scroll();
            return;
        }
        let Some(g) = state.grid else { return };
        if g.get().editing.with_untracked(Option::is_some) {
            dragging.set(false);
            stop_scroll();
            return;
        }
        match e.phase {
            GesturePhase::Start => {
                dragging.set(true);
                pointer.set(e.window_position);
                state.focus.focus();
                select_at(e.start_position, true, e.modifiers.has_shift(), &started_frozen);
                select_at(e.window_position, false, true, &started_frozen);
                sync_auto_scroll();
            }
            GesturePhase::Move => {
                if !dragging.get() { return; }
                pointer.set(e.window_position);
                select_at(e.window_position, false, true, &started_frozen);
                sync_auto_scroll();
            }
            GesturePhase::End => {
                if dragging.replace(false) {
                    pointer.set(e.window_position);
                    select_at(e.window_position, false, true, &started_frozen);
                }
                stop_scroll();
            }
            GesturePhase::Cancel => {
                dragging.set(false);
                stop_scroll();
            }
        }
        e.stop_propagation();
    })
}
