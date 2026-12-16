//! 布局状态：布局树（每个元素一个布局节点）、内部根节点和窗口大小、布局和文字样式的脏标记、窗口大小的信号。
//!
//! 内容（文字、输入框……）存在元素树的节点上，布局节点只记着它属于哪个元素节点（带内容的才记），
//! 量叶子时按它找到内容；同时在节点上保存对视口/字号的 `calc(...)` 依赖标记与继承字号，
//! 供布局求解阶段通过 `resolve_calc_value` 按实时父尺寸、视口大小与继承字号精确求值混合长度。
//!
//! 字段私有：别的模块通过方法读布局结果、改样式、标记要重新布局。真正量文字、排版的 [`LayoutState::compute`]
//! 也在这里，它要文字系统和节点（内容在节点上）。

use std::cell::Cell;

use slotmap::{DefaultKey, Key as _, KeyData, SlotMap};
use taffy::style::CalcHandle;
use taffy::{
    AvailableSpace, Baselines, Cache, CacheTree, DetailedGridInfo, DetailedLayoutInfo, Dimension, Display, FlexDirection, Layout,
    LayoutContainingBlock, LayoutFlexboxContainer, LayoutGridContainer, LayoutInput, LayoutOutput, LayoutPartialTree, MaybeResolve,
    Position, ResolveOrZero, RoundTree, RunMode, Size, Style, TaffyResult, TraversePartialTree, TraverseTree,
    compute_cached_layout, compute_flexbox_layout, compute_grid_layout, compute_hidden_layout, compute_leaf_layout,
    compute_oof_layout, compute_root_layout, round_layout,
};

use super::node::NodeStore;
use super::NodeId;
use crate::calc::{self, CalcDeps, CalcEnv};
use crate::kinds::{AvailableSpace as Space, ElementKind, MeasureContext};
use crate::responsive::WindowMetrics;
use crate::text::TextSystem;

#[inline(always)]
fn to_key(id: taffy::NodeId) -> DefaultKey {
    KeyData::from_ffi(u64::from(id)).into()
}

#[inline(always)]
fn to_id(key: DefaultKey) -> taffy::NodeId {
    taffy::NodeId::from(key.data().as_ffi())
}

struct LayoutNode {
    style: Style,
    unrounded_layout: Layout,
    final_layout: Layout,
    detailed_layout_info: DetailedLayoutInfo,
    cache: Cache,
    children: Vec<taffy::NodeId>,
    hoisted_children: Vec<taffy::NodeId>,
    parent: Option<taffy::NodeId>,
    context: Option<NodeId>,
    /// 本节点样式中 `calc(...)` 对视口/字号的依赖，窗口缩放或字号继承变动时精准标脏
    calc_deps: CalcDeps,
    /// 本节点最近一次文字样式继承算出的字号（`em` 参照值）
    font_size: f32,
}

impl LayoutNode {
    fn new(style: Style) -> Self {
        let calc_deps = calc::deps_of_style(&style);
        Self {
            style,
            unrounded_layout: Layout::new(),
            final_layout: Layout::new(),
            detailed_layout_info: DetailedLayoutInfo::None,
            cache: Cache::new(),
            children: Vec::new(),
            hoisted_children: Vec::new(),
            parent: None,
            context: None,
            calc_deps,
            font_size: 14.0,
        }
    }
}

struct LayoutTree {
    nodes: SlotMap<DefaultKey, LayoutNode>,
    /// 含 `vw`/`vh` 计算的布局节点集合（仅窗口尺寸变化时标脏，无 `calc` 时保持空）
    viewport_calc_nodes: Vec<taffy::NodeId>,
}

impl LayoutTree {
    fn new() -> Self {
        Self { nodes: SlotMap::new(), viewport_calc_nodes: Vec::new() }
    }

    fn new_leaf(&mut self, style: Style) -> taffy::NodeId {
        let node = LayoutNode::new(style);
        let has_vp = node.calc_deps.viewport;
        let id = to_id(self.nodes.insert(node));
        if has_vp {
            self.viewport_calc_nodes.push(id);
        }
        id
    }

    fn set_context(&mut self, id: taffy::NodeId, ctx: Option<NodeId>) {
        if let Some(node) = self.nodes.get_mut(to_key(id)) {
            node.context = ctx;
        }
    }

    fn remove(&mut self, id: taffy::NodeId) {
        let key = to_key(id);
        let Some(node) = self.nodes.remove(key) else { return };
        if let Some(parent) = node.parent
            && let Some(p) = self.nodes.get_mut(to_key(parent))
        {
            p.children.retain(|&c| c != id);
            self.mark_dirty(parent);
        }
        for child in node.children {
            if let Some(c) = self.nodes.get_mut(to_key(child))
                && c.parent == Some(id)
            {
                c.parent = None;
            }
        }
        if node.calc_deps.viewport {
            self.viewport_calc_nodes.retain(|&n| n != id);
        }
    }

    fn set_children(&mut self, parent: taffy::NodeId, children: &[taffy::NodeId]) {
        let pkey = to_key(parent);
        let old = match self.nodes.get_mut(pkey) {
            Some(p) => std::mem::take(&mut p.children),
            None => return,
        };
        for old_c in old {
            if let Some(c) = self.nodes.get_mut(to_key(old_c))
                && c.parent == Some(parent)
            {
                c.parent = None;
            }
        }
        for &c_id in children {
            if let Some(c) = self.nodes.get_mut(to_key(c_id)) {
                c.parent = Some(parent);
            }
        }
        if let Some(p) = self.nodes.get_mut(pkey) {
            p.children.extend_from_slice(children);
        }
        self.mark_dirty(parent);
    }

    fn add_child(&mut self, parent: taffy::NodeId, child: taffy::NodeId) {
        if let Some(c) = self.nodes.get_mut(to_key(child)) {
            c.parent = Some(parent);
        }
        if let Some(p) = self.nodes.get_mut(to_key(parent)) {
            p.children.push(child);
        }
        self.mark_dirty(parent);
    }

    fn mark_dirty(&mut self, id: taffy::NodeId) {
        let mut cursor = Some(id);
        while let Some(cur) = cursor {
            let Some(node) = self.nodes.get_mut(to_key(cur)) else { break };
            if node.cache.is_empty() && cur != id {
                break;
            }
            node.cache.clear();
            cursor = node.parent;
        }
    }

    fn set_style(&mut self, id: taffy::NodeId, style: Style) {
        let Some(node) = self.nodes.get_mut(to_key(id)) else { return };
        let old_vp = node.calc_deps.viewport;
        let new_deps = calc::deps_of_style(&style);
        node.style = style;
        node.calc_deps = new_deps;
        if old_vp != new_deps.viewport {
            if new_deps.viewport {
                self.viewport_calc_nodes.push(id);
            } else {
                self.viewport_calc_nodes.retain(|&n| n != id);
            }
        }
        self.mark_dirty(id);
    }

    fn dirty_viewport_calcs(&mut self) {
        if self.viewport_calc_nodes.is_empty() {
            return;
        }
        let ids: Vec<taffy::NodeId> = self.viewport_calc_nodes.clone();
        for id in ids {
            self.mark_dirty(id);
        }
    }
}

pub(super) struct LayoutState {
    tree: LayoutTree,
    /// 内部根节点，大小等于窗口；用户的根元素挂在它下面
    root: taffy::NodeId,
    viewport: [f32; 2],
    /// 软键盘挡住窗口底部的高度，逻辑像素（滚动聚焦元素到可见区域时扣除）
    keyboard_inset: f32,
    /// 根节点默认字号（`rem` 参照值）
    root_font_size: f32,
    /// 窗口大小的信号（[`crate::window_size_class`] 等读它），每帧开始时把新大小写进去
    metrics: Option<WindowMetrics>,
    /// 窗口大小变了，还没写进信号
    viewport_write: bool,
    /// 窗口大小变了，要重新布局（和 `dirty` 分开：只是窗口大小变了时布局位置的过渡不滑）
    viewport_dirty: bool,
    /// 要重新布局
    dirty: bool,
    /// 文字样式需要重新沿树继承
    styles_dirty: bool,
    /// 布局过几次（文字换了内容、重新断过行都要经过布局）：记着它就知道中间有没有布局过
    passes: u64,
    /// 开发工具的时间线开着时记的这一帧为什么布局（`inspect` 特性）
    #[cfg(feature = "inspect")]
    pub(super) causes: super::inspect::Causes,
}

impl LayoutState {
    pub(super) fn new(width: f32, height: f32) -> Self {
        let mut tree = LayoutTree::new();
        let root = tree.new_leaf(Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            size: Size { width: Dimension::length(width), height: Dimension::length(height) },
            ..Default::default()
        });
        Self {
            tree,
            root,
            viewport: [width, height],
            keyboard_inset: 0.0,
            root_font_size: 14.0,
            metrics: None,
            viewport_write: false,
            viewport_dirty: false,
            dirty: true,
            styles_dirty: true,
            passes: 0,
            #[cfg(feature = "inspect")]
            causes: Default::default(),
        }
    }

    // ---- 窗口 ----

    /// 窗口内容区的大小，逻辑像素
    pub(super) fn viewport(&self) -> [f32; 2] {
        self.viewport
    }

    /// 软键盘挡住窗口底部的高度，逻辑像素
    pub(super) fn keyboard_inset(&self) -> f32 {
        self.keyboard_inset
    }

    /// 更新软键盘挡住底部的高度，返回是否发生变化
    pub(super) fn set_keyboard_inset(&mut self, inset: f32) -> bool {
        let inset = if inset.is_finite() { inset.max(0.0) } else { 0.0 };
        if self.keyboard_inset == inset {
            return false;
        }
        self.keyboard_inset = inset;
        true
    }

    /// 窗口大小变了：内部根节点跟着变，下一帧重新布局、把新大小写进信号
    pub(super) fn set_viewport(&mut self, width: f32, height: f32) {
        if self.viewport == [width, height] {
            return;
        }
        self.viewport = [width, height];
        let mut style = self.style(self.root).clone();
        style.size = Size { width: Dimension::length(width), height: Dimension::length(height) };
        self.tree.set_style(self.root, style);
        self.tree.dirty_viewport_calcs();
        self.viewport_dirty = true;
        self.viewport_write = true;
        #[cfg(feature = "inspect")]
        self.causes.note(None, super::inspect::Why::Viewport);
    }

    pub(super) fn set_metrics(&mut self, metrics: WindowMetrics) {
        self.metrics = Some(metrics);
    }

    /// 窗口大小变了还没写进信号：返回信号和新大小
    pub(super) fn take_viewport_write(&mut self) -> Option<(WindowMetrics, [f32; 2])> {
        if !std::mem::take(&mut self.viewport_write) {
            return None;
        }
        self.metrics.clone().map(|m| (m, self.viewport))
    }

    /// 窗口大小的句柄（[`LayoutState::set_metrics`] 之前没有）
    pub(super) fn metrics(&self) -> Option<WindowMetrics> {
        self.metrics.clone()
    }

    /// 更新节点继承后的字号与根字号；仅在节点含 `em`/`rem` 计算且字号确实变动时标脏重排。
    pub(super) fn set_font_size(&mut self, node: taffy::NodeId, font_size: f32, root_font_size: f32) {
        let root_changed = (self.root_font_size - root_font_size).abs() > f32::EPSILON;
        self.root_font_size = root_font_size;
        let Some(entry) = self.tree.nodes.get_mut(to_key(node)) else { return };
        let own_changed = (entry.font_size - font_size).abs() > f32::EPSILON;
        entry.font_size = font_size;
        if entry.calc_deps.font && (own_changed || root_changed) {
            self.tree.mark_dirty(node);
            self.dirty = true;
        }
    }

    // ---- 布局节点 ----

    /// 建一个布局节点
    pub(super) fn new_node(&mut self) -> taffy::NodeId {
        // 每个元素都是子元素绝对定位的参照（taffy 默认的 Static 不是，绝对定位的元素会一路找到根节点）
        let style = Style { display: Display::Flex, position: Position::Relative, ..Default::default() };
        self.tree.new_leaf(style)
    }

    /// 带内容的元素：布局节点记着它的节点，量叶子时按它找到内容
    pub(super) fn set_measured(&mut self, node: taffy::NodeId, id: NodeId) {
        self.tree.set_context(node, Some(id));
    }

    pub(super) fn remove(&mut self, node: taffy::NodeId) {
        self.tree.remove(node);
    }

    pub(super) fn set_children(&mut self, node: taffy::NodeId, children: &[taffy::NodeId]) {
        self.tree.set_children(node, children);
        #[cfg(feature = "inspect")]
        self.causes.note(Some(node), super::inspect::Why::Children);
    }

    /// 用户的根元素、浮层挂到内部根节点下面
    pub(super) fn add_root(&mut self, node: taffy::NodeId) -> TaffyResult<()> {
        self.tree.add_child(self.root, node);
        Ok(())
    }

    pub(super) fn parent(&self, node: taffy::NodeId) -> Option<taffy::NodeId> {
        self.tree.nodes.get(to_key(node)).and_then(|n| n.parent)
    }

    /// 最近一次布局的结果（相对父元素的位置、大小、内边距、边框）
    #[inline]
    pub(super) fn get(&self, node: taffy::NodeId) -> &Layout {
        &self.tree.nodes.get(to_key(node)).expect("布局节点丢失").final_layout
    }

    /// 同 [`Self::get`]，布局节点不在时是 `None`
    #[inline]
    pub(super) fn try_get(&self, node: taffy::NodeId) -> Option<&Layout> {
        self.tree.nodes.get(to_key(node)).map(|n| &n.final_layout)
    }

    pub(super) fn style(&self, node: taffy::NodeId) -> &Style {
        &self.tree.nodes.get(to_key(node)).expect("布局节点丢失").style
    }

    /// 同 [`Self::style`]，布局节点不在时是 `None`
    pub(super) fn try_style(&self, node: taffy::NodeId) -> Option<&Style> {
        self.tree.nodes.get(to_key(node)).map(|n| &n.style)
    }

    /// 改样式，真的变了才要重新布局
    pub(super) fn update_style(&mut self, node: taffy::NodeId, f: impl FnOnce(&mut Style)) {
        let current = self.style(node);
        let mut style = current.clone();
        f(&mut style);
        if &style != current {
            self.tree.set_style(node, style);
            self.dirty = true;
            #[cfg(feature = "inspect")]
            self.causes.note(Some(node), super::inspect::Why::Style);
        }
    }

    /// 内容的大小变了（文字改了、输入框的行数变了……）：这个节点重新量，要重新布局
    pub(super) fn mark_dirty(&mut self, node: taffy::NodeId) {
        self.tree.mark_dirty(node);
        self.dirty = true;
        #[cfg(feature = "inspect")]
        self.causes.note(Some(node), super::inspect::Why::Content);
    }

    // ---- 脏标记 ----

    /// 要重新布局
    pub(super) fn invalidate(&mut self) {
        self.dirty = true;
        #[cfg(feature = "inspect")]
        self.causes.note(None, super::inspect::Why::Other);
    }

    /// 文字样式要重新沿树继承
    pub(super) fn restyle(&mut self) {
        self.styles_dirty = true;
    }

    /// 取走"文字样式要重新继承"的标记
    pub(super) fn take_restyle(&mut self) -> bool {
        std::mem::take(&mut self.styles_dirty)
    }

    /// 有没有要做的布局：有的话，`Some(true)` 是样式变了（布局位置的过渡要滑），`Some(false)` 是只有窗口大小变了
    pub(super) fn pending(&self) -> Option<bool> {
        (self.dirty || self.viewport_dirty).then_some(self.dirty)
    }

    /// 这一帧的布局做完了
    pub(super) fn laid_out(&mut self) {
        self.dirty = false;
        self.viewport_dirty = false;
    }

    /// 布局过几次
    pub(super) fn passes(&self) -> u64 {
        self.passes
    }

    /// 还有没做的布局或样式继承
    pub(super) fn is_dirty(&self) -> bool {
        self.dirty || self.viewport_dirty || self.styles_dirty
    }

    // ---- 计算 ----

    /// 布局整棵树（只重算标脏的部分）
    pub(super) fn compute(&mut self, text: &mut TextSystem, nodes: &mut NodeStore) {
        self.passes += 1;
        let [width, height] = self.viewport;
        let space = Size { width: AvailableSpace::Definite(width), height: AvailableSpace::Definite(height) };
        #[cfg(feature = "inspect")]
        let measured = self.causes.on.then_some(&mut self.causes.measured);
        #[cfg(not(feature = "inspect"))]
        let measured: Option<&mut u32> = None;
        compute_from(&mut self.tree, self.root, space, self.viewport, self.root_font_size, text, nodes, measured);
    }

    /// 布局不挂在内部根节点下面的一棵（富文本里的行内元素）：`width` 是百分比、换行参照的宽度，`None` 时不限
    pub(super) fn compute_detached(&mut self, node: taffy::NodeId, width: Option<f32>, text: &mut TextSystem, nodes: &mut NodeStore) {
        let space = Size { width: width.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite), height: AvailableSpace::MaxContent };
        compute_from(&mut self.tree, node, space, self.viewport, self.root_font_size, text, nodes, None);
    }

    /// 这个节点的布局结果过时了（自己或子孙标了脏）
    pub(super) fn is_stale(&self, node: taffy::NodeId) -> bool {
        self.tree.nodes.get(to_key(node)).is_none_or(|n| n.cache.is_empty())
    }
}

// ---- Taffy 0.16 视图适配（接入实时 calc 求值）----

struct TreeView<'a, 't> {
    tree: &'a mut LayoutTree,
    viewport: [f32; 2],
    root_font_size: f32,
    current_font_size: Cell<f32>,
    text: &'a mut TextSystem,
    nodes: &'a mut NodeStore,
    measured: Option<&'t mut u32>,
}

impl TreeView<'_, '_> {
    #[inline(always)]
    fn node(&self, id: taffy::NodeId) -> &LayoutNode {
        self.tree.nodes.get(to_key(id)).expect("布局节点丢失")
    }

    #[inline(always)]
    fn node_mut(&mut self, id: taffy::NodeId) -> &mut LayoutNode {
        self.tree.nodes.get_mut(to_key(id)).expect("布局节点丢失")
    }

    fn resolve_calc(&self, handle: CalcHandle, basis: f32) -> f32 {
        calc::resolve_handle(
            handle,
            CalcEnv { basis, viewport: self.viewport, font_size: self.current_font_size.get(), root_font_size: self.root_font_size },
        )
    }

    fn compute_child(&mut self, node_id: taffy::NodeId, inputs: LayoutInput) -> LayoutOutput {
        if inputs.run_mode == RunMode::PerformHiddenLayout {
            self.node_mut(node_id).final_layout = Layout::with_order(0);
            return compute_hidden_layout(self, node_id);
        }

        let prev_font = self.current_font_size.get();
        let node_font = self.node(node_id).font_size;
        self.current_font_size.set(node_font);

        let result = compute_cached_layout(self, node_id, inputs, |view, id, inputs| {
            let (display_mode, has_children) = {
                let n = view.node(id);
                (n.style.display, !n.children.is_empty())
            };
            let mut output = match (display_mode, has_children) {
                (Display::None, _) => compute_hidden_layout(view, id),
                (Display::Flex, true) => compute_flexbox_layout(view, id, inputs),
                (Display::Grid, true) => compute_grid_layout(view, id, inputs),
                (_, false) => {
                    let (ctx, style, font_size) = {
                        let n = view.node(id);
                        (n.context, n.style.clone(), n.font_size)
                    };
                    let env_base = CalcEnv { basis: 0.0, viewport: view.viewport, font_size, root_font_size: view.root_font_size };
                    match ctx.and_then(|el_id| view.nodes.element_kind_mut(el_id)) {
                        Some(kind) => {
                            if let Some(count) = view.measured.as_deref_mut() {
                                *count += 1;
                            }
                            measure_kind(&mut **kind, inputs, &style, view.text, env_base)
                        }
                        None => {
                            let mut out = compute_leaf_layout(
                                inputs,
                                &style,
                                |h, basis| calc::resolve_handle(h, CalcEnv { basis, ..env_base }),
                                |known, _| Size { width: known.width.unwrap_or(0.0).max(0.0), height: known.height.unwrap_or(0.0).max(0.0) },
                            );
                            // 容器刚失去最后一个子元素时按叶子布局：提供空定位区域以清理已移除的绝对定位子孙
                            out.oof_positioning_area = Some(taffy::OofPositioningArea { size: out.size, offset: taffy::Point::ZERO });
                            out
                        }
                    }
                }
            };
            if inputs.run_mode == RunMode::PerformLayout {
                compute_oof_layout(view, id, &mut output);
            }
            output
        });

        self.current_font_size.set(prev_font);
        result
    }
}

impl TraversePartialTree for TreeView<'_, '_> {
    type ChildIter<'c>
        = std::iter::Copied<std::slice::Iter<'c, taffy::NodeId>>
    where
        Self: 'c;

    fn child_ids(&self, parent_node_id: taffy::NodeId) -> Self::ChildIter<'_> {
        self.node(parent_node_id).children.iter().copied()
    }

    fn child_count(&self, parent_node_id: taffy::NodeId) -> usize {
        self.node(parent_node_id).children.len()
    }

    fn get_child_id(&self, parent_node_id: taffy::NodeId, child_index: usize) -> taffy::NodeId {
        self.node(parent_node_id).children[child_index]
    }
}

impl TraverseTree for TreeView<'_, '_> {}

impl LayoutPartialTree for TreeView<'_, '_> {
    type CoreContainerStyle<'c>
        = &'c Style
    where
        Self: 'c;
    type CustomIdent = String;

    fn get_core_container_style(&self, node_id: taffy::NodeId) -> Self::CoreContainerStyle<'_> {
        &self.node(node_id).style
    }

    fn set_unrounded_layout(&mut self, node_id: taffy::NodeId, layout: &Layout) {
        self.node_mut(node_id).unrounded_layout = *layout;
    }

    fn resolve_calc_value(&self, val: CalcHandle, basis: f32) -> f32 {
        self.resolve_calc(val, basis)
    }

    fn compute_child_layout(&mut self, node_id: taffy::NodeId, inputs: LayoutInput) -> LayoutOutput {
        self.compute_child(node_id, inputs)
    }
}

impl LayoutContainingBlock for TreeView<'_, '_> {
    type OofItemStyle<'c>
        = &'c Style
    where
        Self: 'c;

    fn get_oof_item_style(&self, node_id: taffy::NodeId) -> Self::OofItemStyle<'_> {
        &self.node(node_id).style
    }

    fn clear_hoisted_children(&mut self, node_id: taffy::NodeId) {
        self.node_mut(node_id).hoisted_children.clear();
    }

    fn add_hoisted_children(&mut self, node_id: taffy::NodeId, hoisted: &[taffy::NodeId]) {
        self.node_mut(node_id).hoisted_children.extend_from_slice(hoisted);
    }

    fn get_detailed_layout_info(&self, node_id: taffy::NodeId) -> &DetailedLayoutInfo {
        &self.node(node_id).detailed_layout_info
    }
}

impl CacheTree for TreeView<'_, '_> {
    fn cache_get(&self, node_id: taffy::NodeId, input: &LayoutInput) -> Option<LayoutOutput> {
        self.node(node_id).cache.get(input)
    }

    fn cache_store(&mut self, node_id: taffy::NodeId, input: &LayoutInput, layout_output: LayoutOutput) {
        self.node_mut(node_id).cache.store(input, layout_output);
    }

    fn cache_clear(&mut self, node_id: taffy::NodeId) {
        self.node_mut(node_id).cache.clear();
    }
}

impl LayoutFlexboxContainer for TreeView<'_, '_> {
    type FlexboxContainerStyle<'c>
        = &'c Style
    where
        Self: 'c;
    type FlexboxItemStyle<'c>
        = &'c Style
    where
        Self: 'c;

    fn get_flexbox_container_style(&self, node_id: taffy::NodeId) -> Self::FlexboxContainerStyle<'_> {
        &self.node(node_id).style
    }

    fn get_flexbox_child_style(&self, child_node_id: taffy::NodeId) -> Self::FlexboxItemStyle<'_> {
        &self.node(child_node_id).style
    }
}

impl LayoutGridContainer for TreeView<'_, '_> {
    type GridContainerStyle<'c>
        = &'c Style
    where
        Self: 'c;
    type GridItemStyle<'c>
        = &'c Style
    where
        Self: 'c;

    fn get_grid_container_style(&self, node_id: taffy::NodeId) -> Self::GridContainerStyle<'_> {
        &self.node(node_id).style
    }

    fn get_grid_child_style(&self, child_node_id: taffy::NodeId) -> Self::GridItemStyle<'_> {
        &self.node(child_node_id).style
    }

    fn set_detailed_grid_info(&mut self, node_id: taffy::NodeId, detailed_grid_info: DetailedGridInfo) {
        self.node_mut(node_id).detailed_layout_info = DetailedLayoutInfo::Grid(Box::new(detailed_grid_info));
    }
}

impl RoundTree for TreeView<'_, '_> {
    fn get_unrounded_layout(&self, node: taffy::NodeId) -> Layout {
        self.node(node).unrounded_layout
    }

    fn set_final_layout(&mut self, node_id: taffy::NodeId, layout: &Layout) {
        self.node_mut(node_id).final_layout = *layout;
    }

    fn is_out_of_flow(&self, node_id: taffy::NodeId) -> bool {
        let node = self.node(node_id);
        node.style.position.is_out_of_flow() && node.style.display != Display::None
    }

    fn hoisted_child_count(&self, node_id: taffy::NodeId) -> usize {
        self.node(node_id).hoisted_children.len()
    }

    fn get_hoisted_child_id(&self, node_id: taffy::NodeId, index: usize) -> taffy::NodeId {
        self.node(node_id).hoisted_children[index]
    }
}

/// 布局 `root` 这一棵（只重算标脏的部分）
fn compute_from(
    tree: &mut LayoutTree,
    root: taffy::NodeId,
    space: Size<AvailableSpace>,
    viewport: [f32; 2],
    root_font_size: f32,
    text: &mut TextSystem,
    nodes: &mut NodeStore,
    measured: Option<&mut u32>,
) {
    let mut view = TreeView {
        tree,
        viewport,
        root_font_size,
        current_font_size: Cell::new(root_font_size),
        text,
        nodes,
        measured,
    };
    compute_root_layout(&mut view, root, space);
    round_layout(&mut view, root);
}

/// 种类量叶子：大小是内容区的，基线相对内容区顶部（这里加上上内边距和上边框报给布局）
fn measure_kind(kind: &mut dyn ElementKind, inputs: LayoutInput, style: &Style, text: &mut TextSystem, env_base: CalcEnv) -> LayoutOutput {
    let resolve = |h, basis| calc::resolve_handle(h, CalcEnv { basis, ..env_base });
    let mut output = compute_leaf_layout(inputs, style, resolve, |known, available| {
        let mut cx = MeasureContext { text };
        let [width, height] = kind.measure(&mut cx, [known.width, known.height], [Space::from_layout(available.width), Space::from_layout(available.height)]);
        Size { width: width.max(0.0), height: height.max(0.0) }
    });
    // 自己滚的叶子（多行输入框）在 ContentSize 测量阶段也要遵守自身 max_size
    if inputs.sizing_mode == taffy::SizingMode::ContentSize {
        if style.overflow.x.is_scroll_container()
            && let Some(max_w) = style.max_size.width.maybe_resolve(inputs.parent_size.width, resolve)
        {
            output.size.width = output.size.width.min(max_w);
        }
        if style.overflow.y.is_scroll_container()
            && let Some(max_h) = style.max_size.height.maybe_resolve(inputs.parent_size.height, resolve)
        {
            output.size.height = output.size.height.min(max_h);
        }
    }
    if let Some((first, last)) = kind.baselines() {
        let parent_width = inputs.parent_size.width;
        let top = style.padding.top.resolve_or_zero(parent_width, resolve) + style.border.top.resolve_or_zero(parent_width, resolve);
        output.baselines = Baselines { first: Some(top + first), last: Some(top + last) };
    }
    output
}
