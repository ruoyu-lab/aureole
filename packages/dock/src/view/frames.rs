//! 组的外框：主网格组外框与可拖动分隔线、浮动窗口外框与八向缩放热区。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::{
    Builtin, Cursor, DragEvent, GesturePhase, Key, KeyEvent, MouseButton, NamedKey,
    PointerEvent, Property, RangeValue, State, States, Tween, is_motion_reduced, memo, ms, signal,
};

use crate::controller::{Dock, floating_border_inset, group_border_inset};
use crate::interaction::{ResizeEdge, Surface};
use crate::model::DockRect;
use crate::parts;
use crate::solver;
use super::RenderSlots;
use super::header::build_group_header;

/// 分隔线两侧可抓取热区半宽（逻辑像素）。
const SASH_GRAB: f32 = 4.0;
/// 键盘方向键每次微调分隔条的步长（逻辑像素）。
const SASH_KEY_STEP: f32 = 16.0;
/// 按住 `Shift` 时键盘方向键微调分隔条的大步长（逻辑像素）。
const SASH_KEY_STEP_LARGE: f32 = 64.0;
/// 浮动窗口边缘缩放热区厚度（逻辑像素）。
const RESIZE_EDGE: f32 = 6.0;
/// 浮动窗口四角缩放热区尺寸（逻辑像素）。
const RESIZE_CORNER: f32 = 12.0;

// ── 网格组框架与标题栏（主工作台与独立窗口共用）────────────────────────────

pub(super) fn build_grid_group_chrome(dock: Dock, slots: Rc<RenderSlots>, group_id: String, surface: Surface) -> Element {
    let solved = {
        let d = dock.clone();
        let gid = group_id.clone();
        let surf = surface.clone();
        memo(move || {
            if surf == Surface::Main { d.shown_groups().into_iter().find(|g| g.id == gid) } else { d.solution_of(&surf).group(&gid).cloned() }
        })
    };
    // 正在收起、恢复的那组垫在其余组下面
    let revealed = {
        let d = dock.clone();
        let gid = group_id.clone();
        let main = surface == Surface::Main;
        memo(move || main && d.inner.reveal.with(|r| r.as_ref().is_some_and(|r| r.group == gid)))
    };
    let card = {
        let d = dock.clone();
        memo(move || {
            let opts = d.inner.options.get();
            let metrics = parts::reactive_metrics();
            (opts.resolved_group_radius(&metrics), group_border_inset(&opts))
        })
    };
    let is_max = {
        let d = dock.clone();
        let gid = group_id.clone();
        memo(move || d.inner.state.with(|s| s.maximized.as_deref() == Some(gid.as_str())))
    };
    let header_rect = {
        let s = solved;
        let c = card;
        memo(move || {
            let (_, b) = c.get();
            s.get().and_then(|g| g.header.map(|h| DockRect::new(h.x - g.rect.x - b, h.y - g.rect.y - b, h.width, h.height)))
        })
    };

    let d_act = dock.clone();
    let gid_act = group_id.clone();
    let group_style = slots.styles.group.clone();
    let header_bar = build_group_header(dock.clone(), slots, group_id.clone());

    // 内层同心圆角裁剪盒：让圆角浮岛卡片里的标题栏严格贴合内边缘，绝不盖住左上/右上描边弧线
    let inner_clip = rect()
        .position(
            move || px(card.get().1),
            move || px(card.get().1),
        )
        .size(
            move || {
                let b = card.get().1;
                px(solved.get().map_or(0.0, |g| (g.rect.width - b * 2.0).max(0.0)))
            },
            move || {
                let b = card.get().1;
                px(solved.get().map_or(0.0, |g| (g.rect.height - b * 2.0).max(0.0)))
            },
        )
        .radius(move || {
            let (r, b) = card.get();
            (r - b).max(0.0)
        })
        .clip(true)
        .child(
            header_bar
                .position(
                    move || px(header_rect.get().map_or(0.0, |h| h.x)),
                    move || px(header_rect.get().map_or(0.0, |h| h.y)),
                )
                .size(
                    move || px(header_rect.get().map_or(0.0, |h| h.width)),
                    move || px(header_rect.get().map_or(0.0, |h| h.height)),
                )
                .opacity(move || if header_rect.get().is_some() { 1.0 } else { 0.0 }),
        );

    rect()
        .name(format!("dock:group:{group_id}"))
        .style(&parts::GROUP.style())
        .style(&parts::GROUP_BORDER.style())
        .radius(move || card.get().0)
        .border_width(move || card.get().1)
        .style(&group_style)
        .position(
            move || px(solved.get().map_or(0.0, |g| g.rect.x)),
            move || px(solved.get().map_or(0.0, |g| g.rect.y)),
        )
        .size(
            move || px(solved.get().map_or(0.0, |g| g.rect.width)),
            move || px(solved.get().map_or(0.0, |g| g.rect.height)),
        )
        .stack_order(move || if revealed.get() { 8 } else if is_max.get() { 20 } else { 10 })
        .on_pointer_down_capture(move |_: &PointerEvent| {
            d_act.set_active_group(&gid_act);
        })
        .child(inner_clip)
}

// ── 可拖动分隔线（主工作台与独立窗口共用）──────────────────────────────────

pub(super) fn build_sash_handle(dock: Dock, sash_key: String, surface: Surface, sash_style: Style) -> Element {
    let solved = {
        let d = dock.clone();
        let k = sash_key.clone();
        let surf = surface.clone();
        memo(move || d.solution_of(&surf).sashes.into_iter().find(|s| s.key == k))
    };
    let is_island_gap = {
        let d = dock.clone();
        // 面板组是分开的卡片就是浮岛；缝多宽、外圈有没有留白都不算（浮岛的缝可以只有 2px，贴着工具条的边可以没有留白）
        memo(move || d.inner.options.with(crate::DockOptions::is_separate_cards))
    };

    let is_locked = {
        let d = dock.clone();
        memo(move || d.is_locked())
    };
    let hovered = signal(false);
    let dragging = signal(false);
    let focused = signal(false);
    let states = States::new()
        .when(State::Hovered, move || !is_locked.get() && hovered.get())
        .selected(move || !is_locked.get() && (dragging.get() || focused.get()));
    let active = move || !is_locked.get() && (hovered.get() || dragging.get() || focused.get());

    let is_row = move || solved.get().is_none_or(|s| s.direction == Direction::Row);
    let ratio_range = move || {
        let Some(s) = solved.get() else {
            return RangeValue::new(50.0, 0.0, 100.0).step(2.0);
        };
        let pair = s.left_length + s.right_length;
        if pair <= 0.0 {
            return RangeValue::new(50.0, 0.0, 100.0).step(2.0);
        }
        let value = ((s.left_length / pair) * 100.0).clamp(0.0, 100.0);
        let mut lo = s.least_left;
        let mut hi = (pair - s.least_right).max(lo);
        if let Some(most_left) = s.most_left {
            hi = hi.min(most_left);
        }
        if let Some(most_right) = s.most_right {
            lo = lo.max(pair - most_right);
        }
        let (min_len, max_len) = if lo <= hi { (lo, hi) } else { (s.least_left, (pair - s.least_right).max(s.least_left)) };
        let min = ((min_len / pair) * 100.0).clamp(0.0, 100.0);
        let max = ((max_len / pair) * 100.0).clamp(min, 100.0);
        RangeValue::new(f64::from(value.round()), f64::from(min.round()), f64::from(max.round())).step(2.0)
    };

    // 浮岛模式下分隔条平时隐身在呼吸缝里，悬停或拖动时柔和浮出一道 2px 圆角指示条；
    // 传统细线模式（贴边铺满）则常驻 1px 细线，悬停或拖动时切为强调色。
    let line = rect()
        .style_with(&parts::SASH.style(), &states)
        .style_with(&sash_style, &states)
        .radius(move || if is_island_gap.get() && parts::reactive_metrics().panel_radius > 0.0 { 1.0 } else { 0.0 })
        .opacity(move || if !is_island_gap.get() || active() { 1.0 } else { 0.0 })
        .transition(Property::Opacity, Tween::new(if is_motion_reduced() { ms(0) } else { ms(120) }).ease_out())
        .width(move || {
            if is_row() {
                px(if active() || is_island_gap.get() { 2.0 } else { 1.0 })
            } else {
                pct(100)
            }
        })
        .height(move || {
            if is_row() {
                pct(100)
            } else {
                px(if active() || is_island_gap.get() { 2.0 } else { 1.0 })
            }
        });

    let d_drag = dock.clone();
    let k_drag = sash_key.clone();
    let d_key = dock.clone();
    let k_key = sash_key.clone();
    let d_val = dock;
    let k_val = sash_key.clone();

    row()
        .name(format!("dock:sash:{sash_key}"))
        .align(Align::Center)
        .justify(Justify::Center)
        .padding_x(move || if is_island_gap.get() && !is_row() { 10.0 } else { 0.0 })
        .padding_y(move || if is_island_gap.get() && is_row() { 10.0 } else { 0.0 })
        .position(
            move || {
                let s = solved.get();
                px(s.map_or(-99_999.0, |s| if s.direction == Direction::Row { s.rect.x - SASH_GRAB } else { s.rect.x }))
            },
            move || {
                let s = solved.get();
                px(s.map_or(-99_999.0, |s| if s.direction == Direction::Row { s.rect.y } else { s.rect.y - SASH_GRAB }))
            },
        )
        .size(
            move || {
                let s = solved.get();
                px(s.map_or(0.0, |s| if s.direction == Direction::Row { s.rect.width + SASH_GRAB * 2.0 } else { s.rect.width }))
            },
            move || {
                let s = solved.get();
                px(s.map_or(0.0, |s| if s.direction == Direction::Row { s.rect.height } else { s.rect.height + SASH_GRAB * 2.0 }))
            },
        )
        .stack_order(30)
        .cursor(move || {
            if is_locked.get() {
                Cursor::Default
            } else if is_row() {
                Cursor::ColumnResize
            } else {
                Cursor::RowResize
            }
        })
        .focusable(move || !is_locked.get())
        .accessibility_role(Role::Splitter)
        .accessibility_hidden(move || is_locked.get())
        .accessibility_name(move || if is_row() { "调整左右面板宽度".to_owned() } else { "调整上下面板高度".to_owned() })
        .accessibility_value(ratio_range)
        .accessibility_value_text(move || format!("{}%", ratio_range().value.round() as i32))
        .on_keyboard_focus(move |is_focused| focused.set(is_focused))
        .on_hover(move |inside| hovered.set(inside))
        .on_value_request(move |target_pct: f64| {
            if d_val.is_locked_untracked() {
                return;
            }
            let Some(s) = solved.get_untracked() else {
                return;
            };
            let pair = s.left_length + s.right_length;
            if pair > 0.0 {
                let desired = pair * (target_pct.clamp(0.0, 100.0) as f32 / 100.0);
                d_val.resize_sash(&k_val, desired - s.left_length);
            }
        })
        .on_key_down(move |e: &KeyEvent| {
            if d_key.is_locked_untracked() || e.modifiers.has_control() || e.modifiers.has_alt() || e.modifiers.has_super() {
                return;
            }
            let step = if e.modifiers.has_shift() { SASH_KEY_STEP_LARGE } else { SASH_KEY_STEP };
            let delta = match (&e.key, is_row()) {
                (Key::Named(NamedKey::ArrowLeft), true) | (Key::Named(NamedKey::ArrowUp), false) => Some(-step),
                (Key::Named(NamedKey::ArrowRight), true) | (Key::Named(NamedKey::ArrowDown), false) => Some(step),
                _ => None,
            };
            if let Some(delta) = delta {
                d_key.resize_sash(&k_key, delta);
                e.stop_propagation();
                e.prevent_builtin(Builtin::SCROLL);
            }
        })
        .on_drag(move |e: &DragEvent| {
            if e.button != MouseButton::Left {
                return;
            }
            match e.phase {
                GesturePhase::Start => {
                    if !d_drag.is_locked_untracked() && d_drag.begin_sash_drag(&k_drag) {
                        dragging.set(true);
                        e.claim_gesture();
                    }
                }
                GesturePhase::Move => {
                    if !d_drag.is_locked_untracked() {
                        let delta = if is_row() { e.translation[0] } else { e.translation[1] };
                        d_drag.update_sash_drag(&k_drag, delta);
                    }
                }
                GesturePhase::End => {
                    dragging.set(false);
                    d_drag.end_sash_drag();
                }
                GesturePhase::Cancel => {
                    dragging.set(false);
                    d_drag.cancel_sash_drag();
                }
            }
        })
        .child(line)
}

// ── 浮动窗口框架与八向缩放 ──────────────────────────────────────────────────

pub(super) fn build_floating_window_chrome(dock: Dock, slots: Rc<RenderSlots>, group_id: String) -> Element {
    let info = {
        let d = dock.clone();
        let gid = group_id.clone();
        memo(move || {
            d.inner.state.with(|s| {
                let idx = s.floating.iter().position(|f| f.group.id == gid)?;
                let entry = &s.floating[idx];
                let opts = d.inner.options.get();
                let border = floating_border_inset(&opts);
                let solved = solver::solve_floating(entry, opts.tab_bar_extent(), opts.tab_position, border);
                let active = s.active_group.as_deref() == Some(gid.as_str());
                Some((idx as i32, solved, active, border))
            })
        })
    };

    let states = States::new().selected(move || info.get().is_some_and(|(_, _, act, _)| act));
    let floating_style = slots.styles.floating.clone();
    let header_bar = build_group_header(dock.clone(), slots, group_id.clone());
    let d_act = dock.clone();
    let gid_act = group_id.clone();

    // 内层圆角裁剪盒：开启外边框时严格内缩 border 像素并用 (panel_radius - border) 裁剪标题栏，
    // 彻底避免方形标题栏/活动标签盖住左上角与右上角的圆角描边弧线
    let inner_clip = rect()
        .position(
            move || px(info.get().map_or(0.0, |(_, _, _, b)| b)),
            move || px(info.get().map_or(0.0, |(_, _, _, b)| b)),
        )
        .size(
            move || px(info.get().map_or(0.0, |(_, s, _, b)| (s.rect.width - b * 2.0).max(0.0))),
            move || px(info.get().map_or(0.0, |(_, s, _, b)| (s.rect.height - b * 2.0).max(0.0))),
        )
        .radius(move || {
            let b = info.get().map_or(0.0, |(_, _, _, b)| b);
            (parts::reactive_metrics().panel_radius - b).max(0.0)
        })
        .clip(true)
        .child(
            header_bar
                .position(
                    move || px(info.get().and_then(|(_, s, _, b)| s.header.map(|h| h.x - s.rect.x - b)).unwrap_or(0.0)),
                    move || px(info.get().and_then(|(_, s, _, b)| s.header.map(|h| h.y - s.rect.y - b)).unwrap_or(0.0)),
                )
                .size(
                    move || px(info.get().and_then(|(_, s, _, _)| s.header.map(|h| h.width)).unwrap_or(0.0)),
                    move || px(info.get().and_then(|(_, s, _, _)| s.header.map(|h| h.height)).unwrap_or(0.0)),
                ),
        );

    rect()
        .name(format!("dock:floating:{group_id}"))
        .style_with(&parts::FLOATING.style(), &states)
        .style_with(&parts::FLOATING_BORDER.style(), &states)
        .radius(move || parts::reactive_metrics().panel_radius.max(0.0))
        .border_width(move || info.get().map_or(0.0, |(_, _, _, b)| b))
        .style_with(&floating_style, &states)
        .position(
            move || px(info.get().map_or(-99_999.0, |(_, s, _, _)| s.rect.x)),
            move || px(info.get().map_or(-99_999.0, |(_, s, _, _)| s.rect.y)),
        )
        .size(
            move || px(info.get().map_or(0.0, |(_, s, _, _)| s.rect.width)),
            move || px(info.get().map_or(0.0, |(_, s, _, _)| s.rect.height)),
        )
        .stack_order(move || info.get().map_or(-100, |(idx, _, _, _)| 100 + idx * 10))
        .on_pointer_down_capture(move |_: &PointerEvent| {
            d_act.set_active_group(&gid_act);
        })
        .child(inner_clip)
}

pub(super) fn build_floating_resize_handle(dock: Dock, group_id: String, edge: ResizeEdge) -> Element {
    let info = {
        let d = dock.clone();
        let gid = group_id.clone();
        memo(move || {
            d.inner.state.with(|s| {
                let idx = s.floating.iter().position(|f| f.group.id == gid)?;
                let r = edge.handle_rect(s.floating[idx].rect, RESIZE_EDGE, RESIZE_CORNER);
                Some((idx as i32, r))
            })
        })
    };
    let d_drag = dock.clone();
    let gid_drag = group_id.clone();

    rect()
        .name(format!("dock:resize:{}:{}", edge.tag(), group_id))
        .cursor(edge.cursor())
        .position(
            move || px(info.get().map_or(-99_999.0, |(_, r)| r.x)),
            move || px(info.get().map_or(-99_999.0, |(_, r)| r.y)),
        )
        .size(
            move || px(info.get().map_or(0.0, |(_, r)| r.width)),
            move || px(info.get().map_or(0.0, |(_, r)| r.height)),
        )
        .stack_order(move || info.get().map_or(-100, |(idx, _)| 100 + idx * 10 + 5))
        .on_drag(move |e: &DragEvent| {
            if e.button != MouseButton::Left {
                return;
            }
            match e.phase {
                GesturePhase::Start => {
                    if d_drag.begin_floating_resize(&gid_drag) {
                        e.claim_gesture();
                    }
                }
                GesturePhase::Move => {
                    d_drag.update_floating_resize(&gid_drag, edge, e.translation);
                }
                GesturePhase::End => {
                    d_drag.end_floating_resize();
                }
                GesturePhase::Cancel => {
                    d_drag.cancel_floating_resize();
                }
            }
        })
}
