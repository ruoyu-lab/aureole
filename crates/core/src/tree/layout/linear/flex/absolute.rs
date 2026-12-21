//! 对两轴都有锚点的直接子项求解。没有锚点的静态位置及
//! 跨层包含块继续使用通用算法。百分比和混合单位按包含块解析。
use super::{DEFAULT, TreeView, padding, supported};
use crate::layout_types::{
    AlignItems, AvailableSpace, Dimension, LayoutInput, LengthPercentageAuto, NodeId, Point, Rect,
    RunMode, Size,
};
use crate::tree::layout::constraints::{clamp, offset, preferred};

pub(in crate::tree::layout) struct Anchor {
    pub id: NodeId,
    pub order: u32,
    pub location: Point<f32>,
    pub size: Size<f32>,
    pub padding: Rect<f32>,
    pub margin: Rect<f32>,
    pub area: Size<f32>,
}

struct Axis {
    start: Option<f32>,
    end: Option<f32>,
    space: f32,
}

impl Axis {
    fn size(&self, specified: Option<f32>, align: Option<AlignItems>) -> Option<f32> {
        if specified.is_none()
            && !matches!(align, None | Some(AlignItems::NORMAL | AlignItems::STRETCH))
        {
            return None;
        }
        // 先求远端边界再减去起点，避免在半像素处因减法顺序改变取整结果。
        specified.or_else(|| Some(((self.space - self.end?) - self.start?).max(0.)))
    }

    // 两侧都有偏移时才把余量分给自动外边距。单侧锚点的自动边距为零。
    fn margins(&mut self, length: f32, before: bool, after: bool) -> (f32, f32) {
        if !(before || after) {
            return (0., 0.);
        }
        let (Some(start), Some(end)) = (self.start, self.end) else {
            return (0., 0.);
        };
        let free = self.space - end - start - length;
        self.space -= free;
        if before && after {
            let first = free.max(0.) * 0.5;
            (first, free - first)
        } else if before {
            (free, 0.)
        } else {
            (0., free)
        }
    }

    fn position(&self, length: f32, align: Option<AlignItems>) -> Option<f32> {
        match (self.start, self.end) {
            (None, None) => None,
            (None, Some(end)) => Some(self.space - end - length),
            (Some(start), None) => Some(start),
            (Some(start), Some(end)) => {
                let free = self.space - end - start - length;
                match align {
                    None | Some(AlignItems::NORMAL | AlignItems::START | AlignItems::STRETCH) => {
                        Some(start)
                    }
                    Some(AlignItems::CENTER) if free >= 0. => Some(start + free * 0.5),
                    Some(AlignItems::END) if free >= 0. => Some(self.space - end - length),
                    _ => None,
                }
            }
        }
    }
}

// 只有一侧偏移的自动尺寸叶子按剩余空间测量，另一轴可以已经确定。
pub(in crate::tree::layout) fn resolve(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    order: u32,
    area: Size<f32>,
) -> Option<Anchor> {
    let n = view.node(id);
    let s = &n.style;
    let mut measured = Size::NONE;
    let needs = |d: Dimension, a: LengthPercentageAuto, b: LengthPercentageAuto| {
        d.is_auto() && (a.is_auto() != b.is_auto())
    };
    if s.aspect_ratio.is_none()
        && (needs(s.size.width, s.inset.left, s.inset.right)
            || needs(s.size.height, s.inset.top, s.inset.bottom))
    {
        if !n.children.is_empty() || s.margin != DEFAULT.margin || !supported(s) {
            return None;
        }
        let offer = |a, b, space| {
            Some(AvailableSpace::Definite(
                (space
                    - offset(view, b, space)?.unwrap_or(0.)
                    - offset(view, a, space)?.unwrap_or(0.))
                .max(0.),
            ))
        };
        let available = Size {
            width: offer(s.inset.left, s.inset.right, area.width)?,
            height: offer(s.inset.top, s.inset.bottom, area.height)?,
        };
        // 两侧锚点已定宽时，文字高度必须按实际内宽测量。
        let mut known = preferred(view, s, area)?;
        if known.width.is_none() && !s.inset.left.is_auto() && !s.inset.right.is_auto() {
            let width = match available.width {
                AvailableSpace::Definite(v) => v,
                _ => return None,
            };
            known.width = Some(
                clamp(
                    view,
                    s,
                    area,
                    Size { width, height: 0. },
                    padding(s)?.sum_axes(),
                )?
                .width,
            );
        }
        let size = view
            .compute_child(
                id,
                LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    known_dimensions: known,
                    available_space: available,
                    parent_size: area.map(Some),
                    ..LayoutInput::HIDDEN
                },
            )
            .size;
        measured = size.map(Some);
    }
    let s = &view.node(id).style;
    if !supported(s) {
        return None;
    }
    // 先从定位区域扣除外边距，再把外框移到边距内。百分比仍按原包含块计算。
    let mut margin = if s.margin == DEFAULT.margin {
        Rect::ZERO
    } else {
        let edge = |v| offset(view, v, area.width).map(|m| m.unwrap_or(0.));
        Rect {
            left: edge(s.margin.left)?,
            right: edge(s.margin.right)?,
            top: edge(s.margin.top)?,
            bottom: edge(s.margin.bottom)?,
        }
    };
    let padding = padding(s)?;
    let pref = preferred(view, s, area)?;
    let mut x = Axis {
        start: offset(view, s.inset.left, area.width)?,
        end: offset(view, s.inset.right, area.width)?,
        space: area.width - margin.horizontal_axis_sum(),
    };
    let mut y = Axis {
        start: offset(view, s.inset.top, area.height)?,
        end: offset(view, s.inset.bottom, area.height)?,
        space: area.height - margin.vertical_axis_sum(),
    };
    let raw = Size {
        width: x.size(pref.width, s.justify_self).or(measured.width)?,
        height: y.size(pref.height, s.align_self).or(measured.height)?,
    };
    let size = clamp(view, s, area, raw, padding.sum_axes())?;
    if s.margin != DEFAULT.margin {
        let auto = s.margin.map(|m| m.is_auto());
        let (l, r) = x.margins(size.width, auto.left, auto.right);
        let (t, b) = y.margins(size.height, auto.top, auto.bottom);
        margin.left += l;
        margin.right += r;
        margin.top += t;
        margin.bottom += b;
    }
    let location = Point {
        x: margin.left + x.position(size.width, s.justify_self)?,
        y: margin.top + y.position(size.height, s.align_self)?,
    };
    Some(Anchor {
        id,
        order,
        location,
        size,
        padding,
        margin,
        area,
    })
}
