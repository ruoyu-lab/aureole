//! 按钮的变体：叠在基础控件的按钮上面。没写变体的按钮是次要按钮（外观决定它的样子）。

use aureole::prelude::*;

use crate::parts;

/// 按钮的变体：`button("保存").primary()`。用在 `aureole::button(..)` 建的按钮上；
/// 后面还能接着用样式对象、链式方法改，它们优先
pub trait ButtonVariant: Sized {
    /// 主要：一个界面里最该点的那个（强调色实底）
    fn primary(self) -> Self;
    /// 危险：删除、退出这类不能撤回的操作的入口（危险色的字）
    fn danger(self) -> Self;
    /// 危险的主要：确认删除、确认退出（危险色实底），一般在对话框里
    fn danger_primary(self) -> Self;
}

impl ButtonVariant for Element {
    fn primary(self) -> Self {
        let el = self.style(&parts::button::PRIMARY.style());
        if crate::mobile::is_touch() { el.min_height(crate::mobile::TOUCH_TARGET) } else { el }
    }

    fn danger(self) -> Self {
        let el = self.style(&parts::button::DANGER.style());
        if crate::mobile::is_touch() { el.min_height(crate::mobile::TOUCH_TARGET) } else { el }
    }

    fn danger_primary(self) -> Self {
        let el = self.style(&parts::button::DANGER_PRIMARY.style());
        if crate::mobile::is_touch() { el.min_height(crate::mobile::TOUCH_TARGET) } else { el }
    }
}
