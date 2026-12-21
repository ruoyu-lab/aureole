//! 平台层：和窗口系统、桌面打交道的部分，都放在一个后端接口后面（[`PlatformBackend`]）。
//!
//! - **后端**：能力查询（[`Capabilities`]）、平台惯例（[`Conventions`]）、帧时钟（[`frame`]），
//!   以及窗口、外观、运行环境、剪贴板、对话框、外壳、通知、菜单栏、托盘、单实例几项服务，出错统一是 [`PlatformError`]。
//!   本机的后端是 [`NativeBackend`]（[`native`] 取进程里唯一的那个），测试用的是 [`headless::HeadlessBackend`]。
//! - **帧时钟**（[`frame`]）：macOS 的 `CADisplayLink`、Windows 的合成器时钟（或垂直消隐）、
//!   Wayland 的表面帧回调，其余按刷新率的计时器；静止时暂停，不再唤醒。
//! - 系统集成（[`system`]：文件对话框、通知、外观、打开文件），应用被要求打开的网址和文件（[`open`]）、
//!   单实例（[`single_instance`]），本进程的资源用量（[`process`]：常驻内存、CPU 时间、唤醒次数）。
//!
//! 全部平台能力统一通过 [`PlatformBackend`]（[`native`] 或 [`headless::HeadlessBackend`]）访问，
//! 不支持的平台返回带原因的 [`PlatformError`] 或退路值。

// 库里只用 `tracing` 报告情况，不直接往终端写（测试、示例、演示、工具 crate 不受这条限制）
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

#[cfg(target_os = "windows")]
mod display;
mod alert;
mod backend;
mod biometrics;
pub mod default_icon;
mod device;
mod hotkey;
mod location;
pub mod clipboard;
#[cfg(target_os = "macos")]
mod drag;
// Windows 的拖到应用外面（`DoDragDrop`），和 macOS 的同名同接口
#[cfg(target_os = "windows")]
#[path = "drag/windows.rs"]
mod drag;
pub mod external_drag;
pub mod print;
pub mod frame;
pub mod gpu_usage;
pub mod gpu_warmup;
pub mod headless;
pub mod single_instance;
#[cfg(target_os = "ios")]
pub mod ios;
#[cfg(target_os = "android")]
pub mod android;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod live_resize;
mod menu;
#[cfg(target_os = "windows")]
mod modal;
mod native;
pub mod open;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub mod overlay;
pub mod process;
pub mod system;
pub mod threads;
pub mod title_bar;

use std::path::{Path, PathBuf};

pub use title_bar::{OnTitleBarChange, ResizeEdge, TitleBar, TitleBarAction, TitleBarMetrics, TitleBarOptions, WindowButton, WindowButtons, WindowMaterial};
pub use backend::{
    AppearanceService, Capabilities, ClipboardService, CompositionTarget, Conventions, DialogService, EnvironmentService,
    Haptic, Orientation, SingleInstanceService, LineEdgeKeys, MenuEntry, MenuItemId, MenuItemModel, MenuItemUpdate, MenuModel, MenuService, ModifierKey,
    NotificationActivation, NotificationRequest, NotificationResponse, NotificationService, OnLiveResize, OnMenuItem, OnNotificationActivation, OnNotificationResponse, OnTrayClick, PlatformBackend, PlatformError, PlatformWindow, RedoKeys, ShareContent, ShellService,
    SubmenuModel, TrayIconFormat, TrayImage, TrayModel, TrayService, WindowService,
};
pub use biometrics::{BiometricDone, BiometricFailure, BiometricKind, BiometricRequest};
pub use hotkey::{HotKey, OnHotKey};
pub use location::{Fix, LocationFailure, LocationRequest, OnFix};
pub use frame::{FrameClock, FrameClockKind, FrameClockOptions, FrameRateRange, FrameTime, PresentFeedback, monotonic_time};
pub use clipboard::{ClipFormat, ClipboardContent, RgbaImage};
pub use external_drag::accept_custom_format;
pub use print::{PrintDialogDone, PrintDone, PrintSetup};
pub use external_drag::{ExternalDataKinds, ExternalDrag, ExternalDropData, ExternalDropEffect, OnExternalDrag};
pub use native::{NativeBackend, native, set_thread_backend, with_backend};
pub use gpu_warmup::{GpuWarmup, warm_up_gpu_devices};

/// 窗口所在显示器的颜色能力
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayColor {
    /// 能显示 Display P3 色域
    pub wide_gamut: bool,
    /// 此刻比 SDR 白还能亮几倍（EDR 的余量，1 表示没有）：随亮度、环境光、画面里有没有 HDR 内容变化
    pub headroom: f32,
    /// 最多能有多少余量（显示器的上限，1 表示不支持 HDR）
    pub potential_headroom: f32,
}

impl DisplayColor {
    /// 普通显示器：sRGB 色域，没有余量
    pub const SDR: Self = Self { wide_gamut: false, headroom: 1.0, potential_headroom: 1.0 };

    /// 值得用扩展范围的输出：广色域，或者能显示比 SDR 白亮的颜色
    pub fn is_capable(&self) -> bool {
        self.wide_gamut || self.potential_headroom > 1.0
    }
}

/// 驱动某个显示器的 GPU：PCI 的厂商号、设备号（和图形接口报告的适配器对得上）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DisplayAdapter {
    /// PCI 厂商号
    pub vendor: u32,
    /// PCI 设备号
    pub device: u32,
}

impl Default for DisplayColor {
    fn default() -> Self {
        Self::SDR
    }
}

/// 当前用户放缓存的目录：macOS 是 `~/Library/Caches`，Windows 是 `%LOCALAPPDATA%`，
/// 其他系统是 `$XDG_CACHE_HOME`（不是绝对路径时不算），没有时是 `~/.cache`。找不到家目录时是 `None`。
/// 里面的东西删了也没关系，下次用到时重新生成（编译好的管线这类）
pub fn user_cache_dir() -> Option<PathBuf> {
    let home = || std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    if cfg!(any(target_os = "macos", target_os = "ios")) {
        home().map(|h| h.join("Library").join("Caches"))
    } else if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from).filter(|p| p.is_absolute())
    } else {
        std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| home().map(|h| h.join(".cache")))
    }
}

/// 打包时带上的资源（`[package.metadata.bundle]` 的 `resources`，每一项按自己的名字）放在哪个目录：
/// macOS 的 .app 里是 `Contents/Resources`；Linux 的 .deb、AppImage 里是 `usr/lib/<程序名>`；
/// Android 上是活动第一次启动（和每次更新以后）从安装包里解压出来的应用私有目录；iOS、Windows、
/// 框架画的安装程序装的是程序所在的目录。没打包运行（`cargo run`）时资源还在包的目录里，
/// `aureole::resource!` 两种情况都找得到。拿不到程序的路径时是 `None`
pub fn resource_dir() -> Option<PathBuf> {
    #[cfg(target_os = "android")]
    return android::resource_dir();
    #[cfg(not(target_os = "android"))]
    {
        let os = if cfg!(target_os = "macos") {
            Layout::MacApp
        } else if cfg!(all(unix, not(target_os = "ios"))) {
            Layout::LinuxLib
        } else {
            Layout::NextToProgram
        };
        resource_dir_of(&std::env::current_exe().ok()?, os)
    }
}

/// 各系统的安装包把资源放在哪（见 [`resource_dir`]）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", allow(dead_code))]
enum Layout {
    /// .app 里的 `Contents/MacOS/程序` 旁边的 `Contents/Resources`；不在 .app 里时是程序所在的目录
    MacApp,
    /// `usr/bin/程序` 对应的 `usr/lib/<程序名>`（存在时）；否则是程序所在的目录
    LinuxLib,
    NextToProgram,
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn resource_dir_of(exe: &Path, layout: Layout) -> Option<PathBuf> {
    let dir = exe.parent()?;
    match layout {
        Layout::MacApp if dir.ends_with("Contents/MacOS") => return Some(dir.parent()?.join("Resources")),
        Layout::LinuxLib => {
            let lib = dir.parent()?.join("lib").join(exe.file_name()?);
            if lib.is_dir() {
                return Some(lib);
            }
        }
        _ => {}
    }
    Some(dir.to_path_buf())
}
