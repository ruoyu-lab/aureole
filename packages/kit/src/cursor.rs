//! 整块是一个 Tab 停靠点的列表（多选列表、树）共用的：键盘走到哪一行、这次是不是用键盘操作的。
//! 焦点一直在外面的容器上，行加了、删了、重建了都不会丢；辅助技术的焦点跟着走到的那一行。

use std::hash::Hash;

use aureole::prelude::*;

/// 键盘走到的一行
pub(crate) struct Cursor<K: 'static> {
    pub at: Signal<Option<K>>,
    /// 这次是用键盘操作的：走到的那一行要画出来、滚进看得见的地方
    pub keyboard: Signal<bool>,
    pub focus: FocusHandle,
}

impl<K: 'static> Clone for Cursor<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K: 'static> Copy for Cursor<K> {}

impl<K: Clone + Eq + Hash + 'static> Cursor<K> {
    pub fn new() -> Self {
        Self { at: signal(None), keyboard: signal(false), focus: FocusHandle::new() }
    }

    /// 装到容器上。用键盘走进来时还没有走到的行，就停在 `first` 给的那一行
    pub fn container(self, el: Element, first: impl Fn() -> Option<K> + 'static) -> Element {
        let Cursor { at, keyboard, focus } = self;
        el.focus_handle(focus)
            .focus_ring(FocusRing::NONE)
            .on_keyboard_focus(move |focused| {
                if focused && at.with_untracked(Option::is_none) {
                    at.set(untracked(&first));
                }
                keyboard.set(focused);
            })
    }

    /// 装到一行上：返回元素和"键盘在这一行"
    pub fn row(self, el: Element, key: K) -> (Element, impl Fn() -> bool + Copy + 'static) {
        let Cursor { at, keyboard, .. } = self;
        let here = memo(move || at.with(|k| k.as_ref() == Some(&key)));
        let shown = move || here.get() && keyboard.get();
        let handle = ElementHandle::new();
        Effect::new(move || {
            if shown() {
                handle.scroll_into_view();
            }
        });
        (el.element_handle(handle).accessibility_active(here), shown)
    }

    /// 指针点了一行：焦点给容器，走到这一行，不画键盘的框
    pub fn point(self, key: K) {
        self.focus.focus();
        self.keyboard.set(false);
        self.at.set(Some(key));
    }
}

/// 上下键、首尾键从第 `from` 行（还没走到哪一行时是 `None`）走到第几行，一共 `len` 行
pub(crate) fn step(e: &KeyEvent, from: Option<usize>, len: usize) -> Option<usize> {
    let last = len.checked_sub(1)?;
    let Key::Named(name) = &e.key else { return None };
    match name {
        NamedKey::ArrowDown => Some(from.map_or(0, |i| (i + 1).min(last))),
        NamedKey::ArrowUp => Some(from.map_or(last, |i| i.saturating_sub(1))),
        NamedKey::Home => Some(0),
        NamedKey::End => Some(last),
        _ => None,
    }
}

/// 按的是空格
pub(crate) fn is_space(e: &KeyEvent) -> bool {
    e.is("Space") || matches!(&e.key, Key::Character(c) if c == " ")
}
