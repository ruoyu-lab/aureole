//! 纯文字列表的逻辑数据源。只在选区两端保留键；复制时才读跨过的未挂载行。
use super::{IntoListSource, IntoRowHeights, ListReader, indexed_list};
use crate::{Element, text};
use std::cell::Cell;
use std::hash::Hash;
use std::rc::Rc;

pub(crate) type Bookmark = Rc<dyn Fn() -> Option<usize>>;

type LineRange = ((usize, usize), (usize, usize));

pub(crate) struct TextRows {
    pub copy: Box<dyn Fn(LineRange) -> Option<String>>,
    pub len: Box<dyn Fn() -> usize>,
    pub locate: Rc<dyn Fn(usize) -> Option<Bookmark>>,
    pub read: Rc<dyn Fn(usize) -> Option<String>>,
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
/// `content` 也用于复制屏幕外的文字，应当是无副作用的纯函数。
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
    let copy = Box::new(move |((lo, start), (hi, end)): LineRange| {
        items.with(|rows| {
            let mut output = String::new();
            for (offset, item) in rows.get(lo..=hi)?.iter().enumerate() {
                let line = content(item);
                let left = if offset == 0 { line.floor_char_boundary(start) } else { 0 };
                let right = if offset == hi - lo { line.floor_char_boundary(end) } else { line.len() };
                if offset != 0 {
                    output.push('\n');
                }
                output.push_str(&line[left..right]);
            }
            (!output.is_empty()).then_some(output)
        })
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
        Some(TextRows { len: Box::new(move || items.with(<[T]>::len)), locate, read, copy });
    list
}
