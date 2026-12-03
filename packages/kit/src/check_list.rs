//! 多选列表：每行前面一个勾选框，选中的放在一个信号里；下面的批量动作用 [`selection_bar`]。

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::Hash;
use std::rc::Rc;

use aureole::on_cleanup;
use aureole::prelude::*;

use crate::ButtonVariant;
use crate::cursor::{Cursor, is_space, step};
use crate::list::ListRow;
use crate::parts::{self, check_list as part};
use crate::{SharedText, glyphs};

/// 多选列表，[`check_list`] 建
pub struct CheckList<T: 'static, K: 'static> {
    items: Rc<dyn Fn() -> Vec<T>>,
    key: Rc<dyn Fn(&T) -> K>,
    row: Rc<dyn Fn(T) -> ListRow>,
    checked: Signal<Vec<K>>,
    all: Option<SharedText>,
    empty: Option<Rc<dyn Fn() -> Element>>,
}

/// 多选列表：`items`、`key`、`row` 同 [`crate::list`]，选中的行的键放在 `checked` 里。
///
/// - 指针：点勾选框加选或者取消；点一行只选它，主修饰键（Command、Ctrl）加选或者取消，Shift 从上次点的选到这里。
/// - 键盘（整个列表是一个 Tab 停靠点）：↑ ↓、Home、End 走到哪选到哪，加 Shift 选一段，加主修饰键只走不选；空格切换这一行，
///   主修饰键 + A 全选，Esc 全不选。
/// - 行上设了 [`ListRow::on_click`] 时，双击、回车调用它（打开）。
///
/// 筛掉了、看不见的行留在 `checked` 里；删了的由应用从 `checked` 里去掉。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// let files = signal(vec!["报告.pdf", "照片.png"]);
/// let checked = signal(Vec::<&str>::new());
/// page("文件")
///     .child(check_list(move || files.get(), |f| *f, checked, |f| list_row(f)).select_all("全部文件"))
///     .selection(selection_bar(checked).danger("删除", move || {
///         files.update(|all| all.retain(|f| !checked.with_untracked(|c| c.contains(f))));
///         checked.set(Vec::new());
///     }));
/// ```
pub fn check_list<T, K>(items: impl Fn() -> Vec<T> + 'static, key: impl Fn(&T) -> K + 'static, checked: Signal<Vec<K>>, row: impl Fn(T) -> ListRow + 'static) -> CheckList<T, K>
where
    T: 'static,
    K: Clone + Eq + Hash + 'static,
{
    CheckList { items: Rc::new(items), key: Rc::new(key), row: Rc::new(row), checked, all: None, empty: None }
}

impl<T: 'static, K: Clone + Eq + Hash + 'static> CheckList<T, K> {
    /// 顶上加一行总的勾选框，字是 `label`：全选、全不选，选了一部分时是半选
    pub fn select_all<S: Into<String> + 'static>(mut self, label: impl IntoProp<S>) -> Self {
        self.all = Some(crate::shared_text(label));
        self
    }

    /// 没有条目时显示的（一般是 [`crate::empty`]）
    pub fn empty<V: View>(mut self, view: impl Fn() -> V + 'static) -> Self {
        self.empty = Some(Rc::new(move || view().into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let CheckList { items, key, row, checked, all, empty } = self;
        let keys = {
            let (items, key) = (items.clone(), key.clone());
            memo(move || items().iter().map(|t| key(t)).collect::<Vec<K>>())
        };
        let choice = Rc::new(Choice { keys, checked, cursor: Cursor::new(), anchor: RefCell::new(None), open: RefCell::default() });
        let body = move || {
            let (items, key, row) = (items.clone(), key.clone(), row.clone());
            let (on_row, on_key, first) = (choice.clone(), choice.clone(), choice.clone());
            let of = key.clone();
            let rows = column().style(&part::ROWS.style()).accessibility_role(Role::ListBox).each(move || items(), move |t| of(t), move |t| on_row.row(key(&t), row(t)));
            let rows = choice.cursor.container(rows, move || first.first()).on_key_down(move |e: &KeyEvent| {
                if on_key.handle(e) {
                    e.stop_propagation();
                }
            });
            let el = column().style(&parts::list::ROOT.style());
            match all.clone() {
                Some(label) => el.child(select_all(&choice, label)).child(rows),
                None => el.child(rows),
            }
        };
        let el = column().child_when(move || keys.with(|k| !k.is_empty()), body);
        match empty {
            Some(empty) => el.child_when(move || keys.with(Vec::is_empty), move || empty()),
            None => el,
        }
    }
}

impl<T: 'static, K: Clone + Eq + Hash + 'static> View for CheckList<T, K> {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 总的勾选框那一行
fn select_all<K: Clone + Eq + Hash + 'static>(choice: &Rc<Choice<K>>, label: SharedText) -> Element {
    let (keys, checked) = (choice.keys, choice.checked);
    let count = memo(move || keys.with(|keys| checked.with(|c| keys.iter().filter(|k| c.contains(k)).count())));
    let full = move || count.get() == keys.with(Vec::len);
    let on = signal(false);
    Effect::new(move || on.set(full()));
    let choice = choice.clone();
    row().style(&part::HEADER.style()).child(
        checkbox(on)
            .label(move || label())
            .indeterminate(move || count.get() > 0 && !full())
            .on_change(move |all: bool| if all { choice.all() } else { choice.none() })
            .name("check_list:all"),
    )
}

/// 选中的逻辑：行、键盘的处理器共用
struct Choice<K: 'static> {
    /// 此刻显示的行，按顺序
    keys: Memo<Vec<K>>,
    checked: Signal<Vec<K>>,
    cursor: Cursor<K>,
    /// Shift 选一段时固定的那一头
    anchor: RefCell<Option<K>>,
    /// 挂着的行的打开处理器
    open: RefCell<HashMap<K, Rc<dyn Fn()>>>,
}

impl<K: Clone + Eq + Hash + 'static> Choice<K> {
    fn index(&self, key: &K) -> Option<usize> {
        self.keys.with_untracked(|keys| keys.iter().position(|k| k == key))
    }

    /// 键盘走进来时先停在第一个选中的行，没有时是第一行
    fn first(&self) -> Option<K> {
        self.keys.with_untracked(|keys| self.checked.with_untracked(|c| keys.iter().find(|k| c.contains(k)).or(keys.first()).cloned()))
    }

    /// 看不见的行（筛掉的）照旧，看得见的全选上
    fn all(&self) {
        let keys = self.keys.get_untracked();
        self.checked.update(|c| c.extend(keys.into_iter().filter(|k| !c.contains(k)).collect::<Vec<_>>()));
    }

    /// 看不见的行照旧，看得见的全不选
    fn none(&self) {
        self.keys.with_untracked(|keys| self.checked.update(|c| c.retain(|k| !keys.contains(k))));
    }

    fn toggle(&self, key: K) {
        *self.anchor.borrow_mut() = Some(key.clone());
        self.checked.update(|c| match c.iter().position(|k| *k == key) {
            Some(at) => {
                c.remove(at);
            }
            None => c.push(key),
        });
    }

    /// 只选这一行；`extend` 时选从固定的一头到这一行的一段
    fn choose(&self, key: K, extend: bool) {
        let anchor = self.anchor.borrow().clone().filter(|_| extend).and_then(|a| self.index(&a));
        match (anchor, self.index(&key)) {
            (Some(a), Some(b)) => {
                let span = self.keys.with_untracked(|keys| keys[a.min(b)..=a.max(b)].to_vec());
                self.checked.set(span);
            }
            _ => {
                *self.anchor.borrow_mut() = Some(key.clone());
                self.checked.set(vec![key]);
            }
        }
    }

    fn open(&self, key: &K) -> bool {
        let open = self.open.borrow().get(key).cloned();
        if let Some(open) = &open {
            open();
        }
        open.is_some()
    }

    /// 按键：处理了返回 `true`
    fn handle(&self, e: &KeyEvent) -> bool {
        // 行里的按钮有焦点时按键是它的
        if !untracked(|| self.cursor.focus.is_focused()) || e.modifiers.has_alt() {
            return false;
        }
        let at = self.cursor.at.get_untracked();
        if e.is("CmdOrCtrl+A") {
            self.all();
        } else if e.is("Escape") {
            if self.checked.with_untracked(Vec::is_empty) {
                return false;
            }
            self.none();
        } else if e.is("Enter") {
            return at.is_some_and(|key| self.open(&key));
        } else if is_space(e) {
            let Some(key) = at else { return false };
            self.cursor.keyboard.set(true);
            self.toggle(key);
        } else {
            let from = at.and_then(|key| self.index(&key));
            let Some(to) = step(e, from, self.keys.with_untracked(Vec::len)) else { return false };
            let key = self.keys.with_untracked(|keys| keys[to].clone());
            self.cursor.at.set(Some(key.clone()));
            self.cursor.keyboard.set(true);
            // 主修饰键：只走，不改选中（走到别的行再按空格）
            if !e.has_primary_modifier() {
                self.choose(key, e.modifiers.has_shift());
            }
        }
        true
    }

    /// 一行：前面加勾选框，点它选
    fn row(self: &Rc<Self>, key: K, row: ListRow) -> Element {
        let is_checked = {
            let (checked, key) = (self.checked, key.clone());
            memo(move || checked.with(|c| c.contains(&key)))
        };
        let box_states = States::new().checked(is_checked);
        let toggle = {
            let (this, key) = (self.clone(), key.clone());
            move |e: &ClickEvent| {
                this.cursor.point(key.clone());
                this.toggle(key.clone());
                e.stop_propagation();
            }
        };
        let tick = row_box(&box_states).on_click(toggle);
        let (el, open) = row.frame(Some(tick));
        if let Some(open) = open {
            let this = self.clone();
            self.open.borrow_mut().insert(key.clone(), open);
            let key = key.clone();
            on_cleanup(move || {
                this.open.borrow_mut().remove(&key);
            });
        }
        let (el, here) = self.cursor.row(el, key.clone());
        let this = self.clone();
        el.style_with(&part::ROW.style(), &States::new().selected(is_checked).focused(here)).accessibility_role(Role::ListBoxOption).accessibility_selected(is_checked).on_click(
            move |e: &ClickEvent| {
                this.cursor.point(key.clone());
                if e.modifiers.intersects(aureole::conventions().primary_modifier) {
                    this.toggle(key.clone());
                } else {
                    this.choose(key.clone(), e.modifiers.has_shift());
                }
                if e.clicks == 2 {
                    this.open(&key);
                }
            },
        )
    }
}

/// 行前面的勾选框：样子和框架的勾选框一样，点的地方比方框大一圈
fn row_box(states: &States) -> Element {
    let mark = row().style_with(&aureole::parts::checkbox::MARK.style(), states).child(glyphs::check());
    row().style(&part::CHECK.style()).name("check_list:check").child(row().style_with(&aureole::parts::checkbox::BOX.style(), states).child(mark))
}

/// 选中以后的批量动作，[`selection_bar`] 建：选了东西时从底下升起来，说选了几项，右边是按钮
pub struct SelectionBar {
    count: Rc<dyn Fn() -> usize>,
    clear: Rc<dyn Fn()>,
    actions: Vec<Action>,
}

struct Action {
    label: String,
    danger: bool,
    on_click: Rc<dyn Fn()>,
}

/// `checked` 里有东西时显示的动作条。放在 [`crate::Page::selection`] 里就在页面底部，不跟着内容滚
pub fn selection_bar<K: 'static>(checked: Signal<Vec<K>>) -> SelectionBar {
    SelectionBar { count: Rc::new(move || checked.with(Vec::len)), clear: Rc::new(move || checked.update(Vec::clear)), actions: Vec::new() }
}

impl SelectionBar {
    /// 一个动作：选了哪些从绑定的信号里读
    pub fn action(mut self, label: impl Into<String>, on_click: impl Fn() + 'static) -> Self {
        self.actions.push(Action { label: label.into(), danger: false, on_click: Rc::new(on_click) });
        self
    }

    /// 危险的动作（删除、移除）
    pub fn danger(mut self, label: impl Into<String>, on_click: impl Fn() + 'static) -> Self {
        self.actions.push(Action { label: label.into(), danger: true, on_click: Rc::new(on_click) });
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let SelectionBar { count, clear, actions } = self;
        let shown = count.clone();
        column().child_when(move || shown() > 0, move || {
            let (count, clear) = (count.clone(), clear.clone());
            let mut bar = row()
                .style(&parts::actions::ROOT.style())
                .name("selection_bar")
                .child(text(move || format!("已选 {} 项", count())).style(&part::COUNT.style()).accessibility_live(Live::Polite))
                .child(button("取消选择").name("selection_bar:clear").on_click(move || clear()))
                .child(rect().grow(1));
            for Action { label, danger, on_click } in &actions {
                let on_click = on_click.clone();
                let b = button(label.clone()).name(format!("selection_bar:{label}")).on_click(move || on_click());
                bar = bar.child(if *danger { b.danger() } else { b });
            }
            crate::motion::enter(column().child(rect().style(&parts::actions::LINE.style())).child(bar), 12.0, 1.0, 160)
        })
    }
}

impl View for SelectionBar {
    fn into_element(self) -> Element {
        self.build()
    }
}
