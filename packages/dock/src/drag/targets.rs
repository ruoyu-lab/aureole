//! 拖放落点的命中：主工作台与任意独立窗口里的标签栏、组中央、组边缘与窗口外缘。
//! 解析出的矩形都是落点所在窗口的窗口坐标，预览层直接画。

use std::collections::BTreeMap;

use crate::controller::{Dock, floating_border_inset};
use crate::drag::surface::Surface;
use crate::geometry::{contains, edge_of, index_among, rim_of, share_of, split_box};
use crate::model::{DockPlacement, DockRect, DockSide, GroupLocation, LayoutState};
use crate::ops;
use crate::options::DockOptions;
use crate::solver::{self, GridSolution, SolvedGroup};

/// 当前指针命中解析出的停靠落点（所有预览矩形均位于落点所在窗口的窗口坐标系）。
#[derive(Clone, Debug, PartialEq)]
pub enum DropTarget {
    /// 没有有效落点：松手后留在原处（或留在当前跟手窗口内）。
    None,
    /// 停留在原标签栏内水平滑行重排。
    Along,
    /// 插入指定组标签栏的第 `index` 位，`marker` 为竖向插入指示线矩形。
    Tabs {
        /// 目标组 ID。
        group: String,
        /// 目标插入下标。
        index: usize,
        /// 落点所在窗口。
        surface: Surface,
        /// 插入竖线矩形（窗口坐标）。
        marker: DockRect,
    },
    /// 合并到指定组中央（主网格、浮动组或独立窗口内），成为最后一个标签。
    Into {
        /// 目标组 ID。
        group: String,
        /// 落点所在窗口。
        surface: Surface,
        /// 半透明预览高亮框矩形（窗口坐标）。
        rect: DockRect,
    },
    /// 拆到指定组的一侧并形成新组（主网格或独立窗口内的任意组）。
    Side {
        /// 目标组 ID。
        group: String,
        /// 拆分方位。
        side: DockSide,
        /// 新组占目标组空间的份额。
        share: f32,
        /// 落点所在窗口。
        surface: Surface,
        /// 半透明预览高亮框矩形（窗口坐标）。
        rect: DockRect,
    },
    /// 沿主工作台外缘整边停靠。
    Root {
        /// 停靠方位。
        side: DockSide,
        /// 新组占工作台空间的份额。
        share: f32,
        /// 半透明预览高亮框矩形（主窗口坐标）。
        rect: DockRect,
    },
    /// 沿某个独立窗口的外缘整边停靠（拆分整个独立窗口）。
    WindowEdge {
        /// 目标独立窗口 ID。
        window: String,
        /// 停靠方位。
        side: DockSide,
        /// 新组占整个独立窗口空间的份额。
        share: f32,
        /// 半透明预览高亮框矩形（该独立窗口坐标）。
        rect: DockRect,
    },
}

impl DropTarget {
    /// 将当前落点转换为可传递给 [`Dock::move_panel`](crate::Dock::move_panel) /
    /// [`ops::move_panel`](crate::ops::move_panel) 的 [`DockPlacement`]。
    pub fn to_placement(&self) -> Option<DockPlacement> {
        match self {
            Self::Tabs { group, index, .. } => Some(DockPlacement::Tabs { group: group.clone(), index: Some(*index) }),
            Self::Into { group, .. } => Some(DockPlacement::Tabs { group: group.clone(), index: None }),
            Self::Side { group, side, share, .. } => Some(DockPlacement::Side { group: group.clone(), side: *side, share: Some(*share) }),
            Self::Root { side, share, .. } => Some(DockPlacement::Root { side: *side, share: Some(*share) }),
            Self::WindowEdge { window, side, share, .. } => Some(DockPlacement::WindowEdge { window: window.clone(), side: *side, share: Some(*share) }),
            Self::None | Self::Along => None,
        }
    }

    /// 落点关联的目标组 ID（工作台或独立窗口外缘停靠时为 `None`）。
    pub fn group(&self) -> Option<&str> {
        match self {
            Self::Tabs { group, .. } | Self::Into { group, .. } | Self::Side { group, .. } => Some(group),
            _ => None,
        }
    }

    /// 落点所在的窗口（没有落点或正在原标签栏内滑行时为 `None`）。
    pub fn surface(&self) -> Option<Surface> {
        match self {
            Self::Tabs { surface, .. } | Self::Into { surface, .. } | Self::Side { surface, .. } => Some(surface.clone()),
            Self::Root { .. } => Some(Surface::Main),
            Self::WindowEdge { window, .. } => Some(Surface::Popout(window.clone())),
            Self::None | Self::Along => None,
        }
    }

    /// 该落点在指定窗口中应绘制的半透明停靠预览框矩形（标签插入竖线见 [`Self::marker_rect`]）。
    pub fn preview_rect(&self, surface: &Surface) -> Option<DockRect> {
        match self {
            Self::Into { surface: s, rect, .. } | Self::Side { surface: s, rect, .. } if s == surface => Some(*rect),
            Self::Root { rect, .. } if *surface == Surface::Main => Some(*rect),
            Self::WindowEdge { window, rect, .. } if *surface == Surface::Popout(window.clone()) => Some(*rect),
            _ => None,
        }
    }

    /// 若落点为指定窗口内的标签栏插入，返回竖向插入指示线矩形。
    pub fn marker_rect(&self, surface: &Surface) -> Option<DockRect> {
        match self {
            Self::Tabs { surface: s, marker, .. } if s == surface => Some(*marker),
            _ => None,
        }
    }
}

/// 拖着的是什么：决定哪些落点算数。
pub(crate) struct Probe<'a> {
    /// 被拖内容原来所在的组。
    pub(crate) source: Option<&'a str>,
    /// 拖的单个标签（插入位置不算它自己）。
    pub(crate) panel: Option<&'a str>,
    /// 拖的是整组（或原组只剩它一个）：不能落回原组。
    pub(crate) whole: bool,
}

/// 组标题栏在其所在窗口里的矩形（窗口坐标）。
pub(crate) fn header_rect(dock: &Dock, group_id: &str) -> Option<DockRect> {
    let layout = dock.layout_untracked();
    let opts = dock.inner.options.get_untracked();
    match ops::location_of(&layout, group_id)? {
        GroupLocation::Grid => {
            let root = dock.inner.root_bounds.get_untracked();
            let local = dock.inner.solution.get_untracked().group(group_id)?.header?;
            Some(DockRect::new(root.x + local.x, root.y + local.y, local.width, local.height))
        }
        GroupLocation::Floating => {
            let root = dock.inner.root_bounds.get_untracked();
            let entry = layout.floating.iter().find(|f| f.group.id == group_id)?;
            let local = solver::solve_floating(entry, opts.tab_bar_extent(), opts.tab_position, floating_border_inset(&opts)).header?;
            Some(DockRect::new(root.x + local.x, root.y + local.y, local.width, local.height))
        }
        GroupLocation::Popout => {
            if let Some(bar) = dock.inner.bar_rects.borrow().get(group_id).copied() {
                return Some(bar);
            }
            let win = ops::window_of(&layout, group_id)?;
            dock.solution_of_untracked(&Surface::Popout(win.id.clone())).group(group_id)?.header
        }
    }
}

/// 插进某组标签栏：按指针坐标（横向看 X、竖向看 Y）找插入位，`bar` 与 `pointer` 都是该组所在窗口的窗口坐标。
fn tabs_target_in(
    layout: &LayoutState,
    tab_rects: Option<&BTreeMap<String, DockRect>>,
    group_id: &str,
    surface: Surface,
    probe: &Probe<'_>,
    pointer: [f32; 2],
    bar: DockRect,
    vertical: bool,
) -> DropTarget {
    let boxes: Vec<DockRect> = tab_rects
        .and_then(|rects| {
            ops::find_group(layout, group_id).map(|g| {
                g.panels
                    .iter()
                    .filter(|id| Some(id.as_str()) != probe.panel)
                    .filter_map(|id| rects.get(id).copied())
                    .collect()
            })
        })
        .unwrap_or_default();
    if vertical {
        let middles: Vec<f32> = boxes.iter().map(|b| b.y + b.height * 0.5).collect();
        let index = index_among(&middles, pointer[1]);
        let y = boxes.get(index).map(|b| b.y).or_else(|| boxes.last().map(|b| b.bottom())).unwrap_or(bar.y + 6.0);
        let y = y.clamp(bar.y + 2.0, (bar.bottom() - 2.0).max(bar.y + 2.0));
        let marker = DockRect::new(bar.x + 4.0, y - 1.0, (bar.width - 8.0).max(8.0), 2.0);
        return DropTarget::Tabs { group: group_id.to_owned(), index, surface, marker };
    }
    let middles: Vec<f32> = boxes.iter().map(|b| b.x + b.width * 0.5).collect();
    let index = index_among(&middles, pointer[0]);
    let x = boxes.get(index).map(|b| b.x).or_else(|| boxes.last().map(|b| b.right())).unwrap_or(bar.x + 6.0);
    let x = x.clamp(bar.x + 2.0, (bar.right() - 2.0).max(bar.x + 2.0));
    let marker = DockRect::new(x - 1.0, bar.y + 4.0, 2.0, (bar.height - 8.0).max(8.0));
    DropTarget::Tabs { group: group_id.to_owned(), index, surface, marker }
}

/// 落点找得多宽。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    /// 拖标签（或分屏里的组）：标签栏插入、组边缘拆分、组中央合并、窗口外缘停靠都算。
    Full,
    /// 拖着整个独立窗或浮动窗走：只吸附标签栏、组边缘细带和窗口外缘，组中央留给窗口自由停放。
    Strong,
}

/// 拖整个窗口时组边缘细带的宽度上限（逻辑像素）。
const STRONG_EDGE: f32 = 24.0;

/// 屏幕坐标换到主工作台局部坐标。
pub(crate) fn main_local(dock: &Dock, screen: [f32; 2]) -> [f32; 2] {
    let root = dock.inner.root_bounds.get_untracked();
    let p = dock.screen_to_surface(&Surface::Main, screen);
    [p[0] - root.x, p[1] - root.y]
}

/// 按屏幕真实从前到后的窗口叠放顺序找到指针（屏幕坐标）下最顶层的可见（未最小化）窗口。
/// `except_window` 是正被拖着走的独立窗口自己。
pub(crate) fn topmost_surface_at(dock: &Dock, screen: [f32; 2], except_window: Option<&str>) -> Option<Surface> {
    dock.ordered_surfaces(except_window)
        .into_iter()
        .find(|surface| dock.surface_contains(surface, screen))
}

/// 按屏幕真实从前到后的窗口叠放顺序命中指针（屏幕坐标）下最顶层的可见窗口，并计算该窗口内的停靠落点。
/// 一旦指针落在某个可见窗口范围内（哪怕落在该窗的标题栏、工具栏或不可吸附区域），就绝不穿透命中压在它后面的窗口。
pub(crate) fn surface_target_at(
    dock: &Dock,
    screen: [f32; 2],
    except_window: Option<&str>,
    probe: &Probe<'_>,
    reach: Reach,
) -> (Option<Surface>, DropTarget) {
    let Some(surface) = topmost_surface_at(dock, screen, except_window) else {
        return (None, DropTarget::None);
    };
    let target = match &surface {
        Surface::Main => workbench_target(dock, main_local(dock, screen), probe, reach),
        Surface::Popout(wid) => single_popout_hit(dock, wid, screen, probe, reach).unwrap_or(DropTarget::None),
    };
    (Some(surface), target)
}

/// 指针（屏幕坐标）在指定未最小化独立窗口内容区内时返回 `Some(落点)`；不在窗口内或已最小化时返回 `None`。
pub(crate) fn single_popout_hit(
    dock: &Dock,
    window_id: &str,
    screen: [f32; 2],
    probe: &Probe<'_>,
    reach: Reach,
) -> Option<DropTarget> {
    let surface = Surface::Popout(window_id.to_owned());
    if dock.is_surface_minimized(&surface) {
        return None;
    }
    let bounds = dock.popout_bounds_of(window_id);
    if bounds.is_empty() {
        return None;
    }
    let local = dock.screen_to_surface(&surface, screen);
    let root = DockRect::new(0.0, 0.0, bounds.width, bounds.height);
    if !contains(root, local[0], local[1]) {
        return None;
    }
    let layout = dock.layout_untracked();
    let opts = dock.inner.options.get_untracked();
    let sol = dock.solution_of_untracked(&surface);
    let rects = dock.inner.tab_rects.borrow();
    Some(hit_in_surface(&layout, &sol, &surface, root, local, probe, reach, &opts, Some(&rects)))
}

/// 主工作台里的落点：`local` 是工作台局部坐标。浮动组（从顶到底）优先于主网格，靠工作台外缘时整边停靠；
/// 主窗口已最小化时一律返回 `DropTarget::None`。
pub(crate) fn workbench_target(dock: &Dock, local: [f32; 2], probe: &Probe<'_>, reach: Reach) -> DropTarget {
    if dock.is_surface_minimized(&Surface::Main) {
        return DropTarget::None;
    }
    let root_win = dock.inner.root_bounds.get_untracked();
    let layout = dock.layout_untracked();
    let opts = dock.inner.options.get_untracked();
    let sol = dock.inner.solution.get_untracked();
    let rects = dock.inner.tab_rects.borrow();
    hit_in_surface(&layout, &sol, &Surface::Main, root_win, local, probe, reach, &opts, Some(&rects))
}

/// 纯函数式单窗口落点命中引擎（同时供 `Dock` 实时交互与公开纯函数 [`crate::interaction::hit_drop_target`] 共用）。
pub(crate) fn hit_in_surface(
    layout: &LayoutState,
    sol: &GridSolution,
    surface: &Surface,
    bounds: DockRect,
    local: [f32; 2],
    probe: &Probe<'_>,
    reach: Reach,
    opts: &DockOptions,
    tab_rects: Option<&BTreeMap<String, DockRect>>,
) -> DropTarget {
    let [x, y] = local;
    let root = DockRect::new(0.0, 0.0, bounds.width, bounds.height);
    if root.is_empty() || !contains(root, x, y) {
        return DropTarget::None;
    }
    let offset = [bounds.x, bounds.y];
    let to_win = |r: DockRect| DockRect::new(r.x + offset[0], r.y + offset[1], r.width, r.height);

    if *surface == Surface::Main {
        let rim = rim_of(root, x, y, opts.drag.rim);
        if rim.is_some() || (reach == Reach::Full && layout.root.is_none()) {
            let side = rim.unwrap_or(DockSide::Right);
            let share = if layout.root.is_some() { share_of(root, side, opts.dock_size) } else { 1.0 };
            return DropTarget::Root { side, share, rect: to_win(split_box(root, side, share)) };
        }

        let border = floating_border_inset(opts);
        for floating in layout.floating.iter().rev() {
            let same = probe.source == Some(floating.group.id.as_str());
            // 拖着走的就是这个浮动窗自己：它压在指针下，要看它下面
            if reach == Reach::Strong && same {
                continue;
            }
            let solved = solver::solve_floating(floating, opts.tab_bar_extent(), opts.tab_position, border);
            if !contains(solved.rect, x, y) {
                continue;
            }
            if let Some(header) = solved.header
                && contains(header, x, y)
            {
                if same && probe.whole {
                    return DropTarget::None;
                }
                return tabs_target_in(
                    layout,
                    tab_rects,
                    &floating.group.id,
                    Surface::Main,
                    probe,
                    [x + offset[0], y + offset[1]],
                    to_win(header),
                    opts.tab_position.is_vertical(),
                );
            }
            return if reach == Reach::Strong || same {
                DropTarget::None
            } else {
                DropTarget::Into { group: floating.group.id.clone(), surface: Surface::Main, rect: to_win(solved.content) }
            };
        }
    }

    tree_target_in(layout, tab_rects, surface.clone(), sol, root, offset, local, probe, reach, opts)
}

/// 在一棵分割树（主网格或独立窗口）的求解结果上命中外缘、标签栏、组边缘拆分或组中央合并。
fn tree_target_in(
    layout: &LayoutState,
    tab_rects: Option<&BTreeMap<String, DockRect>>,
    surface: Surface,
    sol: &GridSolution,
    root: DockRect,
    offset: [f32; 2],
    local: [f32; 2],
    probe: &Probe<'_>,
    reach: Reach,
    opts: &DockOptions,
) -> DropTarget {
    let [x, y] = local;
    let to_win = |r: DockRect| DockRect::new(r.x + offset[0], r.y + offset[1], r.width, r.height);

    // 独立窗口外缘停靠（主工作台的外缘已在 hit_in_surface 优先处理，此处只在独立窗口或补底触发）
    if let Surface::Popout(ref wid) = surface
        && let Some(side) = rim_of(root, x, y, opts.drag.rim)
    {
        // 窗口里只有一个组且正拖着这个组的全部内容时，外缘停靠回自己毫无意义
        let sole_same = sol.groups.len() == 1 && probe.whole && probe.source == sol.groups.first().map(|g| g.id.as_str());
        if !sole_same {
            let share = share_of(root, side, opts.dock_size);
            return DropTarget::WindowEdge { window: wid.clone(), side, share, rect: to_win(split_box(root, side, share)) };
        }
    }

    let Some((solved, x, y)) = grid_group_at(sol, x, y, probe, opts.limits) else {
        return DropTarget::None;
    };
    let same = probe.source == Some(solved.id.as_str());
    if let Some(header) = solved.header
        && contains(header, x, y)
    {
        if same && probe.whole {
            return DropTarget::None;
        }
        return tabs_target_in(
            layout,
            tab_rects,
            &solved.id,
            surface,
            probe,
            [x + offset[0], y + offset[1]],
            to_win(header),
            opts.tab_position.is_vertical(),
        );
    }
    let edge = match reach {
        Reach::Full => edge_of(solved.content, x, y, opts.drag.edge),
        Reach::Strong => edge_strip_of(solved.content, x, y, STRONG_EDGE),
    };
    if let Some(side) = edge {
        if same && probe.whole {
            return DropTarget::None;
        }
        let share = share_of(solved.content, side, opts.dock_size);
        return DropTarget::Side { group: solved.id.clone(), side, share, surface, rect: to_win(split_box(solved.content, side, share)) };
    }
    if reach == Reach::Strong || same {
        DropTarget::None
    } else {
        DropTarget::Into { group: solved.id.clone(), surface, rect: to_win(solved.content) }
    }
}

/// 分隔条两侧的组之间留着一道缝（分隔条那 1px）。指针在缝里时归到离它不超过这么远的最近的组：
/// 不然慢慢拖过分隔条时落点会断一下，预览框、藏起来的窗口跟着闪
const SEAM: f32 = 6.0;

/// 指针下的分割树组，和换到这个组里面的指针位置（指针在组之间的缝里时贴到最近的组的边上；
/// 若一侧是被整组拖走的原组本身，在缝内优先归到另一侧邻居组，避免慢拖过分隔条时落点中断）。
fn grid_group_at<'a>(sol: &'a GridSolution, x: f32, y: f32, probe: &Probe<'_>, limits: crate::constraints::DockLimits) -> Option<(&'a SolvedGroup, f32, f32)> {
    if let Some(group) = sol.groups.iter().find(|g| contains(g.rect, x, y)) {
        return Some((group, x, y));
    }
    let seam = SEAM.max(limits.gap.max(limits.padding.max_side()) + 2.0);
    let gap = |r: DockRect| (r.x - x).max(x - r.right()).max(0.0).max((r.y - y).max(y - r.bottom()).max(0.0));
    let skip_self = |g: &SolvedGroup| probe.whole && probe.source == Some(g.id.as_str());
    let (group, _) = sol
        .groups
        .iter()
        .map(|g| (g, gap(g.rect)))
        .filter(|(_, d)| *d <= seam)
        .min_by(|a, b| skip_self(a.0).cmp(&skip_self(b.0)).then_with(|| a.1.total_cmp(&b.1)))?;
    let r = group.rect;
    let inside = |v: f32, lo: f32, hi: f32| v.clamp(lo, (hi - 0.5).max(lo));
    Some((group, inside(x, r.x, r.right()), inside(y, r.y, r.bottom())))
}

/// 矩形四边固定宽度上限的停靠细带。
fn edge_strip_of(rect: DockRect, x: f32, y: f32, max_px: f32) -> Option<DockSide> {
    if !contains(rect, x, y) || rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    let hx = (rect.width * 0.16).min(max_px);
    let hy = (rect.height * 0.16).min(max_px);
    [
        (DockSide::Left, (x - rect.x) / hx.max(1.0), x - rect.x <= hx),
        (DockSide::Right, (rect.right() - x) / hx.max(1.0), rect.right() - x <= hx),
        (DockSide::Top, (y - rect.y) / hy.max(1.0), y - rect.y <= hy),
        (DockSide::Bottom, (rect.bottom() - y) / hy.max(1.0), rect.bottom() - y <= hy),
    ]
    .into_iter()
    .filter(|(_, _, hit)| *hit)
    .min_by(|a, b| a.1.total_cmp(&b.1))
    .map(|(side, _, _)| side)
}
