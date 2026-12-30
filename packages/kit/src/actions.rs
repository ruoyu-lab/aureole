//! 底部的动作条：确认、取消按平台的习惯摆——Windows 上确认在左、取消在右，macOS 和 Linux 上反过来。

use std::rc::Rc;

use aureole::Prop;
use aureole::prelude::*;

use crate::ButtonVariant;
use crate::parts;

/// 动作条，[`actions`] 建。放在 [`crate::Page::actions`] 里就在页面底部，不跟着内容滚
#[derive(Default)]
pub struct Actions {
    extra: Vec<Element>,
    confirm: Option<ConfirmButton>,
    cancel: Option<CancelButton>,
    bar_style: Style,
    line_style: Style,
    confirm_style: Style,
    cancel_style: Style,
    after: crate::ElementCalls,
}

/// 确认按钮：字、处理器，是不是危险的确认
pub(crate) struct ConfirmButton {
    pub label: Prop<String>,
    pub on_click: Rc<dyn Fn()>,
    pub danger: bool,
    /// 弹出来时焦点落在它上面，不管它前面还有什么
    pub focused: bool,
    pub style: Style,
}

/// 取消按钮：字、处理器
pub(crate) struct CancelButton {
    pub label: Prop<String>,
    pub on_click: Rc<dyn Fn()>,
    pub style: Style,
}

/// 空的动作条
pub fn actions() -> Actions {
    Actions::default()
}

impl Actions {
    /// 靠左放的东西（清除缓存、还原默认这类不属于"确认、取消"的）
    pub fn extra(mut self, view: impl View) -> Self {
        self.extra.push(view.into_element());
        self
    }

    /// 确认：主要按钮，按平台的习惯摆（文字支持静态或响应式信号/闭包）
    pub fn confirm<S: Into<String> + 'static>(mut self, label: impl IntoProp<S>, on_click: impl Fn() + 'static) -> Self {
        self.confirm = Some(ConfirmButton { label: crate::text_prop(label), on_click: Rc::new(on_click), danger: false, focused: false, style: Style::new() });
        self
    }

    /// 危险的确认（删除、退出）：危险色实底（文字支持静态或响应式信号/闭包）
    pub fn confirm_danger<S: Into<String> + 'static>(mut self, label: impl IntoProp<S>, on_click: impl Fn() + 'static) -> Self {
        self.confirm = Some(ConfirmButton { label: crate::text_prop(label), on_click: Rc::new(on_click), danger: true, focused: false, style: Style::new() });
        self
    }

    /// 取消：次要按钮，按平台的习惯摆（文字支持静态或响应式信号/闭包）
    pub fn cancel<S: Into<String> + 'static>(mut self, label: impl IntoProp<S>, on_click: impl Fn() + 'static) -> Self {
        self.cancel = Some(CancelButton { label: crate::text_prop(label), on_click: Rc::new(on_click), style: Style::new() });
        self
    }

    /// 覆写动作条容器样式
    pub fn bar_style(mut self, style: &Style) -> Self {
        self.bar_style = self.bar_style.extend(style);
        self
    }

    /// 覆写动作条顶部分隔线样式
    pub fn line_style(mut self, style: &Style) -> Self {
        self.line_style = self.line_style.extend(style);
        self
    }

    /// 覆写确认按钮样式
    pub fn confirm_style(mut self, style: &Style) -> Self {
        self.confirm_style = self.confirm_style.extend(style);
        self
    }

    /// 覆写取消按钮样式
    pub fn cancel_style(mut self, style: &Style) -> Self {
        self.cancel_style = self.cancel_style.extend(style);
        self
    }

    /// 建成元素（脱离外壳与弹窗独立使用时自动让开底部安全区与软键盘）
    pub fn build(self) -> Element {
        let el = self.build_with(&Style::new());
        if crate::mobile::shell_handles_bottom() {
            el
        } else {
            column()
                .shrink(0)
                .child(el)
                .child(rect().height(crate::mobile::bottom_clearance).shrink(0).transition(Property::Height, crate::mobile::keyboard_curve()))
        }
    }

    /// 动作条上再叠一层样子（抽屉里的）
    pub(crate) fn build_with(self, style: &Style) -> Element {
        let Actions { extra, mut confirm, mut cancel, bar_style, line_style, confirm_style, cancel_style, after } = self;
        if let Some(c) = &mut confirm {
            c.style = c.style.clone().extend(&confirm_style);
        }
        if let Some(c) = &mut cancel {
            c.style = c.style.clone().extend(&cancel_style);
        }
        let bar = extra.into_iter().fold(row().style(&parts::actions::ROOT.style()).style(style).style(&bar_style), Element::child).child(rect().grow(1));
        crate::apply_after(column().child(rect().style(&parts::actions::LINE.style()).style(&line_style)).child(buttons(bar, "actions", confirm, cancel)), after)
    }
}

impl View for Actions {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Actions);

/// 确认在前（Windows）还是取消在前（macOS、Linux）：按运行时 [`aureole::conventions`] 判断
pub(crate) fn confirm_first() -> bool {
    let c = aureole::conventions();
    c.primary_modifier != aureole::Modifiers::SUPER && c.accepts_y_for_redo
}

/// 确认、取消按平台的顺序接在 `el` 后面。两个按钮的名字是 `{scope}:confirm`、`{scope}:cancel`（测试、开发工具里认它们）
pub(crate) fn buttons(el: Element, scope: &str, confirm: Option<ConfirmButton>, cancel: Option<CancelButton>) -> Element {
    let confirm = confirm.map(|ConfirmButton { label, on_click, danger, focused, style }| {
        let b = button(text(label)).name(format!("{scope}:confirm")).on_click(move || on_click());
        let b = if danger { b.danger_primary() } else { b.primary() };
        let b = if focused {
            let focus = FocusHandle::new();
            b.focus_handle(focus).on_mount(move || focus.focus())
        } else {
            b
        };
        b.style(&style)
    });
    let cancel = cancel.map(|CancelButton { label, on_click, style }| {
        let b = button(text(label)).name(format!("{scope}:cancel")).on_click(move || on_click());
        let b = if crate::mobile::is_touch() { b.min_height(crate::mobile::TOUCH_TARGET) } else { b };
        b.style(&style)
    });
    let (first, second) = if confirm_first() { (confirm, cancel) } else { (cancel, confirm) };
    [first, second].into_iter().flatten().fold(el, Element::child)
}
