//! 有确定列宽参照的二维布局。先分配轨道和格子，再测量自动行，最后写子项。
//! 只有所有约束都能求解时才进入放置阶段。
mod automatic;
mod frame;
mod general;
mod placement;
mod prepared;
pub(super) mod reuse;
mod tracks;
pub(super) mod subgrid;
use frame::Frame;
use prepared::{Board, Prepared};
use super::constraints;
use super::{
    TreeView,
    linear::{
        flex::{self, absolute, resolved_padding},
        simple_box,
    },
};
use crate::layout_types::{
    AlignItems, AvailableSpace, Baselines, Display, ExpandedDimension as Dim, Layout, LayoutInput,
    LayoutOutput, NodeId, Point, Position, Rect, RequestedAxis, RunMode, Size, SizingMode, Style,
};
use aureole_inline::InlineVec;

const DEFAULT: &Style = &Style::DEFAULT;
const MAX_COLUMNS: usize = crate::layout::grid::TRACK_LIMIT;
const MAX_ROWS: usize = MAX_COLUMNS;

fn alignment(mode: AlignItems) -> Option<f32> {
    match mode {
        AlignItems::NORMAL | AlignItems::STRETCH | AlignItems::START => Some(0.),
        AlignItems::CENTER => Some(0.5),
        AlignItems::END => Some(1.),
        _ => None,
    }
}

fn span(tracks: &[tracks::Track], start: usize, count: usize) -> f32 {
    tracks[start + count - 1].end - tracks[start].start
}

fn allowed(s: &Style) -> bool {
    s.display != Display::None
        && s.position == Position::Relative
        && s.inset == DEFAULT.inset
        && s.overflow == DEFAULT.overflow
}

// 固定外边距在测量自动轨道时也要计入贡献，确定轨道后再从可拉伸区域扣除。
fn margins(s: &Style, width: Option<f32>, env: crate::calc::CalcEnv) -> Option<Rect<f32>> {
    use crate::layout_types::{ExpandedLengthPercentageAuto as Edge, LengthPercentageAuto};
    if s.margin == DEFAULT.margin {
        return Some(Rect::ZERO);
    }
    let length = |v: LengthPercentageAuto| match v.expand() {
        Edge::Length(n) if n.is_finite() => Some(n),
        Edge::Auto => Some(0.),
        Edge::Percent(r) if r.is_finite() => Some(r * width.unwrap_or(0.)),
        Edge::Calc(h) => Some(crate::calc::resolve_handle(h, crate::calc::CalcEnv {basis:width.unwrap_or(0.), ..env})).filter(|v| v.is_finite()),
        _ => None,
    };
    Some(Rect {
        left: length(s.margin.left)?,
        right: length(s.margin.right)?,
        top: length(s.margin.top)?,
        bottom: length(s.margin.bottom)?,
    })
}

// 自动外边距在拉伸、对齐之前吸收余量。当前只接管对应轴已有明确尺寸的项目。
fn distribute_margin(
    start: &mut f32,
    end: &mut f32,
    a: bool,
    b: bool,
    free: f32,
    align: f32,
) -> f32 {
    if !a && !b {
        return *start + free * align;
    }
    let share = free.max(0.) / (a as usize + b as usize) as f32;
    if a {
        *start = share;
    }
    if b {
        *end = share;
    }
    *start
}

fn contribution(view: &mut TreeView<'_, '_>, id: NodeId, preferred: bool) -> Option<f32> {
    let node = view.node(id);
    let w = node.style.size.width;
    if let Some(px) = w.into_option() {
        return Some(px);
    }
    let preferred = match w.expand() {
        Dim::MaxContent => true,
        Dim::MinContent => false,
        // 百分比的参照来自尚未分配的轨道。先量内容，最后在格子内求实际尺寸。
        Dim::Auto | Dim::Percent(_) | Dim::Calc(_) => preferred,
        Dim::Length(_) => unreachable!(),
    };
    if node.context.is_none() && node.children.is_empty() {
        return Some(0.);
    }
    let measured = view.compute_child(
        id,
        LayoutInput {
            run_mode: RunMode::ComputeSize,
            axis: RequestedAxis::Horizontal,
            available_space: Size {
                width: if preferred {
                    AvailableSpace::MaxContent
                } else {
                    AvailableSpace::MinContent
                },
                height: AvailableSpace::MaxContent,
            },
            ..LayoutInput::HIDDEN
        },
    );
    Some(measured.size.width)
}

// 自动轨道还没有百分比参照。绝对上下限可以在测量阶段直接施加。
fn bounds(s: &Style, horizontal: bool, pad: f32, env: crate::calc::CalcEnv) -> Option<(f32, f32)> {
    use crate::layout_types::ExpandedLengthPercentageAuto as Edge;
    let (lo, hi) = if horizontal {
        (s.min_size.width, s.max_size.width)
    } else {
        (s.min_size.height, s.max_size.height)
    };
    let resolve = |v: Edge, default| match v {
        Edge::Length(n) if n.is_finite() => Some(n),
        Edge::Auto | Edge::Percent(_) => Some(default),
        Edge::Calc(h) => Some(crate::calc::resolve_handle(h, env)).filter(|v| v.is_finite()),
        _ => None,
    };
    let min = resolve(lo.expand(), 0.)?.max(pad);
    let max = resolve(hi.expand(), f32::INFINITY)?.max(min);
    Some((min, max))
}

fn measure_columns(
    view: &mut TreeView<'_, '_>,
    cells: &[placement::Cell],
    columns: &mut [tracks::Track],
    dx: f32,
    preferred: bool,
) -> Option<()> {
    let mut wide = tracks::Contributions::default();
    // fr 的默认下限是自动尺寸。先计算单轨道的最小贡献，再分配剩余宽度。
    for cell in cells {
        let child = view.node(cell.id);
        let style = &child.style;
        if !allowed(style) {
            return None;
        }
        let intrinsic = columns[cell.x..cell.x + cell.width]
            .iter()
            .any(|t| t.intrinsic_min);
        if !intrinsic {
            continue;
        }
        if style.display == Display::Grid && style.grid_template_columns.inherited() {
            let (nested, _, _) = placement::assign(view, cell.id, cell.width, cell.height, &mut InlineVec::new())?;
            if nested.iter().all(|n| n.x + n.width <= cell.width) {
                measure_columns(view, &nested, &mut columns[cell.x..cell.x + cell.width], dx, preferred)?;
                continue;
            }
        }
        let env = flex::environment(view, cell.id);
        let pad = resolved_padding(style, None, env).horizontal_axis_sum();
        let margin = margins(style, None, env)?.horizontal_axis_sum();
        let (lo, hi) = bounds(style, true, pad, env)?;
        if cell.width > 1 {
            if columns[cell.x..cell.x + cell.width].iter().any(|t| t.auto)
                && columns[cell.x..cell.x + cell.width]
                    .iter()
                    .all(|t| t.fraction == 0.)
            {
                let width = contribution(view, cell.id, preferred)?;
                wide.add(cell.x, cell.width, width.clamp(lo, hi) + margin);
                continue;
            }
            // 跨越弹性轨道的自动宽度项目不抬高单个 fr 轨道的自动下限。
            continue;
        }
        let minimum = contribution(
            view,
            cell.id,
            columns[cell.x].max_content || (preferred && columns[cell.x].auto),
        )?;
        columns[cell.x].size = columns[cell.x].size.max(minimum.clamp(lo, hi) + margin);
    }
    wide.apply(columns, dx);
    Some(())
}

fn extent(
    view: &TreeView<'_, '_>,
    style: crate::layout_types::Dimension,
    space: f32,
    mode: AlignItems,
    pad: f32,
) -> Option<f32> {
    let value = match constraints::length(view, style, space)? {
        Some(v) => v,
        None if matches!(mode, AlignItems::NORMAL | AlignItems::STRETCH) => space,
        None => return None,
    };
    // 极窄轨道容纳不下内边距时，内容区收至零，外框仍保留内边距并报告溢出。
    value.is_finite().then_some(value.max(pad))
}

struct Plan {
    order: u32,
    size: Size<f32>,
    location: Point<f32>,
    area: Size<f32>,
    padding: Rect<f32>,
    margin: Rect<f32>,
}

pub(super) fn solve(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    input: LayoutInput,
) -> Option<LayoutOutput> {
    if input.run_mode == RunMode::PerformLayout
        && let Some(hit) = reuse::try_single(view, id, input)
    {
        view.tree.grid_cache_hits += 1;
        view.tree.grid_single_updates += 1;
        return Some(hit);
    }
    let node = view.node(id);
    if node.style.overflow != DEFAULT.overflow || node.children.is_empty() { return None }
    let frame = Frame::resolve(view, id, input)?;
    let measuring = input.run_mode == RunMode::ComputeSize;
    if measuring && (frame.height.is_some() || input.axis == RequestedAxis::Horizontal) {
        return Some(LayoutOutput::from_outer_size(Size { width: frame.width, height: frame.height.unwrap_or(0.) }));
    }
    let mut board = Board::new();
    let mut prepared = Prepared::new(view, id, &frame, &mut board)?;
    if prepared.outdated() {
        return solve(view, id, input);
    }
    if let Some(record) = prepared.record(view, &frame, &board) {
        return prepared.solve_recorded(view, id, input, &frame, &mut board, record);
    }

    let Board { cells, columns, rows, .. } = &mut board;
    general::size_columns(view, cells, columns, &frame)?;
    subgrid::supply(view, id, cells, columns, 0);
    general::size_rows(view, cells, columns, rows, &frame)?;
    let used = tracks::resolve(rows, frame.pad.top, frame.h, frame.dy, frame.distribution)?;
    if frame.height.is_none() {
        let natural = used + frame.inset.height;
        let adjusted = natural.clamp(frame.height_limits.0, frame.height_limits.1);
        if adjusted != natural {
            let mut fixed = input;
            fixed.known_dimensions.height = Some(adjusted);
            return solve(view, id, fixed);
        }
    }
    let size = frame.size(used);
    if measuring {
        return Some(LayoutOutput::from_outer_size(size));
    }

    subgrid::supply(view, id, cells, rows, 1);
    let mut plan = InlineVec::<Plan, 4>::with_capacity(cells.len());
    let mut first_row = usize::MAX;
    let mut baseline_item = 0;
    for cell in cells.iter() {
        let item = general::plan_cell(view, cell, columns, rows, &frame)?;
        if cell.y < first_row {
            first_row = cell.y;
            baseline_item = plan.len();
        }
        plan.push(item);
    }
    let anchors = general::place_anchors(view, id, &mut board, prepared.explicit, size)?;
    Some(place::<false>(view, id, plan, baseline_item, size, anchors))
}

fn measure_height(
    view: &mut TreeView<'_, '_>,
    child: NodeId,
    width: f32,
    cell_width: f32,
    available: f32,
) -> f32 {
    view.compute_child(
        child,
        LayoutInput {
            run_mode: RunMode::ComputeSize,
            axis: RequestedAxis::Vertical,
            known_dimensions: Size {
                width: Some(width),
                height: None,
            },
            parent_size: Size {
                width: Some(cell_width),
                height: None,
            },
            available_space: Size {
                width: AvailableSpace::Definite(available),
                height: AvailableSpace::MaxContent,
            },
            ..LayoutInput::HIDDEN
        },
    )
    .size
    .height
}

fn child_input(size: Size<f32>, area: Size<f32>, margin: Rect<f32>) -> LayoutInput {
    LayoutInput {
        run_mode: RunMode::PerformLayout,
        sizing_mode: SizingMode::InherentSize,
        known_dimensions: size.map(Some),
        parent_size: area.map(Some),
        available_space: Size {
            width: AvailableSpace::Definite((area.width - margin.horizontal_axis_sum()).max(0.)),
            height: AvailableSpace::Definite((area.height - margin.vertical_axis_sum()).max(0.)),
        },
        ..LayoutInput::HIDDEN
    }
}

// compile 已排除百分比内边距、边距、滚动、上下限和比例。纯文字叶子
// 可复用完整的单行测量，其他种类继续使用自己的测量和基线回调。
#[inline]
fn fixed_cell(view: &mut TreeView<'_, '_>, id: NodeId, item: &Plan) -> LayoutOutput {
    let input = child_input(item.size, item.area, Rect::ZERO);
    let node = &mut view.tree.nodes[id];
    if !node.children.is_empty() {
        return view.compute_child(id, input);
    }
    let Some(context) = node.context else {
        let result = LayoutOutput::from_outer_size(item.size);
        if node.cache.is_empty() || node.unrounded_layout.size != item.size {
            node.cache.place(&input, result);
        }
        return result;
    };
    if let Some(hit) = node.cache.grid_line(&input, item.size) {
        view.tree.grid_line_hits += 1;
        return hit;
    }
    if let Some(hit) = node.cache.get(&view.tree.measurements, &input) {
        return hit;
    }
    let Some(text) = view.nodes.kind_mut::<crate::text::TextBlock>(context) else {
        return view.compute_child(id, input);
    };
    if let Some(count) = view.measured.as_deref_mut() {
        *count += 1;
    }
    let [width, height] = text.measure(view.text, Some(item.size.width.max(0.)));
    let mut result = LayoutOutput::from_sizes(
        item.size,
        crate::layout_types::ScrollableOverflow::new(
            Rect {
                left: 0.,
                top: 0.,
                right: width.max(0.),
                bottom: height.max(0.),
            },
            Point { x: false, y: false },
        ),
    );
    if let Some((first, last)) = text.baselines() {
        result.baselines = Baselines {
            first: Some(first),
            last: Some(last),
        };
    }
    node.cache.place(&input, result);
    if text.fits_grid_line(width) {
        node.cache.mark_grid_line();
    }
    result
}

fn place<const FIXED: bool>(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    plan: impl IntoIterator<Item = Plan>,
    baseline_item: usize,
    size: Size<f32>,
    anchors: InlineVec<absolute::Anchor, 2>,
) -> LayoutOutput {
    let mut output = LayoutOutput::from_outer_size(size);
    let mut overflow = Rect::ZERO;
    for (order, item) in plan.into_iter().enumerate() {
        let child_id = view.node(id).children[item.order as usize];
        let child = if FIXED {
            fixed_cell(view, child_id, &item)
        } else {
            view.compute_child(child_id, child_input(item.size, item.area, item.margin))
        };
        let at = item.location;
        if order == baseline_item {
            output.baselines = Baselines::from_first(Some(
                at.y + child.baselines.first.unwrap_or(item.size.height),
            ));
        }
        let rect = child.scrollable_overflow_rect.rect();
        let right = item.size.width.max(rect.right);
        let bottom = item.size.height.max(rect.bottom);
        if right > 0. && bottom > 0. {
            overflow = overflow.union(Rect {
                left: at.x + rect.left,
                right: at.x + right,
                top: at.y + rect.top,
                bottom: at.y + bottom,
            });
        }
        view.node_mut(child_id).place(Layout {
            size: item.size,
            location: at,
            padding: item.padding,
            margin: item.margin,
            scrollable_overflow_rect: child.scrollable_overflow_rect,
            ..Layout::with_order(item.order)
        });
    }
    flex::finish(view, id, output, overflow, anchors)
}
