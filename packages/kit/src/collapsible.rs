//! 折叠面板：点标题展开、收起一段内容，箭头跟着转。

use std::rc::Rc;

use aureole::prelude::*;

use crate::SharedText;
use crate::parts::collapsible as part;

struct CollapsibleShared {
    title: SharedText,
    note: Option<SharedText>,
    content: Rc<dyn Fn() -> Element>,
    on_change: Option<Rc<dyn Fn(bool)>>,
}

/// 折叠面板的无头状态（`Copy`）：持有展开状态、标题/说明、内容构造与切换通知；
/// 默认折叠面板界面也只调用这里的公开方法。通过 [`Collapsible::view`] 完全替换默认界面时可直接驱动交互
#[derive(Clone, Copy)]
pub struct CollapsibleState {
    open: Signal<bool>,
    shared: crate::Stored<CollapsibleShared>,
}

impl CollapsibleState {
    /// 当前是否展开，响应式
    pub fn is_open(self) -> bool {
        self.open.get()
    }

    /// 切换展开/收起状态并触发 `on_change`
    pub fn toggle(self) {
        self.set_open(!self.open.get_untracked());
    }

    /// 设为指定的展开状态；状态实际变化时触发 `on_change`
    pub fn set_open(self, open: bool) {
        if self.open.get_untracked() == open {
            return;
        }
        self.open.set(open);
        if let Some(cb) = &self.shared.get().on_change {
            cb(open);
        }
    }

    /// 标题文字，响应式
    pub fn title(self) -> String {
        (self.shared.get().title)()
    }

    /// 标题旁边的补充说明，响应式；未设时为 `None`
    pub fn note(self) -> Option<String> {
        self.shared.get().note.as_ref().map(|n| n())
    }

    /// 构建配置好的展开区内容元素
    pub fn content(self) -> Element {
        (self.shared.get().content)()
    }
}

type CollapsibleCustomView = Box<dyn FnOnce(CollapsibleState) -> Element>;

/// 折叠面板，[`collapsible`] 建
pub struct Collapsible {
    title: SharedText,
    note: Option<SharedText>,
    open: Option<Signal<bool>>,
    content: Option<Rc<dyn Fn() -> Element>>,
    on_change: Option<Rc<dyn Fn(bool)>>,
    header_style: Style,
    content_style: Style,
    arrow_style: Style,
    title_style: Style,
    note_style: Style,
    header_view: Option<Rc<dyn Fn(bool) -> Element>>,
    view: Option<CollapsibleCustomView>,
    after: crate::ElementCalls,
}

/// 标题是 `title` 的折叠面板，默认收着
pub fn collapsible<S: Into<String> + 'static>(title: impl IntoProp<S>) -> Collapsible {
    Collapsible {
        title: crate::shared_text(title),
        note: None,
        open: None,
        content: None,
        on_change: None,
        header_style: Style::new(),
        content_style: Style::new(),
        arrow_style: Style::new(),
        title_style: Style::new(),
        note_style: Style::new(),
        header_view: None,
        view: None,
        after: Vec::new(),
    }
}

impl Collapsible {
    /// 标题右边的说明（收着时也看得到：几项、摘要）
    pub fn note<S: Into<String> + 'static>(mut self, note: impl IntoProp<S>) -> Self {
        self.note = Some(crate::shared_text(note));
        self
    }

    /// 展开绑定到 `open`（代码里改它就展开、收起）
    pub fn open(mut self, open: Signal<bool>) -> Self {
        self.open = Some(open);
        self
    }

    /// 里面的内容：每次展开时调用、建一次，收起时连同里面的绑定、信号一起释放（要留住的值放在外面）
    pub fn content<V: View>(mut self, view: impl Fn() -> V + 'static) -> Self {
        self.content = Some(Rc::new(move || view().into_element()));
        self
    }

    /// 用户点击标题展开或收起时调用（代码直接改 `open` 信号时不触发）
    pub fn on_change(mut self, handler: impl Fn(bool) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    /// 覆写标题栏容器样式
    pub fn header_style(mut self, style: &Style) -> Self {
        self.header_style = self.header_style.extend(style);
        self
    }

    /// 覆写展开内容区容器样式
    pub fn content_style(mut self, style: &Style) -> Self {
        self.content_style = self.content_style.extend(style);
        self
    }

    /// 覆写左侧展开箭头容器样式
    pub fn arrow_style(mut self, style: &Style) -> Self {
        self.arrow_style = self.arrow_style.extend(style);
        self
    }

    /// 覆写标题文字样式
    pub fn title_style(mut self, style: &Style) -> Self {
        self.title_style = self.title_style.extend(style);
        self
    }

    /// 覆写右侧说明文字样式
    pub fn note_style(mut self, style: &Style) -> Self {
        self.note_style = self.note_style.extend(style);
        self
    }

    /// 自定义标题栏内部内容（替代默认的箭头与标题/说明，外层点击展开/收起、焦点与按钮无障碍仍保留）。
    /// 参数 `open` 表示当前是否展开
    pub fn header_view<V: View>(mut self, view: impl Fn(bool) -> V + 'static) -> Self {
        self.header_view = Some(Rc::new(move |open| view(open).into_element()));
        self
    }

    /// 完全替换默认界面：绑定的 `open`、`on_change` 与内容重建逻辑保留在 [`CollapsibleState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(CollapsibleState) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Collapsible { title, note, open, content, on_change, header_style, content_style, arrow_style, title_style, note_style, header_view, view, after } = self;
        let open = open.unwrap_or_else(|| signal(false));
        let has_note = note.is_some();
        let content = content.unwrap_or_else(|| Rc::new(column));
        let state = CollapsibleState { open, shared: crate::Stored::new(CollapsibleShared { title, note, content, on_change }) };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }
        let mut header = row()
            .style(&part::HEADER.style())
            .style(&header_style)
            .name("collapsible:header")
            .focusable(true)
            .accessibility_role(Role::Button)
            .accessibility_name(move || state.title())
            .accessibility_expanded(move || state.is_open())
            .on_click(move || state.toggle());
        if let Some(render) = header_view {
            header = header.child_keyed(move || state.is_open(), move |is_open| render(is_open));
        } else {
            header = header
                .child(
                    row()
                        .style(&part::CHEVRON.style())
                        .style(&arrow_style)
                        .rotation(move || deg(if state.is_open() { 90.0 } else { 0.0 }))
                        .transition(Property::Rotation, crate::motion::fade(160))
                        .child(crate::glyphs::chevron_right(12.0)),
                )
                .child(text(move || state.title()).style(&part::TITLE.style()).style(&title_style));
            if has_note {
                header = header.child(text(move || state.note().unwrap_or_default()).style(&part::NOTE.style()).style(&note_style));
            }
        }
        // 内容每次展开时建一次，淡入一点点
        let body = move || crate::motion::enter(column().style(&part::BODY.style()).style(&content_style).child(state.content()), -4.0, 1.0, 160);
        let el = column().style(&part::ROOT.style()).child(header).child_when(move || state.is_open(), body);
        crate::apply_after(el, after)
    }
}

impl View for Collapsible {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Collapsible);
