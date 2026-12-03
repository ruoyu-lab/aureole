//! 底部的动作条：确认、取消按平台的习惯摆——Windows 上确认在左、取消在右，macOS 和 Linux 上反过来。

use std::rc::Rc;

use aureole::prelude::*;

use crate::ButtonVariant;
use crate::parts;

/// 动作条，[`actions`] 建。放在 [`crate::Page::actions`] 里就在页面底部，不跟着内容滚
#[derive(Default)]
pub struct Actions {
    extra: Vec<Element>,
    confirm: Option<ConfirmButton>,
    cancel: Option<CancelButton>,
}

/// 确认按钮：字、处理器，是不是危险的确认
pub(crate) struct ConfirmButton {
    pub label: String,
    pub on_click: Rc<dyn Fn()>,
    pub danger: bool,
}

/// 取消按钮：字、处理器
pub(crate) struct CancelButton {
    pub label: String,
    pub on_click: Rc<dyn Fn()>,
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

    /// 确认：主要按钮，按平台的习惯摆
    pub fn confirm(mut self, label: impl Into<String>, on_click: impl Fn() + 'static) -> Self {
        self.confirm = Some(ConfirmButton { label: label.into(), on_click: Rc::new(on_click), danger: false });
        self
    }

    /// 危险的确认（删除、退出）：危险色实底
    pub fn confirm_danger(mut self, label: impl Into<String>, on_click: impl Fn() + 'static) -> Self {
        self.confirm = Some(ConfirmButton { label: label.into(), on_click: Rc::new(on_click), danger: true });
        self
    }

    /// 取消：次要按钮，按平台的习惯摆
    pub fn cancel(mut self, label: impl Into<String>, on_click: impl Fn() + 'static) -> Self {
        self.cancel = Some(CancelButton { label: label.into(), on_click: Rc::new(on_click) });
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        self.build_with(&Style::new())
    }

    /// 动作条上再叠一层样子（抽屉里的）
    pub(crate) fn build_with(self, style: &Style) -> Element {
        let Actions { extra, confirm, cancel } = self;
        let bar = extra.into_iter().fold(row().style(&parts::actions::ROOT.style()).style(style), Element::child).child(rect().grow(1));
        column().child(rect().style(&parts::actions::LINE.style())).child(buttons(bar, "actions", confirm, cancel))
    }
}

impl View for Actions {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 确认在前（Windows）还是取消在前（macOS、Linux）
pub(crate) fn confirm_first() -> bool {
    cfg!(target_os = "windows")
}

/// 确认、取消按平台的顺序接在 `el` 后面。两个按钮的名字是 `{scope}:confirm`、`{scope}:cancel`（测试、开发工具里认它们）
pub(crate) fn buttons(el: Element, scope: &str, confirm: Option<ConfirmButton>, cancel: Option<CancelButton>) -> Element {
    let confirm = confirm.map(|ConfirmButton { label, on_click, danger }| {
        let b = button(label).name(format!("{scope}:confirm")).on_click(move || on_click());
        if danger { b.danger_primary() } else { b.primary() }
    });
    let cancel = cancel.map(|CancelButton { label, on_click }| button(label).name(format!("{scope}:cancel")).on_click(move || on_click()));
    let (first, second) = if confirm_first() { (confirm, cancel) } else { (cancel, confirm) };
    [first, second].into_iter().flatten().fold(el, Element::child)
}
