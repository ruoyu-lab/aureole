//! 页面：标题、说明、右上角的动作、滚动的内容、底部的动作条。

use aureole::Prop;
use aureole::prelude::*;

use crate::{Banner, SelectionBar};
use crate::actions::Actions;
use crate::parts::page as part;

// 可选装饰只在 build 时构造。页面的调用方不需要实例化所有横幅和操作栏的析构代码。
type BarBuilder = Box<dyn FnOnce() -> Element>;
type BannerBuilder = Box<dyn FnOnce(Style) -> Element>;

/// 一页，[`page`] 建。内容竖着排、间距由外观定；内容比窗口高时滚动，标题跟着滚，底部的动作条不动
pub struct Page {
    title: Prop<String>,
    note: Option<Prop<String>>,
    actions_top: Vec<Element>,
    children: Vec<Element>,
    actions: Option<BarBuilder>,
    banners: Vec<BannerBuilder>,
    selection: Option<BarBuilder>,
    header_style: Style,
    title_style: Style,
    note_style: Style,
    body_style: Style,
    banner_style: Style,
    after: crate::ElementCalls,
}

/// 标题是 `title` 的一页（文字或者绑定）
pub fn page<S: Into<String> + 'static>(title: impl IntoProp<S>) -> Page {
    Page {
        title: crate::text_prop(title),
        note: None,
        actions_top: Vec::new(),
        children: Vec::new(),
        actions: None,
        banners: Vec::new(),
        selection: None,
        header_style: Style::new(),
        title_style: Style::new(),
        note_style: Style::new(),
        body_style: Style::new(),
        banner_style: Style::new(),
        after: Vec::new(),
    }
}

impl Page {
    /// 标题下面的一行说明
    pub fn note<S: Into<String> + 'static>(mut self, note: impl IntoProp<S>) -> Self {
        self.note = Some(crate::text_prop(note));
        self
    }

    /// 右上角的动作（新建、筛选……），可以加几个，按加的顺序排
    pub fn action(mut self, view: impl View) -> Self {
        self.actions_top.push(view.into_element());
        self
    }

    /// 贴在页面顶上的提示横幅，不跟着内容滚。可以加几条，关掉的不占地方
    pub fn banner(mut self, banner: Banner) -> Self {
        self.banners.push(Box::new(move |style| banner.build_in(style)));
        self
    }

    /// 加一块内容（分组、列表、标签页、任何元素）
    pub fn child(mut self, view: impl View) -> Self {
        self.children.push(view.into_element());
        self
    }

    /// 底部的动作条（保存、取消），不跟着内容滚
    pub fn actions(mut self, actions: Actions) -> Self {
        self.actions = Some(Box::new(move || actions.into_element()));
        self
    }

    /// 底部的批量动作（多选列表选了东西时才出现），在动作条上面
    pub fn selection(mut self, bar: SelectionBar) -> Self {
        self.selection = Some(Box::new(move || bar.into_element()));
        self
    }

    /// 覆写页面头部区域样式
    pub fn header_style(mut self, style: &Style) -> Self {
        self.header_style = self.header_style.extend(style);
        self
    }

    /// 覆写页面主标题样式
    pub fn title_style(mut self, style: &Style) -> Self {
        self.title_style = self.title_style.extend(style);
        self
    }

    /// 覆写页面副标题说明样式
    pub fn note_style(mut self, style: &Style) -> Self {
        self.note_style = self.note_style.extend(style);
        self
    }

    /// 覆写滚动主体区域样式
    pub fn body_style(mut self, style: &Style) -> Self {
        self.body_style = self.body_style.extend(style);
        self
    }

    /// 覆写顶部提示横幅外框样式
    pub fn banner_style(mut self, style: &Style) -> Self {
        self.banner_style = self.banner_style.extend(style);
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`、从 `shell(..).content(..)` 里返回
    pub fn build(self) -> Element {
        let Page { title, note, actions_top, children, actions, banners, selection, header_style, title_style, note_style, body_style, banner_style, after } = self;
        let mut texts = column()
            .gap(2)
            .grow(1)
            .min_width(0)
            .max_width(pct(100))
            .child(text(title).style(&part::TITLE.style()).style(&title_style).name("page:title").accessibility_role(Role::Heading));
        if let Some(note) = note {
            texts = texts.child(text(note).style(&part::NOTE.style()).style(&note_style));
        }
        let mut header = row().style(&part::HEADER.style()).style(&header_style).window_drag_area(crate::window::is_full).child(texts);
        if !actions_top.is_empty() {
            let m = aureole::theme::metrics();
            let actions_row = actions_top.into_iter().fold(
                row().gap(part::header_gap(&m)).gap_y(8).wrap(true).align(Align::Center).shrink(0).max_width(pct(100)),
                Element::child,
            );
            header = header.child(actions_row);
        }
        let body = children.into_iter().fold(column().style(&part::BODY.style()).style(&body_style).child(header), Element::child);
        let banner_frame = part::BANNER.style().extend(&banner_style);
        let mut root = banners.into_iter().fold(column().style(&part::ROOT.style()), |root, b| root.child(b(banner_frame.clone()))).child(scroll_y(body).grow(1).min_height(0));
        if let Some(selection) = selection {
            root = root.child(selection());
        }
        if let Some(actions) = actions {
            root = root.child(actions());
        }
        crate::apply_after(root, after)
    }
}

impl View for Page {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Page);
