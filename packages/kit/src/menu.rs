//! 菜单：点按钮弹出（[`MenuExt::menu`]）、点右键弹出（[`MenuExt::context_menu`]）。
//! ↑↓ 在项之间走，回车选，Esc、点外面关掉；选了一项也关掉。键盘的菜单键、Shift+F10 也能打开右键菜单。

use std::rc::Rc;

use aureole::prelude::*;

use crate::parts::menu as part;

#[derive(Clone)]
enum Entry {
    Item { label: String, shortcut: Option<String>, danger: bool, on_click: Rc<dyn Fn()> },
    Separator,
}

/// 一个菜单，[`menu`] 建。克隆只加引用计数
#[derive(Clone, Default)]
pub struct Menu {
    entries: Vec<Entry>,
}

/// 空的菜单
pub fn menu() -> Menu {
    Menu::default()
}

impl Menu {
    /// 一项：选了它调用 `on_click`
    pub fn item(mut self, label: impl Into<String>, on_click: impl Fn() + 'static) -> Self {
        self.entries.push(Entry::Item { label: label.into(), shortcut: None, danger: false, on_click: Rc::new(on_click) });
        self
    }

    /// 危险的一项（删除、退出）：危险色的字
    pub fn danger(mut self, label: impl Into<String>, on_click: impl Fn() + 'static) -> Self {
        self.entries.push(Entry::Item { label: label.into(), shortcut: None, danger: true, on_click: Rc::new(on_click) });
        self
    }

    /// 上一项右边显示的快捷键（只是显示，快捷键本身用 `aureole::shortcut` 登记）。写成 `"CmdOrCtrl+R"` 时按平台的习惯显示
    pub fn shortcut(mut self, keys: impl Into<String>) -> Self {
        if let Some(Entry::Item { shortcut, .. }) = self.entries.last_mut() {
            *shortcut = Some(crate::chord::chord_label(&keys.into()));
        }
        self
    }

    /// 一条分隔线
    pub fn separator(mut self) -> Self {
        self.entries.push(Entry::Separator);
        self
    }

    /// 弹出来的那一块：`close` 关掉菜单
    fn view(&self, close: Rc<dyn Fn()>) -> Element {
        let items: Vec<FocusHandle> = self.entries.iter().filter(|e| matches!(e, Entry::Item { .. })).map(|_| FocusHandle::new()).collect();
        let mut handles = items.iter().copied();
        let mut list = column().style(&part::LIST.style()).accessibility_role(Role::Menu);
        for entry in &self.entries {
            list = list.child(match entry {
                Entry::Separator => rect().style(&part::SEPARATOR.style()),
                Entry::Item { label, shortcut, danger, on_click } => {
                    let (close, on_click) = (close.clone(), on_click.clone());
                    let mut item = row()
                        .style(&part::ITEM.style())
                        .name(format!("menu:{label}"))
                        .focusable(true)
                        .accessibility_role(Role::MenuItem)
                        .accessibility_name(label.clone())
                        .on_click(move || {
                            close();
                            // 菜单一关它的作用域就释放了：回调在所有作用域之外执行，里面创建的信号一直活着
                            aureole::detached(|| on_click());
                        })
                        .child(text(label.clone()).grow(1));
                    if *danger {
                        item = item.style(&part::DANGER.style());
                    }
                    if let Some(keys) = shortcut {
                        item = item.child(text(keys.clone()).style(&part::SHORTCUT.style()));
                    }
                    item.focus_handle(handles.next().expect("每一项一个焦点句柄"))
                }
            });
        }
        // ↑↓ 在项之间走（到头绕回来）
        list.on_key_down(move |e: &KeyEvent| {
            let by: isize = if e.is("ArrowDown") {
                1
            } else if e.is("ArrowUp") {
                -1
            } else {
                return;
            };
            if items.is_empty() {
                return;
            }
            let at = items.iter().position(|h| h.is_focused()).map_or(if by > 0 { -1 } else { 0 }, |i| i as isize);
            items[(at + by).rem_euclid(items.len() as isize) as usize].focus();
            e.stop_propagation();
        })
    }
}

/// 给元素、图标按钮、列表和树的行挂菜单
pub trait MenuExt: Sized {
    /// 点它弹出菜单（在它下面，左边对齐）
    fn menu(self, menu: Menu) -> Self;
    /// 点右键弹出菜单（在指针的位置）；`menu` 每次打开时调用，菜单可以按此刻的状态变
    fn context_menu(self, menu: impl Fn() -> Menu + 'static) -> Self;
}

impl MenuExt for Element {
    fn menu(self, menu: Menu) -> Self {
        let open = signal(false);
        let close: Rc<dyn Fn()> = Rc::new(move || open.set(false));
        let overlay = Overlay::new(move || crate::motion::enter(menu.view(close.clone()), -4.0, 1.0, 120))
            .placement(Placement::bottom().start())
            .offset(4)
            .auto_focus(true)
            .on_dismiss(move |_| open.set(false));
        self.accessibility_role(Role::Button).on_click(move || open.update(|o| *o = !*o)).overlay(open, overlay)
    }

    fn context_menu(self, menu: impl Fn() -> Menu + 'static) -> Self {
        let at = signal(None::<[f32; 2]>);
        let close: Rc<dyn Fn()> = Rc::new(move || at.set(None));
        let overlay = Overlay::new(move || crate::motion::enter(menu().view(close.clone()), -4.0, 1.0, 120))
            .at(move || at.get().unwrap_or_default())
            .placement(Placement::bottom().start())
            .auto_focus(true)
            .on_dismiss(move |_| at.set(None));
        self.on_secondary_click(move |e: &ClickEvent| at.set(Some(e.window_position))).overlay(move || at.get().is_some(), overlay)
    }
}

macro_rules! builder_menus {
    ($($ty:ty),*) => {$(
        impl MenuExt for $ty {
            fn menu(self, menu: Menu) -> Self {
                self.element(move |el| el.menu(menu))
            }
            fn context_menu(self, menu: impl Fn() -> Menu + 'static) -> Self {
                self.element(move |el| el.context_menu(menu))
            }
        }
    )*};
}

builder_menus!(crate::ListRow, crate::TreeRow, crate::IconButton);
