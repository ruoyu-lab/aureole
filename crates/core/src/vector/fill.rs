//! 普通路径、变形、画布和 SVG 共用填充入口。坐标先变换到物理像素。
use raster::{Command, Fill, Placement, Transform};

pub(crate) fn render(
    commands: &[Command],
    even_odd: bool,
    transform: Transform,
    size: Option<u32>,
) -> (Vec<u8>, Placement) {
    let rule = if even_odd {
        Fill::EvenOdd
    } else {
        Fill::NonZero
    };
    thread_local! {static ENGINE: std::cell::RefCell<raster::Rasterizer>=Default::default();}
    ENGINE.with_borrow_mut(|engine| {
        let mut mask = raster::Mask::default();
        let result = engine.fill_into(
            commands.iter().map(|c| c.transform(transform)),
            rule,
            super::target(size),
            &mut mask,
        );
        if engine.workspace_bytes() > 12 << 20 {
            *engine = Default::default();
        }
        super::output(result, mask)
    })
}
