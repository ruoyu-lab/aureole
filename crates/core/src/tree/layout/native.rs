//! 不链接通用布局库时的根节点、隐藏子树和保底流式布局。
use super::TreeView;
use crate::layout_types::*;

pub(super) fn compute_hidden_layout(view: &mut TreeView<'_, '_>, id: NodeId) -> LayoutOutput {
    let node = view.node_mut(id);
    node.cache.clear();
    node.rounded_at = None;
    node.linear_children = super::linear::Children::Unknown;
    node.place(Layout::new());
    for i in 0..node.children.len() {
        let child = view.node(id).children[i];
        compute_hidden_layout(view, child);
    }
    LayoutOutput::default()
}

pub(super) fn compute_root_layout(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    space: Size<AvailableSpace>,
) {
    let parent = space.map(AvailableSpace::definite);
    let s = &view.node(id).style;
    let padding = s
        .padding
        .map(|p| p.resolve_or_zero(parent.width, |h, n| view.resolve_calc(h, n)));
    // 独立排版的行内元素仍需向宿主报告外边距，位置由富文本排版器决定。
    let margin = s.margin.map(|v| {
        v.maybe_resolve(parent.width, |h, n| view.resolve_calc(h, n))
            .unwrap_or(0.)
    });
    let result = view.compute_child(
        id,
        LayoutInput {
            run_mode: RunMode::PerformLayout,
            known_dimensions: if view.node(id).parent.is_none() && parent.height.is_some() {
                parent
            } else {
                Size::NONE
            },
            parent_size: parent,
            available_space: space,
            ..LayoutInput::HIDDEN
        },
    );
    view.node_mut(id).place(Layout {
        margin,
        location: Point {
            x: margin.left,
            y: margin.top,
        },
        padding,
        size: result.size,
        scrollable_overflow_rect: result.scrollable_overflow_rect,
        ..Layout::new()
    });
}

// 完整求解器无法处理的约束采用简化放置，单独记入 simple_layouts。每个子树仍先用完整求解器。
pub(super) fn fallback(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    input: LayoutInput,
) -> LayoutOutput {
    let s = &view.node(id).style;
    let column = s.flex_direction == FlexDirection::Column || s.display == Display::Grid;
    let axis = |n: Size<f32>| {
        if column {
            (n.height, n.width)
        } else {
            (n.width, n.height)
        }
    };
    let size = |main, cross| {
        if column {
            Size {
                width: cross,
                height: main,
            }
        } else {
            Size {
                width: main,
                height: cross,
            }
        }
    };
    let resolve = |h, n| view.resolve_calc(h, n);
    let parent = input.parent_size;
    let pad = s.padding.map(|d| d.resolve_or_zero(parent.width, resolve));
    let inset = pad.sum_axes();
    let explicit = if input.sizing_mode == SizingMode::InherentSize {
        s.size
    } else {
        Style::DEFAULT.size
    };
    let dim = |d, base| super::leaf::value(d, base, &resolve);
    let w = input
        .known_dimensions
        .width
        .or_else(|| dim(explicit.width, parent.width));
    let h = input
        .known_dimensions
        .height
        .or_else(|| dim(explicit.height, parent.height));
    let inner = Size {
        width: w.map(|v| (v - inset.width).max(0.)),
        height: h.map(|v| (v - inset.height).max(0.)),
    };
    let (main, cross) = if column {
        (inner.height, inner.width)
    } else {
        (inner.width, inner.height)
    };
    let gap = if column { s.gap.height } else { s.gap.width }.resolve_or_zero(main, resolve);
    let align = s.align_items;
    let justify = s.justify_content;
    let clamp = |a: Size<LengthPercentageAuto>| Size {
        width: a.width.maybe_resolve(parent.width, resolve),
        height: a.height.maybe_resolve(parent.height, resolve),
    };
    let min = clamp(s.min_size);
    let max = clamp(s.max_size);
    let count = view.node(id).children.len();
    let mut entries = aureole_inline::InlineVec::<_, 4>::with_capacity(count);
    let mut used = 0.;
    let mut largest = 0f32;
    let mut growth = 0.;
    let mut shrink = 0.;
    let mut in_flow = 0usize;
    let mut auto_count = 0;
    for k in 0..count {
        let child = view.node(id).children[k];
        let s = &view.node(child).style;
        if s.display == Display::None {
            if input.run_mode == RunMode::PerformLayout {
                compute_hidden_layout(view, child);
            }
            continue;
        }
        let abs = s.position == Position::Absolute;
        let margin = s.margin.map(|v| {
            v.maybe_resolve(inner.width, |h, n| view.resolve_calc(h, n))
                .unwrap_or_default()
        });
        let padding = s
            .padding
            .map(|v| v.resolve_or_zero(inner.width, |h, n| view.resolve_calc(h, n)));
        let mode = s.align_self.unwrap_or(align);
        let auto = s.margin.map(|v| v.is_auto());
        if !abs {
            auto_count += if column {
                usize::from(auto.top) + usize::from(auto.bottom)
            } else {
                usize::from(auto.left) + usize::from(auto.right)
            };
        }
        let grow = s.flex_grow;
        let weight = s.flex_shrink;
        let mut known = Size {
            width: super::leaf::value(s.size.width, inner.width, &|h, n| view.resolve_calc(h, n)),
            height: super::leaf::value(s.size.height, inner.height, &|h, n| {
                view.resolve_calc(h, n)
            }),
        };
        let offsets = Rect {
            left: s
                .inset
                .left
                .maybe_resolve(w, |h, n| view.resolve_calc(h, n)),
            right: s
                .inset
                .right
                .maybe_resolve(w, |h, n| view.resolve_calc(h, n)),
            top: s.inset.top.maybe_resolve(h, |h, n| view.resolve_calc(h, n)),
            bottom: s
                .inset
                .bottom
                .maybe_resolve(h, |h, n| view.resolve_calc(h, n)),
        };
        if abs {
            known.width = known
                .width
                .or_else(|| Some((w? - offsets.left? - offsets.right?).max(0.)));
            known.height = known
                .height
                .or_else(|| Some((h? - offsets.top? - offsets.bottom?).max(0.)));
        } else if matches!(mode, AlignItems::NORMAL | AlignItems::STRETCH) {
            if column && !auto.left && !auto.right && s.size.width.is_auto() {
                known.width = cross.map(|v| (v - margin.horizontal_axis_sum()).max(0.));
            }
            if !column && !auto.top && !auto.bottom && s.size.height.is_auto() {
                known.height = cross.map(|v| (v - margin.vertical_axis_sum()).max(0.));
            }
        }
        let mut available = Size {
            width: inner
                .width
                .map_or(input.available_space.width, AvailableSpace::Definite),
            height: inner
                .height
                .map_or(input.available_space.height, AvailableSpace::Definite),
        };
        // 查询固有最小尺寸时，同轴的子项也应以最小内容参与。
        let intrinsic = |v| {
            if matches!(v, AvailableSpace::MinContent) {
                v
            } else {
                AvailableSpace::MaxContent
            }
        };
        if column {
            available.height = intrinsic(input.available_space.height);
        } else {
            available.width = intrinsic(input.available_space.width);
        }
        let child_input = LayoutInput {
            run_mode: RunMode::ComputeSize,
            parent_size: inner,
            available_space: available,
            known_dimensions: known,
            ..LayoutInput::HIDDEN
        };
        let measured = view.compute_child(child, child_input).size;
        let (basis, extent) = axis(measured);
        let (a, b) = axis(margin.sum_axes());
        if !abs {
            used += basis + a;
            largest = largest.max(extent + b);
            growth += grow;
            shrink += basis * weight;
            in_flow += 1usize;
        }
        entries.push((
            child, k, abs, margin, padding, mode, grow, weight, basis, extent, offsets,
        ));
    }
    used += gap * in_flow.saturating_sub(1) as f32;
    let natural = size(used, largest);
    let bound = |v: f32, min: Option<f32>, max: Option<f32>| {
        v.min(max.unwrap_or(f32::INFINITY)).max(min.unwrap_or(0.))
    };
    let outer = Size {
        width: bound(
            w.unwrap_or(natural.width + inset.width),
            min.width,
            max.width,
        )
        .max(inset.width),
        height: bound(
            h.unwrap_or(natural.height + inset.height),
            min.height,
            max.height,
        )
        .max(inset.height),
    };
    let mut output = LayoutOutput::from_outer_size(outer);
    if input.run_mode == RunMode::ComputeSize {
        return output;
    }
    let content = Size {
        width: outer.width - inset.width,
        height: outer.height - inset.height,
    };
    let (main, cross) = axis(content);
    let free = main - used;
    // 先完成分配再计算对齐余量。有限精度下，即使理论上正好分完，
    // 余量也可能跨过半像素边界，自动外边距只占用正的剩余空间。
    let mut occupied = 0.;
    for (_child, _, abs, margin, _, _, grow, weight, basis, _, _) in &mut entries {
        if *abs {
            continue;
        }
        #[cfg(feature = "inspect")]
        let before = *basis;
        if free > 0. && growth > 0. {
            *basis += free * (*grow / growth.max(1.));
        }
        if free < 0. && shrink > 0. {
            *basis = (*basis + free * (*weight * *basis / shrink)).max(0.);
        }
        #[cfg(feature = "inspect")]
        view.tree.trace.record(id, *_child, before, *basis);
        occupied += *basis + axis(margin.sum_axes()).0;
    }
    let residual = main - (gap * in_flow.saturating_sub(1) as f32 + occupied);
    let auto_share = if auto_count > 0 {
        residual.max(0.) / auto_count as f32
    } else {
        0.
    };
    let residual = if auto_count > 0 && residual > 0. {
        0.
    } else {
        residual
    };
    let (first, between) =
        super::linear::spacing(justify, in_flow.max(1), residual, gap).unwrap_or((0., gap));
    let mut cursor = if column { pad.top } else { pad.left };
    let mut offset = first;
    let mut overflow = Rect::ZERO;
    for (child, order, abs, margin, padding, mode, _, _, len, extent, offsets) in entries {
        let auto = view.node(child).style.margin.map(|v| v.is_auto());
        let mut margin = margin;
        let auto_cross = if column {
            usize::from(auto.left) + usize::from(auto.right)
        } else {
            usize::from(auto.top) + usize::from(auto.bottom)
        };
        let shared =
            (cross - extent - axis(margin.sum_axes()).1).max(0.) / auto_cross.max(1) as f32;
        let (x, y) = if column {
            (shared, auto_share)
        } else {
            (auto_share, shared)
        };
        if auto.left {
            margin.left = x;
        }
        if auto.right {
            margin.right = x;
        }
        if auto.top {
            margin.top = y;
        }
        if auto.bottom {
            margin.bottom = y;
        }
        let remaining = cross - extent - axis(margin.sum_axes()).1;
        let shift = match mode {
            AlignItems::CENTER => remaining * 0.5,
            AlignItems::END => remaining,
            _ => 0.,
        };
        let p = size(
            cursor + offset,
            shift + if column { pad.left } else { pad.top },
        );
        let location = if abs {
            let dims = size(len, extent);
            Point {
                x: offsets
                    .left
                    .or_else(|| Some(outer.width - offsets.right? - dims.width))
                    .unwrap_or(pad.left)
                    + margin.left,
                y: offsets
                    .top
                    .or_else(|| Some(outer.height - offsets.bottom? - dims.height))
                    .unwrap_or(pad.top)
                    + margin.top,
            }
        } else {
            cursor += offset + axis(margin.sum_axes()).0 + len;
            offset = between;
            Point {
                x: p.width + margin.left,
                y: p.height + margin.top,
            }
        };
        let result = view.compute_child(
            child,
            LayoutInput {
                run_mode: RunMode::PerformLayout,
                sizing_mode: SizingMode::ContentSize,
                known_dimensions: size(len, extent).map(Some),
                parent_size: content.map(Some),
                available_space: content.map(AvailableSpace::Definite),
                ..LayoutInput::HIDDEN
            },
        );
        if !abs && output.baselines.first.is_none() {
            output.baselines = Baselines::from_first(Some(
                location.y + result.baselines.first.unwrap_or(result.size.height),
            ));
        }
        overflow = overflow.union(Rect {
            left: location.x,
            top: location.y,
            right: location.x + result.size.width,
            bottom: location.y + result.size.height,
        });
        view.node_mut(child).place(Layout {
            location,
            margin,
            padding,
            size: result.size,
            scrollable_overflow_rect: result.scrollable_overflow_rect,
            ..Layout::with_order(order as u32)
        });
    }
    output.scrollable_overflow_rect =
        ScrollableOverflow::new(overflow, Point { x: false, y: false });
    output
}
