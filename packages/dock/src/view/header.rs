//! 组标题栏（主网格、浮动窗口、独立窗口共用）：标签条、标签项、标题栏空白处、内置按钮与标签键盘操作。

use std::rc::Rc;
use std::time::Duration;

use aureole::prelude::*;
use aureole::theme::tone;
use aureole::{
    Builtin, ClickEvent, Cursor, DragEvent, Effect, ElementHandle, FocusHandle, KeyEvent, MouseButton,
    PointerEvent, Property, Rect, ScrollHandle, States, Tween, VectorPath, WheelDelta, WheelEvent, is_motion_reduced, memo, ms,
    on_cleanup, scroll_x, scroll_y, signal,
};
use aureole_icons as icons;
use aureole_kit::MenuExt;

use crate::options::{
    DoubleClickAction, GroupActionsVisibility, GroupButton, TabCloseMode, TabPosition, TabStyle,
};
use crate::controller::{Dock, GroupHandle, PanelHandle};
use crate::drag::{DragCarrier, DragSubject, press, press_if_empty};
use crate::menus::{build_group_menu, build_tab_menu};
use crate::model::{DockRect, Side, GroupLocation};
use crate::ops;
use crate::parts;
use super::RenderSlots;

mod tab;

use tab::build_tab_item;

/// 弧角标签（`TabStyle::Curved`）在外侧留出的呼吸间隙（逻辑像素）。
const CURVED_OUTER_INSET: f32 = 4.0;

// ── 组标题栏（网格 / 浮动 / 弹出共用）───────────────────────────────────────

pub(super) fn build_group_header(dock: Dock, slots: Rc<RenderSlots>, group_id: String) -> Element {
    let tab_ids = {
        let d = dock.clone();
        let gid = group_id.clone();
        memo(move || d.inner.state.with(|s| ops::find_group(s, &gid).map_or_else(Vec::new, |g| g.panels.clone())))
    };

    // 记录标题栏在窗口中的精确矩形，供单标签 tear-out 判定与竖/横标签栏落点命中使用
    let bar_bounds = signal(Rect::default());
    {
        let d = dock.clone();
        let gid = group_id.clone();
        Effect::new(move || {
            let r = bar_bounds.get();
            if r.width > 0.0 && r.height > 0.0 {
                d.report_header_bounds(&gid, DockRect::from(r));
            }
        });
    }

    let tab_pos = {
        let d = dock.clone();
        memo(move || d.inner.options.with(|o| o.tab_position))
    };
    let is_vertical = memo(move || tab_pos.get().is_vertical());
    let tab_style = {
        let d = dock.clone();
        memo(move || d.inner.options.with(|o| o.tab_style))
    };
    let header_hovered = signal(false);
    let is_active_group = {
        let d = dock.clone();
        let gid = group_id.clone();
        memo(move || d.inner.state.with(|s| s.active_group.as_deref() == Some(gid.as_str())))
    };
    let show_right_actions = {
        let d = dock.clone();
        memo(move || {
            let vis = d.inner.options.with(|o| o.group_actions_visibility);
            match vis {
                GroupActionsVisibility::Always => true,
                GroupActionsVisibility::Auto => header_hovered.get() || is_active_group.get(),
                GroupActionsVisibility::OnHover => header_hovered.get(),
                GroupActionsVisibility::Hidden => false,
            }
        })
    };

    let d_menu = dock.clone();
    let gid_menu = group_id.clone();
    let hook_menu = slots.menu_hook.clone();
    let d_hdr_drag = dock.clone();
    let gid_hdr_drag = group_id.clone();
    let d_body = dock;
    let slots_body = slots.clone();
    let gid_body = group_id.clone();

    column()
        .name(format!("dock:header:{group_id}"))
        .style_when(move || matches!(tab_style.get(), TabStyle::Pill | TabStyle::Underline), &parts::HEADER.style())
        .style_when(move || tab_style.get() == TabStyle::Attached, &parts::HEADER_ATTACHED.style())
        .style_when(move || tab_style.get() == TabStyle::Curved, &parts::HEADER_CURVED.style())
        .style(&slots.styles.header)
        .report_bounds(bar_bounds)
        .on_hover(move |inside| header_hovered.set(inside))
        .on_drag(move |e: &DragEvent| press_if_empty(&d_hdr_drag, e, DragSubject::Group(gid_hdr_drag.clone())))
        .context_menu(move || build_group_menu(&d_menu, &gid_menu, hook_menu.as_ref()))
        .child_keyed(move || is_vertical.get(), move |vertical| {
            build_header_body(
                d_body.clone(),
                slots_body.clone(),
                gid_body.clone(),
                tab_ids,
                tab_pos,
                tab_style,
                show_right_actions,
                vertical,
            )
        })
}

fn build_header_body(
    dock: Dock,
    slots: Rc<RenderSlots>,
    group_id: String,
    tab_ids: Memo<Vec<String>>,
    tab_pos: Memo<TabPosition>,
    tab_style: Memo<TabStyle>,
    show_actions: Memo<bool>,
    vertical: bool,
) -> Element {
    let scroll_handle = ScrollHandle::new();
    let scroll_token = dock.register_tab_scroll(&group_id, scroll_handle);
    {
        let d = dock.clone();
        let gid = group_id.clone();
        on_cleanup(move || d.unregister_tab_scroll(&gid, scroll_token));
    }

    let d_tab = dock.clone();
    let slots_tab = slots.clone();
    let gid_tab = group_id.clone();

    let spacer = build_header_drag_spacer(dock.clone(), group_id.clone(), scroll_handle, vertical);

    let d_strip_drag = dock.clone();
    let gid_strip_drag = group_id.clone();
    let d_strip_dbl = dock.clone();
    let gid_strip_dbl = group_id.clone();
    let d_strip_cur = dock.clone();
    let gid_strip_cur = group_id.clone();

    // 宿主自定义组按钮区（跟随显隐策略按需柔和呈现，避免所有面板同时堆满按钮）
    let custom_actions = slots.render_group_actions.as_ref().map(|f| {
        let fade = Tween::new(if is_motion_reduced() { ms(0) } else { ms(120) }).ease_out();
        row()
            .align(Align::Center)
            .gap(2)
            .padding_x(if vertical { 0.0 } else { 3.0 })
            .shrink(0)
            .opacity(move || if show_actions.get() { 1.0 } else { 0.0 })
            .transition(Property::Opacity, fade)
            .on_pointer_down(|e: &PointerEvent| e.prevent_builtin(Builtin::DRAG))
            .on_double_click(|e: &ClickEvent| e.stop_propagation())
            .child(f(GroupHandle::new(dock.clone(), group_id.clone())))
    });

    let builtin_buttons = build_group_builtin_buttons(
        dock.clone(),
        group_id.clone(),
        scroll_handle,
        show_actions,
        slots.styles.button.clone(),
        vertical,
    );

    let hovered_tab = signal(None::<String>);
    let curved_strip_pad = {
        let d = dock.clone();
        memo(move || {
            if tab_style.get() != TabStyle::Curved {
                return 0.0;
            }
            let h = d.inner.options.with(|o| o.limits.header_height);
            let extent = if vertical { h } else { (h - CURVED_OUTER_INSET).max(22.0) };
            let m = parts::reactive_metrics();
            parts::curved_tab_radii(&m, extent).1
        })
    };

    if vertical {
        let tabs_strip = scroll_y(
            column()
                .width(pct(100))
                .min_height(move || px(scroll_handle.viewport_size()[1]))
                .padding_x(move || match tab_style.get() {
                    TabStyle::Pill => 4.0,
                    TabStyle::Underline | TabStyle::Attached | TabStyle::Curved => 0.0,
                })
                .padding_top(move || match tab_style.get() {
                    TabStyle::Pill => 4.0,
                    TabStyle::Underline | TabStyle::Attached => 0.0,
                    TabStyle::Curved => curved_strip_pad.get(),
                })
                .padding_bottom(move || if tab_style.get() == TabStyle::Curved { curved_strip_pad.get() } else { 0.0 })
                .gap(move || match tab_style.get() {
                    TabStyle::Pill => 3.0,
                    TabStyle::Underline => 2.0,
                    TabStyle::Attached | TabStyle::Curved => 0.0,
                })
                .accessibility_role(Role::TabList)
                .each(
                    move || tab_ids.get(),
                    |id| id.clone(),
                    move |pid| build_tab_item(d_tab.clone(), slots_tab.clone(), gid_tab.clone(), pid, true, hovered_tab),
                )
                .child(spacer),
        )
        .scroll_handle(scroll_handle)
        .scrollbar_size(2.0)
        .scrollbar_color(tone(|p| p.scrollbar.with_alpha(0.35)))
        .grow(1)
        .width(pct(100))
        .min_height(0)
        .cursor(move || header_drag_cursor(&d_strip_cur, &gid_strip_cur))
        .on_double_click(move |e: &ClickEvent| handle_header_double_click(&d_strip_dbl, &gid_strip_dbl, e))
        .on_drag(move |e: &DragEvent| press_if_empty(&d_strip_drag, e, DragSubject::Group(gid_strip_drag.clone())));

        // 浮窗或单组独立窗竖向标签溢出时，底部保留一小段常驻抓手便于拖动整窗
        let overflow_grip = {
            let d_show = dock.clone();
            let gid_show = group_id.clone();
            let show_grip = memo(move || {
                !d_show.is_locked()
                    && scroll_handle.max_offset()[1] > 1.0
                    && d_show
                        .inner
                        .state
                        .with(|s| ops::is_floating(s, &gid_show) || ops::is_sole_popout_group(s, &gid_show))
            });
            let d_drag = dock.clone();
            let gid_drag = group_id.clone();
            let d_dbl = dock.clone();
            let gid_dbl = group_id.clone();
            let d_cur = dock.clone();
            let gid_cur = group_id.clone();
            column().width(pct(100)).shrink(0).child_when(move || show_grip.get(), move || {
                let d_drag = d_drag.clone();
                let gid_drag = gid_drag.clone();
                let d_dbl = d_dbl.clone();
                let gid_dbl = gid_dbl.clone();
                let d_cur = d_cur.clone();
                let gid_cur = gid_cur.clone();
                row()
                    .width(pct(100))
                    .height(16)
                    .shrink(0)
                    .cursor(move || header_drag_cursor(&d_cur, &gid_cur))
                    .on_double_click(move |e: &ClickEvent| handle_header_double_click(&d_dbl, &gid_dbl, e))
                    .on_drag(move |e: &DragEvent| press(&d_drag, e, DragSubject::Group(gid_drag.clone())))
            })
        };

        let has_footer = {
            let d = dock.clone();
            let has_custom = slots.render_group_actions.is_some();
            memo(move || {
                if has_custom {
                    return true;
                }
                let opts = d.inner.options.get();
                if opts.group_actions_visibility == GroupActionsVisibility::Hidden {
                    return false;
                }
                if opts.locked {
                    opts.group_buttons.contains(&GroupButton::Overflow)
                        && (opts.overflow_pinned || scroll_handle.max_offset()[1] > 1.0)
                } else {
                    !opts.group_buttons.is_empty()
                }
            })
        };

        let mut footer = row()
            .width(pct(100))
            .align(Align::Center)
            .justify(Justify::End)
            .gap(4)
            .padding(move || if has_footer.get() { 6.0 } else { 0.0 })
            .shrink(0);
        if let Some(custom) = custom_actions {
            footer = footer.child(custom);
        }
        footer = footer.child(builtin_buttons);

        let line_left = rect()
            .style(&parts::HEADER_LINE.style())
            .height(pct(100))
            .width(move || px(if tab_pos.get() == TabPosition::Right && tab_style.get() != TabStyle::Curved { 1.0 } else { 0.0 }));
        let line_right = rect()
            .style(&parts::HEADER_LINE.style())
            .height(pct(100))
            .width(move || px(if tab_pos.get() == TabPosition::Left && tab_style.get() != TabStyle::Curved { 1.0 } else { 0.0 }));

        let content_col = column()
            .grow(1)
            .height(pct(100))
            .min_width(0)
            .min_height(0)
            .padding_left(move || if tab_style.get() == TabStyle::Curved && tab_pos.get() == TabPosition::Left { CURVED_OUTER_INSET } else { 0.0 })
            .padding_right(move || if tab_style.get() == TabStyle::Curved && tab_pos.get() == TabPosition::Right { CURVED_OUTER_INSET } else { 0.0 })
            .child(tabs_strip)
            .child(overflow_grip)
            .child(footer);

        return row()
            .full_size(true)
            .min_width(0)
            .min_height(0)
            .child(line_left)
            .child(content_col)
            .child(line_right);
    }

    // 水平标签栏（Top / Bottom）：
    // 注意 `scroll_x` 沿滚动轴方向不会把 `pct(100)` 解析为视口宽度，这里用 `scroll_handle.viewport_size()[0]`
    // 让内部标签行始终至少撑满整个滚动视口，避免空白标题栏只剩 28px 可拖动。
    let tabs_strip = scroll_x(
        row()
            .min_width(move || px(scroll_handle.viewport_size()[0]))
            .height(pct(100))
            .padding_left(move || match tab_style.get() {
                TabStyle::Pill => 4.0,
                TabStyle::Underline | TabStyle::Attached => 0.0,
                TabStyle::Curved => curved_strip_pad.get(),
            })
            .padding_right(move || if tab_style.get() == TabStyle::Curved { curved_strip_pad.get() } else { 0.0 })
            .gap(move || match tab_style.get() {
                TabStyle::Pill => 3.0,
                TabStyle::Underline => 2.0,
                TabStyle::Attached | TabStyle::Curved => 0.0,
            })
            .align(Align::Center)
            .accessibility_role(Role::TabList)
            .each(
                move || tab_ids.get(),
                |id| id.clone(),
                move |pid| build_tab_item(d_tab.clone(), slots_tab.clone(), gid_tab.clone(), pid, false, hovered_tab),
            )
            .child(spacer),
    )
    .scroll_handle(scroll_handle)
    .scrollbar_size(2.0)
    .scrollbar_color(tone(|p| p.scrollbar.with_alpha(0.35)))
    .grow(1)
    .height(pct(100))
    .min_width(0)
    .cursor(move || header_drag_cursor(&d_strip_cur, &gid_strip_cur))
    .on_double_click(move |e: &ClickEvent| handle_header_double_click(&d_strip_dbl, &gid_strip_dbl, e))
    .on_drag(move |e: &DragEvent| press_if_empty(&d_strip_drag, e, DragSubject::Group(gid_strip_drag.clone())))
    .on_wheel(move |e: &WheelEvent| {
        let (dx, dy) = match e.delta {
            WheelDelta::Pixels([x, y]) => (x, y),
            WheelDelta::Lines([x, y]) => (x * 32.0, y * 32.0),
        };
        if dy.abs() > dx.abs() && scroll_handle.max_offset()[0] > 0.0 {
            scroll_handle.scroll_by(dy, 0.0);
            e.prevent_builtin(Builtin::SCROLL);
            e.stop_propagation();
        }
    });

    // 浮窗或单组独立窗标签溢出铺满整个标签条时，右侧保留一小段常驻抓手，保证整窗仍可随手拖动
    let overflow_grip = {
        let d_show = dock.clone();
        let gid_show = group_id.clone();
        let show_grip = memo(move || {
            !d_show.is_locked()
                && scroll_handle.max_offset()[0] > 1.0
                && d_show
                    .inner
                    .state
                    .with(|s| ops::is_floating(s, &gid_show) || ops::is_sole_popout_group(s, &gid_show))
        });
        let d_drag = dock.clone();
        let gid_drag = group_id.clone();
        let d_dbl = dock.clone();
        let gid_dbl = group_id.clone();
        let d_cur = dock.clone();
        let gid_cur = group_id.clone();
        row().height(pct(100)).shrink(0).child_when(move || show_grip.get(), move || {
            let d_drag = d_drag.clone();
            let gid_drag = gid_drag.clone();
            let d_dbl = d_dbl.clone();
            let gid_dbl = gid_dbl.clone();
            let d_cur = d_cur.clone();
            let gid_cur = gid_cur.clone();
            row()
                .width(20)
                .height(pct(100))
                .shrink(0)
                .cursor(move || header_drag_cursor(&d_cur, &gid_cur))
                .on_double_click(move |e: &ClickEvent| handle_header_double_click(&d_dbl, &gid_dbl, e))
                .on_drag(move |e: &DragEvent| press(&d_drag, e, DragSubject::Group(gid_drag.clone())))
        })
    };

    let line_top = rect()
        .style(&parts::HEADER_LINE.style())
        .width(pct(100))
        .height(move || px(if tab_pos.get() == TabPosition::Bottom && tab_style.get() != TabStyle::Curved { 1.0 } else { 0.0 }));
    let line_bottom = rect()
        .style(&parts::HEADER_LINE.style())
        .width(pct(100))
        .height(move || px(if tab_pos.get() == TabPosition::Top && tab_style.get() != TabStyle::Curved { 1.0 } else { 0.0 }));

    let mut content_row = row()
        .grow(1)
        .width(pct(100))
        .min_height(0)
        .padding_top(move || if tab_style.get() == TabStyle::Curved && tab_pos.get() == TabPosition::Top { CURVED_OUTER_INSET } else { 0.0 })
        .padding_bottom(move || if tab_style.get() == TabStyle::Curved && tab_pos.get() == TabPosition::Bottom { CURVED_OUTER_INSET } else { 0.0 })
        .align(Align::Center)
        .child(tabs_strip)
        .child(overflow_grip);
    if let Some(custom) = custom_actions {
        content_row = content_row.child(custom);
    }
    content_row = content_row.child(builtin_buttons);

    column()
        .full_size(true)
        .min_width(0)
        .min_height(0)
        .child(line_top)
        .child(content_row)
        .child(line_bottom)
}

fn header_drag_cursor(dock: &Dock, group_id: &str) -> Cursor {
    if dock.is_locked() {
        return Cursor::Default;
    }
    let moving = dock.inner.drag.with(|dr| {
        dr.as_ref().is_some_and(|s| {
            matches!(&s.carrier, DragCarrier::Floating { group: g } | DragCarrier::Popout { group: g, .. } if g == group_id)
        })
    });
    if moving {
        Cursor::Grabbing
    } else if dock.inner.state.with(|s| ops::is_floating(s, group_id) || ops::is_sole_popout_group(s, group_id)) {
        Cursor::Grab
    } else {
        Cursor::Default
    }
}

fn handle_header_double_click(dock: &Dock, group_id: &str, e: &ClickEvent) {
    e.stop_propagation();
    if dock.is_locked_untracked() {
        return;
    }
    let mode = dock.inner.options.get_untracked().double_click;
    if mode == DoubleClickAction::None {
        return;
    }
    let (loc, sole_popout) = dock
        .inner
        .state
        .with_untracked(|s| (ops::location_of(s, group_id), ops::is_sole_popout_group(s, group_id)));
    match loc {
        Some(GroupLocation::Floating) => dock.dock_group(group_id, Side::Right),
        Some(GroupLocation::Popout) if sole_popout => dock.dock_group(group_id, Side::Right),
        Some(GroupLocation::Grid | GroupLocation::Popout) => match mode {
            DoubleClickAction::Maximize => dock.toggle_maximize(group_id),
            DoubleClickAction::Float => dock.float_group(group_id, None),
            DoubleClickAction::None => {}
        },
        None => {}
    }
}

fn build_header_drag_spacer(
    dock: Dock,
    group_id: String,
    scroll_handle: ScrollHandle,
    vertical: bool,
) -> Element {
    let d_dbl = dock.clone();
    let gid_dbl = group_id.clone();
    let d_drag = dock.clone();
    let gid_drag = group_id.clone();
    let d_cur = dock.clone();
    let gid_cur = group_id.clone();

    let base = row()
        .name(format!("dock:header-spacer:{group_id}"))
        .grow(1)
        .cursor(move || header_drag_cursor(&d_cur, &gid_cur))
        .on_double_click(move |e: &ClickEvent| handle_header_double_click(&d_dbl, &gid_dbl, e))
        .on_drag(move |e: &DragEvent| press(&d_drag, e, DragSubject::Group(gid_drag.clone())));

    if vertical {
        base.width(pct(100))
            .min_height(move || px(if scroll_handle.viewport_size()[1] > 0.0 { 0.0 } else { 28.0 }))
    } else {
        base.height(pct(100))
            // 首帧视口尚未上报宽度前保留 28px 占位，视口宽度就绪后自动放开到 0 避免标签临近满宽时误触发溢出滚动
            .min_width(move || px(if scroll_handle.viewport_size()[0] > 0.0 { 0.0 } else { 28.0 }))
    }
}

fn build_group_builtin_buttons(
    dock: Dock,
    group_id: String,
    scroll_handle: ScrollHandle,
    show_actions: Memo<bool>,
    button_style: Style,
    vertical: bool,
) -> Element {
    let buttons = {
        let d = dock.clone();
        memo(move || {
            let opts = d.inner.options.get();
            if opts.group_actions_visibility == GroupActionsVisibility::Hidden {
                Vec::new()
            } else if opts.locked {
                opts.group_buttons.into_iter().filter(|b| *b == GroupButton::Overflow).collect()
            } else {
                opts.group_buttons
            }
        })
    };
    let d_item = dock.clone();
    let gid_item = group_id.clone();

    row()
        .align(Align::Center)
        .gap(if vertical { 4 } else { 2 })
        .padding_right(if vertical { 0 } else { 5 })
        .shrink(0)
        .on_pointer_down(|e: &PointerEvent| e.prevent_builtin(Builtin::DRAG))
        .on_double_click(|e: &ClickEvent| e.stop_propagation())
        .each(
            move || buttons.get(),
            |btn| *btn,
            move |btn| build_one_group_button(d_item.clone(), gid_item.clone(), btn, scroll_handle, show_actions, button_style.clone(), vertical),
        )
}

fn build_one_group_button(
    dock: Dock,
    group_id: String,
    kind: GroupButton,
    scroll_handle: ScrollHandle,
    show_actions: Memo<bool>,
    button_style: Style,
    vertical: bool,
) -> Element {
    let fade = Tween::new(if is_motion_reduced() { ms(0) } else { ms(120) }).ease_out();
    match kind {
        GroupButton::Overflow => {
            let show_overflow = {
                let d = dock.clone();
                let axis = usize::from(vertical);
                memo(move || d.inner.options.with(|o| o.overflow_pinned) || scroll_handle.max_offset()[axis] > 1.0)
            };
            let d_menu = dock.clone();
            let gid_menu = group_id.clone();
            let d_tip = dock.clone();
            row().child_when(
                move || show_overflow.get(),
                move || {
                    let d_menu = d_menu.clone();
                    let gid_menu = gid_menu.clone();
                    let d_tip = d_tip.clone();
                    let d_name = d_tip.clone();
                    row()
                        .name(format!("dock:action:overflow:{gid_menu}"))
                        .style(&parts::ACTION_BUTTON.style())
                        .style(&button_style)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .accessibility_role(Role::Button)
                        .accessibility_name(move || d_name.inner.options.with(|o| o.texts.more_tabs.clone()))
                        .tooltip(move || d_tip.inner.options.with(|o| o.texts.more_tabs.clone()))
                        .child(icons::chevron_down().size(13, 13))
                        .menu_dynamic(move || d_menu.build_overflow_menu(&gid_menu))
                },
            )
        }
        GroupButton::Maximize => {
            let visible = {
                let d = dock.clone();
                let gid = group_id.clone();
                memo(move || {
                    d.inner.state.with(|s| {
                        let loc = ops::location_of(s, &gid);
                        loc == Some(GroupLocation::Grid) || (loc == Some(GroupLocation::Popout) && !ops::is_sole_popout_group(s, &gid))
                    })
                })
            };
            let is_max = {
                let d = dock.clone();
                let gid = group_id.clone();
                memo(move || d.inner.state.with(|s| s.maximized.as_deref() == Some(gid.as_str())))
            };
            let d_click = dock.clone();
            let gid_click = group_id.clone();
            let d_tip = dock.clone();
            row().child_when(
                move || visible.get(),
                move || {
                    let d_click = d_click.clone();
                    let gid_click = gid_click.clone();
                    let d_tip = d_tip.clone();
                    let d_name = d_tip.clone();
                    let btn_focused = signal(false);
                    row()
                        .name(format!("dock:action:maximize:{gid_click}"))
                        .style(&parts::ACTION_BUTTON.style())
                        .style(&button_style)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .accessibility_role(Role::Button)
                        .accessibility_name(move || {
                            let maxed = is_max.get();
                            d_name.inner.options.with(|o| if maxed { o.texts.restore.clone() } else { o.texts.maximize.clone() })
                        })
                        .opacity(move || if show_actions.get() || is_max.get() || btn_focused.get() { 1.0 } else { 0.0 })
                        .transition(Property::Opacity, fade)
                        .on_focus(move |is_focused| btn_focused.set(is_focused))
                        .tooltip(move || {
                            let maxed = is_max.get();
                            d_tip.inner.options.with(|o| if maxed { o.texts.restore.clone() } else { o.texts.maximize.clone() })
                        })
                        .on_click(move |e: &ClickEvent| {
                            e.stop_propagation();
                            if !d_click.is_locked_untracked() {
                                d_click.toggle_maximize(&gid_click);
                            }
                        })
                        .child_keyed(
                            move || is_max.get(),
                            |maxed| if maxed { icons::minimize().size(13, 13) } else { icons::maximize().size(13, 13) },
                        )
                },
            )
        }
        GroupButton::Float => {
            let state = {
                let d = dock.clone();
                let gid = group_id.clone();
                memo(move || {
                    d.inner.state.with(|s| {
                        let loc = ops::location_of(s, &gid)?;
                        let detached = loc != GroupLocation::Grid;
                        let can_float = ops::find_group(s, &gid)
                            .is_some_and(|g| !g.panels.is_empty() && g.panels.iter().all(|id| s.panels.get(id).is_some_and(|p| p.floatable)));
                        (detached || can_float).then_some(detached)
                    })
                })
            };
            let d_click = dock.clone();
            let gid_click = group_id.clone();
            let d_tip = dock.clone();
            row().child_when(
                move || state.get().is_some(),
                move || {
                    let d_click = d_click.clone();
                    let gid_click = gid_click.clone();
                    let d_tip = d_tip.clone();
                    let d_name = d_tip.clone();
                    let btn_focused = signal(false);
                    row()
                        .name(format!("dock:action:float:{gid_click}"))
                        .style(&parts::ACTION_BUTTON.style())
                        .style(&button_style)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .accessibility_role(Role::Button)
                        .accessibility_name(move || {
                            let detached = state.get().unwrap_or(false);
                            d_name.inner.options.with(|o| if detached { o.texts.dock.clone() } else { o.texts.float.clone() })
                        })
                        .opacity(move || if show_actions.get() || state.get() == Some(true) || btn_focused.get() { 1.0 } else { 0.0 })
                        .transition(Property::Opacity, fade)
                        .on_focus(move |is_focused| btn_focused.set(is_focused))
                        .tooltip(move || {
                            let detached = state.get().unwrap_or(false);
                            d_tip.inner.options.with(|o| if detached { o.texts.dock.clone() } else { o.texts.float.clone() })
                        })
                        .on_click(move |e: &ClickEvent| {
                            e.stop_propagation();
                            if d_click.is_locked_untracked() {
                                return;
                            }
                            if state.get().unwrap_or(false) {
                                d_click.dock_group(&gid_click, Side::Right);
                            } else {
                                d_click.float_group(&gid_click, None);
                            }
                        })
                        .child_keyed(
                            move || state.get().unwrap_or(false),
                            |detached| {
                                if detached {
                                    icons::panel_right().size(13, 13)
                                } else {
                                    icons::picture_in_picture_2().size(13, 13)
                                }
                            },
                        )
                },
            )
        }
    }
}
