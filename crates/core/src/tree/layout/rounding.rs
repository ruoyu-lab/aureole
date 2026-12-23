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
    visit(view, id, [0.; 2], None);
}

// 镜像轴由父内容区的两条边决定。父宽变化或切换方向时，子树即便没有移动也必须重新对齐。
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Stamp {
    parent: [f32; 2],
    axes: u8,
    mirror: Option<f32>,
}

fn flow_right(view: &TreeView<'_, '_>, id: NodeId) -> f32 {
    view.node(id).children.iter().fold(0.0_f32, |right, &child| {
        let c = view.node(child);
        if c.style.position.is_out_of_flow() || c.style.display == crate::layout_types::Display::None {
            return right;
        }
        right.max(c.unrounded_layout.location.x + c.unrounded_layout.size.width)
    })
}

fn visit(view: &mut TreeView<'_, '_>, id: NodeId, parent: [f32; 2], mirror: Option<f32>) {
    let stamp = Stamp { parent, axes: view.rounding_axes(id), mirror };
    let node = view.node(id);
    if node.rounded_at == Some(stamp) {
        return;
    }
    let holder = node.scroll_x_holder;
    let mut raw = node.unrounded_layout;
    if !holder
        && let Some(edge) = mirror
        && !node.style.position.is_out_of_flow()
    {
        raw.location.x = edge - raw.location.x - raw.size.width;
    }
    let rtl = match node.style.reading_direction {
        crate::ReadingDirection::Inherit => mirror.is_some(),
        crate::ReadingDirection::Ltr => false,
        crate::ReadingDirection::Rtl => true,
    };
    let inner_width = (raw.size.width - raw.padding.left - raw.padding.right).max(0.0);
    // 溢出内容按流内最右缘与容器内容区右缘取大值镜像，防止横向滚动或溢出子项落到负坐标。
    let child_mirror = rtl.then(|| {
        let base = if holder { mirror.unwrap_or(0.0) } else { (raw.size.width - raw.padding.right).max(0.0) };
        raw.padding.left + flow_right(view, id).max(base)
    });
    let holder_mirror = rtl.then_some(inner_width);
    let origin = [parent[0] + raw.location.x, parent[1] + raw.location.y];
    view.finish_geometry(id, &align(raw, parent, origin), stamp.axes, raw.location.x);
    view.node_mut(id).rounded_at = Some(stamp);
    // 没有动画的跨格空叶子共用一个累计原点，无须为每个叶子重新查询父级轴。
    let node = view.node(id);
    if !rtl && view.tree.redraw
        && node.motion == 0
        && node.child_motion == Some(0)
        && matches!(&node.linear_children, super::linear::Children::Grid(cache) if cache.placed && cache.empty_tiles)
    {
        round_tiles(view, id, origin);
        return;
    }
    for i in 0..view.node(id).children.len() {
        let child = view.node(id).children[i];
        let next = if view.node(child).scroll_x_holder { holder_mirror } else { child_mirror };
        // 所有子项由直接父节点定位，每个子树在文档顺序中只访问一次。
        visit(view, child, origin, next);
    }
}

// 此路径由网格编译时验证零内外边距、空内容、无子树。保留两条边各自取整的顺序。
fn round_tiles(view: &mut TreeView<'_, '_>, id: NodeId, parent: [f32; 2]) {
    let stamp = Some(Stamp { parent, axes: 0, mirror: None });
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
