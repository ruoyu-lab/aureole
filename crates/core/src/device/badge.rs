//! 应用图标上的数字。

use crate::system::with_backend;

/// 应用图标上显示的数字（未读的条数），`0` 去掉：macOS 程序坞、Windows 任务栏按钮（此刻开着的窗口）、
/// Linux 认启动器条目的程序坞、iOS 主屏幕（第一次会问通知的权限）。Android 没有统一的接口，返回 `false`。在主线程上调用
pub fn set_badge(count: u32) -> bool {
    with_backend(|backend| backend.set_badge(count)).unwrap_or(false)
}
