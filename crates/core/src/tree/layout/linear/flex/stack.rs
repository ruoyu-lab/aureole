//! 定高、横向拉伸的列表。记录各行合计尺寸，不为每个列表项另存一份布局。
//! 行高或约束变化重新检查整个列表，后代内容变化只重算对应行。
use super::super::Children;
use super::*;
use crate::layout_types::JustifyContent;

const CLEAN: u32 = u32::MAX;
const ALL: u32 = u32::MAX - 1;

#[derive(Clone, Copy)]
pub(in crate::tree::layout) struct Summary {
    sum: f32,
    min_width: f32,
    baseline: f32,
    dirty: u32,
}

impl Summary {
    pub(in crate::tree::layout) fn mark(&mut self, order: usize) {
        let index = order as u32;
        self.dirty = if self.dirty == CLEAN || self.dirty == index {
            index
        } else {
            ALL
        };
    }
    pub(in crate::tree::layout) fn all(&mut self) {
        self.dirty = ALL;
    }
}

fn row(s: &Style) -> Option<(f32, Rect<f32>)> {
    let h = s.size.height.into_option()?;
    if !h.is_finite()
        || h < 0.
        || !s.size.width.is_auto()
        || s.display != Display::Flex
        || s.position != Position::Relative
        || !super::super::simple_box(s)
        || s.flex_grow != 0.
        || !s.flex_basis.is_auto()
        || s.align_self.is_some()
        || s.margin != DEFAULT.margin
        || s.inset != DEFAULT.inset
        || !s.flex_shrink.is_finite()
        || s.flex_shrink < 0.
    {
        return None;
    }
    let inner = padding(s)?;
    (inner.vertical_axis_sum() <= h).then_some((h, inner))
}

pub(in crate::tree::layout) fn unchanged(node: &crate::tree::layout::LayoutNode) -> bool {
    let old = &node.unrounded_layout;
    row(&node.style) == Some((old.size.height, old.padding))
}

pub(super) fn solve(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    known: Size<Option<f32>>,
    pad: Rect<f32>,
    gap: f32,
    measuring: bool,
) -> Option<LayoutOutput> {
    let parent = view.node(id);
    let s = &parent.style;
    if !matches!(
        s.justify_content,
        JustifyContent::START | JustifyContent::NORMAL
    ) || !matches!(s.align_items, AlignItems::NORMAL | AlignItems::STRETCH)
    {
        return None;
    }
    let width = known.width?;
    let cross = width - pad.horizontal_axis_sum();
    let count = parent.children.len();
    let cached = matches!(parent.linear_children, Children::Stack(_));
    let mut summary = if let Children::Stack(old) = parent.linear_children {
        old
    } else {
        let mut sum = 0.;
        let mut min_width = 0.0_f32;
        for &child in &parent.children {
            let (h, inner) = row(&view.node(child).style)?;
            min_width = min_width.max(inner.horizontal_axis_sum());
            sum += h;
        }
        Summary {
            sum,
            min_width,
            baseline: 0.,
            dirty: ALL,
        }
    };
    let used = summary.sum + gap * count.saturating_sub(1) as f32;
    let inset = pad.vertical_axis_sum();
    let height = known.height.unwrap_or(used + inset);
    if cross < summary.min_width || !height.is_finite() || height - inset < used {
        return None;
    }
    let size = Size { width, height };
    let mut output = LayoutOutput::from_outer_size(size);
    if measuring {
        return Some(output);
    }
    let local = summary.dirty < ALL && parent.unrounded_layout.size == size;
    if local {
        output.baselines = Baselines::from_first(Some(summary.baseline));
        view.tree.flex_local_layouts += 1;
        view.tree.flex_reused_items += count - 1;
    }
    let mut cursor = pad.top;
    let mut overflow = Rect::ZERO;
    let inner = Size {
        width: Some(cross),
        height: Some(height - inset),
    };
    for n in 0..count {
        let child = view.node(id).children[n];
        let (h, padding) = if cached {
            let old = &view.node(child).unrounded_layout;
            (old.size.height, old.padding)
        } else {
            row(&view.node(child).style).expect("行高和内边距已检查")
        };
        let before = if n == 0 { 0. } else { gap };
        let location = Point {
            x: pad.left,
            y: cursor + before,
        };
        #[cfg(feature = "inspect")]
        view.tree.trace.record(id, child, h, h);
        if local && n != summary.dirty as usize {
            reuse::relocate(view, child, location, &mut overflow);
        } else {
            place(
                view,
                &mut output,
                &mut overflow,
                child,
                n as u32,
                location,
                padding,
                Rect::ZERO,
                Size {
                    width: cross,
                    height: h,
                },
                inner,
                Size {
                    width: true,
                    height: true,
                },
                n == 0,
            );
        }
        cursor += before + h;
    }
    summary.dirty = CLEAN;
    summary.baseline = output.baselines.first.expect("首项已放置");
    view.node_mut(id).linear_children = Children::Stack(summary);
    Some(finish(view, id, output, overflow, InlineVec::new()))
}
