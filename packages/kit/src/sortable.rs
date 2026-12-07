//! 能拖动排序的列表：按住一行拖到别的位置，别的行让开；键盘也能移动。

use std::hash::Hash;
use std::rc::Rc;

use aureole::prelude::*;

use crate::list::ListRow;
use crate::parts::sortable as part;

/// 能拖动排序的列表，[`sortable`] 建
pub struct Sortable<T: 'static, K: 'static> {
    items: Signal<Vec<T>>,
    key: Rc<dyn Fn(&T) -> K>,
    row: Rc<dyn Fn(T) -> ListRow>,
    on_reorder: Option<Box<dyn Fn(usize, usize)>>,
    row_style: Style,
    grip_style: Style,
    after: crate::ElementCalls,
}

/// 能拖动排序的列表：`items` 的每一条用 `row` 建一行，前面自动加上拖动的把手；放下时直接改 `items` 的顺序。
///
/// 键盘：Tab 走到一行，↑ ↓ 换行，Alt（Option）+ ↑ ↓ 移动它；拖到一半按 Esc 放回原处。在滚动的页面里拖到边上会自动滚。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// let steps = signal(vec!["写草稿", "改一遍", "发出去"]);
/// sortable(steps, |s| *s, |s| list_row(s)).on_reorder(|from, to| println!("{from} → {to}"));
/// ```
pub fn sortable<T, K>(items: Signal<Vec<T>>, key: impl Fn(&T) -> K + 'static, row: impl Fn(T) -> ListRow + 'static) -> Sortable<T, K>
where
    T: Clone + 'static,
    K: Clone + Eq + Hash + 'static,
{
    Sortable { items, key: Rc::new(key), row: Rc::new(row), on_reorder: None, row_style: Style::new(), grip_style: Style::new(), after: Vec::new() }
}

impl<T: Clone + 'static, K: Clone + Eq + Hash + 'static> Sortable<T, K> {
    /// 用户换了顺序：第几行移到了第几行（从 0 起），这时 `items` 已经改好了（保存顺序在这里做）
    pub fn on_reorder(mut self, handler: impl Fn(usize, usize) + 'static) -> Self {
        self.on_reorder = Some(Box::new(handler));
        self
    }

    /// 覆写每一行样式（支持 `selected` 表示拖拽中状态）
    pub fn row_style(mut self, style: &Style) -> Self {
        self.row_style = self.row_style.extend(style);
        self
    }

    /// 覆写左侧拖拽把手样式
    pub fn grip_style(mut self, style: &Style) -> Self {
        self.grip_style = self.grip_style.extend(style);
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Sortable { items, key, row: view, on_reorder, row_style, grip_style, after } = self;
        let dragged = signal(None::<K>);
        let of = key.clone();
        let mut list = reorderable(items, move |t: &T| key(t), move |t: T| {
            let k = of(&t);
            let (el, on_click) = view(t).frame(Some(row().style(&part::GRIP.style()).style(&grip_style).child(crate::glyphs::grip(16.0))));
            let row_states = States::new().selected(move || dragged.with(|d| d.as_ref() == Some(&k)));
            let el = el.style_with(&part::ROW.style(), &row_states).style_with(&row_style, &row_states);
            match on_click {
                Some(f) => el.focusable(true).accessibility_role(Role::Button).on_click(move || f()),
                None => el.accessibility_role(Role::ListItem),
            }
        })
        .gap(1.0)
        .report_dragging(dragged);
        if let Some(f) = on_reorder {
            list = list.on_reorder(f);
        }
        crate::apply_after(list.build().style(&part::ROOT.style()), after)
    }
}

impl<T: Clone + 'static, K: Clone + Eq + Hash + 'static> View for Sortable<T, K> {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([T: 'static, K: 'static] Sortable<T, K>);
