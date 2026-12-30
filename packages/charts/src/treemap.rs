//! 矩形树图视图（[`TreemapChart`]）与共享层级树模型（[`HierarchyNode`]）：
//! - Squarified 黄金纵横比递归切片排版，支持任意多层树结构；
//! - 父组顶栏标题 + 子块柔和圆角间隙 + `ColorScale::contrast_text` 自动高对比内字（小块自动隐藏文字防溢出）；
//! - 点击分组下钻聚焦 + 顶部内置简洁面包屑路径条一键返回上层/根层级；
//! - 120Hz 展开与悬停动效、无边框滑行浮卡、键盘导航与矢量 SVG 导出。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::palette as theme_palette;
use aureole::{
    Canvas, CanvasTextStyle, ElementMethods, Key, KeyEvent, NamedKey, PointerEvent, Rect, View,
    canvas, effect, memo, signal, untracked,
};

use crate::anim::{DrillAnim, brighten, ease_out_cubic, ease_out_quart};
use crate::color_scale::ColorScale;
use crate::export::SvgBuilder;
use crate::frame::{self, ChartFrame};
use crate::layout::PlotRect;
use crate::parts::ChartPalette;
use crate::scale::{format_compact_number, format_precise_number};
use crate::state::{ChartHover, ChartHoverItem, TreemapState};
use crate::tooltip::{TooltipViewFn, build_tooltip_layer};

/// 矩形树图自定义画布叠加层回调（第 3 层扩展接口）。
pub type TreemapOverlayDrawFn = Rc<dyn Fn(&mut Canvas, &TreemapLayout)>;

pub(crate) type HierarchySource = Rc<dyn Fn() -> Vec<HierarchyNode>>;
type TreemapClickFn = Rc<dyn Fn(&TreemapTile)>;

/// 层级树节点数据模型（由矩形树图 [`TreemapChart`] 与旭日图 [`crate::SunburstChart`] 共同复用）。
#[derive(Clone, Debug, PartialEq)]
pub struct HierarchyNode {
    /// 节点名称。
    pub name: String,
    /// 叶子节点数值（当 `children` 非空时自动以子节点汇总值为准，若子节点全为 0 则回退本字段）。
    pub value: f64,
    /// 下级子节点列表（空表示叶子节点）。
    pub children: Vec<HierarchyNode>,
    /// 可选显式颜色（`None` 时顶层按主题色板循环分配，子层沿父色 Oklab 和谐派生）。
    pub color: Option<Color>,
    /// 可选单位后缀（如 `"万"`、`"GB"`、`"人"`）。
    pub unit: String,
}

impl HierarchyNode {
    /// 创建叶子节点。
    pub fn new(name: impl Into<String>, value: f64) -> Self {
        Self {
            name: name.into(),
            value: if value.is_finite() { value.max(0.0) } else { 0.0 },
            children: Vec::new(),
            color: None,
            unit: String::new(),
        }
    }

    /// 创建包含子节点的分组节点（数值自动由子树求和）。
    pub fn group(name: impl Into<String>, children: impl IntoIterator<Item = HierarchyNode>) -> Self {
        Self {
            name: name.into(),
            value: 0.0,
            children: children.into_iter().collect(),
            color: None,
            unit: String::new(),
        }
    }

    /// 附加子节点列表。
    pub fn children(mut self, children: impl IntoIterator<Item = HierarchyNode>) -> Self {
        self.children = children.into_iter().collect();
        self
    }

    /// 指定节点显式颜色。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// 指定单位后缀（若子节点未单独设置单位，展示时自动继承父节点单位）。
    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = unit.into();
        self
    }

    /// 是否为叶子节点。
    #[inline]
    pub fn is_leaf(&self) -> bool {
        self.children.is_empty()
    }

    /// 迭代计算该节点及其子树的总数值。
    pub fn total_value(&self) -> f64 {
        let fallback = |v: f64| if v.is_finite() { v.max(0.0) } else { 0.0 };
        if self.children.is_empty() {
            return fallback(self.value);
        }
        // 使用显式栈做后序汇总，避免深层级树触发调用栈溢出
        let mut stack: Vec<(&HierarchyNode, usize, f64)> = vec![(self, 0, 0.0)];
        while let Some((node, next_child, acc)) = stack.pop() {
            if next_child < node.children.len() {
                let child = &node.children[next_child];
                stack.push((node, next_child + 1, acc));
                if child.children.is_empty() {
                    let leaf_val = fallback(child.value);
                    if let Some(parent) = stack.last_mut() {
                        parent.2 += leaf_val;
                    }
                } else {
                    stack.push((child, 0, 0.0));
                }
            } else {
                let val = if acc > 0.0 { acc } else { fallback(node.value) };
                if let Some(parent) = stack.last_mut() {
                    parent.2 += val;
                } else {
                    return val;
                }
            }
        }
        0.0
    }

    /// 沿索引路径查找后代节点。
    pub fn node_at(&self, path: &[usize]) -> Option<&Self> {
        let mut cur = self;
        for &idx in path {
            cur = cur.children.get(idx)?;
        }
        Some(cur)
    }
}

impl Drop for HierarchyNode {
    fn drop(&mut self) {
        if self.children.is_empty() {
            return;
        }
        // 使用显式栈迭代释放子树，避免深层级树在析构时触发调用栈溢出
        let mut stack = std::mem::take(&mut self.children);
        while let Some(mut node) = stack.pop() {
            stack.append(&mut node.children);
        }
    }
}

/// 将静态层级节点集合或响应式闭包统一转为层级数据源。
pub trait IntoHierarchySource {
    /// 转换为内部响应式层级数据源闭包。
    fn into_hierarchy_source(self) -> HierarchySource;
}

impl IntoHierarchySource for Vec<HierarchyNode> {
    fn into_hierarchy_source(self) -> HierarchySource {
        let rc = Rc::new(self);
        Rc::new(move || (*rc).clone())
    }
}

impl<const N: usize> IntoHierarchySource for [HierarchyNode; N] {
    fn into_hierarchy_source(self) -> HierarchySource {
        self.to_vec().into_hierarchy_source()
    }
}

impl<F: Fn() -> Vec<HierarchyNode> + 'static> IntoHierarchySource for F {
    fn into_hierarchy_source(self) -> HierarchySource {
        Rc::new(self)
    }
}

/// 根据父节点基色在 Oklab 空间为同级子节点派生高辨识度且和谐统一的家族配色。
pub(crate) fn derive_child_color(base: Color, sibling_idx: usize, sibling_count: usize, depth: usize, dark: bool) -> Color {
    let [l, a, b, alpha] = base.to_oklab();
    let frac = if sibling_count <= 1 {
        0.5
    } else {
        (sibling_idx as f32) / ((sibling_count - 1) as f32)
    };
    let depth_shift = ((depth as f32) * 0.035).min(0.12);
    let dl = (frac - 0.5) * 0.14 + if dark { depth_shift } else { depth_shift * 0.85 };
    let hue_rot = (frac - 0.5) * 0.24;
    let (sin_r, cos_r) = hue_rot.sin_cos();
    let na = a * cos_r - b * sin_r;
    let nb = a * sin_r + b * cos_r;
    let chroma_scale = (1.0 - (depth as f32) * 0.08).clamp(0.70, 1.0);
    let nl = (l + dl).clamp(if dark { 0.36 } else { 0.40 }, if dark { 0.82 } else { 0.78 });
    Color::from_oklab([nl, na * chroma_scale, nb * chroma_scale, alpha])
}

/// 沿下钻索引路径解析当前聚焦子树、面包屑导航路径与单位继承。
pub(crate) struct ResolvedSubtree<'a> {
    pub nodes: &'a [HierarchyNode],
    pub base_path: Vec<usize>,
    pub breadcrumbs: Vec<(String, Vec<usize>)>,
    pub focus_total: f64,
    pub global_total: f64,
    pub inherited_unit: String,
    pub inherited_color: Option<Color>,
    pub focus_name: String,
}

pub(crate) fn resolve_subtree<'a>(
    roots: &'a [HierarchyNode],
    drill_path: &[usize],
    root_label: &str,
    pal: &ChartPalette,
) -> ResolvedSubtree<'a> {
    let global_total: f64 = roots.iter().map(HierarchyNode::total_value).sum();
    let mut breadcrumbs = vec![(root_label.to_owned(), Vec::new())];
    let mut cur_nodes = roots;
    let mut cur_path = Vec::new();
    let mut inherited_unit = String::new();
    let mut inherited_color = None;
    let mut focus_name = root_label.to_owned();

    for (step, &idx) in drill_path.iter().enumerate() {
        let Some(node) = cur_nodes.get(idx) else {
            break;
        };
        if node.children.is_empty() {
            break;
        }
        cur_path.push(idx);
        breadcrumbs.push((node.name.clone(), cur_path.clone()));
        if !node.unit.is_empty() {
            inherited_unit = node.unit.clone();
        }
        if step == 0 {
            inherited_color = Some(node.color.unwrap_or_else(|| pal.color_at(idx)));
        } else if let Some(c) = node.color {
            inherited_color = Some(c);
        }
        focus_name = node.name.clone();
        cur_nodes = &node.children;
    }

    let focus_total: f64 = cur_nodes.iter().map(HierarchyNode::total_value).sum();
    if inherited_unit.is_empty()
        && let Some(first_u) = cur_nodes.iter().find(|n| !n.unit.is_empty()).map(|n| n.unit.as_str())
        && cur_nodes.iter().all(|n| n.unit.is_empty() || n.unit == first_u)
    {
        inherited_unit = first_u.to_owned();
    }
    ResolvedSubtree {
        nodes: cur_nodes,
        base_path: cur_path,
        breadcrumbs,
        focus_total,
        global_total: global_total.max(focus_total),
        inherited_unit,
        inherited_color,
        focus_name,
    }
}

/// 矩形树图中单个已求解矩形块的完整几何与语义信息。
#[derive(Clone, Debug, PartialEq)]
pub struct TreemapTile {
    /// 从根节点出发的完整索引路径（用于点击下钻聚焦）。
    pub path: Vec<usize>,
    /// 节点名称。
    pub name: String,
    /// 节点汇总数值。
    pub value: f64,
    /// 展示单位后缀。
    pub unit: String,
    /// 渲染主色。
    pub color: Color,
    /// 相对当前聚焦视图的嵌套深度（`0` 为当前视口顶层）。
    pub depth: usize,
    /// 当前是否展开渲染了内部子块（即显示父组顶栏）。
    pub is_group: bool,
    /// 该节点在原始数据中是否包含子节点（可下钻）。
    pub has_children: bool,
    /// 矩形左上角 X。
    pub x: f32,
    /// 矩形左上角 Y。
    pub y: f32,
    /// 矩形宽度。
    pub width: f32,
    /// 矩形高度。
    pub height: f32,
    /// 父组顶栏标题区高度（叶子或未展开块为 `0.0`）。
    pub header_height: f32,
    /// 相对直接父节点的占比（`0.0..=1.0`）。
    pub parent_ratio: f64,
    /// 相对整棵树全局总量的占比（`0.0..=1.0`）。
    pub total_ratio: f64,
}

impl TreemapTile {
    /// 矩形中心坐标 `[cx, cy]`。
    #[inline]
    pub fn center(&self) -> [f32; 2] {
        [self.x + self.width * 0.5, self.y + self.height * 0.5]
    }

    /// 矩形是否包含点 `pt`。
    #[inline]
    pub fn contains(&self, pt: [f32; 2]) -> bool {
        pt[0] >= self.x && pt[0] <= self.x + self.width && pt[1] >= self.y && pt[1] <= self.y + self.height
    }
}

/// 根据父层块间隙推导分组内容区的统一四边留白、子块间隙与递归内缩量，
/// 保证子块到父组顶栏下沿、左、右、下四条内边的视觉留白严格相等。
#[inline]
fn group_inner_metrics(gap: f32) -> (f32, f32, f32) {
    if gap <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    let outer_pad = (gap + 2.0).clamp(4.0, 8.0);
    let child_gap = gap.clamp(2.0, outer_pad);
    let inner_inset = (outer_pad - child_gap * 0.5).max(0.0);
    (outer_pad, child_gap, inner_inset)
}

/// 按同心圆角几何推导矩形块圆角：分组容器取外圆角，嵌套子块按 `group_r - outer_pad` 同心贴合。
#[inline]
fn treemap_tile_radius(tile: &TreemapTile, outer_pad: f32, pal: &ChartPalette) -> f32 {
    if pal.bar_radius <= 0.0 {
        return 0.0;
    }
    let group_r = (pal.bar_radius + 3.0).clamp(6.0, 10.0);
    if tile.is_group {
        group_r
    } else if tile.depth > 0 {
        (group_r - outer_pad).clamp(2.0, (group_r - 1.5).max(2.0))
    } else {
        pal.bar_radius.min(6.0)
    }
}

/// 矩形树图完整几何布局解（无界面求解结果）。
#[derive(Clone, Debug, PartialEq)]
pub struct TreemapLayout {
    /// 画布逻辑尺寸 `[width, height]`。
    pub canvas_size: [f32; 2],
    /// 主绘图区矩形。
    pub plot: PlotRect,
    /// 当前视口面包屑路径 `[(展示名, 索引路径)]`。
    pub breadcrumbs: Vec<(String, Vec<usize>)>,
    /// 当前视口汇总数值。
    pub focus_total: f64,
    /// 整棵树全局汇总数值。
    pub global_total: f64,
    /// 分组内容区的四边统一内边距（用于对齐标题与推导同心圆角）。
    pub group_padding: f32,
    /// 已求解的全部矩形块（父组在前、子块在后，直接按序绘制即可正确分层）。
    pub tiles: Vec<TreemapTile>,
}

impl TreemapLayout {
    /// 命中检测：返回坐标所命中的最深层矩形块在 `tiles` 中的序号。
    pub fn hit_test(&self, pt: [f32; 2]) -> Option<usize> {
        let mut best: Option<(usize, usize)> = None;
        for (i, t) in self.tiles.iter().enumerate() {
            if t.contains(pt) && best.is_none_or(|(_, d)| t.depth >= d) {
                best = Some((i, t.depth));
            }
        }
        best.map(|(i, _)| i)
    }
}

/// 使用 Squarified 黄金纵横比切片算法求解矩形树图几何布局。
pub fn solve_treemap(
    canvas_size: [f32; 2],
    roots: &[HierarchyNode],
    drill_path: &[usize],
    root_label: &str,
    max_depth: usize,
    gap: f32,
    header_height: f32,
    pal: &ChartPalette,
) -> TreemapLayout {
    let w = canvas_size[0].max(1.0);
    let h = canvas_size[1].max(1.0);
    let pad = 2.0;
    let plot = PlotRect {
        x: pad,
        y: pad,
        width: (w - pad * 2.0).max(16.0),
        height: (h - pad * 2.0).max(16.0),
    };

    let dark = theme_palette().background.is_dark();
    let sub = resolve_subtree(roots, drill_path, root_label, pal);
    let clamped_gap = gap.clamp(0.0, 12.0);
    let (group_padding, _, _) = group_inner_metrics(clamped_gap);
    let mut tiles = Vec::new();
    if sub.nodes.is_empty() || sub.focus_total <= 1e-12 {
        return TreemapLayout {
            canvas_size: [w, h],
            plot,
            breadcrumbs: sub.breadcrumbs,
            focus_total: 0.0,
            global_total: sub.global_total,
            group_padding,
            tiles,
        };
    }

    layout_level(
        &mut tiles,
        sub.nodes,
        &sub.base_path,
        [plot.x, plot.y, plot.width, plot.height],
        0,
        max_depth.clamp(1, 5),
        clamped_gap,
        header_height.clamp(18.0, 32.0),
        sub.focus_total,
        sub.global_total,
        &sub.inherited_unit,
        sub.inherited_color,
        pal,
        dark,
    );

    TreemapLayout {
        canvas_size: [w, h],
        plot,
        breadcrumbs: sub.breadcrumbs,
        focus_total: sub.focus_total,
        global_total: sub.global_total,
        group_padding,
        tiles,
    }
}

struct TreemapPending<'a> {
    tile: TreemapTile,
    children: &'a [HierarchyNode],
    inner_bounds: [f32; 4],
    child_gap: f32,
    child_header_height: f32,
}

fn prepare_treemap_level<'a>(
    nodes: &'a [HierarchyNode],
    parent_path: &[usize],
    bounds: [f32; 4],
    depth: usize,
    max_depth: usize,
    gap: f32,
    header_height: f32,
    parent_total: f64,
    global_total: f64,
    inherited_unit: &str,
    parent_color: Option<Color>,
    pal: &ChartPalette,
    dark: bool,
) -> Vec<TreemapPending<'a>> {
    let mut items: Vec<(usize, &HierarchyNode, f64)> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (i, n, n.total_value()))
        .filter(|(_, _, v)| v.is_finite() && *v > 0.0)
        .collect();
    if items.is_empty() || bounds[2] <= 2.0 || bounds[3] <= 2.0 {
        return Vec::new();
    }
    items.sort_by(|a, b| b.2.total_cmp(&a.2));
    let sum_val: f64 = items.iter().map(|x| x.2).sum();
    if sum_val <= 1e-12 {
        return Vec::new();
    }

    let total_area = f64::from(bounds[2]) * f64::from(bounds[3]);
    let areas: Vec<f64> = items.iter().map(|(_, _, v)| (*v / sum_val) * total_area).collect();
    let rects = squarify(&areas, bounds);

    let count = items.len();
    let mut pending = Vec::with_capacity(count);
    for (rank, ((orig_idx, node, val), raw_rect)) in items.into_iter().zip(rects).enumerate() {
        let half_gap = (gap * 0.5).min(raw_rect[2] * 0.25).min(raw_rect[3] * 0.25);
        let x = raw_rect[0] + half_gap;
        let y = raw_rect[1] + half_gap;
        let w = (raw_rect[2] - half_gap * 2.0).max(1.0);
        let h = (raw_rect[3] - half_gap * 2.0).max(1.0);

        let color = node.color.unwrap_or_else(|| match parent_color {
            Some(pc) => derive_child_color(pc, rank, count, depth + 1, dark),
            None => pal.color_at(orig_idx),
        });
        let unit = if node.unit.is_empty() { inherited_unit.to_owned() } else { node.unit.clone() };
        let mut path = parent_path.to_vec();
        path.push(orig_idx);

        let has_children = !node.children.is_empty();
        let (outer_pad, child_gap, inner_inset) = group_inner_metrics(gap);
        let can_expand = has_children
            && depth + 1 < max_depth
            && w >= 58.0
            && h >= header_height + outer_pad * 2.0 + 20.0;
        let hdr_h = if can_expand { header_height } else { 0.0 };
        let inner_bounds = [
            x + inner_inset,
            y + hdr_h + inner_inset,
            (w - inner_inset * 2.0).max(2.0),
            (h - hdr_h - inner_inset * 2.0).max(2.0),
        ];

        pending.push(TreemapPending {
            tile: TreemapTile {
                path,
                name: node.name.clone(),
                value: val,
                unit,
                color,
                depth,
                is_group: can_expand,
                has_children,
                x,
                y,
                width: w,
                height: h,
                header_height: hdr_h,
                parent_ratio: if parent_total > 1e-12 { (val / parent_total).clamp(0.0, 1.0) } else { 0.0 },
                total_ratio: if global_total > 1e-12 { (val / global_total).clamp(0.0, 1.0) } else { 0.0 },
            },
            children: &node.children,
            inner_bounds,
            child_gap,
            child_header_height: (header_height - 2.0).max(18.0),
        });
    }
    // 反转后配合栈顶 pop，保持与前序递归完全一致的产出顺序
    pending.reverse();
    pending
}

fn layout_level(
    out: &mut Vec<TreemapTile>,
    nodes: &[HierarchyNode],
    parent_path: &[usize],
    bounds: [f32; 4],
    depth: usize,
    max_depth: usize,
    gap: f32,
    header_height: f32,
    parent_total: f64,
    global_total: f64,
    inherited_unit: &str,
    parent_color: Option<Color>,
    pal: &ChartPalette,
    dark: bool,
) {
    let mut stack: Vec<Vec<TreemapPending<'_>>> = Vec::new();
    let root_level = prepare_treemap_level(
        nodes,
        parent_path,
        bounds,
        depth,
        max_depth,
        gap,
        header_height,
        parent_total,
        global_total,
        inherited_unit,
        parent_color,
        pal,
        dark,
    );
    if !root_level.is_empty() {
        stack.push(root_level);
    }

    while let Some(level) = stack.last_mut() {
        let Some(entry) = level.pop() else {
            stack.pop();
            continue;
        };
        let tile_idx = out.len();
        let can_expand = entry.tile.is_group;
        out.push(entry.tile);
        if can_expand {
            let tile = &out[tile_idx];
            let next_level = prepare_treemap_level(
                entry.children,
                &tile.path,
                entry.inner_bounds,
                tile.depth + 1,
                max_depth,
                entry.child_gap,
                entry.child_header_height,
                tile.value,
                global_total,
                &tile.unit,
                Some(tile.color),
                pal,
                dark,
            );
            if !next_level.is_empty() {
                stack.push(next_level);
            }
        }
    }
}

/// Squarified 矩形划分核心：按降序目标面积依次在较短边铺设近似黄金比例的条带。
fn squarify(areas: &[f64], bounds: [f32; 4]) -> Vec<[f32; 4]> {
    let mut out = Vec::with_capacity(areas.len());
    let mut rx = f64::from(bounds[0]);
    let mut ry = f64::from(bounds[1]);
    let mut rw = f64::from(bounds[2]);
    let mut rh = f64::from(bounds[3]);
    let mut idx = 0;

    while idx < areas.len() {
        let short = rw.min(rh).max(1e-6);
        let mut end = idx + 1;
        let mut row_sum = areas[idx];
        let mut row_min = areas[idx];
        let mut row_max = areas[idx];
        let mut cur_worst = worst_ratio(row_sum, row_min, row_max, short);

        while end < areas.len() {
            let next = areas[end];
            let next_sum = row_sum + next;
            let next_min = row_min.min(next);
            let next_max = row_max.max(next);
            let next_worst = worst_ratio(next_sum, next_min, next_max, short);
            if next_worst <= cur_worst {
                row_sum = next_sum;
                row_min = next_min;
                row_max = next_max;
                cur_worst = next_worst;
                end += 1;
            } else {
                break;
            }
        }

        if rw >= rh {
            let strip_w = if rh > 1e-6 { (row_sum / rh).min(rw) } else { 0.0 };
            let mut cy = ry;
            for &a in &areas[idx..end] {
                let ih = if strip_w > 1e-6 { (a / strip_w).min((ry + rh - cy).max(0.0)) } else { 0.0 };
                out.push([rx as f32, cy as f32, strip_w as f32, ih as f32]);
                cy += ih;
            }
            rx += strip_w;
            rw = (rw - strip_w).max(0.0);
        } else {
            let strip_h = if rw > 1e-6 { (row_sum / rw).min(rh) } else { 0.0 };
            let mut cx = rx;
            for &a in &areas[idx..end] {
                let iw = if strip_h > 1e-6 { (a / strip_h).min((rx + rw - cx).max(0.0)) } else { 0.0 };
                out.push([cx as f32, ry as f32, iw as f32, strip_h as f32]);
                cx += iw;
            }
            ry += strip_h;
            rh = (rh - strip_h).max(0.0);
        }

        idx = end;
    }

    out
}

#[inline]
fn worst_ratio(sum: f64, min_a: f64, max_a: f64, side: f64) -> f64 {
    if sum <= 1e-12 || min_a <= 1e-12 || side <= 1e-12 {
        return f64::INFINITY;
    }
    let s2 = sum * sum;
    let w2 = side * side;
    ((w2 * max_a) / s2).max(s2 / (w2 * min_a))
}

/// 将矩形树图快照导出为纯矢量 SVG 文档字符串。
pub fn export_treemap_svg(layout: &TreemapLayout, pal: &ChartPalette) -> String {
    let [w, h] = layout.canvas_size;
    let mut svg = SvgBuilder::new(w, h, Some(pal.surface));
    let dark = theme_palette().background.is_dark();

    let hdr_pad_x = layout.group_padding.max(6.0);
    for tile in &layout.tiles {
        let r = treemap_tile_radius(tile, layout.group_padding, pal);
        if tile.is_group {
            let bg = tile.color.with_alpha(if dark { 0.22 } else { 0.14 });
            svg.fill_rect(tile.x, tile.y, tile.width, tile.height, r, bg);
            svg.fill_rect(tile.x, tile.y, tile.width, tile.header_height, r, tile.color.with_alpha(if dark { 0.34 } else { 0.24 }));
            let lbl = format!("{} · {}{}", tile.name, format_compact_number(tile.value), tile.unit);
            if tile.width >= 60.0 {
                let text_col = if dark { Color::rgba(248, 250, 252, 0.94) } else { Color::rgba(15, 23, 42, 0.88) };
                svg.text(tile.x + hdr_pad_x, tile.y + tile.header_height * 0.5, &lbl, pal.tick_font_size, 600, text_col, "start");
            }
        } else {
            svg.fill_rect(tile.x, tile.y, tile.width, tile.height, r, tile.color);
            let fg = ColorScale::contrast_text(tile.color);
            let name_w = estimate_text_width(&tile.name, pal.axis_title_size);
            if tile.width >= name_w + 14.0 && tile.height >= 22.0 {
                let cx = tile.x + tile.width * 0.5;
                let cy = tile.y + tile.height * 0.5;
                if tile.height >= 42.0 && tile.width >= 64.0 {
                    let val_str = format!("{}{} ({:.1}%)", format_compact_number(tile.value), tile.unit, tile.parent_ratio * 100.0);
                    svg.text(cx, cy - 7.0, &tile.name, pal.axis_title_size, 600, fg, "middle");
                    if estimate_text_width(&val_str, pal.tick_font_size - 0.5) + 12.0 <= tile.width {
                        svg.text(cx, cy + 9.0, &val_str, (pal.tick_font_size - 0.5).max(9.5), 400, fg.with_alpha(0.84), "middle");
                    }
                } else {
                    svg.text(cx, cy, &tile.name, pal.tick_font_size, 600, fg, "middle");
                }
            }
        }
    }

    svg.finish()
}

/// 创建矩形树图构建器。
pub fn treemap_chart(nodes: impl IntoHierarchySource) -> TreemapChart {
    TreemapChart::new(nodes)
}

/// 矩形树图组件：用于磁盘空间、预算拆分、代码体积与多级分类占比可视化，支持点击下钻与面包屑返回。
pub struct TreemapChart {
    source: HierarchySource,
    title: Option<String>,
    subtitle: Option<String>,
    root_label: String,
    max_depth: usize,
    gap: f32,
    header_height: f32,
    show_breadcrumb: bool,
    show_labels: bool,
    state: Option<TreemapState>,
    palette: Option<ChartPalette>,
    animated: bool,
    interactive: bool,
    tooltip_view: Option<TooltipViewFn>,
    overlay_draw: Option<TreemapOverlayDrawFn>,
    on_click: Option<TreemapClickFn>,
    root_style: Style,
    tooltip_style: Style,
    empty_text: String,
    aria_label: Option<String>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

impl TreemapChart {
    /// 创建矩形树图构建器。
    pub fn new(nodes: impl IntoHierarchySource) -> Self {
        Self {
            source: nodes.into_hierarchy_source(),
            title: None,
            subtitle: None,
            root_label: "全部".to_owned(),
            max_depth: 2,
            gap: 4.0,
            header_height: 22.0,
            show_breadcrumb: true,
            show_labels: true,
            state: None,
            palette: None,
            animated: true,
            interactive: true,
            tooltip_view: None,
            overlay_draw: None,
            on_click: None,
            root_style: Style::new(),
            tooltip_style: Style::new(),
            empty_text: "暂无层级数据".to_owned(),
            aria_label: None,
            after: Vec::new(),
        }
    }

    /// 设置主标题。
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// 设置副标题。
    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// 设置面包屑根层级显示名称（默认 `"全部"`）。
    pub fn root_label(mut self, label: impl Into<String>) -> Self {
        self.root_label = label.into();
        self
    }

    /// 设置单屏同时展开渲染的最大嵌套层级（默认 `2`，即父组 + 直接子块；范围 `1..=5`）。
    pub fn max_depth(mut self, depth: usize) -> Self {
        self.max_depth = depth.clamp(1, 5);
        self
    }

    /// 设置相邻矩形块之间的圆角间隙（逻辑像素，默认 `4.0`）。
    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = gap.max(0.0);
        self
    }

    /// 设置父组顶部标题栏高度（默认 `22.0`）。
    pub fn header_height(mut self, px: f32) -> Self {
        self.header_height = px.clamp(18.0, 32.0);
        self
    }

    /// 开关顶部下钻面包屑导航栏（默认开启）。
    pub fn show_breadcrumb(mut self, show: bool) -> Self {
        self.show_breadcrumb = show;
        self
    }

    /// 开关矩形块内部名称与占比文字（默认开启）。
    pub fn show_labels(mut self, show: bool) -> Self {
        self.show_labels = show;
        self
    }

    /// 绑定外部无头 [`TreemapState`]。
    pub fn state(mut self, state: TreemapState) -> Self {
        self.state = Some(state);
        self
    }

    /// 覆盖画布内部色板。
    pub fn palette(mut self, palette: ChartPalette) -> Self {
        self.palette = Some(palette);
        self
    }

    /// 开关 120Hz 入场、下钻与悬停动效（默认开启）。
    pub fn animated(mut self, animated: bool) -> Self {
        self.animated = animated;
        self
    }

    /// 开关悬停、点击下钻与键盘导航交互（默认开启）。
    pub fn interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }

    /// 自定义悬停浮卡内容（第 2 层插槽）。
    pub fn tooltip_view<V: View + 'static>(mut self, f: impl Fn(&ChartHover) -> V + 'static) -> Self {
        self.tooltip_view = Some(Rc::new(move |h| f(h).into_element()));
        self
    }

    /// 追加自定义画布叠绘回调（第 3 层扩展）。
    pub fn overlay_draw(mut self, f: impl Fn(&mut Canvas, &TreemapLayout) + 'static) -> Self {
        self.overlay_draw = Some(Rc::new(f));
        self
    }

    /// 点击节点回调。
    pub fn on_click(mut self, f: impl Fn(&TreemapTile) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }

    /// 追加根容器样式。
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = self.root_style.extend(style);
        self
    }

    /// 追加悬停浮卡外框样式。
    pub fn tooltip_style(mut self, style: &Style) -> Self {
        self.tooltip_style = self.tooltip_style.extend(style);
        self
    }

    /// 设置无障碍名称。
    pub fn aria_label(mut self, label: impl Into<String>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    /// 构建矩形树图元素树。
    pub fn build(self) -> Element {
        let scene = TreemapScene::new(&self);
        let canvas = scene.canvas(self.overlay_draw);
        let card = scene.clone();
        let size = frame::stage_size(scene.stage_bounds);
        let tooltip = build_tooltip_layer(move || card.hover_card(), size, self.tooltip_style, self.tooltip_view, self.animated);
        let TreemapScene { state, layout, .. } = scene;
        let has_data = memo(move || !layout.with(|l| l.tiles.is_empty()));
        let empty = frame::empty_layer("charts:treemap-empty", has_data, self.empty_text);
        let label = self.aria_label.or_else(|| self.title.clone()).unwrap_or_else(|| "矩形树图".to_owned());
        let stage = scene.stage(label, self.on_click).child(canvas).child(tooltip).child(empty);
        let crumbs = self.show_breadcrumb.then(|| {
            let crumbs = move || layout.with(|l| l.breadcrumbs.clone());
            frame::breadcrumb("charts:treemap-breadcrumb", "charts:treemap-crumb", crumbs, move |path| state.drill_to(path))
        });
        ChartFrame {
            name: "charts:treemap-root",
            style: self.root_style,
            title: self.title,
            subtitle: self.subtitle,
            after: self.after,
        }
        .stack(crumbs.into_iter().chain([stage]))
    }
}

impl ElementMethods for TreemapChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for TreemapChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 一张矩形树图里各部分共用的句柄与选项。
#[derive(Clone)]
struct TreemapScene {
    state: TreemapState,
    root_label: Rc<String>,
    shape: TreemapShape,
    show_labels: bool,
    interactive: bool,
    stage_bounds: Signal<Rect>,
    pointer_pos: Signal<[f32; 2]>,
    palette: Memo<ChartPalette>,
    nodes: Memo<Vec<HierarchyNode>>,
    layout: Memo<TreemapLayout>,
    anim: DrillAnim,
}

/// 决定各块几何的选项。
#[derive(Clone, Copy)]
struct TreemapShape {
    max_depth: usize,
    gap: f32,
    header_height: f32,
}

impl TreemapShape {
    fn solve(self, size: [f32; 2], nodes: &[HierarchyNode], drill: &[usize], root_label: &str, pal: &ChartPalette) -> TreemapLayout {
        let Self { max_depth, gap, header_height } = self;
        solve_treemap(size, nodes, drill, root_label, max_depth, gap, header_height, pal)
    }
}

impl TreemapScene {
    fn new(chart: &TreemapChart) -> Self {
        let state = chart.state.unwrap_or_default();
        let shape = TreemapShape { max_depth: chart.max_depth, gap: chart.gap, header_height: chart.header_height };
        let stage_bounds = signal(Rect { x: 0.0, y: 0.0, width: 480.0, height: 280.0 });
        let pointer_pos = signal([0.0_f32, 0.0]);
        let root_label = Rc::new(chart.root_label.clone());
        let custom_palette = chart.palette.clone();
        let palette = memo(move || custom_palette.clone().unwrap_or_else(ChartPalette::from_theme));
        let source = Rc::clone(&chart.source);
        let nodes = memo(move || source());
        let label = Rc::clone(&root_label);
        let layout = memo(move || {
            let nodes = nodes.get();
            let drill = state.drill_path();
            let b = stage_bounds.get();
            let sz = [b.width.max(120.0), b.height.max(120.0)];
            shape.solve(sz, &nodes, &drill, &label, &palette.get())
        });
        let scene = Self {
            state,
            root_label,
            shape,
            show_labels: chart.show_labels,
            interactive: chart.interactive,
            stage_bounds,
            pointer_pos,
            palette,
            nodes,
            layout,
            anim: DrillAnim::new(chart.animated, 0.44, 0.045),
        };
        scene.watch_drill();
        scene.register_exporter();
        scene
    }

    /// 换层级时重新展开，悬停变化时淡入淡出。
    fn watch_drill(&self) {
        let Self { state, layout, .. } = *self;
        let anim = self.anim.clone();
        effect(move || {
            let drill = state.drill_path();
            let _ = state.hovered();
            let count = layout.with(|l| l.tiles.len());
            anim.update(drill, count, move || state.hovered());
        });
    }

    fn register_exporter(&self) {
        let Self { layout, palette, .. } = *self;
        self.state.set_exporter(Rc::new(move || {
            untracked(|| {
                let layout = layout.get();
                let pal = palette.get();
                export_treemap_svg(&layout, &pal)
            })
        }));
    }

    fn canvas(&self, overlay_draw: Option<TreemapOverlayDrawFn>) -> Element {
        let scene = self.clone();
        canvas(move |cx: &mut Canvas| scene.paint(cx, overlay_draw.as_ref()))
            .name("charts:treemap-canvas")
            .position(px(0.0), px(0.0))
            .full_size(true)
    }

    fn paint(&self, cx: &mut Canvas, overlay_draw: Option<&TreemapOverlayDrawFn>) {
        self.anim.subscribe();
        let sz = cx.size();
        if sz[0] <= 2.0 || sz[1] <= 2.0 {
            return;
        }
        let nodes = self.nodes.get();
        let drill = self.state.drill_path();
        let pal = self.palette.get();
        let dark = theme_palette().background.is_dark();
        let layout = self.shape.solve(sz, &nodes, &drill, &self.root_label, &pal);
        if layout.tiles.is_empty() {
            return;
        }

        let hovered = self.state.hovered();
        let anim = self.anim.progress();
        let n = layout.tiles.len().max(1);
        for (idx, tile) in layout.tiles.iter().enumerate() {
            let delay = ((idx as f32) / (n as f32)) * 0.22;
            let local_t = ease_out_quart(((anim.bloom - delay) / (1.0 - delay).max(0.2)).clamp(0.0, 1.0));
            if local_t <= 0.004 {
                continue;
            }
            let painter = TilePainter::new(tile, &layout, &pal, local_t, anim.focus_of(idx), dark, self.show_labels);
            if tile.is_group {
                painter.paint_group(cx);
            } else {
                painter.paint_leaf(cx, hovered.is_some() && hovered != Some(idx));
            }
        }

        if let Some(draw) = overlay_draw {
            draw(cx, &layout);
        }
    }

    /// 当前悬停块的浮卡内容。
    fn hover_card(&self) -> Option<ChartHover> {
        if !self.interactive {
            return None;
        }
        let idx = self.state.hovered()?;
        let layout = self.layout.get();
        let tile = layout.tiles.get(idx)?;
        let p = self.pointer_pos.get();
        let anchor = if p[0] > 0.0 || p[1] > 0.0 { p } else { tile.center() };
        let mut items = vec![
            ChartHoverItem {
                series_index: idx,
                name: "数值".to_owned(),
                color: tile.color,
                value: tile.value,
                formatted_value: format!("{}{}", format_precise_number(tile.value), tile.unit),
                point: tile.center(),
                point_label: None,
            },
            ChartHoverItem {
                series_index: idx,
                name: "父级占比".to_owned(),
                color: tile.color,
                value: tile.parent_ratio * 100.0,
                formatted_value: format!("{:.1}%", tile.parent_ratio * 100.0),
                point: tile.center(),
                point_label: None,
            },
            ChartHoverItem {
                series_index: idx,
                name: "全局占比".to_owned(),
                color: tile.color,
                value: tile.total_ratio * 100.0,
                formatted_value: format!("{:.1}%", tile.total_ratio * 100.0),
                point: tile.center(),
                point_label: None,
            },
        ];
        if tile.has_children {
            items.push(ChartHoverItem {
                series_index: idx,
                name: "交互".to_owned(),
                color: tile.color,
                value: 0.0,
                formatted_value: "点击下钻聚焦".to_owned(),
                point: tile.center(),
                point_label: None,
            });
        }
        Some(ChartHover {
            title: tile.name.clone(),
            x_value: idx as f64,
            anchor,
            items,
        })
    }

    /// 互动舞台：指针、点击与键盘。
    fn stage(&self, label: String, on_click: Option<TreemapClickFn>) -> Element {
        let Self { state, interactive, pointer_pos, stage_bounds, layout: layout_memo, .. } = *self;
        let anim = self.anim.clone();
        frame::stage("charts:treemap-stage", [180.0, 160.0], stage_bounds, interactive, label)
            .on_mount(move || anim.mount(move || state.hovered()))
            .on_pointer_move(move |ev: &PointerEvent| {
                if !interactive {
                    return;
                }
                pointer_pos.set_if_changed(ev.position);
                let layout = layout_memo.get_untracked();
                state.set_hovered(layout.hit_test(ev.position));
            })
            .on_pointer_leave(move |_: &PointerEvent| {
                pointer_pos.set_if_changed([0.0, 0.0]);
                state.set_hovered(None);
            })
            .on_pointer_down(move |ev: &PointerEvent| {
                if !interactive {
                    return;
                }
                let layout = layout_memo.get_untracked();
                let Some(idx) = layout.hit_test(ev.position) else {
                    return;
                };
                let tile = &layout.tiles[idx];
                if let Some(cb) = &on_click {
                    cb(tile);
                }
                if tile.has_children {
                    state.drill_to(tile.path.clone());
                } else if tile.depth > 0 && tile.path.len() > 1 {
                    // 点击分组内部子块时，自然下钻到其所属分组
                    let cur_depth = untracked(|| state.drill_path().len());
                    if tile.path.len() - 1 > cur_depth {
                        state.drill_to(tile.path[..tile.path.len() - 1].to_vec());
                    }
                }
            })
            .on_key_down(move |ev: &KeyEvent| {
                if !interactive {
                    return;
                }
                let layout = layout_memo.get_untracked();
                if layout.tiles.is_empty() {
                    return;
                }
                let cur = state.hovered();
                match &ev.key {
                    Key::Named(NamedKey::ArrowRight | NamedKey::ArrowDown) => {
                        let next = cur.map_or(0, |i| (i + 1) % layout.tiles.len());
                        state.set_hovered(Some(next));
                        ev.stop_propagation();
                    }
                    Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowUp) => {
                        let prev = match cur {
                            Some(0) | None => layout.tiles.len() - 1,
                            Some(i) => i - 1,
                        };
                        state.set_hovered(Some(prev));
                        ev.stop_propagation();
                    }
                    Key::Named(NamedKey::Enter | NamedKey::Space) => {
                        if let Some(i) = cur
                            && let Some(t) = layout.tiles.get(i)
                            && t.has_children
                        {
                            state.drill_to(t.path.clone());
                            ev.stop_propagation();
                        }
                    }
                    Key::Named(NamedKey::Backspace | NamedKey::Escape) => {
                        if !untracked(|| state.drill_path()).is_empty() {
                            state.drill_up();
                        } else {
                            state.set_hovered(None);
                        }
                        ev.stop_propagation();
                    }
                    _ => {}
                }
            })
    }
}

/// 画一块：几何已按入场进度缩放好。
struct TilePainter<'a> {
    tile: &'a TreemapTile,
    pal: &'a ChartPalette,
    /// 缩放后的左上角、宽高与圆角。
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    radius: f32,
    scale: f32,
    header_pad: f32,
    /// 这一块自己的展开进度。
    local_t: f32,
    /// 悬停权重。
    fw: f32,
    dark: bool,
    show_labels: bool,
}

impl<'a> TilePainter<'a> {
    fn new(tile: &'a TreemapTile, layout: &TreemapLayout, pal: &'a ChartPalette, local_t: f32, fw: f32, dark: bool, show_labels: bool) -> Self {
        let scale = 0.90 + 0.10 * ease_out_cubic(local_t);
        let width = tile.width * scale;
        let height = tile.height * scale;
        Self {
            tile,
            pal,
            x: tile.x + tile.width * 0.5 - width * 0.5,
            y: tile.y + tile.height * 0.5 - height * 0.5,
            width,
            height,
            radius: treemap_tile_radius(tile, layout.group_padding, pal),
            scale,
            header_pad: layout.group_padding.max(6.0),
            local_t,
            fw,
            dark,
            show_labels,
        }
    }

    /// 分组：淡底、标题条、悬停描边。
    fn paint_group(&self, cx: &mut Canvas) {
        let Self { tile, pal, x: tx, y: ty, width: tw, height: th, radius: r, scale, header_pad: hdr_pad_x, local_t, fw, dark, show_labels } = *self;
        let body_alpha = (if dark { 0.20 } else { 0.12 } + 0.08 * fw) * local_t;
        let hdr_alpha = (if dark { 0.34 } else { 0.22 } + 0.12 * fw) * local_t;
        cx.fill_round_rect(tx, ty, tw, th, r, tile.color.with_alpha(body_alpha));

        cx.save();
        cx.clip_round_rect(tx, ty, tw, th, r);
        cx.fill_rect(tx, ty, tw, tile.header_height * scale, tile.color.with_alpha(hdr_alpha));
        if show_labels && local_t > 0.35 && tw >= 48.0 {
            let fade = ((local_t - 0.35) / 0.65).clamp(0.0, 1.0);
            let text_col = if dark {
                Color::rgba(248, 250, 252, 0.95 * fade)
            } else {
                Color::rgba(15, 23, 42, 0.90 * fade)
            };
            let hdr_style = CanvasTextStyle::new(pal.tick_font_size)
                .color(text_col)
                .font_weight(600.0)
                .align(Align::Start, Align::Center);
            let full = format!("{} · {}{}", tile.name, format_compact_number(tile.value), tile.unit);
            let full_w = cx
                .text_metrics(&full, &hdr_style)
                .map_or_else(|| estimate_text_width(&full, pal.tick_font_size), |m| m.width);
            let label = if full_w + hdr_pad_x * 2.0 <= tw { full.as_str() } else { tile.name.as_str() };
            cx.text(tx + hdr_pad_x, ty + tile.header_height * scale * 0.5, label, &hdr_style);
        }
        cx.restore();

        if fw > 0.02 {
            cx.stroke_round_rect(tx + 0.5, ty + 0.5, (tw - 1.0).max(1.0), (th - 1.0).max(1.0), r, 1.5, tile.color.with_alpha(0.75 * fw));
        }
    }

    /// 叶子块：实底、悬停描边与文字。`dimmed` 表示正悬停着别的块。
    fn paint_leaf(&self, cx: &mut Canvas, dimmed: bool) {
        let Self { tile, x: tx, y: ty, width: tw, height: th, radius: r, local_t, fw, dark, show_labels, .. } = *self;
        let base_alpha = if dimmed { 0.72 } else { 0.94 + 0.06 * fw };
        let fill_col = if fw > 0.01 {
            brighten(tile.color, 0.045 * fw)
        } else {
            tile.color
        };
        cx.fill_round_rect(tx, ty, tw, th, r, fill_col.with_alpha(base_alpha * local_t));

        if fw > 0.02 {
            let ring = if dark { Color::rgba(255, 255, 255, 0.55 * fw) } else { Color::rgba(15, 23, 42, 0.26 * fw) };
            cx.stroke_round_rect(tx + 0.75, ty + 0.75, (tw - 1.5).max(1.0), (th - 1.5).max(1.0), r, 1.5, ring);
        }

        if show_labels && local_t > 0.50 && tw >= 34.0 && th >= 20.0 {
            let fade = ((local_t - 0.50) / 0.50).clamp(0.0, 1.0);
            self.paint_leaf_label(cx, ColorScale::contrast_text(fill_col), fade);
        }
    }

    /// 叶子块里的名字与数值：逐级缩短到放得下，块够高才带第二行。
    fn paint_leaf_label(&self, cx: &mut Canvas, fg: Color, fade: f32) {
        let Self { tile, pal, x: tx, y: ty, width: tw, height: th, radius: r, .. } = *self;
        let cx_t = tile.x + tile.width * 0.5;
        let cy_t = tile.y + tile.height * 0.5;
        let display_name = if tile.has_children {
            format!("{} ▸", tile.name)
        } else {
            tile.name.clone()
        };
        let base_size = pal.axis_title_size.clamp(11.0, 12.5);
        let measure = |s: &str, sz: f32| {
            let st = CanvasTextStyle::new(sz).font_weight(600.0);
            cx.text_metrics(s, &st).map_or_else(|| estimate_text_width(s, sz), |m| m.width)
        };
        let avail_w = (tw - 10.0).max(8.0);
        let (chosen_name, chosen_size) = if measure(&display_name, base_size) <= avail_w {
            (display_name, base_size)
        } else if measure(&tile.name, base_size) <= avail_w {
            (tile.name.clone(), base_size)
        } else if measure(&tile.name, 10.0) <= avail_w {
            (tile.name.clone(), 10.0)
        } else {
            (truncate_to_width(&tile.name, avail_w, 10.0, |s| measure(s, 10.0)), 10.0)
        };

        let name_style = CanvasTextStyle::new(chosen_size)
            .color(fg.with_alpha(fade))
            .font_weight(600.0)
            .align(Align::Center, Align::Center);

        cx.save();
        cx.clip_round_rect(tx + 3.0, ty + 2.0, (tw - 6.0).max(1.0), (th - 4.0).max(1.0), (r - 1.0).max(0.0));
        if !chosen_name.is_empty() {
            let val_txt = format!("{}{}", format_compact_number(tile.value), tile.unit);
            let pct_txt = format!("{:.1}%", tile.parent_ratio * 100.0);
            let sub_size = (pal.tick_font_size - 0.5).clamp(9.5, 11.0);
            let sub_style = CanvasTextStyle::new(sub_size)
                .color(fg.with_alpha(0.84 * fade))
                .font_weight(500.0)
                .align(Align::Center, Align::Center);
            let sub_full = format!("{val_txt} · {pct_txt}");
            let sub_full_w = cx
                .text_metrics(&sub_full, &sub_style)
                .map_or_else(|| estimate_text_width(&sub_full, sub_size), |m| m.width);
            let sub_short_w = cx
                .text_metrics(&val_txt, &sub_style)
                .map_or_else(|| estimate_text_width(&val_txt, sub_size), |m| m.width);

            if th >= 42.0 && sub_full_w <= avail_w {
                cx.text(cx_t, cy_t - 7.5, chosen_name.as_str(), &name_style);
                cx.text(cx_t, cy_t + 8.5, sub_full, &sub_style);
            } else if th >= 40.0 && sub_short_w <= avail_w {
                cx.text(cx_t, cy_t - 7.0, chosen_name.as_str(), &name_style);
                cx.text(cx_t, cy_t + 8.0, val_txt, &sub_style);
            } else {
                cx.text(cx_t, cy_t, chosen_name.as_str(), &name_style);
            }
        }
        cx.restore();
    }
}

fn estimate_text_width(s: &str, font_size: f32) -> f32 {
    s.chars().map(|ch| if ch.is_ascii() { font_size * 0.56 } else { font_size * 1.0 }).sum()
}

pub(crate) fn truncate_to_width(s: &str, max_w: f32, font_size: f32, measure: impl Fn(&str) -> f32) -> String {
    if max_w < font_size * 1.8 {
        return String::new();
    }
    let chars: Vec<char> = s.chars().collect();
    for len in (1..chars.len()).rev() {
        let mut cand: String = chars[..len].iter().collect();
        cand.push('…');
        if measure(&cand) <= max_w {
            return cand;
        }
    }
    String::new()
}
