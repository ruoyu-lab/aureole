//! Wayland：合成器替不替窗口画标题栏和边框（服务端装饰）。
//!
//! 合成器有 `zxdg_decoration_manager_v1` 时窗口库请它画（KDE、Sway……），标题用的是合成器的字体；
//! 没有时（GNOME）窗口库自己画一套客户端装饰，那套装饰只用一种标题字体、不按字回退，中文标题显示成方块，
//! 所以这时由框架自己画标题栏（见运行时的 `title_bar.rs`）。
//!
//! 和帧时钟一样以"客人"的身份挂在窗口库的连接上（不另开连接，libwayland-client 运行时加载），
//! 在自己的事件队列上拿一次全局对象的列表。

use std::sync::OnceLock;

use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use wayland_client::backend::Backend;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle};

/// 拿全局对象时记下有没有装饰管理器
#[derive(Default)]
struct Globals {
    decoration_manager: bool,
}

impl Dispatch<WlRegistry, ()> for Globals {
    fn event(state: &mut Self, _: &WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { interface, .. } = event
            && interface == "zxdg_decoration_manager_v1"
        {
            state.decoration_manager = true;
        }
    }
}

/// 窗口库连着的合成器替窗口画装饰。不是 Wayland（X11 的窗口管理器总是自己画）、问不到时是 `true`：照旧交给窗口库。
/// 全局对象的列表不会变，整个进程只问一次
pub(crate) fn server_side_decorations(display: &dyn HasDisplayHandle) -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    let Ok(handle) = display.display_handle() else { return true };
    let RawDisplayHandle::Wayland(display) = handle.as_raw() else { return true };
    *ANSWER.get_or_init(|| {
        // SAFETY: 窗口库给的 wl_display 在事件循环存活期间一直有效；客人身份的连接不拥有它、释放时不关，
        // 只在这次调用里用（和帧时钟一样）
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        let mut queue = connection.new_event_queue();
        let _registry = connection.display().get_registry(&queue.handle(), ());
        let mut globals = Globals::default();
        match queue.roundtrip(&mut globals) {
            Ok(_) => globals.decoration_manager,
            Err(error) => {
                tracing::debug!("问不到 Wayland 的全局对象，标题栏照旧交给窗口库：{error}");
                true
            }
        }
    })
}
