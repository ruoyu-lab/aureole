//! 树：一层套一层的东西（文件夹、部门、目录），展开、收起、选一条。下级可以现取：展开时才去加载。

use std::cell::RefCell;
use std::collections::HashSet;
use std::hash::Hash;
use std::rc::Rc;

use aureole::prelude::*;

use crate::cursor::{Cursor, is_space, step};
use crate::glyphs;
use crate::parts::tree as part;

/// 一条的下级，[`Tree::children`] 返回。`Vec` 能直接当它用：空的是没有下级
#[non_exhaustive]
pub enum Children<T> {
    /// 没有下级：前面没有箭头
    Leaf,
    /// 下级（空的文件夹是空的 `Items`：有箭头，展开来什么都没有）
    Items(Vec<T>),
    /// 有下级、还没取来：展开后显示"正在加载"，并调用 [`Tree::load`]
    Loading,
}

impl<T> From<Vec<T>> for Children<T> {
    fn from(items: Vec<T>) -> Self {
        if items.is_empty() { Children::Leaf } else { Children::Items(items) }
    }
}

type ChildrenOf<T> = Rc<dyn Fn(&T) -> Children<T>>;

/// 树展平后的一行快照，供 [`TreeState::rows`] 返回
#[derive(Clone)]
pub struct TreeNode<T, K> {
    item: T,
    key: K,
    depth: usize,
    kind: Kind,
}

impl<T, K> TreeNode<T, K> {
    /// 这一行对应的数据节点（“正在加载”占位行对应其父节点）
    pub fn item(&self) -> &T {
        &self.item
    }

    /// 这一行的唯一键
    pub fn key(&self) -> &K {
        &self.key
    }

    /// 嵌套层级（根层为 0）
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// 是否有下级（需要展示展开箭头）
    pub fn is_branch(&self) -> bool {
        self.kind == Kind::Item { branch: true }
    }

    /// 是否为按需加载中的占位行
    pub fn is_loading(&self) -> bool {
        self.kind == Kind::Loading
    }

    fn identity(&self) -> (K, usize, Kind)
    where
        K: Clone,
    {
        (self.key.clone(), self.depth, self.kind)
    }
}

/// 树的无头状态（`Copy`）：管理展平可见行、展开集合、选中项、延迟加载与键盘导航；
/// 默认树界面也只调用这里的公开方法。通过 [`Tree::view`] 完全替换默认界面时可直接驱动交互
pub struct TreeState<T: Clone + 'static, K: Clone + Eq + Hash + 'static> {
    shared: crate::Stored<Shared<T, K>>,
}

impl<T: Clone + 'static, K: Clone + Eq + Hash + 'static> Clone for TreeState<T, K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: Clone + 'static, K: Clone + Eq + Hash + 'static> Copy for TreeState<T, K> {}

impl<T: Clone + 'static, K: Clone + Eq + Hash + 'static> TreeState<T, K> {
    /// 此刻展平后的全部可见行（含展开中的“正在加载”占位行），响应式
    pub fn rows(self) -> Vec<TreeNode<T, K>> {
        self.shared.get().rows.get()
    }

    /// 展平可见行的底层信号（便于直接传给 `virtual_list`）
    pub fn rows_signal(self) -> Signal<Vec<TreeNode<T, K>>> {
        self.shared.get().rows
    }

    /// 当前选中的键，响应式
    pub fn selected(self) -> Option<K> {
        self.shared.get().selected.get()
    }

    /// 当前已展开的键列表，响应式
    pub fn expanded(self) -> Vec<K> {
        self.shared.get().expanded.get()
    }

    /// 当前游标所在的键，响应式
    pub fn cursor(self) -> Option<K> {
        self.shared.get().cursor.at.get()
    }

    /// 是否应当在指定键上显示键盘焦点框，响应式
    pub fn is_keyboard_cursor(self, key: &K) -> bool {
        let cur = self.shared.get().cursor;
        cur.at.with(|at| at.as_ref() == Some(key)) && cur.keyboard.get()
    }

    /// 树容器的焦点句柄
    pub fn focus_handle(self) -> FocusHandle {
        self.shared.get().cursor.focus
    }

    /// 指定节点是否处于展开态，响应式
    pub fn is_expanded(self, key: &K) -> bool {
        self.shared.get().expanded.with(|e| e.contains(key))
    }

    /// 指定节点是否处于选中态，响应式
    pub fn is_selected(self, key: &K) -> bool {
        self.shared.get().selected.with(|s| s.as_ref() == Some(key))
    }

    /// 展开或收起指定节点
    pub fn toggle_expand(self, key: &K) {
        self.shared.get().toggle(key);
    }

    /// 选中指定节点（传入 `None` 清空选中）并在变化时触发 `on_change`
    pub fn select(self, key: Option<K>) {
        self.shared.get().set_selected(key);
    }

    /// 指针点击节点时聚焦树容器并移动游标到该行（不显示键盘框）
    pub fn point(self, key: K) {
        self.shared.get().cursor.point(key);
    }

    /// 激活指定节点（双击或回车）：已登记打开处理器时执行之，否则若是分支节点则切换展开/收起
    pub fn activate(self, key: &K, branch: bool) {
        self.shared.get().activate(key, branch);
    }

    /// 在当前作用域内为节点登记打开处理器（随作用域卸载自动移除）
    pub fn register_open(self, key: K, handler: impl Fn() + 'static) {
        let shared = self.shared.get();
        shared.open.borrow_mut().insert(key.clone(), Rc::new(handler));
        aureole::on_cleanup(move || {
            shared.open.borrow_mut().remove(&key);
        });
    }

    /// 处理树键盘导航（↑↓、Home/End、→ 展开或进入子级、← 收起或回父级、Enter 激活、Space 展开/收起）；消费按键时返回 `true`
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        self.shared.get().handle(e)
    }

    /// 把外层树容器接入焦点句柄、首次聚焦定位与键盘导航
    pub fn attach_container(self, el: Element) -> Element {
        let shared = self.shared.get();
        let first = move || self.selected().or_else(|| self.rows().first().map(|l| l.key().clone()));
        shared
            .cursor
            .container(el, first)
            .on_key_down(move |e: &KeyEvent| {
                if self.handle_key(e) {
                    e.stop_propagation();
                }
            })
    }

    /// 把单行接入键盘游标自动滚入视口与无障碍激活标记
    pub fn attach_row(self, el: Element, key: K) -> Element {
        let (el, _) = self.shared.get().cursor.row(el, key);
        el
    }
}

type TreeCustomView<T, K> = Box<dyn FnOnce(TreeState<T, K>) -> Element>;

/// 树，[`tree`] 建
pub struct Tree<T: Clone + 'static, K: Clone + Eq + Hash + 'static> {
    roots: Rc<dyn Fn() -> Vec<T>>,
    key: Rc<dyn Fn(&T) -> K>,
    row: Rc<dyn Fn(T) -> TreeRow>,
    children: ChildrenOf<T>,
    load: Option<Rc<dyn Fn(T)>>,
    selected: Option<Signal<Option<K>>>,
    expanded: Option<Signal<Vec<K>>>,
    virtualized: bool,
    row_height: Option<f32>,
    on_change: Option<Rc<dyn Fn(Option<K>)>>,
    box_style: Style,
    row_style: Style,
    arrow_style: Style,
    loading_style: Style,
    view: Option<TreeCustomView<T, K>>,
    after: crate::ElementCalls,
}

/// 树：`roots` 是最上面一层，`key` 给每一条一个不变的键（整棵树里不重复），`row` 建一行（[`tree_row`]）。
/// 下级用 [`Tree::children`] 给。
///
/// - 指针：点一行选中它，点箭头展开、收起；双击调用 [`TreeRow::on_open`]，没设时展开、收起。
/// - 键盘（整棵树是一个 Tab 停靠点）：↑ ↓、Home、End 走到哪选到哪；→ 展开、已经展开了就走到第一个下级；
///   ← 收起、已经收起了就走到上级；回车同双击，空格展开、收起。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// #[derive(Clone)]
/// struct Folder { name: &'static str, inside: Vec<Folder> }
///
/// let folders = signal(vec![Folder { name: "文稿", inside: vec![Folder { name: "合同", inside: vec![] }] }]);
/// let current = signal(None::<&str>);
/// tree(move || folders.get(), |f| f.name, |f| tree_row(f.name)).children(|f| f.inside.clone()).selected(current);
/// ```
pub fn tree<T, K>(roots: impl Fn() -> Vec<T> + 'static, key: impl Fn(&T) -> K + 'static, row: impl Fn(T) -> TreeRow + 'static) -> Tree<T, K>
where
    T: Clone + 'static,
    K: Clone + Eq + Hash + 'static,
{
    Tree {
        roots: Rc::new(roots),
        key: Rc::new(key),
        row: Rc::new(row),
        children: Rc::new(|_| Children::Leaf),
        load: None,
        selected: None,
        expanded: None,
        virtualized: false,
        row_height: None,
        on_change: None,
        box_style: Style::new(),
        row_style: Style::new(),
        arrow_style: Style::new(),
        loading_style: Style::new(),
        view: None,
        after: Vec::new(),
    }
}

impl<T: Clone + 'static, K: Clone + Eq + Hash + 'static> Tree<T, K> {
    /// 一条的下级：`Vec`，或者要现取时用 [`Children`]。看得见的每一条都会调用它（决定有没有箭头），里面读到的信号变了树跟着变
    pub fn children<C: Into<Children<T>>>(mut self, children: impl Fn(&T) -> C + 'static) -> Self {
        self.children = Rc::new(move |t| children(t).into());
        self
    }

    /// 展开了一条、它的下级还没取来（[`Children::Loading`]）：去取，取到以后让 [`Tree::children`] 读到的信号变。
    /// 开着的时候只调用一次；取失败了让 `children` 返回空的 `Items`，或者收起它（再展开会再调用一次）
    pub fn load(mut self, load: impl Fn(T) + 'static) -> Self {
        self.load = Some(Rc::new(load));
        self
    }

    /// 选中的那一条放在 `selected` 里（代码里改它也会选中）
    pub fn selected(mut self, selected: Signal<Option<K>>) -> Self {
        self.selected = Some(selected);
        self
    }

    /// 展开了哪些放在 `expanded` 里（记住、恢复，代码里展开）。不设时自己记，一开始全收着
    pub fn expanded(mut self, expanded: Signal<Vec<K>>) -> Self {
        self.expanded = Some(expanded);
        self
    }

    /// 是否占满父元素的高度并启用虚拟滚动（`true` 时只挂载看得见的行，没有自己的底，适合成百上千条；
    /// `false` 时与内容等高，跟着页面滚）
    pub fn virtualized(mut self, virtualized: bool) -> Self {
        self.virtualized = virtualized;
        self
    }

    /// 指定虚拟滚动时的固定行高（逻辑像素）；不设时默认随主题 `control_height` 缩放
    pub fn row_height(mut self, height: impl aureole::Number) -> Self {
        self.row_height = Some(height.to_f32().max(1.0));
        self
    }

    /// 用户点击或按方向键改变选中项时调用（代码直接改 `selected` 信号时不触发）
    pub fn on_change(mut self, handler: impl Fn(Option<K>) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    /// 覆写卡片外框样式（`virtualized(false)` 模式生效）
    pub fn box_style(mut self, style: &Style) -> Self {
        self.box_style = self.box_style.extend(style);
        self
    }

    /// 覆写每一行样式（支持 `selected` / `focused` 状态）
    pub fn row_style(mut self, style: &Style) -> Self {
        self.row_style = self.row_style.extend(style);
        self
    }

    /// 覆写行前展开箭头容器样式
    pub fn arrow_style(mut self, style: &Style) -> Self {
        self.arrow_style = self.arrow_style.extend(style);
        self
    }

    /// 覆写「正在加载」占位行样式
    pub fn loading_style(mut self, style: &Style) -> Self {
        self.loading_style = self.loading_style.extend(style);
        self
    }

    /// 完全替换默认界面：展平可见行、展开/折叠、按需加载与键盘导航保留在 [`TreeState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(TreeState<T, K>) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Tree { roots, key, row, children, load, selected, expanded, virtualized, row_height, on_change, box_style, row_style, arrow_style, loading_style, view, after } = self;
        let expanded = expanded.unwrap_or_else(|| signal(Vec::new()));
        let selected = selected.unwrap_or_else(|| signal(None));
        let rows = signal(Vec::<TreeNode<T, K>>::new());
        {
            let flatten = Flatten { key, children, expanded };
            Effect::new(move || rows.set(flatten.lines(&roots())));
        }
        if let Some(load) = load {
            load_when_shown(rows, load);
        }
        let cursor = Cursor::new();
        // 代码里选中了别的：键盘从它接着走
        Effect::new(move || {
            if let Some(key) = selected.get() {
                cursor.at.set(Some(key));
            }
        });
        let state = TreeState {
            shared: crate::Stored::new(Shared { rows, selected, expanded, cursor, on_change, open: RefCell::default() }),
        };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }
        let line = move |node: TreeNode<T, K>| {
            if node.is_loading() {
                loading_row(node.depth(), &loading_style)
            } else {
                default_row(state, node.key().clone(), node.depth(), node.is_branch(), row(node.item().clone()), &row_style, &arrow_style)
            }
        };
        let id = TreeNode::identity;
        let root = column().style(&part::ROOT.style()).accessibility_role(Role::Tree);
        let root = if virtualized {
            let height = row_height.unwrap_or_else(|| aureole::theme::metrics().control_height);
            let scroll = ScrollHandle::new();
            follow(state, scroll, height);
            root.grow(1).min_height(0).child(virtual_list(state.rows_signal(), id, height, line).scroll_handle(scroll).grow(1).min_height(0))
        } else {
            root.style(&part::BOX.style()).style(&box_style).each(move || state.rows(), id, line)
        };
        let el = state.attach_container(root);
        crate::apply_after(el, after)
    }
}

impl<T: Clone + 'static, K: Clone + Eq + Hash + 'static> View for Tree<T, K> {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([T: Clone + 'static, K: Clone + Eq + Hash + 'static] Tree<T, K>);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Item { branch: bool },
    Loading,
}

/// 把展开的几层排成一列
struct Flatten<T: 'static, K: 'static> {
    key: Rc<dyn Fn(&T) -> K>,
    children: ChildrenOf<T>,
    expanded: Signal<Vec<K>>,
}

impl<T: Clone, K: Clone + Eq + Hash> Flatten<T, K> {
    fn lines(&self, roots: &[T]) -> Vec<TreeNode<T, K>> {
        let expanded: HashSet<K> = self.expanded.with(|e| e.iter().cloned().collect());
        let mut lines = Vec::new();
        self.push(roots, 0, &expanded, &mut lines);
        lines
    }

    fn push(&self, items: &[T], depth: usize, expanded: &HashSet<K>, lines: &mut Vec<TreeNode<T, K>>) {
        for item in items {
            let key = (self.key)(item);
            let children = (self.children)(item);
            let branch = !matches!(children, Children::Leaf);
            let open = expanded.contains(&key);
            lines.push(TreeNode { item: item.clone(), key: key.clone(), depth, kind: Kind::Item { branch } });
            match children {
                Children::Items(items) if open => self.push(&items, depth + 1, expanded, lines),
                Children::Loading if open => lines.push(TreeNode { item: item.clone(), key, depth: depth + 1, kind: Kind::Loading }),
                _ => {}
            }
        }
    }
}

/// 出现了"正在加载"的一行就去取，同一条取的过程中不重复
fn load_when_shown<T: Clone + 'static, K: Clone + Eq + Hash + 'static>(rows: Signal<Vec<TreeNode<T, K>>>, load: Rc<dyn Fn(T)>) {
    let asked = RefCell::new(HashSet::<K>::new());
    Effect::new(move || {
        let waiting: Vec<(K, T)> = rows.with(|r| r.iter().filter(|l| l.kind == Kind::Loading).map(|l| (l.key.clone(), l.item.clone())).collect());
        let mut asked = asked.borrow_mut();
        asked.retain(|k| waiting.iter().any(|(w, _)| w == k));
        let new: Vec<T> = waiting.into_iter().filter(|(k, _)| asked.insert(k.clone())).map(|(_, t)| t).collect();
        drop(asked);
        // 取来的东西不归树：树卸载了也接着取
        untracked(|| aureole::detached(|| new.into_iter().for_each(|t| load(t))));
    });
}

/// 只挂看得见的行时，键盘走到的一行可能没挂着：按第几行滚过去（零克隆读取展平列表）
fn follow<T: Clone + 'static, K: Clone + Eq + Hash + 'static>(state: TreeState<T, K>, scroll: ScrollHandle, height: f32) {
    Effect::new(move || {
        let Some(at) = state.cursor() else { return };
        if !state.is_keyboard_cursor(&at) {
            return;
        }
        let Some(index) = state.rows_signal().with_untracked(|rows| rows.iter().position(|n| *n.key() == at && !n.is_loading())) else {
            return;
        };
        untracked(|| {
            let (top, offset, viewport) = (index as f32 * height, scroll.offset_y(), scroll.viewport_size()[1]);
            if top < offset {
                scroll.jump_to(0.0, top);
            } else if top + height > offset + viewport {
                scroll.jump_to(0.0, top + height - viewport);
            }
        });
    });
}

/// 树的逻辑：行、键盘的处理器共用
struct Shared<T: 'static, K: 'static> {
    rows: Signal<Vec<TreeNode<T, K>>>,
    selected: Signal<Option<K>>,
    expanded: Signal<Vec<K>>,
    cursor: Cursor<K>,
    on_change: Option<Rc<dyn Fn(Option<K>)>>,
    /// 挂着的行的打开处理器
    open: RefCell<std::collections::HashMap<K, Rc<dyn Fn()>>>,
}

impl<T: Clone + 'static, K: Clone + Eq + Hash + 'static> Shared<T, K> {
    fn index(&self, key: &K) -> Option<usize> {
        self.rows.with_untracked(|r| r.iter().position(|l| l.key == *key && l.kind != Kind::Loading))
    }

    fn is_expanded(&self, key: &K) -> bool {
        self.expanded.with_untracked(|e| e.contains(key))
    }

    fn toggle(&self, key: &K) {
        self.expanded.update(|e| match e.iter().position(|k| k == key) {
            Some(at) => {
                e.remove(at);
            }
            None => e.push(key.clone()),
        });
    }

    /// 双击、回车：打开；没设打开、有下级的展开或者收起
    fn activate(&self, key: &K, branch: bool) {
        let open = self.open.borrow().get(key).cloned();
        match open {
            Some(open) => open(),
            None if branch => self.toggle(key),
            None => {}
        }
    }

    /// 选中一条并在选中变化时通知 `on_change`
    fn set_selected(&self, key: Option<K>) {
        if self.selected.with_untracked(|cur| *cur == key) {
            return;
        }
        self.selected.set(key.clone());
        if let Some(cb) = &self.on_change {
            cb(key);
        }
    }

    /// 键盘走到第 `to` 行，选中它
    fn go(&self, to: usize) {
        let key = self.rows.with_untracked(|r| r.get(to).map(|l| l.key.clone()));
        self.cursor.at.set(key.clone());
        self.cursor.keyboard.set(true);
        self.set_selected(key);
    }

    /// 按键：处理了返回 `true`
    fn handle(&self, e: &KeyEvent) -> bool {
        // 行里的按钮有焦点时按键是它的
        if !untracked(|| self.cursor.focus.is_focused()) || e.modifiers.has_alt() || e.has_primary_modifier() {
            return false;
        }
        let from = self.cursor.at.get_untracked().and_then(|key| self.index(&key));
        // 第几行的：键、第几层、有没有下级
        let at = |i: usize| self.rows.with_untracked(|r| r.get(i).map(|l| (l.key.clone(), l.depth, l.kind)));
        if let Some(to) = self.vertical(e, from) {
            self.go(to);
            return true;
        }
        let Some((index, (key, depth, kind))) = from.and_then(|i| Some((i, at(i)?))) else { return false };
        let branch = kind == Kind::Item { branch: true };
        if e.is("Enter") {
            self.activate(&key, branch);
        } else if is_space(e) {
            if branch {
                self.toggle(&key);
            }
        } else if e.is("ArrowRight") {
            if branch && !self.is_expanded(&key) {
                self.toggle(&key);
            } else if at(index + 1).is_some_and(|(_, d, kind)| d > depth && kind != Kind::Loading) {
                self.go(index + 1);
            }
        } else if e.is("ArrowLeft") {
            if branch && self.is_expanded(&key) {
                self.toggle(&key);
            } else if let Some(parent) = (0..index).rev().find(|i| at(*i).is_some_and(|(_, d, _)| d < depth)) {
                self.go(parent);
            }
        } else {
            return false;
        }
        true
    }

    /// ↑ ↓、Home、End 走到第几行：跳过"正在加载"
    fn vertical(&self, e: &KeyEvent, from: Option<usize>) -> Option<usize> {
        let items: Vec<usize> = self.rows.with_untracked(|r| r.iter().enumerate().filter(|(_, l)| l.kind != Kind::Loading).map(|(i, _)| i).collect());
        let from = from.and_then(|i| items.iter().position(|x| *x == i));
        step(e, from, items.len()).map(|to| items[to])
    }
}

/// 默认树行（只调用 [`TreeState`] 公开方法）
fn default_row<T: Clone + 'static, K: Clone + Eq + Hash + 'static>(
    state: TreeState<T, K>,
    key: K,
    depth: usize,
    branch: bool,
    row: TreeRow,
    row_style: &Style,
    arrow_style: &Style,
) -> Element {
    let TreeRow { label, icon, trailing, on_open, icon_style, label_style, trailing_style, after } = row;
    if let Some(open) = on_open {
        state.register_open(key.clone(), move || open());
    }
    let is_open = {
        let key = key.clone();
        memo(move || state.is_expanded(&key))
    };
    let is_selected = {
        let key = key.clone();
        memo(move || state.is_selected(&key))
    };
    let indent = part::indent(&aureole::theme::metrics());
    let mut chevron = row_chevron(branch, is_open, arrow_style).margin_left(depth as f32 * indent);
    if branch {
        let key = key.clone();
        chevron = chevron.on_click(move |e: &ClickEvent| {
            state.toggle_expand(&key);
            e.stop_propagation();
        });
    }
    let mut el = aureole::row().child(chevron);
    if let Some(icon) = icon {
        el = el.child(aureole::row().style(&part::ICON.style()).style(&icon_style).child(icon));
    }
    let name = label.clone();
    el = el.accessibility_name(move || name()).child(text(move || label()).style(&part::LABEL.style()).style(&label_style));
    if !trailing.is_empty() {
        el = el.child(trailing.into_iter().fold(aureole::row().style(&part::TRAILING.style()).style(&trailing_style), Element::child));
    }
    let el = state.attach_row(el, key.clone());
    let here_key = key.clone();
    let row_states = States::new().selected(is_selected).focused(move || state.is_keyboard_cursor(&here_key));
    let mut el = el.style_with(&part::ROW.style(), &row_states).style_with(row_style, &row_states).accessibility_role(Role::TreeItem).accessibility_selected(is_selected);
    if crate::mobile::is_touch() {
        el = el.min_height(crate::mobile::TOUCH_TARGET);
    }
    if branch {
        el = el.accessibility_expanded(is_open);
    }
    let el = el.on_click(move |e: &ClickEvent| {
        state.point(key.clone());
        state.select(Some(key.clone()));
        if e.clicks == 2 {
            state.activate(&key, branch);
        }
    });
    after.into_iter().fold(el, |el, f| f(el))
}

/// 前面的箭头；没有下级的留着空，名字对齐
fn row_chevron(branch: bool, is_open: Memo<bool>, arrow_style: &Style) -> Element {
    let el = row().style(&part::CHEVRON.style()).style(arrow_style);
    if !branch {
        return el;
    }
    el.name("tree:chevron").rotation(move || deg(if is_open.get() { 90.0 } else { 0.0 })).transition(Property::Rotation, crate::motion::fade(120)).child(glyphs::chevron_right(12.0))
}

/// 下级正在加载
fn loading_row(depth: usize, loading_style: &Style) -> Element {
    let indent = part::indent(&aureole::theme::metrics());
    row()
        .style(&part::LOADING.style())
        .style(loading_style)
        .name("tree:loading")
        .accessibility_role(Role::TreeItem)
        .accessibility_live(Live::Polite)
        .accessibility_name(|| crate::texts::with_kit_texts(|t| t.loading.clone()))
        .child(crate::spinner().size(14, 14).margin_left(depth as f32 * indent + 1.0).accessibility_hidden(true))
        .child(text(|| crate::texts::with_kit_texts(|t| t.loading.clone())))
}

/// 树的一行，[`tree_row`] 建：图标、名字、右边的东西
pub struct TreeRow {
    label: crate::SharedText,
    icon: Option<Element>,
    trailing: Vec<Element>,
    on_open: Option<Rc<dyn Fn()>>,
    icon_style: Style,
    label_style: Style,
    trailing_style: Style,
    /// 元素的方法，建好元素时用上
    after: crate::ElementCalls,
}

/// 名字是 `label` 的一行
pub fn tree_row<S: Into<String> + 'static>(label: impl IntoProp<S>) -> TreeRow {
    TreeRow {
        label: crate::shared_text(label),
        icon: None,
        trailing: Vec::new(),
        on_open: None,
        icon_style: Style::new(),
        label_style: Style::new(),
        trailing_style: Style::new(),
        after: Vec::new(),
    }
}

impl TreeRow {
    /// 名字前面的图标
    pub fn icon(mut self, view: impl View) -> Self {
        self.icon = Some(view.into_element());
        self
    }

    /// 右边的东西（数量、按钮），可以加几个
    pub fn trailing(mut self, view: impl View) -> Self {
        self.trailing.push(view.into_element());
        self
    }

    /// 打开这一条：双击、回车
    pub fn on_open(mut self, handler: impl Fn() + 'static) -> Self {
        self.on_open = Some(Rc::new(handler));
        self
    }

    /// 覆写前置图标容器样式
    pub fn icon_style(mut self, style: &Style) -> Self {
        self.icon_style = self.icon_style.extend(style);
        self
    }

    /// 覆写节点标题文字样式
    pub fn label_style(mut self, style: &Style) -> Self {
        self.label_style = self.label_style.extend(style);
        self
    }

    /// 覆写右侧附加区样式
    pub fn trailing_style(mut self, style: &Style) -> Self {
        self.trailing_style = self.trailing_style.extend(style);
        self
    }
}

element_methods!([] TreeRow);
