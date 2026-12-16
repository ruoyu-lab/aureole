//! 图标按钮（按下的、能开能关的）、工具栏、搜索框。

use std::rc::Rc;

use aureole::Toggled;
use aureole::prelude::*;

use crate::parts;

/// 只有图标的按钮，[`icon_button`]、[`icon_toggle`] 建。接着用元素的方法：`.on_click(..)`、`.disabled(..)`、`.menu(..)`
pub struct IconButton {
    icon: Element,
    label: String,
    on: Option<Signal<bool>>,
    on_change: Option<Rc<dyn Fn(bool)>>,
    compact: bool,
    icon_style: Style,
    /// 元素的方法，建好元素时用上
    after: crate::ElementCalls,
}

/// 只有图标的按钮：`label` 是悬停时的提示，也是辅助技术念的名字
pub fn icon_button(icon: impl View, label: impl Into<String>) -> IconButton {
    IconButton { icon: icon.into_element(), label: label.into(), on: None, on_change: None, compact: false, icon_style: Style::new(), after: Vec::new() }
}

/// 能开能关的图标按钮（收藏、置顶、静音）：点一下切换 `on`，开着时图标是强调色、铺强调色的淡底。
/// `label` 是开着时的意思（"收藏"），提示和辅助技术念它，开没开另外报告
pub fn icon_toggle(icon: impl View, label: impl Into<String>, on: Signal<bool>) -> IconButton {
    IconButton { on: Some(on), ..icon_button(icon, label) }
}

impl IconButton {
    /// 是否使用小一号尺寸（`true` 时按钮 26、图标 16，大号时同步放大到 28/18；窗口顶上的标题栏里自动开启）
    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    /// 开关型图标按钮（[`icon_toggle`]）被用户点击切换时调用，参数是切换后的新状态（代码直接改信号时不触发）
    pub fn on_change(mut self, handler: impl Fn(bool) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    /// 覆写内部图标样式
    pub fn icon_style(mut self, style: &Style) -> Self {
        self.icon_style = self.icon_style.extend(style);
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`
    pub fn build(self) -> Element {
        use crate::parts::icon_button as part;
        let IconButton { icon, label, on, on_change, compact, icon_style, after } = self;
        let m = aureole::theme::metrics();
        let visual_size = if compact { part::small_size(&m) } else { m.control_height };
        let icon = if compact { icon.style(&part::COMPACT_ICON.style()) } else { icon };
        let mut visual = row().style(&part::ROOT.style());
        if compact {
            visual = visual.style(&part::COMPACT.style());
        }
        if let Some(on) = on {
            visual = visual.style_with(&part::TOGGLE.style(), &States::new().checked(on));
        }
        let visual = visual.child(icon.style(&icon_style));
        // 触摸设备上保持视觉尺寸不变，同时用透明外框加负外边距把可点热区撑到至少 44×44 逻辑像素
        let mut el = if crate::mobile::is_touch() && visual_size < crate::mobile::TOUCH_TARGET {
            crate::mobile::touch_hit_box(visual, visual_size, visual_size)
        } else {
            visual
        };
        el = el
            .focusable(true)
            .accessibility_role(Role::Button)
            .accessibility_name(label.clone())
            .tooltip(label)
            // 在能点的一行里时，点它不连带点到那一行
            .on_click(|e: &ClickEvent| e.stop_propagation());
        if let Some(on) = on {
            el = el
                .accessibility_checked(move || Toggled::from(on.get()))
                .on_click(move || {
                    let next = !on.get_untracked();
                    on.set(next);
                    if let Some(cb) = &on_change {
                        cb(next);
                    }
                });
        }
        crate::apply_after(el, after)
    }
}

element_methods!([] IconButton);

impl View for IconButton {
    fn into_element(self) -> Element {
        self.build()
    }
}

enum ToolbarItem {
    Child(Box<Element>),
    Separator,
    Spacer,
}

/// 工具栏，[`toolbar`] 建：一排按钮、搜索框，竖线分组，`spacer` 把后面的推到右边
#[derive(Default)]
pub struct Toolbar {
    children: Vec<ToolbarItem>,
    separator_style: Style,
    after: crate::ElementCalls,
}

/// 空的工具栏
pub fn toolbar() -> Toolbar {
    Toolbar::default()
}

impl Toolbar {
    /// 加一样（图标按钮、按钮、搜索框、任何元素）
    pub fn child(mut self, view: impl View) -> Self {
        self.children.push(ToolbarItem::Child(Box::new(view.into_element())));
        self
    }

    /// 一条竖线，把前后分成两组
    pub fn separator(mut self) -> Self {
        self.children.push(ToolbarItem::Separator);
        self
    }

    /// 占满剩下的地方：后面的靠右
    pub fn spacer(mut self) -> Self {
        self.children.push(ToolbarItem::Spacer);
        self
    }

    /// 覆写竖线分隔符样式
    pub fn separator_style(mut self, style: &Style) -> Self {
        self.separator_style = self.separator_style.extend(style);
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Toolbar { children, separator_style, after } = self;
        let el = children.into_iter().fold(row().style(&parts::toolbar::ROOT.style()).accessibility_role(Role::Toolbar), |r, item| match item {
            ToolbarItem::Child(child) => r.child(*child),
            ToolbarItem::Separator => r.child(rect().style(&parts::toolbar::SEPARATOR.style()).style(&separator_style)),
            ToolbarItem::Spacer => r.child(rect().grow(1)),
        });
        crate::apply_after(el, after)
    }
}

impl View for Toolbar {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Toolbar);

struct SearchShared {
    placeholder: Option<String>,
    on_submit: Option<Rc<dyn Fn(String)>>,
}

/// 搜索框的无头状态（`Copy`）：持有搜索词信号、焦点句柄、清空/提交与 Esc 键清空逻辑；
/// 默认搜索框界面也只调用这里的公开方法。通过 [`SearchField::view`] 完全替换默认界面时可直接驱动交互
#[derive(Clone, Copy)]
pub struct SearchState {
    value: Signal<String>,
    focus: FocusHandle,
    shared: crate::Stored<SearchShared>,
}

impl SearchState {
    /// 当前搜索词，响应式
    pub fn value(self) -> String {
        self.value.get()
    }

    /// 绑定的原始信号（便于直接传给自定义 `text_field(state.signal())`）
    pub fn signal(self) -> Signal<String> {
        self.value
    }

    /// 写入新的搜索词
    pub fn set_value(self, value: impl Into<String>) {
        self.value.set(value.into());
    }

    /// 占位提示文字，响应式（未显式设置时读 [`crate::kit_texts`]）
    pub fn placeholder(self) -> String {
        self.shared.get().placeholder.clone().unwrap_or_else(|| crate::texts::with_kit_texts(|t| t.search.clone()))
    }

    /// 内部输入框对应的焦点句柄
    pub fn focus_handle(self) -> FocusHandle {
        self.focus
    }

    /// 输入框当前是否有焦点，响应式
    pub fn is_focused(self) -> bool {
        self.focus.is_focused()
    }

    /// 当前搜索词是否为空，响应式
    pub fn is_empty(self) -> bool {
        self.value.with(String::is_empty)
    }

    /// 清空搜索词并把焦点还给输入框
    pub fn clear(self) {
        self.value.set(String::new());
        self.focus.focus();
    }

    /// 触发配置好的 `on_submit` 回调（传入当前搜索词）
    pub fn submit(self) {
        if let Some(cb) = &self.shared.get().on_submit {
            cb(self.value.get_untracked());
        }
    }

    /// 处理按键：非空时按 Esc 清空并返回 `true`，为空时放行返回 `false`
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        if e.is("Escape") && !self.value.with_untracked(String::is_empty) {
            self.value.set(String::new());
            true
        } else {
            false
        }
    }
}

type SearchCustomView = Box<dyn FnOnce(SearchState) -> Element>;

/// 搜索框，[`search_field`] 建：左边放大镜，有字时右边一个清除按钮，Esc 清空
pub struct SearchField {
    value: Signal<String>,
    placeholder: Option<String>,
    on_submit: Option<Rc<dyn Fn(String)>>,
    icon_style: Style,
    input_style: Style,
    clear_style: Style,
    view: Option<SearchCustomView>,
    after: crate::ElementCalls,
}

/// 内容绑定到 `value` 的搜索框，占位文字默认读 [`crate::kit_texts`]
pub fn search_field(value: Signal<String>) -> SearchField {
    SearchField {
        value,
        placeholder: None,
        on_submit: None,
        icon_style: Style::new(),
        input_style: Style::new(),
        clear_style: Style::new(),
        view: None,
        after: Vec::new(),
    }
}

impl SearchField {
    /// 空着时的提示
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    /// 按回车：拿到输入的字（打字时就筛的，直接读绑定的信号就行）
    pub fn on_submit(mut self, handler: impl Fn(String) + 'static) -> Self {
        self.on_submit = Some(Rc::new(handler));
        self
    }

    /// 覆写左侧放大镜图标容器样式
    pub fn icon_style(mut self, style: &Style) -> Self {
        self.icon_style = self.icon_style.extend(style);
        self
    }

    /// 覆写内部文本输入框样式
    pub fn input_style(mut self, style: &Style) -> Self {
        self.input_style = self.input_style.extend(style);
        self
    }

    /// 覆写右侧清除按钮样式
    pub fn clear_style(mut self, style: &Style) -> Self {
        self.clear_style = self.clear_style.extend(style);
        self
    }

    /// 完全替换默认界面：绑定的搜索词信号、焦点、清除与 Esc 键清空逻辑保留在 [`SearchState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(SearchState) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let SearchField { value, placeholder, on_submit, icon_style, input_style, clear_style, view, after } = self;
        let state = SearchState { value, focus: FocusHandle::new(), shared: crate::Stored::new(SearchShared { placeholder, on_submit }) };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }
        let states = States::new().focused(move || state.is_focused());
        let input = text_field(state.signal())
            .style(&parts::search::INPUT.style())
            .style(&input_style)
            .placeholder(move || state.placeholder())
            .accessibility_name(move || state.placeholder())
            .focus_handle(state.focus_handle())
            .on_key_down(move |e: &KeyEvent| {
                if state.handle_key(e) {
                    e.stop_propagation();
                }
            })
            .on_submit(move |_: String| state.submit());
        let el = row()
            .style_with(&parts::search::ROOT.style(), &states)
            .child(row().style(&parts::search::ICON.style()).style(&icon_style).child(crate::glyphs::search(14.0)))
            .child(input)
            .child_when(move || !state.is_empty(), move || {
                row()
                    .style(&parts::search::CLEAR.style())
                    .style(&clear_style)
                    .name("search:clear")
                    .focusable(true)
                    .accessibility_role(Role::Button)
                    .accessibility_name(|| crate::texts::with_kit_texts(|t| t.clear.clone()))
                    .on_click(move || state.clear())
                    .child(crate::glyphs::close(12.0))
            });
        crate::apply_after(el, after)
    }
}

impl View for SearchField {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] SearchField);
