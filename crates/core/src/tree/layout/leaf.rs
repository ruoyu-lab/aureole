//! 内容框测量。将两轴约束解耦，只有缺少尺寸或正式排版时才进入内容回调。
//! 所有输入是逻辑像素，样式描边在元素内绘制，不参与测量。
use crate::layout_types::{
    AvailableSpace, LayoutInput, LayoutOutput, Point, Rect, RunMode, ScrollableOverflow, Size,
    SizingMode, Style,
    style::{
        CalcHandle, ExpandedDimension as Dim, ExpandedLengthPercentage as Pad,
        ExpandedLengthPercentageAuto as Bound,
    },
};
type Resolve<'a> = dyn Fn(CalcHandle, f32) -> f32 + 'a;

#[derive(Clone, Copy, Default)]
struct Axis {
    preferred: Option<f32>,
    minimum: Option<f32>,
    maximum: Option<f32>,
    inset: f32,
}

pub(super) fn value(d: Dim, base: Option<f32>, resolve: &Resolve<'_>) -> Option<f32> {
    match d {
        Dim::Length(n) => Some(n),
        Dim::Percent(p) => base.map(|n| n * p),
        Dim::Calc(h) => base.map(|n| resolve(h, n)),
        _ => None,
    }
}

fn bound(d: Bound, base: Option<f32>, resolve: &Resolve<'_>) -> Option<f32> {
    match d {
        Bound::Length(n) => Some(n),
        Bound::Percent(p) => base.map(|n| n * p),
        Bound::Calc(h) => base.map(|n| resolve(h, n)),
        Bound::Auto => None,
    }
}

impl Axis {
    fn clamp(self, n: f32) -> f32 {
        let n = self.maximum.map_or(n, |limit| n.min(limit));
        self.minimum.map_or(n, |min| n.max(min))
    }

    fn offer(self, space: AvailableSpace) -> AvailableSpace {
        match (self.preferred, space) {
            (Some(n), _) | (_, AvailableSpace::Definite(n)) => {
                AvailableSpace::Definite(self.clamp(n) - self.inset)
            }
            (_, space) => space,
        }
    }

    fn finish(self, measured: f32) -> f32 {
        self.clamp(self.preferred.unwrap_or(measured + self.inset))
            .max(self.inset)
    }
}

fn complete(x: &mut Option<f32>, y: &mut Option<f32>, ratio: f32) {
    match (*x, *y) {
        (Some(w), None) => *y = Some(w / ratio),
        (None, Some(h)) => *x = Some(h * ratio),
        _ => {}
    }
}

pub(super) fn measure(
    input: LayoutInput,
    s: &Style,
    resolve: impl Fn(CalcHandle, f32) -> f32,
    content: impl FnOnce(Size<Option<f32>>, Size<AvailableSpace>) -> Size<f32>,
) -> LayoutOutput {
    let known = input.known_dimensions;
    let sizing = input.run_mode == RunMode::ComputeSize;
    // 放置约束已定的普通叶子无需逐边解析，也不必重复应用样式宽高。
    // 正式排版仍需回调，文字断行、溢出信息和基线要跟随本次约束。
    if input.sizing_mode == SizingMode::ContentSize
        && let (Some(width), Some(height)) = (known.width, known.height)
        && s.padding == super::linear::DEFAULT.padding
    {
        let size = Size {
            width: width.max(0.),
            height: height.max(0.),
        };
        if sizing {
            return LayoutOutput::from_outer_size(size);
        }
        let measured = content(
            Size::NONE,
            Size {
                width: AvailableSpace::Definite(width),
                height: AvailableSpace::Definite(height),
            },
        );
        return LayoutOutput::from_sizes(
            size,
            ScrollableOverflow::new(
                Rect {
                    left: 0.,
                    top: 0.,
                    right: measured.width.max(0.),
                    bottom: measured.height.max(0.),
                },
                Point { x: false, y: false },
            ),
        );
    }
    let basis = input.parent_size;
    let inset = |v: crate::layout_types::LengthPercentage| match v.expand() {
        Pad::Length(n) => n,
        Pad::Percent(p) => basis.width.unwrap_or(0.) * p,
        Pad::Calc(h) => basis.width.map_or(0., |n| resolve(h, n)),
    };
    let padding = s.padding.map(inset);
    let mut x = Axis {
        inset: padding.left + padding.right,
        ..Default::default()
    };
    let mut y = Axis {
        inset: padding.top + padding.bottom,
        ..Default::default()
    };
    let mut ratio = None;
    if input.sizing_mode == SizingMode::InherentSize {
        x.preferred = value(s.size.width.expand(), basis.width, &resolve);
        y.preferred = value(s.size.height.expand(), basis.height, &resolve);
        x.minimum = bound(s.min_size.width.expand(), basis.width, &resolve);
        y.minimum = bound(s.min_size.height.expand(), basis.height, &resolve);
        x.maximum = bound(s.max_size.width.expand(), basis.width, &resolve);
        y.maximum = bound(s.max_size.height.expand(), basis.height, &resolve);
        ratio = s.aspect_ratio;
        if let Some(r) = ratio {
            complete(&mut x.preferred, &mut y.preferred, r);
            complete(&mut x.minimum, &mut y.minimum, r);
        }
    }
    x.preferred = known.width.or(x.preferred);
    y.preferred = known.height.or(y.preferred);
    if sizing && x.preferred.is_some() && y.preferred.is_some() {
        return LayoutOutput::from_outer_size(Size {
            width: x.finish(0.),
            height: y.finish(0.),
        });
    }
    let measured = content(
        if sizing { known } else { Size::NONE },
        Size {
            width: x.offer(input.available_space.width),
            height: y.offer(input.available_space.height),
        },
    );
    let width = x.finish(measured.width);
    let mut height = y.finish(measured.height);
    if let Some(r) = ratio {
        height = height.max(x.clamp(x.preferred.unwrap_or(measured.width + x.inset)) / r);
    }
    let scroll = s.overflow.x.is_scroll_container() || s.overflow.y.is_scroll_container();
    let right = padding.left + measured.width + if scroll { padding.right } else { 0. };
    let bottom = padding.top + measured.height + if scroll { padding.bottom } else { 0. };
    let mut output = LayoutOutput::from_outer_size(Size { width, height });
    output.scrollable_overflow_rect = ScrollableOverflow::new(
        Rect {
            left: 0.,
            top: 0.,
            right: right.max(0.),
            bottom: bottom.max(0.),
        },
        Point { x: false, y: false },
    );
    output
}
