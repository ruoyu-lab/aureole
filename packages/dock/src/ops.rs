//! 纯函数式停靠布局变更与查询引擎。
//!
//! 所有变更函数都接收 `&LayoutState` 并返回经过规范化（[`normalize`]）与一致性收尾后的新 [`LayoutState`]，
//! 不依赖界面环境，可在应用启动前预排默认布局，也可独立编写单元测试。

use std::collections::{BTreeMap, BTreeSet};

use crate::model::{PopoutWindow, 
    DockPlacement, DockRect, Side, FloatingGroup, GroupLocation, GroupNode, LayoutNode, LayoutState, PanelPatch,
    PanelRelation, PanelState, Direction, SplitNode, new_id, reserve_id,
};

fn direction_of(side: Side) -> Direction {
    match side {
        Side::Left | Side::Right => Direction::Row,
        Side::Top | Side::Bottom => Direction::Column,
    }
}

fn is_before(side: Side) -> bool {
    matches!(side, Side::Left | Side::Top)
}

fn clamp_share(share: Option<f32>) -> f32 {
    share.unwrap_or(0.5).clamp(0.1, 0.9)
}

fn new_group(panels: Vec<String>, active: Option<String>) -> GroupNode {
    let active = active.filter(|id| panels.contains(id)).or_else(|| panels.first().cloned());
    GroupNode { id: new_id("g"), panels, active, hidden: false }
}

/// 规范化一棵分割树：
/// - 剔除空组，确保每个组的 `active` 指向组内存在的面板；
/// - 剔除 0 或 1 个子节点的分割节点；
/// - 拍平同向直接嵌套的分割节点；
/// - 被移除子节点释放的空间交给紧邻前一个保留子节点（若前缀被移除则交给首个保留子节点），最终占比归一化到总和 `1.0`。
pub fn normalize(node: Option<LayoutNode>) -> Option<LayoutNode> {
    let node = node?;
    match node {
        LayoutNode::Group(mut group) => {
            if group.panels.is_empty() {
                return None;
            }
            if !group.active.as_ref().is_some_and(|a| group.panels.contains(a)) {
                group.active = group.panels.first().cloned();
            }
            Some(LayoutNode::Group(group))
        }
        LayoutNode::Split(split) => {
            let count = split.children.len();
            if count == 0 {
                return None;
            }
            let mut children = Vec::with_capacity(count);
            let mut sizes = Vec::with_capacity(count);
            let mut carried = 0.0f32;

            for (index, child) in split.children.into_iter().enumerate() {
                let raw_size = split.sizes.get(index).copied().unwrap_or(1.0 / count as f32);
                let size = if raw_size.is_finite() && raw_size > 0.0 { raw_size } else { 1.0 / count as f32 };
                let Some(kept) = normalize(Some(child)) else {
                    if let Some(last) = sizes.last_mut() {
                        *last += size;
                    } else {
                        carried += size;
                    }
                    continue;
                };

                let first = sizes.len();
                match kept {
                    LayoutNode::Split(inner) if inner.direction == split.direction => {
                        let inner_len = inner.children.len().max(1) as f32;
                        for (at, sub) in inner.children.into_iter().enumerate() {
                            let inner_share = inner.sizes.get(at).copied().unwrap_or(1.0 / inner_len);
                            children.push(sub);
                            sizes.push(size * inner_share);
                        }
                    }
                    other => {
                        children.push(other);
                        sizes.push(size);
                    }
                }

                if carried > 0.0 {
                    if let Some(slot) = sizes.get_mut(first) {
                        *slot += carried;
                    }
                    carried = 0.0;
                }
            }

            if children.is_empty() {
                return None;
            }
            if children.len() == 1 {
                return children.into_iter().next();
            }

            let total: f32 = sizes.iter().copied().sum();
            let norm = if total > 0.0 { total } else { 1.0 };
            let sizes = sizes.into_iter().map(|s| s / norm).collect();
            Some(LayoutNode::Split(SplitNode { id: split.id, direction: split.direction, children, sizes }))
        }
    }
}

/// 查找时保留组的归属，命中即可返回，不再构造所有窗口的组列表。
#[derive(Clone, Copy)]
pub(crate) enum Owner<'a> {
    Grid,
    Floating(usize, &'a FloatingGroup),
    Popout(&'a PopoutWindow),
}

#[derive(Clone, Copy)]
pub(crate) struct Located<'a> {
    pub group: &'a GroupNode,
    pub owner: Owner<'a>,
}

impl Located<'_> {
    pub fn location(self) -> GroupLocation {
        match self.owner {
            Owner::Grid => GroupLocation::Grid,
            Owner::Floating(..) => GroupLocation::Floating,
            Owner::Popout(_) => GroupLocation::Popout,
        }
    }

    pub fn visible(self, layout: &LayoutState) -> bool {
        let root = match self.owner {
            Owner::Floating(..) => return true,
            Owner::Grid => layout.root.as_ref(),
            Owner::Popout(window) => Some(&window.root),
        };
        !self.group.hidden && !layout.maximized.as_deref().is_some_and(|id| {
            id != self.group.id && search_tree(root, &mut |g| (g.id == id).then_some(())).is_some()
        })
    }
}

fn search_tree<'a, T>(node: Option<&'a LayoutNode>, visit: &mut impl FnMut(&'a GroupNode) -> Option<T>) -> Option<T> {
    match node? {
        LayoutNode::Group(g) => visit(g),
        LayoutNode::Split(split) => split.children.iter().find_map(|child| search_tree(Some(child), visit)),
    }
}

fn search<'a, T>(layout: &'a LayoutState, mut visit: impl FnMut(Located<'a>) -> Option<T>) -> Option<T> {
    if let Some(value) = search_tree(layout.root.as_ref(), &mut |group| visit(Located { group, owner: Owner::Grid })) {
        return Some(value);
    }
    for (i, floating) in layout.floating.iter().enumerate() {
        if let Some(value) = visit(Located { group: &floating.group, owner: Owner::Floating(i, floating) }) {
            return Some(value);
        }
    }
    layout.popouts.iter().find_map(|window| {
        search_tree(Some(&window.root), &mut |group| visit(Located { group, owner: Owner::Popout(window) }))
    })
}

pub(crate) fn each_group<'a>(layout: &'a LayoutState, mut visit: impl FnMut(Located<'a>)) {
    search(layout, |entry| { visit(entry); None::<()> });
}

pub(crate) fn locate_panel<'a>(layout: &'a LayoutState, id: &str) -> Option<Located<'a>> {
    search(layout, |entry| entry.group.panels.iter().any(|panel| panel == id).then_some(entry))
}

pub(crate) fn panel_visible(layout: &LayoutState, id: &str) -> bool {
    search(layout, |entry| (entry.group.active.as_deref() == Some(id)).then(|| entry.visible(layout))).unwrap_or(false)
}

/// 按阅读顺序（自左而右、自上而下）收集主网格中的全部组。
pub fn grid_groups(node: Option<&LayoutNode>) -> Vec<&GroupNode> {
    let mut out = Vec::new();
    search_tree(node, &mut |group| { out.push(group); None::<()> });
    out
}

/// 收集布局中的全部组，顺序为主网格、浮动、独立窗口。
pub fn all_groups(layout: &LayoutState) -> Vec<&GroupNode> {
    let mut out = Vec::new();
    each_group(layout, |entry| out.push(entry.group));
    out
}

/// 组所在的独立窗口（组在主网格或浮动时为 `None`）。
pub fn window_of<'a>(layout: &'a LayoutState, group_id: &str) -> Option<&'a PopoutWindow> {
    layout.popouts.iter().find(|w| search_tree(Some(&w.root), &mut |g| (g.id == group_id).then_some(())).is_some())
}

/// 组是不是某个独立窗口里唯一的组（窗口没分屏时返回 `true`）。
pub fn is_sole_popout_group(layout: &LayoutState, group_id: &str) -> bool {
    window_of(layout, group_id).is_some_and(|w| matches!(&w.root, LayoutNode::Group(g) if g.id == group_id))
}

/// 组在哪棵分割树里：`Some(None)` 是主网格，`Some(Some(窗口))` 是那个独立窗口；浮动组和不存在的组是 `None`
fn tree_of<'a>(layout: &'a LayoutState, group_id: &str) -> Option<Option<&'a str>> {
    if search_tree(layout.root.as_ref(), &mut |g| (g.id == group_id).then_some(())).is_some() {
        return Some(None);
    }
    window_of(layout, group_id).map(|w| Some(w.id.as_str()))
}

/// 按组 ID 查找组节点。
pub fn find_group<'a>(layout: &'a LayoutState, id: &str) -> Option<&'a GroupNode> {
    search(layout, |entry| (entry.group.id == id).then_some(entry.group))
}

/// 按分割节点 ID 查找分割节点（在单棵树中查找）。
pub fn find_split<'a>(node: Option<&'a LayoutNode>, id: &str) -> Option<&'a SplitNode> {
    match node? {
        LayoutNode::Group(_) => None,
        LayoutNode::Split(split) => {
            if split.id == id {
                Some(split)
            } else {
                split.children.iter().find_map(|c| find_split(Some(c), id))
            }
        }
    }
}

/// 在主网格及所有独立窗口的分割树中按 ID 查找分割节点。
pub fn find_split_anywhere<'a>(layout: &'a LayoutState, id: &str) -> Option<&'a SplitNode> {
    find_split(layout.root.as_ref(), id).or_else(|| layout.popouts.iter().find_map(|w| find_split(Some(&w.root), id)))
}

/// 查找包含指定面板的组节点。
pub fn group_of_panel<'a>(layout: &'a LayoutState, panel_id: &str) -> Option<&'a GroupNode> {
    locate_panel(layout, panel_id).map(|entry| entry.group)
}

/// 查询指定组当前处于网格、浮动还是弹出窗口中。
pub fn location_of(layout: &LayoutState, group_id: &str) -> Option<GroupLocation> {
    search(layout, |entry| (entry.group.id == group_id).then(|| entry.location()))
}

/// 判断组是否处于浮动状态。
pub fn is_floating(layout: &LayoutState, group_id: &str) -> bool {
    location_of(layout, group_id) == Some(GroupLocation::Floating)
}

/// 节点是否完全隐藏（隐藏组，或所有子节点均隐藏的分割节点）。
pub fn is_hidden_node(node: &LayoutNode) -> bool {
    match node {
        LayoutNode::Group(g) => g.hidden,
        LayoutNode::Split(s) => s.children.iter().all(is_hidden_node),
    }
}

/// 判断组当前是否可见：浮动组始终可见；主网格和独立窗口里的组要未隐藏，且没被同一棵树里最大化的别的组遮住。
pub fn is_group_visible(layout: &LayoutState, group_id: &str) -> bool {
    search(layout, |entry| (entry.group.id == group_id).then(|| entry.visible(layout))).unwrap_or(false)
}

/// 当前所有可见组的前景面板 ID 集合。
pub fn visible_panels(layout: &LayoutState) -> BTreeSet<String> {
    let mut panels = BTreeSet::new();
    each_group(layout, |entry| {
        if entry.visible(layout) && let Some(id) = &entry.group.active {
            panels.insert(id.clone());
        }
    });
    panels
}

/// 当前活动组的前景面板 ID。
pub fn active_panel_of(layout: &LayoutState) -> Option<&str> {
    let active_group = layout.active_group.as_deref()?;
    find_group(layout, active_group)?.active.as_deref()
}

fn empty_group_placeholder() -> LayoutNode {
    LayoutNode::Group(GroupNode { id: String::new(), panels: Vec::new(), active: None, hidden: false })
}

fn map_groups(node: Option<LayoutNode>, change: &mut impl FnMut(GroupNode) -> Option<LayoutNode>) -> Option<LayoutNode> {
    match node? {
        LayoutNode::Group(g) => change(g),
        LayoutNode::Split(mut s) => {
            s.children = s.children.into_iter().map(|c| map_groups(Some(c), change).unwrap_or_else(empty_group_placeholder)).collect();
            Some(LayoutNode::Split(s))
        }
    }
}

fn change_detached(list: Vec<FloatingGroup>, change: &mut impl FnMut(GroupNode) -> GroupNode) -> Vec<FloatingGroup> {
    list.into_iter()
        .filter_map(|mut entry| {
            let updated = change(entry.group);
            match normalize(Some(LayoutNode::Group(updated))) {
                Some(LayoutNode::Group(g)) => {
                    entry.group = g;
                    Some(entry)
                }
                _ => None,
            }
        })
        .collect()
}

/// 对主网格和每个独立窗口的分割树做同一个改动；树变空的独立窗口随之去掉
fn map_trees(mut layout: LayoutState, change: &mut impl FnMut(GroupNode) -> Option<LayoutNode>) -> LayoutState {
    layout.root = normalize(map_groups(layout.root, change));
    layout.popouts = layout
        .popouts
        .into_iter()
        .filter_map(|mut window| {
            window.root = normalize(map_groups(Some(window.root), change))?;
            Some(window)
        })
        .collect();
    layout
}

fn change_groups(layout: LayoutState, mut change: impl FnMut(GroupNode) -> GroupNode) -> LayoutState {
    let mut layout = map_trees(layout, &mut |g| Some(LayoutNode::Group(change(g))));
    layout.floating = change_detached(layout.floating, &mut change);
    let prefer = layout.active_group.clone();
    finish(layout, prefer.as_deref())
}

/// 保证 `maximized` 指向可见的主网格组，`active_group` 指向存在且优先可见的组。
fn finish(mut layout: LayoutState, prefer: Option<&str>) -> LayoutState {
    // 最大化只覆盖同一棵树。先定位一次，再按阅读顺序选择首个可见组或指定组。
    let max_tree = layout.maximized.as_deref().and_then(|id| {
        search(&layout, |entry| {
            if entry.group.id != id || entry.group.hidden { return None; }
            match entry.owner {
                Owner::Grid => Some(None),
                Owner::Popout(window) => Some(Some(window.id.as_str())),
                Owner::Floating(..) => None,
            }
        })
    });
    let mut first = None;
    let mut preferred = None;
    let mut visible = None;
    each_group(&layout, |entry| {
        let group = entry.group;
        let id = group.id.as_str();
        first.get_or_insert(id);
        if prefer == Some(id) { preferred = Some(id); }
        let covered = match entry.owner {
            Owner::Grid => max_tree == Some(None),
            Owner::Popout(w) => max_tree == Some(Some(w.id.as_str())),
            Owner::Floating(..) => false,
        } && layout.maximized.as_deref() != Some(id);
        if !group.hidden && !covered && (visible.is_none() || prefer == Some(id)) {
            visible = Some(id);
        }
    });
    let active = visible.or(preferred).or(first).map(str::to_owned);
    if max_tree.is_none() { layout.maximized = None; }
    layout.active_group = active;
    layout
}

fn neighbor_panel(panels: &[String], leaving: &str) -> Option<String> {
    let idx = panels.iter().position(|p| p == leaving)?;
    panels.get(idx + 1).or_else(|| idx.checked_sub(1).and_then(|i| panels.get(i))).cloned()
}

fn detach_panel(layout: LayoutState, panel_id: &str) -> LayoutState {
    change_groups(layout, |mut group| {
        if group.panels.iter().any(|p| p == panel_id) {
            let next_active = if group.active.as_deref() == Some(panel_id) {
                neighbor_panel(&group.panels, panel_id)
            } else {
                group.active.clone()
            };
            group.panels.retain(|p| p != panel_id);
            group.active = next_active;
        }
        group
    })
}

fn split_with(existing: LayoutNode, added: LayoutNode, side: Side, share: f32) -> LayoutNode {
    let first = is_before(side);
    let children = if first { vec![added, existing] } else { vec![existing, added] };
    let sizes = if first { vec![share, 1.0 - share] } else { vec![1.0 - share, share] };
    LayoutNode::Split(SplitNode { id: new_id("s"), direction: direction_of(side), children, sizes })
}

/// 将相对面板的 [`DockPlacement::Panel`] 解析为具体指向组的放置目标；找不到参照面板时返回 `None`。
pub fn resolve_placement(layout: &LayoutState, placement: &DockPlacement) -> Option<DockPlacement> {
    match placement {
        DockPlacement::Panel { panel, relation, share } => {
            let group = group_of_panel(layout, panel)?;
            Some(match relation {
                PanelRelation::Within => DockPlacement::Tabs { group: group.id.clone(), index: None },
                PanelRelation::Side(side) => DockPlacement::Side { group: group.id.clone(), side: *side, share: *share },
            })
        }
        other => Some(other.clone()),
    }
}

/// 将指定浮动组提升到浮动层最顶层。
fn raise_floating(mut layout: LayoutState, group_id: &str) -> LayoutState {
    if let Some(index) = layout.floating.iter().position(|f| f.group.id == group_id)
        && index + 1 < layout.floating.len()
    {
        let entry = layout.floating.remove(index);
        layout.floating.push(entry);
    }
    layout
}

fn insert_group(mut layout: LayoutState, mut group: GroupNode, placement: &DockPlacement) -> LayoutState {
    let resolved = resolve_placement(&layout, placement).unwrap_or(DockPlacement::Root { side: Side::Right, share: None });
    group.hidden = false;

    match resolved {
        DockPlacement::Tabs { group: target_id, index } => {
            if find_group(&layout, &target_id).is_none() {
                return insert_group(layout, group, &DockPlacement::Root { side: Side::Right, share: None });
            }
            let incoming_panels = group.panels;
            let incoming_active = group.active;
            let changed = change_groups(layout, |mut each| {
                if each.id == target_id {
                    let at = index.unwrap_or(each.panels.len()).min(each.panels.len());
                    each.panels.splice(at..at, incoming_panels.iter().cloned());
                    if let Some(act) = &incoming_active {
                        each.active = Some(act.clone());
                    }
                }
                each
            });
            raise_floating(finish(changed, Some(&target_id)), &target_id)
        }
        DockPlacement::Side { group: target_id, side, share } => {
            if !matches!(location_of(&layout, &target_id), Some(GroupLocation::Grid | GroupLocation::Popout)) {
                return insert_group(layout, group, &DockPlacement::Tabs { group: target_id, index: None });
            }
            let share = clamp_share(share);
            let placed_id = group.id.clone();
            let mut placed = Some(LayoutNode::Group(group));
            let mut layout = map_trees(layout, &mut |each| {
                if each.id == target_id
                    && let Some(added) = placed.take()
                {
                    Some(split_with(LayoutNode::Group(each), added, side, share))
                } else {
                    Some(LayoutNode::Group(each))
                }
            });
            layout.maximized = None;
            finish(layout, Some(&placed_id))
        }
        DockPlacement::WindowEdge { window, side, share } => {
            let Some(index) = layout.popouts.iter().position(|w| w.id == window) else {
                return insert_group(layout, group, &DockPlacement::Root { side, share });
            };
            let placed_id = group.id.clone();
            let entry = &mut layout.popouts[index];
            let existing = std::mem::replace(&mut entry.root, empty_group_placeholder());
            entry.root = normalize(Some(split_with(existing, LayoutNode::Group(group), side, clamp_share(share)))).unwrap_or_else(empty_group_placeholder);
            layout.maximized = None;
            finish(layout, Some(&placed_id))
        }
        DockPlacement::Root { side, share } => {
            let placed_id = group.id.clone();
            let added = LayoutNode::Group(group);
            layout.root = match layout.root.take() {
                Some(existing) => normalize(Some(split_with(existing, added, side, clamp_share(share)))),
                None => Some(added),
            };
            layout.maximized = None;
            finish(layout, Some(&placed_id))
        }
        DockPlacement::Float(rect) => {
            let placed_id = group.id.clone();
            layout.floating.push(FloatingGroup { group, rect });
            finish(layout, Some(&placed_id))
        }
        DockPlacement::Popout(rect) => {
            let placed_id = group.id.clone();
            layout.popouts.push(PopoutWindow { id: new_id("w"), root: LayoutNode::Group(group), rect });
            finish(layout, Some(&placed_id))
        }
        DockPlacement::Panel { .. } => layout,
    }
}

/// 添加一个面板；若同 ID 面板已在布局中，则直接激活它。
///
/// 未指定 `placement` 时，默认加入当前可见活动组的标签栏末尾，或作为空工作台的首个组。
pub fn add_panel(layout: &LayoutState, panel: PanelState, placement: Option<DockPlacement>) -> LayoutState {
    if layout.panels.contains_key(&panel.id) {
        return set_active_panel(layout, &panel.id);
    }
    let panel_id = panel.id.clone();
    let mut next = layout.clone();
    next.panels.insert(panel_id.clone(), panel);

    let target = placement.unwrap_or_else(|| {
        if let Some(active) = next.active_group.as_deref().and_then(|id| find_group(&next, id))
            && !active.hidden
        {
            DockPlacement::Tabs { group: active.id.clone(), index: None }
        } else {
            DockPlacement::Root { side: Side::Right, share: None }
        }
    });
    let group = new_group(vec![panel_id.clone()], Some(panel_id));
    insert_group(next, group, &target)
}

/// 立即移除面板（不触发关闭守卫）。
pub fn remove_panel(layout: &LayoutState, panel_id: &str) -> LayoutState {
    if !layout.panels.contains_key(panel_id) {
        return layout.clone();
    }
    let mut next = detach_panel(layout.clone(), panel_id);
    next.panels.remove(panel_id);
    next
}

/// 移动面板到指定位置。
///
/// 在同一组标签栏内调整顺序时，`index` 按移除该面板后的剩余位置计数；
/// 若某组仅剩这一个面板且尝试停靠到该组自己的一侧，则保持不变。
pub fn move_panel(layout: &LayoutState, panel_id: &str, placement: &DockPlacement) -> LayoutState {
    let Some(source) = group_of_panel(layout, panel_id) else {
        return layout.clone();
    };
    let Some(resolved) = resolve_placement(layout, placement) else {
        return layout.clone();
    };
    let source_id = source.id.clone();
    let source_len = source.panels.len();

    if let DockPlacement::Side { group, .. } = &resolved
        && group == &source_id
        && source_len == 1
    {
        return layout.clone();
    }

    if let DockPlacement::Tabs { group, index } = &resolved
        && group == &source_id
    {
        let mut panels: Vec<String> = source.panels.iter().filter(|p| p.as_str() != panel_id).cloned().collect();
        let at = index.unwrap_or(panels.len()).min(panels.len());
        panels.insert(at, panel_id.to_owned());
        let changed = change_groups(layout.clone(), |mut each| {
            if each.id == source_id {
                each.panels = panels.clone();
                each.active = Some(panel_id.to_owned());
            }
            each
        });
        return raise_floating(finish(changed, Some(&source_id)), &source_id);
    }

    let loc = location_of(layout, &source_id);
    if source_len == 1 {
        match resolved {
            DockPlacement::Float(rect) => {
                return if loc == Some(GroupLocation::Floating) {
                    set_detached_rect(layout, &source_id, rect)
                } else {
                    move_group(layout, &source_id, &DockPlacement::Float(rect))
                };
            }
            DockPlacement::Popout(rect) => {
                return if is_sole_popout_group(layout, &source_id) {
                    set_detached_rect(layout, &source_id, rect)
                } else {
                    move_group(layout, &source_id, &DockPlacement::Popout(rect))
                };
            }
            _ => {}
        }
    }

    let detached = detach_panel(layout.clone(), panel_id);
    let group = new_group(vec![panel_id.to_owned()], Some(panel_id.to_owned()));
    insert_group(detached, group, &resolved)
}

fn take_group(mut layout: LayoutState, group_id: &str) -> Option<(LayoutState, GroupNode)> {
    let group = find_group(&layout, group_id)?.clone();
    layout = map_trees(layout, &mut |each| if each.id == group_id { None } else { Some(LayoutNode::Group(each)) });
    layout.floating.retain(|f| f.group.id != group_id);
    let prefer = layout.active_group.clone();
    Some((finish(layout, prefer.as_deref()), group))
}

/// 整组移动到目标位置（保留组内全部标签及当前前景标签）。
pub fn move_group(layout: &LayoutState, group_id: &str, placement: &DockPlacement) -> LayoutState {
    let Some(resolved) = resolve_placement(layout, placement) else {
        return layout.clone();
    };
    let same_target = match &resolved {
        DockPlacement::Tabs { group, .. } | DockPlacement::Side { group, .. } => group == group_id,
        _ => false,
    };
    if same_target {
        return layout.clone();
    }
    let Some((without, group)) = take_group(layout.clone(), group_id) else {
        return layout.clone();
    };
    insert_group(without, group, &resolved)
}

/// 将组改为浮动（若已在浮动中，则更新其位置与尺寸）。
pub fn float_group(layout: &LayoutState, group_id: &str, rect: DockRect) -> LayoutState {
    if is_floating(layout, group_id) {
        raise_floating(set_detached_rect(layout, group_id, rect), group_id)
    } else {
        move_group(layout, group_id, &DockPlacement::Float(rect))
    }
}

/// 将组弹出为独立系统窗口：已经独自占着一个独立窗口时只更新窗口矩形，否则搬进一个新窗口。
pub fn popout_group(layout: &LayoutState, group_id: &str, rect: DockRect) -> LayoutState {
    match window_of(layout, group_id) {
        Some(window) if matches!(&window.root, LayoutNode::Group(g) if g.id == group_id) => set_window_rect(layout, &window.id.clone(), rect),
        _ => move_group(layout, group_id, &DockPlacement::Popout(rect)),
    }
}

/// 将浮动或弹出窗口中的组停靠回主网格边缘。
pub fn dock_group(layout: &LayoutState, group_id: &str, side: Side, share: Option<f32>) -> LayoutState {
    match location_of(layout, group_id) {
        Some(GroupLocation::Floating | GroupLocation::Popout) => move_group(layout, group_id, &DockPlacement::Root { side, share }),
        _ => layout.clone(),
    }
}

/// 将整个独立窗口的分割树完整停靠回主网格边缘（保留该独立窗口内的分屏结构）。
pub fn dock_window(layout: &LayoutState, window_id: &str, side: Side, share: Option<f32>) -> LayoutState {
    let Some(index) = layout.popouts.iter().position(|w| w.id == window_id) else {
        return layout.clone();
    };
    let mut next = layout.clone();
    let window = next.popouts.remove(index);
    let prefer = grid_groups(Some(&window.root)).first().map(|g| g.id.clone());
    next.root = match next.root.take() {
        Some(existing) => normalize(Some(split_with(existing, window.root, side, clamp_share(share)))),
        None => normalize(Some(window.root)),
    };
    next.maximized = None;
    finish(next, prefer.as_deref())
}

/// 移除整个组及其内全部面板。
pub fn remove_group(layout: &LayoutState, group_id: &str) -> LayoutState {
    let Some(group) = find_group(layout, group_id) else {
        return layout.clone();
    };
    let ids = group.panels.clone();
    ids.into_iter().fold(layout.clone(), |acc, id| remove_panel(&acc, &id))
}

pub(crate) fn front_group(layout: &LayoutState, id: &str) -> bool {
    layout.active_group.as_deref() == Some(id) && (!is_floating(layout, id)
        || layout.floating.last().is_some_and(|window| window.group.id == id))
}

/// 激活指定面板（切至其组前景、将其组设为活动组，若为浮动组则提至最顶层）。
pub fn set_active_panel(layout: &LayoutState, panel_id: &str) -> LayoutState {
    let Some(source) = group_of_panel(layout, panel_id) else {
        return layout.clone();
    };
    if source.active.as_deref() == Some(panel_id) && front_group(layout, &source.id) {
        return layout.clone();
    }
    let source_id = source.id.clone();
    let changed = change_groups(layout.clone(), |mut each| {
        if each.id == source_id {
            each.active = Some(panel_id.to_owned());
        }
        each
    });
    raise_floating(finish(changed, Some(&source_id)), &source_id)
}

/// 激活指定组（若为浮动组则提至最顶层）。
pub fn set_active_group(layout: &LayoutState, group_id: &str) -> LayoutState {
    if find_group(layout, group_id).is_none() {
        return layout.clone();
    }
    if front_group(layout, group_id) {
        return layout.clone();
    }
    raise_floating(finish(layout.clone(), Some(group_id)), group_id)
}

/// 隐藏或恢复显示主网格中的一个组。
pub fn set_group_hidden(layout: &LayoutState, group_id: &str, hidden: bool) -> LayoutState {
    let Some(group) = find_group(layout, group_id) else {
        return layout.clone();
    };
    if location_of(layout, group_id) != Some(GroupLocation::Grid) || group.hidden == hidden {
        return layout.clone();
    }
    let changed = change_groups(layout.clone(), |mut each| {
        if each.id == group_id {
            each.hidden = hidden;
        }
        each
    });
    if hidden { changed } else { finish(changed, Some(group_id)) }
}

/// 最大化主网格或某个独立窗口里的一个组（盖住同一棵树里的别的组），或传 `None` 还原。
pub fn set_maximized(layout: &LayoutState, group_id: Option<&str>) -> LayoutState {
    if let Some(id) = group_id
        && tree_of(layout, id).is_none()
    {
        return layout.clone();
    }
    if layout.maximized.as_deref() == group_id {
        return layout.clone();
    }
    let mut next = layout.clone();
    next.maximized = group_id.map(str::to_owned);
    let prefer = group_id.map(str::to_owned).or_else(|| next.active_group.clone());
    finish(next, prefer.as_deref())
}

/// 更新指定分割节点各子节点的比例份额（自动归一化至总和 `1.0`）。
pub fn set_sizes(layout: &LayoutState, split_id: &str, sizes: &[f32]) -> LayoutState {
    fn rewrite(node: LayoutNode, split_id: &str, sizes: &[f32]) -> LayoutNode {
        match node {
            LayoutNode::Group(_) => node,
            LayoutNode::Split(mut split) => {
                if split.id == split_id && split.children.len() == sizes.len() {
                    let total: f32 = sizes.iter().copied().filter(|v| v.is_finite() && *v > 0.0).sum();
                    let norm = if total > 0.0 { total } else { 1.0 };
                    split.sizes = sizes.iter().map(|&v| if v.is_finite() && v > 0.0 { v / norm } else { 0.0 }).collect();
                    LayoutNode::Split(split)
                } else {
                    split.children = split.children.into_iter().map(|c| rewrite(c, split_id, sizes)).collect();
                    LayoutNode::Split(split)
                }
            }
        }
    }
    let mut next = layout.clone();
    next.root = next.root.map(|root| rewrite(root, split_id, sizes));
    for window in &mut next.popouts {
        window.root = rewrite(window.root.clone(), split_id, sizes);
    }
    next
}

/// 移动或调整浮动组的位置与尺寸；组在独立窗口里时改它所在窗口的矩形。
pub fn set_detached_rect(layout: &LayoutState, group_id: &str, rect: DockRect) -> LayoutState {
    if let Some(window) = window_of(layout, group_id) {
        let id = window.id.clone();
        return set_window_rect(layout, &id, rect);
    }
    let mut next = layout.clone();
    for entry in &mut next.floating {
        if entry.group.id == group_id {
            entry.rect = rect;
        }
    }
    next
}

/// 改独立窗口的位置与大小（屏幕坐标）。
pub fn set_window_rect(layout: &LayoutState, window_id: &str, rect: DockRect) -> LayoutState {
    let mut next = layout.clone();
    for window in &mut next.popouts {
        if window.id == window_id {
            window.rect = rect;
        }
    }
    next
}

/// 更新单个面板的属性或自定义参数。
pub fn update_panel(layout: &LayoutState, panel_id: &str, patch: &PanelPatch) -> LayoutState {
    let Some(existing) = layout.panels.get(panel_id) else {
        return layout.clone();
    };
    let updated = patch.apply(existing);
    if &updated == existing {
        return layout.clone();
    }
    let mut next = layout.clone();
    next.panels.insert(panel_id.to_owned(), updated);
    next
}

/// 编号是进程内从头数的，恢复的布局带着上次的编号：先占住它们，再把重复的（两组同号会互相画错内容）换成新的。
fn separate_ids(layout: &mut LayoutState) {
    fn visit(node: &mut LayoutNode, f: &mut dyn FnMut(&mut String, &str)) {
        match node {
            LayoutNode::Group(g) => f(&mut g.id, "g"),
            LayoutNode::Split(s) => {
                f(&mut s.id, "s");
                s.children.iter_mut().for_each(|c| visit(c, f));
            }
        }
    }
    let mut each = |f: &mut dyn FnMut(&mut String, &str)| {
        if let Some(root) = &mut layout.root {
            visit(root, f);
        }
        layout.floating.iter_mut().for_each(|e| f(&mut e.group.id, "g"));
        for window in &mut layout.popouts {
            f(&mut window.id, "w");
            visit(&mut window.root, f);
        }
    };
    each(&mut |id, _| reserve_id(id));
    let mut seen = BTreeSet::new();
    each(&mut |id, prefix| {
        if id.is_empty() || !seen.insert(id.clone()) {
            *id = new_id(prefix);
            seen.insert(id.clone());
        }
    });
}

/// 清洗外部恢复的布局数据：
/// - 剔除未定义面板的悬挂引用与未被任何组引用的孤儿面板；
/// - 剔除重复的面板引用（只保留首次出现的位置）；
/// - 规范化分割树并修复 `active_group` / `maximized`；
/// - 重复的组、分割、窗口编号换成新的，用过的编号之后不再发给新建的组；
/// - 若 `popouts_as_floating` 为 `true`，将持久化中的弹出窗口降级为浮动窗口以免重启时突然弹出多个系统窗。
pub fn sanitize(mut layout: LayoutState, popouts_as_floating: bool) -> LayoutState {
    separate_ids(&mut layout);
    let valid_ids: BTreeSet<String> = layout.panels.keys().cloned().collect();
    let mut seen = BTreeSet::new();

    let mut clean_group = |mut g: GroupNode| -> Option<GroupNode> {
        g.panels.retain(|id| valid_ids.contains(id) && seen.insert(id.clone()));
        match normalize(Some(LayoutNode::Group(g))) {
            Some(LayoutNode::Group(ok)) => Some(ok),
            _ => None,
        }
    };

    layout.root = normalize(map_groups(layout.root, &mut |g| clean_group(g).map(LayoutNode::Group)));
    layout.floating = layout
        .floating
        .into_iter()
        .filter_map(|mut f| {
            f.group = clean_group(f.group)?;
            Some(f)
        })
        .collect();
    let cleaned_popouts: Vec<PopoutWindow> = layout
        .popouts
        .into_iter()
        .filter_map(|mut window| {
            window.root = normalize(map_groups(Some(window.root), &mut |g| clean_group(g).map(LayoutNode::Group)))?;
            Some(window)
        })
        .collect();

    if popouts_as_floating {
        // 独立窗口里的每个组各自降级成一个浮动窗口，依次错开
        let groups: Vec<(GroupNode, DockRect)> = cleaned_popouts
            .iter()
            .flat_map(|w| grid_groups(Some(&w.root)).into_iter().map(move |g| (g.clone(), w.rect)))
            .collect();
        for (idx, (group, rect)) in groups.into_iter().enumerate() {
            let offset = 40.0 + idx as f32 * 24.0;
            let rect = DockRect::new(offset, offset, rect.width.clamp(180.0, 520.0), rect.height.clamp(120.0, 400.0));
            layout.floating.push(FloatingGroup { group, rect });
        }
        layout.popouts = Vec::new();
    } else {
        layout.popouts = cleaned_popouts;
    }

    let placed: BTreeSet<String> = all_groups(&layout).into_iter().flat_map(|g| g.panels.iter().cloned()).collect();
    layout.panels = layout.panels.into_iter().filter(|(id, _)| placed.contains(id)).collect::<BTreeMap<_, _>>();
    let prefer = layout.active_group.clone();
    finish(layout, prefer.as_deref())
}

/// 比较两个布局是否存在「值得入撤销栈的实质性改动」。
///
/// 切换前景标签、切换活动组或最大化/还原只属于视角变化，不产生新的撤销记录。
pub fn same_substance(a: &LayoutState, b: &LayoutState) -> bool {
    if a.panels != b.panels {
        return false;
    }
    if !same_node_substance(a.root.as_ref(), b.root.as_ref()) {
        return false;
    }
    same_detached_substance(&a.floating, &b.floating) && same_windows_substance(&a.popouts, &b.popouts)
}

fn same_rect(a: DockRect, b: DockRect) -> bool {
    (a.x - b.x).abs() < 0.5 && (a.y - b.y).abs() < 0.5 && (a.width - b.width).abs() < 0.5 && (a.height - b.height).abs() < 0.5
}

fn same_windows_substance(a: &[PopoutWindow], b: &[PopoutWindow]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut sa: Vec<&PopoutWindow> = a.iter().collect();
    let mut sb: Vec<&PopoutWindow> = b.iter().collect();
    sa.sort_by(|x, y| x.id.cmp(&y.id));
    sb.sort_by(|x, y| x.id.cmp(&y.id));
    sa.into_iter().zip(sb).all(|(x, y)| x.id == y.id && same_node_substance(Some(&x.root), Some(&y.root)) && same_rect(x.rect, y.rect))
}

fn same_group_substance(a: &GroupNode, b: &GroupNode) -> bool {
    a.id == b.id && a.panels == b.panels && a.hidden == b.hidden
}

fn same_node_substance(a: Option<&LayoutNode>, b: Option<&LayoutNode>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(LayoutNode::Group(ga)), Some(LayoutNode::Group(gb))) => same_group_substance(ga, gb),
        (Some(LayoutNode::Split(sa)), Some(LayoutNode::Split(sb))) => {
            sa.id == sb.id
                && sa.direction == sb.direction
                && sa.sizes.len() == sb.sizes.len()
                && sa.sizes.iter().zip(&sb.sizes).all(|(x, y)| (x - y).abs() < 1e-4)
                && sa.children.len() == sb.children.len()
                && sa.children.iter().zip(&sb.children).all(|(ca, cb)| same_node_substance(Some(ca), Some(cb)))
        }
        _ => false,
    }
}

fn same_detached_substance(a: &[FloatingGroup], b: &[FloatingGroup]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut sa: Vec<&FloatingGroup> = a.iter().collect();
    let mut sb: Vec<&FloatingGroup> = b.iter().collect();
    sa.sort_by(|x, y| x.group.id.cmp(&y.group.id));
    sb.sort_by(|x, y| x.group.id.cmp(&y.group.id));
    sa.into_iter().zip(sb).all(|(x, y)| same_group_substance(&x.group, &y.group) && same_rect(x.rect, y.rect))
}
