//! 原生多窗口弹出管理：为 `LayoutState.popouts` 中的每个 [`PopoutWindow`](crate::PopoutWindow) 创建并同步独立的 [`aureole::Window`]。
//!
//! 每个独立窗口内部与主工作台一样是完整的自由分屏分割树：
//! - 支持在独立窗口内任意拆分、合并标签、拖动分隔线改大小、单组最大化及同窗扁平保活；
//! - 支持把主窗口或其他独立窗口的标签直接拖入该独立窗口的任意标签栏、组边缘或外缘；
//! - 用户点系统窗口关闭按钮时，自动将该独立窗口的完整分割树停靠回主工作台右侧，不丢弃面板与分屏结构；
//! - 主工作台卸载时，自动关闭所有尚未关闭的弹出窗口；无头测试环境安全跳过拉起系统窗。

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{
    Builtin, DragEvent, Effect, KeyEvent, PointerEvent, Rect, Window, WindowHandle, current_window, memo, on_cleanup, signal,
};
use aureole_kit::host;

use crate::controller::{Dock, PanelHandle, group_border_inset};
use crate::drag::on_root_drag;
use crate::interaction::{DragCarrier, Surface, mounted_panels};
use crate::model::{DockRect, DockSide};
use crate::ops;
use crate::parts;

use super::RenderSlots;
use super::frames::{build_grid_group_chrome, build_sash_handle};
use super::overlay::{build_drag_overlay, build_keyboard_tab_menu_overlay};

struct OpenPopout {
    handle: WindowHandle,
    programmatic_close: Rc<Cell<bool>>,
}

/// 在主工作台挂载作用域内启动弹出窗口同步器，随作用域释放自动关闭所有弹出窗口。
pub(super) fn mount_popout_manager(dock: Dock, slots: Rc<RenderSlots>) {
    let open: Rc<RefCell<BTreeMap<String, OpenPopout>>> = Rc::new(RefCell::new(BTreeMap::new()));
    // 仅在独立窗口列表增删时触发窗口同步，拖动分隔线、切标签或改尺寸时不重复跑副作用
    let popout_ids = {
        let d = dock.clone();
        memo(move || d.inner.state.with(|s| s.popouts.iter().map(|p| p.id.clone()).collect::<Vec<_>>()))
    };

    let open_sync = open.clone();
    let dock_sync = dock.clone();
    Effect::new(move || {
        let wanted_list = popout_ids.get();
        let wanted: BTreeSet<String> = wanted_list.iter().cloned().collect();
        let popouts = dock_sync.inner.state.with_untracked(|s| s.popouts.clone());

        // 1. 关闭不再属于 popouts 的独立窗口
        let stale: Vec<(String, OpenPopout)> = {
            let mut map = open_sync.borrow_mut();
            let gone: Vec<String> = map.keys().filter(|id| !wanted.contains(*id)).cloned().collect();
            gone.into_iter().filter_map(|id| map.remove(&id).map(|v| (id, v))).collect()
        };
        for (id, item) in stale {
            dock_sync.unregister_popout_window(&id);
            item.programmatic_close.set(true);
            item.handle.close();
        }

        // 无头测试环境不拉起系统窗口
        if current_window().is_none() {
            return;
        }

        // 2. 为新弹出的独立窗口创建系统窗口
        for entry in popouts {
            let wid = entry.id.clone();
            if open_sync.borrow().contains_key(&wid) {
                continue;
            }
            let rect = entry.rect;
            let dock_win = dock_sync.clone();
            let slots_win = slots.clone();
            let wid_title = wid.clone();
            let dock_title = dock_sync.clone();
            let programmatic = Rc::new(Cell::new(false));
            let programmatic_close = programmatic.clone();
            let dock_close = dock_sync.clone();
            let wid_close = wid.clone();
            let open_close = open_sync.clone();

            let title = move || {
                let fallback = dock_title.inner.options.with(|o| o.texts.popout_window_title.clone());
                dock_title.inner.state.with(|s| {
                    let Some(win) = s.popouts.iter().find(|w| w.id == wid_title) else {
                        return fallback;
                    };
                    let groups = ops::grid_groups(Some(&win.root));
                    let focus = s
                        .active_group
                        .as_deref()
                        .and_then(|aid| groups.iter().copied().find(|g| g.id == aid))
                        .or_else(|| groups.first().copied());
                    focus
                        .and_then(|g| g.active.as_deref())
                        .and_then(|pid| s.panels.get(pid))
                        .map(|p| p.title.clone())
                        .unwrap_or(fallback)
                })
            };

            let wid_view = wid.clone();
            // 拖动中撕出来的窗口不抢焦点：抢了，手势所在窗口的拖动就被系统取消了（松手后再把它带到前面）
            let dragging = dock_sync.inner.drag.with_untracked(Option::is_some);
            let handle = Window::new(move || host(build_popout_window_view(dock_win, slots_win, wid_view)))
                .title(title)
                .position(rect.x, rect.y)
                .size(rect.width.max(320.0), rect.height.max(240.0))
                .min_size(320, 240)
                .active(!dragging)
                .on_close_request(move |_| {
                    open_close.borrow_mut().remove(&wid_close);
                    dock_close.unregister_popout_window(&wid_close);
                    if !programmatic_close.get() {
                        let still_exists = dock_close.inner.state.with_untracked(|s| s.popouts.iter().any(|w| w.id == wid_close));
                        if still_exists {
                            dock_close.dock_window(&wid_close, DockSide::Right);
                        }
                    }
                })
                .open();

            dock_sync.register_popout_window(&wid, handle);
            // 撕出临时窗时若指针已停在另一个窗口的落点上，steer::window 在本次批处理提交前调 cloak 时句柄尚未登记；
            // 建好句柄后立刻补藏并把目标窗口重新提到它前面，避免临时窗盖在目标窗口上
            let hidden_on = dock_sync.inner.drag.with_untracked(|d| {
                d.as_ref().and_then(|s| match &s.carrier {
                    DragCarrier::Popout { window, hidden: true, .. } if window == &wid => Some(s.target.surface()),
                    _ => None,
                })
            });
            if let Some(target_surface) = hidden_on {
                handle.set_cloaked(true);
                if let Some(on) = target_surface {
                    dock_sync.raise_surface(&on);
                }
            }
            open_sync.borrow_mut().insert(wid, OpenPopout { handle, programmatic_close: programmatic });
        }
    });

    // 主工作台卸载时关闭所有衍生弹出窗口
    let dock_cleanup = dock;
    on_cleanup(move || {
        let items: Vec<(String, OpenPopout)> = std::mem::take(&mut *open.borrow_mut()).into_iter().collect();
        for (id, item) in items {
            dock_cleanup.unregister_popout_window(&id);
            item.programmatic_close.set(true);
            item.handle.close();
        }
    });
}

// ── 独立窗口内的完整自由分屏工作台视图 ──────────────────────────────────────

pub(crate) fn build_popout_window_view(dock: Dock, slots: Rc<RenderSlots>, window_id: String) -> Element {
    let surface = Surface::Popout(window_id.clone());

    let popout_bounds = signal(Rect::default());
    {
        let d = dock.clone();
        let wid = window_id.clone();
        Effect::new(move || {
            let rect = popout_bounds.get();
            if rect.width > 0.0 && rect.height > 0.0 {
                d.set_popout_bounds(&wid, DockRect::from(rect));
            }
        });
    }

    let group_ids = {
        let d = dock.clone();
        let surf = surface.clone();
        memo(move || d.solution_of(&surf).groups.into_iter().map(|g| g.id).collect::<Vec<_>>())
    };
    let sash_keys = {
        let d = dock.clone();
        let surf = surface.clone();
        memo(move || d.solution_of(&surf).sashes.into_iter().map(|s| s.key).collect::<Vec<_>>())
    };
    let mounted_panel_ids = {
        let d = dock.clone();
        let surf = surface.clone();
        memo(move || mounted_panels(&d.inner.state.get(), &surf, d.inner.options.get().render_mode))
    };

    let d_grid = dock.clone();
    let slots_grid = slots.clone();
    let surf_grid = surface.clone();
    let d_panels = dock.clone();
    let slots_panels = slots.clone();
    let wid_panels = window_id.clone();
    let d_sash = dock.clone();
    let sash_style = slots.styles.sash.clone();
    let root_style = slots.styles.root.clone();
    let surf_sash = surface.clone();
    let d_root_drag = dock.clone();
    let surf_drag = surface.clone();
    let d_stale = dock.clone();
    let surf_stale = surface.clone();
    let d_esc = dock.clone();
    let d_active = dock.clone();
    let d_menu = dock.clone();
    let surf_menu = surface.clone();

    let drag_overlay = build_drag_overlay(dock.clone(), slots.clone(), surface.clone());
    let tab_menu_overlay = build_keyboard_tab_menu_overlay(dock, slots, surface);

    rect()
        .name(format!("dock:popout:{window_id}"))
        .style(&parts::ROOT.style())
        .style(&root_style)
        .grow(1)
        .full_size(true)
        .min_width(0)
        .min_height(0)
        .report_bounds(popout_bounds)
        .on_drag(move |e: &DragEvent| on_root_drag(&d_root_drag, &surf_drag, e))
        .on_pointer_down_capture(move |_: &PointerEvent| d_stale.settle_stale_drag(Some(&surf_stale)))
        .on_key_down_capture(move |e: &KeyEvent| {
            if e.is("Escape") && d_esc.cancel_drag() {
                e.stop_propagation();
                e.prevent_builtin(Builtin::DISMISS);
            }
        })
        // 层 10/20：独立窗口内所有网格组外框与标签栏
        .each(
            move || group_ids.get(),
            |id| id.clone(),
            move |gid| build_grid_group_chrome(d_grid.clone(), slots_grid.clone(), gid, surf_grid.clone()),
        )
        // 层 12/22：独立窗口内的扁平保活面板层（窗内拆分、换组、最大化零重建）
        .each(
            move || mounted_panel_ids.get(),
            |id| id.clone(),
            move |pid| build_popout_panel_slot(d_panels.clone(), slots_panels.clone(), wid_panels.clone(), pid),
        )
        // 层 30：独立窗口内所有可拖动分隔线
        .each(
            move || sash_keys.get(),
            |key| key.clone(),
            move |key| build_sash_handle(d_sash.clone(), key, surf_sash.clone(), sash_style.clone()),
        )
        .overlay(move || d_active.inner.drag.with(Option::is_some), drag_overlay)
        .overlay(
            move || d_menu.inner.tab_menu_open.with(|v| v.as_ref().is_some_and(|(s, _, _)| *s == surf_menu)),
            tab_menu_overlay,
        )
}

fn build_popout_panel_slot(dock: Dock, slots: Rc<RenderSlots>, window_id: String, panel_id: String) -> Element {
    let handle = PanelHandle::new(dock.clone(), panel_id.clone());
    let content = (slots.render_panel)(handle);
    let surface = Surface::Popout(window_id);

    let slot_geometry = {
        let d = dock.clone();
        let pid = panel_id.clone();
        let surf = surface;
        memo(move || {
            let layout = d.inner.state.get();
            let sol = d.solution_of(&surf);
            let group = ops::group_of_panel(&layout, &pid)?;
            if group.active.as_deref() != Some(pid.as_str()) || !ops::is_group_visible(&layout, &group.id) {
                return None;
            }
            let rect = sol.group(&group.id)?.content;
            let opts = d.inner.options.get();
            let metrics = parts::reactive_metrics();
            let z = if layout.maximized.as_deref() == Some(group.id.as_str()) { 22 } else { 12 };
            let radius = (opts.resolved_group_radius(&metrics) - group_border_inset(&opts)).max(0.0);
            Some((rect, z, radius))
        })
    };

    let panel_title = {
        let d = dock.clone();
        let pid = panel_id.clone();
        move || d.inner.state.with(|s| s.panels.get(&pid).map_or_else(String::new, |p| p.title.clone()))
    };
    let d_key = dock.clone();
    let d_click = dock;
    let pid_click = panel_id.clone();

    // 与主工作台一致：隐藏保活槽位不用 disabled(true)，靠无过渡 opacity(0.0) 跳过 Tab 链，
    // accessibility_hidden(true) 移出读屏树，按键捕获守卫拦住残余焦点输入。
    column()
        .name(format!("dock:popout-panel:{panel_id}"))
        .style(&parts::CONTENT.style())
        .accessibility_role(Role::TabPanel)
        .accessibility_name(panel_title)
        .accessibility_hidden(move || slot_geometry.get().is_none())
        .radius(move || slot_geometry.get().map_or(0.0, |(_, _, r)| r))
        .style(&slots.styles.content)
        .position(
            move || px(slot_geometry.get().map_or(-99_999.0, |(r, _, _)| r.x)),
            move || px(slot_geometry.get().map_or(-99_999.0, |(r, _, _)| r.y)),
        )
        .size(
            move || px(slot_geometry.get().map_or(0.0, |(r, _, _)| r.width)),
            move || px(slot_geometry.get().map_or(0.0, |(r, _, _)| r.height)),
        )
        .opacity(move || if slot_geometry.get().is_some() { 1.0 } else { 0.0 })
        .stack_order(move || slot_geometry.get().map_or(-100, |(_, z, _)| z))
        .on_key_down_capture(move |e: &KeyEvent| {
            if slot_geometry.with_untracked(Option::is_none) && !e.is("Tab") && !e.is("Shift+Tab") {
                e.stop_propagation();
                e.prevent_builtin(Builtin::EDIT);
                e.prevent_builtin(Builtin::ACTIVATE);
                e.prevent_builtin(Builtin::CONTEXT_MENU);
                e.prevent_builtin(Builtin::SCROLL);
                if let Some(active) = d_key.active_panel() {
                    d_key.focus_tab(&active);
                }
            }
        })
        .on_pointer_down_capture(move |_: &PointerEvent| {
            let gid = d_click.inner.state.with_untracked(|s| ops::group_of_panel(s, &pid_click).map(|g| g.id.clone()));
            if let Some(gid) = gid {
                d_click.set_active_group(&gid);
            }
        })
        .child(content.grow(1).min_width(0).min_height(0))
}
