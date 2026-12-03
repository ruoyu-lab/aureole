//! 对话框、抽屉、命令面板、轻提示显示的地方：每个窗口的根上挂几个浮层，读这个线程上的队列，只显示属于这个窗口的。
//! [`crate::shell`] 自己挂好；不用外壳的应用把根元素包进 [`host`]。

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use aureole::prelude::*;
use aureole::{WindowHandle, window_size};

use crate::parts;

/// 排着的一个对话框，或者开着的抽屉
#[derive(Clone)]
struct Modal {
    id: u64,
    window: Option<WindowHandle>,
    view: Rc<dyn Fn() -> Element>,
    /// 对话框：按了 Esc、点了遮罩，当作取消；抽屉：关掉了
    closed: Rc<dyn Fn()>,
}

/// 排着的一条轻提示
#[derive(Clone)]
struct Toast {
    id: u64,
    window: Option<WindowHandle>,
    text: String,
}

type Queue<T> = std::thread::LocalKey<Cell<Option<Signal<Vec<T>>>>>;

thread_local! {
    static DIALOGS: Cell<Option<Signal<Vec<Modal>>>> = const { Cell::new(None) };
    static DRAWERS: Cell<Option<Signal<Vec<Modal>>>> = const { Cell::new(None) };
    static TOASTS: Cell<Option<Signal<Vec<Toast>>>> = const { Cell::new(None) };
    static NEXT: Cell<u64> = const { Cell::new(1) };
    /// 有没有挂过显示的地方（没有时提醒一次）
    static HOSTED: Cell<bool> = const { Cell::new(false) };
}

/// 这个线程的一条队列（第一次用到时建，建在所有作用域之外）
fn queue<T: 'static>(cell: &'static Queue<T>) -> Signal<Vec<T>> {
    cell.with(|c| {
        c.get().unwrap_or_else(|| {
            let s = aureole::detached(|| signal(Vec::new()));
            c.set(Some(s));
            s
        })
    })
}

/// 组件包里各种东西的编号
pub(crate) fn next_id() -> u64 {
    NEXT.with(|n| n.replace(n.get() + 1))
}

/// 排进一个对话框（在打开它的那个窗口里显示）
pub(crate) fn open_dialog(id: u64, view: Rc<dyn Fn() -> Element>, cancel: Rc<dyn Fn()>) {
    warn_unhosted();
    let window = current_window();
    let view = Rc::new(move || crate::motion::enter(view(), 0.0, 0.96, 160));
    queue(&DIALOGS).update(|d| d.push(Modal { id, window, view, closed: cancel }));
}

/// 关掉一个对话框（排在后面的接着显示）
pub(crate) fn close_dialog(id: u64) {
    queue(&DIALOGS).update(|d| d.retain(|d| d.id != id));
}

/// 这个窗口里有没有对话框开着
pub(crate) fn has_dialog() -> bool {
    untracked(|| front(queue(&DIALOGS), current_window())).is_some()
}

/// 打开一个抽屉，这个窗口里原来开着的关掉
pub(crate) fn open_drawer(id: u64, view: Rc<dyn Fn() -> Element>, closed: Rc<dyn Fn()>) {
    warn_unhosted();
    let window = current_window();
    let open: Vec<u64> = queue(&DRAWERS).with_untracked(|d| d.iter().filter(|d| d.window == window).map(|d| d.id).collect());
    batch(|| {
        open.into_iter().for_each(close_drawer);
        queue(&DRAWERS).update(|d| d.push(Modal { id, window, view, closed }));
    });
}

/// 关掉一个抽屉，调用它的 `on_close`
pub(crate) fn close_drawer(id: u64) {
    let drawers = queue(&DRAWERS);
    let Some(drawer) = drawers.with_untracked(|d| d.iter().find(|d| d.id == id).cloned()) else { return };
    drawers.update(|d| d.retain(|d| d.id != id));
    // 回调在所有作用域之外执行（见 `dialog.rs`）
    aureole::detached(|| (drawer.closed)());
}

/// 排进一条轻提示，过一会儿自己消失
pub(crate) fn push_toast(text: String) {
    warn_unhosted();
    let id = next_id();
    let window = current_window();
    queue(&TOASTS).update(|t| t.push(Toast { id, window, text }));
    after(Duration::from_millis(2600), move || queue(&TOASTS).update(|t| t.retain(|t| t.id != id)));
}

pub(crate) fn warn_unhosted() {
    if !HOSTED.get() {
        tracing::warn!("对话框、抽屉、轻提示没有显示的地方：用 aureole_kit::shell 搭应用，或者把根元素包进 aureole_kit::host(..)");
    }
}

/// `window` 的东西要不要显示在 `here` 这个窗口里（测试里没有窗口）
pub(crate) fn belongs(window: Option<WindowHandle>, here: Option<WindowHandle>) -> bool {
    window.is_none() || here.is_none() || window == here
}

/// 这个窗口该显示的那一个的编号、内容
fn front(modals: Signal<Vec<Modal>>, here: Option<WindowHandle>) -> Option<Modal> {
    modals.with(|m| m.iter().find(|m| belongs(m.window, here)).cloned())
}

/// 显示队列里属于这个窗口的第一个，换了一个时旧的先退场
fn modal_view(modals: Signal<Vec<Modal>>, here: Option<WindowHandle>) -> Element {
    column().child_keyed(move || front(modals, here).map(|m| m.id), move |id| match untracked(|| front(modals, here)) {
        Some(m) if Some(m.id) == id => (m.view)(),
        _ => column(),
    })
}

/// 对话框、抽屉、命令面板、轻提示显示在 `content` 所在的窗口里：把它包一层，挂上浮层。
/// [`crate::shell`] 已经包好；不用外壳时包住根元素：`App::new(|| host(my_view()))`
pub fn host(content: impl View) -> Element {
    HOSTED.set(true);
    let here = current_window();
    let (dialogs, drawers, toasts) = (queue(&DIALOGS), queue(&DRAWERS), queue(&TOASTS));

    let drawer_layer = Overlay::new(move || modal_view(drawers, here))
        .at(|| [window_size()[0], 0.0])
        .placement(Placement::bottom().end())
        .margin(0)
        .modal(true)
        .backdrop(Color::rgba(0, 0, 0, 0.18))
        .backdrop_transition(crate::motion::fade(200))
        .on_dismiss(move |_| {
            if let Some(d) = untracked(|| front(drawers, here)) {
                close_drawer(d.id);
            }
        });

    let dialog_layer = Overlay::new(move || modal_view(dialogs, here))
        .centered(true)
        .modal(true)
        .backdrop(Color::rgba(0, 0, 0, 0.24))
        .backdrop_transition(crate::motion::fade(150))
        .on_dismiss(move |_| {
            if let Some(d) = untracked(|| front(dialogs, here)) {
                close_dialog(d.id);
                // 回调在所有作用域之外执行（见 `dialog.rs`）
                aureole::detached(|| (d.closed)());
            }
        });

    let visible_toasts = move || toasts.with(|t| t.iter().filter(|t| belongs(t.window, here)).cloned().collect::<Vec<_>>());
    let toast_layer = Overlay::new(move || {
        column().style(&parts::toast::STACK.style()).each(visible_toasts, |t| t.id, |t| {
            crate::motion::enter(row().style(&parts::toast::ROOT.style()).name("toast").accessibility_role(Role::Status).child(text(t.text)), 12.0, 1.0, 200)
        })
    })
    .at(move || {
        let [w, h] = window_size();
        [w / 2.0, h - 24.0]
    })
    .placement(Placement::top())
    .passthrough(true);

    let (commands_open, commands_layer) = crate::palette::layer(here);

    column()
        .grow(1)
        .min_height(0)
        .min_width(0)
        .child(content)
        .overlay(move || front(drawers, here).is_some(), drawer_layer)
        .overlay(commands_open, commands_layer)
        .overlay(move || front(dialogs, here).is_some(), dialog_layer)
        .overlay(move || toasts.with(|t| t.iter().any(|t| belongs(t.window, here))), toast_layer)
}
