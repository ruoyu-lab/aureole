//! 开机（登录）时自动启动。

use crate::system::with_backend;

/// 开机自启设不上（[`set_launch_at_login`]）
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LaunchAtLoginError {
    /// 这个平台没有（手机）
    Unsupported(String),
    /// 系统没有允许（macOS 的登录项服务拒绝了）
    Denied(String),
    /// 写不进去（注册表、启动文件）
    Failed(String),
}

impl std::fmt::Display for LaunchAtLoginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(reason) | Self::Denied(reason) | Self::Failed(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for LaunchAtLoginError {}

/// 开机（登录）时自动启动这个应用（`true`），或者不再自动启动。托盘常驻、同步、快速输入这类应用用；
/// 一般放在设置里由用户打开，不要自己偷偷打开。macOS 打包成 .app 时在系统设置的“登录项”里，用户可能还要在那里允许；
/// Windows 是任务管理器的“启动应用”；Linux 是桌面的自动启动。手机上没有
pub fn set_launch_at_login(on: bool) -> Result<(), LaunchAtLoginError> {
    with_backend(|backend| backend.set_launch_at_login(on)).unwrap_or_else(|| Err(LaunchAtLoginError::Unsupported("没有装上系统那一侧的实现".into())))
}

/// 此刻会不会在开机（登录）时自动启动（用户在系统设置里关掉了、还没允许的不算）：设置里的开关按它显示
pub fn launches_at_login() -> bool {
    with_backend(|backend| backend.launches_at_login()).unwrap_or(false)
}
