//! 设备上的系统能力：屏幕常亮（[`keep_awake`]）、屏幕方向（[`set_orientation`]）、应用图标上的数字（[`set_badge`]）、
//! 安全存储（[`Secrets`]）、全局快捷键（[`global_shortcut`]）、开机自启（[`set_launch_at_login`]）、生物识别（[`Biometrics`]）、定位（[`Location`]）。
//!
//! 一样能力一个模块。都经系统那一侧（[`crate::host::SystemBackend`]）交给平台；测试工具的替身记下调用，
//! 安全存储放在内存里，测试不碰系统。

mod badge;
mod biometrics;
mod global_shortcut;
mod keep_awake;
mod launch_at_login;
mod location;
mod orientation;
mod secrets;

pub use badge::set_badge;
pub use biometrics::{BiometricDone, BiometricError, BiometricKind, BiometricRequest, Biometrics};
pub use global_shortcut::{GlobalShortcut, GlobalShortcutError, OnGlobalShortcut, global_shortcut};
pub use keep_awake::{KeepAwake, keep_awake};
pub use launch_at_login::{LaunchAtLoginError, launches_at_login, set_launch_at_login};
pub use location::{Location, LocationError, LocationRequest, LocationWatch, OnLocation, Position};
pub use orientation::{Orientation, set_orientation};
pub use secrets::{SecretDone, SecretError, SecretRequest, Secrets};
