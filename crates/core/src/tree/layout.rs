//! 布局状态：布局树（每个元素一个布局节点）、内部根节点和窗口大小、布局和文字样式的脏标记、窗口大小的信号。
//!
//! 内容（文字、输入框……）存在元素树的节点上，布局节点只记着它属于哪个元素节点（带内容的才记），
//! 量叶子时按它找到内容；同时在节点上保存对视口/字号的 `calc(...)` 依赖标记与继承字号，
//! 供布局求解阶段通过 `resolve_calc_value` 按实时父尺寸、视口大小与继承字号精确求值混合长度。
//!
//! 字段私有：别的模块通过方法读布局结果、改样式、标记要重新布局。真正量文字、排版的 [`LayoutState::compute`]
//! 也在这里，它要文字系统和节点（内容在节点上）。

mod cache;
mod constraints;
mod grid;
mod leaf;
#[cfg(feature = "inspect")]
mod flex_trace;
mod native;
mod linear;
mod rounding;
mod styles;
use cache::Cache;

use std::cell::Cell;

use arena::Arena;
use crate::layout_types::style::CalcHandle;
use crate::layout_types::LayoutKey;
use crate::layout_types::{
    AvailableSpace, Baselines, Dimension, Display, FlexDirection, Layout, LayoutInput, LayoutOutput, Position, RunMode, Size, Style,
};
use native::{compute_hidden_layout, compute_root_layout};

use super::node::NodeStore;
use super::NodeId;
use crate::property::PropId;
use crate::calc::{self, CalcDeps, CalcEnv};
use crate::kinds::{AvailableSpace as Space, ElementKind, MeasureContext};
use crate::responsive::WindowMetrics;
use crate::text::TextSystem;

// 过渡和时间线各占八位。每个维度、内边和间距轴独立登记，
// 交还时间线的一条边时不能提前关闭同一轴上其他属性的子像素布局。
const X: u8 = 1;
const Y: u8 = 2;

fn motion_axes(bits: u16) -> u8 {
    let properties = (bits | (bits >> 8)) as u8;
    // 宽高、左上、右下、间距依次成对，偶数位是横轴，奇数位是纵轴。
    let horizontal = properties & 0b0101_0101 != 0;
    let vertical = properties & 0b1010_1010 != 0;
    (u8::from(horizontal) * X) | (u8::from(vertical) * Y)
}

struct LayoutNode {
    #[cfg(feature = "inspect")]
    simplified: bool,
    scroll_x_holder: bool,
    style: styles::Shared,
    unrounded_layout: Layout,
    final_layout: Layout,
    rounded_at: Option<rounding::Stamp>,
    motion: u16,
    // 主轴上子项尺寸变化也会推动兄弟节点。仅在子项或动画声明变化时重算。
    child_motion: Option<u8>,
    cache: Cache,
    linear_children: linear::Children,
    children: aureole_inline::InlineVec<crate::layout_types::NodeId, 2>,
    parent: Option<crate::layout_types::NodeId>,
    context: Option<NodeId>,
    /// 本节点样式中 `calc(...)` 对视口/字号的依赖，窗口缩放或字号继承变动时精准标脏
    calc_deps: CalcDeps,
    /// 本节点最近一次文字样式继承算出的字号（`em` 参照值）
    font_size: f32,
}

impl LayoutNode {
    fn place(&mut self, layout: Layout) {
        if self.unrounded_layout != layout {
            self.rounded_at = None;
            self.unrounded_layout = layout;
        }
    }

    fn new(style: styles::Shared, calc_deps: CalcDeps) -> Self {
        Self {
            style,
            unrounded_layout: Layout::new(),
            final_layout: Layout::new(),
            rounded_at: None,
            motion: 0,
            child_motion: Some(0),
            cache: Cache::new(),
            linear_children: linear::Children::Unknown,
            children: Default::default(),
            parent: None,
            context: None,
            calc_deps,
            #[cfg(feature = "inspect")]
            simplified: false,
            scroll_x_holder: false,
            font_size: 14.0,
        }
    }
}

struct LayoutTree {
    subgrids: std::collections::HashMap<LayoutKey, [Option<grid::subgrid::Inherited>; 2]>,
    #[cfg(feature = "inspect")]
    trace: flex_trace::Trace,
    styles: styles::Pool,
    initial: styles::Shared,
    measurements: cache::Measurements,
    linear_layouts: usize,
    grid_layouts: usize,
    grid_cache_hits: usize,
    grid_track_measures: usize,
    flex_local_layouts: usize,
    wrap_cache_hits: usize,
    flex_reused_items: usize,
    reused_grid_cells: usize,
    grid_line_hits: usize,
    watch_geometry: Option<LayoutKey>,
    grid_single_updates: usize,
    simple_layouts: usize,
    nodes: Arena<LayoutKey, LayoutNode>,
    /// 含 `vw`/`vh` 计算的布局节点集合（仅窗口尺寸变化时标脏，无 `calc` 时保持空）
    viewport_calc_nodes: Vec<crate::layout_types::NodeId>,
    // 仅普通叶子的宽高发生变化时，等约束求解结束再判断是否需要重画。
    redraw: bool,
}

impl LayoutTree {
    fn new() -> Self {
        let mut styles = styles::Pool::default();
        let initial = styles.intern(Style {
            display: Display::Flex,
            position: Position::Relative,
            ..Style::DEFAULT
        });
        Self {
            #[cfg(feature = "inspect")]
            trace: flex_trace::Trace::default(),
            nodes: Arena::new(),
            initial,
            styles,
            subgrids: Default::default(),
            measurements: cache::Measurements::default(),
            linear_layouts: 0,
            grid_layouts: 0,
            grid_cache_hits: 0,
            grid_track_measures: 0,
            flex_local_layouts: 0,
            wrap_cache_hits: 0,
            flex_reused_items: 0,
            reused_grid_cells: 0,
            grid_line_hits: 0,
            watch_geometry: None,
            grid_single_updates: 0,
            simple_layouts: 0,
            redraw: true,
            viewport_calc_nodes: Vec::new(),
        }
    }

    fn new_leaf(&mut self, style: Style) -> crate::layout_types::NodeId {
        let deps = calc::deps_of_style(&style);
        let node = LayoutNode::new(self.styles.intern(style), deps);
        let has_vp = node.calc_deps.viewport;
        let id = self.nodes.insert(node);
        if has_vp {
            self.viewport_calc_nodes.push(id);
        }
        id
    }

    fn set_context(&mut self, id: crate::layout_types::NodeId, ctx: Option<NodeId>) {
        if let Some(node) = self.nodes.get_mut(id) {
            node.context = ctx;
            if node.parent.is_some() {
                self.mark_dirty(id);
            }
        }
    }

    fn remove(&mut self, id: crate::layout_types::NodeId) {
        let Some(node) = self.nodes.remove(id) else { return };
        if !self.subgrids.is_empty() { self.subgrids.remove(&id); }
        self.measurements.release(node.cache);
        if let Some(parent) = node.parent
            && let Some(p) = self.nodes.get_mut(parent)
        {
            p.children.retain(|&c| c != id);
            p.linear_children = linear::Children::Unknown;
            if node.motion != 0 && p.child_motion != Some(0) {
                p.child_motion = None;
            }
            self.mark_dirty(parent);
        }
        for child in node.children {
            if let Some(c) = self.nodes.get_mut(child)
                && c.parent == Some(id)
            {
                c.parent = None;
            }
        }
        if node.calc_deps.viewport {
            self.viewport_calc_nodes.retain(|&n| n != id);
        }
    }

    fn set_children(&mut self, parent: crate::layout_types::NodeId, children: &[crate::layout_types::NodeId]) {
        if children.is_empty() && self.nodes.get(parent).is_some_and(|n| n.children.is_empty()) {
            return;
        }
        let mut old = match self.nodes.get_mut(parent) {
            Some(p) => std::mem::take(&mut p.children),
            None => return,
        };
        for &old_c in &old {
            if let Some(c) = self.nodes.get_mut(old_c)
                && c.parent == Some(parent)
            {
                c.parent = None;
            }
        }
        for &c_id in children {
            if let Some(c) = self.nodes.get_mut(c_id) {
                c.parent = Some(parent);
            }
        }
        if let Some(p) = self.nodes.get_mut(parent) {
            old.clear();
            old.reserve_exact(children.len());
            old.extend_from_slice(children);
            p.children = old;
            p.linear_children = linear::Children::Unknown;
            p.child_motion = None;
        }
        self.mark_dirty(parent);
    }

    fn add_child(&mut self, parent: crate::layout_types::NodeId, child: crate::layout_types::NodeId) {
        if let Some(c) = self.nodes.get_mut(child) {
            c.parent = Some(parent);
        }
        if let Some(p) = self.nodes.get_mut(parent) {
            p.children.push(child);
            p.linear_children = linear::Children::Unknown;
        }
        self.mark_dirty(parent);
    }

    fn mark_dirty(&mut self, id: crate::layout_types::NodeId) {
        self.dirty_chain(id,false);
    }

    fn dirty_chain(&mut self, id: LayoutKey, content: bool) {
        let (parent, order) = if content {
            self.nodes
                .get(id)
                .map_or((None, 0), |n| (n.parent, n.unrounded_layout.order as usize))
        } else {
            (None, 0)
        };
        let mut cursor = Some(id);
        let mut below = None;
        while let Some(cur) = cursor {
            let stable = if self
                .nodes
                .get(cur)
                .is_some_and(|n| matches!(n.linear_children, linear::Children::Stack(_)))
            {
                below.is_some_and(|child| linear::flex::stack::unchanged(&self.nodes[child]))
            } else {
                false
            };
            let previous = below.map(|child| self.nodes[child].unrounded_layout.order as usize);
            let Some(node) = self.nodes.get_mut(cur) else {
                break;
            };
            below = Some(cur);
            // 自身改间距或方向不会改变子项尺寸。子项变化则在缓存截断前失效。
            if cur == id {
                if let linear::Children::Grid(cache) = &mut node.linear_children {
                    cache.invalidate();
                }
            } else if let linear::Children::Wrap(cache) = &mut node.linear_children {
                if !cache.mark(previous.expect("子项顺序")) {
                    node.linear_children = linear::Children::Unknown;
                }
            } else if let linear::Children::Stack(summary) = &mut node.linear_children
                && stable
            {
                summary.mark(previous.expect("子项顺序"));
            } else if let linear::Children::Grid(cache) = &mut node.linear_children
                && cache.placed
                && Some(cur) == parent
            {
                cache.content_changed(id, order);
            } else {
                node.linear_children = linear::Children::Unknown;
            }
            node.rounded_at = None;
            if node.cache.is_empty() && cur != id {
                break;
            }
            node.cache.clear();
            cursor = node.parent;
        }
    }

    fn set_style(&mut self, id: crate::layout_types::NodeId, style: Style) {
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        let position_changed = node.style.grid != style.grid || node.style.position != style.position;
        let changed_flow = node.motion != 0
            && (node.style.position != style.position || node.style.display != style.display);
        let old_vp = node.calc_deps.viewport;
        let new_deps = calc::deps_of_style(&style);
        if matches!(
            node.linear_children,
            linear::Children::Row { .. } | linear::Children::Wrap(_) | linear::Children::Stack(_)
        ) && (style.flex_wrap != node.style.flex_wrap
            || style.align_items != node.style.align_items
            || style.padding != node.style.padding
            || style.display != node.style.display
            || style.flex_direction != node.style.flex_direction)
        {
            node.linear_children = linear::Children::Unknown;
        }
        if matches!(node.linear_children, linear::Children::Grid(_))
            && (style.display != node.style.display
                || style.grid != node.style.grid
                || style.align_items != node.style.align_items
                || style.justify_items != node.style.justify_items)
        {
            node.linear_children = linear::Children::Unknown;
        }
        if let linear::Children::Stack(summary) = &mut node.linear_children {
            summary.all();
        }
        node.style = self.styles.intern(style);
        node.calc_deps = new_deps;
        let parent = node.parent;
        if position_changed && let Some(p) = parent.and_then(|p| self.nodes.get_mut(p))
            && matches!(p.linear_children, linear::Children::Grid(_))
        {
            p.linear_children = linear::Children::Unknown;
        }
        if changed_flow
            && let Some(parent) = parent
            && let Some(p) = self.nodes.get_mut(parent)
            && p.parent.is_some()
        {
            p.child_motion = None;
        }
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
        let ids: Vec<crate::layout_types::NodeId> = self.viewport_calc_nodes.clone();
        for id in ids {
            if matches!(self.nodes[id].linear_children, linear::Children::Grid(_)) {
                self.nodes[id].linear_children = linear::Children::Unknown;
            }
            self.mark_dirty(id);
        }
    }
}

pub(super) struct LayoutState {
    tree: LayoutTree,
    /// 内部根节点，大小等于窗口；用户的根元素挂在它下面
    root: crate::layout_types::NodeId,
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
    label: Option<NodeId>,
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

impl crate::host::WindowTree {
    /// 丢弃本窗口的布局、测量和取整缓存，下一帧完整排版。用于对照增量结果，
    /// 保留控件、滚动位置、虚拟列表的可见区和动画进度。
    pub fn clear_layout_cache(&self) {
        let mut host = self.0.borrow_mut();
        host.text.clear_labels();
        let layout = &mut host.layout;
        let tree = &mut layout.tree;
        for id in tree.nodes.keys().collect::<Vec<_>>() {
            let node = &mut tree.nodes[id];
            node.cache = Cache::new();
            node.linear_children = linear::Children::Unknown;
            node.rounded_at = None;
        }
        tree.measurements = cache::Measurements::default();
        layout.invalidate();
    }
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
            label: None,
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
        self.tree.redraw = true;
        self.viewport_dirty = true;
        self.viewport_write = true;
        #[cfg(feature = "inspect")]
        self.causes.note(None, super::inspect::Why::Viewport);
    }

    pub(super) fn scale_changed(&mut self) {
        self.viewport_write = true;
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
    pub(super) fn set_font_size(&mut self, node: crate::layout_types::NodeId, font_size: f32, root_font_size: f32) {
        let root_changed = (self.root_font_size - root_font_size).abs() > f32::EPSILON;
        self.root_font_size = root_font_size;
        let Some(entry) = self.tree.nodes.get_mut(node) else { return };
        let own_changed = (entry.font_size - font_size).abs() > f32::EPSILON;
        entry.font_size = font_size;
        if entry.calc_deps.font && (own_changed || root_changed) {
            if matches!(entry.linear_children, linear::Children::Grid(_)) {
                entry.linear_children = linear::Children::Unknown;
            }
            self.tree.mark_dirty(node);
            self.tree.redraw = true;
            self.tree.watch_geometry = None;
            self.label = None;
            self.dirty = true;
        }
    }

    // ---- 布局节点 ----

    pub(super) fn reserve_batch(&mut self, additional: usize) {
        self.tree.nodes.reserve_batch(additional);
    }

    /// 建一个布局节点
    pub(super) fn new_node(&mut self) -> crate::layout_types::NodeId {
        // 静态批次共用初始样式。初始值不含计算表达式，不必逐节点重复扫描。
        self.tree.nodes.insert(LayoutNode::new(
            self.tree.initial.share(),
            CalcDeps::default(),
        ))
    }

    /// 带内容的元素：布局节点记着它的节点，量叶子时按它找到内容
    pub(super) fn set_measured(&mut self, node: crate::layout_types::NodeId, id: NodeId) {
        self.tree.set_context(node, Some(id));
    }

    pub(super) fn remove(&mut self, node: crate::layout_types::NodeId) {
        self.tree.remove(node);
    }

    pub(super) fn set_children(&mut self, node: crate::layout_types::NodeId, children: &[crate::layout_types::NodeId]) {
        self.tree.set_children(node, children);
        #[cfg(feature = "inspect")]
        self.causes.note(Some(node), super::inspect::Why::Children);
    }

    /// 用户的根元素、浮层挂到内部根节点下面
    pub(super) fn add_root(&mut self, node: crate::layout_types::NodeId) {
        self.tree.add_child(self.root, node);
    }

    pub(super) fn parent(&self, node: crate::layout_types::NodeId) -> Option<crate::layout_types::NodeId> {
        self.tree.nodes.get(node).and_then(|n| n.parent)
    }

    /// 最近一次布局的结果（相对父元素的位置、大小、内边距、边框）
    #[inline]
    pub(super) fn get(&self, node: crate::layout_types::NodeId) -> &Layout {
        &self.tree.nodes.get(node).expect("布局节点丢失").final_layout
    }

    /// 同 [`Self::get`]，布局节点不在时是 `None`
    #[inline]
    pub(super) fn try_get(&self, node: crate::layout_types::NodeId) -> Option<&Layout> {
        self.tree.nodes.get(node).map(|n| &n.final_layout)
    }

    /// 由相对长度切换到像素或退场时，从最近一次布局的实际间距开始。
    pub(super) fn spacing_px(&self, node: crate::layout_types::NodeId, property: PropId) -> f32 {
        let entry = self.tree.nodes.get(node).expect("布局节点丢失");
        let layout = &entry.final_layout;
        let (gap, basis) = match property {
            PropId::PADDING_LEFT => return layout.padding.left,
            PropId::PADDING_RIGHT => return layout.padding.right,
            PropId::PADDING_TOP => return layout.padding.top,
            PropId::PADDING_BOTTOM => return layout.padding.bottom,
            PropId::GAP_X => (entry.style.gap.width, layout.content_box_width()),
            PropId::GAP_Y => (entry.style.gap.height, layout.content_box_height()),
            _ => unreachable!("间距属性必须先按边或轴展开"),
        };
        gap.resolve_or_zero(Some(basis.max(0.)), |handle, basis| {
            calc::resolve_handle(handle, CalcEnv { basis, viewport: self.viewport, font_size: entry.font_size, root_font_size: self.root_font_size })
        })
    }

    #[cfg(feature = "inspect")]
    pub(super) fn simplified(&self, node: crate::layout_types::NodeId) -> bool {
        self.tree.nodes.get(node).is_some_and(|node| node.simplified)
    }

    pub(super) fn sticky_length(&self, node: crate::layout_types::NodeId, length: crate::Length, basis: f32) -> Option<f32> {
        let font_size = self.tree.nodes[node].font_size;
        length.lpa().maybe_resolve(Some(basis), |h, basis| calc::resolve_handle(h, CalcEnv {
            basis, font_size, viewport: self.viewport, root_font_size: self.root_font_size,
        })).filter(|v| v.is_finite())
    }

    pub(super) fn style(&self, node: crate::layout_types::NodeId) -> &Style {
        &self.tree.nodes.get(node).expect("布局节点丢失").style
    }

    /// 同 [`Self::style`]，布局节点不在时是 `None`
    pub(super) fn try_style(&self, node: crate::layout_types::NodeId) -> Option<&Style> {
        self.tree.nodes.get(node).map(|n| &*n.style)
    }

    /// 标记横向滚动视口的零宽托架：RTL 镜像时托架本身停在视口起点，内部内容按视口内宽与实际内容宽取大值对齐
    pub(super) fn set_scroll_x_holder(&mut self, node: crate::layout_types::NodeId) {
        if let Some(entry) = self.tree.nodes.get_mut(node) {
            entry.scroll_x_holder = true;
            entry.rounded_at = None;
        }
    }

    /// 登记会变的布局轴。外部根节点下的独立浮层不互相影响。
    pub(super) fn motion(&mut self, id: crate::layout_types::NodeId, prop: PropId, timeline: bool, enable: bool) {
        let bit: u16 = match prop {
            PropId::WIDTH => 1,
            PropId::HEIGHT => 2,
            PropId::PADDING_LEFT => 4,
            PropId::PADDING_TOP => 8,
            PropId::PADDING_RIGHT => 16,
            PropId::PADDING_BOTTOM => 32,
            PropId::GAP_X => 64,
            PropId::GAP_Y => 128,
            _ => return,
        } << if timeline { 8 } else { 0 };
        let Some(node) = self.tree.nodes.get_mut(id) else { return };
        let before = motion_axes(node.motion);
        if enable { node.motion |= bit; } else { node.motion &= !bit; }
        if before != motion_axes(node.motion) {
            if let Some(parent) = node.parent && parent != self.root {
                self.tree.nodes[parent].child_motion = None;
            }
            // 动画轴变化不一定造成尺寸变化，但会改变自己与同级节点的取整方式。
            let mut cursor = Some(id);
            while let Some(current) = cursor {
                let node = &mut self.tree.nodes[current];
                node.rounded_at = None;
                cursor = node.parent;
            }
            self.tree.redraw = true;
            self.tree.watch_geometry = None;
            self.label = None;
            self.dirty = true;
        }
    }

    /// 像素到像素的宽高过渡不改变 calc 依赖，直接更新尺寸并沿用布局树的脏标记。
    pub(super) fn set_pixels(&mut self, id: crate::layout_types::NodeId, height: bool, value: Dimension) {
        let size = self.tree.nodes[id].style.size;
        let field = if height { size.height } else { size.width };
        if field == value {
            return;
        }
        if field.tag() != value.tag() {
            self.update_style(id, |s| {
                if height { s.size.height = value; } else { s.size.width = value; }
            });
            return;
        }
        let size = &mut self.tree.nodes[id].style.size;
        if height { size.height = value; } else { size.width = value; }
        let node = &self.tree.nodes[id];
        self.tree.redraw |= node.context.is_some() || !node.children.is_empty() || node.motion == 0;
        self.tree.mark_dirty(id);
        self.tree.watch_geometry = None;
        self.label = None;
        self.dirty = true;
        #[cfg(feature = "inspect")]
        self.causes.note(Some(id), super::inspect::Why::Style);
    }

    /// 改样式，真的变了才要重新布局
    pub(super) fn update_style(&mut self, node: crate::layout_types::NodeId, f: impl FnOnce(&mut Style)) {
        let current = self.style(node);
        let mut style = current.clone();
        f(&mut style);
        if &style != current {
            self.tree.set_style(node, style);
            self.tree.redraw = true;
            self.tree.watch_geometry = None;
            self.label = None;
            self.dirty = true;
            #[cfg(feature = "inspect")]
            self.causes.note(Some(node), super::inspect::Why::Style);
        }
    }

    // 只合并同一个普通文字节点的连续写入。其他标脏路径均会清掉候选。
    pub(super) fn mark_label(&mut self, node: LayoutKey, id: NodeId) {
        let single = !self.dirty || self.label == Some(id);
        self.mark_dirty(node);
        self.label = single.then_some(id);
    }

    pub(super) fn watch_geometry(&mut self, root: LayoutKey) -> Option<super::retained::Update> {
        use super::retained::Update;
        let update =
            if self.viewport_dirty && !self.dirty && self.tree.viewport_calc_nodes.is_empty() {
                Update::Viewport
            } else if !self.viewport_dirty {
                Update::Label(self.label?)
            } else {
                return None;
            };
        self.tree.watch_geometry = Some(root);
        Some(update)
    }

    pub(super) fn geometry_unchanged(&mut self) -> bool {
        self.tree.watch_geometry.take().is_some()
    }

    /// 内容的大小变了（文字改了、输入框的行数变了……）：这个节点重新量，要重新布局
    pub(super) fn mark_dirty(&mut self, node: crate::layout_types::NodeId) {
        self.tree.dirty_chain(node,true);
        self.tree.redraw = true;
        self.tree.watch_geometry = None;
        self.label = None;
        self.dirty = true;
        #[cfg(feature = "inspect")]
        self.causes.note(Some(node), super::inspect::Why::Content);
    }

    // ---- 脏标记 ----

    /// 要重新布局
    pub(super) fn invalidate(&mut self) {
        self.tree.redraw = true;
        self.tree.watch_geometry = None;
        self.label = None;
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
    pub(super) fn laid_out(&mut self) -> bool {
        self.label = None;
        self.dirty = false;
        self.viewport_dirty = false;
        std::mem::take(&mut self.tree.redraw)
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

    pub(super) fn take_counts(&mut self, stats: &mut super::FrameStats) {
        let t = &mut self.tree;
        stats.linear_layouts = std::mem::take(&mut t.linear_layouts);
        stats.grid_layouts = std::mem::take(&mut t.grid_layouts);
        stats.grid_cache_hits = std::mem::take(&mut t.grid_cache_hits);
        stats.grid_track_measures = std::mem::take(&mut t.grid_track_measures);
        stats.reused_grid_cells = std::mem::take(&mut t.reused_grid_cells);
        stats.grid_line_hits = std::mem::take(&mut t.grid_line_hits);
        stats.grid_single_updates = std::mem::take(&mut t.grid_single_updates);
        stats.simple_layouts = std::mem::take(&mut t.simple_layouts);
        stats.flex_local_layouts = std::mem::take(&mut t.flex_local_layouts);
        stats.wrap_cache_hits = std::mem::take(&mut t.wrap_cache_hits);
        stats.flex_reused_items = std::mem::take(&mut t.flex_reused_items);
    }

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
    pub(super) fn compute_detached(&mut self, node: crate::layout_types::NodeId, width: Option<f32>, text: &mut TextSystem, nodes: &mut NodeStore) {
        let space = Size { width: width.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite), height: AvailableSpace::MaxContent };
        compute_from(&mut self.tree, node, space, self.viewport, self.root_font_size, text, nodes, None);
    }

    /// 这个节点的布局结果过时了（自己或子孙标了脏）
    pub(super) fn is_stale(&self, node: crate::layout_types::NodeId) -> bool {
        self.tree.nodes.get(node).is_none_or(|n| n.cache.is_empty())
    }
}

// ---- 布局树视图与实时 calc 求值 ----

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
    fn node(&self, id: crate::layout_types::NodeId) -> &LayoutNode {
        self.tree.nodes.get(id).expect("布局节点丢失")
    }

    #[inline(always)]
    fn node_mut(&mut self, id: crate::layout_types::NodeId) -> &mut LayoutNode {
        self.tree.nodes.get_mut(id).expect("布局节点丢失")
    }

    fn finish_geometry(&mut self, node_id: crate::layout_types::NodeId, layout: &Layout, axes: u8, x: f32) {
        // 按父先子后的顺序写最终布局。子节点在同一帧一起接管时间线时，
        // 每个容器只扫描一次；绝对定位和隐藏的子项不会推动兄弟元素。
        if self.node(node_id).child_motion.is_none() {
            let axes = self.node(node_id).children.iter().fold(0, |axes, &child| {
                let c = self.node(child);
                if c.motion != 0 && !c.style.position.is_out_of_flow() && c.style.display != Display::None {
                    axes | motion_axes(c.motion)
                } else {
                    axes
                }
            });
            self.node_mut(node_id).child_motion = Some(axes);
        }
        let node = self.node(node_id);
        let mut result = *layout;
        // 只取求解后的尺寸和位置，不把动画的请求值直接当作最终尺寸。
        // 这样最小/最大尺寸、伸缩、网格和百分比约束仍然有效。
        let raw = &node.unrounded_layout;
        if axes & X != 0 {
            result.location.x = x;
            result.size.width = raw.size.width;
            result.padding.left = raw.padding.left;
            result.padding.right = raw.padding.right;
        }
        if axes & Y != 0 {
            result.location.y = raw.location.y;
            result.size.height = raw.size.height;
            result.padding.top = raw.padding.top;
            result.padding.bottom = raw.padding.bottom;
        }
        // 只在核对局部绘制候选时比较。透明根容器可改变外框，子树位置、
        // 尺寸和内容区必须逐项一致。溢出仍照常写回布局树。
        if let Some(root) = self.tree.watch_geometry
            && node.parent.is_some()
            && (result.location != node.final_layout.location
                || (node_id != root
                    && (result.size != node.final_layout.size
                        || result.padding != node.final_layout.padding)))
        {
            self.tree.watch_geometry = None;
        }
        let node = self.node(node_id);
        // 已有其他脏因时不逐项比较。整棵树的最终几何都相同时才复用显示列表。
        if self.tree.redraw || result != node.final_layout {
            self.tree.redraw = true;
            self.node_mut(node_id).final_layout = result;
        }
    }

    fn rounding_axes(&self, node_id: crate::layout_types::NodeId) -> u8 {
        let node = self.node(node_id);
        let mut axes = motion_axes(node.motion);
        if let Some(parent) = node.parent {
            let parent = self.node(parent);
            axes |= motion_axes(parent.motion);
            if parent.child_motion.unwrap_or(0) != 0 && !node.style.position.is_out_of_flow() {
                let flow = match parent.style.display {
                    Display::Grid => X | Y,
                    Display::Flex if parent.style.flex_direction == FlexDirection::Row => X,
                    _ => Y,
                };
                axes |= parent.child_motion.unwrap_or(0) & flow;
            }
        }
        axes
    }

    fn resolve_calc(&self, handle: CalcHandle, basis: f32) -> f32 {
        calc::resolve_handle(
            handle,
            CalcEnv { basis, viewport: self.viewport, font_size: self.current_font_size.get(), root_font_size: self.root_font_size },
        )
    }

    fn compute_child(&mut self, node_id: crate::layout_types::NodeId, inputs: LayoutInput) -> LayoutOutput {
        if inputs.run_mode == RunMode::PerformHiddenLayout {
            self.node_mut(node_id).rounded_at = None;
            self.node_mut(node_id).final_layout = Layout::with_order(0);
            return compute_hidden_layout(self, node_id);
        }

        if let Some(hit) = self.node(node_id).cache.get(&self.tree.measurements, &inputs) {
            return hit;
        }
        let prev_font = self.current_font_size.replace(self.node(node_id).font_size);
        let result = self.solve_uncached(node_id, inputs);
        self.current_font_size.set(prev_font);
        self.tree.nodes[node_id].cache.store(&mut self.tree.measurements, &inputs, result);
        result
    }

    fn solve_uncached(&mut self, id: crate::layout_types::NodeId, inputs: LayoutInput) -> LayoutOutput {
        let view = self;
        if inputs.run_mode == RunMode::PerformLayout {
            #[cfg(feature = "inspect")]
            { view.tree.trace.begin(id); view.node_mut(id).simplified = false; }
            view.node_mut(id).rounded_at = None;
        }
        let (display_mode, has_children) = {
            let n = view.node(id);
            (n.style.display, !n.children.is_empty())
        };
        match (display_mode, has_children) {
            (Display::None, _) => compute_hidden_layout(view, id),
            (Display::Flex, true) => {
                let result = linear::solve(view, id, inputs);
                if inputs.run_mode == RunMode::PerformLayout {
                    if result.is_some() {
                        view.tree.linear_layouts += 1;
                    } else {
                        // 通用路径会覆写子项的放置结果，旧行的尺寸不可再复用。
                        if matches!(
                            view.node(id).linear_children,
                            linear::Children::Row { .. }
                                | linear::Children::Wrap(_)
                                | linear::Children::Stack(_)
                        ) {
                            view.node_mut(id).linear_children = linear::Children::General;
                        }
                        view.tree.simple_layouts += 1;
                        #[cfg(feature = "inspect")]
                        { view.node_mut(id).simplified = true; }
                    }
                }
                result.unwrap_or_else(|| native::fallback(view, id, inputs))
            }
            (Display::Grid, true) => {
                let result = grid::subgrid::solve(view, id, inputs);
                if inputs.run_mode == RunMode::PerformLayout {
                    if result.is_some() {
                        view.tree.grid_layouts += 1;
                    } else {
                        view.tree.simple_layouts += 1;
                        #[cfg(feature = "inspect")]
                        { view.node_mut(id).simplified = true; }
                    }
                }
                result.unwrap_or_else(|| native::fallback(view, id, inputs))
            }
            (_, false) => {
                let n = &view.tree.nodes[id];
                let (ctx, style, font_size) = (n.context, &*n.style, n.font_size);
                let env_base = CalcEnv { basis: 0.0, viewport: view.viewport, font_size, root_font_size: view.root_font_size };
                match ctx.and_then(|el_id| view.nodes.element_kind_mut(el_id)) {
                    Some(kind) => {
                        if let Some(count) = view.measured.as_deref_mut() {
                            *count += 1;
                        }
                        measure_kind(&mut **kind, inputs, style, view.text, env_base)
                    }
                    None => {
                        leaf::measure(
                            inputs,
                            style,
                            |h, basis| calc::resolve_handle(h, CalcEnv { basis, ..env_base }),
                            |known, _| Size { width: known.width.unwrap_or(0.0).max(0.0), height: known.height.unwrap_or(0.0).max(0.0) },
                        )
                    }
                }
            }
        }
    }
}

/// 布局 `root` 这一棵（只重算标脏的部分）
fn compute_from(
    tree: &mut LayoutTree,
    root: crate::layout_types::NodeId,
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
    rounding::apply(&mut view, root);
}

/// 种类量叶子：大小是内容区的，基线相对内容区顶部（这里加上上内边距和上边框报给布局）
fn measure_kind(kind: &mut dyn ElementKind, inputs: LayoutInput, style: &Style, text: &mut TextSystem, env_base: CalcEnv) -> LayoutOutput {
    let resolve = |h, basis| calc::resolve_handle(h, CalcEnv { basis, ..env_base });
    let mut output = leaf::measure(inputs, style, resolve, |known, available| {
        let mut cx = MeasureContext { text };
        let [width, height] = kind.measure(&mut cx, [known.width, known.height], [Space::from_layout(available.width), Space::from_layout(available.height)]);
        Size { width: width.max(0.0), height: height.max(0.0) }
    });
    // 自己滚的叶子（多行输入框）在 ContentSize 测量阶段也要遵守自身 max_size
    if inputs.sizing_mode == crate::layout_types::SizingMode::ContentSize {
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
        let top = style.padding.top.resolve_or_zero(parent_width, resolve);
        output.baselines = Baselines { first: Some(top + first), last: Some(top + last) };
    }
    output
}
