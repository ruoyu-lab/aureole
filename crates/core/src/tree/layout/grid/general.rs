//! 完整算法的各阶段：分配列、测量自动行、求每格的外框，最后定位流外锚点。
use super::frame::Frame;
use super::*;

/// 测量内在列，再分配上限与 fr。
#[inline(always)]
pub(super) fn size_columns(
    view: &mut TreeView<'_, '_>,
    cells: &[placement::Cell],
    columns: &mut tracks::Tracks,
    frame: &Frame,
) -> Option<()> {
    let Frame { w, dx, .. } = *frame;
    measure_columns(view, cells, columns, dx, true)?;
    // 先分配有固定上下限的内在列，再分配 fr。首选宽度足够时无需测量最小内容。
    if columns.iter().any(|t| t.limit > 0.) {
        let mut minima = columns.clone();
        for col in columns.iter_mut() {
            col.size = col.size.max(col.limit);
        }
        tracks::fit_content(columns, &mut minima, w, dx);
    } else if columns.iter().any(|t| t.auto)
        && columns.iter().map(|t| t.size).sum::<f32>() + dx * (columns.len() - 1) as f32 > w
    {
        let mut minima = columns.clone();
        for track in &mut minima {
            if track.auto {
                track.size = 0.;
            }
        }
        measure_columns(view, cells, &mut minima, dx, false)?;
        tracks::fit_content(columns, &mut minima, w, dx);
    }
    tracks::resolve(columns, frame.pad.left, Some(w), dx, frame.justification)?;
    Some(())
}

/// 测量自动行；跨行项的贡献最后在自动行之间分配。
#[inline(always)]
pub(super) fn size_rows(
    view: &mut TreeView<'_, '_>,
    cells: &[placement::Cell],
    columns: &[tracks::Track],
    rows: &mut tracks::Tracks,
    frame: &Frame,
) -> Option<()> {
    let mut spanning = tracks::Contributions::default();
    for cell in cells {
        // 跨行项先扣除已知固定行，剩余贡献在自动行之间分配。
        if cell.height > 1 {
            let part = &rows[cell.y..cell.y + cell.height];
            if !part.iter().any(|t| t.auto) || part.iter().any(|t| t.fraction > 0.) {
                continue;
            }
        } else if !rows[cell.y].auto && !rows[cell.y].intrinsic_min {
            continue;
        }
        let required = row_contribution(view, cell, span(columns, cell.x, cell.width), frame.horizontal)?;
        if cell.height > 1 {
            spanning.add(cell.y, cell.height, required);
        } else {
            rows[cell.y].size = rows[cell.y].size.max(required);
        }
    }
    spanning.apply(rows, frame.dy);
    if rows.iter().any(|t| t.limit > 0.) {
        let mut minima = rows.clone();
        for row in rows.iter_mut() {
            row.size = row.size.max(row.limit);
        }
        if let Some(height) = frame.h {
            tracks::fit_content(rows, &mut minima, height, frame.dy);
        }
    }
    Some(())
}

/// 一格对所在行的高度贡献，含外边距。
#[inline(always)]
fn row_contribution(view: &mut TreeView<'_, '_>, cell: &placement::Cell, cell_width: f32, horizontal: AlignItems) -> Option<f32> {
    let style = &view.node(cell.id).style;
    let env = flex::environment(view, cell.id);
    let p = resolved_padding(style, Some(cell_width), env).sum_axes();
    // 自动行的高度由内容决定。存在依赖高度的约束时不能先假定其参照。
    let (lo, hi) = bounds(style, false, p.height, env)?;
    let margin = margins(style, Some(cell_width), env)?.sum_axes();
    let y_size = match style.size.height.into_option() {
        Some(v) if v.is_finite() && v >= 0. => v.max(p.height),
        None if matches!(style.size.height.expand(), Dim::Auto | Dim::Percent(_) | Dim::Calc(_)) => {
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
    Some(y_size.clamp(lo, hi) + margin.height)
}

/// 一格的外框：尺寸、位置与分配后的外边距。
#[inline(always)]
pub(super) fn plan_cell(
    view: &mut TreeView<'_, '_>,
    cell: &placement::Cell,
    columns: &[tracks::Track],
    rows: &[tracks::Track],
    frame: &Frame,
) -> Option<Plan> {
    let style = &view.node(cell.id).style;
    let env = flex::environment(view, cell.id);
    let area = Size {
        width: span(columns, cell.x, cell.width),
        height: span(rows, cell.y, cell.height),
    };
    let padding = resolved_padding(style, Some(area.width), env);
    let min = padding.sum_axes();
    let mut margin = margins(style, Some(area.width), env)?;
    let auto = style.margin.map(|v| v.is_auto());
    let available = Size {
        width: area.width - margin.horizontal_axis_sum(),
        height: area.height - margin.vertical_axis_sum(),
    };
    let x = style.justify_self.unwrap_or(frame.horizontal);
    let y = style.align_self.unwrap_or(frame.vertical);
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
    Some(Plan { order: cell.order, size, location, area, padding, margin })
}

/// 流外子项的定位区域由线号给出，未指定的一边取外框。
#[inline(always)]
pub(super) fn place_anchors(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    board: &mut Board,
    explicit: (usize, usize),
    size: Size<f32>,
) -> Option<InlineVec<absolute::Anchor, 2>> {
    let Board { columns, rows, anchors, .. } = board;
    let mut positioned = InlineVec::new();
    for (child, order) in std::mem::replace(anchors, InlineVec::new()) {
        let style = &view.node(child).style;
        let (x, width) =
            placement::anchor_area(&style.grid_column, &view.node(id).style, 0, columns, explicit.0, size.width)?;
        let (y, height) = placement::anchor_area(&style.grid_row, &view.node(id).style, 1, rows, explicit.1, size.height)?;
        let mut a = absolute::resolve(view, child, order, Size { width, height })?;
        a.location.x += x;
        a.location.y += y;
        positioned.push(a);
    }
    Some(positioned)
}
