//! 列表、列表的一行、空状态。

use std::hash::Hash;
use std::rc::Rc;

use aureole::{Number, Prop, measured, virtual_list};
use aureole::prelude::*;

use crate::parts;

type RowsFn = Rc<dyn Fn(bool, Option<f32>, &Style, &Style) -> Element>;

/// 列表，[`list`] 建：表面色的一块，行之间一条细线；按键增量更新（加、删、换顺序只动变了的行）。
/// 数据较多时可调用 [`List::virtualized`] 启用虚拟滚动，仅挂载可视窗口内的行
pub struct List {
    rows: RowsFn,
    is_empty: Rc<dyn Fn() -> bool>,
    empty: Option<Rc<dyn Fn() -> Element>>,
    virtualized: bool,
    row_height: Option<f32>,
    list_style: Style,
    row_style: Style,
    after: crate::ElementCalls,
}

/// `items` 读出此刻的条目（读信号，跟着变），`key` 给每一条一个不变的键，`row` 建一行（一般是 [`list_row`]）
pub fn list<T, Key, V>(items: impl Fn() -> Vec<T> + 'static, key: impl Fn(&T) -> Key + 'static, row: impl Fn(T) -> V + 'static) -> List
where
    T: Clone + 'static,
    Key: Eq + Hash + 'static,
    V: View,
{
    let items = Rc::new(items);
    let (key, row) = (Rc::new(key), Rc::new(row));
    let all = items.clone();
    List {
        rows: Rc::new(move |virtualized, row_height, list_style, row_style| {
            let (items, key, row) = (items.clone(), key.clone(), row.clone());
            let row_style = row_style.clone();
            if virtualized {
                let m = aureole::theme::metrics();
                let default_h = (44.0 + ((m.control_height - 26.0) / 8.0).clamp(0.0, 1.0) * 12.0).round();
                let list_view = match row_height {
                    Some(h) => virtual_list(move || items(), move |t| key(t), h, move |t| row(t).into_element().min_height(0).height(h).style(&row_style)),
                    None => virtual_list(move || items(), move |t| key(t), measured().estimate(default_h), move |t| row(t).into_element().style(&row_style)),
                };
                list_view
                    .style(&parts::list::ROOT.style())
                    .style(list_style)
                    .accessibility_role(Role::List)
                    .grow(1)
                    .min_height(0)
            } else {
                column()
                    .style(&parts::list::ROOT.style())
                    .style(list_style)
                    .accessibility_role(Role::List)
                    .each(move || items(), move |t| key(t), move |t| row(t).into_element().style(&row_style))
            }
        }),
        is_empty: Rc::new(move || all().is_empty()),
        empty: None,
        virtualized: false,
        row_height: None,
        list_style: Style::new(),
        row_style: Style::new(),
        after: Vec::new(),
    }
}

impl List {
    /// 没有条目时显示的（一般是 [`empty`]）
    pub fn empty<V: View>(mut self, view: impl Fn() -> V + 'static) -> Self {
        self.empty = Some(Rc::new(move || view().into_element()));
        self
    }

    /// 是否占满父容器高度并启用虚拟滚动（`true` 时仅挂载可视窗口内的行，适合数千条大列表；`false` 为默认，跟随页面自然高度）
    pub fn virtualized(mut self, virtualized: bool) -> Self {
        self.virtualized = virtualized;
        self
    }

    /// 指定虚拟滚动时的固定行高（逻辑像素）；不设时在 `virtualized(true)` 下自动按内容实测行高
    pub fn row_height(mut self, height: impl Number) -> Self {
        self.row_height = Some(height.to_f32().max(1.0));
        self
    }

    /// 覆写列表卡片外框样式
    pub fn list_style(mut self, style: &Style) -> Self {
        self.list_style = self.list_style.extend(style);
        self
    }

    /// 覆写每一行的样式
    pub fn row_style(mut self, style: &Style) -> Self {
        self.row_style = self.row_style.extend(style);
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let List { rows, is_empty, empty, virtualized, row_height, list_style, row_style, after } = self;
        let has = is_empty.clone();
        let mut el = column().child_when(move || !has(), move || rows(virtualized, row_height, &list_style, &row_style));
        if virtualized {
            el = el.grow(1).min_height(0);
        }
        let el = match empty {
            Some(empty) => el.child_when(move || is_empty(), move || empty()),
            None => el,
        };
        crate::apply_after(el, after)
    }
}

impl View for List {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] List);

/// 列表的一行，[`list_row`] 建：左边图标，中间标题和说明，右边的东西
pub struct ListRow {
    title: crate::SharedText,
    /// 左边的东西，`true` 时套图标的方块
    leading: Option<(Element, bool)>,
    note: Option<crate::SharedText>,
    trailing: Vec<Element>,
    on_click: Option<Rc<dyn Fn()>>,
    leading_style: Style,
    title_style: Style,
    note_style: Style,
    trailing_style: Style,
    /// 元素的方法，建好元素时用上
    after: crate::ElementCalls,
}

/// 标题是 `title` 的一行
pub fn list_row<S: Into<String> + 'static>(title: impl IntoProp<S>) -> ListRow {
    ListRow {
        title: crate::shared_text(title),
        leading: None,
        note: None,
        trailing: Vec::new(),
        on_click: None,
        leading_style: Style::new(),
        title_style: Style::new(),
        note_style: Style::new(),
        trailing_style: Style::new(),
        after: Vec::new(),
    }
}

impl ListRow {
    /// 左边的图标（任何元素），放在强调色淡底的方块里
    pub fn leading(mut self, view: impl View) -> Self {
        self.leading = Some((view.into_element(), true));
        self
    }

    /// 左边原样放的东西（头像、缩略图），不套图标的方块
    pub fn media(mut self, view: impl View) -> Self {
        self.leading = Some((view.into_element(), false));
        self
    }

    /// 标题下面的一行说明
    pub fn note<S: Into<String> + 'static>(mut self, note: impl IntoProp<S>) -> Self {
        self.note = Some(crate::shared_text(note));
        self
    }

    /// 右边的东西（时间、数量、按钮），可以加几个
    pub fn trailing(mut self, view: impl View) -> Self {
        self.trailing.push(view.into_element());
        self
    }

    /// 点这一行（也能用键盘：Tab 走到，回车、空格）。在多选列表里点是选中，双击、回车才调用它（见 [`crate::check_list`]）
    pub fn on_click(mut self, handler: impl Fn() + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    /// 覆写左侧图标底块样式
    pub fn leading_style(mut self, style: &Style) -> Self {
        self.leading_style = self.leading_style.extend(style);
        self
    }

    /// 覆写行标题文字样式
    pub fn title_style(mut self, style: &Style) -> Self {
        self.title_style = self.title_style.extend(style);
        self
    }

    /// 覆写行说明文字样式
    pub fn note_style(mut self, style: &Style) -> Self {
        self.note_style = self.note_style.extend(style);
        self
    }

    /// 覆写右侧附加区样式
    pub fn trailing_style(mut self, style: &Style) -> Self {
        self.trailing_style = self.trailing_style.extend(style);
        self
    }

    /// 建成元素。元素的方法（`.name(..)`、`.context_menu(..)`）直接接在后面用，一般不用调用它
    pub fn build(self) -> Element {
        let (el, on_click) = self.frame(None);
        match on_click {
            // 回车、空格由核心在有焦点、能点的元素上合成点击
            Some(f) => el.focusable(true).accessibility_role(Role::Button).on_click(move || f()),
            None => el.accessibility_role(Role::ListItem),
        }
    }

    /// 这一行的样子和内容，最前面放 `before`（勾选框、拖动的把手）；点了做什么交给外面的列表
    pub(crate) fn frame(self, before: Option<Element>) -> (Element, Option<Rc<dyn Fn()>>) {
        let ListRow { title, leading, note, trailing, on_click, leading_style, title_style, note_style, trailing_style, after } = self;
        let name = title.clone();
        let mut el = row().style(&parts::list::ROW.style()).accessibility_name(move || name());
        if let Some(before) = before {
            el = el.child(before);
        }
        match leading {
            Some((icon, true)) => el = el.child(row().style(&parts::list::LEADING.style()).style(&leading_style).child(icon)),
            Some((media, false)) => el = el.child(row().shrink(0).style(&leading_style).child(media)),
            None => {}
        }
        let mut texts = column().style(&parts::list::TEXTS.style()).child(text(move || title()).style(&parts::list::TITLE.style()).style(&title_style));
        if let Some(note) = note {
            let desc = note.clone();
            el = el.accessibility_description(move || desc());
            texts = texts.child(text(move || note()).style(&parts::list::NOTE.style()).style(&note_style));
        }
        el = el.child(texts);
        if !trailing.is_empty() {
            el = el.child(trailing.into_iter().fold(row().style(&parts::list::TRAILING.style()).style(&trailing_style), Element::child));
        }
        (after.into_iter().fold(el, |el, f| f(el)), on_click)
    }
}

element_methods!([] ListRow);

impl View for ListRow {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 空状态，[`empty`] 建：列表、页面里还什么都没有时，说一句为什么、能做什么
pub struct Empty {
    title: Prop<String>,
    icon: Option<Element>,
    note: Option<Prop<String>>,
    action: Option<Element>,
    icon_style: Style,
    title_style: Style,
    note_style: Style,
    action_style: Style,
    after: crate::ElementCalls,
}

/// 标题是 `title` 的空状态
pub fn empty<S: Into<String> + 'static>(title: impl IntoProp<S>) -> Empty {
    Empty {
        title: crate::text_prop(title),
        icon: None,
        note: None,
        action: None,
        icon_style: Style::new(),
        title_style: Style::new(),
        note_style: Style::new(),
        action_style: Style::new(),
        after: Vec::new(),
    }
}

impl Empty {
    /// 上面的图标，放在中性底的圆里
    pub fn icon(mut self, view: impl View) -> Self {
        self.icon = Some(view.into_element());
        self
    }

    /// 标题下面的说明
    pub fn note<S: Into<String> + 'static>(mut self, note: impl IntoProp<S>) -> Self {
        self.note = Some(crate::text_prop(note));
        self
    }

    /// 下面的按钮
    pub fn action(mut self, view: impl View) -> Self {
        self.action = Some(view.into_element());
        self
    }

    /// 覆写图标圆底样式
    pub fn icon_style(mut self, style: &Style) -> Self {
        self.icon_style = self.icon_style.extend(style);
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

    /// 覆写底部动作区样式
    pub fn action_style(mut self, style: &Style) -> Self {
        self.action_style = self.action_style.extend(style);
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Empty { title, icon, note, action, icon_style, title_style, note_style, action_style, after } = self;
        let mut el = column().style(&parts::empty::ROOT.style()).name("empty");
        if let Some(icon) = icon {
            el = el.child(row().style(&parts::empty::ICON.style()).style(&icon_style).child(icon));
        }
        el = el.child(text(title).style(&parts::empty::TITLE.style()).style(&title_style));
        if let Some(note) = note {
            el = el.child(text(note).style(&parts::empty::NOTE.style()).style(&note_style));
        }
        if let Some(action) = action {
            el = el.child(row().style(&parts::empty::ACTION.style()).style(&action_style).child(action));
        }
        crate::apply_after(el, after)
    }
}

impl View for Empty {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Empty);
