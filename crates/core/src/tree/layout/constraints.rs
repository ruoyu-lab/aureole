//! 已知包含块的网格项和绝对定位项共用的边界求解。宽高均为外框尺寸。
use super::TreeView;
use crate::layout_types::{
    Dimension, ExpandedDimension as Dim, ExpandedLengthPercentageAuto as Edge,
    LengthPercentageAuto, Size, Style,
};

pub(super) fn offset(
    view: &TreeView<'_, '_>,
    v: LengthPercentageAuto,
    parent: f32,
) -> Option<Option<f32>> {
    let n = match v.expand() {
        Edge::Length(n) => n,
        Edge::Percent(p) => p * parent,
        Edge::Calc(h) => view.resolve_calc(h, parent),
        Edge::Auto => return Some(None),
    };
    n.is_finite().then_some(Some(n))
}

pub(super) fn length(view: &TreeView<'_, '_>, d: Dimension, parent: f32) -> Option<Option<f32>> {
    let n = match d.expand() {
        Dim::Length(n) => n,
        Dim::Percent(p) => p * parent,
        Dim::Calc(h) => view.resolve_calc(h, parent),
        Dim::Auto => return Some(None),
        _ => return None,
    };
    (n >= 0. && n.is_finite()).then_some(Some(n))
}

pub(super) fn preferred(
    view: &TreeView<'_, '_>,
    s: &Style,
    area: Size<f32>,
) -> Option<Size<Option<f32>>> {
    let mut width = length(view, s.size.width, area.width)?;
    let mut height = length(view, s.size.height, area.height)?;
    if let Some(r) = s.aspect_ratio {
        if !r.is_finite()
            || r <= 0.
            || s.min_size != super::linear::DEFAULT.min_size
            || s.max_size != super::linear::DEFAULT.max_size
        {
            return None;
        }
        match (width, height) {
            (Some(w), None) => height = Some(w / r),
            (None, Some(h)) => width = Some(h * r),
            (None, None) => return None,
            _ => {}
        }
    }
    Some(Size { width, height })
}

pub(super) fn clamp(
    view: &TreeView<'_, '_>,
    s: &Style,
    area: Size<f32>,
    size: Size<f32>,
    padding: Size<f32>,
) -> Option<Size<f32>> {
    let axis = |n: f32, basis, lo, hi, inset: f32| {
        let min = offset(view, lo, basis)?.unwrap_or(0.).max(inset);
        let max = offset(view, hi, basis)?.unwrap_or(f32::INFINITY);
        (min <= max && n.is_finite()).then(|| n.clamp(min, max))
    };
    Some(Size {
        width: axis(
            size.width,
            area.width,
            s.min_size.width,
            s.max_size.width,
            padding.width,
        )?,
        height: axis(
            size.height,
            area.height,
            s.min_size.height,
            s.max_size.height,
            padding.height,
        )?,
    })
}
