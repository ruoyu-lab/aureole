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
    compact: bool,
    /// 元素的方法，建好元素时用上
    after: crate::ElementCalls,
}

/// 只有图标的按钮：`label` 是悬停时的提示，也是辅助技术念的名字
pub fn icon_button(icon: impl View, label: impl Into<String>) -> IconButton {
    IconButton { icon: icon.into_element(), label: label.into(), on: None, compact: false, after: Vec::new() }
}

/// 能开能关的图标按钮（收藏、置顶、静音）：点一下切换 `on`，开着时图标是强调色、铺强调色的淡底。
/// `label` 是开着时的意思（"收藏"），提示和辅助技术念它，开没开另外报告
pub fn icon_toggle(icon: impl View, label: impl Into<String>, on: Signal<bool>) -> IconButton {
    IconButton { on: Some(on), ..icon_button(icon, label) }
}

impl IconButton {
    /// 小一号：按钮 26、图标 14。窗口顶上的标题栏里自动是小的（见 [`crate::top_bar`]）
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`
    pub fn build(self) -> Element {
        use crate::parts::icon_button as part;
        let IconButton { icon, label, on, compact, after } = self;
        let mut el = row().style(&part::ROOT.style());
        if compact {
            el = el.style(&part::COMPACT.style());
        }
        let mut el = el
            .focusable(true)
            .accessibility_role(Role::Button)
            .accessibility_name(label.clone())
            .tooltip(label)
            // 在能点的一行里时，点它不连带点到那一行
            .on_click(|e: &ClickEvent| e.stop_propagation())
            .child(if compact { row().style(&part::COMPACT_ICON.style()).child(icon) } else { icon });
        if let Some(on) = on {
            el = el
                .style_with(&part::TOGGLE.style(), &States::new().checked(on))
                .accessibility_checked(move || Toggled::from(on.get()))
                .on_click(move || on.update(|on| *on = !*on));
        }
        after.into_iter().fold(el, |el, f| f(el))
    }
}

impl ElementMethods for IconButton {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for IconButton {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 工具栏，[`toolbar`] 建：一排按钮、搜索框，竖线分组，`spacer` 把后面的推到右边
#[derive(Default)]
pub struct Toolbar {
    children: Vec<Element>,
}

/// 空的工具栏
pub fn toolbar() -> Toolbar {
    Toolbar::default()
}

impl Toolbar {
    /// 加一样（图标按钮、按钮、搜索框、任何元素）
    pub fn child(mut self, view: impl View) -> Self {
        self.children.push(view.into_element());
        self
    }

    /// 一条竖线，把前后分成两组
    pub fn separator(mut self) -> Self {
        self.children.push(rect().style(&parts::toolbar::SEPARATOR.style()));
        self
    }

    /// 占满剩下的地方：后面的靠右
    pub fn spacer(mut self) -> Self {
        self.children.push(rect().grow(1));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        self.children.into_iter().fold(row().style(&parts::toolbar::ROOT.style()).accessibility_role(Role::Toolbar), Element::child)
    }
}

impl View for Toolbar {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 搜索框，[`search_field`] 建：左边放大镜，有字时右边一个清除按钮，Esc 清空
pub struct SearchField {
    value: Signal<String>,
    placeholder: String,
    on_submit: Option<Rc<dyn Fn(String)>>,
}

/// 内容绑定到 `value` 的搜索框，占位文字是"搜索"
pub fn search_field(value: Signal<String>) -> SearchField {
    SearchField { value, placeholder: "搜索".into(), on_submit: None }
}

impl SearchField {
    /// 空着时的提示
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// 按回车：拿到输入的字（打字时就筛的，直接读绑定的信号就行）
    pub fn on_submit(mut self, handler: impl Fn(String) + 'static) -> Self {
        self.on_submit = Some(Rc::new(handler));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let SearchField { value, placeholder, on_submit } = self;
        let focus = FocusHandle::new();
        let states = States::new().focused(move || focus.is_focused());
        let mut input = text_field(value)
            .style(&parts::search::INPUT.style())
            .placeholder(placeholder.clone())
            .accessibility_name(placeholder)
            .focus_handle(focus)
            .on_key_down(move |e: &KeyEvent| {
                // Esc：有字时清空，没字时让它接着传（关浮层这类）
                if e.is("Escape") && !value.with_untracked(String::is_empty) {
                    value.set(String::new());
                    e.stop_propagation();
                }
            });
        if let Some(submit) = on_submit {
            input = input.on_submit(move |text: String| submit(text));
        }
        row()
            .style_with(&parts::search::ROOT.style(), &states)
            .child(row().style(&parts::search::ICON.style()).child(crate::glyphs::search(14.0)))
            .child(input)
            .child_when(move || !value.with(String::is_empty), move || {
                row()
                    .style(&parts::search::CLEAR.style())
                    .name("search:clear")
                    .accessibility_role(Role::Button)
                    .accessibility_name("清除")
                    .on_click(move || {
                        value.set(String::new());
                        focus.focus();
                    })
                    .child(crate::glyphs::close(12.0))
            })
    }
}

impl View for SearchField {
    fn into_element(self) -> Element {
        self.build()
    }
}
