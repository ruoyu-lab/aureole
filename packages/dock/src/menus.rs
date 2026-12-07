//! 标签右键菜单、组标题栏右键菜单以及「全部标签」溢出列表菜单。
//!
//! 复用 `aureole-kit` 的多级带图标菜单，同时暴露 [`DockMenuHook`] 给宿主，
//! 允许在默认菜单基础上追加、改写或返回 `None` 禁用右键菜单。

use std::rc::Rc;

use aureole_icons as icons;
use aureole_kit::{Menu, menu};

use crate::options::DockMenuContext;
use crate::controller::Dock;
use crate::model::{DockPlacement, DockSide, GroupLocation};
use crate::ops;

/// 宿主自定义菜单钩子：收到触发上下文和默认菜单，返回最终要显示的菜单（`None` 表示不弹出）。
pub type DockMenuHook = Rc<dyn Fn(&DockMenuContext, Menu) -> Option<Menu>>;

/// 构建单个标签的上下文菜单（已应用宿主 `menu_hook`）。
pub(crate) fn build_tab_menu(dock: &Dock, panel_id: &str, hook: Option<&DockMenuHook>) -> Menu {
    let layout = dock.layout_untracked();
    let opts = dock.inner.options.get_untracked();
    let texts = &opts.texts;
    let Some(panel) = layout.panels.get(panel_id) else {
        return menu();
    };
    let Some(group) = ops::group_of_panel(&layout, panel_id) else {
        return menu();
    };
    let Some(location) = ops::location_of(&layout, &group.id) else {
        return menu();
    };

    let group_id = group.id.clone();
    if opts.locked {
        let mut m = menu();
        if group.panels.len() > 1 {
            m = m.submenu(texts.more_tabs.clone(), build_overflow_menu(dock, &group_id));
        }
        return if let Some(custom) = hook {
            let ctx = DockMenuContext::Tab { panel_id: panel_id.to_owned(), group_id };
            custom(&ctx, m).unwrap_or_default()
        } else {
            m
        };
    }

    let index = group.panels.iter().position(|id| id == panel_id).unwrap_or(0);
    let closable_of = |ids: Vec<String>| -> Vec<String> {
        ids.into_iter().filter(|id| layout.panels.get(id).is_some_and(|p| p.closable)).collect()
    };
    let others = closable_of(group.panels.iter().filter(|id| id.as_str() != panel_id).cloned().collect());
    let right = closable_of(group.panels.iter().skip(index + 1).cloned().collect());
    let all = closable_of(group.panels.clone());

    let can_split = matches!(location, GroupLocation::Grid | GroupLocation::Popout) && group.panels.len() > 1 && panel.draggable;
    let can_popout = opts.allows_popouts && (location != GroupLocation::Popout || group.panels.len() > 1 || !ops::is_sole_popout_group(&layout, &group_id));
    let can_maximize = location == GroupLocation::Grid || (location == GroupLocation::Popout && !ops::is_sole_popout_group(&layout, &group_id));
    let floatable = panel.floatable;

    let d1 = dock.clone();
    let pid1 = panel_id.to_owned();
    let d2 = dock.clone();
    let others_c = others.clone();
    let d3 = dock.clone();
    let right_c = right.clone();
    let d4 = dock.clone();
    let all_c = all.clone();

    let mut m = menu()
        .item(texts.close.clone(), move || {
            d1.close_panel(&pid1);
        })
        .icon(icons::x)
        .disabled(!panel.closable)
        .item(texts.close_others.clone(), move || {
            d2.close_panels(&others_c);
        })
        .disabled(others.is_empty())
        .item(texts.close_right.clone(), move || {
            d3.close_panels(&right_c);
        })
        .disabled(right.is_empty())
        .item(texts.close_all.clone(), move || {
            d4.close_panels(&all_c);
        })
        .disabled(all.is_empty())
        .separator();

    let d5 = dock.clone();
    let pid5 = panel_id.to_owned();
    let gid5 = group_id.clone();
    let d6 = dock.clone();
    let pid6 = panel_id.to_owned();
    let gid6 = group_id.clone();

    m = m
        .item(texts.split_right.clone(), move || {
            d5.move_panel(&pid5, DockPlacement::side(&gid5, DockSide::Right));
        })
        .icon(icons::columns_2)
        .disabled(!can_split)
        .item(texts.split_down.clone(), move || {
            d6.move_panel(&pid6, DockPlacement::side(&gid6, DockSide::Bottom));
        })
        .icon(icons::rows_2)
        .disabled(!can_split)
        .separator();

    if location == GroupLocation::Grid {
        let d = dock.clone();
        let pid = panel_id.to_owned();
        m = m
            .item(texts.float.clone(), move || d.float_panel(&pid, None))
            .icon(icons::picture_in_picture_2)
            .disabled(!floatable);
    } else {
        let d = dock.clone();
        let gid = group_id.clone();
        m = m.item(texts.dock.clone(), move || d.dock_group(&gid, DockSide::Right)).icon(icons::panel_right);
    }

    if can_popout {
        let d = dock.clone();
        let pid = panel_id.to_owned();
        m = m
            .item(texts.popout.clone(), move || d.popout_panel(&pid, None))
            .icon(icons::external_link)
            .disabled(!floatable);
    }

    if can_maximize {
        let is_max = layout.maximized.as_deref() == Some(group_id.as_str());
        let d = dock.clone();
        let gid = group_id.clone();
        m = m
            .item(if is_max { texts.restore.clone() } else { texts.maximize.clone() }, move || d.toggle_maximize(&gid))
            .icon(if is_max { icons::minimize } else { icons::maximize });
    }

    if let Some(custom) = hook {
        let ctx = DockMenuContext::Tab { panel_id: panel_id.to_owned(), group_id };
        custom(&ctx, m).unwrap_or_default()
    } else {
        m
    }
}

/// 构建组标题栏空白处的上下文菜单（已应用宿主 `menu_hook`）。
pub(crate) fn build_group_menu(dock: &Dock, group_id: &str, hook: Option<&DockMenuHook>) -> Menu {
    let layout = dock.layout_untracked();
    let opts = dock.inner.options.get_untracked();
    let texts = &opts.texts;
    let Some(group) = ops::find_group(&layout, group_id) else {
        return menu();
    };
    let Some(location) = ops::location_of(&layout, group_id) else {
        return menu();
    };
    if opts.locked {
        let mut m = menu();
        if group.panels.len() > 1 {
            m = m.submenu(texts.more_tabs.clone(), build_overflow_menu(dock, group_id));
        }
        return if let Some(custom) = hook {
            let ctx = DockMenuContext::Group { group_id: group_id.to_owned() };
            custom(&ctx, m).unwrap_or_default()
        } else {
            m
        };
    }

    let floatable = dock.can_float_group(group_id);
    let mut m = menu();

    if location == GroupLocation::Grid {
        let d = dock.clone();
        let gid = group_id.to_owned();
        m = m
            .item(texts.float.clone(), move || d.float_group(&gid, None))
            .icon(icons::picture_in_picture_2)
            .disabled(!floatable);
    } else {
        let d = dock.clone();
        let gid = group_id.to_owned();
        m = m.item(texts.dock.clone(), move || d.dock_group(&gid, DockSide::Right)).icon(icons::panel_right);
    }

    let sole_popout = ops::is_sole_popout_group(&layout, group_id);
    if opts.allows_popouts && (location != GroupLocation::Popout || !sole_popout) {
        let d = dock.clone();
        let gid = group_id.to_owned();
        m = m
            .item(texts.popout.clone(), move || d.popout_group(&gid, None))
            .icon(icons::external_link)
            .disabled(!floatable);
    }

    if location == GroupLocation::Grid || (location == GroupLocation::Popout && !sole_popout) {
        let is_max = layout.maximized.as_deref() == Some(group_id);
        let d1 = dock.clone();
        let gid1 = group_id.to_owned();
        m = m
            .item(if is_max { texts.restore.clone() } else { texts.maximize.clone() }, move || d1.toggle_maximize(&gid1))
            .icon(if is_max { icons::minimize } else { icons::maximize });
        if location == GroupLocation::Grid {
            let d2 = dock.clone();
            let gid2 = group_id.to_owned();
            m = m.item(texts.hide.clone(), move || d2.set_group_hidden(&gid2, true)).icon(icons::eye_off);
        }
    }

    let closable: Vec<String> = group
        .panels
        .iter()
        .filter(|id| layout.panels.get(id.as_str()).is_some_and(|p| p.closable))
        .cloned()
        .collect();
    let d_close = dock.clone();
    let closable_c = closable.clone();
    m = m
        .separator()
        .danger(texts.close_group.clone(), move || {
            d_close.close_panels(&closable_c);
        })
        .icon(icons::trash)
        .disabled(closable.is_empty());

    if let Some(custom) = hook {
        let ctx = DockMenuContext::Group { group_id: group_id.to_owned() };
        custom(&ctx, m).unwrap_or_default()
    } else {
        m
    }
}

/// 构建某组「全部标签」下拉切换菜单（当前前景标签带对勾）。
pub(crate) fn build_overflow_menu(dock: &Dock, group_id: &str) -> Menu {
    let layout = dock.layout_untracked();
    let Some(group) = ops::find_group(&layout, group_id) else {
        return menu();
    };
    let mut m = menu();
    for panel_id in &group.panels {
        let title = layout.panels.get(panel_id).map_or_else(|| panel_id.clone(), |p| p.title.clone());
        let checked = group.active.as_deref() == Some(panel_id.as_str());
        let d = dock.clone();
        let pid = panel_id.clone();
        m = m
            .item(title, move || {
                d.set_active_panel(&pid);
                d.focus_tab(&pid);
            })
            .checked(checked);
    }
    m
}
