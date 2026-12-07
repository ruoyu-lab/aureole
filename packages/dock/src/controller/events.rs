//! 事件：登记（`on_*`，返回可取消的 [`DockListener`]）与布局变化后的分发（面板新增、移除、移动、激活、最大化、可见性、尺寸、位置）。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use aureole::{Cancel, on_cleanup};

use crate::options::PanelMove;
use crate::model::{
    DockSize, GroupLocation, LayoutState, PanelState,
};
use crate::ops;

use super::{Dock, panel_content_rect};

pub(super) type ChangeListener = Rc<dyn Fn(&LayoutState)>;
pub(super) type PanelListener = Rc<dyn Fn(&PanelState)>;
pub(super) type ActivateListener = Rc<dyn Fn(Option<&str>)>;
pub(super) type MoveListener = Rc<dyn Fn(&PanelMove)>;
pub(super) type MaximizeListener = Rc<dyn Fn(Option<&str>)>;
pub(super) type BoolListener = Rc<dyn Fn(bool)>;
pub(super) type SizeListener = Rc<dyn Fn(DockSize)>;
pub(super) type LocationListener = Rc<dyn Fn(GroupLocation)>;
pub(super) type CloseGuardFn = Rc<dyn Fn() -> bool>;

pub(super) type SharedCancel = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;

/// 事件订阅或关闭守卫的取消句柄；实现 [`aureole::Cancel`]。
///
/// 在响应式作用域（例如面板视图构建闭包）内登记时，作用域释放会自动取消；
/// 也可随时显式调用 `.cancel()` 或用 `.guard()` 转为离开作用域即取消的 RAII 守卫。
pub struct DockListener {
    cancel: Option<Box<dyn FnOnce()>>,
}

impl DockListener {
    pub(super) fn new(cancel: impl FnOnce() + 'static) -> Self {
        let shared: SharedCancel = Rc::new(RefCell::new(Some(Box::new(cancel))));
        let auto = shared.clone();
        on_cleanup(move || {
            if let Some(f) = auto.borrow_mut().take() {
                f();
            }
        });
        Self {
            cancel: Some(Box::new(move || {
                if let Some(f) = shared.borrow_mut().take() {
                    f();
                }
            })),
        }
    }
}

impl Cancel for DockListener {
    fn cancel(mut self) {
        if let Some(f) = self.cancel.take() {
            f();
        }
    }
}

#[derive(Default)]
pub(super) struct DockListeners {
    pub(super) change: BTreeMap<u64, ChangeListener>,
    pub(super) add: BTreeMap<u64, PanelListener>,
    pub(super) remove: BTreeMap<u64, PanelListener>,
    pub(super) activate: BTreeMap<u64, ActivateListener>,
    pub(super) move_: BTreeMap<u64, MoveListener>,
    pub(super) maximize: BTreeMap<u64, MaximizeListener>,
}

#[derive(Default)]
pub(super) struct PanelHost {
    pub(super) guards: BTreeMap<u64, CloseGuardFn>,
    pub(super) visibility: BTreeMap<u64, BoolListener>,
    pub(super) active: BTreeMap<u64, BoolListener>,
    pub(super) resize: BTreeMap<u64, SizeListener>,
    pub(super) update: BTreeMap<u64, PanelListener>,
    pub(super) location: BTreeMap<u64, LocationListener>,
    pub(super) last_visible: bool,
    pub(super) last_active: bool,
    pub(super) last_location: Option<GroupLocation>,
    pub(super) last_size: DockSize,
}

impl Dock {
    // ── 事件订阅 ─────────────────────────────────────────────────────────────

    /// 监听任意布局变化（适合写入持久化或同步 [`Workspaces`](crate::Workspaces)）。
    pub fn on_change(&self, f: impl Fn(&LayoutState) + 'static) -> DockListener {
        let id = self.inner.next_id();
        self.inner.listeners.borrow_mut().change.insert(id, Rc::new(f));
        let inner = self.inner.clone();
        DockListener::new(move || {
            inner.listeners.borrow_mut().change.remove(&id);
        })
    }

    /// 监听面板新增。
    pub fn on_add(&self, f: impl Fn(&PanelState) + 'static) -> DockListener {
        let id = self.inner.next_id();
        self.inner.listeners.borrow_mut().add.insert(id, Rc::new(f));
        let inner = self.inner.clone();
        DockListener::new(move || {
            inner.listeners.borrow_mut().add.remove(&id);
        })
    }

    /// 监听面板移除。
    pub fn on_remove(&self, f: impl Fn(&PanelState) + 'static) -> DockListener {
        let id = self.inner.next_id();
        self.inner.listeners.borrow_mut().remove.insert(id, Rc::new(f));
        let inner = self.inner.clone();
        DockListener::new(move || {
            inner.listeners.borrow_mut().remove.remove(&id);
        })
    }

    /// 监听活动前景面板切换。
    pub fn on_activate(&self, f: impl Fn(Option<&str>) + 'static) -> DockListener {
        let id = self.inner.next_id();
        self.inner.listeners.borrow_mut().activate.insert(id, Rc::new(f));
        let inner = self.inner.clone();
        DockListener::new(move || {
            inner.listeners.borrow_mut().activate.remove(&id);
        })
    }

    /// 监听面板跨组或跨位置类型移动。
    pub fn on_move(&self, f: impl Fn(&PanelMove) + 'static) -> DockListener {
        let id = self.inner.next_id();
        self.inner.listeners.borrow_mut().move_.insert(id, Rc::new(f));
        let inner = self.inner.clone();
        DockListener::new(move || {
            inner.listeners.borrow_mut().move_.remove(&id);
        })
    }

    /// 监听主网格组最大化或还原。
    pub fn on_maximize(&self, f: impl Fn(Option<&str>) + 'static) -> DockListener {
        let id = self.inner.next_id();
        self.inner.listeners.borrow_mut().maximize.insert(id, Rc::new(f));
        let inner = self.inner.clone();
        DockListener::new(move || {
            inner.listeners.borrow_mut().maximize.remove(&id);
        })
    }

    pub(super) fn sync_hosts_initial(&self) {
        let layout = self.inner.state.get_untracked();
        let visible = ops::visible_panels(&layout);
        let active = ops::active_panel_of(&layout);
        let mut hosts = self.inner.hosts.borrow_mut();
        for id in layout.panels.keys() {
            let loc = ops::group_of_panel(&layout, id).and_then(|g| ops::location_of(&layout, &g.id));
            hosts.insert(
                id.clone(),
                PanelHost {
                    last_visible: visible.contains(id),
                    last_active: active == Some(id.as_str()),
                    last_location: loc,
                    ..Default::default()
                },
            );
        }
    }

    pub(super) fn sync_panel_host_states(&self, layout: &LayoutState) {
        let visible = ops::visible_panels(layout);
        let active = ops::active_panel_of(layout);
        let mut hosts = self.inner.hosts.borrow_mut();
        hosts.retain(|id, _| layout.panels.contains_key(id));
        for id in layout.panels.keys() {
            let loc = ops::group_of_panel(layout, id).and_then(|g| ops::location_of(layout, &g.id));
            let host = hosts.entry(id.clone()).or_default();
            host.last_visible = visible.contains(id);
            host.last_active = active == Some(id.as_str());
            host.last_location = loc;
        }
    }

    pub(super) fn emit_panel_sizes(&self, layout: &LayoutState) {
        let sol = self.inner.solution.get_untracked();
        let pop_sols = self.inner.popout_solutions.get_untracked();
        let opts = self.inner.options.get_untracked();
        let mut pending: Vec<(Vec<SizeListener>, DockSize)> = Vec::new();
        {
            let mut hosts = self.inner.hosts.borrow_mut();
            for (id, host) in hosts.iter_mut() {
                if !layout.panels.contains_key(id) {
                    continue;
                }
                let size = panel_content_rect(layout, &sol, &pop_sols, &opts, id).map_or(DockSize::ZERO, |r| r.size());
                if (size.width - host.last_size.width).abs() > 0.25 || (size.height - host.last_size.height).abs() > 0.25 {
                    host.last_size = size;
                    if !host.resize.is_empty() {
                        pending.push((host.resize.values().cloned().collect(), size));
                    }
                }
            }
        }
        for (listeners, size) in pending {
            for f in listeners {
                f(size);
            }
        }
    }

    pub(super) fn announce(&self, previous: &LayoutState, next: &LayoutState, silent: bool) {
        // 快照监听器集合，避免回调内部重入导致 RefCell 借用冲突
        let (on_remove, on_add, on_move, on_activate, on_maximize, on_change) = {
            let l = self.inner.listeners.borrow();
            (
                l.remove.values().cloned().collect::<Vec<_>>(),
                l.add.values().cloned().collect::<Vec<_>>(),
                l.move_.values().cloned().collect::<Vec<_>>(),
                l.activate.values().cloned().collect::<Vec<_>>(),
                l.maximize.values().cloned().collect::<Vec<_>>(),
                l.change.values().cloned().collect::<Vec<_>>(),
            )
        };

        // 1. 移除的面板
        for (id, panel) in &previous.panels {
            if !next.panels.contains_key(id) {
                self.inner.hosts.borrow_mut().remove(id);
                for f in &on_remove {
                    f(panel);
                }
            }
        }

        // 2. 新增、更新、跨组移动的面板
        for (id, panel) in &next.panels {
            match previous.panels.get(id) {
                None => {
                    self.inner.hosts.borrow_mut().entry(id.clone()).or_default();
                    for f in &on_add {
                        f(panel);
                    }
                }
                Some(old) => {
                    if old != panel {
                        let cbs: Vec<PanelListener> = self
                            .inner
                            .hosts
                            .borrow()
                            .get(id)
                            .map(|h| h.update.values().cloned().collect())
                            .unwrap_or_default();
                        for f in cbs {
                            f(panel);
                        }
                    }
                    if let (Some(from_g), Some(to_g)) = (ops::group_of_panel(previous, id), ops::group_of_panel(next, id))
                        && let (Some(from_loc), Some(to_loc)) = (ops::location_of(previous, &from_g.id), ops::location_of(next, &to_g.id))
                        && (from_g.id != to_g.id || from_loc != to_loc)
                    {
                        let ev = PanelMove {
                            panel: id.clone(),
                            from_group: from_g.id.clone(),
                            from_location: from_loc,
                            to_group: to_g.id.clone(),
                            to_location: to_loc,
                        };
                        for f in &on_move {
                            f(&ev);
                        }
                    }
                }
            }
        }

        // 3. 面板级 visibility / active / location 通知
        let visible = ops::visible_panels(next);
        let active_panel = ops::active_panel_of(next);
        let mut vis_events = Vec::new();
        let mut act_events = Vec::new();
        let mut loc_events = Vec::new();
        {
            let mut hosts = self.inner.hosts.borrow_mut();
            for id in next.panels.keys() {
                let host = hosts.entry(id.clone()).or_default();
                let is_vis = visible.contains(id);
                if host.last_visible != is_vis {
                    host.last_visible = is_vis;
                    if !host.visibility.is_empty() {
                        vis_events.push((host.visibility.values().cloned().collect::<Vec<_>>(), is_vis));
                    }
                }
                let is_act = active_panel == Some(id.as_str());
                if host.last_active != is_act {
                    host.last_active = is_act;
                    if !host.active.is_empty() {
                        act_events.push((host.active.values().cloned().collect::<Vec<_>>(), is_act));
                    }
                }
                let loc = ops::group_of_panel(next, id).and_then(|g| ops::location_of(next, &g.id));
                if let Some(new_loc) = loc
                    && host.last_location != Some(new_loc)
                {
                    let first = host.last_location.is_none();
                    host.last_location = Some(new_loc);
                    if !first && !host.location.is_empty() {
                        loc_events.push((host.location.values().cloned().collect::<Vec<_>>(), new_loc));
                    }
                }
            }
        }
        for (cbs, v) in vis_events {
            for f in cbs {
                f(v);
            }
        }
        for (cbs, a) in act_events {
            for f in cbs {
                f(a);
            }
        }
        for (cbs, loc) in loc_events {
            for f in cbs {
                f(loc);
            }
        }

        // 4. 工作台级 activate / maximize / change
        if ops::active_panel_of(previous) != active_panel {
            for f in &on_activate {
                f(active_panel);
            }
        }
        if previous.maximized != next.maximized {
            for f in &on_maximize {
                f(next.maximized.as_deref());
            }
        }
        if !silent {
            for f in &on_change {
                f(next);
            }
        }
    }
}
