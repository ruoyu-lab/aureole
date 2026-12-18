//! 全局快捷键：应用在后台、没有窗口在前面时也能收到。
//!
//! - macOS：系统的热键事件（不用辅助功能的权限）
//! - Windows：`RegisterHotKey`，热键消息送到主线程上的一个隐藏窗口
//! - Linux X11：在根窗口上抓键（自己的线程上收）
//! - Linux Wayland：合成器不让应用抓键，走门户的全局快捷键（`org.freedesktop.portal.GlobalShortcuts`）：
//!   第一次登记时系统弹出窗口让用户确认或改键；门户没有这个接口（GNOME 48 以前）时是不支持
//! - iOS、Android：没有
//!
//! 前三种用 `global-hotkey`。登记、取消在主线程上调用；按下时的回调可能在别的线程上（调用方自己转回主线程）。

use std::sync::Arc;

use crate::PlatformError;

/// 一个全局快捷键：修饰键加一个键位（和键盘布局无关的名字，如 `KeyA`、`Digit1`、`Space`、`F5`、`ArrowUp`）
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct HotKey {
    /// Shift
    pub shift: bool,
    /// Control
    pub control: bool,
    /// Alt（macOS 上是 Option）
    pub alt: bool,
    /// Command（macOS）、Windows 键、Super
    pub super_key: bool,
    /// 键位的名字
    pub code: String,
}

impl HotKey {
    /// 按键位的名字建，不带修饰键
    pub fn new(code: impl Into<String>) -> Self {
        Self { code: code.into(), ..Self::default() }
    }

    /// 加上修饰键
    pub fn with(mut self, shift: bool, control: bool, alt: bool, super_key: bool) -> Self {
        self.shift = shift;
        self.control = control;
        self.alt = alt;
        self.super_key = super_key;
        self
    }
}

/// 按下全局快捷键时调用（可能在别的线程上）
pub type OnHotKey = Arc<dyn Fn() + Send + Sync>;

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
mod native {
    use std::cell::OnceCell;
    use std::collections::HashMap;
    use std::str::FromStr;
    use std::sync::{Mutex, Once};

    use global_hotkey::hotkey::{Code, Modifiers};
    use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

    use super::{HotKey, OnHotKey};
    use crate::PlatformError;

    thread_local! {
        /// 管登记的对象：要在主线程上建（Windows 上它的隐藏窗口要主线程的消息循环，macOS 上热键事件在主线程上分发）
        static MANAGER: OnceCell<Option<GlobalHotKeyManager>> = const { OnceCell::new() };
    }

    /// 登记了的：编号 → 库里的快捷键、回调
    static HANDLERS: Mutex<Option<HashMap<u32, (global_hotkey::hotkey::HotKey, OnHotKey)>>> = Mutex::new(None);

    fn handlers() -> std::sync::MutexGuard<'static, Option<HashMap<u32, (global_hotkey::hotkey::HotKey, OnHotKey)>>> {
        HANDLERS.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn convert(hotkey: &HotKey) -> Result<global_hotkey::hotkey::HotKey, PlatformError> {
        let code = Code::from_str(&hotkey.code).map_err(|_| PlatformError::System(format!("不认识的键位 {}", hotkey.code).into()))?;
        let mut modifiers = Modifiers::empty();
        modifiers.set(Modifiers::SHIFT, hotkey.shift);
        modifiers.set(Modifiers::CONTROL, hotkey.control);
        modifiers.set(Modifiers::ALT, hotkey.alt);
        modifiers.set(Modifiers::META, hotkey.super_key);
        Ok(global_hotkey::hotkey::HotKey::new((!modifiers.is_empty()).then_some(modifiers), code))
    }

    pub(super) fn register(hotkey: &HotKey, on_press: OnHotKey) -> Result<u32, PlatformError> {
        let converted = convert(hotkey)?;
        static HANDLER: Once = Once::new();
        HANDLER.call_once(|| {
            GlobalHotKeyEvent::set_event_handler(Some(|event: GlobalHotKeyEvent| {
                if event.state() != HotKeyState::Pressed {
                    return;
                }
                let handler = handlers().as_ref().and_then(|map| map.get(&event.id()).map(|(_, f)| f.clone()));
                if let Some(handler) = handler {
                    handler();
                }
            }));
        });
        MANAGER.with(|manager| {
            let manager = manager.get_or_init(|| match GlobalHotKeyManager::new() {
                Ok(manager) => Some(manager),
                Err(error) => {
                    tracing::warn!("全局快捷键用不了：{error}");
                    None
                }
            });
            let Some(manager) = manager else { return Err(PlatformError::Unsupported("全局快捷键用不了（详情在日志里）".into())) };
            manager.register(converted).map_err(|error| match error {
                global_hotkey::Error::AlreadyRegistered(_) => PlatformError::Denied("这个组合键已经登记过了".into()),
                error => PlatformError::Denied(format!("登记不了这个组合键（可能被别的程序占了）：{error}").into()),
            })
        })?;
        let id = converted.id();
        handlers().get_or_insert_with(HashMap::new).insert(id, (converted, on_press));
        Ok(id)
    }

    pub(super) fn unregister(id: u32) {
        let Some((hotkey, _)) = handlers().as_mut().and_then(|map| map.remove(&id)) else { return };
        MANAGER.with(|manager| {
            if let Some(Some(manager)) = manager.get() {
                let _ = manager.unregister(hotkey);
            }
        });
    }
}

#[cfg(target_os = "linux")]
mod portal;

/// 这个会话里能不能用（Linux Wayland 上要问门户，会等会话总线；别处看编译目标）
pub(crate) fn available() -> bool {
    #[cfg(target_os = "linux")]
    if wayland() {
        return portal::available();
    }
    cfg!(any(target_os = "macos", target_os = "windows", target_os = "linux"))
}

#[cfg(target_os = "linux")]
fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty())
}

/// 登记，返回编号（取消时用）。在主线程上调用
pub(crate) fn register(hotkey: &HotKey, on_press: OnHotKey) -> Result<u32, PlatformError> {
    if hotkey.code.is_empty() {
        return Err(PlatformError::System("全局快捷键要有一个键".into()));
    }
    #[cfg(target_os = "linux")]
    if wayland() {
        return portal::register(hotkey, on_press);
    }
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    return native::register(hotkey, on_press);
    #[allow(unreachable_code)]
    {
        let _ = on_press;
        Err(PlatformError::Unsupported("这个平台没有全局快捷键".into()))
    }
}

/// 取消；不认识的编号什么都不做。在主线程上调用
pub(crate) fn unregister(id: u32) {
    #[cfg(target_os = "linux")]
    if wayland() {
        return portal::unregister(id);
    }
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    native::unregister(id);
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    let _ = id;
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::sync::Arc;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use super::HotKey;

    /// X11：真的在根窗口上抓键，用 xdotool 按下（要有 X 服务器和 xdotool，不能是 Wayland 会话）
    #[test]
    #[ignore = "要 X 服务器和 xdotool；手动跑：xvfb-run cargo test -p aureole-platform hotkey -- --ignored"]
    fn x11_grab_fires_when_pressed() {
        let (sender, receiver) = channel();
        let sender = std::sync::Mutex::new(sender);
        let id = super::register(&HotKey::new("F9").with(true, true, false, false), Arc::new(move || {
            let _ = sender.lock().unwrap().send(());
        }))
        .expect("登记得上");
        std::thread::sleep(Duration::from_millis(300));
        let status = std::process::Command::new("xdotool").args(["key", "ctrl+shift+F9"]).status().expect("有 xdotool");
        assert!(status.success());
        receiver.recv_timeout(Duration::from_secs(5)).expect("按下以后回调");
        super::unregister(id);
        assert!(super::register(&HotKey::new("F9").with(true, true, false, false), Arc::new(|| {})).is_ok(), "取消以后能再登记");
    }

    /// 此刻的会话能不能用（Wayland 上问门户）、开机自启的文件写得进去、删得掉
    #[test]
    #[ignore = "要桌面会话；手动跑：cargo test -p aureole-platform hotkey -- --ignored --nocapture"]
    fn session_reports_availability_and_autostart_round_trips() {
        println!("全局快捷键能用：{}", super::available());
        crate::device::set_launch_at_login(true).unwrap();
        assert!(crate::device::launches_at_login());
        crate::device::set_launch_at_login(false).unwrap();
        assert!(!crate::device::launches_at_login());
    }
}
