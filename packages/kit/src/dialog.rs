//! 对话框：确认（[`confirm`]）、输入一行字（[`prompt`]）。从任何地方 `.show()` 就弹出来：窗口正中、模态、带遮罩，
//! 按钮按平台的习惯摆；按 Esc、点遮罩当作取消。几个同时弹出时一个关了下一个接着出来。
//!
//! 回调（`on_confirm`、`on_cancel`）在所有作用域之外执行：对话框一关它自己的作用域就释放了，回调里创建的信号
//! （比如新建的一条记录里的状态）要是归它，马上就没了。现在它们和在 `main` 里创建的一样一直活着。

use std::rc::Rc;

use aureole::prelude::*;

use crate::actions::{CancelButton, ConfirmButton, buttons};
use crate::host::{close_dialog, next_id, open_dialog};
use crate::parts::dialog as part;

/// 确认对话框，[`confirm`] 建
pub struct Confirm {
    title: String,
    message: Option<String>,
    confirm: String,
    danger: bool,
    cancel: String,
    on_confirm: Rc<dyn Fn()>,
    on_cancel: Rc<dyn Fn()>,
}

/// 标题是 `title` 的确认对话框：按钮默认是"确定""取消"
pub fn confirm(title: impl Into<String>) -> Confirm {
    Confirm { title: title.into(), message: None, confirm: "确定".into(), danger: false, cancel: "取消".into(), on_confirm: Rc::new(|| {}), on_cancel: Rc::new(|| {}) }
}

impl Confirm {
    /// 标题下面的说明：会发生什么
    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// 确认按钮的字
    pub fn confirm(mut self, label: impl Into<String>) -> Self {
        self.confirm = label.into();
        self
    }

    /// 确认的是删除、退出这类不能撤回的操作：确认按钮是危险的样子，字是 `label`
    pub fn danger(mut self, label: impl Into<String>) -> Self {
        self.confirm = label.into();
        self.danger = true;
        self
    }

    /// 取消按钮的字
    pub fn cancel(mut self, label: impl Into<String>) -> Self {
        self.cancel = label.into();
        self
    }

    /// 点了确认
    pub fn on_confirm(mut self, handler: impl Fn() + 'static) -> Self {
        self.on_confirm = Rc::new(handler);
        self
    }

    /// 点了取消、按了 Esc、点了遮罩
    pub fn on_cancel(mut self, handler: impl Fn() + 'static) -> Self {
        self.on_cancel = Rc::new(handler);
        self
    }

    /// 弹出来（在调用它的窗口里）
    pub fn show(self) {
        let Confirm { title, message, confirm, danger, cancel, on_confirm, on_cancel } = self;
        let id = next_id();
        let dismiss = on_cancel.clone();
        let view = Rc::new(move || {
            let (ok, no) = (on_confirm.clone(), on_cancel.clone());
            let mut el = column().style(&part::ROOT.style()).accessibility_role(Role::AlertDialog).child(text(title.clone()).style(&part::TITLE.style()));
            if let Some(message) = &message {
                el = el.child(text(message.clone()).style(&part::MESSAGE.style()));
            }
            let ok: Rc<dyn Fn()> = Rc::new(move || {
                close_dialog(id);
                aureole::detached(|| ok());
            });
            let no: Rc<dyn Fn()> = Rc::new(move || {
                close_dialog(id);
                aureole::detached(|| no());
            });
            el.child(buttons(row().style(&part::ACTIONS.style()), "dialog", Some(ConfirmButton { label: confirm.clone(), on_click: ok, danger }), Some(CancelButton { label: cancel.clone(), on_click: no })))
        });
        open_dialog(id, view, dismiss);
    }
}

/// 输入一行字的对话框，[`prompt`] 建
pub struct Prompt {
    title: String,
    message: Option<String>,
    value: String,
    placeholder: String,
    confirm: String,
    cancel: String,
    on_confirm: Rc<dyn Fn(String)>,
    on_cancel: Rc<dyn Fn()>,
}

/// 标题是 `title` 的输入对话框：打开时输入框有焦点、字全选，回车就是确认
pub fn prompt(title: impl Into<String>) -> Prompt {
    Prompt {
        title: title.into(),
        message: None,
        value: String::new(),
        placeholder: String::new(),
        confirm: "确定".into(),
        cancel: "取消".into(),
        on_confirm: Rc::new(|_| {}),
        on_cancel: Rc::new(|| {}),
    }
}

impl Prompt {
    /// 标题下面的说明
    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// 输入框里一开始的字
    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = value.into();
        self
    }

    /// 输入框空着时的提示
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// 确认按钮的字
    pub fn confirm(mut self, label: impl Into<String>) -> Self {
        self.confirm = label.into();
        self
    }

    /// 取消按钮的字
    pub fn cancel(mut self, label: impl Into<String>) -> Self {
        self.cancel = label.into();
        self
    }

    /// 点了确认、按了回车：拿到输入的字
    pub fn on_confirm(mut self, handler: impl Fn(String) + 'static) -> Self {
        self.on_confirm = Rc::new(handler);
        self
    }

    /// 点了取消、按了 Esc、点了遮罩
    pub fn on_cancel(mut self, handler: impl Fn() + 'static) -> Self {
        self.on_cancel = Rc::new(handler);
        self
    }

    /// 弹出来（在调用它的窗口里）
    pub fn show(self) {
        let Prompt { title, message, value, placeholder, confirm, cancel, on_confirm, on_cancel } = self;
        let id = next_id();
        let dismiss = on_cancel.clone();
        let view = Rc::new(move || {
            let input = signal(value.clone());
            let (yes, no) = (on_confirm.clone(), on_cancel.clone());
            let ok: Rc<dyn Fn()> = Rc::new(move || {
                let text = input.get_untracked();
                close_dialog(id);
                aureole::detached(|| yes(text));
            });
            let no: Rc<dyn Fn()> = Rc::new(move || {
                close_dialog(id);
                aureole::detached(|| no());
            });
            let submit = ok.clone();
            let mut el = column().style(&part::ROOT.style()).accessibility_role(Role::Dialog).child(text(title.clone()).style(&part::TITLE.style()));
            if let Some(message) = &message {
                el = el.child(text(message.clone()).style(&part::MESSAGE.style()));
            }
            el.child(text_field(input).name("dialog:input").placeholder(placeholder.clone()).accessibility_name(title.clone()).width(pct(100)).select_on_focus(true).on_submit(move |_: String| submit()))
                .child(buttons(row().style(&part::ACTIONS.style()), "dialog", Some(ConfirmButton { label: confirm.clone(), on_click: ok, danger: false }), Some(CancelButton { label: cancel.clone(), on_click: no })))
        });
        open_dialog(id, view, dismiss);
    }
}
