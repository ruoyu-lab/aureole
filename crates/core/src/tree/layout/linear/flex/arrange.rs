//! 尺寸全部确定之后的放置：逐行推进、分配交叉轴外边距，并记下单行的复用信息。
use super::container::Container;
use super::lines::Line;
use super::*;

/// 容器各行在交叉轴上的排布。
pub(super) struct Placement<'a> {
    pub items: &'a [Item],
    pub lines: &'a [Line],
    pub first_line: f32,
    pub between_lines: f32,
    pub inner: Size<Option<f32>>,
}

impl Placement<'_> {
    /// 放置全部子项，返回首个子项的基线。
    #[inline(always)]
    pub fn place(
        &self,
        view: &mut TreeView<'_, '_>,
        #[cfg_attr(not(feature = "inspect"), allow(unused_variables))] id: NodeId,
        container: &Container,
        output: &mut LayoutOutput,
        overflow: &mut Rect<f32>,
    ) -> Option<f32> {
        let Container { axis, pad, main, cross_available, .. } = *container;
        let Self { items, lines, first_line, between_lines, inner } = *self;
        let (main_start, mut origin) = if axis.row { (pad.left, pad.top) } else { (pad.top, pad.left) };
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
                let (margin, offset_cross) = i.cross_offset(axis, line.extent - extent - i.cross_margin);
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
                    output,
                    overflow,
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
        first_baseline
    }
}

impl Item {
    /// 把交叉轴余量分给自动外边距或对齐，返回外边距与交叉轴偏移。
    #[inline(always)]
    fn cross_offset(&self, axis: Axis, remaining: f32) -> (Rect<f32>, f32) {
        let mut margin = self.margin;
        if !self.auto_cross {
            return (margin, remaining * self.align + self.baseline);
        }
        // 交叉轴自动外边距在行高确定后分配，优先于单项对齐。
        let share = remaining / self.auto_edges(!axis.row) as f32;
        let a = self.auto_margin;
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
        (margin, 0.)
    }
}

/// 单行各子项的宽度是否都不依赖内容区宽度与彼此。
#[inline(always)]
pub(super) fn independent(view: &TreeView<'_, '_>, items: &[Item], elastic: Option<u16>) -> bool {
    items.iter().all(|i| {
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
    })
}
