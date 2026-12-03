//! 页面：标题、说明、右上角的动作、滚动的内容、底部的动作条。

use aureole::Prop;
use aureole::prelude::*;

use crate::{Banner, SelectionBar};
use crate::actions::Actions;
use crate::parts::page as part;

/// 一页，[`page`] 建。内容竖着排、间距由外观定；内容比窗口高时滚动，标题跟着滚，底部的动作条不动
pub struct Page {
    title: Prop<String>,
    note: Option<Prop<String>>,
    actions_top: Vec<Element>,
    children: Vec<Element>,
    actions: Option<Actions>,
    banners: Vec<Banner>,
    selection: Option<SelectionBar>,
}

/// 标题是 `title` 的一页（文字或者绑定）
pub fn page<S: Into<String> + 'static>(title: impl IntoProp<S>) -> Page {
    Page { title: crate::text_prop(title), note: None, actions_top: Vec::new(), children: Vec::new(), actions: None, banners: Vec::new(), selection: None }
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
        self.banners.push(banner);
        self
    }

    /// 加一块内容（分组、列表、标签页、任何元素）
    pub fn child(mut self, view: impl View) -> Self {
        self.children.push(view.into_element());
        self
    }

    /// 底部的动作条（保存、取消），不跟着内容滚
    pub fn actions(mut self, actions: Actions) -> Self {
        self.actions = Some(actions);
        self
    }

    /// 底部的批量动作（多选列表选了东西时才出现），在动作条上面
    pub fn selection(mut self, bar: SelectionBar) -> Self {
        self.selection = Some(bar);
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`、从 `shell(..).content(..)` 里返回
    pub fn build(self) -> Element {
        let Page { title, note, actions_top, children, actions, banners, selection } = self;
        let mut texts = column().gap(2).grow(1).min_width(0).child(text(title).style(&part::TITLE.style()).accessibility_role(Role::Heading));
        if let Some(note) = note {
            texts = texts.child(text(note).style(&part::NOTE.style()));
        }
        let header = actions_top.into_iter().fold(row().style(&part::HEADER.style()).window_drag_area(crate::window::is_full).child(texts), Element::child);
        let body = children.into_iter().fold(column().style(&part::BODY.style()).child(header), Element::child);
        let mut root = banners.into_iter().fold(column().style(&part::ROOT.style()), |root, b| root.child(b.build_in(part::BANNER.style()))).child(scroll_y(body).grow(1).min_height(0));
        if let Some(selection) = selection {
            root = root.child(selection);
        }
        if let Some(actions) = actions {
            root = root.child(actions);
        }
        root
    }
}

impl View for Page {
    fn into_element(self) -> Element {
        self.build()
    }
}
