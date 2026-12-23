//! 原生 Wayland 的文字剪贴板。座席的输入序号和焦点属于窗口所在连接，不能另开一条连接。
use std::cell::RefCell;
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use smithay_clipboard::Clipboard;

use crate::PlatformError;

thread_local! {
    static CLIPBOARD: RefCell<Option<Clipboard>> = const { RefCell::new(None) };
}

/// 在窗口宿主的事件循环期间使用它的 Wayland 连接。X11 宿主直接运行。
pub fn with_display<T>(display: &impl HasDisplayHandle, run: impl FnOnce() -> T) -> T {
    let Ok(handle) = display.display_handle() else { return run() };
    let RawDisplayHandle::Wayland(wayland) = handle.as_raw() else { return run() };
    struct Restore(Option<Clipboard>);
    impl Drop for Restore {
        fn drop(&mut self) {
            // 先退出工作线程，再释放借用的显示连接。
            drop(CLIPBOARD.replace(self.0.take()));
        }
    }
    // SAFETY: 句柄借自调用者持有的显示连接。剪贴板留在这个线程，退出作用域（包括异常展开）
    // 时守卫同步关闭它，既不会逃出借用期，也不会关闭宿主自己的连接。
    let clipboard = unsafe { Clipboard::new(wayland.display.as_ptr()) };
    let _restore = Restore(CLIPBOARD.replace(Some(clipboard)));
    run()
}

pub(crate) fn active() -> bool {
    CLIPBOARD.with_borrow(Option::is_some)
}

pub(crate) fn text_only() -> bool {
    active() && std::env::var_os("DISPLAY").is_none_or(|s| s.is_empty())
}

pub(crate) fn read() -> Option<Result<Option<String>, PlatformError>> {
    CLIPBOARD.with_borrow(|slot| {
        Some(match slot.as_ref()?.load() {
            Ok(text) => Ok(Some(text)),
            Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::Other) => Ok(None),
            Err(error) => Err(PlatformError::System(format!("读取 Wayland 剪贴板失败：{error}").into())),
        })
    })
}

pub(crate) fn write(text: &str) -> bool {
    CLIPBOARD.with_borrow(|slot| {
        let Some(clipboard) = slot else { return false };
        clipboard.store(text);
        true
    })
}
