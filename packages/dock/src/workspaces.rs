//! 命名多工作区管理：保存、切换、重命名、另存为与重置多个布局快照。

use crate::model::{LayoutState, new_id};

/// 单个命名工作区。`extra` 可附加宿主自己的随工作区切换的状态（如当前打开项目、主题或筛选条件）。
#[derive(Clone, Debug, PartialEq)]
pub struct Workspace<Extra = ()> {
    /// 工作区唯一标识。
    pub id: String,
    /// 工作区显示名称。
    pub name: String,
    /// 已保存的布局快照；为 `None` 时表示尚未自定义，宿主应填充默认布局。
    pub layout: Option<LayoutState>,
    /// 宿主附加状态。
    pub extra: Extra,
}

/// 一组命名工作区及当前选中的工作区 ID（始终保证至少保留一个工作区）。
#[derive(Clone, Debug, PartialEq)]
pub struct Workspaces<Extra = ()> {
    /// 全部工作区列表。
    pub items: Vec<Workspace<Extra>>,
    /// 当前活动工作区 ID。
    pub current: String,
}

impl<Extra: Default + Clone> Workspaces<Extra> {
    /// 创建一个只含默认工作区的集合。
    pub fn new(name: impl Into<String>, layout: Option<LayoutState>) -> Self {
        Self::with_extra(name, layout, Extra::default())
    }
}

impl<Extra: Clone> Workspaces<Extra> {
    /// 创建一个带自定义初始附加状态的默认工作区集合。
    pub fn with_extra(name: impl Into<String>, layout: Option<LayoutState>, extra: Extra) -> Self {
        let id = "w-default".to_owned();
        Self { items: vec![Workspace { id: id.clone(), name: name.into(), layout, extra }], current: id }
    }

    /// 当前活动工作区引用。
    pub fn current(&self) -> &Workspace<Extra> {
        self.items.iter().find(|w| w.id == self.current).unwrap_or(&self.items[0])
    }

    /// 按 ID 查找工作区。
    pub fn find(&self, id: &str) -> Option<&Workspace<Extra>> {
        self.items.iter().find(|w| w.id == id)
    }

    /// 把最新布局写回当前工作区（通常在工作台 `on_change` 回调中调用）。
    pub fn keep_layout(&self, layout: LayoutState) -> Self {
        self.map_current(|mut w| {
            w.layout = Some(layout.clone());
            w
        })
    }

    /// 更新当前工作区的附加状态。
    pub fn keep_extra(&self, extra: Extra) -> Self {
        self.map_current(|mut w| {
            w.extra = extra.clone();
            w
        })
    }

    /// 以当前工作区的布局与附加状态为蓝本另存为一个新工作区，并立即切换过去。
    pub fn save_as(&self, name: impl Into<String>) -> Self {
        let trimmed = name.into();
        let trimmed = trimmed.trim();
        let label = if trimmed.is_empty() { "工作区" } else { trimmed };
        let cur = self.current();
        let mut id = new_id("w");
        while self.items.iter().any(|w| w.id == id) {
            id = new_id("w");
        }
        let mut items = self.items.clone();
        items.push(Workspace { id: id.clone(), name: label.to_owned(), layout: cur.layout.clone(), extra: cur.extra.clone() });
        Self { items, current: id }
    }

    /// 重命名当前工作区（空白名称时保持原名）。
    pub fn rename(&self, name: impl Into<String>) -> Self {
        let raw = name.into();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return self.clone();
        }
        self.map_current(|mut w| {
            w.name = trimmed.to_owned();
            w
        })
    }

    /// 删除当前工作区并切到相邻工作区；仅剩最后一个工作区时不做改动。
    pub fn remove_current(&self) -> Self {
        if self.items.len() <= 1 {
            return self.clone();
        }
        let Some(index) = self.items.iter().position(|w| w.id == self.current) else {
            return self.clone();
        };
        let next_id = self
            .items
            .get(index + 1)
            .or_else(|| index.checked_sub(1).and_then(|i| self.items.get(i)))
            .map(|w| w.id.clone());
        let Some(next_id) = next_id else {
            return self.clone();
        };
        let items = self.items.iter().filter(|w| w.id != self.current).cloned().collect();
        Self { items, current: next_id }
    }

    /// 切换到指定 ID 的工作区；ID 不存在时保持原样。
    pub fn switch(&self, id: &str) -> Self {
        if self.items.iter().any(|w| w.id == id) {
            Self { items: self.items.clone(), current: id.to_owned() }
        } else {
            self.clone()
        }
    }

    /// 重置当前工作区的布局为 `None`（交由宿主重新应用默认布局）。
    pub fn reset_current(&self) -> Self {
        self.map_current(|mut w| {
            w.layout = None;
            w
        })
    }

    fn map_current(&self, mut f: impl FnMut(Workspace<Extra>) -> Workspace<Extra>) -> Self {
        let items = self.items.iter().cloned().map(|w| if w.id == self.current { f(w) } else { w }).collect();
        Self { items, current: self.current.clone() }
    }
}
