//! 无头交互层：提供独立于 [`DockView`](crate::DockView) 的拖放状态类型、落点命中算法、
//! 浮动窗口八向缩放、保活面板集合推导与面板内容矩形求解。
//!
//! 默认的 [`DockView`](crate::DockView) 内部直接复用本模块与 [`Dock`](crate::Dock) 的公开无头交互方法；
//! 当你需要完全替换默认工作台外观、手写自己的标签栏/分组框/浮层时，只需基于本模块与
//! [`crate::solver`]、[`Dock`](crate::Dock) 搭建界面，即可保留全部拖放拆分、标签滑行换位、
//! 撕出独立窗口、分隔条缩放与浮动窗口八向缩放能力，而无需重写任何交互状态机。

use aureole::Cursor;

use crate::controller::{floating_border_inset, group_border_inset};
use crate::drag::targets::{self, Probe, Reach};
use crate::model::{DockRect, DockSize, GroupLocation, LayoutState, RenderMode};
use crate::ops;
use crate::options::DockOptions;
use crate::solver::{self, GridSolution};

pub use crate::drag::surface::Surface;
pub use crate::drag::targets::DropTarget;
pub use crate::drag::{DragCarrier, DragSubject};
pub use crate::options::DockKeyAction;

/// 当前正在进行的拖拽会话只读快照，供自定义工作台渲染预览框、插入线、跟手浮标与标签淡化态。
#[derive(Clone, Debug, PartialEq)]
pub struct DragSnapshot {
    /// 正在拖动的对象（单标签、整组或外部面板）。
    pub subject: DragSubject,
    /// 被拖动对象原本所属的组 ID（外部拖入时为 `None`）。
    pub source_group: Option<String>,
    /// 本次拖动涉及的全部面板元数据（可用于渲染自定义浮标内容）。
    pub dragged_panels: Vec<crate::model::PanelState>,
    /// 当前随指针移动的承载形态。
    pub carrier: DragCarrier,
    /// 当前命中的停靠落点。
    pub target: DropTarget,
    /// 指针当前所在的屏幕逻辑像素坐标。
    pub pointer_screen: [f32; 2],
    /// 发起本次手势的来源窗口。
    pub origin_surface: Surface,
    /// 跟手浮标应当渲染在哪个窗口、哪个窗口坐标（不需要显示浮标时为 `None`）。
    pub ghost: Option<(Surface, [f32; 2])>,
}

impl DragSnapshot {
    /// 指定标签是否已被拉离标签栏进入自由停靠态（默认界面据此淡化原标签）。
    pub fn is_lifting(&self, panel_id: &str) -> bool {
        self.ghost.is_some() && matches!(&self.subject, DragSubject::Panel(id) if id == panel_id)
    }

    /// 默认跟手浮标的文字标签（多面板时以 `" · "` 拼接）。
    pub fn ghost_label(&self) -> String {
        self.dragged_panels.iter().map(|p| p.title.as_str()).collect::<Vec<_>>().join(" · ")
    }
}

/// 浮动窗口的八向缩放边界与边角方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResizeEdge {
    /// 上边。
    Top,
    /// 下边。
    Bottom,
    /// 左边。
    Left,
    /// 右边。
    Right,
    /// 左上角。
    TopLeft,
    /// 右上角。
    TopRight,
    /// 左下角。
    BottomLeft,
    /// 右下角。
    BottomRight,
}

impl ResizeEdge {
    /// 全部八个缩放方向（四边 + 四角）。
    pub const ALL: [Self; 8] = [
        Self::Top,
        Self::Bottom,
        Self::Right,
        Self::Left,
        Self::TopRight,
        Self::TopLeft,
        Self::BottomRight,
        Self::BottomLeft,
    ];

    /// 对应方向应当展示的系统缩放光标。
    pub fn cursor(self) -> Cursor {
        match self {
            Self::Top | Self::Bottom => Cursor::ResizeVertical,
            Self::Right | Self::Left => Cursor::ResizeHorizontal,
            Self::TopLeft | Self::BottomRight => Cursor::ResizeDiagonal,
            Self::TopRight | Self::BottomLeft => Cursor::ResizeAntiDiagonal,
        }
    }

    /// 简短方位标识（`"n"` / `"s"` / `"e"` / `"w"` / `"ne"` / `"nw"` / `"se"` / `"sw"`），适合拼接元素名。
    pub fn tag(self) -> &'static str {
        match self {
            Self::Top => "n",
            Self::Bottom => "s",
            Self::Right => "e",
            Self::Left => "w",
            Self::TopRight => "ne",
            Self::TopLeft => "nw",
            Self::BottomRight => "se",
            Self::BottomLeft => "sw",
        }
    }

    /// 按浮动窗口矩形、边条厚度与边角方块尺寸计算该方向缩放热区的几何矩形。
    pub fn handle_rect(self, rect: DockRect, edge_thickness: f32, corner_size: f32) -> DockRect {
        let edge = edge_thickness.max(0.0);
        let corner = corner_size.max(0.0);
        let inner_w = (rect.width - corner * 2.0).max(0.0);
        let inner_h = (rect.height - corner * 2.0).max(0.0);
        match self {
            Self::Top => DockRect::new(rect.x + corner, rect.y, inner_w, edge),
            Self::Bottom => DockRect::new(rect.x + corner, rect.bottom() - edge, inner_w, edge),
            Self::Left => DockRect::new(rect.x, rect.y + corner, edge, inner_h),
            Self::Right => DockRect::new(rect.right() - edge, rect.y + corner, edge, inner_h),
            Self::TopLeft => DockRect::new(rect.x, rect.y, corner, corner),
            Self::TopRight => DockRect::new(rect.right() - corner, rect.y, corner, corner),
            Self::BottomLeft => DockRect::new(rect.x, rect.bottom() - corner, corner, corner),
            Self::BottomRight => DockRect::new(rect.right() - corner, rect.bottom() - corner, corner, corner),
        }
    }
}

/// 在单个窗口（主工作台或某个独立窗口）的已求解布局上执行纯函数式拖放落点命中。
///
/// - `bounds` 为目标工作台（或独立窗口）的逻辑矩形；若原点非 `(0, 0)`，返回的预览矩形也会平移到该坐标系；
/// - `point` 为指针在与 `bounds` 同一坐标系下的位置；
/// - 无有效停靠落点（如在容器外、命中被整组拖走的原组自身等）时返回 `None`。
///
/// 需要结合各标签精确矩形计算标签栏插入下标、或需要跨窗口 Z 序与拖出成窗协调时，
/// 请使用 [`Dock::begin_drag`](crate::Dock::begin_drag) / [`Dock::update_drag`](crate::Dock::update_drag) /
/// [`Dock::end_drag`](crate::Dock::end_drag)。
pub fn hit_drop_target(
    layout: &LayoutState,
    solution: &GridSolution,
    surface: &Surface,
    bounds: DockRect,
    point: [f32; 2],
    subject: &DragSubject,
    options: &DockOptions,
) -> Option<DropTarget> {
    if bounds.is_empty() {
        return None;
    }
    let (source, panel, whole, strong) = match subject {
        DragSubject::Panel(id) => {
            let group = ops::group_of_panel(layout, id);
            let gid = group.map(|g| g.id.as_str());
            let alone = group.is_some_and(|g| g.panels.len() <= 1);
            (gid, Some(id.as_str()), alone, false)
        }
        DragSubject::Group(gid) => {
            let detached = ops::is_floating(layout, gid) || ops::is_sole_popout_group(layout, gid);
            (Some(gid.as_str()), None, true, detached)
        }
        DragSubject::External(_) => (None, None, true, false),
    };
    let probe = Probe { source, panel, whole };
    let reach = if strong { Reach::Strong } else { Reach::Full };
    let local = [point[0] - bounds.x, point[1] - bounds.y];
    let target = targets::hit_in_surface(layout, solution, surface, bounds, local, &probe, reach, options, None);
    match target {
        DropTarget::None => None,
        other => Some(other),
    }
}

/// 按指定方向与位移计算浮动窗口缩放后的新矩形，并自动钳制在最小尺寸与容器边界内。
///
/// - `origin`：手势开始时浮动窗口的原始矩形（工作台局部坐标）；
/// - `edge`：正在拖动的边或角；
/// - `delta`：相对手势起点的 `[dx, dy]` 位移（逻辑像素）；
/// - `min_size`：浮动窗口允许缩到的最小尺寸；
/// - `container`：工作台容器尺寸（宽或高 `<= 0` 时该轴按不限制上限处理）。
pub fn resize_floating_rect(
    origin: DockRect,
    edge: ResizeEdge,
    delta: [f32; 2],
    min_size: DockSize,
    container: DockSize,
) -> DockRect {
    resize_floating_rect_clamped(origin, edge, delta, min_size, (None, None), container)
}

/// 按指定方向与位移计算浮动窗口缩放后的新矩形，同时钳制在最小尺寸、最大尺寸与容器边界内。
///
/// - `max_size`：浮动窗口外框允许扩到的 `(最大宽, 最大高)`，对应轴为 `None` 时仅受容器边界限制。
pub fn resize_floating_rect_clamped(
    origin: DockRect,
    edge: ResizeEdge,
    delta: [f32; 2],
    min_size: DockSize,
    max_size: (Option<f32>, Option<f32>),
    container: DockSize,
) -> DockRect {
    let [dx, dy] = delta;
    let right = origin.right();
    let bottom = origin.bottom();
    let mut x = origin.x;
    let mut y = origin.y;
    let mut w = origin.width;
    let mut h = origin.height;
    let min_w = min_size.width.max(0.0);
    let min_h = min_size.height.max(0.0);
    let max_w = max_size.0.map(|v| v.max(min_w));
    let max_h = max_size.1.map(|v| v.max(min_h));
    let room_w = if container.width > 0.0 { container.width } else { 10_000.0 };
    let room_h = if container.height > 0.0 { container.height } else { 10_000.0 };

    if matches!(edge, ResizeEdge::Right | ResizeEdge::TopRight | ResizeEdge::BottomRight) {
        let hi = (room_w - x).max(min_w);
        let hi = max_w.map_or(hi, |m| hi.min(m));
        w = (origin.width + dx).clamp(min_w, hi);
    }
    if matches!(edge, ResizeEdge::Bottom | ResizeEdge::BottomRight | ResizeEdge::BottomLeft) {
        let hi = (room_h - y).max(min_h);
        let hi = max_h.map_or(hi, |m| hi.min(m));
        h = (origin.height + dy).clamp(min_h, hi);
    }
    if matches!(edge, ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft) {
        let min_x = max_w.map_or(0.0, |m| (right - m).max(0.0));
        let max_x = (right - min_w).max(min_x);
        x = (origin.x + dx).clamp(min_x, max_x);
        w = (right - x).clamp(min_w, max_w.unwrap_or(f32::INFINITY));
    }
    if matches!(edge, ResizeEdge::Top | ResizeEdge::TopRight | ResizeEdge::TopLeft) {
        let min_y = max_h.map_or(0.0, |m| (bottom - m).max(0.0));
        let max_y = (bottom - min_h).max(min_y);
        y = (origin.y + dy).clamp(min_y, max_y);
        h = (bottom - y).clamp(min_h, max_h.unwrap_or(f32::INFINITY));
    }
    DockRect::new(x, y, w, h)
}

/// 计算指定窗口（主工作台或某个独立窗口）当前应当挂载的面板 ID 列表（按各面板的 [`RenderMode`] 与可见性过滤）。
///
/// 自定义工作台可用本函数驱动扁平保活面板层，使面板在跨组拖动、拆分与浮动时绝不重建。
pub fn mounted_panels(layout: &LayoutState, surface: &Surface, default_mode: RenderMode) -> Vec<String> {
    let visible = ops::visible_panels(layout);
    match surface {
        Surface::Main => layout
            .panels
            .iter()
            .filter_map(|(id, panel)| {
                let group = ops::group_of_panel(layout, id)?;
                let loc = ops::location_of(layout, &group.id)?;
                if loc == GroupLocation::Popout {
                    return None;
                }
                let mode = panel.render_mode.unwrap_or(default_mode);
                (mode == RenderMode::Always || visible.contains(id)).then(|| id.clone())
            })
            .collect(),
        Surface::Popout(window_id) => {
            let Some(win) = layout.popouts.iter().find(|w| &w.id == window_id) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for group in ops::grid_groups(Some(&win.root)) {
                for id in &group.panels {
                    let Some(panel) = layout.panels.get(id) else {
                        continue;
                    };
                    let mode = panel.render_mode.unwrap_or(default_mode);
                    if mode == RenderMode::Always || visible.contains(id) {
                        out.push(id.clone());
                    }
                }
            }
            out
        }
    }
}

/// 计算指定面板在当前求解结果中的内容区域矩形（位于该面板所属窗口的工作台局部坐标系）。
///
/// - 面板位于主网格时，从 `solution` 查找所属组的内容矩形；
/// - 面板位于浮动窗口时，按 `options` 中的标题栏高度、标签位置与浮动边框内缩求解；
/// - 面板位于独立窗口时，优先从 `solution` 查找对应组（传入该独立窗的求解结果时命中），否则按独立窗当前尺寸回退求解。
pub fn panel_content_rect(
    layout: &LayoutState,
    solution: &GridSolution,
    panel_id: &str,
    options: &DockOptions,
) -> Option<DockRect> {
    let entry = ops::locate_panel(layout, panel_id)?;
    located_rect(layout, solution, options, entry)
}

pub(crate) fn located_rect(layout: &LayoutState, solution: &GridSolution, options: &DockOptions, entry: ops::Located<'_>) -> Option<DockRect> {
    let group = entry.group;
    match entry.owner {
        ops::Owner::Grid => solution.group(&group.id).map(|g| g.content),
        ops::Owner::Floating(_, floating) => {
            Some(solver::solve_floating(floating, options.tab_bar_extent(), options.tab_position, floating_border_inset(options)).content)
        }
        ops::Owner::Popout(win) => {
            if let Some(solved) = solution.group(&group.id) {
                return Some(solved.content);
            }
            let fallback = solver::solve_popout_with_tab_width(
                win,
                win.rect.size(),
                layout,
                options.limits,
                options.single_tab_header,
                options.tab_position,
                options.vertical_tab_width,
                group_border_inset(options),
            );
            fallback.group(&group.id).map(|g| g.content)
        }
    }
}
