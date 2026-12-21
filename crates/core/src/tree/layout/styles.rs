//! 每棵布局树共享常用样式。网格轨道等动态数据不进入复用表，避免大对象
//! 在节点卸载后仍被窗口保留。动画直接写入尺寸时按需分离被共享的副本。
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use crate::layout_types::{Display, Style};

#[derive(Debug)]
pub(super) struct Shared(Rc<Style>);

impl Shared {
    pub(super) fn share(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl Deref for Shared {
    type Target = Style;
    fn deref(&self) -> &Style {
        &self.0
    }
}

impl DerefMut for Shared {
    fn deref_mut(&mut self) -> &mut Style {
        Rc::make_mut(&mut self.0)
    }
}

#[derive(Default)]
pub(super) struct Pool {
    entries: [Option<Rc<Style>>; 32],
}

impl Pool {
    pub(super) fn intern(&mut self, s: Style) -> Shared {
        if s.display != Display::Flex
            || !s.grid_template_rows.is_empty()
            || !s.grid_template_columns.is_empty()
            || !s.grid_auto_rows.is_empty()
            || !s.grid_auto_columns.is_empty()
        {
            return Shared(Rc::new(s));
        }
        // 只用常见字段选槽，命中后仍比较完整样式。碰撞只会替换最近样式。
        let mut key = s.flex_direction as u32;
        for v in [
            s.size.width.value(),
            s.size.height.value(),
            s.flex_grow,
            s.padding.left.into_raw().value(),
            s.padding.top.into_raw().value(),
            s.gap.width.into_raw().value(),
            s.gap.height.into_raw().value(),
        ] {
            key = key.rotate_left(7) ^ v.to_bits();
        }
        let slot = &mut self.entries[(key.wrapping_mul(0x9e3779b9) >> 27) as usize];
        if let Some(prev) = slot
            && **prev == s
        {
            return Shared(prev.clone());
        }
        let style = Rc::new(s);
        *slot = Some(style.clone());
        Shared(style)
    }
}
