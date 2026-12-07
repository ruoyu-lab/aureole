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
use crate::model::{DockRect, DockSide, GroupLocation};
use crate::ops;
use crate::parts;
use super::RenderSlots;

/// 弧角标签（`TabStyle::Curved`）在外侧留出的呼吸间隙（逻辑像素）。
const CURVED_OUTER_INSET: f32 = 4.0;
/// 凹弧角耳翼向标签主体内部延伸的比例（5%），防止 HiDPI 下接缝处透出亚像素暗线。
const CURVED_EAR_OVERLAP_RATIO: f32 = 0.05;

/// 弧角标签（`TabStyle::Curved`）外翻凹弧角耳翼的八向矢量路径（全部保持 1:1 圆弧与 5% 主体重叠）。
fn curved_ear_path(pos: TabPosition, leading: bool) -> VectorPath {
    match (pos, leading) {
        (TabPosition::Top, true) => {
            VectorPath::svg("M 10 0 C 10 5.523 5.523 10 0 10 L 10.5 10 L 10.5 0 Z").view_box(0.0, 0.0, 10.5, 10.0)
        }
        (TabPosition::Top, false) => {
            VectorPath::svg("M 0 0 C 0 5.523 4.477 10 10 10 L -0.5 10 L -0.5 0 Z").view_box(-0.5, 0.0, 10.5, 10.0)
        }
        (TabPosition::Bottom, true) => {
            VectorPath::svg("M 10 10 C 10 4.477 5.523 0 0 0 L 10.5 0 L 10.5 10 Z").view_box(0.0, 0.0, 10.5, 10.0)
        }
        (TabPosition::Bottom, false) => {
            VectorPath::svg("M 0 10 C 0 4.477 4.477 0 10 0 L -0.5 0 L -0.5 10 Z").view_box(-0.5, 0.0, 10.5, 10.0)
        }
        (TabPosition::Left, true) => {
            VectorPath::svg("M 10 0 C 10 5.523 5.523 10 0 10 L 0 10.5 L 10 10.5 Z").view_box(0.0, 0.0, 10.0, 10.5)
        }
        (TabPosition::Left, false) => {
            VectorPath::svg("M 0 0 C 5.523 0 10 4.477 10 10 L 10 -0.5 L 0 -0.5 Z").view_box(0.0, -0.5, 10.0, 10.5)
        }
        (TabPosition::Right, true) => {
            VectorPath::svg("M 0 0 C 0 5.523 4.477 10 10 10 L 10 10.5 L 0 10.5 Z").view_box(0.0, 0.0, 10.0, 10.5)
        }
        (TabPosition::Right, false) => {
            VectorPath::svg("M 10 0 C 4.477 0 0 4.477 0 10 L 0 -0.5 L 10 -0.5 Z").view_box(0.0, -0.5, 10.0, 10.5)
        }
    }
}

/// 构建弧角标签的内容侧直角补平垫片与两侧外翻凹弧角耳翼（绝对定位在底层，绝不推动流式布局）。
/// `active == true` 时用于活动标签（主体背景由 `tab_inner` 绘制）；`active == false` 时用于非活动悬停态（自带微亮圆角主体、直达内容区并带同色凹弧角耳翼）。
fn build_curved_chrome(pos: TabPosition, outer_r: f32, ear_r: f32, active: bool) -> Element {
    let overlap_len = ear_r * (1.0 + CURVED_EAR_OVERLAP_RATIO);
    let mut layer = rect().position(px(0.0), px(0.0)).full_size(true);
    let fill_style = if active { parts::TAB_CURVED_ACTIVE.style() } else { parts::TAB_CURVED_HOVER.style() };
    let ear_style = if active { parts::TAB_CURVED_EAR.style() } else { parts::TAB_CURVED_HOVER.style() };

    if !active {
        layer = layer.child(rect().position(px(0.0), px(0.0)).full_size(true).style(&fill_style).radius(outer_r));
    }

    // 1. 补平内容侧的两个圆角，让标签内容侧直边无缝贴齐面板主体
    if outer_r > 0.0 {
        let cap = rect().style(&fill_style).padding(0).gap(0);
        let cap = match pos {
            TabPosition::Top => cap.inset_left(px(0.0)).inset_right(px(0.0)).inset_bottom(px(0.0)).height(px(outer_r)),
            TabPosition::Bottom => cap.inset_left(px(0.0)).inset_right(px(0.0)).inset_top(px(0.0)).height(px(outer_r)),
            TabPosition::Left => cap.inset_top(px(0.0)).inset_bottom(px(0.0)).inset_right(px(0.0)).width(px(outer_r)),
            TabPosition::Right => cap.inset_top(px(0.0)).inset_bottom(px(0.0)).inset_left(px(0.0)).width(px(outer_r)),
        };
        layer = layer.child(cap);
    }

    // 2. 两侧向外平滑展开的凹弧角耳翼（耳翼路径只取 color 填充，容器背景强制透明，避免底色盖成实心方块）
    if ear_r > 0.0 {
        let ear_a = path(curved_ear_path(pos, true)).style(&ear_style).background(Color::TRANSPARENT);
        let ear_b = path(curved_ear_path(pos, false)).style(&ear_style).background(Color::TRANSPARENT);
        let (ear_a, ear_b) = match pos {
            TabPosition::Top => (
                ear_a.inset_left(px(-ear_r)).inset_bottom(px(0.0)).size(px(overlap_len), px(ear_r)),
                ear_b.inset_right(px(-ear_r)).inset_bottom(px(0.0)).size(px(overlap_len), px(ear_r)),
            ),
            TabPosition::Bottom => (
                ear_a.inset_left(px(-ear_r)).inset_top(px(0.0)).size(px(overlap_len), px(ear_r)),
                ear_b.inset_right(px(-ear_r)).inset_top(px(0.0)).size(px(overlap_len), px(ear_r)),
            ),
            TabPosition::Left => (
                ear_a.inset_top(px(-ear_r)).inset_right(px(0.0)).size(px(ear_r), px(overlap_len)),
                ear_b.inset_bottom(px(-ear_r)).inset_right(px(0.0)).size(px(ear_r), px(overlap_len)),
            ),
            TabPosition::Right => (
                ear_a.inset_top(px(-ear_r)).inset_left(px(0.0)).size(px(ear_r), px(overlap_len)),
                ear_b.inset_bottom(px(-ear_r)).inset_left(px(0.0)).size(px(ear_r), px(overlap_len)),
            ),
        };
        layer = layer.child(ear_a).child(ear_b);
    }

    layer
}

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
        Some(GroupLocation::Floating) => dock.dock_group(group_id, DockSide::Right),
        Some(GroupLocation::Popout) if sole_popout => dock.dock_group(group_id, DockSide::Right),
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
                                d_click.dock_group(&gid_click, DockSide::Right);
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

// ── 单个标签项 ──────────────────────────────────────────────────────────────

fn build_tab_item(
    dock: Dock,
    slots: Rc<RenderSlots>,
    group_id: String,
    panel_id: String,
    vertical: bool,
    hovered_tab: Signal<Option<String>>,
) -> Element {
    let focus_handle = FocusHandle::new();
    let focus_token = dock.register_tab_focus(&panel_id, focus_handle);
    {
        let d = dock.clone();
        let pid = panel_id.clone();
        on_cleanup(move || {
            d.unregister_tab_focus(&pid, focus_token);
            if hovered_tab.with_untracked(|cur| cur.as_deref() == Some(pid.as_str())) {
                hovered_tab.set(None);
            }
        });
    }

    let tab_bounds = signal(Rect::default());
    {
        let d = dock.clone();
        let gid = group_id.clone();
        let pid = panel_id.clone();
        Effect::new(move || {
            let r = tab_bounds.get();
            if r.width > 0.0 && r.height > 0.0 {
                d.report_tab_bounds(&gid, &pid, DockRect::from(r));
            }
        });
    }

    let is_front = {
        let d = dock.clone();
        let gid = group_id.clone();
        let pid = panel_id.clone();
        memo(move || d.inner.state.with(|s| ops::find_group(s, &gid).and_then(|g| g.active.as_deref()) == Some(pid.as_str())))
    };
    let tab_el_handle = ElementHandle::new();
    Effect::new(move || {
        if is_front.get() {
            tab_el_handle.scroll_into_view();
        }
    });
    let is_active_group = {
        let d = dock.clone();
        let gid = group_id.clone();
        memo(move || d.inner.state.with(|s| s.active_group.as_deref() == Some(gid.as_str())))
    };
    let is_dragging_out = {
        let d = dock.clone();
        let pid = panel_id.clone();
        memo(move || {
            d.inner.drag.with(|dr| dr.as_ref().is_some_and(|s| s.is_lifting(&pid)))
        })
    };
    let closable = {
        let d = dock.clone();
        let pid = panel_id.clone();
        memo(move || {
            let (locked, close_mode) = d.inner.options.with(|o| (o.locked, o.tab_close));
            !locked && close_mode != TabCloseMode::None && d.inner.state.with(|s| s.panels.get(&pid).is_some_and(|p| p.closable))
        })
    };
    let close_at_start = {
        let d = dock.clone();
        memo(move || d.inner.options.with(|o| o.tab_close == TabCloseMode::Start))
    };
    let tab_pos = {
        let d = dock.clone();
        memo(move || d.inner.options.with(|o| o.tab_position))
    };
    let tab_style = {
        let d = dock.clone();
        memo(move || d.inner.options.with(|o| o.tab_style))
    };
    let row_height = {
        let d = dock.clone();
        memo(move || d.inner.options.with(|o| o.limits.header_height))
    };
    let pill_height = {
        let d = dock.clone();
        memo(move || d.inner.options.with(|o| ((o.limits.header_height - 8.0).clamp(22.0, 28.0) * 0.5).round() * 2.0))
    };
    let show_tab_divider = {
        let d = dock.clone();
        let gid = group_id.clone();
        let pid = panel_id.clone();
        memo(move || {
            let hovered = hovered_tab.get();
            if hovered.as_deref() == Some(pid.as_str()) {
                return false;
            }
            d.inner.state.with(|s| {
                let Some(g) = ops::find_group(s, &gid) else { return false };
                if g.active.as_deref() == Some(pid.as_str()) {
                    return false;
                }
                let Some(idx) = g.panels.iter().position(|id| id == &pid) else { return false };
                g.panels.get(idx + 1).is_some_and(|next| {
                    g.active.as_deref() != Some(next.as_str()) && hovered.as_deref() != Some(next.as_str())
                })
            })
        })
    };
    let draggable = {
        let d = dock.clone();
        let pid = panel_id.clone();
        memo(move || !d.is_locked() && d.inner.state.with(|s| s.panels.get(&pid).is_some_and(|p| p.draggable)))
    };

    let tab_body = if let Some(custom) = &slots.render_tab {
        let el = custom(PanelHandle::new(dock.clone(), panel_id.clone()));
        if vertical {
            row().grow(1).min_width(0).align(Align::Center).clip(true).child(el)
        } else {
            el
        }
    } else {
        let d = dock.clone();
        let pid = panel_id.clone();
        let label = text(move || d.inner.state.with(|s| s.panels.get(&pid).map_or_else(String::new, |p| p.title.clone()))).max_lines(1);
        if vertical {
            row().grow(1).min_width(0).align(Align::Center).clip(true).child(label.min_width(0))
        } else {
            label.shrink(0)
        }
    };

    let make_close_btn = {
        let d = dock.clone();
        let pid = panel_id.clone();
        let tab_close_style = slots.styles.tab_close.clone();
        move || {
            let d_click = d.clone();
            let pid_click = pid.clone();
            let d_tip = d.clone();
            let d_name = d.clone();
            let pid_name = pid.clone();
            row()
                .name(format!("dock:tab-close:{pid}"))
                .style(&parts::TAB_CLOSE.style())
                .size(
                    move || px(parts::tab_close_size(&parts::reactive_metrics())),
                    move || px(parts::tab_close_size(&parts::reactive_metrics())),
                )
                .radius(move || {
                    let m = parts::reactive_metrics();
                    parts::scaled_radius(&m, parts::tab_close_size(&m))
                })
                .style(&tab_close_style)
                .shrink(0)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .accessibility_role(Role::Button)
                .accessibility_name(move || {
                    let close = d_name.inner.options.with(|o| o.texts.close.clone());
                    let title = d_name.inner.state.with(|s| s.panels.get(&pid_name).map_or_else(String::new, |p| p.title.clone()));
                    if title.is_empty() { close } else { format!("{close} {title}") }
                })
                .tooltip(move || d_tip.inner.options.with(|o| o.texts.close.clone()))
                .on_pointer_down(move |e: &PointerEvent| {
                    e.stop_propagation();
                    e.prevent_builtin(Builtin::DRAG);
                })
                .on_click(move |e: &ClickEvent| {
                    e.stop_propagation();
                    d_click.close_panel(&pid_click);
                })
                .child(icons::x().size(11, 11))
        }
    };

    let close_start = make_close_btn.clone();
    let close_end = make_close_btn;

    let indicator_states = States::new().selected(move || is_active_group.get());
    let (ind_a, ind_b) = if vertical {
        let left_indicator = rect()
            .style_with(&parts::TAB_INDICATOR.style(), &indicator_states)
            .position(px(0.0), px(0.0))
            .height(pct(100))
            .width(move || {
                let show = is_front.get()
                    && match tab_style.get() {
                        TabStyle::Pill | TabStyle::Curved => false,
                        TabStyle::Underline => tab_pos.get() == TabPosition::Right,
                        TabStyle::Attached => tab_pos.get() == TabPosition::Left,
                    };
                px(if show { 2.0 } else { 0.0 })
            });
        let right_indicator = rect()
            .style_with(&parts::TAB_INDICATOR.style(), &indicator_states)
            .inset_right(px(0.0))
            .inset_top(px(0.0))
            .height(pct(100))
            .width(move || {
                let show = is_front.get()
                    && match tab_style.get() {
                        TabStyle::Pill | TabStyle::Curved => false,
                        TabStyle::Underline => tab_pos.get() == TabPosition::Left,
                        TabStyle::Attached => tab_pos.get() == TabPosition::Right,
                    };
                px(if show { 2.0 } else { 0.0 })
            });
        (left_indicator, right_indicator)
    } else {
        let top_indicator = rect()
            .style_with(&parts::TAB_INDICATOR.style(), &indicator_states)
            .position(px(0.0), px(0.0))
            .width(pct(100))
            .height(move || {
                let show = is_front.get()
                    && match tab_style.get() {
                        TabStyle::Pill | TabStyle::Curved => false,
                        TabStyle::Underline => tab_pos.get() == TabPosition::Bottom,
                        TabStyle::Attached => tab_pos.get() == TabPosition::Top,
                    };
                px(if show { 2.0 } else { 0.0 })
            });
        let bottom_indicator = rect()
            .style_with(&parts::TAB_INDICATOR.style(), &indicator_states)
            .inset_left(px(0.0))
            .inset_bottom(px(0.0))
            .width(pct(100))
            .height(move || {
                let show = is_front.get()
                    && match tab_style.get() {
                        TabStyle::Pill | TabStyle::Curved => false,
                        TabStyle::Underline => tab_pos.get() == TabPosition::Top,
                        TabStyle::Attached => tab_pos.get() == TabPosition::Bottom,
                    };
                px(if show { 2.0 } else { 0.0 })
            });
        (top_indicator, bottom_indicator)
    };

    let d_down = dock.clone();
    let pid_down = panel_id.clone();
    let d_mid = dock.clone();
    let pid_mid = panel_id.clone();
    let d_drag = dock.clone();
    let pid_drag = panel_id.clone();
    let d_key = dock.clone();
    let gid_key = group_id.clone();
    let pid_key = panel_id.clone();
    let d_menu = dock.clone();
    let pid_menu = panel_id.clone();
    let hook_menu = slots.menu_hook.clone();

    // 在标签栏里拖动：被拖的跟手（外层平移），邻居让位（内层平移）。松手改顺序时这两层在同一帧换算到新布局上，
    // 画面不动，再由被拖的标签从松手处滑进新位置（不靠布局位置的过渡：它晚一帧才开始，接不上）
    let follow = {
        let d = dock.clone();
        let pid = panel_id.clone();
        memo(move || d.inner.tab_follow.with(|f| f.as_ref().filter(|(id, _)| *id == pid).map_or(0.0, |(_, x)| *x)))
    };
    let lifted = {
        let d = dock.clone();
        let pid = panel_id.clone();
        memo(move || d.inner.tab_follow.with(|f| f.as_ref().is_some_and(|(id, _)| *id == pid)))
    };
    let shift = {
        let d = dock.clone();
        let pid = panel_id.clone();
        memo(move || d.inner.tab_shifts.with(|s| s.get(&pid).copied().unwrap_or(0.0)))
    };
    let motion = if is_motion_reduced() { Duration::ZERO } else { dock.inner.options.get_untracked().drag.motion };

    // 按当前标签实际高度与关闭按钮尺寸几何推导留白，确保关闭按钮上 / 外侧 / 下严格等距
    let effective_tab_height = move || match tab_style.get() {
        TabStyle::Pill => pill_height.get(),
        TabStyle::Curved => if vertical { row_height.get() } else { (row_height.get() - CURVED_OUTER_INSET).max(22.0) },
        TabStyle::Underline | TabStyle::Attached => if vertical { row_height.get() } else { (row_height.get() - 1.0).max(22.0) },
    };
    let close_side_pad = move || {
        let m = parts::reactive_metrics();
        let close_sz = parts::tab_close_size(&m);
        ((effective_tab_height() - close_sz) * 0.5).max(2.0)
    };
    let plain_side_pad = move || {
        if tab_style.get() == TabStyle::Pill {
            let m = parts::reactive_metrics();
            let h = pill_height.get();
            if parts::pill_tab_radius(&m, h) >= h * 0.45 { 12.0 } else { 10.0 }
        } else {
            10.0
        }
    };
    let pad_left = move || {
        if closable.get() && close_at_start.get() { close_side_pad() } else { plain_side_pad() }
    };
    let pad_right = move || {
        if closable.get() && !close_at_start.get() { close_side_pad() } else { plain_side_pad() }
    };
    let tab_gap = move || match tab_style.get() {
        TabStyle::Pill => close_side_pad().clamp(4.0, 6.0),
        TabStyle::Curved => close_side_pad().clamp(4.0, 6.0),
        TabStyle::Underline | TabStyle::Attached => 6.0,
    };

    let tab_hovered = signal(false);
    let curved_chrome_key = memo(move || {
        if tab_style.get() == TabStyle::Curved && is_front.get() {
            let m = parts::reactive_metrics();
            let (outer, ear) = parts::curved_tab_radii(&m, effective_tab_height());
            Some((tab_pos.get(), outer.to_bits(), ear.to_bits()))
        } else {
            None
        }
    });
    let curved_hover_key = memo(move || {
        if tab_style.get() == TabStyle::Curved {
            let m = parts::reactive_metrics();
            let (outer, ear) = parts::curved_tab_radii(&m, effective_tab_height());
            Some((tab_pos.get(), outer.to_bits(), ear.to_bits()))
        } else {
            None
        }
    });

    let hover_fade = Tween::new(if is_motion_reduced() { ms(0) } else { ms(100) }).ease_out();
    // 非活动弧角标签悬停层：与活动标签同形直达内容区（顶圆角 + 底平直 + 外翻凹弧角），柔和微亮浮现、点击零形态跳变
    let curved_hover_bg = rect()
        .name(format!("dock:tab-hover:{panel_id}"))
        .position(px(0.0), px(0.0))
        .full_size(true)
        .opacity(move || if tab_style.get() == TabStyle::Curved && !is_front.get() && tab_hovered.get() { 1.0 } else { 0.0 })
        .transition(Property::Opacity, hover_fade)
        .child_keyed(move || curved_hover_key.get(), |key| {
            if let Some((pos, outer_bits, ear_bits)) = key {
                build_curved_chrome(pos, f32::from_bits(outer_bits), f32::from_bits(ear_bits), false)
            } else {
                rect().position(px(0.0), px(0.0)).size(0, 0)
            }
        });

    let d_tab_name = dock.clone();
    let pid_tab_name = panel_id.clone();
    let pid_hover = panel_id.clone();
    let tab_states = States::new().selected(move || is_front.get());
    let mut tab_inner = row()
        .name(format!("dock:tab:{panel_id}"))
        .height(move || {
            if tab_style.get() == TabStyle::Pill {
                px(pill_height.get())
            } else if vertical {
                px(row_height.get())
            } else {
                pct(100)
            }
        })
        .radius(move || {
            let m = parts::reactive_metrics();
            match tab_style.get() {
                TabStyle::Pill => parts::pill_tab_radius(&m, pill_height.get()),
                TabStyle::Curved => {
                    let (outer, _) = parts::curved_tab_radii(&m, effective_tab_height());
                    if is_front.get() { outer } else { 0.0 }
                }
                TabStyle::Underline | TabStyle::Attached => 0.0,
            }
        })
        .shrink(0)
        .align(Align::Center)
        .focusable(true)
        .focus_handle(focus_handle)
        .element_handle(tab_el_handle)
        .accessibility_role(Role::Tab)
        .accessibility_selected(move || is_front.get())
        .accessibility_name(move || d_tab_name.inner.state.with(|s| s.panels.get(&pid_tab_name).map_or_else(String::new, |p| p.title.clone())))
        .report_bounds(tab_bounds)
        .cursor(move || if draggable.get() { Cursor::Pointer } else { Cursor::Default })
        .opacity(move || if is_dragging_out.get() { 0.35 } else { 1.0 })
        .style_when(move || !is_front.get() && tab_style.get() != TabStyle::Curved, &parts::TAB.style())
        .style_when(move || !is_front.get() && tab_style.get() == TabStyle::Curved, &parts::TAB_CURVED.style())
        .style_when(move || is_front.get() && tab_style.get() == TabStyle::Pill, &parts::TAB_PILL_ACTIVE.style())
        .style_when(move || is_front.get() && tab_style.get() == TabStyle::Underline, &parts::TAB_UNDERLINE_ACTIVE.style())
        .style_when(move || is_front.get() && tab_style.get() == TabStyle::Attached, &parts::TAB_ACTIVE.style())
        .style_when(move || is_front.get() && tab_style.get() == TabStyle::Curved, &parts::TAB_CURVED_ACTIVE.style())
        .gap(tab_gap)
        .padding_left(pad_left)
        .padding_right(pad_right)
        .style_with(&slots.styles.tab, &tab_states)
        .on_hover(move |inside| {
            tab_hovered.set(inside);
            if inside {
                hovered_tab.set(Some(pid_hover.clone()));
            } else if hovered_tab.with_untracked(|cur| cur.as_deref() == Some(pid_hover.as_str())) {
                hovered_tab.set(None);
            }
        })
        .on_pointer_down(move |e: &PointerEvent| {
            if e.button == Some(MouseButton::Left) {
                d_down.set_active_panel(&pid_down);
            }
        })
        .on_double_click(|e: &ClickEvent| e.stop_propagation())
        .on_middle_click(move |e: &ClickEvent| {
            e.stop_propagation();
            if !d_mid.is_locked_untracked() && d_mid.inner.state.with_untracked(|s| s.panels.get(&pid_mid).is_some_and(|p| p.closable)) {
                d_mid.close_panel(&pid_mid);
            }
        })
        .on_drag(move |e: &DragEvent| press(&d_drag, e, DragSubject::Panel(pid_drag.clone())))
        .on_key_down(move |e: &KeyEvent| {
            if focus_handle.is_focused() && d_key.dispatch_tab_key(&gid_key, &pid_key, e) {
                e.stop_propagation();
            }
        })
        .context_menu(move || build_tab_menu(&d_menu, &pid_menu, hook_menu.as_ref()))
        .child_keyed(move || curved_chrome_key.get(), |key| {
            if let Some((pos, outer_bits, ear_bits)) = key {
                build_curved_chrome(pos, f32::from_bits(outer_bits), f32::from_bits(ear_bits), true)
            } else {
                rect().position(px(0.0), px(0.0)).size(0, 0)
            }
        })
        .child(curved_hover_bg)
        .child(ind_a)
        .child(ind_b)
        .child_when(move || closable.get() && close_at_start.get(), close_start)
        .child(tab_body)
        .child_when(move || closable.get() && !close_at_start.get(), close_end);

    let slot_stack_order = move || {
        if lifted.get() {
            10
        } else if tab_style.get() == TabStyle::Curved && is_front.get() {
            2
        } else if tab_style.get() == TabStyle::Curved && tab_hovered.get() {
            1
        } else {
            0
        }
    };

    if vertical {
        tab_inner = tab_inner.width(pct(100)).translation_y(move || shift.get());
        let mut item = column()
            .name(format!("dock:tab-slot:{panel_id}"))
            .width(pct(100))
            .shrink(0)
            .translation_y(move || follow.get())
            .stack_order(slot_stack_order);
        if !motion.is_zero() {
            let curve = Tween::new(motion).ease_out();
            tab_inner = tab_inner.transition(Property::TranslationY, curve);
            item = item.transition(Property::TranslationY, curve);
        }
        return item
            .child(tab_inner)
            .child(
                row()
                    .width(pct(100))
                    .height(move || px(if tab_style.get() == TabStyle::Attached { 1.0 } else { 0.0 }))
                    .padding_x(move || if tab_style.get() == TabStyle::Curved { 12.0 } else { 0.0 })
                    .align(Align::Center)
                    .justify(Justify::Center)
                    .shrink(0)
                    .child(
                        rect()
                            .name(format!("dock:tab-divider:{panel_id}"))
                            .style(&parts::TAB_DIVIDER.style())
                            .width(pct(100))
                            .height(move || px(if matches!(tab_style.get(), TabStyle::Attached | TabStyle::Curved) { 1.0 } else { 0.0 }))
                            .shrink(0)
                            .opacity(move || match tab_style.get() {
                                TabStyle::Attached => if show_tab_divider.get() { 0.7 } else { 0.0 },
                                TabStyle::Curved => if show_tab_divider.get() { 1.0 } else { 0.0 },
                                TabStyle::Pill | TabStyle::Underline => 0.0,
                            }),
                    ),
            );
    }

    tab_inner = tab_inner.translation_x(move || shift.get());
    let mut item = row()
        .name(format!("dock:tab-slot:{panel_id}"))
        .height(pct(100))
        .shrink(0)
        .align(Align::Center)
        .translation_x(move || follow.get())
        .stack_order(slot_stack_order);
    if !motion.is_zero() {
        let curve = Tween::new(motion).ease_out();
        tab_inner = tab_inner.transition(Property::TranslationX, curve);
        item = item.transition(Property::TranslationX, curve);
    }
    item.child(tab_inner)
        .child(
            row()
                .width(move || px(if tab_style.get() == TabStyle::Attached { 1.0 } else { 0.0 }))
                .height(pct(100))
                .align(Align::Center)
                .justify(Justify::Center)
                .shrink(0)
                .child(
                    rect()
                        .name(format!("dock:tab-divider:{panel_id}"))
                        .style(&parts::TAB_DIVIDER.style())
                        .shrink(0)
                        .width(move || px(if matches!(tab_style.get(), TabStyle::Attached | TabStyle::Curved) { 1.0 } else { 0.0 }))
                        .opacity(move || match tab_style.get() {
                            TabStyle::Attached => if show_tab_divider.get() { 0.7 } else { 0.0 },
                            TabStyle::Curved => if show_tab_divider.get() { 1.0 } else { 0.0 },
                            TabStyle::Pill | TabStyle::Underline => 0.0,
                        }),
                ),
        )
}
