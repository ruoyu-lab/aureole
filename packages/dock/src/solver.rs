//! 纯函数式像素布局求解器。
//!
//! 给定 [`LayoutState`] 与工作台容器尺寸，计算每个可见主网格组的外框/标题栏/内容区矩形、
//! 每条可拖动分隔线（[`SolvedSash`]）的精确位置与约束，以及 `keeps_size` 面板在容器缩放时的份额重算。

use std::collections::BTreeMap;

use crate::options::{DEFAULT_VERTICAL_TAB_WIDTH, SingleTabHeader, TabPosition};
use crate::constraints::{DockInsets, DockLimits, keeps_size, max_size_of_for, min_size_of_for, resized_sizes};
use crate::model::{DockRect, DockSize, FloatingGroup, LayoutNode, LayoutState, PopoutWindow, SplitDirection};
use crate::ops::{self, is_hidden_node};

/// 求解后的单个面板组几何矩形（工作台局部坐标）。
#[derive(Clone, Debug, PartialEq)]
pub struct SolvedGroup {
    /// 组 ID。
    pub id: String,
    /// 组整体外框。
    pub rect: DockRect,
    /// 标签栏矩形（在单标签隐藏标题栏时为 `None`）。
    pub header: Option<DockRect>,
    /// 面板内容区域矩形。
    pub content: DockRect,
}

/// 求解后的可拖动分隔线（位于同一 [`SplitNode`](crate::SplitNode) 内两个可见相邻子节点之间）。
#[derive(Clone, Debug, PartialEq)]
pub struct SolvedSash {
    /// 稳定键（`"{split_id}:{left_index}:{right_index}"`）。
    pub key: String,
    /// 所属分割节点 ID。
    pub split_id: String,
    /// 所属分割方向（`Row` 对应竖向分隔线左右拖，`Column` 对应横向分隔线上下拖）。
    pub direction: SplitDirection,
    /// 左侧（或上侧）子节点在 `split.children` 中的索引。
    pub left_index: usize,
    /// 右侧（或下侧）子节点在 `split.children` 中的索引。
    pub right_index: usize,
    /// 分隔线几何矩形。
    pub rect: DockRect,
    /// 左侧（或上侧）子节点当前主轴像素长度。
    pub left_length: f32,
    /// 右侧（或下侧）子节点当前主轴像素长度。
    pub right_length: f32,
    /// 左侧（或上侧）子节点允许的最小主轴像素长度。
    pub least_left: f32,
    /// 右侧（或下侧）子节点允许的最小主轴像素长度。
    pub least_right: f32,
    /// 左侧（或上侧）子节点允许的最大主轴像素长度；无上限时为 `None`。
    pub most_left: Option<f32>,
    /// 右侧（或下侧）子节点允许的最大主轴像素长度；无上限时为 `None`。
    pub most_right: Option<f32>,
    /// 两侧子节点在 `split.sizes` 中占比之和。
    pub combined_share: f32,
}

/// 求解后的分割容器主轴可用长度（扣除分隔线后，用于 `keeps_size` 缩放计算）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SolvedSplit {
    /// 分割方向。
    pub direction: SplitDirection,
    /// 扣除分隔线后的可用主轴长度。
    pub available_length: f32,
}

/// 一次主网格像素求解的全部结果。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridSolution {
    /// 所有可见主网格组的几何矩形（按阅读顺序）。
    pub groups: Vec<SolvedGroup>,
    /// 所有可见分隔线。
    pub sashes: Vec<SolvedSash>,
    /// 每个分割节点的主轴可用长度表（按 `split_id` 索引）。
    pub splits: BTreeMap<String, SolvedSplit>,
}

impl GridSolution {
    /// 按组 ID 查找已求解的网格组矩形。
    pub fn group(&self, id: &str) -> Option<&SolvedGroup> {
        self.groups.iter().find(|g| g.id == id)
    }
}

/// 按标签栏位置与厚度切分一个组的外框为 `(header, content)`：
/// - `Top` / `Bottom` 时 `header_extent` 为标题栏高度；
/// - `Left` / `Right` 时 `header_extent` 为竖向标题栏宽度。
pub fn split_group_rect(rect: DockRect, header_extent: f32, tab_position: TabPosition, show_header: bool) -> (Option<DockRect>, DockRect) {
    if !show_header || header_extent <= 0.0 {
        return (None, rect);
    }
    match tab_position {
        TabPosition::Top => {
            let hh = header_extent.min(rect.height).max(0.0);
            let ch = (rect.height - hh).max(0.0);
            (
                Some(DockRect::new(rect.x, rect.y, rect.width, hh)),
                DockRect::new(rect.x, rect.y + hh, rect.width, ch),
            )
        }
        TabPosition::Bottom => {
            let hh = header_extent.min(rect.height).max(0.0);
            let ch = (rect.height - hh).max(0.0);
            (
                Some(DockRect::new(rect.x, rect.y + ch, rect.width, hh)),
                DockRect::new(rect.x, rect.y, rect.width, ch),
            )
        }
        TabPosition::Left => {
            let hw = header_extent.min(rect.width).max(0.0);
            let cw = (rect.width - hw).max(0.0);
            (
                Some(DockRect::new(rect.x, rect.y, hw, rect.height)),
                DockRect::new(rect.x + hw, rect.y, cw, rect.height),
            )
        }
        TabPosition::Right => {
            let hw = header_extent.min(rect.width).max(0.0);
            let cw = (rect.width - hw).max(0.0);
            (
                Some(DockRect::new(rect.x + cw, rect.y, hw, rect.height)),
                DockRect::new(rect.x, rect.y, cw, rect.height),
            )
        }
    }
}

fn inset_rect(rect: DockRect, inset: f32) -> DockRect {
    let b = inset.max(0.0);
    if b <= 0.0 {
        return rect;
    }
    DockRect::new(rect.x + b, rect.y + b, (rect.width - b * 2.0).max(0.0), (rect.height - b * 2.0).max(0.0))
}

/// 四边各自内缩
fn inset_sides(rect: DockRect, inset: DockInsets) -> DockRect {
    let DockInsets { top, right, bottom, left } = inset.non_negative();
    DockRect::new(rect.x + left, rect.y + top, (rect.width - left - right).max(0.0), (rect.height - top - bottom).max(0.0))
}

/// 求解浮动组的外框、标题栏与面板内容区（内容区自动内缩 `border` 像素以贴合圆角边框；
/// `header_extent` 在上下标签栏下为标题栏高度，在左右竖向标签栏下为竖向标签栏宽度）。
pub fn solve_floating(entry: &FloatingGroup, header_extent: f32, tab_position: TabPosition, border: f32) -> SolvedGroup {
    let inner = inset_rect(entry.rect, border);
    let (header, content) = split_group_rect(inner, header_extent, tab_position, true);
    SolvedGroup { id: entry.group.id.clone(), rect: entry.rect, header, content }
}

/// 求解主网格布局的全部可见组与分隔线坐标（工作台局部坐标，原点在 `(0, 0)`；竖向标签栏默认宽 `140.0`）。
pub fn solve_grid(
    layout: &LayoutState,
    size: DockSize,
    limits: DockLimits,
    single_tab_header: SingleTabHeader,
    tab_position: TabPosition,
    border: f32,
) -> GridSolution {
    solve_grid_with_tab_width(layout, size, limits, single_tab_header, tab_position, DEFAULT_VERTICAL_TAB_WIDTH, border)
}

/// 求解主网格布局的全部可见组与分隔线坐标，支持自定义竖向标签栏宽度 `vertical_tab_width`。
pub fn solve_grid_with_tab_width(
    layout: &LayoutState,
    size: DockSize,
    limits: DockLimits,
    single_tab_header: SingleTabHeader,
    tab_position: TabPosition,
    vertical_tab_width: f32,
    border: f32,
) -> GridSolution {
    let Some(root) = layout.root.as_ref() else {
        return GridSolution::default();
    };
    solve_tree_with_tab_width(root, size, layout, limits, single_tab_header, tab_position, vertical_tab_width, border)
}

/// 求解单个独立窗口的分割树布局（窗口局部坐标，原点在 `(0, 0)`）。
///
/// 独立窗口只有唯一一个组时始终保留标题栏，确保用户随时可以把标签拖回主工作台或拖出拆分；
/// 四边均直接贴着系统窗口边缘，不继承主窗口因顶栏、侧栏、状态栏而设的非对称留白，
/// 统一按各边留白的最大值对称内缩（四边全相等时保持原值不变）。
pub fn solve_popout(
    window: &PopoutWindow,
    size: DockSize,
    layout: &LayoutState,
    limits: DockLimits,
    single_tab_header: SingleTabHeader,
    tab_position: TabPosition,
    border: f32,
) -> GridSolution {
    solve_popout_with_tab_width(window, size, layout, limits, single_tab_header, tab_position, DEFAULT_VERTICAL_TAB_WIDTH, border)
}

/// 求解单个独立窗口的分割树布局，支持自定义竖向标签栏宽度 `vertical_tab_width`。
pub fn solve_popout_with_tab_width(
    window: &PopoutWindow,
    size: DockSize,
    layout: &LayoutState,
    limits: DockLimits,
    single_tab_header: SingleTabHeader,
    tab_position: TabPosition,
    vertical_tab_width: f32,
    border: f32,
) -> GridSolution {
    let header_mode = if matches!(window.root, LayoutNode::Group(_)) { SingleTabHeader::Show } else { single_tab_header };
    let popout_limits = DockLimits { padding: DockInsets::all(limits.padding.non_negative().max_side()), ..limits };
    solve_tree_with_tab_width(&window.root, size, layout, popout_limits, header_mode, tab_position, vertical_tab_width, border)
}

/// 求解任意一棵分割树（主网格或独立窗口）的全部可见组与分隔线坐标（竖向标签栏默认宽 `140.0`）。
pub fn solve_tree(
    root: &LayoutNode,
    size: DockSize,
    layout: &LayoutState,
    limits: DockLimits,
    single_tab_header: SingleTabHeader,
    tab_position: TabPosition,
    border: f32,
) -> GridSolution {
    solve_tree_with_tab_width(root, size, layout, limits, single_tab_header, tab_position, DEFAULT_VERTICAL_TAB_WIDTH, border)
}

/// 求解任意一棵分割树的全部可见组与分隔线坐标，支持自定义竖向标签栏宽度 `vertical_tab_width`。
pub fn solve_tree_with_tab_width(
    root: &LayoutNode,
    size: DockSize,
    layout: &LayoutState,
    limits: DockLimits,
    single_tab_header: SingleTabHeader,
    tab_position: TabPosition,
    vertical_tab_width: f32,
    border: f32,
) -> GridSolution {
    let mut solution = GridSolution::default();
    if size.width <= 0.0 || size.height <= 0.0 {
        return solution;
    }

    let full = inset_sides(DockRect::new(0.0, 0.0, size.width, size.height), limits.padding);
    if full.is_empty() {
        return solution;
    }
    let hide_single = single_tab_header == SingleTabHeader::Hide;
    let header_extent = if tab_position.is_vertical() { vertical_tab_width.max(0.0) } else { limits.header_height };

    if let Some(max_id) = layout.maximized.as_deref()
        && let Some(group) = ops::grid_groups(Some(root)).into_iter().find(|g| g.id == max_id)
        && !group.hidden
    {
        let show_header = !(hide_single && group.panels.len() == 1);
        let inner = inset_rect(full, border);
        let (header, content) = split_group_rect(inner, header_extent, tab_position, show_header);
        solution.groups.push(SolvedGroup { id: group.id.clone(), rect: full, header, content });
        return solution;
    }

    solve_node(root, full, layout, limits, hide_single, tab_position, header_extent, border, &mut solution);
    solution
}

fn solve_node(
    node: &LayoutNode,
    rect: DockRect,
    layout: &LayoutState,
    limits: DockLimits,
    hide_single: bool,
    tab_position: TabPosition,
    header_extent: f32,
    border: f32,
    out: &mut GridSolution,
) {
    if is_hidden_node(node) || rect.is_empty() {
        return;
    }
    match node {
        LayoutNode::Group(group) => {
            let show_header = !(hide_single && group.panels.len() == 1);
            let inner = inset_rect(rect, border);
            let (header, content) = split_group_rect(inner, header_extent, tab_position, show_header);
            out.groups.push(SolvedGroup { id: group.id.clone(), rect, header, content });
        }
        LayoutNode::Split(split) => {
            let visible_indices: Vec<usize> = split
                .children
                .iter()
                .enumerate()
                .filter_map(|(i, child)| (!is_hidden_node(child)).then_some(i))
                .collect();
            if visible_indices.is_empty() {
                return;
            }
            let row = split.direction == SplitDirection::Row;
            let total_axis = if row { rect.width } else { rect.height };
            let gaps = (visible_indices.len().saturating_sub(1)) as f32 * limits.gap;
            let available = (total_axis - gaps).max(0.0);
            out.splits.insert(split.id.clone(), SolvedSplit { direction: split.direction, available_length: available });

            let raw_shares: Vec<f32> = visible_indices
                .iter()
                .map(|&i| split.sizes.get(i).copied().unwrap_or(1.0 / split.children.len().max(1) as f32).max(0.0))
                .collect();
            let leasts: Vec<f32> = visible_indices
                .iter()
                .map(|&i| {
                    let s = min_size_of_for(&split.children[i], layout, limits, hide_single, tab_position, header_extent);
                    if row { s.width } else { s.height }
                })
                .collect();
            let mosts: Vec<Option<f32>> = visible_indices
                .iter()
                .map(|&i| {
                    let (mw, mh) = max_size_of_for(&split.children[i], layout, limits, hide_single, tab_position, header_extent);
                    if row { mw } else { mh }
                })
                .collect();
            let lengths = distribute_lengths(available, &raw_shares, &leasts, &mosts);

            let mut cursor = if row { rect.x } else { rect.y };
            for pos in 0..visible_indices.len() {
                let child_idx = visible_indices[pos];
                let len = lengths[pos];
                let child_rect = if row {
                    DockRect::new(cursor, rect.y, len, rect.height)
                } else {
                    DockRect::new(rect.x, cursor, rect.width, len)
                };
                solve_node(&split.children[child_idx], child_rect, layout, limits, hide_single, tab_position, header_extent, border, out);
                cursor += len;

                if pos + 1 < visible_indices.len() {
                    let right_idx = visible_indices[pos + 1];
                    let sash_rect = if row {
                        DockRect::new(cursor, rect.y, limits.gap, rect.height)
                    } else {
                        DockRect::new(rect.x, cursor, rect.width, limits.gap)
                    };
                    let share_l = split.sizes.get(child_idx).copied().unwrap_or(0.0);
                    let share_r = split.sizes.get(right_idx).copied().unwrap_or(0.0);
                    out.sashes.push(SolvedSash {
                        key: format!("{}:{}:{}", split.id, child_idx, right_idx),
                        split_id: split.id.clone(),
                        direction: split.direction,
                        left_index: child_idx,
                        right_index: right_idx,
                        rect: sash_rect,
                        left_length: len,
                        right_length: lengths[pos + 1],
                        least_left: leasts[pos],
                        least_right: leasts[pos + 1],
                        most_left: mosts[pos],
                        most_right: mosts[pos + 1],
                        combined_share: share_l + share_r,
                    });
                    cursor += limits.gap;
                }
            }
        }
    }
}

/// 将 `available` 像素按权重 `shares` 分配给各可见子项，并在总空间足够时保证每项位于 `[leasts[i], mosts[i]]` 内，
/// 超过最大尺寸的子项会被钳制，并将多余空间按比例分给尚未受限的兄弟。
fn distribute_lengths(available: f32, shares: &[f32], leasts: &[f32], mosts: &[Option<f32>]) -> Vec<f32> {
    let n = shares.len();
    if n == 0 {
        return Vec::new();
    }
    if available <= 0.0 {
        return vec![0.0; n];
    }

    let least_sum: f32 = leasts.iter().copied().sum();
    if least_sum >= available {
        // 空间极窄，小于全部最小尺寸之和时按最小尺寸等比缩放，避免越出工作台
        let scale = if least_sum > 0.0 { available / least_sum } else { 0.0 };
        return leasts.iter().map(|&l| l * scale).collect();
    }

    let eff_mosts: Vec<Option<f32>> = (0..n).map(|i| mosts[i].map(|m| m.max(leasts[i]))).collect();
    let enforce_max = eff_mosts.iter().try_fold(0.0f32, |acc, m| m.map(|v| acc + v)).is_none_or(|sum| sum > available);

    let share_sum: f32 = shares.iter().copied().sum();
    let weights: Vec<f32> = if share_sum > 0.0 {
        shares.iter().map(|&s| s.max(0.0)).collect()
    } else {
        vec![1.0; n]
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Pin { Free, Min, Max }

    let mut pins = vec![Pin::Free; n];
    let mut lengths = vec![0.0f32; n];

    if weights.iter().any(|&w| w > 0.0) {
        for i in 0..n {
            if weights[i] <= 0.0 {
                pins[i] = Pin::Min;
                lengths[i] = leasts[i];
            }
        }
    }

    for _ in 0..=n {
        let mut fixed = 0.0f32;
        let mut free_weight = 0.0f32;
        let mut free_count = 0usize;
        for i in 0..n {
            match pins[i] {
                Pin::Min => {
                    lengths[i] = leasts[i];
                    fixed += leasts[i];
                }
                Pin::Max => {
                    let hi = eff_mosts[i].unwrap_or(leasts[i]);
                    lengths[i] = hi;
                    fixed += hi;
                }
                Pin::Free => {
                    free_weight += weights[i];
                    free_count += 1;
                }
            }
        }
        if free_count == 0 {
            break;
        }
        let remaining = (available - fixed).max(0.0);
        let mut clamped_sum = 0.0f32;
        let mut any_below = false;
        let mut any_above = false;
        for i in 0..n {
            if pins[i] == Pin::Free {
                let raw = if free_weight > 0.0 {
                    remaining * (weights[i] / free_weight)
                } else {
                    remaining / free_count as f32
                };
                lengths[i] = raw;
                let lo = leasts[i];
                let hi = if enforce_max { eff_mosts[i].unwrap_or(f32::INFINITY) } else { f32::INFINITY };
                if raw < lo - 1e-4 {
                    any_below = true;
                }
                if raw > hi + 1e-4 {
                    any_above = true;
                }
                clamped_sum += raw.clamp(lo, hi);
            }
        }
        if !any_below && !any_above {
            break;
        }

        let diff = clamped_sum - remaining;
        if diff > 1e-4 {
            let mut pinned_any = false;
            for i in 0..n {
                if pins[i] == Pin::Free && lengths[i] < leasts[i] - 1e-4 {
                    pins[i] = Pin::Min;
                    lengths[i] = leasts[i];
                    pinned_any = true;
                }
            }
            if !pinned_any {
                break;
            }
        } else if diff < -1e-4 && enforce_max {
            let mut pinned_any = false;
            for i in 0..n {
                if pins[i] == Pin::Free && eff_mosts[i].is_some_and(|hi| lengths[i] > hi + 1e-4) {
                    pins[i] = Pin::Max;
                    lengths[i] = eff_mosts[i].unwrap();
                    pinned_any = true;
                }
            }
            if !pinned_any {
                break;
            }
        } else {
            for i in 0..n {
                if pins[i] == Pin::Free {
                    let lo = leasts[i];
                    let hi = if enforce_max { eff_mosts[i].unwrap_or(f32::INFINITY) } else { f32::INFINITY };
                    lengths[i] = lengths[i].clamp(lo, hi);
                }
            }
            break;
        }
    }
    lengths
}

/// 拖动分隔线移动 `delta` 像素后，计算该分割节点新的全部子节点占比（同时受两侧最小与最大尺寸约束）。
pub fn resize_sash_shares(layout: &LayoutState, sash: &SolvedSash, delta: f32) -> Option<Vec<f32>> {
    let split = ops::find_split_anywhere(layout, &sash.split_id)?;
    let pair = sash.left_length + sash.right_length;
    if pair <= 0.0 || pair < sash.least_left + sash.least_right {
        return None;
    }
    let mut lo = sash.least_left;
    let mut hi = pair - sash.least_right;
    if let Some(most_left) = sash.most_left {
        hi = hi.min(most_left);
    }
    if let Some(most_right) = sash.most_right {
        lo = lo.max(pair - most_right);
    }
    if lo > hi + 1e-3 {
        return None;
    }
    let hi = hi.max(lo);
    let moved = (sash.left_length + delta).clamp(lo, hi);
    let mut sizes = split.sizes.clone();
    if sash.left_index >= sizes.len() || sash.right_index >= sizes.len() {
        return None;
    }
    let left_share = sash.combined_share * (moved / pair);
    sizes[sash.left_index] = left_share;
    sizes[sash.right_index] = (sash.combined_share - left_share).max(0.0);
    Some(sizes)
}

/// 容器尺寸发生变化时，为包含 `keeps_size` 子节点的分割容器重新计算占比，保持固定面板像素宽/高不变。
pub fn adapt_layout_for_resize(
    layout: &LayoutState,
    prev_splits: &BTreeMap<String, SolvedSplit>,
    next_splits: &BTreeMap<String, SolvedSplit>,
    limits: DockLimits,
    single_tab_header: SingleTabHeader,
) -> Option<LayoutState> {
    adapt_layout_for_resize_for(layout, prev_splits, next_splits, limits, single_tab_header, TabPosition::Top, limits.header_height)
}

/// 容器尺寸发生变化时，按标签栏位置与厚度为包含 `keeps_size` 子节点的分割容器重新计算占比。
pub fn adapt_layout_for_resize_for(
    layout: &LayoutState,
    prev_splits: &BTreeMap<String, SolvedSplit>,
    next_splits: &BTreeMap<String, SolvedSplit>,
    limits: DockLimits,
    single_tab_header: SingleTabHeader,
    tab_position: TabPosition,
    header_extent: f32,
) -> Option<LayoutState> {
    let hide_single = single_tab_header == SingleTabHeader::Hide;
    let mut updated = layout.clone();
    let mut changed = false;

    for (split_id, next_info) in next_splits {
        let Some(prev_info) = prev_splits.get(split_id) else {
            continue;
        };
        if (prev_info.available_length - next_info.available_length).abs() < 0.5 {
            continue;
        }
        let Some(split) = ops::find_split_anywhere(&updated, split_id).cloned() else {
            continue;
        };
        let visible_indices: Vec<usize> = split
            .children
            .iter()
            .enumerate()
            .filter_map(|(i, c)| (!is_hidden_node(c)).then_some(i))
            .collect();
        let keep_flags: Vec<bool> = visible_indices.iter().map(|&i| keeps_size(&split.children[i], &updated)).collect();
        if !keep_flags.iter().any(|&k| k) || keep_flags.iter().all(|&k| k) {
            continue;
        }

        let row = split.direction == SplitDirection::Row;
        let vis_shares: Vec<f32> = visible_indices.iter().map(|&i| split.sizes.get(i).copied().unwrap_or(0.0)).collect();
        let total: f32 = vis_shares.iter().sum();
        let norm = if total > 0.0 { total } else { 1.0 };
        let normalized: Vec<f32> = vis_shares.iter().map(|&s| s / norm).collect();
        let leasts: Vec<f32> = visible_indices
            .iter()
            .map(|&i| {
                let s = min_size_of_for(&split.children[i], &updated, limits, hide_single, tab_position, header_extent);
                if row { s.width } else { s.height }
            })
            .collect();
        let next_vis = resized_sizes(&normalized, &keep_flags, &leasts, prev_info.available_length, next_info.available_length);
        let mut sizes = split.sizes.clone();
        for (pos, &child_idx) in visible_indices.iter().enumerate() {
            sizes[child_idx] = next_vis[pos] * total;
        }
        updated = ops::set_sizes(&updated, split_id, &sizes);
        changed = true;
    }

    changed.then_some(updated)
}
