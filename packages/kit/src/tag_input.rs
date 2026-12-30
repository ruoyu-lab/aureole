//! 标签输入（[`tag_input`]）：在输入框内联编辑一组标签胶囊，支持回车或分隔符（默认中英文逗号）提交、
//! 去重、数量上限、自定义校验、空输入按退格删最后一个标签，以及完整三层定制与无障碍语义。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::{ClickEvent, KeyEvent, Prop};

use crate::glyphs;
use crate::parts::tag_input as part;

type Validator = Rc<dyn Fn(&str) -> bool>;
type TagViewFn = Rc<dyn Fn(&str, Rc<dyn Fn()>) -> Element>;
type TagInputCustomView = Box<dyn FnOnce(TagInputState) -> Element>;

struct TagInputShared {
    tags: Signal<Vec<String>>,
    draft: Signal<String>,
    delimiters: String,
    allow_duplicates: bool,
    max_tags: Option<usize>,
    validator: Option<Validator>,
    disabled: Option<Prop<bool>>,
    on_change: Option<Rc<dyn Fn(Vec<String>)>>,
    focus: FocusHandle,
}

fn read_flag(flag: &Option<Prop<bool>>) -> bool {
    match flag {
        None => false,
        Some(Prop::Static(v)) => *v,
        Some(Prop::Dynamic(f)) => f(),
    }
}

/// 标签输入的无头状态（`Copy`）：管理标签列表、输入草稿、去重/上限/校验与键盘交互；
/// 默认标签输入界面也只调用这里的公开方法。通过 [`TagInput::view`] 完全替换默认界面时可直接驱动交互
#[derive(Clone, Copy)]
pub struct TagInputState {
    shared: crate::Stored<TagInputShared>,
}

impl TagInputState {
    /// 当前标签列表，响应式
    pub fn tags(self) -> Vec<String> {
        self.shared.get().tags.get()
    }

    /// 输入草稿内容，响应式
    pub fn draft(self) -> String {
        self.shared.get().draft.get()
    }

    /// 输入草稿底层信号（可直接传给 `text_field(state.draft_signal())`）
    pub fn draft_signal(self) -> Signal<String> {
        self.shared.get().draft
    }

    /// 更新输入草稿（含分隔符时自动切分提交完整标签）
    pub fn set_draft(self, text: impl Into<String>) {
        let raw = text.into();
        let delimiters = self.shared.get().delimiters.clone();
        if !delimiters.is_empty() && raw.chars().any(|c| delimiters.contains(c)) {
            let mut parts: Vec<&str> = raw.split(|c| delimiters.contains(c)).collect();
            let tail = parts.pop().unwrap_or_default().to_owned();
            for piece in parts {
                self.push(piece);
            }
            self.shared.get().draft.set(tail);
        } else {
            self.shared.get().draft.set(raw);
        }
    }

    /// 检查给定文本经裁剪后此刻能否被添加（非空、未超上限、满足去重与自定义校验）
    pub fn can_push(self, raw: &str) -> bool {
        if self.is_disabled() {
            return false;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        let shared = self.shared.get();
        if shared.max_tags.is_some_and(|limit| shared.tags.with_untracked(Vec::len) >= limit) {
            return false;
        }
        if !shared.allow_duplicates && shared.tags.with_untracked(|list| list.iter().any(|t| t == trimmed)) {
            return false;
        }
        if let Some(validate) = &shared.validator
            && !validate(trimmed)
        {
            return false;
        }
        true
    }

    /// 添加一个标签（自动去除首尾空白并执行校验）；成功添加时返回 `true`
    pub fn push(self, raw: impl AsRef<str>) -> bool {
        let trimmed = raw.as_ref().trim();
        if !self.can_push(trimmed) {
            return false;
        }
        let mut next = self.shared.get().tags.get_untracked();
        next.push(trimmed.to_owned());
        self.shared.get().tags.set(next.clone());
        if let Some(cb) = &self.shared.get().on_change {
            cb(next);
        }
        true
    }

    /// 提交当前草稿为新标签并清空草稿；成功添加时返回 `true`
    pub fn commit_draft(self) -> bool {
        let current = self.shared.get().draft.get_untracked();
        if self.push(&current) {
            self.shared.get().draft.set(String::new());
            true
        } else {
            false
        }
    }

    /// 移除下标为 `index` 的标签；成功移除时返回 `true`
    pub fn remove_at(self, index: usize) -> bool {
        if self.is_disabled() {
            return false;
        }
        let mut next = self.shared.get().tags.get_untracked();
        if index >= next.len() {
            return false;
        }
        next.remove(index);
        self.shared.get().tags.set(next.clone());
        if let Some(cb) = &self.shared.get().on_change {
            cb(next);
        }
        true
    }

    /// 按文本移除第一个匹配的标签；成功移除时返回 `true`
    pub fn remove(self, label: &str) -> bool {
        let pos = self.shared.get().tags.with_untracked(|list| list.iter().position(|t| t == label));
        pos.is_some_and(|idx| self.remove_at(idx))
    }

    /// 移除最后一个标签；非空且移除成功时返回 `true`
    pub fn remove_last(self) -> bool {
        let len = self.shared.get().tags.with_untracked(Vec::len);
        len.checked_sub(1).is_some_and(|last| self.remove_at(last))
    }

    /// 清空全部标签
    pub fn clear(self) {
        if self.is_disabled() {
            return;
        }
        let shared = self.shared.get();
        if shared.tags.with_untracked(|v| !v.is_empty()) {
            shared.tags.set(Vec::new());
            if let Some(cb) = &shared.on_change {
                cb(Vec::new());
            }
        }
    }

    /// 是否禁用，响应式
    pub fn is_disabled(self) -> bool {
        read_flag(&self.shared.get().disabled)
    }

    /// 输入框焦点句柄
    pub fn focus_handle(self) -> FocusHandle {
        self.shared.get().focus
    }

    /// 处理输入框按键：回车提交草稿，草稿为空时退格删除最后一个标签
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        if e.composing || self.is_disabled() {
            return false;
        }
        if e.is("Enter") {
            let committed = self.commit_draft();
            return committed || !self.shared.get().draft.with_untracked(String::is_empty);
        }
        if e.is("Backspace") && self.shared.get().draft.with_untracked(String::is_empty) {
            return self.remove_last();
        }
        false
    }
}

/// 标签输入框，[`tag_input`] 建
pub struct TagInput {
    tags: Signal<Vec<String>>,
    placeholder: Option<String>,
    delimiters: String,
    allow_duplicates: bool,
    max_tags: Option<usize>,
    validator: Option<Validator>,
    disabled: Option<Prop<bool>>,
    on_change: Option<Rc<dyn Fn(Vec<String>)>>,
    root_style: Style,
    tag_style: Style,
    input_style: Style,
    tag_view: Option<TagViewFn>,
    view: Option<TagInputCustomView>,
    pub(crate) focus: Option<FocusHandle>,
    after: crate::ElementCalls,
}

/// 标签输入框：`tags` 绑定当前标签字符串列表；默认按回车或逗号（`,` / `，`）切分新增，自动去重。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// let tags = signal(vec!["Rust".to_owned(), "桌面".to_owned()]);
/// tag_input(tags).max_tags(8).placeholder("添加标签…");
/// ```
pub fn tag_input(tags: Signal<Vec<String>>) -> TagInput {
    TagInput {
        tags,
        placeholder: None,
        delimiters: ",，".into(),
        allow_duplicates: false,
        max_tags: None,
        validator: None,
        disabled: None,
        on_change: None,
        root_style: Style::new(),
        tag_style: Style::new(),
        input_style: Style::new(),
        tag_view: None,
        view: None,
        focus: None,
        after: Vec::new(),
    }
}

impl TagInput {
    /// 输入为空时的占位提示文字（默认读 [`crate::KitTexts::tag_placeholder`]）
    pub fn placeholder(mut self, text: impl Into<String>) -> Self {
        self.placeholder = Some(text.into());
        self
    }

    /// 触发自动切分提交的分隔符字符集（默认 `",，"`；设为空串则仅按回车提交）
    pub fn delimiters(mut self, chars: impl Into<String>) -> Self {
        self.delimiters = chars.into();
        self
    }

    /// 是否允许重复标签（默认 `false`）
    pub fn allow_duplicates(mut self, allow: bool) -> Self {
        self.allow_duplicates = allow;
        self
    }

    /// 最多允许多少个标签
    pub fn max_tags(mut self, limit: usize) -> Self {
        self.max_tags = Some(limit);
        self
    }

    /// 自定义标签校验函数（返回 `false` 时拒绝添加）
    pub fn validate(mut self, validator: impl Fn(&str) -> bool + 'static) -> Self {
        self.validator = Some(Rc::new(validator));
        self
    }

    /// 是否禁用
    pub fn disabled(mut self, disabled: impl IntoProp<bool>) -> Self {
        self.disabled = Some(disabled.into_prop());
        self
    }

    /// 标签列表增删时回调
    pub fn on_change(mut self, handler: impl Fn(Vec<String>) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    /// 覆写外框容器样式（聚焦/禁用等状态同步绑定到外框状态）
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = self.root_style.extend(style);
        self
    }

    /// 覆写单个标签胶囊样式
    pub fn tag_style(mut self, style: &Style) -> Self {
        self.tag_style = self.tag_style.extend(style);
        self
    }

    /// 覆写框内行内输入框样式
    pub fn input_style(mut self, style: &Style) -> Self {
        self.input_style = self.input_style.extend(style);
        self
    }

    /// 自定义单个标签胶囊的渲染（第 2 参数为移除回调）
    pub fn tag_view<V: View>(mut self, render: impl Fn(&str, Rc<dyn Fn()>) -> V + 'static) -> Self {
        self.tag_view = Some(Rc::new(move |label, remove| render(label, remove).into_element()));
        self
    }

    /// 完全替换默认界面：标签列表、草稿、校验与按键逻辑保留在 [`TagInputState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(TagInputState) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`
    pub fn build(self) -> Element {
        let TagInput { tags, placeholder, delimiters, allow_duplicates, max_tags, validator, disabled, on_change, root_style, tag_style, input_style, tag_view, view, focus, after } = self;
        let draft = signal(String::new());
        let state = TagInputState {
            shared: crate::Stored::new(TagInputShared { tags, draft, delimiters, allow_duplicates, max_tags, validator, disabled, on_change, focus: focus.unwrap_or_else(FocusHandle::new) }),
        };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }

        let placeholder_rc = Rc::new(placeholder);
        let focused = signal(false);
        let root_states = States::new().focused(move || focused.get()).disabled(move || state.is_disabled());

        let chips = row()
            .grow(1)
            .min_width(0)
            .wrap(true)
            .gap(4)
            .align(Align::Center)
            .each(
                move || state.tags().into_iter().enumerate().collect::<Vec<_>>(),
                |(idx, label)| (*idx, label.clone()),
                move |(idx, label)| {
                    let remove_cb: Rc<dyn Fn()> = Rc::new(move || {
                        state.remove_at(idx);
                    });
                    if let Some(render) = &tag_view {
                        return render(&label, remove_cb);
                    }
                    let label_for_a11y = label.clone();
                    row()
                        .style(&part::TAG.style())
                        .style(&tag_style)
                        .name(format!("tag_input:tag:{label}"))
                        .child(text(label.clone()).style(&part::TAG_LABEL.style()))
                        .child(
                            row()
                                .style(&part::TAG_REMOVE.style())
                                .name(format!("tag_input:remove:{label}"))
                                .focusable(move || !state.is_disabled())
                                .accessibility_role(Role::Button)
                                .accessibility_name(move || crate::texts::with_kit_texts(|t| t.format_remove_item(&label_for_a11y)))
                                .on_click(move |e: &ClickEvent| {
                                    remove_cb();
                                    e.stop_propagation();
                                })
                                .child(glyphs::close(9.0)),
                        )
                },
            )
            .child(
                text_field(state.draft_signal())
                    .style(&part::INPUT.style())
                    .style(&input_style)
                    .name("tag_input:input")
                    .focus_handle(state.focus_handle())
                    .disabled(move || state.is_disabled())
                    .placeholder(move || {
                        if !state.tags().is_empty() {
                            return String::new();
                        }
                        match placeholder_rc.as_ref() {
                            Some(p) => p.clone(),
                            None => crate::texts::with_kit_texts(|t| t.tag_placeholder.clone()),
                        }
                    })
                    .accessibility_name(|| crate::texts::with_kit_texts(|t| t.tag_placeholder.clone()))
                    .on_focus(move |on| focused.set(on))
                    .on_change(move |text: String| {
                        state.set_draft(text);
                    })
                    .on_key_down_capture(move |e: &KeyEvent| {
                        if state.handle_key(e) {
                            e.stop_propagation();
                        }
                    }),
            );

        let el = row()
            .style_with(&part::ROOT.style(), &root_states)
            .style_with(&root_style, &root_states)
            .name("tag_input")
            .accessibility_role(Role::Group)
            .on_click(move || {
                if !state.is_disabled() {
                    state.focus_handle().focus();
                }
            })
            .child(chips);
        crate::apply_after(el, after)
    }
}

impl View for TagInput {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] TagInput);
