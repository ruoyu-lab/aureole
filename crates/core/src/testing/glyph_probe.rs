//! 字体校准用。只在显式采集的一帧内记录，按实际字体和物理像素坐标复画。

use std::cell::{Cell, RefCell};

thread_local! {
    static ORIGINAL: Cell<bool> = const { Cell::new(false) };
    static TRACE: RefCell<Option<Vec<Glyph>>> = const { RefCell::new(None) };
}

#[derive(Debug, PartialEq)]
pub struct Glyph {
    pub font: String,
    pub id: u32,
    pub size: f32,
    pub x: f32,
    pub y: f32,
}

#[cfg(target_os = "macos")]
pub(crate) fn original() -> bool {
    ORIGINAL.get()
}

/// 仅用于校准页首帧，每次使用新宿主，避免复用另一模式的图集缓存。
pub fn capture(original: bool, draw: impl FnOnce()) -> Vec<Glyph> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ORIGINAL.set(false);
            TRACE.take();
        }
    }
    TRACE.with_borrow_mut(|t| {
        assert!(t.is_none(), "不能嵌套采集");
        *t = Some(Vec::new());
    });
    let _reset = Reset;
    ORIGINAL.set(original);
    draw();
    TRACE.take().unwrap()
}

pub(crate) fn record(font: &crate::typeset::FontData, id: u32, size: f32, [x, y]: [f32; 2], phase: f32) {
    TRACE.with_borrow_mut(|trace| {
        let Some(trace) = trace else { return };
        let name = font.name(read_fonts::types::NameId::POSTSCRIPT_NAME)
            .expect("校准字体需要 PostScript 名称");
        trace.push(Glyph {
            font: name,
            id,
            size,
            x: x + phase,
            y,
        });
    });
}
