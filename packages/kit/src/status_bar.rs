//! 底部状态栏：专业桌面应用窗口底部的细长信息条（左放分支、同步状态，右放编码、行列号、缩放）。
//! 可直接传给 [`crate::Shell::status_bar`] 贴在窗口最底边，也可以单独放在任意页面底部。

use aureole::prelude::*;
use aureole::theme::palette;
use aureole::{IntoHandler, IntoProp, Prop};

use crate::Tone;
use crate::parts::status_bar as part;

enum BarEntry {
    Item(Box<Element>),
    Separator,
}

/// 底部状态栏，[`status_bar`] 建
#[derive(Default)]
pub struct StatusBar {
    leading: Vec<BarEntry>,
    trailing: Vec<BarEntry>,
    translucent: bool,
    bar_style: Style,
    group_style: Style,
    item_style: Style,
    line_style: Style,
    separator_style: Style,
    after: crate::ElementCalls,
}

/// 空的底部状态栏（默认实底；调用 `.translucent(true)` 透出系统窗口材质，与透明侧栏和顶栏统一）
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// status_bar()
///     .translucent(true)
///     .leading(status_item("master").icon(icons::git_branch()))
///     .leading(status_item("已同步").dot(Tone::Success))
///     .trailing(status_item("UTF-8"));
/// ```
pub fn status_bar() -> StatusBar {
    StatusBar::default()
}

impl StatusBar {
    /// 是否透出系统窗口材质（`true` 系统材质，与透明侧栏、顶栏保持同一块材质底；`false` 实底）
    pub fn translucent(mut self, translucent: bool) -> Self {
        self.translucent = translucent;
        self
    }

    /// 靠左放一项（通常是 [`status_item`]，也可以是任意紧凑元素）
    pub fn leading(mut self, view: impl View) -> Self {
        self.leading.push(BarEntry::Item(Box::new(view.into_element())));
        self
    }

    /// 靠右放一项
    pub fn trailing(mut self, view: impl View) -> Self {
        self.trailing.push(BarEntry::Item(Box::new(view.into_element())));
        self
    }

    /// 左侧加一条细竖线分隔
    pub fn leading_separator(mut self) -> Self {
        self.leading.push(BarEntry::Separator);
        self
    }

    /// 右侧加一条细竖线分隔
    pub fn trailing_separator(mut self) -> Self {
        self.trailing.push(BarEntry::Separator);
        self
    }

    /// 覆写状态栏主条样式
    pub fn bar_style(mut self, style: &Style) -> Self {
        self.bar_style = self.bar_style.extend(style);
        self
    }

    /// 覆写左/右分组容器样式
    pub fn group_style(mut self, style: &Style) -> Self {
        self.group_style = self.group_style.extend(style);
        self
    }

    /// 覆写状态栏里每一项的样式
    pub fn item_style(mut self, style: &Style) -> Self {
        self.item_style = self.item_style.extend(style);
        self
    }

    /// 覆写状态栏顶部分隔线样式
    pub fn line_style(mut self, style: &Style) -> Self {
        self.line_style = self.line_style.extend(style);
        self
    }

    /// 覆写项间竖线分隔符样式
    pub fn separator_style(mut self, style: &Style) -> Self {
        self.separator_style = self.separator_style.extend(style);
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let StatusBar { leading, trailing, translucent, bar_style, group_style, item_style, line_style, separator_style, after } = self;
        let mount = |entries: Vec<BarEntry>| {
            entries.into_iter().fold(row().style(&part::GROUP.style()).style(&group_style), |r, entry| match entry {
                BarEntry::Item(el) => r.child((*el).style(&item_style)),
                BarEntry::Separator => r.child(rect().style(&part::SEPARATOR.style()).style(&separator_style)),
            })
        };
        let left = mount(leading);
        let right = mount(trailing);
        // 窄的窗口（手机竖着）放不下时横着滑；放得下时内容行撑满视口，右边一组照旧靠右
        let handle = ScrollHandle::new();
        let content = row().style(&part::CONTENT.style()).min_width(move || px(handle.viewport_size()[0])).child(left).child(rect().grow(1)).child(right);
        let mut bar = row()
            .style(&part::ROOT.style())
            .name("status_bar")
            .accessibility_role(Role::Status)
            .child(scroll_x(content).scroll_handle(handle).grow(1).min_width(0));
        let line_part = if translucent {
            bar = bar.style(&part::TRANSLUCENT.style());
            &part::TRANSLUCENT_LINE
        } else {
            &part::LINE
        };
        let bar = bar.style(&bar_style);
        let bar_with_safe = column()
            .shrink(0)
            .background(move || {
                let s = aureole::safe_area();
                if !translucent && (s.bottom > 0.0 || s.left > 0.0 || s.right > 0.0) { palette().background } else { Color::TRANSPARENT }
            })
            .padding_left(move || aureole::safe_area().left)
            .padding_right(move || aureole::safe_area().right)
            .padding_bottom(move || aureole::safe_area().bottom)
            .child(bar);
        let el = column().shrink(0).child(rect().style(&line_part.style()).style(&line_style)).child(bar_with_safe);
        after.into_iter().fold(el, |el, f| f(el))
    }
}

impl View for StatusBar {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] StatusBar);

/// 状态栏里的一小项，[`status_item`] 建：支持文字、小图标、状态圆点、点击以及挂菜单/气泡面板
pub struct StatusItem {
    label: Prop<String>,
    icon: Option<Element>,
    dot: Option<Prop<Tone>>,
    on_click: Option<Box<dyn FnOnce(Element) -> Element>>,
    interactive: bool,
    icon_style: Style,
    dot_style: Style,
    label_style: Style,
    after: crate::ElementCalls,
}

/// 状态栏里的一小项（文字支持静态字符串或响应式信号/闭包）
pub fn status_item<S: Into<String> + 'static>(label: impl IntoProp<S>) -> StatusItem {
    StatusItem {
        label: crate::text_prop(label),
        icon: None,
        dot: None,
        on_click: None,
        interactive: false,
        icon_style: Style::new(),
        dot_style: Style::new(),
        label_style: Style::new(),
        after: Vec::new(),
    }
}

impl StatusItem {
    /// 前面放一个小图标（自动缩为 12 像素）
    pub fn icon(mut self, view: impl View) -> Self {
        self.icon = Some(view.into_element().size(12, 12).shrink(0));
        self
    }

    /// 前面放一个彩色状态圆点（按 [`Tone`] 着色，支持响应式信号/闭包）
    pub fn dot(mut self, tone: impl IntoProp<Tone>) -> Self {
        self.dot = Some(tone.into_prop());
        self
    }

    /// 点击回调（兼容无参与 `&ClickEvent` 处理器，与 [`ElementMethods::on_click`] 一致；设了回调或挂了菜单/气泡面板时悬停高亮）
    pub fn on_click<M>(mut self, handler: impl IntoHandler<ClickEvent, M> + 'static) -> Self {
        self.on_click = Some(Box::new(move |el| el.on_click(handler)));
        self
    }

    /// 覆写前置图标样式
    pub fn icon_style(mut self, style: &Style) -> Self {
        self.icon_style = self.icon_style.extend(style);
        self
    }

    /// 覆写状态圆点样式
    pub fn dot_style(mut self, style: &Style) -> Self {
        self.dot_style = self.dot_style.extend(style);
        self
    }

    /// 覆写标签文字样式
    pub fn label_style(mut self, style: &Style) -> Self {
        self.label_style = self.label_style.extend(style);
        self
    }

    /// 挂上菜单、气泡面板等交互浮层时标记为可交互，使悬停高亮与纯展示项区分开
    pub(crate) fn mark_interactive(mut self) -> Self {
        self.interactive = true;
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let StatusItem { label, icon, dot, on_click, interactive, icon_style, dot_style, label_style, after } = self;
        let mut el = row().style(&part::ITEM.style());
        if let Some(tone_prop) = dot {
            let dot_el = match tone_prop {
                Prop::Static(t) => rect().size(7, 7).radius(3.5).shrink(0).background(move || t.solid(&palette()).0),
                Prop::Dynamic(f) => rect().size(7, 7).radius(3.5).shrink(0).background(move || f().solid(&palette()).0),
            };
            el = el.child(dot_el.style(&dot_style));
        }
        if let Some(ic) = icon {
            el = el.child(ic.style(&icon_style));
        }
        el = el.child(text(label).style(&label_style));
        if let Some(attach) = on_click {
            el = attach(el.style(&part::INTERACTIVE.style()).focusable(true).accessibility_role(Role::Button));
        } else if interactive {
            el = el.style(&part::INTERACTIVE.style()).focusable(true);
        }
        crate::apply_after(el, after)
    }
}

impl View for StatusItem {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] StatusItem);
