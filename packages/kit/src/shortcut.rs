//! 快捷键提示胶囊（[`kbd`]）与快捷键录入框（[`shortcut_field`]）：
//! 跨平台自动把 `"CmdOrCtrl+Shift+K"` 在 macOS 显示为 `⇧ ⌘ K`，在 Windows/Linux 显示为 `Ctrl + Shift + K`。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::{IntoProp, Key, NamedKey, Prop};

use crate::chord::{chord_from_event, chord_tokens};
use crate::parts::shortcut as part;

/// 快捷键胶囊提示：把 `"CmdOrCtrl+K"` 这类写法按当前平台习惯拆成按键帽排成一行（支持静态字符串或信号/闭包）
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// row().gap(8).align(Align::Center).child(muted("命令面板")).child(kbd("CmdOrCtrl+K"));
/// ```
pub fn kbd<S: Into<String> + 'static>(chord: impl IntoProp<S>) -> Element {
    match crate::text_prop(chord) {
        Prop::Static(s) => render_caps(&s),
        Prop::Dynamic(f) => {
            let read: crate::SharedText = Rc::from(f);
            row().align(Align::Center).child_keyed(move || read(), |s: String| render_caps(&s))
        }
    }
}

fn render_caps_styled(chord: &str, cap_style: &Style, sep_style: &Style) -> Element {
    let (tokens, mac) = chord_tokens(chord);
    let mut r = row().gap(if mac { 3 } else { 4 }).align(Align::Center).shrink(0);
    for (i, tok) in tokens.into_iter().enumerate() {
        if i > 0 && !mac {
            r = r.child(text("+").style(&part::SEP.style()).style(sep_style));
        }
        r = r.child(row().style(&part::CAP.style()).style(cap_style).child(text(tok)));
    }
    r
}

fn render_caps(chord: &str) -> Element {
    render_caps_styled(chord, &Style::new(), &Style::new())
}

struct ShortcutShared {
    placeholder: Option<String>,
    disabled: Rc<dyn Fn() -> bool>,
    on_change: Option<Rc<dyn Fn(String)>>,
}

/// 快捷键录入框的无头状态（`Copy`）：持有组合键值、录入态、禁用态、拆帽辅助与按键捕获逻辑；
/// 默认快捷键录入框界面也只调用这里的公开方法。通过 [`ShortcutField::view`] 完全替换默认界面时可直接驱动交互
#[derive(Clone, Copy)]
pub struct ShortcutState {
    value: Signal<String>,
    recording: Signal<bool>,
    focus: FocusHandle,
    shared: crate::Stored<ShortcutShared>,
}

impl ShortcutState {
    /// 当前跨平台标准组合键串（空串表示未设置），响应式
    pub fn value(self) -> String {
        self.value.get()
    }

    /// 未设置快捷键时的占位提示，响应式（未显式设置时读 [`crate::kit_texts`]）
    pub fn placeholder(self) -> String {
        self.shared.get().placeholder.clone().unwrap_or_else(|| crate::texts::with_kit_texts(|t| t.shortcut_placeholder.clone()))
    }

    /// 录入框对应的焦点句柄
    pub fn focus_handle(self) -> FocusHandle {
        self.focus
    }

    /// 当前是否处于等待按下组合键的录入态，响应式
    pub fn is_recording(self) -> bool {
        self.recording.get()
    }

    /// 当前是否禁用，响应式
    pub fn is_disabled(self) -> bool {
        (self.shared.get().disabled)()
    }

    /// 把当前快捷键按平台拆成按键帽列表及是否 macOS 风格，响应式
    pub fn tokens(self) -> (Vec<String>, bool) {
        chord_tokens(&self.value())
    }

    /// 当前快捷键按平台格式化后的可读文本，响应式
    pub fn label(self) -> String {
        crate::chord::chord_label(&self.value())
    }

    /// 进入录入态并请求焦点（禁用时不做任何事）
    pub fn start_recording(self) {
        if aureole::untracked(|| self.is_disabled()) {
            return;
        }
        self.focus.focus();
        self.recording.set(true);
    }

    /// 切换录入态并请求焦点（禁用时不做任何事）
    pub fn toggle_recording(self) {
        if aureole::untracked(|| self.is_disabled()) {
            return;
        }
        self.focus.focus();
        self.recording.update(|r| *r = !*r);
    }

    /// 取消录入态（保留原值）
    pub fn cancel(self) {
        self.recording.set(false);
    }

    /// 清空已录入的快捷键、退出录入态并触发 `on_change`
    pub fn clear(self) {
        if aureole::untracked(|| self.is_disabled()) {
            return;
        }
        self.value.set(String::new());
        self.recording.set(false);
        if let Some(cb) = &self.shared.get().on_change {
            cb(String::new());
        }
    }

    /// 处理按键事件：非录入态下按回车/空格开始录入；录入态下 Esc 取消、退格/Delete 清空、有效组合键保存并触发 `on_change`。
    /// 消费了按键时返回 `true`
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        if aureole::untracked(|| self.is_disabled()) || e.repeated {
            return false;
        }
        if !self.recording.get_untracked() {
            if e.is("Enter") || e.is(" ") || matches!(e.base, Key::Named(NamedKey::Space)) {
                self.recording.set(true);
                return true;
            }
            return false;
        }
        if matches!(e.base, Key::Named(NamedKey::Escape)) {
            self.cancel();
            return true;
        }
        if e.modifiers.is_empty() && matches!(e.base, Key::Named(NamedKey::Backspace | NamedKey::Delete)) {
            self.clear();
            return true;
        }
        if let Some(chord) = chord_from_event(e) {
            self.value.set(chord.clone());
            self.recording.set(false);
            if let Some(cb) = &self.shared.get().on_change {
                cb(chord);
            }
        }
        true
    }
}

type ShortcutCustomView = Box<dyn FnOnce(ShortcutState) -> Element>;

/// 快捷键录入框，[`shortcut_field`] 建：点击进入录入态，直接按下组合键即保存；按 Backspace/Delete 清空，按 Esc 取消
pub struct ShortcutField {
    value: Signal<String>,
    placeholder: Option<String>,
    disabled: Prop<bool>,
    clearable: bool,
    on_change: Option<Rc<dyn Fn(String)>>,
    cap_style: Style,
    sep_style: Style,
    placeholder_style: Style,
    recording_style: Style,
    clear_style: Style,
    view: Option<ShortcutCustomView>,
    after: crate::ElementCalls,
}

/// 绑定到 `value` 的快捷键录入框（存跨平台标准格式，如 `"CmdOrCtrl+Shift+K"`，空串表示未设置）
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// let key = signal(String::from("CmdOrCtrl+K"));
/// setting("命令面板").control(shortcut_field(key));
/// ```
pub fn shortcut_field(value: Signal<String>) -> ShortcutField {
    ShortcutField {
        value,
        placeholder: None,
        disabled: Prop::Static(false),
        clearable: false,
        on_change: None,
        cap_style: Style::new(),
        sep_style: Style::new(),
        placeholder_style: Style::new(),
        recording_style: Style::new(),
        clear_style: Style::new(),
        view: None,
        after: Vec::new(),
    }
}

impl ShortcutField {
    /// 未设置快捷键时的占位提示
    pub fn placeholder(mut self, text: impl Into<String>) -> Self {
        self.placeholder = Some(text.into());
        self
    }

    /// 是否禁用
    pub fn disabled(mut self, disabled: impl IntoProp<bool>) -> Self {
        self.disabled = disabled.into_prop();
        self
    }

    /// 是否在非空且非录入态下于右侧显示清除按钮（默认 `false`，保持按键帽紧凑；退格/Delete 键始终可用）
    pub fn clearable(mut self, clearable: bool) -> Self {
        self.clearable = clearable;
        self
    }

    /// 用户录入了新快捷键或清空后回调（代码直接改 `value` 信号时不触发）
    pub fn on_change(mut self, handler: impl Fn(String) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    /// 覆写单个按键帽样式
    pub fn cap_style(mut self, style: &Style) -> Self {
        self.cap_style = self.cap_style.extend(style);
        self
    }

    /// 覆写非 macOS 平台上按键帽之间 `+` 分隔符样式
    pub fn sep_style(mut self, style: &Style) -> Self {
        self.sep_style = self.sep_style.extend(style);
        self
    }

    /// 覆写未设置快捷键时的占位提示文字样式
    pub fn placeholder_style(mut self, style: &Style) -> Self {
        self.placeholder_style = self.placeholder_style.extend(style);
        self
    }

    /// 覆写录入态提示文字样式
    pub fn recording_style(mut self, style: &Style) -> Self {
        self.recording_style = self.recording_style.extend(style);
        self
    }

    /// 覆写右侧清除按钮样式（配合 [`ShortcutField::clearable`] 使用）
    pub fn clear_style(mut self, style: &Style) -> Self {
        self.clear_style = self.clear_style.extend(style);
        self
    }

    /// 完全替换默认界面：组合键录入状态机、禁用态与 `on_change` 保留在 [`ShortcutState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(ShortcutState) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let ShortcutField { value, placeholder, disabled, clearable, on_change, cap_style, sep_style, placeholder_style, recording_style, clear_style, view, after } = self;
        let is_disabled: Rc<dyn Fn() -> bool> = match disabled {
            Prop::Static(v) => Rc::new(move || v),
            Prop::Dynamic(f) => Rc::from(f),
        };
        let state = ShortcutState {
            value,
            recording: signal(false),
            focus: FocusHandle::new(),
            shared: crate::Stored::new(ShortcutShared { placeholder, disabled: is_disabled, on_change }),
        };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }

        let mut el = row()
            .style_with(&part::ROOT.style(), &States::new().selected(move || state.is_recording()))
            .name("shortcut_field")
            .focus_handle(state.focus_handle())
            .focusable(true)
            .disabled(move || state.is_disabled())
            .accessibility_role(Role::Button)
            .accessibility_name(move || {
                if state.is_recording() {
                    crate::texts::with_kit_texts(|t| t.shortcut_recording_label.clone())
                } else {
                    let cur = state.value();
                    if cur.is_empty() {
                        crate::texts::with_kit_texts(|t| t.shortcut_empty_label.clone())
                    } else {
                        let label = state.label();
                        crate::texts::with_kit_texts(|t| t.format_shortcut_value(&label))
                    }
                }
            })
            .child_keyed(
                move || (state.is_recording(), state.value()),
                move |(rec, cur)| {
                    if rec {
                        text(|| crate::texts::with_kit_texts(|t| t.shortcut_recording.clone())).style(&part::RECORDING.style()).style(&recording_style)
                    } else if cur.trim().is_empty() {
                        text(move || state.placeholder()).style(&part::PLACEHOLDER.style()).style(&placeholder_style)
                    } else {
                        render_caps_styled(&cur, &cap_style, &sep_style)
                    }
                },
            );
        if clearable {
            el = el.child_when(move || !state.is_recording() && !state.value().trim().is_empty() && !state.is_disabled(), move || {
                let clear_style = clear_style.clone();
                row()
                    .style(&crate::parts::search::CLEAR.style())
                    .style(&clear_style)
                    .name("shortcut_field:clear")
                    .focusable(true)
                    .accessibility_role(Role::Button)
                    .accessibility_name(|| crate::texts::with_kit_texts(|t| t.clear_shortcut.clone()))
                    .on_click(move |e: &ClickEvent| {
                        e.stop_propagation();
                        state.clear();
                    })
                    .child(crate::glyphs::close(12.0))
            });
        }
        let el = el
            .on_click(move || state.toggle_recording())
            .on_focus(move |focused| {
                if !focused {
                    state.cancel();
                }
            })
            .on_key_down(move |e: &KeyEvent| {
                if state.handle_key(e) {
                    e.stop_propagation();
                }
            });

        crate::apply_after(el, after)
    }
}

impl View for ShortcutField {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] ShortcutField);
