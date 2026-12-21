//! 有确定列宽参照的二维布局。先分配轨道和格子，再测量自动行，最后写子项。
//! 只有所有约束都能求解时才进入放置阶段。
mod automatic;
mod placement;
pub(super) mod reuse;
mod tracks;
pub(super) mod subgrid;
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
    let s = &node.style;
    if s.overflow != DEFAULT.overflow || node.children.is_empty() { return None }
    let env = crate::calc::CalcEnv { basis: 0., viewport: view.viewport, font_size: node.font_size, root_font_size: view.root_font_size };
    let resolve = |handle, basis| crate::calc::resolve_handle(handle, crate::calc::CalcEnv { basis, ..env });
    let pad = s.padding.map(|p| p.resolve_or_zero(input.parent_size.width, resolve));
    let inset = pad.sum_axes();
    // 父级已分配的外框不再重复施加限制。其余轴按各自参照解析，先夹取宽度再分配 fr。
    let axis = |known: Option<f32>, basis: Option<f32>, dim: Dim, lo: crate::layout_types::LengthPercentageAuto,
                hi: crate::layout_types::LengthPercentageAuto, pad: f32| {
        if known.is_some() || input.sizing_mode == SizingMode::ContentSize {
            return (known, (pad, f32::INFINITY));
        }
        let value = match dim {
            Dim::Length(n) => Some(n),
            Dim::Percent(p) => basis.map(|b| b * p),
            Dim::Calc(h) => Some(resolve(h, basis.unwrap_or_default())),
            _ => None,
        };
        let min = lo.maybe_resolve(basis, resolve).unwrap_or(0.).max(pad);
        let max = hi.maybe_resolve(basis, resolve).unwrap_or(f32::INFINITY).max(min);
        (value, (min, max))
    };
    let (specified, (min_w, max_w)) = axis(input.known_dimensions.width, input.parent_size.width, s.size.width.expand(),
        s.min_size.width, s.max_size.width, inset.width);
    let (height, (min_h, max_h)) = axis(input.known_dimensions.height, input.parent_size.height, s.size.height.expand(),
        s.min_size.height, s.max_size.height, inset.height);
    let ratio = s.aspect_ratio.filter(|r| r.is_finite() && *r > 0.);
    let specified = specified.or_else(|| Some(height? * ratio?));
    let width = match specified {
        Some(width) => width,
        None if input.run_mode == RunMode::ComputeSize => {
            let dx = s.gap.width.resolve_or_zero(None, resolve).max(0.);
            let (mut template, _) =
                tracks::template(&s.grid_template_columns, None, dx, env)?;
            // 嵌套网格测量时同样需要补齐显式线号带出的隐式列。
            let (cells, _, count) = placement::assign(
                view,
                id,
                template.len().max(s.grid_areas.size[0]),
                tracks::template(
                    &s.grid_template_rows,
                    input.known_dimensions.height,
                    s.gap.height.resolve_or_zero(height, resolve).max(0.),
                    env,
                )?.0.len().max(s.grid_areas.size[1]),
                &mut InlineVec::new(),
            )?;
            tracks::extend(&mut template, &s.grid_auto_columns, count, None, env)?;
            let preferred = !matches!(input.available_space.width, AvailableSpace::MinContent);
            measure_columns(view, &cells, &mut template, dx, preferred)?;
            if preferred { for t in &mut template { t.size = t.size.max(t.limit); } }
            tracks::intrinsic_fractions(&mut template);
            tracks::total(&template, dx) + inset.width
        }
        None => input.available_space.width.definite()?,
    }.clamp(min_w, max_w);
    let s = &view.node(id).style;
    let height = height.or_else(|| Some(width / ratio?)).map(|h| h.clamp(min_h, max_h));
    let w = width - inset.width;
    let h = height.map(|v| v - inset.height);
    if w < 0. || h.is_some_and(|v| v < 0.) {
        return None;
    }
    if input.run_mode == RunMode::ComputeSize
        && (height.is_some() || input.axis == RequestedAxis::Horizontal)
    {
        return Some(LayoutOutput::from_outer_size(Size {
            width,
            height: height.unwrap_or(0.),
        }));
    }
    let dx = s.gap.width.resolve_or_zero(Some(w), resolve).max(0.);
    let dy = s.gap.height.resolve_or_zero(Some(h.unwrap_or(0.)), resolve).max(0.);
    let (mut columns, fit_columns) = tracks::template(&s.grid_template_columns, Some(w), dx, env)?;
    let areas = s.grid_areas.size;
    tracks::extend(&mut columns, &s.grid_auto_columns, areas[0], Some(w), env)?;
    // 无约束的自然高度和夹取后的正式排版不能共享已分配的行或取走占位表。
    let reuse_height = height.is_some() || (min_h == inset.height && max_h.is_infinite());
    let mut fit_rows = false;
    let row_key = reuse::RowKey {
        top: pad.top,
        height: h,
        gap: dy,
        align: s.align_content,
    };
    // 同一模板的显式行和隐式行共用一份已解析的缓冲。横向变化未改变列数
    // 和行约束时直接保留全部行，纵向断点变化时用旧容量重新展开。
    let mut rows = tracks::Tracks::new();
    let mut saved = None;
    let mut resolved = None;
    let mut explicit_rows = 0;
    if reuse_height && let super::linear::Children::Grid(cache) = &mut view.node_mut(id).linear_children
        && cache.explicit.0 == columns.len()
        && let Some(mut old) = cache.rows.take()
    {
        std::mem::swap(&mut old.tracks, &mut rows);
        if old.key == row_key {
            resolved = Some(old.used);
            explicit_rows = cache.explicit.1;
        }
        saved = Some(old);
    }
    if resolved.is_none() {
        let s = &view.node(id).style;
        fit_rows = tracks::fill(&mut rows, &s.grid_template_rows, h, dy, env)?;
        tracks::extend(&mut rows, &s.grid_auto_rows, areas[1], h, env)?;
        explicit_rows = rows.len();
    }
    let fit = fit_columns || fit_rows;
    let explicit = (columns.len(), explicit_rows);
    let cached = if reuse_height { reuse::take(view, id, explicit) } else { None };
    let s = &view.node(id).style;
    let mut anchors = InlineVec::new();
    let (cells, used_rows, used_columns) = if let Some(c) = cached.as_ref() {
        let (x, y) = c.used;
        (InlineVec::new(), y, x)
    } else {
        placement::assign(view, id, explicit.0, explicit.1, &mut anchors)?
    };
    tracks::extend(&mut columns, &s.grid_auto_columns, used_columns, Some(w), env)?;
    if resolved.is_none() {
        tracks::extend(&mut rows, &s.grid_auto_rows, used_rows, h, env)?;
    }
    if fit_columns { tracks::collapse(&mut columns, &cells, false); }
    if fit_rows { tracks::collapse(&mut rows, &cells, true); }
    // 同一模板在百分比参照或高度确定性变化后可能需要重新测量。
    let variable_rows = rows.iter().any(|t| t.intrinsic_min);
    let intrinsic = variable_rows || columns.iter().any(|t| t.intrinsic_min);
    let capped = columns.iter().chain(rows.iter()).any(|t| t.limit > 0.);
    if let Some(c) = &cached
        && (capped || c.intrinsic != intrinsic || c.variable_rows != variable_rows)
    {
        // take 已经摘下旧记录，本次从头建立占位。
        return solve(view, id, input);
    }
    let (horizontal, vertical, distribution, justification) = (
        s.justify_items,
        s.align_items,
        s.align_content,
        s.justify_content,
    );
    // 自动轨道只复用顺序叶子网格。跨格、上限分配、流外定位仍按完整算法求解。
    let reused = cached.is_some();
    if !fit
        && reuse_height
        && !capped
        && anchors.is_empty()
        && (reused || !cells.is_empty())
        && matches!(horizontal, AlignItems::NORMAL | AlignItems::STRETCH)
        && matches!(vertical, AlignItems::NORMAL | AlignItems::STRETCH)
        && let Some(mut record) = cached.or_else(|| {
            let automatic = columns.iter().chain(rows.iter()).any(|t| t.auto);
            reuse::compile(
                view,
                &cells,
                explicit,
                (used_columns, used_rows),
                intrinsic,
                automatic,
                variable_rows,
            )
            .map(Box::new)
        })
    {
        if let Some(auto) = &mut record.automatic {
            auto.columns(view, id, &mut columns, w, dx)?;
        }
        tracks::resolve(&mut columns, pad.left, Some(w), dx, justification)?;
        let used = if let Some(used) = resolved {
            used
        } else {
            if let Some(auto) = &mut record.automatic {
                auto.rows(view, id, &columns, &mut rows);
            }
            tracks::resolve(&mut rows, pad.top, h, dy, distribution)?
        };
        if !variable_rows && rows.is_heap_allocated() {
            let old = saved.get_or_insert_with(|| {
                Box::new(reuse::FixedRows {
                    key: row_key,
                    used,
                    tracks: tracks::Tracks::new(),
                })
            });
            old.key = row_key;
            old.used = used;
            std::mem::swap(&mut old.tracks, &mut rows);
        } else {
            saved = None;
        }
        let size = Size {
            width,
            height: height.unwrap_or(used + inset.height),
        };
        if input.run_mode == RunMode::ComputeSize {
            // 父级可能先询问自然高度再分配外框。让正式放置接着用本轮测得的贡献。
            record.rows = saved;
            view.node_mut(id).linear_children = super::linear::Children::Grid(record);
            return Some(LayoutOutput::from_outer_size(size));
        }
        if record.placed {
            view.tree.grid_cache_hits += 1;
        }
        record.rows = saved;
        return Some(reuse::place_cached(
            view, id, input, record, &columns, &rows, size,
        ));
    }
    measure_columns(view, &cells, &mut columns, dx, true)?;
    // 先分配有固定上下限的内在列，再分配 fr。首选宽度足够时无需测量最小内容。
    if columns.iter().any(|t| t.limit > 0.) {
        let mut minima = columns.clone();
        for col in &mut columns {
            col.size = col.size.max(col.limit);
        }
        tracks::fit_content(&mut columns, &mut minima, w, dx);
    } else if columns.iter().any(|t| t.auto)
        && columns.iter().map(|t| t.size).sum::<f32>() + dx * (columns.len() - 1) as f32 > w
    {
        let mut minima = columns.clone();
        for track in &mut minima {
            if track.auto {
                track.size = 0.;
            }
        }
        measure_columns(view, &cells, &mut minima, dx, false)?;
        tracks::fit_content(&mut columns, &mut minima, w, dx);
    }
    tracks::resolve(&mut columns, pad.left, Some(w), dx, justification)?;
    subgrid::supply(view, id, &cells, &columns, 0);
    let mut spanning = tracks::Contributions::default();
    for cell in &cells {
        let child = view.node(cell.id);
        let style = &child.style;
        let row = &rows[cell.y];
        let env = flex::environment(view, cell.id);
        let width = span(&columns, cell.x, cell.width);
        let p = resolved_padding(style, Some(width), env).sum_axes();
        // 跨行项先扣除已知固定行，剩余贡献在自动行之间分配。
        if cell.height > 1 {
            let part = &rows[cell.y..cell.y + cell.height];
            if !part.iter().any(|t| t.auto) || part.iter().any(|t| t.fraction > 0.) {
                continue;
            }
        } else if !row.auto && !row.intrinsic_min {
            continue;
        }
        // 自动行的高度由内容决定。存在依赖高度的约束时不能先假定其参照。
        let (lo, hi) = bounds(style, false, p.height, env)?;
        let margin = margins(style, Some(width), env)?.sum_axes();
        let y_size = match style.size.height.into_option() {
            Some(v) if v.is_finite() && v >= 0. => v.max(p.height),
            None if matches!(style.size.height.expand(), Dim::Auto | Dim::Percent(_) | Dim::Calc(_)) => {
                let cell_width = span(&columns, cell.x, cell.width);
                let (min_width, max_width) = bounds(style, true, p.width, env)?;
                let mode = style.justify_self.unwrap_or(horizontal);
                let ratio = style.aspect_ratio.filter(|r| *r > 0. && r.is_finite());
                let measured_width =
                    if matches!(style.size.width.expand(), Dim::MinContent | Dim::MaxContent)
                        || (style.size.width.is_auto()
                            && !matches!(mode, AlignItems::NORMAL | AlignItems::STRETCH))
                    {
                        contribution(view, cell.id, true)?.min((cell_width - margin.width).max(0.))
                    } else {
                        extent(
                            view,
                            style.size.width,
                            (cell_width - margin.width).max(0.),
                            mode,
                            p.width,
                        )?
                    }
                    .clamp(min_width, max_width);
                if let Some(ratio) = ratio {
                    measured_width / ratio
                } else {
                    measure_height(view, cell.id, measured_width, cell_width, (cell_width - margin.width).max(0.))
                }
            }
            _ => return None,
        };
        let y_size = y_size.clamp(lo, hi);
        if cell.height > 1 {
            spanning.add(cell.y, cell.height, y_size + margin.height);
        } else {
            rows[cell.y].size = rows[cell.y].size.max(y_size + margin.height);
        }
    }
    spanning.apply(&mut rows, dy);
    if rows.iter().any(|t| t.limit > 0.) {
        let mut minima = rows.clone();
        for row in &mut rows {
            row.size = row.size.max(row.limit);
        }
        if let Some(height) = h {
            tracks::fit_content(&mut rows, &mut minima, height, dy);
        }
    }
    let used = tracks::resolve(&mut rows, pad.top, h, dy, distribution)?;
    if height.is_none() {
        let natural = used + inset.height;
        let adjusted = natural.clamp(min_h, max_h);
        if adjusted != natural {
            let mut fixed = input;
            fixed.known_dimensions.height = Some(adjusted);
            return solve(view, id, fixed);
        }
    }
    let size = Size {
        width,
        height: height.unwrap_or(used + inset.height),
    };
    if input.run_mode == RunMode::ComputeSize {
        return Some(LayoutOutput::from_outer_size(size));
    }

    subgrid::supply(view, id, &cells, &rows, 1);
    let mut plan = InlineVec::<Plan, 4>::with_capacity(cells.len());
    let mut first_row = usize::MAX;
    let mut baseline_item = 0;
    for cell in &cells {
        let style = &view.node(cell.id).style;
        let env = flex::environment(view, cell.id);
        let area = Size {
            width: span(&columns, cell.x, cell.width),
            height: span(&rows, cell.y, cell.height),
        };
        let padding = resolved_padding(style, Some(area.width), env);
        let min = padding.sum_axes();
        let mut margin = margins(style, Some(area.width), env)?;
        let auto = style.margin.map(|v| v.is_auto());
        let available = Size {
            width: area.width - margin.horizontal_axis_sum(),
            height: area.height - margin.vertical_axis_sum(),
        };
        let x = style.justify_self.unwrap_or(horizontal);
        let y = style.align_self.unwrap_or(vertical);
        let preferred = if let Some(ratio) = style.aspect_ratio.filter(|r| *r > 0. && r.is_finite())
            && style.size.width.is_auto() && style.size.height.is_auto()
        {
            let width = available.width.max(0.);
            Size { width: Some(width), height: Some(width / ratio) }
        } else if matches!(style.size.width.expand(), Dim::MinContent | Dim::MaxContent) {
            if style.aspect_ratio.is_some() {
                return None;
            }
            let height = constraints::length(view, style.size.height, area.height)?;
            Size {
                width: Some(contribution(view, cell.id, true)?),
                height,
            }
        } else {
            constraints::preferred(view, style, area)?
        };
        if ((auto.left || auto.right) && preferred.width.is_none())
            || ((auto.top || auto.bottom) && preferred.height.is_none())
        {
            return None;
        }
        let stretch = |n: Option<f32>, mode, space| {
            n.or_else(|| matches!(mode, AlignItems::STRETCH | AlignItems::NORMAL).then_some(space))
        };
        let known = Size {
            width: stretch(preferred.width, x, available.width.max(0.)),
            height: stretch(preferred.height, y, available.height.max(0.)),
        };
        let raw = match (known.width, known.height) {
            (Some(width), Some(height)) => Size { width, height },
            _ if view.node(cell.id).style.aspect_ratio.is_none() => {
                view.compute_child(
                    cell.id,
                    LayoutInput {
                        run_mode: RunMode::ComputeSize,
                        known_dimensions: known,
                        parent_size: area.map(Some),
                        available_space: available.map(|v| AvailableSpace::Definite(v.max(0.))),
                        ..LayoutInput::HIDDEN
                    },
                )
                .size
            }
            _ => return None,
        };
        let size = constraints::clamp(view, &view.node(cell.id).style, area, raw, min)?;
        let location = Point {
            x: columns[cell.x].start
                + distribute_margin(
                    &mut margin.left,
                    &mut margin.right,
                    auto.left,
                    auto.right,
                    available.width - size.width,
                    alignment(x)?,
                ),
            y: rows[cell.y].start
                + distribute_margin(
                    &mut margin.top,
                    &mut margin.bottom,
                    auto.top,
                    auto.bottom,
                    available.height - size.height,
                    alignment(y)?,
                ),
        };
        if cell.y < first_row {
            first_row = cell.y;
            baseline_item = plan.len();
        }
        plan.push(Plan {
            order: cell.order,
            size,
            area,
            location,
            padding,
            margin,
        });
    }

    let mut positioned = InlineVec::new();
    for (child, order) in anchors {
        let style = &view.node(child).style;
        let (x, width) =
            placement::anchor_area(&style.grid_column, &view.node(id).style, 0, &columns, explicit.0, size.width)?;
        let (y, height) = placement::anchor_area(&style.grid_row, &view.node(id).style, 1, &rows, explicit.1, size.height)?;
        let mut a = absolute::resolve(view, child, order, Size { width, height })?;
        a.location.x += x;
        a.location.y += y;
        positioned.push(a);
    }
    Some(place::<false>(
        view,
        id,
        plan,
        baseline_item,
        size,
        positioned,
    ))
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
