//! 自适应多行输入栏（[`composer`]）：面向聊天对话、命令撰写与 AI 交互。
//!
//! - 随输入行数在 `min_rows`～`max_rows`（默认 1～6 行）之间自动撑高，超出后在输入框内自然滚动；
//! - 默认 `Enter` 发送、`Shift+Enter` 换行（可通过 [`Composer::submit_on_enter`] 切为 `Cmd/Ctrl+Enter` 发送）；
//! - 内置流式生成状态 [`Composer::streaming`] 与停止回调 [`Composer::on_stop`]，发送按钮与停止按钮严格同尺寸同圆角原位切换、零抖动；
//! - 完整三层定制：第 1 层 [`crate::parts::composer`]、第 2 层各部位 `*_style(&Style)` 与 `leading`/`trailing`/`attachments` 插槽、
//!   第 3 层无头状态 [`ComposerState`] 与 `.view(|state| ..)`。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::{KeyEvent, Prop, Rect};

use crate::parts::composer as part;

fn read_flag(flag: &Option<Prop<bool>>) -> bool {
    match flag {
        None => false,
        Some(Prop::Static(v)) => *v,
        Some(Prop::Dynamic(f)) => f(),
    }
}

struct ComposerShared {
    value: Signal<String>,
    submit_on_enter: bool,
    clear_on_submit: bool,
    streaming: Option<Prop<bool>>,
    disabled: Option<Prop<bool>>,
    on_submit: Option<Rc<dyn Fn(String)>>,
    on_stop: Option<Rc<dyn Fn()>>,
    focus: FocusHandle,
}

/// 自适应多行输入栏的无头状态（`Copy`）：管理草稿文本、可发送校验、流式停止与键盘提交快捷键；
/// 默认输入栏界面也只调用这里的公开方法。通过 [`Composer::view`] 完全替换默认界面时可直接驱动交互
#[derive(Clone, Copy)]
pub struct ComposerState {
    shared: crate::Stored<ComposerShared>,
}

impl ComposerState {
    /// 当前输入内容，响应式
    pub fn value(self) -> String {
        self.shared.get().value.get()
    }

    /// 输入内容底层信号（可直接传给 `text_area(state.value_signal())`）
    pub fn value_signal(self) -> Signal<String> {
        self.shared.get().value
    }

    /// 修改输入内容
    pub fn set_value(self, value: impl Into<String>) {
        self.shared.get().value.set(value.into());
    }

    /// 清空输入内容
    pub fn clear(self) {
        self.shared.get().value.set(String::new());
    }

    /// 此刻是否处于流式生成中（显示停止按钮），响应式
    pub fn is_streaming(self) -> bool {
        read_flag(&self.shared.get().streaming)
    }

    /// 此刻是否禁用，响应式
    pub fn is_disabled(self) -> bool {
        read_flag(&self.shared.get().disabled)
    }

    /// 此刻是否允许发送（未禁用、未在流式生成中，且去除首尾空白后非空），响应式
    pub fn can_submit(self) -> bool {
        if self.is_disabled() || self.is_streaming() {
            return false;
        }
        self.shared.get().value.with(|s| !s.trim().is_empty())
    }

    /// 提交当前内容：校验通过时触发 `on_submit`（并在 `clear_on_submit` 开启时清空输入）并返回 `true`
    pub fn submit(self) -> bool {
        if self.is_disabled() || self.is_streaming() {
            return false;
        }
        let text = self.shared.get().value.get_untracked();
        if text.trim().is_empty() {
            return false;
        }
        let (clear, cb) = {
            let s = self.shared.get();
            (s.clear_on_submit, s.on_submit.clone())
        };
        if clear {
            self.shared.get().value.set(String::new());
        }
        if let Some(cb) = cb {
            cb(text);
        }
        true
    }

    /// 触发流式停止回调
    pub fn stop(self) {
        if let Some(cb) = &self.shared.get().on_stop {
            cb();
        }
    }

    /// 多行输入框的焦点句柄
    pub fn focus_handle(self) -> FocusHandle {
        self.shared.get().focus
    }

    /// 处理发送快捷键：
    /// - `submit_on_enter == true` 时：裸 `Enter` 触发发送，`Shift+Enter` 放行换行；
    /// - `submit_on_enter == false` 时：`Cmd/Ctrl+Enter` 触发发送，裸 `Enter` 放行换行。
    ///
    /// 消费按键时返回 `true`
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        if !e.is("Enter") || self.is_disabled() {
            return false;
        }
        let submit_on_enter = self.shared.get().submit_on_enter;
        let should_submit = if submit_on_enter {
            !e.modifiers.has_shift() && !e.modifiers.has_alt() && !e.has_primary_modifier()
        } else {
            e.has_primary_modifier()
        };
        if !should_submit {
            return false;
        }
        e.prevent_builtin(Builtin::EDIT);
        self.submit();
        true
    }
}

type ComposerCustomView = Box<dyn FnOnce(ComposerState) -> Element>;

/// 自适应多行输入栏，[`composer`] 建
pub struct Composer {
    value: Signal<String>,
    placeholder: Option<String>,
    min_rows: usize,
    max_rows: usize,
    submit_on_enter: bool,
    clear_on_submit: bool,
    streaming: Option<Prop<bool>>,
    disabled: Option<Prop<bool>>,
    on_submit: Option<Rc<dyn Fn(String)>>,
    on_stop: Option<Rc<dyn Fn()>>,
    attachments: Vec<Element>,
    leading: Vec<Element>,
    trailing: Vec<Element>,
    root_style: Style,
    input_style: Style,
    bar_style: Style,
    send_style: Style,
    stop_style: Style,
    view: Option<ComposerCustomView>,
    after: crate::ElementCalls,
}

/// 创建一个自适应多行输入栏：`value` 绑定草稿内容。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// let draft = signal(String::new());
/// composer(draft).placeholder("问点什么…").on_submit(|msg| toast(msg));
/// ```
pub fn composer(value: Signal<String>) -> Composer {
    Composer {
        value,
        placeholder: None,
        min_rows: 1,
        max_rows: 6,
        submit_on_enter: true,
        clear_on_submit: true,
        streaming: None,
        disabled: None,
        on_submit: None,
        on_stop: None,
        attachments: Vec::new(),
        leading: Vec::new(),
        trailing: Vec::new(),
        root_style: Style::new(),
        input_style: Style::new(),
        bar_style: Style::new(),
        send_style: Style::new(),
        stop_style: Style::new(),
        view: None,
        after: Vec::new(),
    }
}

impl Composer {
    /// 输入为空时的占位提示文字（默认读 [`crate::KitTexts::composer_placeholder`]）
    pub fn placeholder(mut self, text: impl Into<String>) -> Self {
        self.placeholder = Some(text.into());
        self
    }

    /// 最小显示行数（默认 `1`）
    pub fn min_rows(mut self, rows: usize) -> Self {
        self.min_rows = rows.max(1);
        self
    }

    /// 最大自动撑高行数（默认 `6`，超过后在输入框内滚动）
    pub fn max_rows(mut self, rows: usize) -> Self {
        self.max_rows = rows.max(1);
        self
    }

    /// 是否按裸 `Enter` 发送、`Shift+Enter` 换行（默认 `true`；设为 `false` 时改为 `Cmd/Ctrl+Enter` 发送）
    pub fn submit_on_enter(mut self, on_enter: bool) -> Self {
        self.submit_on_enter = on_enter;
        self
    }

    /// 发送后是否自动清空输入框（默认 `true`）
    pub fn clear_on_submit(mut self, clear: bool) -> Self {
        self.clear_on_submit = clear;
        self
    }

    /// 流式生成状态：为 `true` 时发送按钮原位切换为停止按钮
    pub fn streaming(mut self, streaming: impl IntoProp<bool>) -> Self {
        self.streaming = Some(streaming.into_prop());
        self
    }

    /// 是否禁用
    pub fn disabled(mut self, disabled: impl IntoProp<bool>) -> Self {
        self.disabled = Some(disabled.into_prop());
        self
    }

    /// 点击发送或按发送快捷键时调用，参数为发送的完整文字
    pub fn on_submit(mut self, handler: impl Fn(String) + 'static) -> Self {
        self.on_submit = Some(Rc::new(handler));
        self
    }

    /// 流式生成中点击停止按钮时调用
    pub fn on_stop(mut self, handler: impl Fn() + 'static) -> Self {
        self.on_stop = Some(Rc::new(handler));
        self
    }

    /// 在输入框上方放置附件预览/上下文标签（可多次调用）
    pub fn attachment(mut self, view: impl View) -> Self {
        self.attachments.push(view.into_element());
        self
    }

    /// 在底部栏左侧放置工具按钮或选择器（可多次调用）
    pub fn leading(mut self, view: impl View) -> Self {
        self.leading.push(view.into_element());
        self
    }

    /// 在发送按钮左侧放置辅助控件（如字数统计、语音按钮，可多次调用）
    pub fn trailing(mut self, view: impl View) -> Self {
        self.trailing.push(view.into_element());
        self
    }

    /// 覆写输入栏外框卡片样式（聚焦/禁用等状态同步绑定到外框状态）
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = self.root_style.extend(style);
        self
    }

    /// 覆写多行输入框样式
    pub fn input_style(mut self, style: &Style) -> Self {
        self.input_style = self.input_style.extend(style);
        self
    }

    /// 覆写底部工具栏样式
    pub fn bar_style(mut self, style: &Style) -> Self {
        self.bar_style = self.bar_style.extend(style);
        self
    }

    /// 覆写发送按钮样式
    pub fn send_style(mut self, style: &Style) -> Self {
        self.send_style = self.send_style.extend(style);
        self
    }

    /// 覆写停止按钮样式
    pub fn stop_style(mut self, style: &Style) -> Self {
        self.stop_style = self.stop_style.extend(style);
        self
    }

    /// 完全替换默认界面：草稿、可发送状态、流式停止与发送快捷键保留在 [`ComposerState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(ComposerState) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`
    pub fn build(self) -> Element {
        let Composer {
            value,
            placeholder,
            min_rows,
            max_rows,
            submit_on_enter,
            clear_on_submit,
            streaming,
            disabled,
            on_submit,
            on_stop,
            attachments,
            leading,
            trailing,
            root_style,
            input_style,
            bar_style,
            send_style,
            stop_style,
            view,
            after,
        } = self;
        let max_rows = max_rows.max(min_rows);
        let state = ComposerState {
            shared: crate::Stored::new(ComposerShared { value, submit_on_enter, clear_on_submit, streaming, disabled, on_submit, on_stop, focus: FocusHandle::new() }),
        };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }

        let focused = signal(false);
        let input_bounds = signal(Rect::default());
        let m = aureole::theme::metrics();
        let line_h = part::row_height(&m);
        let font_size = m.font_size;
        let placeholder_rc = Rc::new(placeholder);

        let computed_height = move || {
            let width = (input_bounds.get().width - 8.0).max(80.0);
            let rows = state.value_signal().with(|text| estimate_visual_rows(text, width, font_size));
            let clamped = rows.clamp(min_rows, max_rows);
            clamped as f32 * line_h + 4.0
        };

        let input = text_area(state.value_signal())
            .style(&part::INPUT.style())
            .style(&input_style)
            .height(computed_height)
            .name("composer:input")
            .focus_handle(state.focus_handle())
            .disabled(move || state.is_disabled())
            .placeholder(move || match placeholder_rc.as_ref() {
                Some(p) => p.clone(),
                None => crate::texts::with_kit_texts(|t| t.composer_placeholder.clone()),
            })
            .accessibility_name(|| crate::texts::with_kit_texts(|t| t.composer_placeholder.clone()))
            .report_bounds(input_bounds)
            .on_focus(move |on| focused.set(on))
            .on_key_down(move |e: &KeyEvent| {
                if state.handle_key(e) {
                    e.stop_propagation();
                }
            });

        let action_btn = row().shrink(0).child_keyed(move || state.is_streaming(), move |streaming| {
            if streaming {
                row()
                    .style(&part::STOP.style())
                    .style(&stop_style)
                    .name("composer:stop")
                    .focusable(true)
                    .accessibility_role(Role::Button)
                    .accessibility_name(|| crate::texts::with_kit_texts(|t| t.stop.clone()))
                    .on_click(move || state.stop())
                    .child(if aureole::theme::is_unstyled() {
                        // 停止标记继承按钮前景，不能在透明底上继续用反白色。
                        path(VectorPath::svg("M0 0H9V9H0Z").view_box(0., 0., 9., 9.)).size(9, 9)
                    } else {
                        rect().size(9, 9).radius(2).background(aureole::theme::tone(|p| p.on_danger))
                    })
            } else {
                let can = move || state.can_submit();
                row()
                    .style(&part::SEND.style())
                    .style(&send_style)
                    .name("composer:send")
                    .focusable(can)
                    .disabled(move || !can())
                    .accessibility_role(Role::Button)
                    .accessibility_name(|| crate::texts::with_kit_texts(|t| t.send.clone()))
                    .on_click(move || {
                        state.submit();
                    })
                    .child(path(VectorPath::svg("M7 11.5 V2.5 M3 6.5 L7 2.5 L11 6.5").view_box(0.0, 0.0, 14.0, 14.0)).size(14, 14).stroke(Stroke::new(1.8).round()))
            }
        });

        let mut bar = row().style(&part::BAR.style()).style(&bar_style);
        for item in leading {
            bar = bar.child(item);
        }
        bar = bar.child(rect().grow(1));
        for item in trailing {
            bar = bar.child(item);
        }
        bar = bar.child(action_btn);

        let root_states = States::new().focused(move || focused.get()).disabled(move || state.is_disabled());
        let mut root = column()
            .style_with(&part::ROOT.style(), &root_states)
            .style_with(&root_style, &root_states)
            .name("composer")
            .accessibility_role(Role::Group);

        if !attachments.is_empty() {
            let strip = attachments.into_iter().fold(row().style(&part::ATTACHMENTS.style()).name("composer:attachments"), Element::child);
            root = root.child(strip);
        }
        let el = root.child(input).child(bar);
        crate::apply_after(el, after)
    }
}

/// 估算多行文本在给定可用宽度下占用的视觉行数（按显式换行与中英文平均字符宽保守估算）
fn estimate_visual_rows(text: &str, width: f32, font_size: f32) -> usize {
    if text.is_empty() {
        return 1;
    }
    let mut rows = 0usize;
    let ascii_w = (font_size * 0.56).max(6.0);
    let wide_w = (font_size * 1.02).max(10.0);
    for line in text.split('\n') {
        let mut px = 0.0f32;
        for ch in line.chars() {
            px += if ch.is_ascii() { ascii_w } else { wide_w };
        }
        let wrapped = (px / width).ceil().max(1.0) as usize;
        rows += wrapped;
    }
    rows.max(1)
}

impl View for Composer {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Composer);
