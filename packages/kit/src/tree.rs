//! 树：一层套一层的东西（文件夹、部门、目录），展开、收起、选一条。下级可以现取：展开时才去加载。

use std::cell::RefCell;
use std::collections::HashSet;
use std::hash::Hash;
use std::rc::Rc;

use aureole::prelude::*;

use crate::cursor::{Cursor, is_space, step};
use crate::glyphs;
use crate::parts::tree as part;

/// 每深一层往右缩多少，逻辑像素
const INDENT: f32 = 18.0;

/// 一条的下级，[`Tree::children`] 返回。`Vec` 能直接当它用：空的是没有下级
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

/// 树，[`tree`] 建
pub struct Tree<T: 'static, K: 'static> {
    roots: Rc<dyn Fn() -> Vec<T>>,
    key: Rc<dyn Fn(&T) -> K>,
    row: Rc<dyn Fn(T) -> TreeRow>,
    children: ChildrenOf<T>,
    load: Option<Rc<dyn Fn(T)>>,
    selected: Option<Signal<Option<K>>>,
    expanded: Option<Signal<Vec<K>>>,
    fill: bool,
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
    Tree { roots: Rc::new(roots), key: Rc::new(key), row: Rc::new(row), children: Rc::new(|_| Children::Leaf), load: None, selected: None, expanded: None, fill: false }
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

    /// 占满父元素的高度、自己滚动，只挂载看得见的行：一整栏都是树、可能有几千条时用，没有自己的底。不设时是和列表一样的一块，和内容一样高，跟着页面滚
    pub fn fill(mut self) -> Self {
        self.fill = true;
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Tree { roots, key, row, children, load, selected, expanded, fill } = self;
        let expanded = expanded.unwrap_or_else(|| signal(Vec::new()));
        let selected = selected.unwrap_or_else(|| signal(None));
        let rows = signal(Vec::<Line<T, K>>::new());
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
        let shared = Rc::new(Shared { rows, selected, expanded, cursor, open: RefCell::default() });
        let line = {
            let shared = shared.clone();
            move |line: Line<T, K>| match line.kind {
                Kind::Item { branch } => shared.row(line.key, line.depth, branch, row(line.item)),
                Kind::Loading => loading_row(line.depth),
            }
        };
        let id = |line: &Line<T, K>| (line.key.clone(), line.depth, line.kind);
        let root = column().style(&part::ROOT.style()).accessibility_role(Role::Tree);
        let root = if fill {
            let height = aureole::theme::metrics().control_height;
            let scroll = ScrollHandle::new();
            follow(&shared, scroll, height);
            root.grow(1).min_height(0).child(virtual_list(rows, id, height, line).scroll_handle(scroll).grow(1).min_height(0))
        } else {
            root.style(&part::BOX.style()).each(move || rows.get(), id, line)
        };
        let first = move || selected.get().or_else(|| rows.with(|r| r.first().map(|l| l.key.clone())));
        cursor.container(root, first).on_key_down(move |e: &KeyEvent| {
            if shared.handle(e) {
                e.stop_propagation();
            }
        })
    }
}

impl<T: Clone + 'static, K: Clone + Eq + Hash + 'static> View for Tree<T, K> {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 展平以后的一行
#[derive(Clone)]
struct Line<T, K> {
    /// 这一条；"正在加载"那一行是它的上级
    item: T,
    key: K,
    depth: usize,
    kind: Kind,
}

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
    fn lines(&self, roots: &[T]) -> Vec<Line<T, K>> {
        let expanded: HashSet<K> = self.expanded.with(|e| e.iter().cloned().collect());
        let mut lines = Vec::new();
        self.push(roots, 0, &expanded, &mut lines);
        lines
    }

    fn push(&self, items: &[T], depth: usize, expanded: &HashSet<K>, lines: &mut Vec<Line<T, K>>) {
        for item in items {
            let key = (self.key)(item);
            let children = (self.children)(item);
            let branch = !matches!(children, Children::Leaf);
            let open = expanded.contains(&key);
            lines.push(Line { item: item.clone(), key: key.clone(), depth, kind: Kind::Item { branch } });
            match children {
                Children::Items(items) if open => self.push(&items, depth + 1, expanded, lines),
                Children::Loading if open => lines.push(Line { item: item.clone(), key, depth: depth + 1, kind: Kind::Loading }),
                _ => {}
            }
        }
    }
}

/// 出现了"正在加载"的一行就去取，同一条取的过程中不重复
fn load_when_shown<T: Clone + 'static, K: Clone + Eq + Hash + 'static>(rows: Signal<Vec<Line<T, K>>>, load: Rc<dyn Fn(T)>) {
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

/// 只挂看得见的行时，键盘走到的一行可能没挂着：按第几行滚过去
fn follow<T: Clone + 'static, K: Clone + Eq + Hash + 'static>(shared: &Rc<Shared<T, K>>, scroll: ScrollHandle, height: f32) {
    let shared = shared.clone();
    Effect::new(move || {
        let at = shared.cursor.at.get();
        if !shared.cursor.keyboard.get() {
            return;
        }
        let Some(index) = at.and_then(|key| shared.index(&key)) else { return };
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
    rows: Signal<Vec<Line<T, K>>>,
    selected: Signal<Option<K>>,
    expanded: Signal<Vec<K>>,
    cursor: Cursor<K>,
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

    /// 键盘走到第 `to` 行，选中它
    fn go(&self, to: usize) {
        let key = self.rows.with_untracked(|r| r.get(to).map(|l| l.key.clone()));
        self.cursor.at.set(key.clone());
        self.cursor.keyboard.set(true);
        self.selected.set(key);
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

    /// 一行
    fn row(self: &Rc<Self>, key: K, depth: usize, branch: bool, row: TreeRow) -> Element {
        let TreeRow { label, icon, trailing, on_open, after } = row;
        if let Some(open) = on_open {
            let (this, key) = (self.clone(), key.clone());
            self.open.borrow_mut().insert(key.clone(), open);
            aureole::on_cleanup(move || {
                this.open.borrow_mut().remove(&key);
            });
        }
        let is_open = {
            let (expanded, key) = (self.expanded, key.clone());
            memo(move || expanded.with(|e| e.contains(&key)))
        };
        let is_selected = {
            let (selected, key) = (self.selected, key.clone());
            memo(move || selected.with(|s| s.as_ref() == Some(&key)))
        };
        let mut chevron = row_chevron(branch, is_open).margin_left(depth as f32 * INDENT);
        if branch {
            let (this, key) = (self.clone(), key.clone());
            chevron = chevron.on_click(move |e: &ClickEvent| {
                this.toggle(&key);
                e.stop_propagation();
            });
        }
        let mut el = aureole::row().child(chevron);
        if let Some(icon) = icon {
            el = el.child(aureole::row().style(&part::ICON.style()).child(icon));
        }
        let name = label.clone();
        el = el.accessibility_name(move || name()).child(text(move || label()).style(&part::LABEL.style()));
        if !trailing.is_empty() {
            el = el.child(trailing.into_iter().fold(aureole::row().style(&part::TRAILING.style()), Element::child));
        }
        let (el, here) = self.cursor.row(el, key.clone());
        let mut el = el.style_with(&part::ROW.style(), &States::new().selected(is_selected).focused(here)).accessibility_role(Role::TreeItem).accessibility_selected(is_selected);
        if branch {
            el = el.accessibility_expanded(is_open);
        }
        let this = self.clone();
        let el = el.on_click(move |e: &ClickEvent| {
            this.cursor.point(key.clone());
            this.selected.set(Some(key.clone()));
            if e.clicks == 2 {
                this.activate(&key, branch);
            }
        });
        after.into_iter().fold(el, |el, f| f(el))
    }
}

/// 前面的箭头；没有下级的留着空，名字对齐
fn row_chevron(branch: bool, is_open: Memo<bool>) -> Element {
    let el = row().style(&part::CHEVRON.style());
    if !branch {
        return el;
    }
    el.name("tree:chevron").rotation(move || deg(if is_open.get() { 90.0 } else { 0.0 })).transition(Property::Rotation, crate::motion::fade(120)).child(glyphs::chevron_right(12.0))
}

/// 下级正在加载
fn loading_row(depth: usize) -> Element {
    row().style(&part::LOADING.style()).name("tree:loading").child(crate::spinner().size(14, 14).margin_left(depth as f32 * INDENT + 1.0)).child(text("正在加载"))
}

/// 树的一行，[`tree_row`] 建：图标、名字、右边的东西
pub struct TreeRow {
    label: crate::SharedText,
    icon: Option<Element>,
    trailing: Vec<Element>,
    on_open: Option<Rc<dyn Fn()>>,
    /// 元素的方法，建好元素时用上
    after: crate::ElementCalls,
}

/// 名字是 `label` 的一行
pub fn tree_row<S: Into<String> + 'static>(label: impl IntoProp<S>) -> TreeRow {
    TreeRow { label: crate::shared_text(label), icon: None, trailing: Vec::new(), on_open: None, after: Vec::new() }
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
}

impl ElementMethods for TreeRow {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}
