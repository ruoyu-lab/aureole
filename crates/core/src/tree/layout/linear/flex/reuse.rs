//! 横排仅改变间距或主轴对齐时，复用已确定的子项，按需重排唯一的弹性项。
//! 子项变化沿原来的脏标记链使本行失效，发生收缩后须重新建立记录。
use super::super::Children;
use super::{DEFAULT, Item, TreeView, spacing};
use crate::layout_types::{
    Baselines, JustifyContent, LayoutOutput, NodeId, Point, Rect, ScrollableOverflow, Size,
};

// 可复用行允许一个交叉轴尺寸固定、主轴基准为零且不受上下限约束的弹性项。
// 需要重算基线、收缩、换行或分摊剩余空间时仍由完整算法求解。
pub(super) fn candidate(
    items: &[Item],
    gaps: f32,
    space: f32,
    justify: JustifyContent,
) -> Option<(f32, Option<u16>)> {
    let mut total = 0.;
    let mut elastic = None;
    for i in items {
        if i.margin != Rect::ZERO || i.auto_cross || i.auto_edges(true) != 0 {
            return None;
        }
        if i.grow > 0. {
            if elastic.is_some()
                || i.order == 0
                || i.grow < 1.
                || i.basis != 0.
                || i.min != 0.
                || i.max.is_finite()
                || !i.cross_definite
                || !matches!(justify, JustifyContent::NORMAL | JustifyContent::START)
            {
                return None;
            }
            elastic = Some(u16::try_from(i.order).ok()?);
        }
        total += i.main;
    }
    (total + gaps <= space).then_some((total, elastic))
}

pub(in crate::tree::layout::linear) fn shift(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    input: crate::layout_types::LayoutInput,
) -> Option<LayoutOutput> {
    let row = view.node(id);
    let Children::Row {
        size,
        total,
        baseline,
        elastic,
        independent,
    } = row.linear_children
    else {
        return None;
    };
    let s = &row.style;
    let width = input.known_dimensions.width?;
    if !input.known_dimensions_are_definite.width
        || !width.is_finite()
        || (!independent && width != size.width)
        || input.known_dimensions.height != Some(size.height)
        || s.flex_wrap != DEFAULT.flex_wrap
        || s.align_content != DEFAULT.align_content
        || !super::super::simple_box(s)
    {
        return None;
    }
    let size = Size {
        width,
        height: size.height,
    };
    let count = row.children.len();
    let padding = super::padding(s)?;
    let start = padding.left;
    let gap = super::pixels(s.gap.width)?;
    let justify = s.justify_content;
    let free = (size.width - padding.horizontal_axis_sum()) - (total + gap * (count - 1) as f32);
    if free < 0. {
        return None;
    }
    if elastic.is_some() && !matches!(justify, JustifyContent::NORMAL | JustifyContent::START) {
        return None;
    }
    let (first, between) = spacing(
        justify,
        count,
        if elastic.is_some() { 0. } else { free },
        gap,
    )?;
    view.tree.flex_local_layouts += 1;
    view.tree.flex_reused_items += count - usize::from(elastic.is_some());
    let mut output = LayoutOutput::from_outer_size(size);
    output.baselines = Baselines::from_first(Some(baseline));
    let mut cursor = start;
    let mut overflow = Rect::ZERO;
    for n in 0..count {
        let child_id = view.node(id).children[n];
        #[cfg(feature = "inspect")]
        {
            let width = view.node(child_id).unrounded_layout.size.width;
            if elastic.map(usize::from) == Some(n) {
                view.tree.trace.record(id, child_id, 0., free);
            } else {
                view.tree.trace.record(id, child_id, width, width);
            }
        }
        let id = child_id;
        let offset = if n == 0 { first } else { between };
        let x = cursor + offset;
        if elastic.map(usize::from) == Some(n) {
            let raw = view.node(id).unrounded_layout;
            super::place(
                view,
                &mut output,
                &mut overflow,
                id,
                raw.order,
                Point {
                    x,
                    y: raw.location.y,
                },
                raw.padding,
                Rect::ZERO,
                Size {
                    width: free,
                    height: raw.size.height,
                },
                Size {
                    width: Some(size.width - padding.horizontal_axis_sum()),
                    height: Some(size.height - padding.vertical_axis_sum()),
                },
                Size {
                    width: true,
                    height: true,
                },
                false,
            );
            cursor += offset + free;
            continue;
        }
        let raw = &view.node(id).unrounded_layout;
        cursor += offset + raw.size.width;
        relocate(
            view,
            id,
            Point {
                x,
                y: raw.location.y,
            },
            &mut overflow,
        );
    }
    output.scrollable_overflow_rect =
        ScrollableOverflow::new(overflow, Point { x: false, y: false });
    Some(output)
}

// 尺寸和子树都不变时只平移。取整仍使用更新后的累计坐标。
pub(super) fn relocate(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    location: Point<f32>,
    overflow: &mut Rect<f32>,
) {
    let child = view.node_mut(id);
    let layout = &mut child.unrounded_layout;
    if layout.location != location {
        layout.location = location;
        child.rounded_at = None;
    }
    let rect = layout.scrollable_overflow_rect.rect();
    let w = layout.size.width.max(rect.right);
    let h = layout.size.height.max(rect.bottom);
    if w > 0. && h > 0. {
        *overflow = overflow.union(Rect {
            left: location.x + rect.left,
            top: location.y + rect.top,
            right: location.x + w,
            bottom: location.y + h,
        });
    }
}
