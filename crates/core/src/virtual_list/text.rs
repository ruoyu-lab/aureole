//! 纯文字列表的逻辑数据源。只在选区两端保留键；复制时才读跨过的未挂载行。
use super::{IntoListSource, IntoRowHeights, ListReader, indexed_list};
use crate::{Element, text};
use reactive::{Memo, OwnedScope, memo};
use std::cell::{Cell, RefCell};
use std::hash::Hash;
use std::rc::Rc;

pub(crate) type Bookmark = Rc<dyn Fn() -> Option<usize>>;

type LineRange = ((usize, usize), (usize, usize));

// 短选区直接取。单个视口最多保留一个 256 KiB 的复制缓冲，按实际分配容量计。
const DIRECT_ROWS: usize = 32;
const MAX_RETAINED: usize = 256 * 1024;

type Collect = dyn Fn(LineRange, &mut String);

// 每个视口只保存最近一次多行复制。依赖列表、跳过的行数和行文本里读取的信号，
// 失效后直到再次复制才重算，不在编辑或滚动时拼接整段文字。
struct LastCopy {
    range: LineRange,
    refresh: Memo<()>,
    buffer: Rc<RefCell<String>>,
    _scope: OwnedScope,
}

pub(crate) struct TextRows {
    collect: Rc<Collect>,
    last: Option<LastCopy>,
    pub len: Box<dyn Fn() -> usize>,
    pub locate: Rc<dyn Fn(usize) -> Option<Bookmark>>,
    pub read: Rc<dyn Fn(usize) -> Option<String>>,
}

impl TextRows {
    pub(crate) fn clear_copy(&mut self) {
        self.last = None;
    }

    pub(crate) fn copy(&mut self, range: LineRange) -> Option<String> {
        let ((lo, _), (hi, _)) = range;
        if hi.saturating_sub(lo) < DIRECT_ROWS {
            self.clear_copy();
            let mut text = String::new();
            (self.collect)(range, &mut text);
            return (!text.is_empty()).then_some(text);
        }
        if self.last.as_ref().is_none_or(|last| last.range != range) {
            let collect = self.collect.clone();
            let scope = OwnedScope::new();
            let buffer = Rc::new(RefCell::new(String::new()));
            let target = buffer.clone();
            // 只用派生值追踪依赖。变更时复用旧缓冲，不需要构建和比较两个完整字符串。
            let refresh = scope.run(|| memo(move || {
                let mut output = target.borrow_mut();
                output.clear();
                collect(range, &mut output);
            }));
            self.last = Some(LastCopy { range, refresh, buffer, _scope: scope });
        }
        let last = self.last.as_ref()?;
        last.refresh.get_untracked();
        let text = last.buffer.borrow();
        if !text.is_empty() && text.capacity() <= MAX_RETAINED {
            return Some(text.clone());
        }
        drop(text);
        let text = last.buffer.take();
        self.clear_copy();
        (!text.is_empty()).then_some(text)
    }
}

fn locator<T: 'static, K: Eq + 'static>(items: ListReader<T>, key: Rc<dyn Fn(&T) -> K>, index: usize, id: K) -> Bookmark {
    let hint = Cell::new(index);
    Rc::new(move || {
        items.with(|rows| {
            if rows.get(hint.get()).is_some_and(|row| key(row) == id) {
                return Some(hint.get());
            }
            let index = rows.iter().position(|row| key(row) == id)?;
            hint.set(index);
            Some(index)
        })
    })
}

/// 可跨屏选取、复制和全选的虚拟文字列表。每项生成一段普通文字，键须唯一稳定。
/// 只挂载视口附近的行；键移位后按键重定位，删除任一端点会清空选区。
/// `content` 也用于复制屏幕外的文字，应当是无副作用的纯函数。重复复制长选区可复用结果，
/// 动态文字应通过响应式读取取得，以便内容变化后使复制结果失效。
pub fn virtual_text_list<T, K>(
    items: impl IntoListSource<T>,
    key: impl Fn(&T) -> K + 'static,
    height: impl IntoRowHeights<T>,
    content: impl Fn(&T) -> String + 'static,
) -> Element
where
    T: Clone + 'static,
    K: Eq + Hash + 'static,
{
    let items = items.into_list_source().reader();
    let key: Rc<dyn Fn(&T) -> K> = Rc::new(key);
    let keys = key.clone();
    let lookup = key.clone();
    let locate = Rc::new(move |index| {
        let id = items.with(|rows| rows.get(index).map(&*lookup))?;
        Some(locator(items, lookup.clone(), index, id))
    });
    let content = Rc::new(content);
    let render = content.clone();
    let read = Rc::new(move |index| items.with(|rows| rows.get(index).map(&*render)));
    let collect = Rc::new(move |((lo, start), (hi, end)): LineRange, output: &mut String| {
        items.with(|rows| {
            let Some((first, rest)) = rows.get(lo..=hi).and_then(|rows| rows.split_first()) else { return };
            let first = content(first);
            let left = first.floor_char_boundary(start);
            let Some((last, middle)) = rest.split_last() else {
                let right = first.floor_char_boundary(end);
                if left < right { output.push_str(&first[left..right]); }
                return;
            };
            // 先按两端估算整段容量，再写入首行，避免从首行的小字符串扩容。
            let width = (first.len() - left).max(end).min(64) + 1;
            output.reserve((rest.len() + 1).saturating_mul(width).min(MAX_RETAINED * 2));
            output.push_str(&first[left..]);
            for item in middle {
                output.push('\n');
                output.push_str(&content(item));
            }
            output.push('\n');
            let line = content(last);
            output.push_str(&line[..line.floor_char_boundary(end)]);
        });
    });
    let display = read.clone();
    let mut list = indexed_list(
        items,
        move |item| keys(item),
        height,
        move |i, item| {
            let at = locator(items, key.clone(), i, key(&item));
            let display = display.clone();
            text(move || at().and_then(|i| display(i)).unwrap_or_default())
        },
    )
    .selection_root(true);
    list.scroll.as_mut().expect("列表带滚动视口").text_rows =
        Some(TextRows { len: Box::new(move || items.with(<[T]>::len)), locate, read, collect, last: None });
    list
}
