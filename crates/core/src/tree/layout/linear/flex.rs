//! 弹性布局。先解析约束、分配主轴空间，最后才按确定的尺寸递归放置。
//! 内容的测量、文本基线、合成与取整仍由布局树负责。
pub(in crate::tree::layout) mod absolute;
mod lines;
pub(super) mod reuse;
pub(in crate::tree::layout) mod stack;
pub(in crate::tree::layout) mod wrap;

use super::{DEFAULT, TreeView, pixels, spacing};
use crate::layout_types::{
    AlignItems, AvailableSpace, Baselines, Dimension, Display, ExpandedDimension as Dim,
    ExpandedLengthPercentageAuto as Limit, FlexDirection, FlexWrap, Layout, LayoutInput,
    LayoutOutput, LengthPercentageAuto, NodeId, Point, Position, Rect, RequestedAxis, RunMode,
    ScrollableOverflow, Size, SizingMode, Style,
};
use aureole_inline::InlineVec;

#[derive(Clone, Copy)]
struct Axis {
    row: bool,
}

impl Axis {
    fn split<T>(self, size: Size<T>) -> (T, T) {
        if self.row {
            (size.width, size.height)
        } else {
            (size.height, size.width)
        }
    }
    fn size<T>(self, main: T, cross: T) -> Size<T> {
        if self.row {
            Size {
                width: main,
                height: cross,
            }
        } else {
            Size {
                width: cross,
                height: main,
            }
        }
    }
    fn request(self) -> RequestedAxis {
        if self.row {
            RequestedAxis::Horizontal
        } else {
            RequestedAxis::Vertical
        }
    }
}

pub(in crate::tree::layout) fn length(
    value: Dimension,
    parent: Option<f32>,
) -> Option<Option<f32>> {
    let n = match value.expand() {
        Dim::Length(n) => n,
        Dim::Percent(p) => parent? * p,
        Dim::Auto => return Some(None),
        _ => return None,
    };
    (n >= 0. && n.is_finite()).then_some(Some(n))
}

fn limit(value: LengthPercentageAuto, parent: Option<f32>, default: f32, env: crate::calc::CalcEnv) -> Option<f32> {
    let n = match value.expand() {
        Limit::Length(n) => n,
        Limit::Percent(p) => parent.map_or(default, |basis| basis * p),
        Limit::Auto => return Some(default),
        Limit::Calc(handle) => crate::calc::resolve_handle(handle, crate::calc::CalcEnv { basis: parent.unwrap_or_default(), ..env }),
    };
    if n == default || n.is_finite() { Some(n) } else { None }
}

pub(in crate::tree::layout) fn environment(view: &TreeView<'_, '_>, id: NodeId) -> crate::calc::CalcEnv {
    crate::calc::CalcEnv { basis: 0., font_size: view.node(id).font_size, viewport: view.viewport, root_font_size: view.root_font_size }
}

pub(in crate::tree::layout) fn resolved_padding(
    s: &Style, width: Option<f32>, env: crate::calc::CalcEnv,
) -> Rect<f32> {
    s.padding.map(|v| v.resolve_or_zero(width, |h, basis| crate::calc::resolve_handle(h, crate::calc::CalcEnv { basis, ..env })).max(0.))
}

// 单轴滚动视口用零尺寸托架或自然尺寸的内容列，外层只接收视口边界。
fn viewport(view: &TreeView<'_, '_>, id: NodeId) -> bool {
    let n = view.node(id);
    let s = &n.style;
    let horizontal = s.flex_direction == FlexDirection::Row;
    s.display == Display::Flex
        && (horizontal || s.flex_direction == FlexDirection::Column)
        && s.overflow.y.is_scroll_container() != horizontal
        && s.overflow.x.is_scroll_container() == horizontal
        && s.padding == DEFAULT.padding
        && n.children.len() == 1
        && {
            let holder = &view.node(n.children[0]).style;
            let axis_size = if horizontal {
                holder.size.width
            } else {
                holder.size.height
            };
            ((axis_size.into_option() == Some(0.) && holder.flex_shrink == 0.)
                || axis_size.is_auto())
                && holder.flex_basis.is_auto()
                && holder.flex_grow == 0.
                && holder.position == Position::Relative
                && holder.margin == DEFAULT.margin
        }
}

fn supported(s: &Style) -> bool {
    s.display == Display::Flex && s.overflow == DEFAULT.overflow
}

pub(in crate::tree::layout) fn padding(s: &Style) -> Option<Rect<f32>> {
    Some(Rect {
        left: pixels(s.padding.left)?,
        right: pixels(s.padding.right)?,
        top: pixels(s.padding.top)?,
        bottom: pixels(s.padding.bottom)?,
    })
}

struct Item {
    order: u32,
    id: NodeId,
    padding: Rect<f32>,
    margin: Rect<f32>,
    auto_margin: Rect<bool>,
    auto_cross: bool,
    main_margin: f32,
    cross_margin: f32,
    basis: f32,
    inner_basis: f32,
    grow: f32,
    shrink: f32,
    min: f32,
    max: f32,
    auto_min: bool,
    main: f32,
    cross: Option<f32>,
    cross_min: f32,
    cross_max: f32,
    align: f32,
    baseline: f32,
    natural: bool,
    cross_definite: bool,
    stretch_line: bool,
    frozen: bool,
    violation: f32,
}

impl Item {
    fn auto_edges(&self, row: bool) -> usize {
        let a = self.auto_margin;
        if row {
            a.left as usize + a.right as usize
        } else {
            a.top as usize + a.bottom as usize
        }
    }
}

// 先冻结已经受约束的子项。每轮按 grow 或 shrink × 内容区基准分配，触及
// 上下限的子项固定后再分配余量。分配前后都以逻辑像素运算，避免累计取整。
fn distribute(items: &mut [Item], space: f32, gaps: f32) -> Option<f32> {
    let used = gaps + items.iter().map(|i| i.main + i.main_margin).sum::<f32>();
    if used == space {
        return Some(0.);
    }
    let grow = used < space;
    if !grow && items.iter().any(|i| i.auto_min && i.shrink > 0.) {
        // 有内容的自动最小尺寸取决于 min-content，交回通用算法测量。
        return None;
    }
    for i in &mut *items {
        i.frozen = (i.grow == 0. && i.shrink == 0.)
            || if grow {
                i.basis > i.main
            } else {
                i.basis < i.main
            };
    }
    // 比例之和不足 1 时按初始剩余量限制本轮份额，间距单独计入。
    let mut initial = None;
    loop {
        let mut occupied = 0.;
        let mut weights = 0.;
        let mut factors = 0.;
        let mut pending = false;
        for i in &*items {
            if i.frozen {
                occupied += i.main + i.main_margin;
                continue;
            }
            pending = true;
            occupied += i.basis + i.main_margin;
            factors += if grow { i.grow } else { i.shrink };
            weights += if grow {
                i.grow
            } else {
                i.inner_basis * i.shrink
            };
        }
        if !weights.is_finite() || !factors.is_finite() || !occupied.is_finite() {
            return None;
        }
        if !pending {
            break;
        }
        let mut free = space - (gaps + occupied);
        let start = *initial.get_or_insert(free);
        if factors < 1. {
            let partial = start * factors - gaps;
            free = if grow {
                free.min(partial)
            } else {
                free.max(partial)
            };
        }
        let mut delta = 0.;
        for i in items.iter_mut().filter(|i| !i.frozen) {
            let weight = if grow {
                i.grow
            } else {
                i.inner_basis * i.shrink
            };
            let requested = if weights > 0. && free.is_normal() {
                i.basis + free * (weight / weights)
            } else {
                i.main
            };
            i.main = requested.clamp(i.min, i.max);
            i.violation = i.main - requested;
            delta += i.violation;
        }
        if delta == 0. {
            break;
        }
        if !delta.is_finite() {
            return None;
        }
        for i in &mut *items {
            i.frozen |= if delta > 0. {
                i.violation > 0.
            } else {
                i.violation < 0.
            };
        }
    }
    let free = space - (gaps + items.iter().map(|i| i.main + i.main_margin).sum::<f32>());
    free.is_finite().then_some(free)
}

// 自动主轴先向内容或嵌套容器查询尺寸，保留正式布局到整行的尺寸确定之后。
fn item(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    axis: Axis,
    main: Option<f32>,
    cross: Option<f32>,
    align: AlignItems,
    order: u32,
    wrap: bool,
    cross_available: AvailableSpace,
) -> Option<Item> {
    let node = view.node(id);
    let s = &node.style;
    let clipped = s.overflow != DEFAULT.overflow && viewport(view, id);
    if !(clipped || supported(s) || (s.display == Display::Grid && s.overflow == DEFAULT.overflow))
        || s.position != Position::Relative
        || s.inset != DEFAULT.inset
        || !s.flex_grow.is_finite()
        || !s.flex_shrink.is_finite()
        || s.flex_grow < 0.
        || s.flex_shrink < 0.
    {
        return None;
    }
    // 两个方向的百分比外边距都以内容区宽度为基准。外边距参与分行和剩余空间计算，
    // 不计入项目的收缩权重。
    let env = environment(view, id);
    let reference = if axis.row { main } else { cross };
    let auto_margin = s.margin.map(|v| v.is_auto());
    let auto_cross = if axis.row {
        auto_margin.top || auto_margin.bottom
    } else {
        auto_margin.left || auto_margin.right
    };
    let margin = if s.margin == DEFAULT.margin {
        Rect::ZERO
    } else {
        let edge = |v| limit(v, reference, 0., env);
        Rect {
            left: edge(s.margin.left)?,
            right: edge(s.margin.right)?,
            top: edge(s.margin.top)?,
            bottom: edge(s.margin.bottom)?,
        }
    };
    let (main_margin, cross_margin) = axis.split(margin.sum_axes());
    let align = s.align_self.unwrap_or(align);
    let factor = match align {
        AlignItems::START | AlignItems::NORMAL | AlignItems::STRETCH => 0.,
        AlignItems::CENTER => 0.5,
        AlignItems::END => 1.,
        _ => return None,
    };
    let pad = resolved_padding(s, reference, env);
    let (pad_main, pad_cross) = axis.split(pad.sum_axes());
    let (m, c) = axis.split(s.size);
    let (lo, lo_cross) = axis.split(s.min_size);
    let (hi, hi_cross) = axis.split(s.max_size);
    let min = limit(lo, main, pad_main, env)?.max(pad_main);
    let max = limit(hi, main, f32::INFINITY, env)?.max(min);
    let cross_min = limit(lo_cross, cross, pad_cross, env)?.max(pad_cross);
    let cross_max = limit(hi_cross, cross, f32::INFINITY, env)?.max(cross_min);
    let measure_space = match m.expand() {
        Dim::MinContent => Some(AvailableSpace::MinContent),
        Dim::MaxContent => Some(AvailableSpace::MaxContent),
        _ => None,
    };
    let resolve = |value: Dimension, parent: Option<f32>| {
        if let Dim::Calc(handle) = value.expand() {
            let n = crate::calc::resolve_handle(handle, crate::calc::CalcEnv { basis: parent.unwrap_or_default(), ..env });
            (n.is_finite() && n >= 0.).then_some(Some(n))
        } else if parent.is_none() && matches!(value.expand(), Dim::Percent(_)) {
            Some(None)
        } else {
            length(value, parent)
        }
    };
    let mut preferred = if measure_space.is_some() {
        None
    } else {
        resolve(m, main)?
    };
    let mut extent = match c.expand() {
        Dim::MinContent | Dim::MaxContent => None,
        _ => resolve(c, cross)?,
    };
    let mut stretch =
        !auto_cross && c.is_auto() && matches!(align, AlignItems::NORMAL | AlignItems::STRETCH);
    if let Some(ratio) = s.aspect_ratio {
        let bounded = s.min_size != DEFAULT.min_size || s.max_size != DEFAULT.max_size;
        if !ratio.is_finite() || ratio <= 0. { return None; }
        if stretch && preferred.is_none() && !wrap {
            extent = cross.map(|v| (v - cross_margin).max(pad_cross));
        }
        stretch = false;
        match (preferred, extent) {
            (None, Some(v)) => {
                let v = v.clamp(cross_min, cross_max);
                preferred = Some(if axis.row { v * ratio } else { v / ratio });
                if bounded {
                    extent = Some(if axis.row {
                        v.clamp(min / ratio, max / ratio)
                    } else {
                        v.clamp(min * ratio, max * ratio)
                    });
                }
            }
            (Some(v), None) => {
                let v = v.clamp(min, max);
                extent = Some(if axis.row { v / ratio } else { v * ratio });
            }
            (None, None) => {}
            _ => {}
        }
    }
    if stretch && !wrap {
        extent = cross.map(|n| n - cross_margin);
    }
    extent = extent.map(|v| v.clamp(cross_min, cross_max));
    let basis = resolve(s.flex_basis, main)?.or(preferred);
    let content = node.context.is_some() || !node.children.is_empty();
    let clips_main = if axis.row { s.overflow.x } else { s.overflow.y };
    let auto_min = content && lo.is_auto() && !clips_main.is_scroll_container();
    let grow = s.flex_grow;
    let shrink = s.flex_shrink;
    let natural = basis.is_none();
    let basis = if let Some(b) = basis {
        b
    } else if !content {
        0.
    } else {
        // 已知交叉轴宽度的单列，自动高度可直接由子项纵向测量得出。
        let available = axis.size(
            measure_space.unwrap_or(AvailableSpace::MaxContent),
            cross_available,
        );
        let result = view.compute_child(
            id,
            LayoutInput {
                run_mode: RunMode::ComputeSize,
                sizing_mode: SizingMode::ContentSize,
                axis: axis.request(),
                known_dimensions: axis.size(None, extent),
                parent_size: axis.size(None, cross),
                available_space: available,
                ..LayoutInput::HIDDEN
            },
        );
        axis.split(result.size).0
    };
    let basis = basis.max(pad_main);
    if !basis.is_finite() || extent.is_some_and(|v| !v.is_finite() || v < pad_cross) {
        return None;
    }
    Some(Item {
        order,
        id,
        padding: pad,
        margin,
        auto_margin,
        auto_cross,
        main_margin,
        cross_margin,
        basis,
        inner_basis: basis - pad_main,
        grow,
        shrink,
        min,
        max,
        auto_min,
        main: basis.clamp(min, max),
        cross: extent,
        cross_min,
        cross_max,
        align: factor,
        baseline: 0.,
        frozen: false,
        violation: 0.,
        natural,
        cross_definite: stretch || extent.is_some(),
        stretch_line: stretch && (wrap || cross.is_none()),
    })
}

pub(super) fn solve(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    input: LayoutInput,
) -> Option<LayoutOutput> {
    let parent = view.node(id);
    let s = &parent.style;
    let wrap = s.flex_wrap == FlexWrap::Wrap;
    if !(supported(s) || viewport(view, id))
        || (!wrap && (s.flex_wrap != FlexWrap::NoWrap || s.align_content != DEFAULT.align_content))
        || parent.children.is_empty()
    {
        return None;
    }
    let axis = Axis {
        row: match s.flex_direction {
            FlexDirection::Row => true,
            FlexDirection::Column => false,
        },
    };
    let env = environment(view, id);
    let pad = resolved_padding(s, input.parent_size.width, env);
    let (inset, side) = axis.split(pad.sum_axes());
    let (main_start, cross_start) = if axis.row {
        (pad.left, pad.top)
    } else {
        (pad.top, pad.left)
    };
    let axis_size = |known: Option<f32>, dim: Dimension, parent, lo, hi, pad: f32| -> Option<Option<f32>> {
        if known.is_some() || input.sizing_mode == SizingMode::ContentSize { return Some(known); }
        let minimum = limit(lo, parent, 0., env)?.max(pad);
        let maximum = limit(hi, parent, f32::INFINITY, env)?.max(minimum);
        let value = match dim.expand() {
            Dim::Length(v) => Some(v),
            Dim::Percent(p) => parent.map(|b| b * p),
            Dim::Calc(handle) => Some(crate::calc::resolve_handle(handle, crate::calc::CalcEnv { basis: parent.unwrap_or_default(), ..env })),
            _ => None,
        };
        Some(value.map(|v| v.clamp(minimum, maximum)))
    };
    let mut known = Size {
        width: axis_size(input.known_dimensions.width, s.size.width, input.parent_size.width, s.min_size.width, s.max_size.width, pad.horizontal_axis_sum())?,
        height: axis_size(input.known_dimensions.height, s.size.height, input.parent_size.height, s.min_size.height, s.max_size.height, pad.vertical_axis_sum())?,
    };
    if let Some(ratio) = s.aspect_ratio.filter(|v| v.is_finite() && *v > 0.) {
        match (known.width, known.height) {
            (Some(w), None) => known.height = Some(w / ratio),
            (None, Some(h)) => known.width = Some(h * ratio),
            _ => {}
        }
    }
    // 宽高为 auto 时也必须把内容测量结果限制在上下界内，尤其是浮层的限高视口。
    let min = Size {
        width: limit(s.min_size.width, input.parent_size.width, 0., env)?.max(pad.horizontal_axis_sum()),
        height: limit(s.min_size.height, input.parent_size.height, 0., env)?.max(pad.vertical_axis_sum()),
    };
    let max = Size {
        width: limit(s.max_size.width, input.parent_size.width, f32::INFINITY, env)?.max(min.width),
        height: limit(s.max_size.height, input.parent_size.height, f32::INFINITY, env)?.max(min.height),
    };
    known.width = known.width.map(|n| n.clamp(min.width, max.width));
    known.height = known.height.map(|n| n.clamp(min.height, max.height));
    let gaps = Size {
        width: s.gap.width.resolve_or_zero(known.width.map(|v| (v - pad.horizontal_axis_sum()).max(0.)), |h,b| view.resolve_calc(h,b)).max(0.),
        height: s.gap.height.resolve_or_zero(known.height.map(|v| (v - pad.vertical_axis_sum()).max(0.)), |h,b| view.resolve_calc(h,b)).max(0.),
    };
    let gap = axis.split(gaps).0;
    let (outer_main, outer_cross) = axis.split(known);
    let main = outer_main.map(|v| v - inset);
    let cross = outer_cross.map(|v| v - side);
    if main.is_some_and(|v| v < 0.) || cross.is_some_and(|v| v < 0.) {
        return None;
    }
    let count = parent.children.len();
    let justify = s.justify_content;
    let baseline = s.align_items == AlignItems::BASELINE;
    if baseline && (!axis.row || wrap || cross.is_none() || main.is_none()) {
        return None;
    }
    let align = if baseline {
        AlignItems::START
    } else {
        s.align_items
    };
    let measuring = input.run_mode == RunMode::ComputeSize;
    if measuring && let Some(width) = known.width {
        if let Some(height) = known.height {
            return Some(LayoutOutput::from_outer_size(Size { width, height }));
        }
        if input.axis == RequestedAxis::Horizontal {
            return Some(LayoutOutput::from_outer_size(Size { width, height: 0. }));
        }
    }
    let cross_available = match (cross, axis.split(input.available_space).1) {
        (Some(n), _) => AvailableSpace::Definite(n),
        (None, AvailableSpace::Definite(n)) => AvailableSpace::Definite((n - side).max(0.)),
        (_, v) => v,
    };
    let mode = s.align_content;
    let cross_gap = if wrap {
        axis.split(gaps).1
    } else {
        0.
    };

    let positioned = matches!(s.position, Position::Relative | Position::Absolute);
    if wrap
        && axis.row
        && !baseline
        && matches!(view.node(id).linear_children, super::Children::Wrap(_))
        && let Some(output) = wrap::solve(
            view,
            id,
            known,
            pad,
            gap,
            cross_gap,
            cross_available,
            measuring,
        )
    {
        return Some(output);
    }
    let mut can_reuse =
        !measuring && !wrap && axis.row && !baseline && main.is_some() && cross.is_some();

    if !measuring && matches!(view.node(id).linear_children, super::Children::Row { .. }) {
        view.node_mut(id).linear_children = super::Children::General;
    }
    if !axis.row
        && !wrap
        && count >= 2
        && let Some(result) = stack::solve(view, id, known, pad, gap, measuring)
    {
        return Some(result);
    }
    if !measuring
        && matches!(
            view.node(id).linear_children,
            super::Children::Stack(_) | super::Children::Wrap(_)
        )
    {
        view.node_mut(id).linear_children = super::Children::General;
    }
    let mut anchors = InlineVec::<absolute::Anchor, 2>::new();
    let mut items = InlineVec::<Item, 4>::new();
    for i in 0..count {
        let child = view.node(id).children[i];
        if view.node(child).style.position == Position::Absolute {
            if !positioned {
                return None;
            }
            if !measuring {
                let area = Size {
                    width: known.width?,
                    height: known.height?,
                };
                anchors.push(absolute::resolve(view, child, i as u32, area)?);
            }
            continue;
        }
        if can_reuse && view.node(child).style.overflow != DEFAULT.overflow {
            can_reuse = false;
        }
        if baseline && view.node(child).style.align_self.is_some() {
            return None;
        }
        let next = item(
            view,
            child,
            axis,
            main,
            cross,
            align,
            i as u32,
            wrap,
            cross_available,
        )?;
        if baseline && (next.cross_margin != 0. || next.auto_cross) {
            return None;
        }
        // 小型容器不分配，碰到不支持的首批子项时也不为整张列表预留空间。
        if items.len() == items.capacity() {
            items.reserve_exact(count - i);
        }
        items.push(next);
    }
    let gaps = gap * items.len().saturating_sub(1) as f32;
    let outer = outer_main.unwrap_or_else(|| {
        items.iter().map(|i| i.main + i.main_margin).sum::<f32>() + gaps + inset
    });
    let outer = outer.clamp(axis.split(min).0, axis.split(max).0);
    let space = outer - inset;
    if !space.is_finite() || space < 0. {
        return None;
    }
    let outer = if main.is_some() { space + inset } else { outer };
    if measuring && input.axis == axis.request() {
        return Some(LayoutOutput::from_outer_size(axis.size(outer, 0.)));
    }
    // 只在实际需要收缩时才查询自动最小尺寸。用内容区固有宽高，
    // 并保留原始基准值作为收缩权重。比例传递等复杂情况保持通用路径。
    if !wrap
        && main.is_some()
        && items.iter().map(|i| i.main + i.main_margin).sum::<f32>() + gaps > space
    {
        for i in items.iter_mut().filter(|i| i.auto_min && i.shrink > 0.) {
            if view.node(i.id).style.aspect_ratio.is_some() { continue; }
            let result = view.compute_child(
                i.id,
                LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    sizing_mode: SizingMode::ContentSize,
                    axis: axis.request(),
                    known_dimensions: axis.size(None, i.cross),
                    parent_size: axis.size(None, cross),
                    available_space: axis.size(AvailableSpace::MinContent, cross_available),
                    ..LayoutInput::HIDDEN
                },
            );
            i.min = i.min.max(axis.split(result.size).0.min(i.basis).min(i.max));
            i.main = i.basis.clamp(i.min, i.max);
            i.auto_min = false;
        }
    }
    let reusable = if can_reuse && anchors.is_empty() {
        reuse::candidate(&items, gaps, space, justify)
    } else {
        None
    };
    let mut lines = lines::break_lines(&mut items, wrap, space, gap, justify, axis.row)?;
    let inner = axis.size(Some(space), cross);
    for i in &mut items {
        if i.main < axis.split(i.padding.sum_axes()).0 {
            return None;
        }
        let node = view.node(i.id);
        if let Some(ratio) = node.style.aspect_ratio.filter(|v| v.is_finite() && *v > 0.)
            && axis.split(node.style.size).1.is_auto()
        {
            i.cross = Some((if axis.row { i.main / ratio } else { i.main * ratio }).clamp(i.cross_min, i.cross_max));
        }
        if i.cross.is_none() {
            let cross_style = axis.split(view.node(i.id).style.size).1;
            let offer = match cross_style.expand() {
                Dim::MinContent => AvailableSpace::MinContent,
                Dim::MaxContent => AvailableSpace::MaxContent,
                _ => cross_available,
            };
            let result = view.compute_child(
                i.id,
                LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    sizing_mode: SizingMode::ContentSize,
                    axis: Axis { row: !axis.row }.request(),
                    known_dimensions: axis.size(Some(i.main), None),
                    known_dimensions_are_definite: axis.size(true, !axis.row),
                    parent_size: inner,
                    available_space: axis.size(AvailableSpace::Definite(outer), offer),
                    ..LayoutInput::HIDDEN
                },
            );
            i.cross = Some(axis.split(result.size).1.clamp(i.cross_min, i.cross_max));
        }
    }
    for line in &mut lines {
        for i in &items[line.items.clone()] {
            line.extent = line.extent.max(i.cross? + i.cross_margin);
        }
        if !wrap {
            line.extent = cross.unwrap_or(line.extent);
        }
    }
    let (content, first_line, between_lines) = lines::align(&mut lines, cross, cross_gap, mode)?;
    let natural_cross = outer_cross.unwrap_or(content + side);
    let used_cross = natural_cross.clamp(axis.split(min).1, axis.split(max).1);
    if outer_cross.is_none() && used_cross != natural_cross && !measuring {
        let mut fixed = input;
        fixed.known_dimensions = axis.size(Some(outer), Some(used_cross));
        return solve(view, id, fixed);
    }
    let size = axis.size(outer, used_cross);
    if measuring {
        return Some(LayoutOutput::from_outer_size(size));
    }
    // 所有行和锚点已确定，之后不再回退。
    // 只对同一行的基线组预取基线。正式放置沿用相同约束，直接命中叶子缓存。
    if baseline && items.len() > 1 {
        let mut max = 0.0_f32;
        for i in &mut items {
            let height = i.cross.expect("交叉轴已测量");
            let result = view.compute_child(
                i.id,
                LayoutInput {
                    run_mode: RunMode::PerformLayout,
                    sizing_mode: SizingMode::ContentSize,
                    known_dimensions: Size {
                        width: Some(i.main),
                        height: Some(height),
                    },
                    known_dimensions_are_definite: Size {
                        width: true,
                        height: i.cross_definite,
                    },
                    parent_size: if view.node(i.id).children.is_empty() {
                        Size::NONE
                    } else {
                        inner
                    },
                    available_space: size.map(AvailableSpace::Definite),
                    ..LayoutInput::HIDDEN
                },
            );
            i.baseline = result.baselines.first.unwrap_or(height);
            max = max.max(i.baseline);
        }
        for i in &mut items {
            i.baseline = max - i.baseline;
        }
    }
    let mut output = LayoutOutput::from_outer_size(size);
    let mut overflow = Rect::ZERO;
    let mut origin = cross_start;
    let mut first_baseline = None;
    for (line_number, line) in lines.iter().enumerate() {
        let line_gap = if line_number == 0 {
            first_line
        } else {
            between_lines
        };
        let mut cursor = main_start;
        for (n, i) in items[line.items.clone()].iter().enumerate() {
            let offset = if n == 0 { line.first } else { line.between };
            let extent = if i.stretch_line {
                (line.extent - i.cross_margin).clamp(i.cross_min, i.cross_max)
            } else {
                i.cross.expect("交叉轴已测量")
            };
            let remaining = line.extent - extent - i.cross_margin;
            let mut margin = i.margin;
            // 交叉轴自动外边距在行高确定后分配，优先于单项对齐。
            let offset_cross = if i.auto_cross {
                let share = remaining / i.auto_edges(!axis.row) as f32;
                let a = i.auto_margin;
                if axis.row {
                    if a.top {
                        margin.top = share;
                    }
                    if a.bottom {
                        margin.bottom = share;
                    }
                } else {
                    if a.left {
                        margin.left = share;
                    }
                    if a.right {
                        margin.right = share;
                    }
                }
                0.
            } else {
                remaining * i.align + i.baseline
            };
            let pos = axis.size(cursor + offset, origin + offset_cross + line_gap);
            cursor += offset + i.main_margin + i.main;
            let location = Point {
                x: pos.width + margin.left,
                y: pos.height + margin.top,
            };
            #[cfg(feature = "inspect")]
            view.tree
                .trace
                .record(id, i.id, i.basis.clamp(i.min, i.max), i.main);
            let target = axis.size(i.main, extent);
            let definite = axis.size(
                main.is_some() || !i.natural,
                i.cross_definite
                    || (!axis.row && matches!(cross_available, AvailableSpace::Definite(_))),
            );
            let baseline = place(
                view,
                &mut output,
                &mut overflow,
                i.id,
                i.order,
                location,
                i.padding,
                margin,
                target,
                inner,
                definite,
                n == 0 && line_number == 0,
            );
            if n == 0 && line_number == 0 {
                first_baseline = Some(baseline);
            }
        }
        origin += line_gap + line.extent;
    }
    if wrap && axis.row && !baseline && anchors.is_empty() {
        wrap::remember(view, id, &items, first_baseline);
    }
    if let Some((total, elastic)) = reusable
        && let Some(baseline) = output.baselines.first
    {
        let independent = items.iter().all(|i| {
            let style = &view.node(i.id).style;
            let fixed =
                |v: LengthPercentageAuto| matches!(v.expand(), Limit::Auto | Limit::Length(_));
            let independent_basis = if Some(i.order as usize) == elastic.map(usize::from) {
                style.flex_basis.into_option() == Some(0.)
                    || (style.flex_basis.is_auto() && style.size.width.into_option() == Some(0.))
            } else {
                style.flex_basis.is_auto()
                    && matches!(style.size.width.expand(), Dim::Length(_) | Dim::MaxContent)
            };
            independent_basis
                && fixed(style.min_size.width)
                && fixed(style.max_size.width)
                && style.aspect_ratio.is_none()
                && !matches!(style.size.height.expand(), Dim::Calc(_))
        });
        view.node_mut(id).linear_children = super::Children::Row {
            size,
            total,
            elastic,
            independent,
            baseline,
        };
    }
    Some(finish(view, id, output, overflow, anchors))
}

// Flex 与 Grid 共用直接锚点的放置、溢出传播和取整遍历。
pub(in crate::tree::layout) fn finish(
    view: &mut TreeView<'_, '_>,
    _id: NodeId,
    mut output: LayoutOutput,
    mut overflow: Rect<f32>,
    anchors: InlineVec<absolute::Anchor, 2>,
) -> LayoutOutput {
    if !anchors.is_empty() {
        for a in anchors {
            place(
                view,
                &mut output,
                &mut overflow,
                a.id,
                a.order,
                a.location,
                a.padding,
                a.margin,
                a.size,
                a.area.map(Some),
                Size {
                    width: true,
                    height: true,
                },
                false,
            );
        }
    }
    output.scrollable_overflow_rect =
        ScrollableOverflow::new(overflow, Point { x: false, y: false });
    output
}

fn place(
    view: &mut TreeView<'_, '_>,
    output: &mut LayoutOutput,
    overflow: &mut Rect<f32>,
    id: NodeId,
    order: u32,
    location: Point<f32>,
    padding: Rect<f32>,
    margin: Rect<f32>,
    target: Size<f32>,
    inner: Size<Option<f32>>,
    definite: Size<bool>,
    first: bool,
) -> f32 {
    // 线性路径已解析完百分比和混合单位。这里的叶子有两轴确定尺寸、
    // 像素内边距、无滚动条，不必因父项缩放而重复排版同宽的文字。
    // 子容器仍保留双轴参照，供内部百分比和定位使用。
    let parent_size = if view.node(id).children.is_empty() {
        Size::NONE
    } else {
        inner
    };
    let result = view.compute_child(
        id,
        LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::ContentSize,
            known_dimensions: target.map(Some),
            parent_size,
            known_dimensions_are_definite: definite,
            available_space: output.size.map(AvailableSpace::Definite),
            ..LayoutInput::HIDDEN
        },
    );
    // 单独保留子项基线，避免折行后从旧位置反推造成浮点尾差。
    let baseline = result.baselines.first.unwrap_or(result.size.height);
    if first {
        output.baselines = Baselines::from_first(Some(location.y + baseline));
    }
    let rect = if view.node(id).style.overflow != DEFAULT.overflow {
        Rect::ZERO
    } else {
        result.scrollable_overflow_rect.rect()
    };
    let right = result.size.width.max(rect.right);
    let bottom = result.size.height.max(rect.bottom);
    if right > 0. && bottom > 0. {
        *overflow = overflow.union(Rect {
            left: location.x + rect.left,
            top: location.y + rect.top,
            right: location.x + right,
            bottom: location.y + bottom,
        });
    }
    view.node_mut(id).place(Layout {
        size: result.size,
        padding,
        margin,
        location,
        scrollable_overflow_rect: result.scrollable_overflow_rect,
        ..Layout::with_order(order)
    });
    baseline
}
