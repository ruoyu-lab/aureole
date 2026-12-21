//! 普通路径和 SVG 均由自研描边器展开。
use super::{Command, LineCap, LineJoin, Stroke, Transform};
use raster::Placement;
type Output = (Vec<u8>, Placement);

// 旧路径在转向超过 90° 后斜切。维持同样的图标外接框，并容纳 f32 对直角的舍入误差。
const MITER: f32 = std::f32::consts::SQRT_2.next_up();

fn style(s: &Stroke) -> raster::Stroke<'_> {
    raster::Stroke {
        width: s.width,
        cap: match s.cap {
            LineCap::Butt => raster::Cap::Butt,
            LineCap::Round => raster::Cap::Round,
            LineCap::Square => raster::Cap::Square,
        },
        join: match s.join {
            LineJoin::Miter => raster::Join::Miter,
            LineJoin::Round => raster::Join::Round,
            LineJoin::Bevel => raster::Join::Bevel,
        },
        miter_limit: MITER,
        dashes: if s.is_dashed() { &s.dash } else { &[] },
        offset: s.dash_offset,
    }
}

pub(super) fn render(
    commands: &[Command],
    stroke: Stroke,
    t: Transform,
    size: Option<u32>,
) -> Output {
    project(commands, style(&stroke), t, size)
}

pub(crate) fn project(
    commands: &[Command],
    style: raster::Stroke<'_>,
    t: Transform,
    size: Option<u32>,
) -> Output {
    thread_local! {static STROKER:std::cell::RefCell<raster::Stroker>=Default::default();}
    STROKER.with_borrow_mut(|engine| {
        let mut mask = raster::Mask::default();
        let result =
            engine.stroke_transformed_into(commands, style, t, super::target(size), &mut mask);
        if engine.workspace_bytes() > 12 << 20 {
            *engine = Default::default();
        }
        super::output(result, mask)
    })
}
