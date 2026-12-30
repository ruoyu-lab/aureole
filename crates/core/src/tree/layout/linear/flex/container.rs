//! 弹性容器自身的约束：主轴方向、外框与上下限、内边距和间距。
use super::*;
use crate::layout_types::JustifyContent;

/// 容器已解析的约束。`main`、`cross` 是扣除内边距后的内容尺寸。
pub(super) struct Container {
    pub axis: Axis,
    pub wrap: bool,
    pub baseline: bool,
    pub positioned: bool,
    pub measuring: bool,
    pub count: usize,
    pub pad: Rect<f32>,
    pub known: Size<Option<f32>>,
    pub min: Size<f32>,
    pub max: Size<f32>,
    pub inset: f32,
    pub side: f32,
    pub main: Option<f32>,
    pub cross: Option<f32>,
    pub gap: f32,
    pub cross_gap: f32,
    pub cross_available: AvailableSpace,
    pub align: AlignItems,
    pub justify: JustifyContent,
    pub align_content: JustifyContent,
}

impl Container {
    #[inline(always)]
    pub fn resolve(view: &TreeView<'_, '_>, id: NodeId, input: LayoutInput) -> Option<Self> {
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
        let baseline = s.align_items == AlignItems::BASELINE;
        if baseline && (!axis.row || wrap || cross.is_none() || main.is_none()) {
            return None;
        }
        let align = if baseline {
            AlignItems::START
        } else {
            s.align_items
        };
        let cross_available = match (cross, axis.split(input.available_space).1) {
            (Some(n), _) => AvailableSpace::Definite(n),
            (None, AvailableSpace::Definite(n)) => AvailableSpace::Definite((n - side).max(0.)),
            (_, v) => v,
        };
        Some(Self {
            axis,
            wrap,
            baseline,
            positioned: matches!(s.position, Position::Relative | Position::Absolute),
            measuring: input.run_mode == RunMode::ComputeSize,
            count,
            pad,
            known,
            min,
            max,
            inset,
            side,
            main,
            cross,
            gap,
            cross_gap: if wrap { axis.split(gaps).1 } else { 0. },
            cross_available,
            align,
            justify: s.justify_content,
            align_content: s.align_content,
        })
    }

    /// 只问尺寸、而所问的轴已知时的答案，不必看子项。
    #[inline(always)]
    pub fn known_size(&self, input: LayoutInput) -> Option<Size<f32>> {
        let width = self.known.width.filter(|_| self.measuring)?;
        match self.known.height {
            Some(height) => Some(Size { width, height }),
            None => (input.axis == RequestedAxis::Horizontal).then_some(Size { width, height: 0. }),
        }
    }
}
