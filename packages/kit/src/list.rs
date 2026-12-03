//! 列表、列表的一行、空状态。

use std::hash::Hash;
use std::rc::Rc;

use aureole::Prop;
use aureole::prelude::*;

use crate::parts;

/// 列表，[`list`] 建：表面色的一块，行之间一条细线；按键增量更新（加、删、换顺序只动变了的行）
pub struct List {
    rows: Rc<dyn Fn() -> Element>,
    is_empty: Rc<dyn Fn() -> bool>,
    empty: Option<Rc<dyn Fn() -> Element>>,
}

/// `items` 读出此刻的条目（读信号，跟着变），`key` 给每一条一个不变的键，`row` 建一行（一般是 [`list_row`]）
pub fn list<T, Key, V>(items: impl Fn() -> Vec<T> + 'static, key: impl Fn(&T) -> Key + 'static, row: impl Fn(T) -> V + 'static) -> List
where
    T: 'static,
    Key: Eq + Hash + 'static,
    V: View,
{
    let items = Rc::new(items);
    let (key, row) = (Rc::new(key), Rc::new(row));
    let all = items.clone();
    List {
        rows: Rc::new(move || {
            let (items, key, row) = (items.clone(), key.clone(), row.clone());
            column().style(&parts::list::ROOT.style()).accessibility_role(Role::List).each(move || items(), move |t| key(t), move |t| row(t))
        }),
        is_empty: Rc::new(move || all().is_empty()),
        empty: None,
    }
}

impl List {
    /// 没有条目时显示的（一般是 [`empty`]）
    pub fn empty<V: View>(mut self, view: impl Fn() -> V + 'static) -> Self {
        self.empty = Some(Rc::new(move || view().into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let List { rows, is_empty, empty } = self;
        let has = is_empty.clone();
        let el = column().child_when(move || !has(), move || rows());
        match empty {
            Some(empty) => el.child_when(move || is_empty(), move || empty()),
            None => el,
        }
    }
}

impl View for List {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 列表的一行，[`list_row`] 建：左边图标，中间标题和说明，右边的东西
pub struct ListRow {
    title: crate::SharedText,
    /// 左边的东西，`true` 时套图标的方块
    leading: Option<(Element, bool)>,
    note: Option<Prop<String>>,
    trailing: Vec<Element>,
    on_click: Option<Rc<dyn Fn()>>,
    /// 元素的方法，建好元素时用上
    after: crate::ElementCalls,
}

/// 标题是 `title` 的一行
pub fn list_row<S: Into<String> + 'static>(title: impl IntoProp<S>) -> ListRow {
    ListRow { title: crate::shared_text(title), leading: None, note: None, trailing: Vec::new(), on_click: None, after: Vec::new() }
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
        self.note = Some(crate::text_prop(note));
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
        let ListRow { title, leading, note, trailing, on_click, after } = self;
        let name = title.clone();
        let mut el = row().style(&parts::list::ROW.style()).accessibility_name(move || name());
        if let Some(before) = before {
            el = el.child(before);
        }
        match leading {
            Some((icon, true)) => el = el.child(row().style(&parts::list::LEADING.style()).child(icon)),
            Some((media, false)) => el = el.child(row().shrink(0).child(media)),
            None => {}
        }
        let mut texts = column().style(&parts::list::TEXTS.style()).child(text(move || title()).style(&parts::list::TITLE.style()));
        if let Some(note) = note {
            texts = texts.child(text(note).style(&parts::list::NOTE.style()));
        }
        el = el.child(texts);
        if !trailing.is_empty() {
            el = el.child(trailing.into_iter().fold(row().style(&parts::list::TRAILING.style()), Element::child));
        }
        (after.into_iter().fold(el, |el, f| f(el)), on_click)
    }
}

impl ElementMethods for ListRow {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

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
}

/// 标题是 `title` 的空状态
pub fn empty<S: Into<String> + 'static>(title: impl IntoProp<S>) -> Empty {
    Empty { title: crate::text_prop(title), icon: None, note: None, action: None }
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

    /// 建成元素
    pub fn build(self) -> Element {
        let Empty { title, icon, note, action } = self;
        let mut el = column().style(&parts::empty::ROOT.style()).name("empty");
        if let Some(icon) = icon {
            el = el.child(row().style(&parts::empty::ICON.style()).child(icon));
        }
        el = el.child(text(title).style(&parts::empty::TITLE.style()));
        if let Some(note) = note {
            el = el.child(text(note).style(&parts::empty::NOTE.style()));
        }
        if let Some(action) = action {
            el = el.child(row().style(&parts::empty::ACTION.style()).child(action));
        }
        el
    }
}

impl View for Empty {
    fn into_element(self) -> Element {
        self.build()
    }
}
