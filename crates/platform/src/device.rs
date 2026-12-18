//! 设备上的几样小能力，原生后端（`native.rs`）按平台分到这里：
//!
//! - 屏幕常亮：macOS 的电源断言、iOS 的空闲计时器、Windows 的线程执行状态、Linux 的门户（`Inhibit`，没有时是屏保接口）、
//!   Android 窗口的常亮标志
//! - 屏幕方向：iOS 的根视图控制器支持的方向加场景的几何更新、Android 活动要的方向；桌面上没有
//! - 应用图标上的数字：macOS 程序坞的图标、iOS 的通知中心、Windows 任务栏按钮上的覆盖图标、
//!   Linux 的启动器条目信号（程序坞、任务栏认这个）；Android 没有统一的接口
//! - 安全存储：macOS、iOS 的钥匙串，Windows 的凭据管理器，Linux 的 Secret Service（D-Bus），
//!   Android 用 Keystore 里的密钥加密以后存在应用的私有设置里。一条按"应用的标识 + 键"区分
//! - 开机自启：macOS 的登录项服务或启动代理、Windows 的 `Run` 注册表项、Linux 的 XDG 自动启动

use crate::{Orientation, PlatformError};

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod keychain;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub(crate) use windows::own_windows;
#[cfg(target_os = "linux")]
pub(crate) use linux::desktop_name;

/// 应用的标识：打包时的包标识符（苹果平台是程序包的标识，Windows 是写进可执行文件的那个），没有时是可执行文件名。
/// 安全存储用它把各个应用的条目分开
#[cfg_attr(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_os = "linux")), allow(dead_code))]
pub(crate) fn app_identity() -> String {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    if let Some(id) = objc2_foundation::NSBundle::mainBundle().bundleIdentifier() {
        return id.to_string();
    }
    #[cfg(target_os = "windows")]
    if let Some(id) = crate::system::windows::embedded_app_id() {
        return id;
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.file_stem().map(|stem| stem.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "aureole".to_owned())
}

/// 键不能是空的，也不能太长（各系统的上限不一样，按最小的算）
pub(crate) fn check_key(key: &str) -> Result<(), PlatformError> {
    if key.is_empty() {
        return Err(PlatformError::System("安全存储的键不能是空的".into()));
    }
    if key.len() > 200 {
        return Err(PlatformError::System("安全存储的键太长（最多 200 字节）".into()));
    }
    Ok(())
}

pub(crate) fn set_keep_awake(on: bool) -> bool {
    #[cfg(target_os = "macos")]
    return macos::set_keep_awake(on);
    #[cfg(target_os = "ios")]
    return crate::ios::set_keep_awake(on);
    #[cfg(target_os = "windows")]
    return windows::set_keep_awake(on);
    #[cfg(target_os = "linux")]
    return linux::set_keep_awake(on);
    #[cfg(target_os = "android")]
    return crate::android::set_keep_awake(on);
    #[allow(unreachable_code)]
    {
        let _ = on;
        false
    }
}

pub(crate) fn set_orientation(orientation: Orientation) -> bool {
    #[cfg(target_os = "ios")]
    return crate::ios::set_orientation(orientation);
    #[cfg(target_os = "android")]
    return crate::android::set_orientation(orientation);
    #[allow(unreachable_code)]
    {
        let _ = orientation;
        false
    }
}

pub(crate) fn set_badge(count: u32) -> bool {
    #[cfg(target_os = "macos")]
    return macos::set_badge(count);
    #[cfg(target_os = "ios")]
    return crate::ios::set_badge(count);
    #[cfg(target_os = "windows")]
    return windows::set_badge(count);
    #[cfg(target_os = "linux")]
    return linux::set_badge(count);
    #[allow(unreachable_code)]
    {
        let _ = count;
        false
    }
}

pub(crate) fn read_secret(key: &str) -> Result<Option<Vec<u8>>, PlatformError> {
    check_key(key)?;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    return keychain::read(&app_identity(), key);
    #[cfg(target_os = "windows")]
    return windows::read_secret(&app_identity(), key);
    #[cfg(target_os = "linux")]
    return linux::read_secret(&app_identity(), key);
    #[cfg(target_os = "android")]
    return crate::android::read_secret(key);
    #[allow(unreachable_code)]
    Err(PlatformError::Unsupported("这个平台没有安全存储".into()))
}

pub(crate) fn write_secret(key: &str, value: &[u8]) -> Result<(), PlatformError> {
    check_key(key)?;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    return keychain::write(&app_identity(), key, value);
    #[cfg(target_os = "windows")]
    return windows::write_secret(&app_identity(), key, value);
    #[cfg(target_os = "linux")]
    return linux::write_secret(&app_identity(), key, value);
    #[cfg(target_os = "android")]
    return crate::android::write_secret(key, value);
    #[allow(unreachable_code)]
    {
        let _ = value;
        Err(PlatformError::Unsupported("这个平台没有安全存储".into()))
    }
}

pub(crate) fn delete_secret(key: &str) -> Result<(), PlatformError> {
    check_key(key)?;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    return keychain::delete(&app_identity(), key);
    #[cfg(target_os = "windows")]
    return windows::delete_secret(&app_identity(), key);
    #[cfg(target_os = "linux")]
    return linux::delete_secret(&app_identity(), key);
    #[cfg(target_os = "android")]
    return crate::android::delete_secret(key);
    #[allow(unreachable_code)]
    Err(PlatformError::Unsupported("这个平台没有安全存储".into()))
}

pub(crate) fn set_launch_at_login(on: bool) -> Result<(), PlatformError> {
    #[cfg(target_os = "macos")]
    return macos::set_launch_at_login(on);
    #[cfg(target_os = "windows")]
    return windows::set_launch_at_login(on);
    #[cfg(target_os = "linux")]
    return linux::set_launch_at_login(on);
    #[allow(unreachable_code)]
    {
        let _ = on;
        Err(PlatformError::Unsupported("这个平台不能设开机自启".into()))
    }
}

pub(crate) fn launches_at_login() -> bool {
    #[cfg(target_os = "macos")]
    return macos::launches_at_login();
    #[cfg(target_os = "windows")]
    return windows::launches_at_login();
    #[cfg(target_os = "linux")]
    return linux::launches_at_login();
    #[allow(unreachable_code)]
    false
}

/// 自动启动时要运行的程序：Linux 的 AppImage 是它自己（运行时挂载的路径每次不一样），别处是此刻的可执行文件
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub(crate) fn launch_program() -> Result<std::path::PathBuf, PlatformError> {
    #[cfg(target_os = "linux")]
    if let Some(image) = std::env::var_os("APPIMAGE").filter(|path| !path.is_empty()) {
        return Ok(image.into());
    }
    std::env::current_exe().map_err(|e| PlatformError::System(format!("找不到自己的可执行文件：{e}").into()))
}
