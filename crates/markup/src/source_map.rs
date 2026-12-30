//! 预览里的控件和源码的对应：每个声明的元素挂载时登记，卸载时去掉。编辑器用它从光标找到控件、从屏幕上的一点找到声明。

use std::cell::RefCell;
use std::rc::Rc;

use aureole_core::{Element, Rect, State};
use markup_syntax::Span;
use reactive::{Signal, on_cleanup, signal, untracked};

/// 一个声明的元素：源码在哪、此刻画在窗口的哪里
#[derive(Clone, Debug, PartialEq)]
pub struct SourceNode {
    /// 所在文件，和 [`crate::HotSession`] 用同一套标识
    pub path: String,
    /// 声明在源码里的 UTF-8 字节范围
    pub start: usize,
    /// 范围的结尾，不含
    pub end: usize,
    /// 在窗口里的位置，算上滚动和变换
    pub bounds: Rect,
}

struct Entry {
    id: u64,
    path: Rc<str>,
    locate: Rc<dyn Fn() -> Option<Span>>,
    bounds: Signal<Rect>,
}

#[derive(Default)]
struct Entries {
    next: u64,
    list: Vec<Entry>,
}

/// 预览里的元素和源码的对应，交给 [`crate::ViewBindings::source_map`]。查询都是响应式的：
/// 元素增减、移动、滚动以后，读过它的绑定跟着更新；只改了声明在源码里的位置时不通知，重新载入以后再查一次。
/// 归创建它的作用域所有。
#[derive(Clone, Copy)]
pub struct SourceMap {
    entries: Signal<Rc<RefCell<Entries>>>,
    /// 元素增减时递增
    changed: Signal<u64>,
    /// 固定显示哪个声明的哪个状态
    shown: Signal<Option<(String, usize, State)>>,
}

impl Default for SourceMap {
    fn default() -> Self {
        Self::new()
    }
}

impl SourceMap {
    /// 空的对应表
    pub fn new() -> Self {
        Self { entries: signal(Rc::default()), changed: signal(0), shown: signal(None) }
    }

    /// 盖住窗口里这一点的最里层元素：几个都盖住时取面积最小的，一样大时取后挂载的
    pub fn at(&self, point: [f32; 2]) -> Option<SourceNode> {
        self.changed.get();
        let entries = self.entries.get();
        let entries = entries.borrow();
        let area = |r: Rect| r.width * r.height;
        let mut best: Option<(&Entry, Rect)> = None;
        for entry in &entries.list {
            let bounds = entry.bounds.get();
            if bounds.contains(point) && best.is_none_or(|(_, b)| area(bounds) <= area(b)) {
                best = Some((entry, bounds));
            }
        }
        best.and_then(|(entry, bounds)| entry.node(bounds))
    }

    /// `path` 里声明的、此刻挂着的全部元素，按挂载的先后排：外层的在里层前面，循环里的同一处声明有几个
    pub fn nodes(&self, path: &str) -> Vec<SourceNode> {
        self.changed.get();
        let entries = self.entries.get();
        let entries = entries.borrow();
        entries.list.iter().filter(|e| &*e.path == path).filter_map(|e| e.node(e.bounds.get())).collect()
    }

    /// 声明盖住 `path` 里这个字节位置的最里层元素。同一处声明在循环里会有几个，都给出来，按挂载的先后排
    pub fn covering(&self, path: &str, offset: usize) -> Vec<SourceNode> {
        self.changed.get();
        let entries = self.entries.get();
        let entries = entries.borrow();
        let mut found: Vec<(&Entry, Span)> = Vec::new();
        for entry in entries.list.iter().filter(|e| &*e.path == path) {
            let Some(span) = (entry.locate)().filter(|s| s.start <= offset && offset < s.end) else { continue };
            let size = |s: Span| s.end - s.start;
            match found.first() {
                Some((_, best)) if size(span) > size(*best) => continue,
                Some((_, best)) if size(span) < size(*best) => found.clear(),
                _ => {}
            }
            found.push((entry, span));
        }
        found.into_iter().filter_map(|(entry, _)| entry.node(entry.bounds.get())).collect()
    }

    /// 声明从 `path` 的 `start` 开始的元素固定显示某个状态的样子，不用真的把指针移上去（见 [`Element::show_state`]）。
    /// 一次只有一处，给 `None` 就都回到真实的状态。源码重新载入以后再给一次
    pub fn show_state(&self, at: Option<(&str, usize, State)>) {
        // 内容一样也通知：源码重新载入以后，同一个位置可能换了元素
        self.shown.set(at.map(|(path, start, state)| (path.to_owned(), start, state)));
    }

    pub(crate) fn track(self, el: Element, path: Rc<str>, locate: impl Fn() -> Option<Span> + 'static) -> Element {
        let locate: Rc<dyn Fn() -> Option<Span>> = Rc::new(locate);
        let bounds = signal(Rect::default());
        let entries = self.entries.get_untracked();
        let id = {
            let mut entries = entries.borrow_mut();
            entries.next += 1;
            let id = entries.next;
            entries.list.push(Entry { id, path: path.clone(), locate: locate.clone(), bounds });
            id
        };
        self.changed.update(|v| *v += 1);
        on_cleanup(move || {
            entries.borrow_mut().list.retain(|e| e.id != id);
            // 整个预览和对应表一起释放时，信号可能已经没了
            if untracked(|| self.changed.try_get()).is_some() {
                self.changed.update(|v| *v += 1);
            }
        });
        let shown = self.shown;
        el.report_window_bounds(bounds).show_state(move || {
            shown.with(|shown| shown.as_ref().filter(|(p, start, _)| **p == *path && untracked(|| locate()).is_some_and(|s| s.start == *start)).map(|(_, _, state)| *state))
        })
    }
}

impl Entry {
    fn node(&self, bounds: Rect) -> Option<SourceNode> {
        let span = (self.locate)()?;
        Some(SourceNode { path: self.path.to_string(), start: span.start, end: span.end, bounds })
    }
}
