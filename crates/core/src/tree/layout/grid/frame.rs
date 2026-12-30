//! 网格外框：尺寸、内边距与间距；宽度未定时由轨道的自然宽度推出。
use super::*;
use crate::calc::{CalcEnv, resolve_handle};
use crate::layout_types::{JustifyContent, LengthPercentageAuto};

/// 已确定宽度的外框，后续各阶段共用。`w`、`h` 是扣除内边距后的内容尺寸。
pub(super) struct Frame {
    pub env: CalcEnv,
    pub pad: Rect<f32>,
    pub inset: Size<f32>,
    pub width: f32,
    pub height: Option<f32>,
    pub height_limits: (f32, f32),
    pub w: f32,
    pub h: Option<f32>,
    pub dx: f32,
    pub dy: f32,
    pub horizontal: AlignItems,
    pub vertical: AlignItems,
    pub distribution: JustifyContent,
    pub justification: JustifyContent,
}

impl Frame {
    #[inline(always)]
    pub fn resolve(view: &mut TreeView<'_, '_>, id: NodeId, input: LayoutInput) -> Option<Self> {
        let node = view.node(id);
        let s = &node.style;
        let env = CalcEnv { basis: 0., viewport: view.viewport, font_size: node.font_size, root_font_size: view.root_font_size };
        let resolve = |handle, basis| resolve_handle(handle, CalcEnv { basis, ..env });
        let pad = s.padding.map(|p| p.resolve_or_zero(input.parent_size.width, resolve));
        let inset = pad.sum_axes();
        // 父级已分配的外框不再重复施加限制。其余轴按各自参照解析，先夹取宽度再分配 fr。
        let axis = |known: Option<f32>, basis: Option<f32>, dim: Dim, lo: LengthPercentageAuto, hi: LengthPercentageAuto, pad: f32| {
            if known.is_some() || input.sizing_mode == SizingMode::ContentSize {
                return (known, (pad, f32::INFINITY));
            }
            let value = match dim {
                Dim::Length(n) => Some(n),
                Dim::Percent(p) => basis.map(|b| b * p),
                Dim::Calc(h) => Some(resolve(h, basis.unwrap_or_default())),
                _ => None,
            };
            let min = lo.maybe_resolve(basis, resolve).unwrap_or(0.).max(pad);
            let max = hi.maybe_resolve(basis, resolve).unwrap_or(f32::INFINITY).max(min);
            (value, (min, max))
        };
        let (specified, (min_w, max_w)) = axis(input.known_dimensions.width, input.parent_size.width, s.size.width.expand(),
            s.min_size.width, s.max_size.width, inset.width);
        let (height, (min_h, max_h)) = axis(input.known_dimensions.height, input.parent_size.height, s.size.height.expand(),
            s.min_size.height, s.max_size.height, inset.height);
        let ratio = s.aspect_ratio.filter(|r| r.is_finite() && *r > 0.);
        let specified = specified.or_else(|| Some(height? * ratio?));
        let width = match specified {
            Some(width) => width,
            None if input.run_mode == RunMode::ComputeSize => natural_width(view, id, input, height, env)? + inset.width,
            None => input.available_space.width.definite()?,
        }.clamp(min_w, max_w);
        let s = &view.node(id).style;
        let height = height.or_else(|| Some(width / ratio?)).map(|h| h.clamp(min_h, max_h));
        let w = width - inset.width;
        let h = height.map(|v| v - inset.height);
        if w < 0. || h.is_some_and(|v| v < 0.) {
            return None;
        }
        Some(Self {
            env,
            pad,
            inset,
            width,
            height,
            height_limits: (min_h, max_h),
            w,
            h,
            dx: s.gap.width.resolve_or_zero(Some(w), resolve).max(0.),
            dy: s.gap.height.resolve_or_zero(Some(h.unwrap_or(0.)), resolve).max(0.),
            horizontal: s.justify_items,
            vertical: s.align_items,
            distribution: s.align_content,
            justification: s.justify_content,
        })
    }

    /// 无约束的自然高度和夹取后的正式排版不能共享已分配的行或取走占位表。
    #[inline(always)]
    pub fn reuses_height(&self) -> bool {
        let (min, max) = self.height_limits;
        self.height.is_some() || (min == self.inset.height && max.is_infinite())
    }

    #[inline(always)]
    pub fn stretches(&self) -> bool {
        matches!(self.horizontal, AlignItems::NORMAL | AlignItems::STRETCH)
            && matches!(self.vertical, AlignItems::NORMAL | AlignItems::STRETCH)
    }

    /// 行高已分配时的外框尺寸。
    #[inline(always)]
    pub fn size(&self, used: f32) -> Size<f32> {
        Size { width: self.width, height: self.height.unwrap_or(used + self.inset.height) }
    }
}

/// 由列的内容贡献推出的内容宽度。
fn natural_width(view: &mut TreeView<'_, '_>, id: NodeId, input: LayoutInput, height: Option<f32>, env: CalcEnv) -> Option<f32> {
    let resolve = |handle, basis| resolve_handle(handle, CalcEnv { basis, ..env });
    let s = &view.node(id).style;
    let dx = s.gap.width.resolve_or_zero(None, resolve).max(0.);
    let (mut template, _) =
        tracks::template(&s.grid_template_columns, None, dx, env)?;
    // 嵌套网格测量时同样需要补齐显式线号带出的隐式列。
    let (cells, _, count) = placement::assign(
        view,
        id,
        template.len().max(s.grid_areas.size[0]),
        tracks::template(
            &s.grid_template_rows,
            input.known_dimensions.height,
            s.gap.height.resolve_or_zero(height, resolve).max(0.),
            env,
        )?.0.len().max(s.grid_areas.size[1]),
        &mut InlineVec::new(),
    )?;
    tracks::extend(&mut template, &s.grid_auto_columns, count, None, env)?;
    let preferred = !matches!(input.available_space.width, AvailableSpace::MinContent);
    measure_columns(view, &cells, &mut template, dx, preferred)?;
    if preferred { for t in &mut template { t.size = t.size.max(t.limit); } }
    tracks::intrinsic_fractions(&mut template);
    Some(tracks::total(&template, dx))
}
