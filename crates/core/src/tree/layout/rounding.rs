//! 对未变子树复用上次的像素对齐结果。父级只移动了半个像素也可能
//! 改变所有下级边缘，比较时必须用未取整的累计坐标。
use super::TreeView;
use crate::layout_types::{Layout, NodeId, Point, Rect, ScrollableOverflow};

#[inline]
fn snap(v: f32) -> f32 {
    (v + 0.5).floor()
}

fn align(mut layout: Layout, parent: [f32; 2], [x, y]: [f32; 2]) -> Layout {
    let right = x + layout.size.width;
    let bottom = y + layout.size.height;
    let (l, t, r, b) = (snap(x), snap(y), snap(right), snap(bottom));
    layout.location = Point {
        x: l - snap(parent[0]),
        y: t - snap(parent[1]),
    };
    layout.size.width = r - l;
    layout.size.height = b - t;
    if layout.padding == Rect::ZERO && layout.scrollable_overflow_rect.rect() == Rect::ZERO {
        return layout;
    }
    let v = layout.padding;
    layout.padding = Rect {
        left: snap(x + v.left) - l,
        right: r - snap(right - v.right),
        top: snap(y + v.top) - t,
        bottom: b - snap(bottom - v.bottom),
    };
    let overflow = layout.scrollable_overflow_rect;
    let raw = overflow.rect();
    let edge = |o: f32, v: f32| (snap(o + v) - snap(o)).copysign(v);
    layout.scrollable_overflow_rect = ScrollableOverflow::new(
        Rect {
            left: edge(x, raw.left),
            right: edge(x, raw.right),
            top: edge(y, raw.top),
            bottom: edge(y, raw.bottom),
        },
        overflow.is_reversed(),
    );
    layout
}

pub(super) fn apply(view: &mut TreeView<'_, '_>, id: NodeId) {
    visit(view, id, [0.; 2]);
}

fn visit(view: &mut TreeView<'_, '_>, id: NodeId, parent: [f32; 2]) {
    let stamp = (parent, view.rounding_axes(id));
    let node = view.node(id);
    if node.rounded_at == Some(stamp) {
        return;
    }
    let raw = node.unrounded_layout;
    let origin = [parent[0] + raw.location.x, parent[1] + raw.location.y];
    view.finish_geometry(id, &align(raw, parent, origin), stamp.1);
    view.node_mut(id).rounded_at = Some(stamp);
    // 没有动画的跨格空叶子共用一个累计原点，无须为每个叶子重新查询父级轴。
    let node = view.node(id);
    if view.tree.redraw
        && node.motion == 0
        && node.child_motion == Some(0)
        && matches!(&node.linear_children, super::linear::Children::Grid(cache) if cache.placed && cache.empty_tiles)
    {
        round_tiles(view, id, origin);
        return;
    }
    for i in 0..view.node(id).children.len() {
        let child = view.node(id).children[i];
        // 所有子项由直接父节点定位，每个子树在文档顺序中只访问一次。
        visit(view, child, origin);
    }
}

// 此路径由网格编译时验证零内外边距、空内容、无子树。保留两条边各自取整的顺序。
fn round_tiles(view: &mut TreeView<'_, '_>, id: NodeId, parent: [f32; 2]) {
    let stamp = Some((parent, 0));
    let left = snap(parent[0]);
    let top = snap(parent[1]);
    let mut changed = false;
    for i in 0..view.node(id).children.len() {
        let child = view.node(id).children[i];
        let node = view.node_mut(child);
        if node.rounded_at == stamp {
            continue;
        }
        let raw = &node.unrounded_layout;
        let x = parent[0] + raw.location.x;
        let y = parent[1] + raw.location.y;
        let l = snap(x);
        let t = snap(y);
        let location = Point {
            x: l - left,
            y: t - top,
        };
        let size = crate::layout_types::Size {
            width: snap(x + raw.size.width) - l,
            height: snap(y + raw.size.height) - t,
        };
        changed |= node.final_layout.location != location || node.final_layout.size != size;
        node.final_layout = Layout {
            size,
            location,
            ..Layout::with_order(raw.order)
        };
        node.rounded_at = stamp;
    }
    if changed {
        view.tree.watch_geometry = None;
    }
}
