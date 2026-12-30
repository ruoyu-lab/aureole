//! 表格：固定的表头、虚拟滚动的行、选中、键盘、点表头排序、拖动调列宽。
//!
//! 行由 [`aureole_core::virtual_list`] 挂载，十万行也只挂载看得见的部分。列宽是算出来的数（不靠每行各自弹性布局），
//! 表头和每一行的列总是对齐；内容比表格宽时表头和行放在同一个横向滚动视口里，一起滚。

mod animate;
pub(crate) mod clipboard;
mod grid;
mod cells;
pub use grid::{TableCell, TableError, TableRange};

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::rc::Rc;

use reactive::{Effect, Memo, Signal, memo, on_cleanup, signal, untracked};

use super::parts;
use super::{Changes, Flag, Press, on_activate, on_key, part, reader};
use aureole_core::accessibility::Role;
use aureole_core::{
    Align, Builtin, ChangeSource, ClickEvent, Cursor, Curve, DragEvent, Element, FocusHandle, GesturePhase, IntoChangeHandler, IntoListSource, IntoProp, Justify, Number,
    Key, KeyEvent, ListReader, ListSource, Modifiers, NamedKey, Prop, Rect, ScrollHandle, State, States, Stroke, Style, TextAlign, VectorPath, View, column,
    path, pct, rect, row, scroll_x, text, virtual_list, without_animation,
};

/// 一行的 key
type KeyOf<T, K> = Rc<dyn Fn(&T) -> K>;
/// 收一行数据的处理器
type OnRow<T> = Rc<dyn Fn(&T)>;
/// 调了列宽的处理器：第几列、新的宽度
type OnResize = Rc<dyn Fn(usize, f32)>;
/// 给一行的元素再加东西
type RowElement<T> = Rc<dyn Fn(Element, Signal<T>) -> Element>;
/// 挂载着的行：key 对应这一行的数据
type LiveRows<T, K> = Rc<RefCell<HashMap<K, Signal<T>>>>;

/// 列的默认最小宽度
const MIN_COLUMN: f32 = 48.0;
/// 默认的行高
const ROW_HEIGHT: f32 = 32.0;
/// ← → 横着滚多远
const HORIZONTAL_STEP: f32 = 48.0;

/// 表格选中绑定的值：`Option<K>` 选一行，`Vec<K>` 选多行
pub trait TableSelection<K>: Clone + PartialEq + 'static {
    /// 能不能选多行
    const MULTIPLE: bool;
    /// 选了哪些行
    fn keys(&self) -> Vec<K>;
    /// 选了这些行之后绑定的信号里放什么；只能选一行的取第一个
    fn from_keys(keys: Vec<K>) -> Self;
}

impl<K: Clone + PartialEq + 'static> TableSelection<K> for Option<K> {
    const MULTIPLE: bool = false;

    fn keys(&self) -> Vec<K> {
        self.iter().cloned().collect()
    }

    fn from_keys(keys: Vec<K>) -> Self {
        keys.into_iter().next()
    }
}

impl<K: Clone + PartialEq + 'static> TableSelection<K> for Vec<K> {
    const MULTIPLE: bool = true;

    fn keys(&self) -> Vec<K> {
        self.clone()
    }

    fn from_keys(keys: Vec<K>) -> Self {
        keys
    }
}

/// 排序的方向
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SortOrder {
    /// 从小到大
    Ascending,
    /// 从大到小
    Descending,
}

/// 按哪一列、什么方向排序。`key` 是 [`TableColumn::sort_key`] 给的
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TableSort {
    /// 列的排序键
    pub key: &'static str,
    /// 方向
    pub order: SortOrder,
}

/// 单元格里放什么
enum Content<T: 'static> {
    Text(Rc<dyn Fn(&T) -> String>),
    View(Rc<dyn Fn(Signal<T>) -> Element>),
}

impl<T: 'static> Clone for Content<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Text(f) => Self::Text(f.clone()),
            Self::View(f) => Self::View(f.clone()),
        }
    }
}

/// 列的宽度定义：静态固定宽 / 弹性 / 响应式动态宽（返回 `<= 0` 表示收起）
enum ColumnWidth {
    Static(Option<f32>),
    Dynamic(Rc<dyn Fn() -> f32>),
}

/// 表格的一列：标题、单元格的内容、宽度、对齐、排序键。默认平分剩余的宽度
///
/// ```no_run
/// # use aureole::prelude::*;
/// #[derive(Clone, PartialEq)]
/// struct Person { id: u32, name: String, age: u32 }
/// TableColumn::new("姓名", |p: &Person| p.name.clone()).sort_key("name");
/// TableColumn::new("年龄", |p: &Person| p.age.to_string()).width(80).align(TextAlign::End);
/// TableColumn::view("操作", |p: Signal<Person>| button("删除").on_click(move || println!("{}", p.get().id))).width(96);
/// ```
pub struct TableColumn<T: 'static> {
    title: Prop<String>,
    content: Content<T>,
    editor: Option<grid::Editor<T>>,
    width: ColumnWidth,
    grow: f32,
    min: f32,
    align: TextAlign,
    sort: Option<&'static str>,
    resizable: bool,
}

impl<T: 'static> TableColumn<T> {
    fn with(title: impl IntoProp<String>, content: Content<T>) -> Self {
        Self { title: title.into_prop(), content, editor: None, width: ColumnWidth::Static(None), grow: 1.0, min: MIN_COLUMN, align: TextAlign::Start, sort: None, resizable: true }
    }

    /// 文字的一列：`value` 从这一行的数据算出要显示的文字，放不下时末尾省略
    pub fn new<S: Into<String>>(title: impl IntoProp<String>, value: impl Fn(&T) -> S + 'static) -> Self {
        Self::with(title, Content::Text(Rc::new(move |row| value(row).into())))
    }

    /// 单元格自己搭的一列（按钮、进度条、输入框……）：`view` 只在这一行挂载时调用一次，`row` 是这一行现在的数据，
    /// 数据变了要跟着变的地方读这个信号
    pub fn view<V: View>(title: impl IntoProp<String>, view: impl Fn(Signal<T>) -> V + 'static) -> Self {
        Self::with(title, Content::View(Rc::new(move |row| view(row).into_element())))
    }

    /// 固定或响应式宽度，逻辑像素（支持静态数字、信号或闭包；返回 `<= 0` 时收起该列，内容裁掉且不可聚焦）
    pub fn width(mut self, width: impl IntoProp<f32>) -> Self {
        self.width = match width.into_prop() {
            Prop::Static(w) => ColumnWidth::Static(Some(w.max(0.0))),
            Prop::Dynamic(f) => ColumnWidth::Dynamic(Rc::from(f)),
        };
        self
    }

    /// 按比例分剩余的宽度（默认 1）
    pub fn grow(mut self, grow: impl Number) -> Self {
        self.width = ColumnWidth::Static(None);
        self.grow = grow.to_f32().max(0.0);
        self
    }

    /// 最小宽度（默认 48）：分宽度、拖动调列宽都不会比它窄
    pub fn min_width(mut self, width: impl Number) -> Self {
        self.min = width.to_f32().max(0.0);
        self
    }

    /// 标题和内容的对齐（默认靠行首）
    pub fn align(mut self, align: TextAlign) -> Self {
        self.align = align;
        self
    }

    /// 这一列能排序：点表头在升序、降序、不排序之间轮流，新的状态写进 [`Table::sort`] 绑定的信号，`key` 用来认出是哪一列
    pub fn sort_key(mut self, key: &'static str) -> Self {
        self.sort = Some(key);
        self
    }

    /// 能不能拖动表头右边调宽（默认能）
    pub fn resizable(mut self, resizable: bool) -> Self {
        self.resizable = resizable;
        self
    }
}

/// 分宽度时一列的情况
#[derive(Clone, Copy, Debug, PartialEq)]
struct ColumnSize {
    width: Option<f32>,
    grow: f32,
    min: f32,
}

/// 按可用的宽度算出每列的宽度：固定的先拿走（显式 `<= 0` 的收起为 0），剩下的按比例分，分到的比最小宽度窄时按最小宽度，
/// 重新分给别的列。每列的边落在整数上，总宽不变（文字不会因为小数的位置发虚）
fn column_widths(sizes: &[ColumnSize], available: f32) -> Vec<f32> {
    let mut widths: Vec<f32> = sizes
        .iter()
        .map(|s| match s.width {
            Some(w) if w <= 0.0 => 0.0,
            Some(w) => w.max(s.min),
            None => s.min,
        })
        .collect();
    let mut flexible: Vec<usize> = (0..sizes.len()).filter(|&i| sizes[i].width.is_none() && sizes[i].grow > 0.0).collect();
    let fixed: f32 = (0..sizes.len()).filter(|i| !flexible.contains(i)).map(|i| widths[i]).sum();
    let mut left = (available - fixed).max(0.0);
    while !flexible.is_empty() {
        let total: f32 = flexible.iter().map(|&i| sizes[i].grow).sum();
        let narrow = flexible.iter().position(|&i| left * sizes[i].grow / total < sizes[i].min);
        match narrow {
            Some(at) => {
                let i = flexible.remove(at);
                left = (left - sizes[i].min).max(0.0);
            }
            None => {
                for &i in &flexible {
                    widths[i] = left * sizes[i].grow / total;
                }
                break;
            }
        }
    }
    let mut edge = 0.0f32;
    for width in &mut widths {
        let next = edge + *width;
        *width = next.round() - edge.round();
        edge = next;
    }
    widths
}

/// 挂载以后的一列
struct LiveColumn<T: 'static> {
    title: Rc<dyn Fn() -> String>,
    content: Content<T>,
    editor: Option<grid::Editor<T>>,
    align: TextAlign,
    sort: Option<&'static str>,
    resizable: bool,
    min: f32,
    /// 列是否可能收起到很窄或 0（动态宽度、静态 0 宽或最小宽小于 24）
    collapsible: bool,
    /// 拖动或程序设过的宽度
    dragged: Signal<Option<f32>>,
    /// 当前显示的宽度（开启 `column_transition` 时为动画中的宽度）
    width: Memo<f32>,
}

/// 选中绑定的信号，已经不带值的类型
struct Binding<K> {
    read: Rc<dyn Fn() -> Vec<K>>,
    write: Box<dyn Fn(Vec<K>)>,
    multiple: bool,
}

/// 表格的逻辑：行、列、选中、排序、列宽、键盘走到哪一行。默认界面与 [`TableState`] 共用
struct Shared<T: 'static, K: 'static> {
    rows: ListReader<T>,
    key: KeyOf<T, K>,
    columns: Rc<[LiveColumn<T>]>,
    selection: Option<Binding<K>>,
    /// 选中的行（查起来快）
    selected: Signal<Rc<HashSet<K>>>,
    /// 排序状态
    sort: Signal<Option<TableSort>>,
    sort_changes: Changes<Option<TableSort>>,
    /// 键盘走到的一行
    cursor: Signal<Option<K>>,
    /// Shift 选一段时固定的那一头
    anchor: RefCell<Option<K>>,
    /// 上次在第几行找到光标（一般没变，不用从头找）
    hint: Cell<usize>,
    row_height: f32,
    frozen: Memo<usize>,
    list: ScrollHandle,
    horizontal: ScrollHandle,
    focus: FocusHandle,
    /// 这次是用键盘操作的（走到的那一行要画出来）
    keyboard: Signal<bool>,
    changes: Changes<Vec<K>>,
    activate: Vec<OnRow<T>>,
    resized: Rc<[OnResize]>,
    animator: Option<Rc<RefCell<animate::ColumnAnimatorState>>>,
}

/// 擦除行数据类型 `T` 后的无头表格核心，供 [`TableState`] 驱动
trait TableCore<K: 'static> {
    fn row_count(&self) -> usize;
    fn row_keys(&self) -> Vec<K>;
    fn row_key(&self, index: usize) -> Option<K>;
    fn row_index(&self, key: &K) -> Option<usize>;
    fn row_height(&self) -> f32;
    fn column_count(&self) -> usize;
    fn column_title(&self, index: usize) -> String;
    fn column_align(&self, index: usize) -> TextAlign;
    fn column_sort_key(&self, index: usize) -> Option<&'static str>;
    fn is_column_resizable(&self, index: usize) -> bool;
    fn column_min_width(&self, index: usize) -> f32;
    fn is_column_collapsible(&self, index: usize) -> bool;
    fn column_width(&self, index: usize) -> f32;
    fn set_column_width(&self, index: usize, width: f32);
    fn reset_column_width(&self, index: usize);
    fn reset_column_widths(&self);
    fn begin_column_drag(&self, index: usize) -> f32;
    fn end_column_drag(&self);
    fn commit_column_resize(&self, index: usize);
    fn cell_text(&self, key: &K, column: usize) -> Option<String>;
    fn cell_element(&self, key: &K, column: usize) -> Option<Element>;
    fn is_selectable(&self) -> bool;
    fn allows_multiple(&self) -> bool;
    fn selected_keys(&self) -> Vec<K>;
    fn select(&self, keys: Vec<K>, source: ChangeSource);
    fn select_all(&self, source: ChangeSource);
    fn clear_selection(&self, source: ChangeSource);
    fn click(&self, key: K, modifiers: Modifiers, source: ChangeSource);
    fn activate_key(&self, key: &K);
    fn activate_at(&self, index: usize);
    fn reveal(&self, index: usize);
    fn handle_key(&self, e: &KeyEvent) -> bool;
    fn set_sort(&self, sort: Option<TableSort>, source: ChangeSource);
    fn toggle_sort(&self, key: &'static str, source: ChangeSource);
}

impl<T: Clone + PartialEq + 'static, K: Clone + Eq + Hash + 'static> Shared<T, K> {
    fn len_untracked(&self) -> usize {
        untracked(|| self.rows.with(<[T]>::len))
    }

    fn key_at_untracked(&self, index: usize) -> Option<K> {
        untracked(|| self.rows.with(|rows| rows.get(index).map(|row| (self.key)(row))))
    }

    /// 这一行现在是第几行（不订阅）
    fn index_of_untracked(&self, key: &K) -> Option<usize> {
        untracked(|| self.index_of_tracked(key))
    }

    /// 这一行现在是第几行（订阅数据源）
    fn index_of_tracked(&self, key: &K) -> Option<usize> {
        self.rows.with(|rows| {
            let hint = self.hint.get();
            if rows.get(hint).is_some_and(|row| (self.key)(row) == *key) {
                return Some(hint);
            }
            let found = rows.iter().position(|row| (self.key)(row) == *key);
            self.hint.set(found.unwrap_or(0));
            found
        })
    }

    fn cursor_index(&self) -> Option<usize> {
        self.cursor.with_untracked(|cursor| cursor.as_ref().and_then(|key| self.index_of_untracked(key)))
    }

    fn multiple(&self) -> bool {
        self.selection.as_ref().is_some_and(|s| s.multiple)
    }

    fn select(&self, keys: Vec<K>, source: ChangeSource) {
        let Some(binding) = &self.selection else { return };
        let same = keys.len() == self.selected.with_untracked(|s| s.len()) && self.selected.with_untracked(|s| keys.iter().all(|k| s.contains(k)));
        if same {
            return;
        }
        (binding.write)(keys.clone());
        self.changes.both(keys, source);
    }

    /// `from..=to` 这一段的行
    fn span(&self, from: usize, to: usize) -> Vec<K> {
        let (start, end) = (from.min(to), from.max(to));
        untracked(|| self.rows.with(|rows| rows[start..=end.min(rows.len() - 1)].iter().map(|row| (self.key)(row)).collect()))
    }

    /// 选到第 `to` 行：按着 Shift 时选从固定的一头到这里的一段，没有时只选这一行
    fn extend_or_replace(&self, to: usize, extend: bool, source: ChangeSource) {
        let Some(key) = self.key_at_untracked(to) else { return };
        let anchor = self.anchor.borrow().clone().and_then(|a| self.index_of_untracked(&a));
        match anchor.filter(|_| extend && self.multiple()) {
            Some(anchor) => self.select(self.span(anchor, to), source),
            None => {
                *self.anchor.borrow_mut() = Some(key.clone());
                self.select(vec![key], source);
            }
        }
    }

    /// 点了一行：单击只选它，主修饰键加选或取消，Shift 选一段
    fn click(&self, key: K, modifiers: Modifiers, source: ChangeSource) {
        self.cursor.set(Some(key.clone()));
        let Some(index) = self.index_of_untracked(&key) else { return };
        // 按平台惯例（和键盘的 has_primary_modifier 一样），不按编译目标：测试工具在哪都用 macOS 的一套
        let primary = modifiers.intersects(aureole_core::conventions().primary_modifier);
        if primary && self.multiple() {
            let mut keys: Vec<K> = self.selected.with_untracked(|s| s.iter().cloned().collect());
            match keys.iter().position(|k| *k == key) {
                Some(at) => {
                    keys.remove(at);
                }
                None => keys.push(key.clone()),
            }
            *self.anchor.borrow_mut() = Some(key);
            self.select(keys, source);
        } else {
            self.extend_or_replace(index, modifiers.has_shift(), source);
        }
    }

    /// 让第 `index` 行露出来
    fn reveal(&self, index: usize) {
        let Some(index) = index.checked_sub(self.frozen.get_untracked()) else { return };
        let (top, viewport) = (index as f32 * self.row_height, self.list.viewport_size()[1]);
        let offset = self.list.offset_y();
        if top < offset {
            self.list.jump_to(0.0, top);
        } else if top + self.row_height > offset + viewport {
            self.list.jump_to(0.0, top + self.row_height - viewport);
        }
    }

    fn activate(&self, index: usize) {
        let row = untracked(|| self.rows.with(|rows| rows.get(index).cloned()));
        if let Some(row) = row {
            self.activate.iter().for_each(|handler| handler(&row));
        }
    }

    /// 键盘走到第 `to` 行
    fn move_to(&self, to: usize, e: &KeyEvent) {
        let Some(key) = self.key_at_untracked(to) else { return };
        self.cursor.set(Some(key));
        self.keyboard.set(true);
        // 主修饰键：只走，不改选中（多选时用来走到别的行再按空格）
        if !(e.has_primary_modifier() && self.multiple()) {
            self.extend_or_replace(to, e.modifiers.has_shift(), ChangeSource::Keyboard);
        }
        self.reveal(to);
    }

    /// 按键：处理了返回 `true`
    fn handle_key(&self, e: &KeyEvent) -> bool {
        if !self.focus.is_focused() || e.modifiers.has_alt() {
            return false;
        }
        let len = self.len_untracked();
        let Key::Named(name) = &e.key else {
            let select_all = e.has_primary_modifier() && matches!(&e.key, Key::Character(c) if c.eq_ignore_ascii_case("a"));
            if select_all && self.multiple() && len > 0 {
                self.select(self.span(0, len - 1), ChangeSource::Keyboard);
                return true;
            }
            if matches!(&e.key, Key::Character(c) if c == " ") {
                return self.toggle_cursor();
            }
            return false;
        };
        let page = ((self.list.viewport_size()[1] / self.row_height).floor() as usize).saturating_sub(1).max(1);
        let from = self.cursor_index();
        let last = len.saturating_sub(1);
        let target = match name {
            NamedKey::ArrowDown => Some(from.map_or(0, |i| (i + 1).min(last))),
            NamedKey::ArrowUp => Some(from.map_or(0, |i| i.saturating_sub(1))),
            NamedKey::PageDown => Some(from.map_or(0, |i| (i + page).min(last))),
            NamedKey::PageUp => Some(from.map_or(0, |i| i.saturating_sub(page))),
            NamedKey::Home => Some(0),
            NamedKey::End => Some(last),
            NamedKey::ArrowLeft => {
                self.horizontal.scroll_by(-HORIZONTAL_STEP, 0.0);
                return true;
            }
            NamedKey::ArrowRight => {
                self.horizontal.scroll_by(HORIZONTAL_STEP, 0.0);
                return true;
            }
            NamedKey::Space => return self.toggle_cursor(),
            NamedKey::Enter => {
                if let Some(index) = from {
                    self.activate(index);
                }
                return from.is_some();
            }
            _ => None,
        };
        match target {
            Some(to) if len > 0 => {
                self.move_to(to, e);
                true
            }
            _ => false,
        }
    }

    /// 空格：多选时切换走到的这一行，单选时选中它
    fn toggle_cursor(&self) -> bool {
        let Some(key) = self.cursor.get_untracked() else { return false };
        self.keyboard.set(true);
        if self.multiple() {
            let mut keys: Vec<K> = self.selected.with_untracked(|s| s.iter().cloned().collect());
            match keys.iter().position(|k| *k == key) {
                Some(at) => {
                    keys.remove(at);
                }
                None => keys.push(key.clone()),
            }
            *self.anchor.borrow_mut() = Some(key);
            self.select(keys, ChangeSource::Keyboard);
        } else {
            self.select(vec![key], ChangeSource::Keyboard);
        }
        true
    }
}

impl<T: Clone + PartialEq + 'static, K: Clone + Eq + Hash + 'static> TableCore<K> for Shared<T, K> {
    fn row_count(&self) -> usize {
        self.rows.with(<[T]>::len)
    }

    fn row_keys(&self) -> Vec<K> {
        self.rows.with(|rows| rows.iter().map(|row| (self.key)(row)).collect())
    }

    fn row_key(&self, index: usize) -> Option<K> {
        self.rows.with(|rows| rows.get(index).map(|row| (self.key)(row)))
    }

    fn row_index(&self, key: &K) -> Option<usize> {
        self.index_of_tracked(key)
    }

    fn row_height(&self) -> f32 {
        self.row_height
    }

    fn column_count(&self) -> usize {
        self.columns.len()
    }

    fn column_title(&self, index: usize) -> String {
        self.columns.get(index).map_or_else(String::new, |c| (c.title)())
    }

    fn column_align(&self, index: usize) -> TextAlign {
        self.columns.get(index).map_or(TextAlign::Start, |c| c.align)
    }

    fn column_sort_key(&self, index: usize) -> Option<&'static str> {
        self.columns.get(index).and_then(|c| c.sort)
    }

    fn is_column_resizable(&self, index: usize) -> bool {
        self.columns.get(index).is_some_and(|c| c.resizable)
    }

    fn column_min_width(&self, index: usize) -> f32 {
        self.columns.get(index).map_or(0.0, |c| c.min)
    }

    fn is_column_collapsible(&self, index: usize) -> bool {
        self.columns.get(index).is_some_and(|c| c.collapsible)
    }

    fn column_width(&self, index: usize) -> f32 {
        self.columns.get(index).map_or(0.0, |c| c.width.get())
    }

    fn set_column_width(&self, index: usize, width: f32) {
        if let Some(column) = self.columns.get(index) {
            column.dragged.set(Some(width.max(column.min)));
        }
    }

    fn reset_column_width(&self, index: usize) {
        if let Some(column) = self.columns.get(index) {
            column.dragged.set(None);
        }
    }

    fn reset_column_widths(&self) {
        reactive::batch(|| {
            for column in self.columns.iter() {
                column.dragged.set(None);
            }
        });
    }

    fn begin_column_drag(&self, index: usize) -> f32 {
        let Some(anim) = &self.animator else {
            return self.columns.get(index).map_or(0.0, |c| c.width.get_untracked());
        };
        let was_moving = anim.borrow().is_moving();
        let current = anim.borrow_mut().interrupt_for_drag();
        let start = current.get(index).copied().unwrap_or(0.0);
        if was_moving {
            // 动画被打断时把正在动的手调列固化在当前显示宽度，避免开始拖动时跳回旧目标
            without_animation(|| {
                reactive::batch(|| {
                    for (i, col) in self.columns.iter().enumerate() {
                        if let Some(&w) = current.get(i)
                            && (i == index || col.dragged.get_untracked().is_some())
                        {
                            col.dragged.set(Some(w.max(col.min)));
                        }
                    }
                });
            });
        }
        start
    }

    fn end_column_drag(&self) {
        if let Some(anim) = &self.animator {
            anim.borrow_mut().finish_drag();
        }
    }

    fn commit_column_resize(&self, index: usize) {
        if let Some(column) = self.columns.get(index) {
            let last = column.width.get_untracked();
            self.resized.iter().for_each(|handler| handler(index, last));
        }
    }

    fn cell_text(&self, key: &K, column: usize) -> Option<String> {
        let column = self.columns.get(column)?;
        let Content::Text(value) = &column.content else { return None };
        self.rows.with(|rows| rows.iter().find(|row| (self.key)(row) == *key).map(|row| value(row)))
    }

    fn cell_element(&self, key: &K, column: usize) -> Option<Element> {
        let column = self.columns.get(column)?;
        match &column.content {
            Content::Text(value) => {
                let (rows, key_of, key, value) = (self.rows, self.key.clone(), key.clone(), value.clone());
                Some(text(move || rows.with(|items| items.iter().find(|row| key_of(row) == key).map(&*value).unwrap_or_default())).max_lines(1).text_align(column.align))
            }
            Content::View(view) => {
                let initial = untracked(|| self.rows.with(|items| items.iter().find(|row| (self.key)(row) == *key).cloned()))?;
                let data = signal(initial);
                let (rows, key_of, key) = (self.rows, self.key.clone(), key.clone());
                Effect::new(move || {
                    let next = rows.with(|items| items.iter().find(|row| key_of(row) == key).cloned());
                    if let Some(item) = next
                        && data.with_untracked(|current| *current != item)
                    {
                        data.set(item);
                    }
                });
                Some(view(data))
            }
        }
    }

    fn is_selectable(&self) -> bool {
        self.selection.is_some()
    }

    fn allows_multiple(&self) -> bool {
        self.multiple()
    }

    fn selected_keys(&self) -> Vec<K> {
        match &self.selection {
            Some(binding) => (binding.read)(),
            None => Vec::new(),
        }
    }

    fn select(&self, keys: Vec<K>, source: ChangeSource) {
        Shared::select(self, keys, source);
    }

    fn select_all(&self, source: ChangeSource) {
        let len = self.len_untracked();
        if self.multiple() && len > 0 {
            Shared::select(self, self.span(0, len - 1), source);
        }
    }

    fn clear_selection(&self, source: ChangeSource) {
        Shared::select(self, Vec::new(), source);
    }

    fn click(&self, key: K, modifiers: Modifiers, source: ChangeSource) {
        Shared::click(self, key, modifiers, source);
    }

    fn activate_key(&self, key: &K) {
        if let Some(index) = self.index_of_untracked(key) {
            Shared::activate(self, index);
        }
    }

    fn activate_at(&self, index: usize) {
        Shared::activate(self, index);
    }

    fn reveal(&self, index: usize) {
        Shared::reveal(self, index);
    }

    fn handle_key(&self, e: &KeyEvent) -> bool {
        Shared::handle_key(self, e)
    }

    fn set_sort(&self, sort: Option<TableSort>, source: ChangeSource) {
        if self.sort.get_untracked() != sort {
            self.sort.set(sort);
            self.sort_changes.changed(sort, source);
        }
    }

    fn toggle_sort(&self, key: &'static str, source: ChangeSource) {
        let next = match self.sort.get_untracked() {
            Some(TableSort { key: current, order: SortOrder::Ascending }) if current == key => Some(TableSort { key, order: SortOrder::Descending }),
            Some(TableSort { key: current, order: SortOrder::Descending }) if current == key => None,
            _ => Some(TableSort { key, order: SortOrder::Ascending }),
        };
        self.sort.set(next);
        self.sort_changes.changed(next, source);
    }
}

/// 表格的逻辑，不带界面：行、列、选中、排序、焦点光标、列宽与键盘操作。默认界面也只通过这里的方法驱动状态，
/// 自己重做界面（[`Table::view`]）时绑定的数据、选中、排序、列宽与事件（`on_change`、`on_commit`、`on_sort`、
/// `on_row_activate`、`on_column_resize`）和禁用状态都照常工作。
///
/// ```no_run
/// # use aureole::prelude::*;
/// #[derive(Clone, PartialEq)]
/// struct Person { id: u32, name: String }
/// let people = signal(vec![Person { id: 1, name: "张三".into() }]);
/// let picked = signal(None::<u32>);
/// Table::new(people, |p: &Person| p.id)
///     .column(TableColumn::new("姓名", |p: &Person| p.name.clone()).sort_key("name"))
///     .selection(picked)
///     .view(|state: TableState<u32>| {
///         column()
///             .focus_handle(state.focus_handle())
///             .focusable(true)
///             .on_key_down(move |e: &KeyEvent| {
///                 if state.handle_key(e) {
///                     e.stop_propagation();
///                 }
///             })
///             .each(move || state.row_keys(), |k| *k, move |key| {
///                 row()
///                     .on_click(move |e: &ClickEvent| state.click_row(key, e.modifiers, e.clicks, e.source.into()))
///                     .child(text(move || state.cell_text(&key, 0).unwrap_or_default()))
///             })
///     });
/// ```
pub struct TableState<K: 'static> {
    grid: Option<crate::Stored<grid::Grid<K>>>,
    core: Signal<Rc<dyn TableCore<K>>>,
    selected: Signal<Rc<HashSet<K>>>,
    cursor: Signal<Option<K>>,
    sort: Signal<Option<TableSort>>,
    keyboard: Signal<bool>,
    viewport: Signal<Rect>,
    widths: Memo<Vec<f32>>,
    total_width: Memo<f32>,
    disabled: Flag,
    focus: FocusHandle,
    list: ScrollHandle,
    horizontal: ScrollHandle,
}

impl<K: 'static> Clone for TableState<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K: 'static> Copy for TableState<K> {}

impl<K: Clone + Eq + Hash + 'static> TableState<K> {
    fn core(self) -> Rc<dyn TableCore<K>> {
        self.core.with_untracked(Rc::clone)
    }

    fn is_disabled_untracked(self) -> bool {
        untracked(|| self.disabled.get())
    }

    // ---- 行 ----

    /// 当前行数，响应式
    pub fn row_count(self) -> usize {
        self.core().row_count()
    }

    /// 全部行的 key（按当前顺序），响应式
    pub fn row_keys(self) -> Vec<K> {
        self.core().row_keys()
    }

    /// 第 `index` 行的 key，响应式
    pub fn row_key(self, index: usize) -> Option<K> {
        self.core().row_key(index)
    }

    /// `key` 这一行当前是第几行，响应式
    pub fn row_index(self, key: &K) -> Option<usize> {
        self.core().row_index(key)
    }

    /// 配置的行高，逻辑像素
    pub fn row_height(self) -> f32 {
        self.core().row_height()
    }

    /// 激活（打开）`key` 这一行，调用 [`Table::on_row_activate`]。禁用时什么都不做
    pub fn activate_row(self, key: &K) {
        if !self.is_disabled_untracked() {
            self.core().activate_key(key);
        }
    }

    /// 激活（打开）第 `index` 行，调用 [`Table::on_row_activate`]。禁用时什么都不做
    pub fn activate_row_at(self, index: usize) {
        if !self.is_disabled_untracked() {
            self.core().activate_at(index);
        }
    }

    // ---- 列与列宽 ----

    /// 列数
    pub fn column_count(self) -> usize {
        self.core().column_count()
    }

    /// 第 `index` 列的标题文字，响应式
    pub fn column_title(self, index: usize) -> String {
        self.core().column_title(index)
    }

    /// 第 `index` 列的对齐方式
    pub fn column_align(self, index: usize) -> TextAlign {
        self.core().column_align(index)
    }

    /// 第 `index` 列的排序键
    pub fn column_sort_key(self, index: usize) -> Option<&'static str> {
        self.core().column_sort_key(index)
    }

    /// 第 `index` 列能不能拖动调宽
    pub fn is_column_resizable(self, index: usize) -> bool {
        self.core().is_column_resizable(index)
    }

    /// 第 `index` 列的最小宽度，逻辑像素
    pub fn column_min_width(self, index: usize) -> f32 {
        self.core().column_min_width(index)
    }

    /// 第 `index` 列当前算出来的宽度，响应式（细粒度订阅该列宽度）
    pub fn column_width(self, index: usize) -> f32 {
        self.core().column_width(index)
    }

    /// 所有列当前算出来的宽度，响应式
    pub fn column_widths(self) -> Vec<f32> {
        self.widths.get()
    }

    /// 所有列宽之和，响应式
    pub fn total_width(self) -> f32 {
        self.total_width.get()
    }

    /// 拖动或程序调整第 `index` 列的宽度（自动不小于最小宽度）。开启 [`Table::column_transition`] 且未处于拖动或抑制动画时平滑过渡。禁用时什么都不做
    pub fn set_column_width(self, index: usize, width: f32) {
        if !self.is_disabled_untracked() {
            self.core().set_column_width(index, width);
        }
    }

    /// 恢复第 `index` 列的默认宽度（清除手动或拖动设置的宽度）。开启 [`Table::column_transition`] 时平滑过渡。禁用时什么都不做
    pub fn reset_column_width(self, index: usize) {
        if !self.is_disabled_untracked() {
            self.core().reset_column_width(index);
        }
    }

    /// 恢复所有列的默认宽度。开启 [`Table::column_transition`] 时平滑过渡。禁用时什么都不做
    pub fn reset_column_widths(self) {
        if !self.is_disabled_untracked() {
            self.core().reset_column_widths();
        }
    }

    fn is_column_collapsible(self, index: usize) -> bool {
        self.core().is_column_collapsible(index)
    }

    fn begin_column_drag(self, index: usize) -> f32 {
        if self.is_disabled_untracked() {
            return untracked(|| self.column_width(index));
        }
        self.core().begin_column_drag(index)
    }

    fn end_column_drag(self) {
        self.core().end_column_drag();
    }

    /// 结束第 `index` 列的拖动调宽，调用 [`Table::on_column_resize`]。禁用时什么都不做
    pub fn commit_column_resize(self, index: usize) {
        if !self.is_disabled_untracked() {
            self.core().commit_column_resize(index);
        }
    }

    /// 视口边界信号：挂到自定义视图滚动容器的 `.report_bounds(..)` 上，列宽会随容器宽度自动重算
    pub fn viewport_signal(self) -> Signal<Rect> {
        self.viewport
    }

    /// 读 `key` 这一行第 `column` 列的文字（文字列返回 `Some`，自定义视图列或越界返回 `None`），响应式
    pub fn cell_text(self, key: &K, column: usize) -> Option<String> {
        self.core().cell_text(key, column)
    }

    /// 构造 `key` 这一行第 `column` 列的单元格元素（同时支持文字列与 [`TableColumn::view`] 自定义列）
    pub fn cell_element(self, key: &K, column: usize) -> Option<Element> {
        self.core().cell_element(key, column)
    }

    // ---- 选中 ----

    /// 是否开启了选中（调用了 [`Table::selection`]）
    pub fn is_selectable(self) -> bool {
        self.core().is_selectable()
    }

    /// 是否支持多选（绑定了 `Vec<K>`）
    pub fn allows_multiple(self) -> bool {
        self.core().allows_multiple()
    }

    /// 当前选中的行的 key，响应式
    pub fn selected_keys(self) -> Vec<K> {
        self.core().selected_keys()
    }

    /// 当前选中的行数，响应式
    pub fn selected_count(self) -> usize {
        self.selected.with(|s| s.len())
    }

    /// `key` 这一行是否被选中，响应式
    pub fn is_selected(self, key: &K) -> bool {
        self.selected.with(|s| s.contains(key))
    }

    /// 直接设置选中的行，更新绑定信号并调用 `on_change` / `on_commit`。禁用、未开启选中或未变化时什么都不做
    pub fn select(self, keys: Vec<K>, source: ChangeSource) {
        if !self.is_disabled_untracked() {
            self.core().select(keys, source);
        }
    }

    /// 全选所有行（仅多选且非禁用时生效）
    pub fn select_all(self, source: ChangeSource) {
        if !self.is_disabled_untracked() {
            self.core().select_all(source);
        }
    }

    /// 清空选中（非禁用且有选中时生效）
    pub fn clear_selection(self, source: ChangeSource) {
        if !self.is_disabled_untracked() {
            self.core().clear_selection(source);
        }
    }

    /// 处理点击一行：获得焦点、按修饰键单选/多选/连选，双击时触发 [`Table::on_row_activate`]。禁用时什么都不做
    pub fn click_row(self, key: K, modifiers: Modifiers, clicks: u32, source: ChangeSource) {
        if self.is_disabled_untracked() {
            return;
        }
        self.focus.focus();
        self.keyboard.set(false);
        let core = self.core();
        core.click(key.clone(), modifiers, source);
        if clicks == 2 {
            core.activate_key(&key);
        }
    }

    // ---- 排序 ----

    /// 当前的排序状态，响应式
    pub fn sort(self) -> Option<TableSort> {
        self.sort.get()
    }

    /// 第 `index` 列当前的排序方向（没按这一列排时是 `None`），响应式
    pub fn column_sort_order(self, index: usize) -> Option<SortOrder> {
        let key = self.column_sort_key(index)?;
        self.sort.get().filter(|s| s.key == key).map(|s| s.order)
    }

    /// 设置排序状态，调用 [`Table::on_sort`]。禁用或值未变时什么都不做
    pub fn set_sort(self, sort: Option<TableSort>, source: ChangeSource) {
        if !self.is_disabled_untracked() {
            self.core().set_sort(sort, source);
        }
    }

    /// 切换指定排序键的排序方向（升序 → 降序 → 不排序），调用 [`Table::on_sort`]。禁用时什么都不做
    pub fn toggle_sort(self, key: &'static str, source: ChangeSource) {
        if !self.is_disabled_untracked() {
            self.core().toggle_sort(key, source);
        }
    }

    /// 切换第 `index` 列的排序方向（该列配置了 [`TableColumn::sort_key`] 时生效）。禁用时什么都不做
    pub fn toggle_sort_column(self, index: usize, source: ChangeSource) {
        if let Some(key) = self.column_sort_key(index) {
            self.toggle_sort(key, source);
        }
    }

    // ---- 焦点、光标、滚动、键盘与禁用 ----

    /// 是否禁用，响应式
    pub fn is_disabled(self) -> bool {
        self.disabled.get()
    }

    /// 表格的焦点句柄：放到自己的元素上（[`Table::focus_handle`] 给了的话就是它）
    pub fn focus_handle(self) -> FocusHandle {
        self.focus
    }

    /// 竖向滚动句柄（[`Table::scroll_handle`] 给了的话就是它）
    pub fn scroll_handle(self) -> ScrollHandle {
        self.list
    }

    /// 横向滚动句柄
    pub fn horizontal_scroll_handle(self) -> ScrollHandle {
        self.horizontal
    }

    /// 键盘光标当前所在行的 key，响应式
    pub fn cursor(self) -> Option<K> {
        self.cursor.get()
    }

    /// `key` 这一行是不是当前键盘光标所在行，响应式
    pub fn is_cursor(self, key: &K) -> bool {
        self.cursor.with(|c| c.as_ref() == Some(key))
    }

    /// 移动光标到指定行
    pub fn set_cursor(self, key: Option<K>) {
        self.cursor.set(key);
    }

    /// 是否正在用键盘导航（用来决定是否画出光标行的焦点边框），响应式
    pub fn is_keyboard_navigating(self) -> bool {
        self.keyboard.get()
    }

    /// 更新是否处于键盘导航状态（配合自定义视图的 `on_keyboard_focus` / `on_focus`）
    pub fn set_keyboard_navigating(self, active: bool) {
        self.keyboard.set(active);
    }

    /// 滚动竖向列表让第 `index` 行露出
    pub fn reveal_row(self, index: usize) {
        self.core().reveal(index);
    }

    /// 处理表格键盘导航（↑↓、翻页、Home/End、←→、空格、回车、全选）。禁用时返回 `false`
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        if self.is_disabled_untracked() {
            return false;
        }
        if self.selects_cells() { self.grid_key(e) } else { self.core().handle_key(e) }
    }
}

/// 表格的构建器；[`table`] 是简写。给数据和每行的 key，再加几列。默认铺满父元素的宽度、高 320，
/// 比这多的行在里面滚动，用 `.height(..)`、`.grow(1)` 改。
///
/// ```no_run
/// # use aureole::prelude::*;
/// #[derive(Clone, PartialEq)]
/// struct Person { id: u32, name: String, age: u32 }
/// let people = signal(vec![Person { id: 1, name: "张三".into(), age: 32 }]);
/// let picked = signal(Vec::<u32>::new()); // `Option<u32>` 只能选一行
/// let sort = signal(None::<TableSort>);
/// // 数据由应用自己排：把排好的交给表格
/// let shown = move || {
///     let mut rows = people.get();
///     if let Some(s) = sort.get() {
///         rows.sort_by_key(|p| p.age);
///         if s.order == SortOrder::Descending {
///             rows.reverse();
///         }
///     }
///     rows
/// };
/// table(shown, |p: &Person| p.id)
///     .column(TableColumn::new("姓名", |p: &Person| p.name.clone()))
///     .column(TableColumn::new("年龄", |p: &Person| p.age.to_string()).width(80).sort_key("age"))
///     .selection(picked)
///     .sort(sort)
///     .on_row_activate(|p: &Person| println!("打开 {}", p.name))
///     .height(480);
/// ```
///
/// 部位：外框（`.style`）、表头（[`Table::header_style`]）、表头分隔线（[`Table::divider_style`]）、表头的一格（[`Table::header_cell_style`]）、一行（[`Table::row_style`]）、
/// 一个单元格（[`Table::cell_style`]）、调列宽的把手（[`Table::resizer_style`]）。状态：行有悬停、按下、选中、焦点（键盘走到的那一行）；
/// 表头的一格有悬停、按下、选中（正按这一列排序）。样式对象换不了的用 [`Table::view`] 完全重做界面，逻辑和事件留着，见 [`TableState`]。
///
/// 键盘（整个表格是一个 Tab 停靠点）：↑ ↓ 走一行，Page Up / Page Down 一屏，Home / End 到两头，走到哪选到哪；
/// Shift 加这些键选一段；主修饰键（Command、Ctrl）加这些键只走不选，空格切换这一行；主修饰键 + A 全选；← → 横着滚；回车和双击调用 [`Table::on_row_activate`]。
///
/// 对辅助技术：能选中时是网格，不能时是表格；行带选中状态、第几行和总行数，键盘走到哪一行读屏软件就念哪一行。
///
/// 行高是固定的；行离开视口就卸载，要保留的状态放进数据里。数据里同一个 key 的内容变了，这一行跟着变，选中不变。
pub struct Table<T: 'static, K: 'static> {
    grid: grid::Options<T, K>,
    source: ListSource<T>,
    key: KeyOf<T, K>,
    columns: Vec<TableColumn<T>>,
    selection: Option<Binding<K>>,
    sort: Option<Signal<Option<TableSort>>>,
    sort_changes: Changes<Option<TableSort>>,
    changes: Changes<Vec<K>>,
    activate: Vec<OnRow<T>>,
    resized: Vec<OnResize>,
    row_height: f32,
    row_element: Option<RowElement<T>>,
    disabled: Option<Prop<bool>>,
    focus: Option<FocusHandle>,
    handle: Option<ScrollHandle>,
    column_transition: Option<Curve>,
    state_slot: Option<Signal<Option<TableState<K>>>>,
    view: Option<Box<dyn FnOnce(TableState<K>) -> Element>>,
    style: Style,
    header: Style,
    divider: Style,
    header_cell: Style,
    row: Style,
    cell: Style,
    resizer: Style,
    /// 元素的方法，建好元素时用上
    after: crate::ElementCalls,
}

element_methods!([T: Clone + PartialEq + 'static, K: Clone + Eq + Hash + 'static] Table<T, K>);

impl<T: Clone + PartialEq + 'static, K: Clone + Eq + Hash + 'static> Table<T, K> {
    /// `rows` 是数据（`Signal<Vec<T>>`、`Memo<Vec<T>>` 或者返回 `Vec<T>` 的闭包），`key` 认出每一行：选中、排序之后行还是那一行
    pub fn new(rows: impl IntoListSource<T>, key: impl Fn(&T) -> K + 'static) -> Self {
        Self {
            grid: grid::Options::default(),
            source: rows.into_list_source(),
            key: Rc::new(key),
            columns: Vec::new(),
            selection: None,
            sort: None,
            sort_changes: Changes::default(),
            changes: Changes::default(),
            activate: Vec::new(),
            resized: Vec::new(),
            row_height: ROW_HEIGHT,
            row_element: None,
            disabled: None,
            focus: None,
            handle: None,
            column_transition: None,
            state_slot: None,
            view: None,
            style: Style::new(),
            header: Style::new(),
            divider: Style::new(),
            header_cell: Style::new(),
            row: Style::new(),
            cell: Style::new(),
            resizer: Style::new(),
            after: Default::default(),
        }
    }

    /// 加一列
    pub fn column(mut self, column: TableColumn<T>) -> Self {
        self.columns.push(column);
        self
    }

    /// 加几列
    pub fn columns(mut self, columns: impl IntoIterator<Item = TableColumn<T>>) -> Self {
        self.columns.extend(columns);
        self
    }

    /// 行能选中，选了哪些行放在 `value` 里：`Signal<Option<K>>` 选一行，`Signal<Vec<K>>` 选多行。不调用时行不能选中
    pub fn selection<S: TableSelection<K>>(mut self, value: Signal<S>) -> Self {
        self.selection = Some(Binding {
            read: Rc::new(move || value.with(S::keys)),
            write: Box::new(move |keys| value.set(S::from_keys(keys))),
            multiple: S::MULTIPLE,
        });
        self
    }

    /// 排序的状态放在 `value` 里，`None` 是不排序。表格只显示箭头、在点表头时改它，数据由应用自己按它排
    pub fn sort(mut self, value: Signal<Option<TableSort>>) -> Self {
        self.sort = Some(value);
        self
    }

    /// 行高（默认 32），逻辑像素
    pub fn row_height(mut self, height: impl Number) -> Self {
        self.row_height = height.to_f32().max(1.0);
        self
    }

    /// 用户改了选中（点击、键盘），参数是选中的行的 key（只能选一行时最多一个）。代码里改绑定的信号时不调用
    pub fn on_change<M>(mut self, handler: impl IntoChangeHandler<Vec<K>, M>) -> Self {
        self.changes.on_change(handler);
        self
    }

    /// 改完了：选中每次改都是改完了，和 [`Table::on_change`] 同时调用
    pub fn on_commit<M>(mut self, handler: impl IntoChangeHandler<Vec<K>, M>) -> Self {
        self.changes.on_commit(handler);
        self
    }

    /// 用户点表头改了排序
    pub fn on_sort<M>(mut self, handler: impl IntoChangeHandler<Option<TableSort>, M>) -> Self {
        self.sort_changes.on_change(handler);
        self
    }

    /// 打开一行：双击，或者键盘走到这一行时按回车
    pub fn on_row_activate(mut self, handler: impl Fn(&T) + 'static) -> Self {
        self.activate.push(Rc::new(handler));
        self
    }

    /// 用户拖动调了列宽（松手时），参数是第几列（从 0 起）和新的宽度
    pub fn on_column_resize(mut self, handler: impl Fn(usize, f32) + 'static) -> Self {
        self.resized.push(Rc::new(handler));
        self
    }

    /// 给每一行的元素再加东西（右键菜单、拖动、按数据换样子）：`row` 是这一行现在的数据
    pub fn row_element(mut self, f: impl Fn(Element, Signal<T>) -> Element + 'static) -> Self {
        self.row_element = Some(Rc::new(f));
        self
    }

    /// 禁用：变淡，不响应指针和键盘，Tab 跳过
    pub fn disabled(mut self, disabled: impl IntoProp<bool>) -> Self {
        self.disabled = Some(disabled.into_prop());
        self
    }

    /// 用句柄控制焦点；[`super::Label::target`] 用同一个句柄时点标签就让它获得焦点
    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus = Some(handle);
        self
    }

    /// 用句柄读取和控制行的滚动（滚到第几行用 [`ScrollHandle::scroll_to_index`]）
    pub fn scroll_handle(mut self, handle: ScrollHandle) -> Self {
        self.handle = Some(handle);
        self
    }

    /// 开启列宽平滑过渡：程序改列宽（[`TableState::set_column_width`]、[`TableState::reset_column_width`]、[`TableState::reset_column_widths`]）
    /// 或动态列宽信号变化时，所有列按 `curve` 从此刻宽度平滑走到目标宽度，表头和每一行始终共享同一份整像素列宽。
    /// 用户拖动分隔线和窗口改大小时依然立即跟手（拖动会自动打断进行中的动画不跳）；系统开启"减少动态效果"时直接到位
    pub fn column_transition(mut self, curve: impl Into<Curve>) -> Self {
        self.column_transition = Some(curve.into());
        self
    }

    /// 将构建好的 [`TableState`] 写进 `slot`，方便使用默认表格界面时也在外部调用 [`TableState::set_column_width`]、
    /// [`TableState::reset_column_width`] 等方法
    pub fn report_state(mut self, slot: Signal<Option<TableState<K>>>) -> Self {
        self.state_slot = Some(slot);
        self
    }

    /// 完全重做界面：不用默认的样子，自己搭，绑定的数据、选中、排序、列宽、键盘和事件都照常工作，逻辑都在 [`TableState`] 上。
    /// 样式对象的那些方法这时不起作用
    pub fn view<V: View>(mut self, view: impl FnOnce(TableState<K>) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 改外框的样子（大小、边框、圆角）
    pub fn style(mut self, style: &Style) -> Self {
        self.style = self.style.extend(style);
        self
    }

    /// 改表头这一行的样子
    pub fn header_style(mut self, style: &Style) -> Self {
        self.header = self.header.extend(style);
        self
    }

    /// 改表头下面分隔线的样子
    pub fn divider_style(mut self, style: &Style) -> Self {
        self.divider = self.divider.extend(style);
        self
    }

    /// 改表头每一格的样子
    pub fn header_cell_style(mut self, style: &Style) -> Self {
        self.header_cell = self.header_cell.extend(style);
        self
    }

    /// 改每一行的样子
    pub fn row_style(mut self, style: &Style) -> Self {
        self.row = self.row.extend(style);
        self
    }

    /// 改每个单元格的样子
    pub fn cell_style(mut self, style: &Style) -> Self {
        self.cell = self.cell.extend(style);
        self
    }

    /// 改调列宽的把手的样子
    pub fn resizer_style(mut self, style: &Style) -> Self {
        self.resizer = self.resizer.extend(style);
        self
    }

    fn construct(self) -> Element {
        let Table {
            grid,
            source,
            key,
            columns,
            selection,
            sort,
            sort_changes,
            changes,
            activate,
            resized,
            row_height,
            row_element,
            disabled,
            focus,
            handle,
            column_transition,
            state_slot,
            view,
            style,
            header,
            divider,
            header_cell,
            row: row_look,
            cell,
            resizer,
            after: _,
        } = self;
        let writable = source.writable();
        let rows = source.reader();
        let body_bounds = signal(Rect::default());
        let requested = grid.frozen_rows;
        let frozen = memo(move || {
            if requested == 0 { return 0; }
            let visible = (body_bounds.get().height / row_height).floor() as usize;
            let count = rows.with(<[T]>::len);
            requested.min(count).min(if count > visible { visible.saturating_sub(1) } else { visible })
        });
        let focus = focus.unwrap_or_default();
        let (list, horizontal) = (handle.unwrap_or_default(), ScrollHandle::new());
        let disabled = Flag::new(disabled);
        let sort = sort.unwrap_or_else(|| signal(None));
        let resized: Rc<[_]> = resized.into();

        // 列宽：可用的宽度变了、拖动或程序调了、或动态列宽信号变了都重新算。视口的大小在同一帧的布局之后写回来，改窗口大小时不差一帧
        let viewport = signal(Rect::default());
        let dragged: Vec<Signal<Option<f32>>> = columns.iter().map(|_| signal(None)).collect();
        struct ColumnSpec {
            static_w: Option<f32>,
            dyn_w: Option<Memo<f32>>,
            grow: f32,
            min: f32,
            collapsible: bool,
        }
        let col_specs: Rc<[ColumnSpec]> = columns
            .iter()
            .zip(&dragged)
            .map(|(c, &drag)| {
                let (static_w, dyn_w, collapsible) = match &c.width {
                    ColumnWidth::Static(w) => (*w, None, w.is_some_and(|v| v <= 0.0) || c.min < 24.0),
                    ColumnWidth::Dynamic(f) => {
                        let f = f.clone();
                        let m = memo(move || f().max(0.0));
                        // 动态列宽变化时清除历史手调宽，使收起/展开始终生效
                        let first = Cell::new(true);
                        Effect::new(move || {
                            let _ = m.get();
                            if !first.replace(false) && drag.get_untracked().is_some() {
                                drag.set(None);
                            }
                        });
                        (None, Some(m), true)
                    }
                };
                ColumnSpec { static_w, dyn_w, grow: c.grow, min: c.min, collapsible }
            })
            .collect();
        let target_widths = {
            let dragged = dragged.clone();
            let col_specs = col_specs.clone();
            memo(move || {
                let sizes: Vec<ColumnSize> = col_specs
                    .iter()
                    .zip(&dragged)
                    .map(|(spec, d)| {
                        let base = spec.dyn_w.map(|m| m.get()).or(spec.static_w);
                        ColumnSize { width: d.get().or(base), grow: spec.grow, min: spec.min }
                    })
                    .collect();
                column_widths(&sizes, viewport.get().width)
            })
        };
        let (widths, animator) = match column_transition {
            None => (target_widths, None),
            Some(curve) => {
                let anim = animate::ColumnAnimatorState::new(curve, target_widths.get_untracked());
                let shown = anim.borrow().shown;
                {
                    let anim = anim.clone();
                    Effect::new(move || {
                        let next = target_widths.get();
                        let vp_w = viewport.with_untracked(|r| r.width);
                        let instant = anim.borrow_mut().on_target(next, vp_w);
                        if let Some(instant) = instant {
                            shown.set(instant);
                        }
                    });
                }
                (memo(move || shown.get()), Some(anim))
            }
        };
        let total = memo(move || widths.with(|w| w.iter().sum::<f32>()));
        let columns: Rc<[LiveColumn<T>]> = columns
            .into_iter()
            .zip(dragged)
            .enumerate()
            .map(|(i, (c, dragged))| LiveColumn {
                title: reader(c.title),
                content: c.content,
                editor: c.editor,
                align: c.align,
                sort: c.sort,
                resizable: c.resizable,
                min: c.min,
                collapsible: col_specs[i].collapsible,
                dragged,
                width: memo(move || widths.with(|w| w[i])),
            })
            .collect();

        let selected = signal(Rc::new(HashSet::new()));
        if let Some(binding) = &selection {
            // 选中的 key 放进集合，每行只查一下
            let read = binding.read.clone();
            Effect::new(move || selected.set(Rc::new(read().into_iter().collect())));
        }
        let cursor = signal(None);
        let keyboard = signal(false);
        let shared = Rc::new(Shared {
            rows,
            key: key.clone(),
            columns: columns.clone(),
            selection,
            selected,
            sort,
            sort_changes,
            cursor,
            anchor: RefCell::new(None),
            hint: Cell::new(0),
            row_height,
            frozen,
            list,
            horizontal,
            focus,
            keyboard,
            changes,
            activate,
            resized,
            animator: animator.clone(),
        });
        let grid = grid.build(shared.clone(), writable, body_bounds);
        let core: Rc<dyn TableCore<K>> = shared;
        let state = TableState {
            grid,
            core: signal(core),
            selected,
            cursor,
            sort,
            keyboard,
            viewport,
            widths,
            total_width: total,
            disabled,
            focus,
            list,
            horizontal,
        };
        if let Some(slot) = state_slot {
            slot.set(Some(state));
        }
        state.watch_grid();
        if let Some(custom) = view {
            let el = custom(state);
            return match animator {
                Some(anim) => el.child(animate::animator_element(anim)),
                None => el,
            };
        }

        // 同一个 key 的内容变了：挂载着的行不重建（滚动位置、悬停、单元格里的状态都留着），只更新这一行的信号
        let live: LiveRows<T, K> = Rc::new(RefCell::new(HashMap::new()));
        {
            let (live, key) = (live.clone(), key.clone());
            Effect::new(move || {
                let changed: Vec<(Signal<T>, T)> = rows.with(|items| {
                    let live = live.borrow();
                    let mut left = live.len();
                    let mut changed = Vec::new();
                    for item in items {
                        if left == 0 {
                            break;
                        }
                        if let Some(cell) = live.get(&key(item)) {
                            left -= 1;
                            if cell.with_untracked(|current| current != item) {
                                changed.push((*cell, item.clone()));
                            }
                        }
                    }
                    changed
                });
                for (cell, item) in changed {
                    cell.set(item);
                }
            });
        }

        let row_parts = Rc::new(RowParts { row: parts::table::ROW.style().extend(&row_look), cell: parts::table::CELL.style().extend(&cell) });
        let list_view = {
            let (columns, key) = (columns.clone(), key.clone());
            move |item: T| table_row(state, &columns, &row_parts, &row_element, &live, key(&item), item)
        };
        let body = if requested == 0 {
            virtual_list(rows, move |item: &T| key(item), row_height, list_view).scroll_handle(list).accessibility_role(Role::RowGroup).grow(1).min_height(0.0)
        } else {
            let pinned = list_view.clone();
            let identify = key.clone();
            let scrolling = virtual_list(rows.skip(frozen), move |item: &T| key(item), row_height, list_view).scroll_handle(list).accessibility_role(Role::RowGroup).grow(1).min_height(0.0);
            column().grow(1).min_height(0.0).report_bounds(body_bounds)
                .each(move || rows.with(|items| items.iter().take(frozen.get()).cloned().collect()), move |item| identify(item),
                    move |item| pinned(item).height(row_height).shrink(0))
                .child(scrolling)
        };

        let body = if requested == 0 && state.selects_cells() { body.report_bounds(body_bounds) } else { body };
        let body = if state.selects_cells() { cells::attach_body_drag(state, body) } else { body };
        let header_parts = Rc::new(HeaderParts { cell: parts::table::HEADER_CELL.style().extend(&header_cell), resizer: parts::table::RESIZER.style().extend(&resizer) });
        let header_row = part(row(), &parts::table::HEADER.style(), &header, &States::new())
            .shrink(0)
            .accessibility_role(Role::Row);
        let header_row = state.columns(header_row, move |i| header_cell_element(state, i, &header_parts));
        let divider_line = part(rect(), &parts::table::DIVIDER.style(), &divider, &States::new());

        let viewport_signal = state.viewport_signal();
        let content = column()
            .width(move || state.total_width().max(viewport_signal.get().width))
            .height(pct(100))
            .child(header_row)
            .child(divider_line)
            .child(body);
        let scroller = scroll_x(content).scroll_handle(state.horizontal_scroll_handle()).report_bounds(viewport_signal).grow(1).min_height(0.0);

        let states = disabled.state(States::new(), State::Disabled);
        let root = disabled.apply(column());
        let root = part(root, &parts::table::ROOT.style(), &style, &states)
            .focus_handle(state.focus_handle())
            .focusable(true)
            .accessibility_role(if state.is_selectable() || state.selects_cells() { Role::Grid } else { Role::Table })
            .accessibility_grid_size(move || [state.row_count().saturating_add(1), state.column_count()])
            .on_keyboard_focus(move |focused| state.set_keyboard_navigating(focused))
            .on_focus(move |focused| {
                if !focused {
                    state.set_keyboard_navigating(false);
                }
            })
            .child(scroller);
        let root = match animator {
            Some(anim) => root.child(animate::animator_element(anim)),
            None => root,
        };
        let root = match state.grid.and_then(|g| g.get().direction) {
            Some(direction) => root.reading_direction(direction),
            None => root,
        };
        on_key(root, move |e| {
            let handled = state.handle_key(e);
            if handled {
                e.prevent_builtin(Builtin::SCROLL);
            }
            handled
        })
    }
}

impl<T: Clone + PartialEq + 'static, K: Clone + Eq + Hash + 'static> View for Table<T, K> {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 表格的简写，见 [`Table`]
pub fn table<T: Clone + PartialEq + 'static, K: Clone + Eq + Hash + 'static>(rows: impl IntoListSource<T>, key: impl Fn(&T) -> K + 'static) -> Table<T, K> {
    Table::new(rows, key)
}

/// 一行的部位（默认的加上使用的人给的，已经合好）
struct RowParts {
    row: Style,
    cell: Style,
}

struct HeaderParts {
    cell: Style,
    resizer: Style,
}

/// 文字的对齐对应的内容对齐
fn justify_of(align: TextAlign) -> Justify {
    match align {
        TextAlign::Center => Justify::Center,
        TextAlign::End => Justify::End,
        _ => Justify::Start,
    }
}

/// 一行
fn table_row<T: Clone + PartialEq + 'static, K: Clone + Eq + Hash + 'static>(
    state: TableState<K>,
    columns: &Rc<[LiveColumn<T>]>,
    parts: &Rc<RowParts>,
    row_element: &Option<RowElement<T>>,
    live: &LiveRows<T, K>,
    key: K,
    item: T,
) -> Element {
    let data = signal(item);
    live.borrow_mut().insert(key.clone(), data);
    {
        let (live, key) = (live.clone(), key.clone());
        on_cleanup(move || {
            let mut live = live.borrow_mut();
            if live.get(&key) == Some(&data) { live.remove(&key); }
        });
    }
    let press = Press::new();
    let at_cursor = {
        let key = key.clone();
        memo(move || !state.selects_cells() && state.is_cursor(&key))
    };
    let mut states = press.pointer_states().focused(move || at_cursor.get() && state.is_keyboard_navigating());
    let mut el = press.attach_pointer(row()).accessibility_role(Role::Row).accessibility_active(at_cursor);
    let is_selected = state.is_selectable().then(|| {
        let key = key.clone();
        memo(move || state.is_selected(&key))
    });
    if let Some(is_selected) = is_selected {
        states = states.selected(is_selected);
        el = el.accessibility_selected(is_selected);
    }
    let columns = columns.clone();
    let cell_key = key.clone();
    let cell_style = parts.cell.clone();
    if let Some(grid) = state.grid {
        let id = key.clone();
        el = el.accessibility_row_position(move || grid.get().indices.with(|indices| [indices.get(&id).copied().unwrap_or_default(), indices.len()]));
    }
    let cells = move |index: usize| {
        let column = &columns[index];
        if state.selects_cells() {
            cells::grid_cell(state, index, column, data, &cell_style, &cell_key)
        } else {
            let cell = table_cell(state, index, column, data, &cell_style, is_selected);
            cells::position(state, cell, index, Some(&cell_key))
        }
    };
    let click = move |e: &ClickEvent| {
        if !state.selects_cells() && !e.is_builtin_prevented(Builtin::ACTIVATE) {
            state.click_row(key.clone(), e.modifiers, e.clicks, e.source.into());
        }
        e.stop_propagation();
    };
    let el = part(el, &parts.row, &Style::new(), &states).align(Align::Center).builtin_handlers(|el| el.on_click(click));
    let el = state.columns(el, cells);
    match row_element {
        Some(f) => f(el, data),
        None => el,
    }
}

/// 一个单元格：放得下字的元素本身就是格子（少一层元素），自己搭的内容外面包一层。
/// 能选中的表格（网格）里是网格的格子，带着这一行的选中状态（`selected`）：Windows 的无障碍接口只从格子上报选中，
/// 行上的不报（AccessKit 还没做表格的行），读屏软件靠它知道哪些行选中了
fn table_cell<T: Clone + PartialEq + 'static, K: Clone + Eq + Hash + 'static>(
    state: TableState<K>,
    index: usize,
    column: &LiveColumn<T>,
    data: Signal<T>,
    style: &Style,
    selected: Option<Memo<bool>>,
) -> Element {
    let cell = match &column.content {
        Content::Text(value) => {
            let value = value.clone();
            text(move || data.with(|row| value(row))).max_lines(1).text_align(column.align)
        }
        Content::View(view) => row().align(Align::Center).justify(justify_of(column.align)).child(view(data)),
    };
    let cell = cells::frozen_backing(state, cell, index, selected);
    let cell = if column.collapsible {
        let collapsed = memo(move || state.column_width(index) <= 0.0);
        row()
            .width(move || state.column_width(index))
            .height(pct(100))
            .shrink(0)
            .clip(true)
            .align(Align::Center)
            .disabled(collapsed)
            .accessibility_hidden(collapsed)
            .child(cell.style(style).width(pct(100)).min_width(0.0))
    } else {
        cell.style(style).width(move || state.column_width(index)).shrink(0)
    };
    match selected {
        Some(selected) => cell.accessibility_role(Role::GridCell).accessibility_selected(selected),
        None => cell.accessibility_role(Role::Cell),
    }
}

/// 表头的一格
fn header_cell_element<K: Clone + Eq + Hash + 'static>(state: TableState<K>, index: usize, parts: &HeaderParts) -> Element {
    let press = Press::new();
    let sortable = state.column_sort_key(index).is_some();
    let collapsible = state.is_column_collapsible(index);
    let order = memo(move || state.column_sort_order(index));
    let mut states = States::new().selected(move || order.get().is_some());
    if sortable {
        states = press.pointer_states().selected(move || order.get().is_some());
    }
    let align = state.column_align(index);
    let title = text(move || state.column_title(index)).max_lines(1).shrink(1).min_width(0.0).text_align(align);
    let inner_width = if collapsible {
        row().width(pct(100)).min_width(0.0)
    } else {
        row().width(move || state.column_width(index)).shrink(0)
    };
    let inner_width = cells::frozen_backing(state, inner_width, index, None);
    let mut el = part(inner_width.align(Align::Center).justify(justify_of(align)), &parts.cell, &Style::new(), &states)
        .accessibility_role(Role::ColumnHeader)
        .child(title);
    if sortable {
        use aureole_core::accessibility::SortDirection;
        el = el.accessibility_sort_direction(move || order.get().map(|sort| match sort {
            SortOrder::Ascending => SortDirection::Ascending,
            SortOrder::Descending => SortDirection::Descending,
        }));
        el = on_activate(press.attach_pointer(el), move |source| {
            state.toggle_sort_column(index, source);
        })
        .child_when(move || order.get() == Some(SortOrder::Ascending), || sort_mark(crate::icons::UP.clone()))
        .child_when(move || order.get() == Some(SortOrder::Descending), || sort_mark(crate::icons::DOWN.clone()));
    }
    if state.selects_cells() && !aureole_core::theme::is_unstyled() {
        el = el.child(cells::column_rule(state, index, None));
    }
    if state.is_column_resizable(index) {
        el = el.child(resize_grip(state, index, parts));
    }
    let el = if collapsible {
        let collapsed = memo(move || state.column_width(index) <= 0.0);
        row()
            .width(move || state.column_width(index))
            .height(pct(100))
            .shrink(0)
            .clip(true)
            .disabled(collapsed)
            .accessibility_hidden(collapsed)
            .child(el)
    } else {
        el
    };
    cells::header(state, el, index)
}

/// 表头里表示排序方向的小箭头
fn sort_mark(shape: VectorPath) -> Element {
    path(shape).size(12, 12).shrink(0).margin_left(4).stroke(Stroke::new(2.4).round())
}

/// 调列宽的把手：贴着表头这一格的右边
fn resize_grip<K: Clone + Eq + Hash + 'static>(state: TableState<K>, index: usize, parts: &HeaderParts) -> Element {
    let press = Press::new();
    let started = Cell::new(0.0f32);
    let grip = press.attach_pointer(rect()).inset_top(0).inset_right(0).height(pct(100)).cursor(Cursor::ColumnResize).accessibility_hidden(true);
    part(grip, &parts.resizer, &Style::new(), &press.pointer_states())
        .on_pointer_down(move || {
            state.begin_column_drag(index);
        })
        .on_pointer_up(move || {
            state.end_column_drag();
        })
        .on_pointer_cancel(move || {
            state.end_column_drag();
        })
        .on_drag(move |e: &DragEvent| match e.phase {
            GesturePhase::Start => {
                let start = state.begin_column_drag(index);
                started.set(start);
                if e.translation[0] != 0.0 {
                    without_animation(|| state.set_column_width(index, start + e.translation[0]));
                }
            }
            GesturePhase::Move => without_animation(|| state.set_column_width(index, started.get() + e.translation[0])),
            GesturePhase::End => {
                state.end_column_drag();
                state.commit_column_resize(index);
            }
            GesturePhase::Cancel => state.end_column_drag(),
        })
        .builtin_handlers(|el| el.on_click(|e: &ClickEvent| e.stop_propagation()))
}
