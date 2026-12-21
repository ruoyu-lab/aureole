//! 多选列表：每行前面一个勾选框，选中的放在一个信号里；下面的批量动作用 [`selection_bar`]。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{Number, Toggled, measured, on_cleanup, virtual_list};

use crate::ButtonVariant;
use crate::cursor::{Cursor, is_space, step};
use crate::list::ListRow;
use crate::parts::{self, check_list as part};
use crate::{SharedText, glyphs};

/// 多选列表的无头状态（`Copy`）：管理可见键列表、勾选集合、单/多/范围选择、键盘游标与回车/双击打开逻辑；
/// 默认多选列表界面也只调用这里的公开方法。通过 [`CheckList::view`] 完全替换默认界面时可直接驱动交互
pub struct CheckListState<K: 'static> {
    shared: crate::Stored<Choice<K>>,
}

impl<K: 'static> Clone for CheckListState<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K: 'static> Copy for CheckListState<K> {}

impl<K: Clone + Eq + Hash + 'static> CheckListState<K> {
    /// 此刻可见的键列表（按顺序），响应式
    pub fn visible_keys(self) -> Vec<K> {
        self.shared.get().keys.get()
    }

    /// 此刻所有被勾选的键（含当前被筛选隐藏的项），响应式
    pub fn checked(self) -> Vec<K> {
        self.shared.get().checked.get()
    }

    /// 指定键是否被勾选（$O(1)$ 哈希索引），响应式
    pub fn is_checked(self, key: &K) -> bool {
        self.shared.get().checked_set.with(|s| s.contains(key))
    }

    /// 当前键盘/指针游标所在的键，响应式
    pub fn cursor(self) -> Option<K> {
        self.shared.get().cursor.at.get()
    }

    /// 是否应当在指定键上显示键盘焦点高亮框，响应式
    pub fn is_keyboard_cursor(self, key: &K) -> bool {
        let cur = self.shared.get().cursor;
        cur.at.with(|at| at.as_ref() == Some(key)) && cur.keyboard.get()
    }

    /// 列表容器的焦点句柄
    pub fn focus_handle(self) -> FocusHandle {
        self.shared.get().cursor.focus
    }

    /// 顶部全选框此刻的三态（[`Toggled::False`] 全未选、[`Toggled::Mixed`] 部分选、[`Toggled::True`] 全部可见项已选），响应式
    pub fn all_state(self) -> Toggled {
        let shared = self.shared.get();
        let (total, selected) = shared.keys.with(|keys| {
            let total = keys.len();
            let selected = shared.checked_set.with(|c| keys.iter().filter(|k| c.contains(k)).count());
            (total, selected)
        });
        if total == 0 || selected == 0 {
            Toggled::False
        } else if selected == total {
            Toggled::True
        } else {
            Toggled::Mixed
        }
    }

    /// 配置的全选行标题文字，响应式；未调用 `.select_all(..)` 时为 `None`
    pub fn select_all_label(self) -> Option<String> {
        self.shared.get().all_label.as_ref().map(|label| label())
    }

    /// 切换单一项的勾选状态并触发 `on_change`
    pub fn toggle(self, key: K) {
        self.shared.get().toggle(key);
    }

    /// 选中单一项；`extend` 为 `true`（Shift 点击/方向键）时从锚点连续选到 `key`
    pub fn choose(self, key: K, extend: bool) {
        self.shared.get().choose(key, extend);
    }

    /// 指针点击某一行时把焦点移到列表容器并更新游标位置（不显示键盘框）
    pub fn point(self, key: K) {
        self.shared.get().cursor.point(key);
    }

    /// 选中所有当前可见项（保留已选中的隐藏项）并触发 `on_change`
    pub fn select_all_visible(self) {
        self.shared.get().all();
    }

    /// 取消选中所有当前可见项（保留已选中的隐藏项）并触发 `on_change`
    pub fn clear_visible(self) {
        self.shared.get().none();
    }

    /// 触发指定键对应的打开处理器（回车、双击）；已注册时返回 `true`
    pub fn open_item(self, key: &K) -> bool {
        self.shared.get().open(key)
    }

    /// 在当前作用域内为某一行登记打开处理器（随作用域卸载自动移除）
    pub fn register_open(self, key: K, handler: impl Fn() + 'static) {
        let shared = self.shared.get();
        shared.open.borrow_mut().insert(key.clone(), Rc::new(handler));
        on_cleanup(move || {
            shared.open.borrow_mut().remove(&key);
        });
    }

    /// 处理键盘导航与快捷键（↑↓、Home/End、Shift 范围选、主修饰键只移动、空格切换、Cmd/Ctrl+A 全选、Esc 清空、Enter 打开）；消费按键时返回 `true`
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        self.shared.get().handle(e)
    }

    /// 把外层列表容器接入焦点句柄、首次键盘聚焦定位与按键处理
    pub fn attach_container(self, el: Element) -> Element {
        let shared = self.shared.get();
        let first_shared = shared.clone();
        shared
            .cursor
            .container(el, move || first_shared.first())
            .on_key_down(move |e: &KeyEvent| {
                if self.handle_key(e) {
                    e.stop_propagation();
                }
            })
    }

    /// 把单行接入键盘游标自动滚入视口与无障碍当前激活标记
    pub fn attach_row(self, el: Element, key: K) -> Element {
        let (el, _) = self.shared.get().cursor.row(el, key);
        el
    }
}

type CheckListCustomView<K> = Box<dyn FnOnce(CheckListState<K>) -> Element>;

/// 多选列表，[`check_list`] 建
pub struct CheckList<T: 'static, K: 'static> {
    items: Rc<dyn Fn() -> Vec<T>>,
    key: Rc<dyn Fn(&T) -> K>,
    row: Rc<dyn Fn(T) -> ListRow>,
    checked: Signal<Vec<K>>,
    all: Option<SharedText>,
    empty: Option<Rc<dyn Fn() -> Element>>,
    virtualized: bool,
    row_height: Option<f32>,
    on_change: Option<Rc<dyn Fn(Vec<K>)>>,
    list_style: Style,
    header_style: Style,
    row_style: Style,
    check_style: Style,
    view: Option<CheckListCustomView<K>>,
    after: crate::ElementCalls,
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
    T: Clone + 'static,
    K: Clone + Eq + Hash + 'static,
{
    CheckList {
        items: Rc::new(items),
        key: Rc::new(key),
        row: Rc::new(row),
        checked,
        all: None,
        empty: None,
        virtualized: false,
        row_height: None,
        on_change: None,
        list_style: Style::new(),
        header_style: Style::new(),
        row_style: Style::new(),
        check_style: Style::new(),
        view: None,
        after: Vec::new(),
    }
}

impl<T: Clone + 'static, K: Clone + Eq + Hash + 'static> CheckList<T, K> {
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

    /// 是否占满父容器高度并启用虚拟滚动（`true` 时仅挂载可视窗口内的行，适合数千条多选列表；`false` 为默认，跟随页面自然高度）
    pub fn virtualized(mut self, virtualized: bool) -> Self {
        self.virtualized = virtualized;
        self
    }

    /// 指定虚拟滚动时的固定行高（逻辑像素）；不设时在 `virtualized(true)` 下自动按内容实测行高
    pub fn row_height(mut self, height: impl Number) -> Self {
        self.row_height = Some(height.to_f32().max(1.0));
        self
    }

    /// 用户勾选、取消、全选或清空选中项时调用（代码直接改 `checked` 信号时不触发）
    pub fn on_change(mut self, handler: impl Fn(Vec<K>) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    /// 覆写列表卡片外框样式
    pub fn list_style(mut self, style: &Style) -> Self {
        self.list_style = self.list_style.extend(style);
        self
    }

    /// 覆写顶部全选栏样式
    pub fn header_style(mut self, style: &Style) -> Self {
        self.header_style = self.header_style.extend(style);
        self
    }

    /// 覆写每一行样式（支持 `selected` / `focused` 状态）
    pub fn row_style(mut self, style: &Style) -> Self {
        self.row_style = self.row_style.extend(style);
        self
    }

    /// 覆写行前勾选框热区容器样式
    pub fn check_style(mut self, style: &Style) -> Self {
        self.check_style = self.check_style.extend(style);
        self
    }

    /// 完全替换默认界面：可见键集合、单/多/范围选择、键盘游标与 `on_change` 保留在 [`CheckListState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(CheckListState<K>) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let CheckList { items, key, row, checked, all, empty, virtualized, row_height, on_change, list_style, header_style, row_style, check_style, view, after } = self;
        let keys = {
            let (items, key) = (items.clone(), key.clone());
            memo(move || items().iter().map(|t| key(t)).collect::<Vec<K>>())
        };
        let checked_set = memo(move || Rc::new(checked.with(|c| c.iter().cloned().collect::<HashSet<K>>())));
        let has_all = all.is_some();
        let state = CheckListState {
            shared: crate::Stored::new(Choice {
                keys,
                checked,
                checked_set,
                cursor: Cursor::new(),
                anchor: RefCell::new(None),
                all_label: all,
                on_change,
                open: RefCell::default(),
            }),
        };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }
        let body = move || {
            let (items, key, row) = (items.clone(), key.clone(), row.clone());
            let of = key.clone();
            let row_style = row_style.clone();
            let check_style = check_style.clone();
            let rows = if virtualized {
                let m = aureole::theme::metrics();
                let default_h = (44.0 + ((m.control_height - 26.0) / 8.0).clamp(0.0, 1.0) * 12.0).round();
                let scroll = ScrollHandle::new();
                let mounted = Rc::new(RefCell::new(HashSet::<K>::new()));
                let mounted_for_effect = Rc::clone(&mounted);
                Effect::new(move || {
                    let Some(at) = state.cursor() else { return };
                    if !state.is_keyboard_cursor(&at) {
                        return;
                    }
                    let Some(idx) = state.shared.get().index(&at) else { return };
                    if let Some(h) = row_height {
                        untracked(|| {
                            let (top, offset, viewport) = (idx as f32 * h, scroll.offset_y(), scroll.viewport_size()[1]);
                            if top < offset {
                                scroll.jump_to(0.0, top);
                            } else if top + h > offset + viewport {
                                scroll.jump_to(0.0, top + h - viewport);
                            }
                        });
                    } else if !mounted_for_effect.borrow().contains(&at) {
                        scroll.jump_to_index(idx);
                    }
                });
                let list_el = match row_height {
                    Some(h) => virtual_list(move || items(), move |t| of(t), h, move |t| {
                        default_row(state, key(&t), row(t), &row_style, &check_style).min_height(0).height(h)
                    }),
                    None => virtual_list(move || items(), move |t| of(t), measured().estimate(default_h), move |t| {
                        let k = key(&t);
                        mounted.borrow_mut().insert(k.clone());
                        let mounted_cleanup = Rc::clone(&mounted);
                        let cleanup_key = k.clone();
                        aureole::on_cleanup(move || {
                            mounted_cleanup.borrow_mut().remove(&cleanup_key);
                        });
                        default_row(state, k, row(t), &row_style, &check_style)
                    }),
                };
                list_el
                    .style(&part::ROWS.style())
                    .accessibility_role(Role::ListBox)
                    .scroll_handle(scroll)
                    .grow(1)
                    .min_height(0)
            } else {
                column()
                    .style(&part::ROWS.style())
                    .accessibility_role(Role::ListBox)
                    .each(move || items(), move |t| of(t), move |t| default_row(state, key(&t), row(t), &row_style, &check_style))
            };
            let rows = state.attach_container(rows);
            let mut el = column().style(&parts::list::ROOT.style()).style(&list_style);
            if virtualized {
                el = el.grow(1).min_height(0);
            }
            if has_all { el.child(select_all(state, &header_style)).child(rows) } else { el.child(rows) }
        };
        let mut el = column().child_when(move || !state.shared.get().keys.with(Vec::is_empty), body);
        if virtualized {
            el = el.grow(1).min_height(0);
        }
        let el = match empty {
            Some(empty) => el.child_when(move || state.shared.get().keys.with(Vec::is_empty), move || empty()),
            None => el,
        };
        crate::apply_after(el, after)
    }
}

impl<T: Clone + 'static, K: Clone + Eq + Hash + 'static> View for CheckList<T, K> {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([T: 'static, K: 'static] CheckList<T, K>);

/// 总的勾选框那一行（只调用 [`CheckListState`] 公开方法）
fn select_all<K: Clone + Eq + Hash + 'static>(state: CheckListState<K>, header_style: &Style) -> Element {
    let on = signal(false);
    Effect::new(move || on.set(state.all_state() == Toggled::True));
    row().style(&part::HEADER.style()).style(header_style).child(
        checkbox(on)
            .label(move || state.select_all_label().unwrap_or_default())
            .indeterminate(move || state.all_state() == Toggled::Mixed)
            .on_change(move |all: bool| if all { state.select_all_visible() } else { state.clear_visible() })
            .name("check_list:all"),
    )
}

/// 默认列表行（只调用 [`CheckListState`] 公开方法）
fn default_row<K: Clone + Eq + Hash + 'static>(state: CheckListState<K>, key: K, row: ListRow, row_style: &Style, check_style: &Style) -> Element {
    let is_checked = {
        let key = key.clone();
        memo(move || state.is_checked(&key))
    };
    let box_states = States::new().checked(is_checked);
    let tick = {
        let key = key.clone();
        row_box(&box_states, check_style).on_click(move |e: &ClickEvent| {
            state.point(key.clone());
            state.toggle(key.clone());
            e.stop_propagation();
        })
    };
    let (el, open) = row.frame(Some(tick));
    if let Some(open) = open {
        state.register_open(key.clone(), move || open());
    }
    let el = state.attach_row(el, key.clone());
    let here_key = key.clone();
    let row_states = States::new().selected(is_checked).focused(move || state.is_keyboard_cursor(&here_key));
    el.style_with(&part::ROW.style(), &row_states).style_with(row_style, &row_states).accessibility_role(Role::ListBoxOption).accessibility_selected(is_checked).on_click(
        move |e: &ClickEvent| {
            state.point(key.clone());
            if e.modifiers.intersects(aureole::conventions().primary_modifier) {
                state.toggle(key.clone());
            } else {
                state.choose(key.clone(), e.modifiers.has_shift());
            }
            if e.clicks == 2 {
                state.open_item(&key);
            }
        },
    )
}

/// 选中的逻辑：行、键盘的处理器共用
struct Choice<K: 'static> {
    /// 此刻显示的行，按顺序
    keys: Memo<Vec<K>>,
    checked: Signal<Vec<K>>,
    /// 选中键的哈希集合派生，保证单行查询与全选计算保持 O(1)/O(N) 而非 O(N²)
    checked_set: Memo<Rc<HashSet<K>>>,
    cursor: Cursor<K>,
    /// Shift 选一段时固定的那一头
    anchor: RefCell<Option<K>>,
    all_label: Option<SharedText>,
    on_change: Option<Rc<dyn Fn(Vec<K>)>>,
    /// 挂着的行的打开处理器
    open: RefCell<HashMap<K, Rc<dyn Fn()>>>,
}

impl<K: Clone + Eq + Hash + 'static> Choice<K> {
    fn notify(&self) {
        if let Some(cb) = &self.on_change {
            cb(self.checked.get_untracked());
        }
    }

    fn index(&self, key: &K) -> Option<usize> {
        self.keys.with_untracked(|keys| keys.iter().position(|k| k == key))
    }

    /// 键盘走进来时先停在第一个选中的行，没有时是第一行
    fn first(&self) -> Option<K> {
        self.keys.with_untracked(|keys| self.checked_set.with_untracked(|c| keys.iter().find(|k| c.contains(k)).or(keys.first()).cloned()))
    }

    /// 看不见的行（筛掉的）照旧，看得见的全选上
    fn all(&self) {
        let mut changed = false;
        self.keys.with_untracked(|keys| {
            self.checked.update(|c| {
                let existing: HashSet<&K> = c.iter().collect();
                let added: Vec<K> = keys.iter().filter(|k| !existing.contains(k)).cloned().collect();
                if !added.is_empty() {
                    changed = true;
                    c.extend(added);
                }
            });
        });
        if changed {
            self.notify();
        }
    }

    /// 看不见的行照旧，看得见的全不选
    fn none(&self) {
        let mut changed = false;
        self.keys.with_untracked(|keys| {
            let visible: HashSet<&K> = keys.iter().collect();
            self.checked.update(|c| {
                let before = c.len();
                c.retain(|k| !visible.contains(k));
                changed = c.len() != before;
            });
        });
        if changed {
            self.notify();
        }
    }

    fn toggle(&self, key: K) {
        *self.anchor.borrow_mut() = Some(key.clone());
        self.checked.update(|c| match c.iter().position(|k| *k == key) {
            Some(at) => {
                c.remove(at);
            }
            None => c.push(key),
        });
        self.notify();
    }

    /// 只选这一行；`extend` 时选从固定的一头到这一行的一段
    fn choose(&self, key: K, extend: bool) {
        let anchor = self.anchor.borrow().clone().filter(|_| extend).and_then(|a| self.index(&a));
        let next = match (anchor, self.index(&key)) {
            (Some(a), Some(b)) => self.keys.with_untracked(|keys| keys[a.min(b)..=a.max(b)].to_vec()),
            _ => {
                *self.anchor.borrow_mut() = Some(key.clone());
                vec![key]
            }
        };
        if self.checked.with_untracked(|c| *c != next) {
            self.checked.set(next);
            self.notify();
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
}

/// 行前面的勾选框：样子和框架的勾选框一样，点的地方比方框大一圈
fn row_box(states: &States, check_style: &Style) -> Element {
    let mark = row().style_with(&aureole::parts::checkbox::MARK.style(), states).child(glyphs::check());
    row().style(&part::CHECK.style()).style(check_style).name("check_list:check").child(row().style_with(&aureole::parts::checkbox::BOX.style(), states).child(mark))
}

/// 选中以后的批量动作，[`selection_bar`] 建：选了东西时从底下升起来，说选了几项，右边是按钮
pub struct SelectionBar {
    count: Rc<dyn Fn() -> usize>,
    clear: Rc<dyn Fn()>,
    actions: Vec<Action>,
    bar_style: Style,
    count_style: Style,
    line_style: Style,
    after: crate::ElementCalls,
}

struct Action {
    label: String,
    danger: bool,
    on_click: Rc<dyn Fn()>,
}

/// `checked` 里有东西时显示的动作条。放在 [`crate::Page::selection`] 里就在页面底部，不跟着内容滚
pub fn selection_bar<K: 'static>(checked: Signal<Vec<K>>) -> SelectionBar {
    SelectionBar {
        count: Rc::new(move || checked.with(Vec::len)),
        clear: Rc::new(move || checked.update(Vec::clear)),
        actions: Vec::new(),
        bar_style: Style::new(),
        count_style: Style::new(),
        line_style: Style::new(),
        after: Vec::new(),
    }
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

    /// 覆写批量动作条容器样式
    pub fn bar_style(mut self, style: &Style) -> Self {
        self.bar_style = self.bar_style.extend(style);
        self
    }

    /// 覆写已选计数文字样式
    pub fn count_style(mut self, style: &Style) -> Self {
        self.count_style = self.count_style.extend(style);
        self
    }

    /// 覆写动作条顶部分隔线样式
    pub fn line_style(mut self, style: &Style) -> Self {
        self.line_style = self.line_style.extend(style);
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let SelectionBar { count, clear, actions, bar_style, count_style, line_style, after } = self;
        let shown = count.clone();
        let el = column().child_when(move || shown() > 0, move || {
            let (count, clear) = (count.clone(), clear.clone());
            let mut bar = row()
                .style(&parts::actions::ROOT.style())
                .style(&bar_style)
                .name("selection_bar")
                .child(text(move || {
                    let n = count();
                    crate::texts::with_kit_texts(|t| t.format_selected_count(n))
                }).style(&part::COUNT.style()).style(&count_style).accessibility_live(Live::Polite))
                .child(button(text(|| crate::texts::with_kit_texts(|t| t.clear_selection.clone()))).name("selection_bar:clear").on_click(move || clear()))
                .child(rect().grow(1));
            for Action { label, danger, on_click } in &actions {
                let on_click = on_click.clone();
                let b = button(label.clone()).name(format!("selection_bar:{label}")).on_click(move || on_click());
                bar = bar.child(if *danger { b.danger() } else { b });
            }
            crate::motion::enter(column().child(rect().style(&parts::actions::LINE.style()).style(&line_style)).child(bar), 12.0, 1.0, 160)
        });
        crate::apply_after(el, after)
    }
}

impl View for SelectionBar {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] SelectionBar);
