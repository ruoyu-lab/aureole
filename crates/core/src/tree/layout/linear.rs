//! 单行横排、单列竖排。先尝试固定子项的尺寸汇总，再尝试有内容或需要伸缩的单行。
//! 约束检查期间可以查询内容尺寸。整行可解才写入子项位置，否则交给通用 Flex 求解器。
pub(super) mod flex;

use super::{LayoutNode, TreeView};
use crate::layout_types::{
    AlignItems, AvailableSpace, Baselines, Dimension, Display, ExpandedLengthPercentage,
    FlexDirection, FlexWrap, JustifyContent, Layout, LayoutInput, LayoutOutput, LengthPercentage,
    NodeId, Point, Position, Rect, RequestedAxis, RunMode, ScrollableOverflow, Size, SizingMode,
    Style,
};

pub(super) const DEFAULT: &Style = &Style::DEFAULT;

pub(super) fn pixels(value: LengthPercentage) -> Option<f32> {
    match value.expand() {
        ExpandedLengthPercentage::Length(v) if v >= 0. && v.is_finite() => Some(v),
        _ => None,
    }
}

// 用两层 Option 区分自动尺寸和本求解器不能处理的尺寸。
pub(super) fn constraint(
    known: Option<f32>,
    style: Dimension,
    mode: SizingMode,
) -> Option<Option<f32>> {
    let length = if known.is_some() || mode == SizingMode::ContentSize || style.is_auto() {
        known
    } else {
        Some(style.into_option()?)
    };
    if length.is_some_and(|v| !v.is_finite() || v < 0.) {
        return None;
    }
    Some(length)
}

pub(super) fn simple_box(s: &Style) -> bool {
    s.min_size == DEFAULT.min_size
        && s.max_size == DEFAULT.max_size
        && s.overflow == DEFAULT.overflow
        && s.aspect_ratio.is_none()
}

fn fixed_child(node: &LayoutNode) -> Option<Size<f32>> {
    let s = &node.style;
    if node.context.is_some()
        || !node.children.is_empty()
        || s.display != Display::Flex
        || !matches!(s.position, Position::Relative | Position::Static)
        || s.flex_grow != 0.
        || !s.flex_basis.is_auto()
        || s.align_self.is_some()
        || s.inset != DEFAULT.inset
        || s.margin != DEFAULT.margin
        || s.padding != DEFAULT.padding
        || !simple_box(s)
    {
        return None;
    }
    let width = s.size.width.into_option()?;
    let height = s.size.height.into_option()?;
    (width > 0. && height > 0. && width.is_finite() && height.is_finite())
        .then_some(Size { width, height })
}

/// 只缓存直接子项的约束，不含容器自己的宽高、方向、间距或内边距。
pub(super) enum Children {
    Grid(Box<super::grid::reuse::Cache>),
    Wrap(Box<flex::wrap::Cache>),
    Stack(flex::stack::Summary),
    Unknown,
    General,
    // 用固定路径已有的存储记录上一行的自然总宽度，不为每个子项再建缓存。
    Row {
        size: Size<f32>,
        total: f32,
        baseline: f32,
        // 唯一可伸缩的零基准项。没有它时只需要平移。
        elastic: Option<u16>,
        independent: bool,
    },
    Fixed {
        sum: Size<f32>,
        largest: Size<f32>,
    },
}

fn measure_children(view: &TreeView<'_, '_>, id: NodeId) -> Children {
    let mut sum = Size::ZERO;
    let mut largest = Size::ZERO;
    for &child in &view.node(id).children {
        let Some(item) = fixed_child(view.node(child)) else {
            return Children::General;
        };
        sum.width += item.width;
        sum.height += item.height;
        largest.width = largest.width.max(item.width);
        largest.height = largest.height.max(item.height);
    }
    Children::Fixed { sum, largest }
}

// 首项之前的空白、其余项之前的空白。单项的 space-between 靠起点。
pub(super) fn spacing(
    mode: JustifyContent,
    count: usize,
    free: f32,
    gap: f32,
) -> Option<(f32, f32)> {
    // 溢出时均分退回起点，包含分配后出现的负浮点尾差。
    if free <= 0.
        && matches!(
            mode,
            JustifyContent::SPACE_BETWEEN
                | JustifyContent::SPACE_AROUND
                | JustifyContent::SPACE_EVENLY
        )
    {
        return Some((0., gap));
    }
    let n = count as f32;
    Some(match mode {
        JustifyContent::START | JustifyContent::NORMAL | JustifyContent::STRETCH => (0., gap),
        JustifyContent::CENTER => (free * 0.5, gap),
        JustifyContent::END => (free, gap),
        JustifyContent::SPACE_BETWEEN if count > 1 => (0., gap + free / (n - 1.)),
        JustifyContent::SPACE_BETWEEN => (0., gap),
        JustifyContent::SPACE_AROUND => (free / n * 0.5, gap + free / n),
        JustifyContent::SPACE_EVENLY => (free / (n + 1.), gap + free / (n + 1.)),
    })
}

pub(super) fn solve(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    input: LayoutInput,
) -> Option<LayoutOutput> {
    // 已放置的行在进入通用约束准备之前判断复用，尤其是表格的间距更新。
    if input.run_mode == RunMode::PerformLayout
        && matches!(view.node(id).linear_children, Children::Row { .. })
        && let Some(result) = flex::reuse::shift(view, id, input)
    {
        return Some(result);
    }
    fixed(view, id, input).or_else(|| flex::solve(view, id, input))
}

fn fixed(view: &mut TreeView<'_, '_>, id: NodeId, input: LayoutInput) -> Option<LayoutOutput> {
    if matches!(view.node(id).linear_children, Children::Unknown) {
        view.node_mut(id).linear_children = measure_children(view, id);
    }
    let Children::Fixed { sum, largest } = view.node(id).linear_children else {
        return None;
    };
    let parent = view.node(id);
    let s = &parent.style;
    let row = match s.flex_direction {
        FlexDirection::Row => true,
        FlexDirection::Column => false,
    };
    if s.flex_wrap != FlexWrap::NoWrap || s.align_content != DEFAULT.align_content || !simple_box(s)
    {
        return None;
    }
    let align = match s.align_items {
        AlignItems::NORMAL | AlignItems::STRETCH | AlignItems::START => 0.,
        AlignItems::CENTER => 0.5,
        AlignItems::END => 1.,
        _ => return None,
    };
    let width = constraint(
        input.known_dimensions.width,
        s.size.width,
        input.sizing_mode,
    )?;
    let height = constraint(
        input.known_dimensions.height,
        s.size.height,
        input.sizing_mode,
    )?;
    let left = pixels(s.padding.left)?;
    let top = pixels(s.padding.top)?;
    let pad_x = left + pixels(s.padding.right)?;
    let pad_y = top + pixels(s.padding.bottom)?;
    let gap = pixels(if row { s.gap.width } else { s.gap.height })?;
    let count = parent.children.len();
    let (total, largest) = if row {
        (sum.width, largest.height)
    } else {
        (sum.height, largest.width)
    };
    let used = total + gap * (count - 1) as f32;
    let mut size = Size {
        width: width.unwrap_or(pad_x + if row { used } else { largest }),
        height: height.unwrap_or(pad_y + if row { largest } else { used }),
    };
    let inner = Size {
        width: size.width - pad_x,
        height: size.height - pad_y,
    };
    let (main, cross) = if row {
        (inner.width, inner.height)
    } else {
        (inner.height, inner.width)
    };
    // 空间不足可能触发收缩和最小内容尺寸，留给通用路径。
    if !main.is_finite() || !cross.is_finite() || main < used || cross < largest {
        return None;
    }
    let measuring = input.run_mode == RunMode::ComputeSize;
    // 完全指定的尺寸，以及只问已知宽度的情况，不经过内外尺寸的浮点换算。
    if measuring && width.is_some() {
        if height.is_some() {
            return Some(LayoutOutput::from_outer_size(size));
        }
        if input.axis == RequestedAxis::Horizontal {
            return Some(LayoutOutput::from_outer_size(Size { height: 0., ..size }));
        }
    }
    if row && width.is_some() {
        size.width = main + pad_x;
    } else if !row && height.is_some() {
        size.height = main + pad_y;
    }
    if measuring {
        // 只测主轴时，另一轴是未求解的占位值，不能把它作为完整的测量结果。
        match (row, input.axis) {
            (true, RequestedAxis::Horizontal) => size.height = 0.,
            (false, RequestedAxis::Vertical) => size.width = 0.,
            _ => {}
        }
        return Some(LayoutOutput::from_outer_size(size));
    }
    let (first, between) = spacing(s.justify_content, count, main - used, gap)?;
    let mut cursor = if row { left } else { top };
    let mut overflow = Rect::ZERO;
    let mut baseline = None;
    for order in 0..count {
        let child = view.node(id).children[order];
        let node = view.node_mut(child);
        let dimensions = node.style.size;
        let item = Size {
            width: dimensions.width.value(),
            height: dimensions.height.value(),
        };
        let space = if order == 0 { first } else { between };
        let location = if row {
            Point {
                x: cursor + space,
                y: top + (cross - item.height) * align,
            }
        } else {
            Point {
                x: left + (cross - item.width) * align,
                y: cursor + space,
            }
        };
        cursor += space + if row { item.width } else { item.height };
        overflow.right = overflow.right.max(location.x + item.width);
        overflow.bottom = overflow.bottom.max(location.y + item.height);
        if order == 0 {
            baseline = Some(location.y + item.height);
        }
        // 没有内容、内边距和子节点的叶子无需再测量。首次求解填入终态缓存，
        // 保持脏标记链有效。子项约束不变时父项的间距和尺寸只会影响它的位置。
        if node.cache.is_empty() {
            let leaf = LayoutOutput::from_outer_size(item);
            node.cache.place(
                &LayoutInput {
                    run_mode: RunMode::PerformLayout,
                    sizing_mode: SizingMode::ContentSize,
                    known_dimensions: item.map(Some),
                    parent_size: inner.map(Some),
                    available_space: size.map(AvailableSpace::Definite),
                    ..LayoutInput::HIDDEN
                },
                leaf,
            );
        }
        node.place(Layout {
            size: item,
            location,
            ..Layout::with_order(order as u32)
        });
    }
    let output = LayoutOutput::from_sizes_and_baselines(
        size,
        ScrollableOverflow::new(overflow, Point { x: false, y: false }),
        Baselines::from_first(baseline),
    );
    Some(output)
}
