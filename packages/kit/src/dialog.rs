//! 对话框：确认（[`confirm`]）、输入一行字（[`prompt`]）。从任何地方 `.show()` 就弹出来：窗口正中、模态、带遮罩，
//! 按钮按平台的习惯摆；按 Esc、点遮罩当作取消。几个同时弹出时一个关了下一个接着出来。
//!
//! 回调（`on_confirm`、`on_cancel`）在所有作用域之外执行：对话框一关它自己的作用域就释放了，回调里创建的信号
//! （比如新建的一条记录里的状态）要是归它，马上就没了。现在它们和在 `main` 里创建的一样一直活着。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::{Number, window_size};

use crate::actions::{CancelButton, ConfirmButton, buttons};
use crate::drawer::Sheet;
use crate::host::{close_dialog, close_dialog_notify, next_id, open_dialog};
use crate::parts::dialog as part;

/// 靠左的第三个按钮：字、点了做什么
type Extra<'a> = (&'a str, Rc<dyn Fn()>);

/// 确认框与输入框共用的外框骨架（外框卡片、无障碍角色与标题、可选说明、可选主体、底部平台顺序动作条）
struct StandardDialogFrame<'a> {
    name: &'static str,
    role: Role,
    title: &'a str,
    message: Option<&'a str>,
    confirm: Option<&'a str>,
    danger: bool,
    cancel: Option<&'a str>,
    extra: Option<Extra<'a>>,
    on_confirm: Rc<dyn Fn()>,
    on_cancel: Rc<dyn Fn()>,
    body: Option<Element>,
    dialog_style: &'a Style,
    title_style: &'a Style,
    note_style: &'a Style,
    actions_style: &'a Style,
    confirm_style: &'a Style,
    cancel_style: &'a Style,
}

fn build_standard_dialog(frame: StandardDialogFrame<'_>) -> Element {
    let mut el = column()
        .style(&part::ROOT.style())
        .style(frame.dialog_style)
        .name(frame.name)
        .accessibility_role(frame.role)
        .accessibility_name(frame.title.to_owned());
    if crate::mobile::is_narrow() {
        el = el.width(pct(100)).radius(0).shadow(Shadow::new(0.0, 0.0, 0.0, Color::TRANSPARENT));
    }
    el = el.child(text(frame.title.to_owned()).style(&part::TITLE.style()).style(frame.title_style).accessibility_role(Role::Heading).accessibility_name(frame.title.to_owned()));
    if let Some(message) = frame.message {
        el = el
            .accessibility_description(message.to_owned())
            .child(text(message.to_owned()).style(&part::MESSAGE.style()).style(frame.note_style));
    }
    if let Some(body) = frame.body {
        el = el.child(body);
    }
    let confirm_label = match frame.confirm {
        Some(label) => aureole::Prop::Static(label.to_owned()),
        None => aureole::Prop::Dynamic(Box::new(|| crate::texts::with_kit_texts(|t| t.confirm.clone()))),
    };
    let cancel_label = match frame.cancel {
        Some(label) => aureole::Prop::Static(label.to_owned()),
        None => aureole::Prop::Dynamic(Box::new(|| crate::texts::with_kit_texts(|t| t.cancel.clone()))),
    };
    let mut bar = row().style(&part::ACTIONS.style()).style(frame.actions_style);
    // 靠左的那个排在最前面：不能让焦点默认落在它上面，一按回车就把修改丢了
    let focused = frame.extra.is_some() && !frame.danger;
    if let Some((label, on_click)) = frame.extra {
        bar = bar.child(button(label.to_owned()).name("dialog:extra").on_click(move || on_click())).child(rect().grow(1));
    }
    el.child(buttons(
        bar,
        "dialog",
        Some(ConfirmButton { label: confirm_label, on_click: frame.on_confirm, danger: frame.danger, focused, style: frame.confirm_style.clone() }),
        Some(CancelButton { label: cancel_label, on_click: frame.on_cancel, style: frame.cancel_style.clone() }),
    ))
}

/// 确认对话框，[`confirm`] 建
pub struct Confirm {
    title: String,
    message: Option<String>,
    confirm: Option<String>,
    danger: bool,
    cancel: Option<String>,
    extra: Option<(String, Rc<dyn Fn()>)>,
    on_confirm: Rc<dyn Fn()>,
    on_cancel: Rc<dyn Fn()>,
    dialog_style: Style,
    title_style: Style,
    note_style: Style,
    actions_style: Style,
    confirm_style: Style,
    cancel_style: Style,
}

/// 标题是 `title` 的确认对话框：按钮默认读 [`crate::kit_texts`] 的确认/取消文案
pub fn confirm(title: impl Into<String>) -> Confirm {
    Confirm {
        title: title.into(),
        message: None,
        confirm: None,
        danger: false,
        cancel: None,
        extra: None,
        on_confirm: Rc::new(|| {}),
        on_cancel: Rc::new(|| {}),
        dialog_style: Style::new(),
        title_style: Style::new(),
        note_style: Style::new(),
        actions_style: Style::new(),
        confirm_style: Style::new(),
        cancel_style: Style::new(),
    }
}

impl Confirm {
    /// 标题下面的说明：会发生什么
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.message = Some(note.into());
        self
    }

    /// 确认按钮的字
    pub fn confirm(mut self, label: impl Into<String>) -> Self {
        self.confirm = Some(label.into());
        self
    }

    /// 确认的是删除、退出这类不能撤回的操作：确认按钮是危险的样子，字是 `label`
    pub fn danger(mut self, label: impl Into<String>) -> Self {
        self.confirm = Some(label.into());
        self.danger = true;
        self
    }

    /// 取消按钮的字
    pub fn cancel(mut self, label: impl Into<String>) -> Self {
        self.cancel = Some(label.into());
        self
    }

    /// 靠左再放一个按钮：不是确认也不是取消的第三条路（关闭没保存的文件时的“不保存”）
    pub fn extra(mut self, label: impl Into<String>, handler: impl Fn() + 'static) -> Self {
        self.extra = Some((label.into(), Rc::new(handler)));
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

    /// 覆写对话框外框卡片样式
    pub fn dialog_style(mut self, style: &Style) -> Self {
        self.dialog_style = self.dialog_style.extend(style);
        self
    }

    /// 覆写标题文字样式
    pub fn title_style(mut self, style: &Style) -> Self {
        self.title_style = self.title_style.extend(style);
        self
    }

    /// 覆写说明文字样式
    pub fn note_style(mut self, style: &Style) -> Self {
        self.note_style = self.note_style.extend(style);
        self
    }

    /// 覆写底部按钮排容器样式
    pub fn actions_style(mut self, style: &Style) -> Self {
        self.actions_style = self.actions_style.extend(style);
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

    /// 弹出来（在调用它的窗口里）
    pub fn show(self) {
        let Confirm { title, message, confirm, danger, cancel, extra, on_confirm, on_cancel, dialog_style, title_style, note_style, actions_style, confirm_style, cancel_style } = self;
        let id = next_id();
        let dismiss = on_cancel.clone();
        let view = Rc::new(move || {
            let (ok, no) = (on_confirm.clone(), on_cancel.clone());
            let ok: Rc<dyn Fn()> = Rc::new(move || {
                close_dialog(id);
                aureole::detached(|| ok());
            });
            let no: Rc<dyn Fn()> = Rc::new(move || {
                close_dialog(id);
                aureole::detached(|| no());
            });
            let extra = extra.as_ref().map(|(label, handler)| {
                let handler = handler.clone();
                let run: Rc<dyn Fn()> = Rc::new(move || {
                    close_dialog(id);
                    aureole::detached(|| handler());
                });
                (label.as_str(), run)
            });
            build_standard_dialog(StandardDialogFrame {
                name: "confirm",
                role: Role::AlertDialog,
                title: &title,
                message: message.as_deref(),
                confirm: confirm.as_deref(),
                danger,
                cancel: cancel.as_deref(),
                extra,
                on_confirm: ok,
                on_cancel: no,
                body: None,
                dialog_style: &dialog_style,
                title_style: &title_style,
                note_style: &note_style,
                actions_style: &actions_style,
                confirm_style: &confirm_style,
                cancel_style: &cancel_style,
            })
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
    confirm: Option<String>,
    cancel: Option<String>,
    on_confirm: Rc<dyn Fn(String)>,
    on_cancel: Rc<dyn Fn()>,
    dialog_style: Style,
    title_style: Style,
    note_style: Style,
    input_style: Style,
    actions_style: Style,
    confirm_style: Style,
    cancel_style: Style,
}

/// 标题是 `title` 的输入对话框：打开时输入框有焦点、字全选，回车就是确认
pub fn prompt(title: impl Into<String>) -> Prompt {
    Prompt {
        title: title.into(),
        message: None,
        value: String::new(),
        placeholder: String::new(),
        confirm: None,
        cancel: None,
        on_confirm: Rc::new(|_| {}),
        on_cancel: Rc::new(|| {}),
        dialog_style: Style::new(),
        title_style: Style::new(),
        note_style: Style::new(),
        input_style: Style::new(),
        actions_style: Style::new(),
        confirm_style: Style::new(),
        cancel_style: Style::new(),
    }
}

impl Prompt {
    /// 标题下面的说明
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.message = Some(note.into());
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
        self.confirm = Some(label.into());
        self
    }

    /// 取消按钮的字
    pub fn cancel(mut self, label: impl Into<String>) -> Self {
        self.cancel = Some(label.into());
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

    /// 覆写对话框外框卡片样式
    pub fn dialog_style(mut self, style: &Style) -> Self {
        self.dialog_style = self.dialog_style.extend(style);
        self
    }

    /// 覆写标题文字样式
    pub fn title_style(mut self, style: &Style) -> Self {
        self.title_style = self.title_style.extend(style);
        self
    }

    /// 覆写说明文字样式
    pub fn note_style(mut self, style: &Style) -> Self {
        self.note_style = self.note_style.extend(style);
        self
    }

    /// 覆写输入框样式
    pub fn input_style(mut self, style: &Style) -> Self {
        self.input_style = self.input_style.extend(style);
        self
    }

    /// 覆写底部按钮排容器样式
    pub fn actions_style(mut self, style: &Style) -> Self {
        self.actions_style = self.actions_style.extend(style);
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

    /// 弹出来（在调用它的窗口里）
    pub fn show(self) {
        let Prompt { title, message, value, placeholder, confirm, cancel, on_confirm, on_cancel, dialog_style, title_style, note_style, input_style, actions_style, confirm_style, cancel_style } = self;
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
            let field = text_field(input)
                .name("dialog:input")
                .placeholder(placeholder.clone())
                .accessibility_name(title.clone())
                .width(pct(100))
                .select_on_focus(true)
                .style(&input_style)
                .on_submit(move |_: String| submit())
                .into_element();
            build_standard_dialog(StandardDialogFrame {
                name: "prompt",
                role: Role::Dialog,
                title: &title,
                message: message.as_deref(),
                confirm: confirm.as_deref(),
                danger: false,
                cancel: cancel.as_deref(),
                extra: None,
                on_confirm: ok,
                on_cancel: no,
                body: Some(field),
                dialog_style: &dialog_style,
                title_style: &title_style,
                note_style: &note_style,
                actions_style: &actions_style,
                confirm_style: &confirm_style,
                cancel_style: &cancel_style,
            })
        });
        open_dialog(id, view, dismiss);
    }
}

/// 开着的自定义对话框句柄：在里面的按钮或外部代码里关闭它
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DialogHandle(u64);

impl DialogHandle {
    /// 关闭对话框；已经关闭的不做任何事
    pub fn close(self) {
        close_dialog_notify(self.0);
    }
}

/// 自定义内容的居中模态对话框，[`dialog`] 建。
///
/// 和侧边 [`crate::drawer`] 共用 [`crate::sheet`] 排版（可放表单、向导、选项与底部 [`crate::actions`]），
/// 与 [`confirm`]、[`prompt`] 共享同一个模态队列和遮罩。
pub struct Dialog {
    title: String,
    note: Option<String>,
    width: f32,
    max_height: Option<f32>,
    content: Rc<dyn Fn(DialogHandle) -> Sheet>,
    on_close: Rc<dyn Fn()>,
    dialog_style: Style,
    header_style: Style,
    title_style: Style,
    note_style: Style,
    body_style: Style,
    actions_style: Style,
}

/// 标题是 `title` 的自定义模态对话框（默认宽 440）
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// dialog("导出设置")
///     .note("选择格式与输出选项")
///     .content(|d| {
///         sheet()
///             .child(body("在这里放任意表单、分组或步骤条"))
///             .actions(actions().confirm("导出", move || d.close()).cancel("取消", move || d.close()))
///     })
///     .show();
/// ```
pub fn dialog(title: impl Into<String>) -> Dialog {
    Dialog {
        title: title.into(),
        note: None,
        width: 440.0,
        max_height: None,
        content: Rc::new(|_| crate::sheet()),
        on_close: Rc::new(|| {}),
        dialog_style: Style::new(),
        header_style: Style::new(),
        title_style: Style::new(),
        note_style: Style::new(),
        body_style: Style::new(),
        actions_style: Style::new(),
    }
}

impl Dialog {
    /// 标题下面的补充说明
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// 对话框宽度，逻辑像素（默认 440；窗口更窄时自动留出边距缩进）
    pub fn width(mut self, width: impl Number) -> Self {
        self.width = width.to_f32().max(240.0);
        self
    }

    /// 内容滚动区的最大高度（逻辑像素；不设时自动按窗口高度留白封顶）
    pub fn max_height(mut self, height: impl Number) -> Self {
        self.max_height = Some(height.to_f32().max(120.0));
        self
    }

    /// 里面的内容（[`crate::sheet`]）；打开时构建一次，关闭后自动释放里面的局部信号
    pub fn content(mut self, content: impl Fn(DialogHandle) -> Sheet + 'static) -> Self {
        self.content = Rc::new(content);
        self
    }

    /// 对话框关闭时调用（点叉、Esc、点遮罩或调用 `handle.close()`）
    pub fn on_close(mut self, handler: impl Fn() + 'static) -> Self {
        self.on_close = Rc::new(handler);
        self
    }

    /// 覆写对话框外框卡片样式
    pub fn dialog_style(mut self, style: &Style) -> Self {
        self.dialog_style = self.dialog_style.extend(style);
        self
    }

    /// 覆写顶部标题栏样式
    pub fn header_style(mut self, style: &Style) -> Self {
        self.header_style = self.header_style.extend(style);
        self
    }

    /// 覆写标题文字样式
    pub fn title_style(mut self, style: &Style) -> Self {
        self.title_style = self.title_style.extend(style);
        self
    }

    /// 覆写说明文字样式
    pub fn note_style(mut self, style: &Style) -> Self {
        self.note_style = self.note_style.extend(style);
        self
    }

    /// 覆写滚动主体区域样式
    pub fn body_style(mut self, style: &Style) -> Self {
        self.body_style = self.body_style.extend(style);
        self
    }

    /// 覆写底部动作条容器样式
    pub fn actions_style(mut self, style: &Style) -> Self {
        self.actions_style = self.actions_style.extend(style);
        self
    }

    /// 弹出来（在调用它的窗口里）
    pub fn show(self) -> DialogHandle {
        let Dialog { title, note, width, max_height, content, on_close, dialog_style, header_style, title_style, note_style, body_style, actions_style } = self;
        let handle = DialogHandle(next_id());
        let view = Rc::new(move || {
            let mut texts = column()
                .gap(2)
                .grow(1)
                .min_width(0)
                .child(text(title.clone()).style(&part::TITLE.style()).style(&title_style).accessibility_role(Role::Heading).accessibility_name(title.clone()));
            if let Some(note) = &note {
                texts = texts.child(text(note.clone()).style(&part::NOTE.style()).style(&note_style));
            }
            let header = row()
                .style(&part::HEADER.style())
                .style(&header_style)
                .child(texts)
                .child(
                    crate::icon_button(crate::glyphs::close(16.0), crate::texts::with_kit_texts(|t| t.close.clone()))
                        .name("dialog:close")
                        .accessibility_name(|| crate::texts::with_kit_texts(|t| t.close.clone()))
                        .tooltip(|| crate::texts::with_kit_texts(|t| t.close.clone()))
                        .on_click(move || handle.close()),
                );
            let (children, actions, sheet_body_style, sheet_actions_style) = content(handle).into_parts();
            let body = children.into_iter().fold(column().style(&part::BODY.style()).style(&body_style).style(&sheet_body_style), Element::child);
            let limit = move || {
                let win_limit = (window_size()[1] - aureole::safe_area().top - crate::mobile::bottom_clearance() - 180.0).max(140.0);
                max_height.map_or(win_limit, |h| h.min(win_limit))
            };
            let narrow = crate::mobile::is_narrow();
            let mut el = column()
                .style(&part::CUSTOM.style())
                .style(&dialog_style)
                .name("dialog")
                .accessibility_role(Role::Dialog)
                .accessibility_name(title.clone());
            el = if narrow {
                el.width(pct(100)).radius(0).border(0, Color::TRANSPARENT).shadow(Shadow::new(0.0, 0.0, 0.0, Color::TRANSPARENT))
            } else {
                el.width(move || width.min((window_size()[0] - 32.0).max(240.0)))
            };
            el = el.child(header).child(scroll_y_fit(body).max_height(limit).min_height(0));
            if let Some(note) = &note {
                el = el.accessibility_description(note.clone());
            }
            if let Some(actions) = actions {
                el = el.child(actions.build_with(&part::CUSTOM_ACTIONS.style().extend(&actions_style).extend(&sheet_actions_style)));
            }
            el
        });
        open_dialog(handle.0, view, on_close);
        handle
    }
}
