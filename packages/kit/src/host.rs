//! 对话框、抽屉、命令面板、轻提示显示的地方：每个窗口的根上挂几个浮层，读这个线程上的队列，只显示属于这个窗口的。
//! [`crate::shell`] 自己挂好；不用外壳的应用把根元素包进 [`host`]。

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use aureole::prelude::*;
use aureole::{Scope, WindowHandle, on_cleanup, title_bar_info, window_size};

use crate::parts;
use crate::toast::{ToastHandle, ToastPosition, ToastRecord, ToastState};

/// 排着的一个对话框，或者开着的抽屉
#[derive(Clone)]
struct Modal {
    id: u64,
    window: Option<WindowHandle>,
    view: Rc<dyn Fn() -> Element>,
    /// 对话框：按了 Esc、点了遮罩，当作取消；抽屉：关掉了
    closed: Rc<dyn Fn()>,
}

type ToastViewFn = Rc<dyn Fn(ToastState) -> Element>;

#[derive(Clone)]
struct CustomToastView {
    id: u64,
    window: Option<WindowHandle>,
    view: ToastViewFn,
}

type Queue<T> = std::thread::LocalKey<Cell<Option<Signal<Vec<T>>>>>;

thread_local! {
    static DIALOGS: Cell<Option<Signal<Vec<Modal>>>> = const { Cell::new(None) };
    static DRAWERS: Cell<Option<Signal<Vec<Modal>>>> = const { Cell::new(None) };
    static TOASTS: Cell<Option<Signal<Vec<ToastRecord>>>> = const { Cell::new(None) };
    static TOAST_POSITION: Cell<Option<Signal<ToastPosition>>> = const { Cell::new(None) };
    static TOAST_VIEWS: Cell<Option<Signal<Vec<CustomToastView>>>> = const { Cell::new(None) };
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
    queue(&DIALOGS).update(|d| d.push(Modal { id, window, view, closed: cancel }));
}

/// 关掉一个对话框（排在后面的接着显示）
pub(crate) fn close_dialog(id: u64) {
    queue(&DIALOGS).update(|d| d.retain(|d| d.id != id));
}

/// 关掉一个自定义对话框并触发它的 `on_close`（和抽屉一样，在所有作用域之外执行）
pub(crate) fn close_dialog_notify(id: u64) {
    let dialogs = queue(&DIALOGS);
    let Some(dialog) = dialogs.with_untracked(|d| d.iter().find(|d| d.id == id).cloned()) else { return };
    dialogs.update(|d| d.retain(|d| d.id != id));
    aureole::detached(|| (dialog.closed)());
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

/// 排进一条轻提示，可选在指定时长后自动消失
pub(crate) fn push_toast_record(record: ToastRecord, duration: Option<Duration>) -> ToastHandle {
    warn_unhosted();
    let id = record.id;
    queue(&TOASTS).update(|t| t.push(record));
    if let Some(d) = duration {
        after(d, move || dismiss_toast(id));
    }
    ToastHandle::new(id)
}

/// 立即关闭指定编号的轻提示
pub(crate) fn dismiss_toast(id: u64) {
    queue(&TOASTS).update(|t| t.retain(|t| t.id != id));
}

/// 查询指定编号的轻提示此刻是否仍显示
pub(crate) fn is_toast_open(id: u64) -> bool {
    queue(&TOASTS).with(|t| t.iter().any(|item| item.id == id))
}

fn toast_position_signal() -> Signal<ToastPosition> {
    TOAST_POSITION.with(|c| {
        c.get().unwrap_or_else(|| {
            let s = aureole::detached(|| signal(ToastPosition::default()));
            c.set(Some(s));
            s
        })
    })
}

pub(crate) fn set_toast_position(position: ToastPosition) {
    toast_position_signal().set(position);
}

pub(crate) fn toast_position() -> ToastPosition {
    toast_position_signal().get()
}

pub(crate) fn toast_position_untracked() -> ToastPosition {
    toast_position_signal().get_untracked()
}

/// 为当前窗口注册自定义轻提示渲染视图
pub(crate) fn register_toast_view(view: ToastViewFn) {
    let window = current_window();
    let id = next_id();
    let views = queue(&TOAST_VIEWS);
    views.update(|v| v.push(CustomToastView { id, window, view }));
    if Scope::current().is_some() {
        on_cleanup(move || views.update(|v| v.retain(|item| item.id != id)));
    }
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

/// 显示队列里属于这个窗口的第一个，换了一个时旧的先退场；按需要套入外层过渡或底部弹出壳
fn modal_view(modals: Signal<Vec<Modal>>, here: Option<WindowHandle>, wrap: impl Fn(&Modal, Element) -> Element + 'static) -> Element {
    let wrap = Rc::new(wrap);
    column().child_keyed(move || front(modals, here).map(|m| m.id), move |id| match untracked(|| front(modals, here)) {
        Some(m) if Some(m.id) == id => {
            let content = (m.view)();
            wrap(&m, content)
        }
        _ => column(),
    })
}

/// 对话框、抽屉、命令面板、轻提示显示在 `content` 所在的窗口里：把它包一层，挂上浮层。
/// [`crate::shell`] 已经包好（并自动对齐内容区上下左右安全边距）；不用外壳时包住根元素：`App::new(|| host(my_view()))`
pub fn host(content: impl View) -> Element {
    host_with_insets(content, || {
        let safe = aureole::safe_area();
        [title_bar_info().height.max(safe.top), safe.right, safe.bottom.max(aureole::keyboard_inset()), safe.left]
    })
}

/// 内部带四边安全区偏移（`[top, right, bottom, left]`）的宿主，由 [`crate::shell`] 调用，
/// 使轻提示六方位自动避开标题栏/红绿灯、侧栏、浮起外边距与底部状态栏，四边保持严格等距
pub(crate) fn host_with_insets(content: impl View, insets: impl Fn() -> [f32; 4] + 'static) -> Element {
    HOSTED.set(true);
    let here = current_window();
    let insets: Rc<dyn Fn() -> [f32; 4]> = Rc::new(insets);
    let (dialogs, drawers, toasts) = (queue(&DIALOGS), queue(&DRAWERS), queue(&TOASTS));

    let dismiss_drawer = move || {
        if let Some(d) = untracked(|| front(drawers, here)) {
            close_drawer(d.id);
        }
    };
    let drawer_wide_layer = Overlay::new(move || modal_view(drawers, here, |_, el| el))
        .at(|| [window_size()[0], 0.0])
        .placement(Placement::bottom().end())
        .margin(0)
        .modal(true)
        .backdrop(Color::rgba(0, 0, 0, 0.18))
        .backdrop_transition(crate::motion::fade(200))
        .on_dismiss(move |_| dismiss_drawer());

    let drawer_sheet_layer = Overlay::new(move || {
        modal_view(drawers, here, |m, el| {
            let id = m.id;
            crate::mobile::bottom_sheet(el, Rc::new(move || close_drawer(id)))
        })
    })
    .at(|| [0.0, window_size()[1]])
    .placement(Placement::top().start())
    .margin(0)
    .modal(true)
    .backdrop(Color::rgba(0, 0, 0, 0.24))
    .backdrop_transition(crate::motion::fade(200))
    .on_dismiss(move |_| dismiss_drawer());

    let dismiss_dialog = move || {
        if let Some(d) = untracked(|| front(dialogs, here)) {
            close_dialog(d.id);
            // 回调在所有作用域之外执行（见 `dialog.rs`）
            aureole::detached(|| (d.closed)());
        }
    };
    let dialog_wide_layer = Overlay::new(move || {
        modal_view(dialogs, here, |_, el| {
            let entered = crate::motion::enter(el, 0.0, 0.96, 160);
            column()
                .translation_y(move || -aureole::keyboard_inset() * 0.5)
                .transition(Property::TranslationY, crate::mobile::keyboard_curve())
                .child(entered)
        })
    })
    .centered(true)
    .modal(true)
    .backdrop(Color::rgba(0, 0, 0, 0.24))
    .backdrop_transition(crate::motion::fade(150))
    .on_dismiss(move |_| dismiss_dialog());

    let dialog_sheet_layer = Overlay::new(move || {
        modal_view(dialogs, here, |m, el| {
            let id = m.id;
            let closed = m.closed.clone();
            crate::mobile::bottom_sheet(
                el,
                Rc::new(move || {
                    close_dialog(id);
                    let closed = closed.clone();
                    aureole::detached(move || closed());
                }),
            )
        })
    })
    .at(|| [0.0, window_size()[1]])
    .placement(Placement::top().start())
    .margin(0)
    .modal(true)
    .backdrop(Color::rgba(0, 0, 0, 0.24))
    .backdrop_transition(crate::motion::fade(150))
    .on_dismiss(move |_| dismiss_dialog());

    let toast_views = queue(&TOAST_VIEWS);
    let (commands_open, commands_layer) = crate::palette::layer(here);

    let mut root = column()
        .grow(1)
        .min_height(0)
        .min_width(0)
        .child(content)
        .overlay(move || !crate::mobile::is_narrow() && front(drawers, here).is_some(), drawer_wide_layer)
        .overlay(move || crate::mobile::is_narrow() && front(drawers, here).is_some(), drawer_sheet_layer)
        .overlay(commands_open, commands_layer)
        .overlay(move || !crate::mobile::is_narrow() && front(dialogs, here).is_some(), dialog_wide_layer)
        .overlay(move || crate::mobile::is_narrow() && front(dialogs, here).is_some(), dialog_sheet_layer);

    for pos in ToastPosition::ALL {
        let visible_at = move || toasts.with(|t| t.iter().filter(|t| t.position == pos && belongs(t.window, here)).cloned().collect::<Vec<_>>());
        let slide_y = if pos.is_top() { -12.0 } else { 12.0 };
        let insets_fn = Rc::clone(&insets);
        let layer = Overlay::new(move || {
            column().style(&parts::toast::STACK.style()).align(pos.align()).each(visible_at, |t| t.id, move |record| {
                let state = ToastState::new(record);
                let custom = toast_views.with_untracked(|views| views.iter().rev().find(|v| belongs(v.window, here)).map(|v| v.view.clone()));
                let body = match custom {
                    Some(render) => render(state),
                    None => crate::toast::render_default(state),
                };
                crate::motion::enter(body, slide_y, 1.0, 200)
            })
        })
        .at(move || pos.anchor(window_size(), insets_fn()))
        .placement(pos.placement())
        .auto_focus(false);
        root = root.overlay(move || toasts.with(|t| t.iter().any(|t| t.position == pos && belongs(t.window, here))), layer);
    }

    root
}
