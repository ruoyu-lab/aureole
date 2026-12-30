//! 单个面板与面板组的操作句柄（[`PanelHandle`]、[`GroupHandle`]）。

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::model::{
    DockPlacement, DockRect, Side, DockSize, GroupLocation, PanelPatch, PanelState, ParamValue,
};
use crate::ops;

use super::Dock;
use super::events::DockListener;

/// 单个面板的操作与状态句柄（传入 `panel_view` / `tab_view` 回调，或通过 [`Dock::panel`] 取得）。
#[derive(Clone)]
pub struct PanelHandle {
    dock: Dock,
    id: String,
}

impl PanelHandle {
    pub(crate) fn new(dock: Dock, id: String) -> Self {
        Self { dock, id }
    }

    /// 面板唯一 ID。
    pub fn id(&self) -> &str {
        &self.id
    }

    /// 所属工作台控制器。
    pub fn dock(&self) -> Dock {
        self.dock.clone()
    }

    /// 读取当前面板完整状态（响应式）。
    pub fn state(&self) -> Option<PanelState> {
        self.dock.inner.state.with(|s| s.panels.get(&self.id).cloned())
    }

    /// 面板当前标题（响应式）。
    pub fn title(&self) -> String {
        self.dock.inner.state.with(|s| s.panels.get(&self.id).map_or_else(String::new, |p| p.title.clone()))
    }

    /// 面板渲染器类型名（响应式）。
    pub fn component(&self) -> String {
        self.dock.inner.state.with(|s| s.panels.get(&self.id).map_or_else(String::new, |p| p.component.clone()))
    }

    /// 读取面板当前自定义参数表（响应式）。
    pub fn params(&self) -> BTreeMap<String, ParamValue> {
        self.dock.inner.state.with(|s| s.panels.get(&self.id).map_or_else(BTreeMap::new, |p| p.params.clone()))
    }

    /// 所属面板组句柄（响应式）。
    pub fn group(&self) -> Option<GroupHandle> {
        self.dock.inner.state.with(|s| {
            ops::group_of_panel(s, &self.id).map(|g| GroupHandle { dock: self.dock.clone(), id: g.id.clone() })
        })
    }

    /// 面板当前是否可见（位于可见组的前景标签，响应式）。
    pub fn is_visible(&self) -> bool {
        self.dock.inner.state.with(|s| ops::panel_visible(s, &self.id))
    }

    /// 面板当前是否为工作台活动前景面板（响应式）。
    pub fn is_active(&self) -> bool {
        self.dock.inner.state.with(|s| ops::active_panel_of(s) == Some(self.id.as_str()))
    }

    /// 面板当前所在位置类型（响应式）。
    pub fn location(&self) -> Option<GroupLocation> {
        self.dock.inner.state.with(|s| {
            ops::locate_panel(s, &self.id).map(|entry| entry.location())
        })
    }

    /// 面板内容区当前尺寸（逻辑像素，响应式）。
    pub fn size(&self) -> DockSize {
        self.dock.panel_size(&self.id)
    }

    /// 面板内容的最小宽度约束（逻辑像素，响应式）。
    pub fn min_width(&self) -> Option<f32> {
        self.dock.inner.state.with(|s| s.panels.get(&self.id).and_then(|p| p.min_width))
    }

    /// 面板内容的最小高度约束（逻辑像素，响应式）。
    pub fn min_height(&self) -> Option<f32> {
        self.dock.inner.state.with(|s| s.panels.get(&self.id).and_then(|p| p.min_height))
    }

    /// 面板内容的最大宽度约束（逻辑像素，响应式）。
    pub fn max_width(&self) -> Option<f32> {
        self.dock.inner.state.with(|s| s.panels.get(&self.id).and_then(|p| p.max_width))
    }

    /// 面板内容的最大高度约束（逻辑像素，响应式）。
    pub fn max_height(&self) -> Option<f32> {
        self.dock.inner.state.with(|s| s.panels.get(&self.id).and_then(|p| p.max_height))
    }

    /// 更新标题。
    pub fn set_title(&self, title: impl Into<String>) {
        self.dock.update_panel(&self.id, PanelPatch::new().title(title));
    }

    /// 写入或覆盖单个自定义参数。
    pub fn set_param(&self, key: impl Into<String>, value: impl Into<ParamValue>) {
        self.dock.update_panel(&self.id, PanelPatch::new().param(key, value));
    }

    /// 局部更新面板属性。
    pub fn update(&self, patch: PanelPatch) {
        self.dock.update_panel(&self.id, patch);
    }

    /// 激活该面板：切到所在组前景、所在组成为活动组（不移动键盘焦点）。
    pub fn activate(&self) {
        self.dock.set_active_panel(&self.id);
    }

    /// 按用户关闭流程关闭该面板（会触发关闭守卫）。
    pub fn close(&self) -> bool {
        self.dock.close_panel(&self.id)
    }

    /// 强制关闭该面板（跳过关闭守卫）。
    pub fn force_close(&self) {
        self.dock.remove_panel(&self.id);
    }

    /// 将该面板浮出为独立浮动窗口。
    pub fn float(&self) {
        self.dock.float_panel(&self.id, None);
    }

    /// 将该面板浮出到指定矩形位置。
    pub fn float_at(&self, rect: DockRect) {
        self.dock.float_panel(&self.id, Some(rect));
    }

    /// 将该面板弹出为独立系统窗口。
    pub fn popout(&self) {
        self.dock.popout_panel(&self.id, None);
    }

    /// 将该面板弹出到指定屏幕矩形。
    pub fn popout_at(&self, rect: DockRect) {
        self.dock.popout_panel(&self.id, Some(rect));
    }

    /// 向右拆分该面板到新组。
    pub fn split_right(&self) {
        if let Some(group) = self.group() {
            self.dock.move_panel(&self.id, DockPlacement::side(group.id(), Side::Right));
        }
    }

    /// 向下拆分该面板到新组。
    pub fn split_down(&self) {
        if let Some(group) = self.group() {
            self.dock.move_panel(&self.id, DockPlacement::side(group.id(), Side::Bottom));
        }
    }

    /// 最大化或还原其所在的主网格组。
    pub fn toggle_maximize(&self) {
        if let Some(group) = self.group() {
            group.toggle_maximize();
        }
    }

    /// 登记该面板专属的关闭前守卫（返回 `false` 阻止关闭；在面板渲染作用域内调用会在面板关闭时自动清理）。
    pub fn on_before_close(&self, guard: impl Fn() -> bool + 'static) -> DockListener {
        let lid = self.dock.inner.next_id();
        self.dock.inner.hosts.borrow_mut().entry(self.id.clone()).or_default().guards.insert(lid, Rc::new(guard));
        let inner = self.dock.inner.clone();
        let pid = self.id.clone();
        DockListener::new(move || {
            if let Some(h) = inner.hosts.borrow_mut().get_mut(&pid) {
                h.guards.remove(&lid);
            }
        })
    }

    /// 监听该面板可见性变化。
    pub fn on_visibility_change(&self, f: impl Fn(bool) + 'static) -> DockListener {
        let lid = self.dock.inner.next_id();
        self.dock.inner.hosts.borrow_mut().entry(self.id.clone()).or_default().visibility.insert(lid, Rc::new(f));
        let inner = self.dock.inner.clone();
        let pid = self.id.clone();
        DockListener::new(move || {
            if let Some(h) = inner.hosts.borrow_mut().get_mut(&pid) {
                h.visibility.remove(&lid);
            }
        })
    }

    /// 监听该面板活动态变化。
    pub fn on_active_change(&self, f: impl Fn(bool) + 'static) -> DockListener {
        let lid = self.dock.inner.next_id();
        self.dock.inner.hosts.borrow_mut().entry(self.id.clone()).or_default().active.insert(lid, Rc::new(f));
        let inner = self.dock.inner.clone();
        let pid = self.id.clone();
        DockListener::new(move || {
            if let Some(h) = inner.hosts.borrow_mut().get_mut(&pid) {
                h.active.remove(&lid);
            }
        })
    }

    /// 监听该面板内容尺寸变化。
    pub fn on_resize(&self, f: impl Fn(DockSize) + 'static) -> DockListener {
        let lid = self.dock.inner.next_id();
        self.dock.inner.hosts.borrow_mut().entry(self.id.clone()).or_default().resize.insert(lid, Rc::new(f));
        let inner = self.dock.inner.clone();
        let pid = self.id.clone();
        DockListener::new(move || {
            if let Some(h) = inner.hosts.borrow_mut().get_mut(&pid) {
                h.resize.remove(&lid);
            }
        })
    }

    /// 监听该面板元数据或参数更新。
    pub fn on_update(&self, f: impl Fn(&PanelState) + 'static) -> DockListener {
        let lid = self.dock.inner.next_id();
        self.dock.inner.hosts.borrow_mut().entry(self.id.clone()).or_default().update.insert(lid, Rc::new(f));
        let inner = self.dock.inner.clone();
        let pid = self.id.clone();
        DockListener::new(move || {
            if let Some(h) = inner.hosts.borrow_mut().get_mut(&pid) {
                h.update.remove(&lid);
            }
        })
    }

    /// 监听该面板在网格 / 浮动 / 弹出窗口之间迁移。
    pub fn on_location_change(&self, f: impl Fn(GroupLocation) + 'static) -> DockListener {
        let lid = self.dock.inner.next_id();
        self.dock.inner.hosts.borrow_mut().entry(self.id.clone()).or_default().location.insert(lid, Rc::new(f));
        let inner = self.dock.inner.clone();
        let pid = self.id.clone();
        DockListener::new(move || {
            if let Some(h) = inner.hosts.borrow_mut().get_mut(&pid) {
                h.location.remove(&lid);
            }
        })
    }
}

/// 单个面板组的操作与状态句柄（传入 `group_actions` 回调，或通过 [`Dock::group`] 取得）。
#[derive(Clone)]
pub struct GroupHandle {
    dock: Dock,
    id: String,
}

impl GroupHandle {
    pub(crate) fn new(dock: Dock, id: String) -> Self {
        Self { dock, id }
    }

    /// 组唯一 ID。
    pub fn id(&self) -> &str {
        &self.id
    }

    /// 所属工作台控制器。
    pub fn dock(&self) -> Dock {
        self.dock.clone()
    }

    /// 组内面板 ID 列表（按标签顺序，响应式）。
    pub fn panels(&self) -> Vec<String> {
        self.dock.inner.state.with(|s| ops::find_group(s, &self.id).map_or_else(Vec::new, |g| g.panels.clone()))
    }

    /// 组内当前前景面板 ID（响应式）。
    pub fn active_panel(&self) -> Option<String> {
        self.dock.inner.state.with(|s| ops::find_group(s, &self.id).and_then(|g| g.active.clone()))
    }

    /// 组当前位置类型（响应式）。
    pub fn location(&self) -> Option<GroupLocation> {
        self.dock.inner.state.with(|s| ops::location_of(s, &self.id))
    }

    /// 组是否隐藏（响应式）。
    pub fn is_hidden(&self) -> bool {
        self.dock.inner.state.with(|s| ops::find_group(s, &self.id).is_some_and(|g| g.hidden))
    }

    /// 组当前是否处于最大化状态（响应式）。
    pub fn is_maximized(&self) -> bool {
        self.dock.inner.state.with(|s| s.maximized.as_deref() == Some(self.id.as_str()))
    }

    /// 隐藏或恢复显示该组。
    pub fn set_hidden(&self, hidden: bool) {
        self.dock.set_group_hidden(&self.id, hidden);
    }

    /// 切换最大化 / 还原。
    pub fn toggle_maximize(&self) {
        self.dock.toggle_maximize(&self.id);
    }

    /// 将整组转为浮动窗口。
    pub fn float(&self) {
        self.dock.float_group(&self.id, None);
    }

    /// 将整组停靠回主网格指定边缘。
    pub fn dock_to(&self, side: Side) {
        self.dock.dock_group(&self.id, side);
    }

    /// 将整组弹出为独立系统窗口。
    pub fn popout(&self) {
        self.dock.popout_group(&self.id, None);
    }

    /// 依次按关闭守卫流程关闭组内全部面板。
    pub fn close(&self) -> bool {
        let ids = self.dock.inner.state.with_untracked(|s| ops::find_group(s, &self.id).map_or_else(Vec::new, |g| g.panels.clone()));
        self.dock.close_panels(&ids)
    }
}
