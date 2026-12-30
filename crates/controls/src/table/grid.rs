//! 在表格上增加按单元格选择、编辑和重排。列号始终按声明顺序，只有几何和键盘按显示顺序。
use super::*;
use crate::Stored;
use aureole_core::{ReadingDirection, clipboard as system_clipboard};

/// 用行键和列声明下标标识的单元格，排序和重排不会改变其身份。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableCell<K> {
    /// 业务行键。
    pub row: K,
    /// 声明列号，从零起。
    pub column: usize,
}

impl<K> TableCell<K> {
    /// 给出行键和声明列号。
    pub fn new(row: K, column: usize) -> Self { Self { row, column } }
}

/// 矩形选区，两端都包括。按住 Shift 时保持锚点，移动活动端。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRange<K> {
    /// 选区起点。
    pub anchor: TableCell<K>,
    /// 键盘导航或拖动到的格子。
    pub focus: TableCell<K>,
}

impl<K: Clone> TableRange<K> {
    /// 只选一个格子。
    pub fn single(row: K, column: usize) -> Self {
        let focus = TableCell::new(row, column);
        Self { anchor: focus.clone(), focus }
    }
}

/// 编辑和剪贴板操作失败。校验失败时保留原始输入和校验消息。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TableError {
    /// 没有有效选区。
    NoSelection,
    /// 数据或列已移除，或粘贴范围超出表格。
    OutOfBounds,
    /// 表格禁用、目标列只读或数据源没有写回处理器。
    ReadOnly,
    /// 剪贴板不可用。
    Clipboard,
    /// 引号未闭合或各行列数不同。
    InvalidText,
    /// 编辑会改变行键。
    KeyChanged,
    /// 应用的列校验失败。
    InvalidValue {
        /// 数据行下标，从零起。
        row: usize,
        /// 列声明下标，从零起。
        column: usize,
        /// 原始错误文案。
        message: String,
    },
}

impl std::fmt::Display for TableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidValue { message, .. } => f.write_str(message),
            _ => write!(f, "{self:?}"),
        }
    }
}
impl std::error::Error for TableError {}

pub(super) type Editor<T> = Rc<dyn Fn(&mut T, &str) -> Result<(), String>>;
// 单值填充只保留一份原始文本，行列范围由目标选区给出。
type Apply = Box<dyn Fn(std::ops::Range<usize>, &[usize], &[Vec<String>]) -> Result<(), TableError>>;
type Extract = Box<dyn Fn(usize, usize, &[usize]) -> Result<String, TableError>>;

pub(super) struct Options<T, K: 'static> {
    pub selection: Option<Signal<Option<TableRange<K>>>>,
    pub order: Option<Signal<Vec<usize>>>,
    pub frozen_rows: usize,
    pub frozen_columns: usize,
    pub direction: Option<Prop<ReadingDirection>>,
    pub edited: Option<Box<dyn Fn(Vec<T>)>>,
    pub error: Option<Box<dyn Fn(TableError)>>,
}

impl<T, K> Default for Options<T, K> {
    fn default() -> Self {
        Self { selection: None, order: None, frozen_rows: 0, frozen_columns: 0, direction: None, edited: None, error: None }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Area {
    pub top: usize,
    pub left: usize,
    pub bottom: usize,
    pub right: usize,
}

pub(super) struct Grid<K: 'static> {
    pub selection: Option<Signal<Option<TableRange<K>>>>,
    pub indices: Memo<HashMap<K, usize>>,
    pub area: Memo<Option<Area>>,
    pub order: Memo<Vec<usize>>,
    pub reorder: Option<Signal<Vec<usize>>>,
    pub frozen_rows: Memo<usize>,
    pub body: Signal<Rect>,
    pub frozen_columns: usize,
    pub direction: Option<Memo<ReadingDirection>>,
    pub editing: Signal<Option<TableCell<K>>>,
    pub draft: Signal<String>,
    pub error: Signal<Option<TableError>>,
    pub editable: Vec<bool>,
    on_error: Option<Box<dyn Fn(TableError)>>,
    extract: Extract,
    apply: Apply,
}

fn valid_order(order: Option<Signal<Vec<usize>>>, count: usize) -> Vec<usize> {
    let mut seen = vec![false; count];
    let mut result = Vec::with_capacity(count);
    if let Some(order) = order {
        order.with(|cols| {
            for &i in cols {
                if i < count && !std::mem::replace(&mut seen[i], true) {
                    result.push(i);
                }
            }
        });
    }
    result.extend((0..count).filter(|&i| !seen[i]));
    result
}

impl<T: Clone + PartialEq + 'static, K: Clone + Eq + Hash + 'static> Options<T, K> {
    pub fn build(
        self, shared: Rc<Shared<T, K>>, writable: Option<Signal<Vec<T>>>, body: Signal<Rect>,
    ) -> Option<Stored<Grid<K>>> {
        let Self { selection, order: reorder, frozen_rows, frozen_columns, direction, edited, error } = self;
        let columns = &shared.columns;
        let can_write = edited.is_some() || writable.is_some();
        let editable: Vec<_> = columns.iter().map(|c| can_write && c.editor.is_some() && matches!(c.content, Content::Text(_))).collect();
        let selection = selection.or_else(|| editable.contains(&true).then(|| signal(None)));
        if selection.is_none() && reorder.is_none() && frozen_rows == 0 && frozen_columns == 0 && direction.is_none() {
            return None;
        }
        let count = columns.len();
        let order = memo(move || valid_order(reorder, count));
        let rows = shared.rows;
        let key = shared.key.clone();
        let indices = memo(move || rows.with(|items| items.iter().enumerate().map(|(i, row)| (key(row), i)).collect::<HashMap<_, _>>()));
        let area = memo(move || {
            let range = selection?.get()?;
            let row = |k: &K| indices.with(|map| map.get(k).copied());
            let col = |n| order.with(|v| v.iter().position(|&i| i == n));
            let (a, b) = (row(&range.anchor.row)?, row(&range.focus.row)?);
            let (x, y) = (col(range.anchor.column)?, col(range.focus.column)?);
            Some(Area { top: a.min(b), bottom: a.max(b), left: x.min(y), right: x.max(y) })
        });
        let frozen_rows = shared.frozen;
        let direction = direction.map(|value| memo(value.into_reader()));
        let source = shared.clone();
        let extract = Box::new(move |start: usize, end: usize, columns: &[usize]| {
            rows.with(|items| {
                let slice = items.get(start..=end).ok_or(TableError::OutOfBounds)?;
                let mut out = String::new();
                for (i, row) in slice.iter().enumerate() {
                    if i > 0 { out.push('\n'); }
                    for (j, &index) in columns.iter().enumerate() {
                        if j > 0 { out.push('\t'); }
                        let Content::Text(value) = &source.columns[index].content else { return Err(TableError::ReadOnly) };
                        clipboard::field('\t', &mut out, &value(row));
                    }
                }
                Ok(out)
            })
        });
        let apply = Box::new(move |target: std::ops::Range<usize>, columns: &[usize], fields: &[Vec<String>]| {
            // 只克隆受影响的行，调用应用前结束对数据源的借用。先验证整个矩形，再一次通知。
            let mut changes = rows.with(|items| items.get(target.clone()).map(<[T]>::to_vec)).ok_or(TableError::OutOfBounds)?;
            let fill = fields.len() == 1 && fields[0].len() == 1;
            for (i, item) in changes.iter_mut().enumerate() {
                let key = (shared.key)(item);
                for (j, &col) in columns.iter().enumerate() {
                    let text = if fill { &fields[0][0] } else { &fields[i][j] };
                    let editor = shared.columns[col].editor.as_ref().ok_or(TableError::ReadOnly)?;
                    editor(item, text).map_err(|message| TableError::InvalidValue { row: target.start + i, column: col, message })?;
                }
                if (shared.key)(item) != key { return Err(TableError::KeyChanged); }
            }
            // 用户转换器可能同步触发其他状态变化。数据源移动、删除行时不能按旧位置写回。
            let valid = rows.with(|items| items.get(target.clone()).is_some_and(|current| {
                current.iter().zip(&changes).all(|(a, b)| (shared.key)(a) == (shared.key)(b))
            }));
            if !valid { return Err(TableError::OutOfBounds); }
            if let Some(handler) = &edited {
                handler(changes);
            } else if let Some(writable) = writable {
                writable.update(|all| {
                    for (item, row) in all[target].iter_mut().zip(changes) { *item = row; }
                });
            } else {
                return Err(TableError::ReadOnly);
            }
            Ok(())
        });
        Some(Stored::new(Grid {
            selection, indices, area, order, reorder, frozen_rows, frozen_columns, direction, body,
            editing: signal(None), draft: signal(String::new()), error: signal(None), editable, on_error: error, extract, apply,
        }))
    }
}

impl<T: 'static> TableColumn<T> {
    /// 给文字列设置编辑转换器。修改传入的临时副本，失败返回可展示的本地化错误文案。
    /// 转换器不应修改外部状态或行键。自定义视图列继续由自己的控件处理输入。
    pub fn editor(mut self, editor: impl Fn(&mut T, &str) -> Result<(), String> + 'static) -> Self {
        self.editor = Some(Rc::new(editor));
        self
    }
}

impl<T: Clone + PartialEq + 'static, K: Clone + Eq + Hash + 'static> Table<T, K> {
    /// 绑定单元格矩形选区。启用时点击和键盘导航以格为单位。
    pub fn cell_selection(mut self, value: Signal<Option<TableRange<K>>>) -> Self {
        self.grid.selection = Some(value);
        self
    }

    /// 绑定显示顺序并启用表头拖动重排。按声明下标排列，忽略重复和越界值，遗漏的列追加在末尾。
    pub fn column_order(mut self, value: Signal<Vec<usize>>) -> Self {
        self.grid.order = Some(value);
        self
    }

    /// 冻结开头的若干数据行。内容放不下时给滚动区留出至少一行。
    pub fn frozen_rows(mut self, count: usize) -> Self {
        self.grid.frozen_rows = count;
        self
    }

    /// 冻结阅读方向起点的若干列，按当前显示顺序计算。
    pub fn frozen_columns(mut self, count: usize) -> Self {
        self.grid.frozen_columns = count;
        self
    }

    /// 同时设置表格布局、键盘导航和冻结列的阅读方向。
    pub fn reading_direction(mut self, direction: impl IntoProp<ReadingDirection>) -> Self {
        self.grid.direction = Some(direction.into_prop());
        self
    }

    /// 校验通过后一次交出改好的行，按显示顺序排列。使用此方法时由应用按业务键写回数据。
    /// 直接传入可写行信号时默认自动写回，派生数据需指定此处理器。
    pub fn on_edit(mut self, handler: impl Fn(Vec<T>) + 'static) -> Self {
        self.grid.edited = Some(Box::new(handler));
        self
    }

    /// 编辑或粘贴失败时调用，适合向用户展示本地化提示。
    pub fn on_edit_error(mut self, handler: impl Fn(TableError) + 'static) -> Self {
        self.grid.error = Some(Box::new(handler));
        self
    }
}

impl<K: Clone + Eq + Hash + 'static> TableState<K> {
    pub(super) fn watch_grid(self) {
        let Some(grid) = self.grid else { return };
        let grid = grid.get();
        if let Some(direction) = grid.direction {
            // 只在方向或可滚动宽度变化时重定位。普通滚动不能触发这个副作用。
            let last = Cell::new(None);
            Effect::new(move || {
                let rtl = direction.get() == ReadingDirection::Rtl;
                let max = self.horizontal.max_offset()[0];
                let old = last.replace(Some(rtl));
                if old != Some(rtl) || (rtl && max > 0. && untracked(|| self.horizontal.offset_x()) == 0.) {
                    self.horizontal.jump_to(if rtl { max } else { 0. }, 0.);
                }
            });
        }
        let Some(range) = grid.selection else { return };
        Effect::new(move || {
            let selection = range.get();
            if selection.is_some() && grid.area.get().is_none() {
                range.set(None);
                self.cursor.set(None);
            }
            if self.is_disabled() || grid.editing.with(|cell| cell.is_some() && cell.as_ref() != selection.as_ref().map(|s| &s.focus)) {
                grid.editing.set_if_changed(None);
            }
        });
    }

    pub(super) fn selects_cells(self) -> bool {
        self.grid.is_some_and(|g| g.get().selection.is_some())
    }

    pub(super) fn rtl(self) -> bool {
        self.grid.and_then(|g| g.get().direction).is_some_and(|d| d.get() == ReadingDirection::Rtl)
    }

    /// 当前显示顺序中的列声明下标。
    pub fn column_order(self) -> Vec<usize> {
        self.grid.map_or_else(|| (0..self.column_count()).collect(), |g| g.get().order.get())
    }

    /// 将某个声明列移动到指定的显示位置。未绑定列顺序、禁用或越界时不移动。
    pub fn move_column(self, column: usize, to: usize) -> bool {
        let Some(order) = self.grid.and_then(|g| g.get().reorder) else { return false };
        if self.is_disabled_untracked() { return false; }
        let mut cols = self.column_order();
        let Some(from) = cols.iter().position(|&i| i == column) else { return false };
        if from == to || to >= cols.len() { return false; }
        cols.remove(from);
        cols.insert(to, column);
        order.set(cols);
        true
    }

    /// 当前选区，响应式。
    pub fn cell_selection(self) -> Option<TableRange<K>> {
        self.grid.and_then(|g| g.get().selection).and_then(|s| s.get())
    }

    /// 最近一次编辑或剪贴板操作的错误。下次成功或取消编辑时清除。
    pub fn edit_error(self) -> Option<TableError> {
        self.grid.and_then(|g| g.get().error.get())
    }

    fn result<R>(self, value: Result<R, TableError>) -> Result<R, TableError> {
        if let Some(g) = self.grid {
            let grid = g.get();
            grid.error.set_if_changed(value.as_ref().err().cloned());
            if let Err(error) = &value && let Some(report) = &grid.on_error {
                report(error.clone());
            }
        }
        value
    }

    /// 选中一个格子，或以原锚点为起点扩展矩形选区。成功时让活动端滚进视口。
    pub fn select_cell(self, row: K, column: usize, extend: bool) -> bool {
        let Some(g) = self.grid else { return false };
        let grid = g.get();
        let Some(selection) = grid.selection else { return false };
        if self.is_disabled_untracked() || column >= self.column_count() { return false; }
        let Some(i) = grid.indices.with_untracked(|m| m.get(&row).copied()) else { return false };
        let focus = TableCell::new(row.clone(), column);
        let anchor = selection.with_untracked(|s| s.as_ref().filter(|_| extend).map(|s| s.anchor.clone())).unwrap_or_else(|| focus.clone());
        reactive::batch(|| {
            selection.set_if_changed(Some(TableRange { anchor, focus }));
            self.cursor.set_if_changed(Some(row));
        });
        self.reveal_row(i);
        self.reveal_column(column);
        true
    }

    pub(super) fn column_offset(self, column: usize) -> (usize, f32) {
        let Some(grid) = self.grid else { return (0, 0.0) };
        grid.get().order.with(|order| {
            let slot = order.iter().position(|&index| index == column).unwrap_or(0);
            (slot, order[..slot].iter().map(|&index| self.column_width(index)).sum())
        })
    }

    pub(super) fn pinned(self, column: usize) -> Option<f32> {
        let count = self.grid?.get().frozen_columns;
        if count == 0 { return None; }
        let (slot, x) = self.column_offset(column);
        let w = self.viewport.get().width;
        // 至少留得下末尾的活动列，避免窄窗口只露出冻结区。
        let reserve = (self.total_width() - x - self.column_width(column)).clamp(0.0, MIN_COLUMN);
        (slot < count && x + self.column_width(column) + reserve <= w).then_some(x)
    }

    fn reveal_column(self, column: usize) {
        if self.pinned(column).is_some() { return; }
        let width = self.horizontal.viewport_size()[0];
        if width <= 0.0 { return; }
        let order = self.column_order();
        let frozen: f32 = order.iter().take_while(|&&i| self.pinned(i).is_some()).map(|&i| self.column_width(i)).sum();
        let (_, start) = self.column_offset(column);
        let len = self.column_width(column);
        let max = (self.total_width() - width).max(0.);
        let rtl = self.rtl();
        let offset = if rtl { max - self.horizontal.offset_x() } else { self.horizontal.offset_x() };
        let target = if start < offset + frozen { start - frozen }
            else if start + len > offset + width { (start + len - width).min(start - frozen) }
            else { return };
        let target = target.clamp(0., max);
        self.horizontal.jump_to(if rtl { max - target } else { target }, 0.);
    }

    /// 将选区按显示顺序编码成带制表符和换行的文字，保留字段内的分隔符和双引号。
    pub fn copy_cells(self) -> Result<String, TableError> {
        if self.is_disabled_untracked() { return Err(TableError::ReadOnly); }
        let grid = self.grid.ok_or(TableError::NoSelection)?.get();
        let area = grid.area.get().ok_or(TableError::NoSelection)?;
        let order = grid.order.get();
        (grid.extract)(area.top, area.bottom, &order[area.left..=area.right])
    }

    /// 从选区左上角开始粘贴。单个值填满选区，矩阵按自身大小写入。任何错误都不会写回部分数据。
    pub fn paste_cells(self, text: &str) -> Result<(), TableError> {
        self.result(self.apply_text(text, false))
    }

    fn apply_text(self, text: &str, editing: bool) -> Result<(), TableError> {
        if self.is_disabled_untracked() { return Err(TableError::ReadOnly); }
        let grid = self.grid.ok_or(TableError::NoSelection)?.get();
        let area = grid.area.get().ok_or(TableError::NoSelection)?;
        let order = grid.order.get();
        let rows = self.row_count();
        let fields = if editing { vec![vec![text.to_owned()]] }
            else { clipboard::parse('\t', text, rows.saturating_sub(area.top), order.len().saturating_sub(area.left))? };
        let (height, width) = if !editing && fields.len() == 1 && fields[0].len() == 1 {
            (area.bottom - area.top + 1, area.right - area.left + 1)
        } else {
            (fields.len(), fields[0].len())
        };
        let columns = order.get(area.left..area.left + width).ok_or(TableError::OutOfBounds)?;
        if columns.iter().any(|&col| !grid.editable[col]) { return Err(TableError::ReadOnly); }
        let first = self.row_key(area.top).ok_or(TableError::OutOfBounds)?;
        let last = self.row_key(area.top + height - 1).ok_or(TableError::OutOfBounds)?;
        (grid.apply)(area.top..area.top + height, columns, &fields)?;
        if let Some(selection) = grid.selection {
            selection.set_if_changed(Some(TableRange {
                anchor: TableCell::new(first, columns[0]),
                focus: TableCell::new(last, columns[columns.len() - 1]),
            }));
        }
        Ok(())
    }

    /// 活动格开始编辑，返回可绑定到输入框的草稿。只读列或没有选区时返回空。
    pub fn begin_edit(self) -> Option<Signal<String>> {
        if self.is_disabled_untracked() { return None; }
        let grid = self.grid?.get();
        let cell = self.cell_selection()?.focus;
        if !grid.editable.get(cell.column).copied().unwrap_or(false) { return None; }
        let value = self.cell_text(&cell.row, cell.column)?;
        self.select_cell(cell.row.clone(), cell.column, false);
        grid.error.set(None);
        grid.draft.set(value);
        grid.editing.set(Some(cell));
        Some(grid.draft)
    }

    /// 提交草稿。校验失败时保留编辑器。
    pub fn commit_edit(self) -> Result<(), TableError> {
        let grid = self.grid.ok_or(TableError::NoSelection)?.get();
        let editing = grid.editing.get().ok_or(TableError::NoSelection)?;
        if self.cell_selection() != Some(TableRange::single(editing.row, editing.column)) {
            return Err(TableError::NoSelection);
        }
        self.result(self.apply_text(&grid.draft.get_untracked(), true))?;
        self.cancel_edit();
        Ok(())
    }

    /// 放弃草稿。
    pub fn cancel_edit(self) {
        if let Some(g) = self.grid {
            let grid = g.get();
            grid.editing.set_if_changed(None);
            grid.error.set_if_changed(None);
        }
    }

    pub(super) fn next_editable(self, reverse: bool) -> Option<TableCell<K>> {
        let grid = self.grid?.get();
        let cell = grid.editing.get()?;
        let mut row = grid.indices.with(|map| map.get(&cell.row).copied())?;
        let cols = grid.order.get();
        let mut position = cols.iter().position(|&col| col == cell.column)?;
        for _ in 0..cols.len() {
            if reverse && position == 0 {
                row = row.checked_sub(1)?;
                position = cols.len() - 1;
            } else if !reverse && position + 1 == cols.len() {
                row += 1;
                position = 0;
            } else if reverse {
                position -= 1;
            } else {
                position += 1;
            }
            if grid.editable[cols[position]] {
                return Some(TableCell::new(self.row_key(row)?, cols[position]));
            }
        }
        None
    }

    pub(super) fn grid_key(self, e: &KeyEvent) -> bool {
        if e.composing || !self.focus.is_focused() || e.modifiers.has_alt() { return false; }
        let len = self.row_count();
        let order = self.column_order();
        if len == 0 || order.is_empty() { return false; }
        let select = |row, col, extend| self.row_key(row).is_some_and(|key| self.select_cell(key, order[col], extend));
        let primary = e.has_primary_modifier();
        let shift = e.modifiers.has_shift();
        if let Key::Character(c) = &e.key && primary {
            if c.eq_ignore_ascii_case("a") {
                select(0, 0, false);
                select(len - 1, order.len() - 1, true);
            } else if c.eq_ignore_ascii_case("c") {
                let _ = self.result(self.copy_cells().and_then(|text| system_clipboard::write_text(text).then_some(()).ok_or(TableError::Clipboard)));
            } else if c.eq_ignore_ascii_case("v") {
                let _ = self.result(system_clipboard::read_text().ok_or(TableError::Clipboard).and_then(|text| self.apply_text(&text, false)));
            } else { return false; }
            return true;
        }
        let Key::Named(key) = e.key else { return false };
        if key == NamedKey::Escape {
            self.cancel_edit();
            if let Some(selection) = self.grid.and_then(|g| g.get().selection) { selection.set(None); }
            self.cursor.set(None);
            return true;
        }
        let current = self.cell_selection();
        let (mut row, mut col) = current.as_ref().and_then(|s| {
            Some((self.grid?.get().indices.with(|m| m.get(&s.focus.row).copied())?, order.iter().position(|&i| i == s.focus.column)?))
        }).unwrap_or_default();
        let page = (self.list.viewport_size()[1] / self.row_height()).floor().max(1.) as usize;
        match key {
            NamedKey::Enter | NamedKey::F2 => return self.begin_edit().is_some(),
            NamedKey::Delete | NamedKey::Backspace if current.is_some() => { let _ = self.paste_cells(""); return true; }
            NamedKey::ArrowLeft | NamedKey::ArrowRight => {
                let forward = (key == NamedKey::ArrowRight) != self.rtl();
                col = if forward { (col + 1).min(order.len() - 1) } else { col.saturating_sub(1) };
            }
            NamedKey::ArrowUp => row = row.saturating_sub(1),
            NamedKey::ArrowDown => row = (row + 1).min(len - 1),
            NamedKey::PageUp => row = row.saturating_sub(page),
            NamedKey::PageDown => row = row.saturating_add(page).min(len - 1),
            NamedKey::Home => { col = 0; if primary { row = 0; } }
            NamedKey::End => { col = order.len() - 1; if primary { row = len - 1; } }
            _ => return false,
        }
        if current.is_none() && !matches!(key, NamedKey::Home | NamedKey::End) { return select(0, 0, false); }
        select(row, col, shift)
    }
}
