//! 纯函数尺寸约束与 `keeps_size` 缩放份额分配。

use aureole::Number;

use crate::model::{DockSize, LayoutNode, LayoutState, SplitDirection};
use crate::ops::is_hidden_node;
use crate::options::TabPosition;

/// 布局最小尺寸与结构间距参数（逻辑像素）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DockLimits {
    /// 面板未单独指定时的最小内容宽高（默认 `60.0`）。
    pub min_size: f32,
    /// 标签栏高度（默认 `34.0`）。
    pub header_height: f32,
    /// 相邻组之间的缝隙宽度（默认 `2.0`，浮岛卡片紧凑间距，加上两边卡片的描边看上去是 4；设为 `1.0` 为经典细线分割）。
    pub gap: f32,
    /// 网格最外圈四边的内缩留白（默认四边都是 `2.0`，与 `gap` 保持等距；设为 `0.0` 则贴边铺满）。
    /// 外面贴着标题栏、工具条、状态栏的边可以单独设为 `0.0`，卡片就和它们之间不多一道缝。
    pub padding: DockInsets,
}

impl Default for DockLimits {
    fn default() -> Self {
        Self { min_size: 60.0, header_height: 34.0, gap: 2.0, padding: DockInsets::all(2.0) }
    }
}

/// 上、右、下、左四边各自的留白（逻辑像素）。一个数转过来就是四边一样
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DockInsets {
    /// 上边
    pub top: f32,
    /// 右边
    pub right: f32,
    /// 下边
    pub bottom: f32,
    /// 左边
    pub left: f32,
}

impl DockInsets {
    /// 四边都没有留白
    pub const ZERO: Self = Self { top: 0.0, right: 0.0, bottom: 0.0, left: 0.0 };

    /// 四边一样
    pub fn all(px: impl Number) -> Self {
        let px = px.to_f32();
        Self { top: px, right: px, bottom: px, left: px }
    }

    /// 按上、右、下、左分别给
    pub fn new(top: impl Number, right: impl Number, bottom: impl Number, left: impl Number) -> Self {
        Self { top: top.to_f32(), right: right.to_f32(), bottom: bottom.to_f32(), left: left.to_f32() }
    }

    /// 负数当 `0.0`
    pub fn non_negative(self) -> Self {
        Self { top: self.top.max(0.0), right: self.right.max(0.0), bottom: self.bottom.max(0.0), left: self.left.max(0.0) }
    }

    /// 最宽的一边
    pub fn max_side(self) -> f32 {
        self.top.max(self.right).max(self.bottom).max(self.left)
    }
}

impl From<f32> for DockInsets {
    fn from(px: f32) -> Self {
        Self::all(px)
    }
}

impl From<i32> for DockInsets {
    fn from(px: i32) -> Self {
        Self::all(px)
    }
}

/// 计算任意节点允许缩到的最小像素尺寸：
/// - 隐藏节点占 `0 × 0`；
/// - 组取其内部面板要求的最大值（并加上标签栏高度，除非该组隐藏了单标签栏）；
/// - 分割节点沿主轴求和（加分隔线）、沿交叉轴取最大值。
pub fn min_size_of(node: &LayoutNode, layout: &LayoutState, limits: DockLimits, hide_single_header: bool) -> DockSize {
    min_size_of_for(node, layout, limits, hide_single_header, TabPosition::Top, limits.header_height)
}

/// 按标签栏位置与厚度计算任意节点允许缩到的最小像素尺寸：
/// - 水平标签栏（`Top`/`Bottom`）将 `header_extent` 计入竖直高度；
/// - 竖向标签栏（`Left`/`Right`）将 `header_extent` 计入水平宽度；
/// - 隐藏节点占 `0 × 0`，单标签隐藏标题栏时不计入标题栏占用。
pub fn min_size_of_for(
    node: &LayoutNode,
    layout: &LayoutState,
    limits: DockLimits,
    hide_single_header: bool,
    tab_position: TabPosition,
    header_extent: f32,
) -> DockSize {
    if is_hidden_node(node) {
        return DockSize::ZERO;
    }

    match node {
        LayoutNode::Group(group) => {
            let mut w = limits.min_size;
            let mut h = limits.min_size;
            for panel_id in &group.panels {
                if let Some(panel) = layout.panels.get(panel_id) {
                    w = w.max(panel.min_width.unwrap_or(0.0));
                    h = h.max(panel.min_height.unwrap_or(0.0));
                }
            }
            let header = if hide_single_header && group.panels.len() == 1 { 0.0 } else { header_extent.max(0.0) };
            if tab_position.is_vertical() {
                DockSize::new(w + header, h)
            } else {
                DockSize::new(w, h + header)
            }
        }
        LayoutNode::Split(split) => {
            let shown: Vec<DockSize> = split
                .children
                .iter()
                .filter(|c| !is_hidden_node(c))
                .map(|c| min_size_of_for(c, layout, limits, hide_single_header, tab_position, header_extent))
                .collect();
            if shown.is_empty() {
                return DockSize::ZERO;
            }
            let gaps = (shown.len().saturating_sub(1)) as f32 * limits.gap;
            match split.direction {
                SplitDirection::Row => {
                    let width = shown.iter().map(|s| s.width).sum::<f32>() + gaps;
                    let height = shown.iter().map(|s| s.height).fold(0.0f32, f32::max);
                    DockSize::new(width, height)
                }
                SplitDirection::Column => {
                    let width = shown.iter().map(|s| s.width).fold(0.0f32, f32::max);
                    let height = shown.iter().map(|s| s.height).sum::<f32>() + gaps;
                    DockSize::new(width, height)
                }
            }
        }
    }
}

/// 计算任意节点允许扩到的最大像素尺寸 `(max_width, max_height)`（某轴无上限时为 `None`）：
/// - 隐藏节点占 `(Some(0.0), Some(0.0))`；
/// - 组内若任一面板设了上限则取所有上限的最小值，且不低于该组对应轴的最小尺寸（并加上标签栏高度，除非隐藏单标签栏）；
/// - 分割节点沿主轴仅当全部可见子项都有上限时求和加缝隙，沿交叉轴取已有上限的最小值（且不低于对应轴最小尺寸）。
pub fn max_size_of(node: &LayoutNode, layout: &LayoutState, limits: DockLimits, hide_single_header: bool) -> (Option<f32>, Option<f32>) {
    max_size_of_for(node, layout, limits, hide_single_header, TabPosition::Top, limits.header_height)
}

/// 按标签栏位置与厚度计算任意节点允许扩到的最大像素尺寸 `(max_width, max_height)`：
/// - 水平标签栏（`Top`/`Bottom`）将 `header_extent` 计入竖直高度上限；
/// - 竖向标签栏（`Left`/`Right`）将 `header_extent` 计入水平宽度上限；
/// - 隐藏节点占 `(Some(0.0), Some(0.0))`，单标签隐藏标题栏时不计入标题栏占用。
pub fn max_size_of_for(
    node: &LayoutNode,
    layout: &LayoutState,
    limits: DockLimits,
    hide_single_header: bool,
    tab_position: TabPosition,
    header_extent: f32,
) -> (Option<f32>, Option<f32>) {
    if is_hidden_node(node) {
        return (Some(0.0), Some(0.0));
    }

    match node {
        LayoutNode::Group(group) => {
            let mut min_w = limits.min_size;
            let mut min_h = limits.min_size;
            let mut max_w: Option<f32> = None;
            let mut max_h: Option<f32> = None;
            for panel_id in &group.panels {
                if let Some(panel) = layout.panels.get(panel_id) {
                    min_w = min_w.max(panel.min_width.unwrap_or(0.0));
                    min_h = min_h.max(panel.min_height.unwrap_or(0.0));
                    if let Some(mw) = panel.max_width {
                        max_w = Some(max_w.map_or(mw, |cur| cur.min(mw)));
                    }
                    if let Some(mh) = panel.max_height {
                        max_h = Some(max_h.map_or(mh, |cur| cur.min(mh)));
                    }
                }
            }
            let header = if hide_single_header && group.panels.len() == 1 { 0.0 } else { header_extent.max(0.0) };
            if tab_position.is_vertical() {
                (max_w.map(|v| v.max(min_w) + header), max_h.map(|v| v.max(min_h)))
            } else {
                (max_w.map(|v| v.max(min_w)), max_h.map(|v| v.max(min_h) + header))
            }
        }
        LayoutNode::Split(split) => {
            let shown: Vec<(Option<f32>, Option<f32>)> = split
                .children
                .iter()
                .filter(|c| !is_hidden_node(c))
                .map(|c| max_size_of_for(c, layout, limits, hide_single_header, tab_position, header_extent))
                .collect();
            if shown.is_empty() {
                return (Some(0.0), Some(0.0));
            }
            let min = min_size_of_for(node, layout, limits, hide_single_header, tab_position, header_extent);
            let gaps = (shown.len().saturating_sub(1)) as f32 * limits.gap;
            let sum_all = |iter: Box<dyn Iterator<Item = Option<f32>> + '_>| -> Option<f32> {
                let mut total = 0.0f32;
                for item in iter {
                    total += item?;
                }
                Some(total + gaps)
            };
            let min_some = |iter: Box<dyn Iterator<Item = Option<f32>> + '_>| -> Option<f32> {
                iter.flatten().reduce(f32::min)
            };
            let (raw_w, raw_h) = match split.direction {
                SplitDirection::Row => (
                    sum_all(Box::new(shown.iter().map(|s| s.0))),
                    min_some(Box::new(shown.iter().map(|s| s.1))),
                ),
                SplitDirection::Column => (
                    min_some(Box::new(shown.iter().map(|s| s.0))),
                    sum_all(Box::new(shown.iter().map(|s| s.1))),
                ),
            };
            (raw_w.map(|v| v.max(min.width)), raw_h.map(|v| v.max(min.height)))
        }
    }
}

/// 节点在窗口缩放时是否保持像素尺寸不变：组内所有面板均设了 `keeps_size`，或分割节点内所有可见子节点均如此。
pub fn keeps_size(node: &LayoutNode, layout: &LayoutState) -> bool {
    match node {
        LayoutNode::Group(group) => {
            !group.panels.is_empty() && group.panels.iter().all(|id| layout.panels.get(id).is_some_and(|p| p.keeps_size))
        }
        LayoutNode::Split(split) => {
            let mut any = false;
            for child in &split.children {
                if !is_hidden_node(child) {
                    any = true;
                    if !keeps_size(child, layout) {
                        return false;
                    }
                }
            }
            any
        }
    }
}

/// 分割容器可用长度从 `from` 变为 `to` 时重新分配子节点占比：
/// - `keep[i] == true` 的子节点尽量维持原像素宽度/高度；
/// - 其余弹性子节点按原比例吸收增减；
/// - 若空间不足以让弹性节点达到其最小尺寸 `least[i]`，则 `keep` 节点按各自富余空间等比例让出，但绝不跌破自己的 `least[i]`；
/// - 若全部固定或全部弹性，则占比保持不变。
pub fn resized_sizes(sizes: &[f32], keep: &[bool], least: &[f32], from: f32, to: f32) -> Vec<f32> {
    if from <= 0.0 || to <= 0.0 || keep.iter().all(|&k| k) || keep.iter().all(|&k| !k) {
        return sizes.to_vec();
    }

    let old: Vec<f32> = sizes.iter().map(|&s| s * from).collect();
    let kept: Vec<f32> = old.iter().enumerate().map(|(i, &px)| if keep.get(i).copied().unwrap_or(false) { px } else { 0.0 }).collect();
    let kept_total: f32 = kept.iter().sum();
    let flexible_old: f32 = old.iter().enumerate().map(|(i, &px)| if keep.get(i).copied().unwrap_or(false) { 0.0 } else { px }).sum();
    let flexible_least: f32 = least.iter().enumerate().map(|(i, &px)| if keep.get(i).copied().unwrap_or(false) { 0.0 } else { px }).sum();

    let mut room = to - kept_total;
    let mut kept_new = kept.clone();

    if room < flexible_least {
        let needed = flexible_least - room;
        let spare: Vec<f32> = kept
            .iter()
            .enumerate()
            .map(|(i, &px)| if keep.get(i).copied().unwrap_or(false) { (px - least.get(i).copied().unwrap_or(0.0)).max(0.0) } else { 0.0 })
            .collect();
        let spare_total: f32 = spare.iter().sum();
        let given = needed.min(spare_total);
        kept_new = kept
            .iter()
            .enumerate()
            .map(|(i, &px)| if spare_total > 0.0 { px - spare[i] * (given / spare_total) } else { px })
            .collect();
        room = to - kept_new.iter().sum::<f32>();
    }

    let flex_count = keep.iter().filter(|&&k| !k).count().max(1) as f32;
    let next: Vec<f32> = old
        .iter()
        .enumerate()
        .map(|(i, &px)| {
            if keep.get(i).copied().unwrap_or(false) {
                kept_new[i].max(0.0)
            } else if flexible_old > 0.0 {
                ((px / flexible_old) * room).max(0.0)
            } else {
                (room / flex_count).max(0.0)
            }
        })
        .collect();
    let total: f32 = next.iter().sum();
    let norm = if total > 0.0 { total } else { 1.0 };
    next.into_iter().map(|v| v / norm).collect()
}
