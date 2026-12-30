//! 平台后端：和系统打交道的全部服务放在一个接口后面，能力可以查询，测试里可以整个换成无头后端。
//!
//! - [`PlatformBackend`]：能力（[`Capabilities`]）、平台惯例（[`Conventions`]）、帧时钟，以及各项服务。
//! - 每项服务一个接口：窗口（[`WindowService`]）、外观（[`AppearanceService`]）、运行环境（[`EnvironmentService`]）、
//!   剪贴板（[`ClipboardService`]）、对话框（[`DialogService`]）、外壳（[`ShellService`]）、
//!   通知（[`NotificationService`]）、菜单栏（[`MenuService`]）、托盘（[`TrayService`]）、
//!   单实例和打开请求（[`SingleInstanceService`]）。
//! - 出错统一是 [`PlatformError`]：不支持、被拒绝、需要打包、系统错误，各带原因。
//!
//! 实现有两个：本机的 [`crate::NativeBackend`]（[`crate::native`] 取进程里唯一的那个）和测试用的
//! [`crate::headless::HeadlessBackend`]。crate 根上原来的自由函数（`system::open_url`、`display_color`……）
//! 照旧可以用，里面走的就是本机后端。

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

use crate::clipboard::{ClipFormat, ClipboardContent, RgbaImage};
use crate::external_drag::OnExternalDrag;
use crate::frame::{FrameClock, FrameClockKind, FrameClockOptions};
use crate::single_instance::InstanceRole;
use crate::open::{OnOpen, Opened};
use crate::system::{DialogDone, DialogOptions, SettingsChanged};
use crate::title_bar::{OnTitleBarChange, TitleBarAction, TitleBarMetrics, TitleBarOptions, WindowButtons, WindowMaterial};
use crate::DisplayColor;

/// 平台层认的窗口：能给出窗口句柄和显示句柄（窗口库的窗口两样都有）。帧时钟要显示句柄（Wayland 要用连接）
pub trait PlatformWindow: HasWindowHandle + HasDisplayHandle {}

impl<T: HasWindowHandle + HasDisplayHandle + ?Sized> PlatformWindow for T {}

/// 平台的服务出错的原因
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlatformError {
    /// 这个平台、这个环境不支持（比如 Linux 没有菜单栏、没有会话总线）
    Unsupported(Cow<'static, str>),
    /// 用户或系统拒绝了（没有权限）
    Denied(Cow<'static, str>),
    /// 要先打包（macOS 的 .app、Windows 的应用标识）才能用
    NotPackaged(Cow<'static, str>),
    /// 系统调用失败
    System(Cow<'static, str>),
}

impl PlatformError {
    /// 原因
    pub fn reason(&self) -> &str {
        match self {
            Self::Unsupported(reason) | Self::Denied(reason) | Self::NotPackaged(reason) | Self::System(reason) => reason,
        }
    }
}

impl std::fmt::Display for PlatformError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self {
            Self::Unsupported(_) => "不支持",
            Self::Denied(_) => "被拒绝",
            Self::NotPackaged(_) => "需要打包",
            Self::System(_) => "系统错误",
        };
        write!(f, "{kind}：{}", self.reason())
    }
}

impl std::error::Error for PlatformError {}

impl From<std::io::Error> for PlatformError {
    fn from(error: std::io::Error) -> Self {
        Self::System(error.to_string().into())
    }
}

/// 这个后端此刻能做什么。应用据此调整界面（比如没有菜单栏时把命令放进窗口里）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Capabilities {
    /// 窗口能拿到的最好的帧时钟；某个窗口实际拿到的以 [`FrameClock::kind`] 为准（可能退到计时器）
    pub frame_clock: FrameClockKind,
    /// 有原生菜单栏（[`PlatformBackend::menu`]）
    pub supports_menu_bar: bool,
    /// 有托盘（[`PlatformBackend::tray`]）
    pub supports_tray: bool,
    /// 能读写系统剪贴板（纯文字）
    pub supports_clipboard: bool,
    /// 剪贴板能放图片
    pub supports_clipboard_image: bool,
    /// 剪贴板能放文件列表
    pub supports_clipboard_files: bool,
    /// 剪贴板能放带格式的文字（不能时带格式的文字只剩纯文字）
    pub supports_clipboard_rich_text: bool,
    /// 一次能放几种格式（不能时只放最优先的一种：文件、图片、文字）
    pub supports_clipboard_multiple_formats: bool,
    /// 剪贴板能放应用自己定的格式（[`crate::ClipboardContent::custom`]）
    pub supports_clipboard_custom: bool,
    /// 有系统的文件对话框
    pub supports_file_dialog: bool,
    /// 此刻能发系统通知（macOS 要打包成 .app，Windows 要有应用标识）
    pub supports_notification: bool,
    /// 通知能有点击回调和动作按钮（前提和发通知一样；按钮怎么显示由系统决定）
    pub supports_notification_actions: bool,
    /// 能把东西拖到应用外面
    pub supports_drag_out: bool,
    /// 能接收别的应用拖来的文字、链接、图片。不能时拖文件照样能用（`on_file_drop`，`on_external_drop` 也收得到文件）
    pub supports_external_drop: bool,
    /// 拖文件时能问到指针位置
    pub supports_pointer_position: bool,
    /// 能问到显示器的色域和 HDR 余量
    pub supports_display_color: bool,
    /// 系统会把打开网址、文档的请求作为事件送来（macOS 打包后）
    pub supports_open_events: bool,
    /// 系统设置（外观、强调色、减少动态效果）变了会通知
    pub supports_settings_watch: bool,
    /// 能检测低电量模式
    pub supports_low_power_detection: bool,
    /// 有单实例（锁和本地通道）
    pub supports_single_instance: bool,
    /// 能隐藏标题栏、让内容铺满整个窗口（`TitleBar::Hidden`）
    pub supports_hidden_title_bar: bool,
    /// 隐藏标题栏以后系统还留着窗口按钮，位置可以调（macOS 的红绿灯）；没有时按钮要应用自己画
    pub supports_title_bar_controls: bool,
    /// 应用自己画的最大化按钮能报告给系统，悬停时弹出贴靠布局（Windows 11）
    pub supports_snap_layouts: bool,
    /// 窗口背后能透出系统的材质（`WindowMaterial`）；没有时照常画不透明的背景
    pub supports_window_backdrop: bool,
    /// 能打印：系统的打印对话框，把画好的页交给打印机（[`DialogService::print_dialog`]）
    pub supports_print: bool,
    /// 以手指触摸为主的交互环境（手机、平板）；桌面系统即使带触控屏也以指针为主，为 `false`
    pub touch_primary: bool,
    /// 支持系统触感反馈（[`PlatformBackend::haptic`]）
    pub supports_haptic: bool,
    /// 有系统的分享面板（[`ShellService::share`]）
    pub supports_share: bool,
    /// 有系统的照片选择（[`DialogService::pick_photos`]）；没有时框架用文件对话框选图片
    pub supports_photo_picker: bool,
    /// 能用系统的相机拍照（[`DialogService::take_photo`]）
    pub supports_camera: bool,
    /// 能让屏幕不暗、系统不睡（[`PlatformBackend::set_keep_awake`]）
    pub supports_keep_awake: bool,
    /// 能锁定屏幕方向（[`PlatformBackend::set_orientation`]，手机和平板）
    pub supports_orientation: bool,
    /// 能在应用图标上显示数字（[`PlatformBackend::set_badge`]）
    pub supports_badge: bool,
    /// 有系统的安全存储（[`PlatformBackend::read_secret`]：钥匙串、凭据管理器、Secret Service、Keystore）
    pub supports_secrets: bool,
    /// 能登记全局快捷键（[`PlatformBackend::register_hotkey`]，应用在后台时也能收到）
    pub supports_global_shortcuts: bool,
    /// 能设开机（登录）时自动启动（[`PlatformBackend::set_launch_at_login`]）
    pub supports_launch_at_login: bool,
    /// 有系统的生物识别接口（[`PlatformBackend::authenticate`]）；这台设备上录入了没有看 [`PlatformBackend::biometric_kind`]
    pub supports_biometrics: bool,
    /// 有系统的定位（[`PlatformBackend::start_location`]）；用户允不允许、开没开定位，开始以后才知道
    pub supports_location: bool,
}

/// 屏幕方向（[`PlatformBackend::set_orientation`]）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Orientation {
    /// 跟着设备转（应用声明支持的方向里）
    #[default]
    Any,
    /// 竖着（正着和倒着里系统允许的）
    Portrait,
    /// 横着（向左、向右都行）
    Landscape,
}

/// 触感反馈的种类（iOS 对应系统的冲击、选择与通知反馈，桌面上什么都不做）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Haptic {
    /// 轻触感（轻量撞击）
    Light,
    /// 中等触感
    Medium,
    /// 重触感
    Heavy,
    /// 选项切换时的轻微刻度感
    Selection,
    /// 操作成功的反馈
    Success,
    /// 警告提示的反馈
    Warning,
    /// 操作失败的反馈
    Error,
}

impl Capabilities {
    /// 什么都不支持，帧时钟是计时器
    pub const NONE: Self = Self {
        frame_clock: FrameClockKind::Timer,
        supports_menu_bar: false,
        supports_tray: false,
        supports_clipboard: false,
        supports_clipboard_image: false,
        supports_clipboard_files: false,
        supports_clipboard_rich_text: false,
        supports_clipboard_multiple_formats: false,
        supports_clipboard_custom: false,
        supports_file_dialog: false,
        supports_notification: false,
        supports_notification_actions: false,
        supports_drag_out: false,
        supports_external_drop: false,
        supports_pointer_position: false,
        supports_display_color: false,
        supports_open_events: false,
        supports_settings_watch: false,
        supports_low_power_detection: false,
        supports_single_instance: false,
        supports_hidden_title_bar: false,
        supports_title_bar_controls: false,
        supports_snap_layouts: false,
        supports_window_backdrop: false,
        supports_print: false,
        touch_primary: false,
        supports_haptic: false,
        supports_share: false,
        supports_photo_picker: false,
        supports_camera: false,
        supports_keep_awake: false,
        supports_orientation: false,
        supports_badge: false,
        supports_secrets: false,
        supports_global_shortcuts: false,
        supports_launch_at_login: false,
        supports_biometrics: false,
        supports_location: false,
    };
}

/// 修饰键
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModifierKey {
    /// Shift
    Shift,
    /// Control
    Control,
    /// Alt（macOS 上叫 Option）
    Alt,
    /// macOS 的 Command（其他平台是徽标键、Super）
    Command,
}

/// 到行首、行尾用什么键
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineEdgeKeys {
    /// 主修饰键加左右方向键（macOS；主修饰键加上下方向键到文档头尾）
    PrimaryArrows,
    /// Home、End（主修饰键加 Home、End 到文档头尾）
    HomeEnd,
}

/// 重做用什么键
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RedoKeys {
    /// 主修饰键加 Shift 加 Z（macOS、Linux）
    ShiftZ,
    /// 主修饰键加 Y，主修饰键加 Shift 加 Z 也认（Windows）
    YOrShiftZ,
}

/// 平台的惯例：同一个操作在各平台上习惯用的键、滚动的步长
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Conventions {
    /// 快捷键的主修饰键：macOS 是 Command，其他平台是 Control
    pub primary_modifier: ModifierKey,
    /// 按词移动、按词删除的修饰键：macOS 是 Option，其他平台是 Control
    pub word_modifier: ModifierKey,
    /// 到行首、行尾
    pub line_edge: LineEdgeKeys,
    /// 重做
    pub redo: RedoKeys,
    /// 一"行"滚多远（逻辑像素）：方向键滚一下、翻页留下的重叠。macOS 的滚轮事件自带加速，一行短一些；其他平台一格一行，按三行文字算
    pub wheel_line_height: f32,
    /// 滚轮滚一格滚多远（逻辑像素），竖着、横着：Windows 按系统设置的"一次滚动的行数""一次滚动的字符数"
    /// （一行是 `wheel_line_height` 的三分之一），其他平台等于 `wheel_line_height`
    pub wheel_notch: [f32; 2],
    /// 滚轮一格滚一屏（Windows 的"一次滚动一个屏幕"）
    pub wheel_scrolls_pages: bool,
    /// 滚轮报来的不足一格的行数是精确的位移（Windows、Linux 的触控板），直接跟着走
    pub fractional_wheel_is_precise: bool,
    /// 按住 Shift 转滚轮是横着滚（Windows、Linux；macOS 的系统自己换好了）
    pub shift_wheel_scrolls_horizontally: bool,
    /// 按住 Control 转滚轮是缩放（Windows：触控板的双指捏合也这样报）
    pub control_wheel_zooms: bool,
    /// 按住 Control 点左键算右键点击（macOS）
    pub treats_control_click_as_secondary: bool,
    /// 手指按住不动多久算长按
    pub long_press_duration: Duration,
    /// 两次按下最多隔多久算双击（Windows 按系统设置）
    pub double_click_interval: Duration,
    /// 两次按下最远隔多远算双击（逻辑像素）：Windows 是系统双击范围（矩形）的外接圆的半径
    pub double_click_distance: f32,
    /// 按下后移动多远算拖动（逻辑像素，Windows 按系统设置）
    pub drag_threshold: f32,
    /// 按词往后走到下一个词的开头，跳过词后面的空白（Windows）；否则到词尾
    pub word_forward_skips_spaces: bool,
    /// Shift+Insert 粘贴、Ctrl+Insert 复制、Shift+Delete 剪切（Windows、Linux）
    pub accepts_insert_for_clipboard: bool,
    /// 输入法要避开的区域左右多留一点（macOS、Linux 的输入法当成要避开的范围；Windows 把左上角当成候选框的位置，不留）
    pub pads_ime_area: bool,
}

impl Conventions {
    /// macOS 的惯例
    pub const MACOS: Self = Self {
        primary_modifier: ModifierKey::Command,
        word_modifier: ModifierKey::Alt,
        line_edge: LineEdgeKeys::PrimaryArrows,
        redo: RedoKeys::ShiftZ,
        wheel_line_height: 40.0,
        wheel_notch: [40.0, 40.0],
        wheel_scrolls_pages: false,
        fractional_wheel_is_precise: false,
        shift_wheel_scrolls_horizontally: false,
        control_wheel_zooms: false,
        treats_control_click_as_secondary: true,
        long_press_duration: Duration::from_millis(500),
        double_click_interval: Duration::from_millis(400),
        double_click_distance: 4.0,
        drag_threshold: 4.0,
        word_forward_skips_spaces: false,
        accepts_insert_for_clipboard: false,
        pads_ime_area: true,
    };

    /// Windows 的惯例：系统的默认设置。本机后端按此刻的系统设置换掉滚轮、双击、拖动的那几项
    pub const WINDOWS: Self = Self {
        primary_modifier: ModifierKey::Control,
        word_modifier: ModifierKey::Control,
        line_edge: LineEdgeKeys::HomeEnd,
        redo: RedoKeys::YOrShiftZ,
        wheel_line_height: 100.0,
        wheel_notch: [100.0, 100.0],
        wheel_scrolls_pages: false,
        fractional_wheel_is_precise: true,
        shift_wheel_scrolls_horizontally: true,
        control_wheel_zooms: true,
        treats_control_click_as_secondary: false,
        long_press_duration: Duration::from_millis(800),
        double_click_interval: Duration::from_millis(500),
        // 默认的双击范围是 4 × 4 的矩形：外接圆的半径是 2√2
        double_click_distance: std::f32::consts::SQRT_2 * 2.0,
        drag_threshold: 4.0,
        word_forward_skips_spaces: true,
        accepts_insert_for_clipboard: true,
        pads_ime_area: false,
    };

    /// Linux 桌面的惯例
    pub const LINUX: Self = Self {
        primary_modifier: ModifierKey::Control,
        word_modifier: ModifierKey::Control,
        line_edge: LineEdgeKeys::HomeEnd,
        redo: RedoKeys::ShiftZ,
        wheel_line_height: 100.0,
        wheel_notch: [100.0, 100.0],
        wheel_scrolls_pages: false,
        fractional_wheel_is_precise: true,
        shift_wheel_scrolls_horizontally: true,
        control_wheel_zooms: false,
        treats_control_click_as_secondary: false,
        long_press_duration: Duration::from_millis(500),
        double_click_interval: Duration::from_millis(400),
        double_click_distance: 4.0,
        drag_threshold: 4.0,
        word_forward_skips_spaces: false,
        accepts_insert_for_clipboard: true,
        pads_ime_area: true,
    };

    /// 编译目标的系统的惯例（iOS 沿用苹果平台键盘快捷键与编辑惯例，其他系统按 Linux 的）
    pub const fn current() -> &'static Self {
        if cfg!(any(target_os = "macos", target_os = "ios")) {
            &Self::MACOS
        } else if cfg!(target_os = "windows") {
            &Self::WINDOWS
        } else {
            &Self::LINUX
        }
    }
}

/// 平台后端。所有服务都能从任何线程拿到；只能在主线程用的方法在说明里写着（不在主线程时什么都不做或返回"没有"）
pub trait PlatformBackend: Send + Sync + 'static {
    /// 后端的名字：`"macos"`、`"ios"`、`"windows"`、`"linux"`、`"headless"` 或 `"other"`
    fn name(&self) -> &'static str;

    /// 此刻能做什么
    fn capabilities(&self) -> Capabilities;

    /// 平台的惯例
    fn conventions(&self) -> &Conventions;

    /// 给窗口建帧时钟。总有：拿不到跟着显示器的时钟时是计时器。在主线程上调用；时钟必须在窗口之前释放
    fn frame_clock(&self, window: &dyn PlatformWindow, options: FrameClockOptions) -> Box<dyn FrameClock>;

    /// 窗口相关：显示器的颜色能力、指针位置、带到最前面、拖到应用外面
    fn window(&self) -> &dyn WindowService;

    /// 系统外观、强调色、减少动态效果
    fn appearance(&self) -> &dyn AppearanceService;

    /// 运行环境：首选语言、低电量模式、打包后的应用名
    fn environment(&self) -> &dyn EnvironmentService;

    /// 剪贴板
    fn clipboard(&self) -> &dyn ClipboardService;

    /// 文件对话框、出错提示框
    fn dialog(&self) -> &dyn DialogService;

    /// 用默认应用打开网址和文件、在文件管理器里显示
    fn shell(&self) -> &dyn ShellService;

    /// 系统通知
    fn notification(&self) -> &dyn NotificationService;

    /// 原生菜单栏；没有时是 `None`
    fn menu(&self) -> Option<&dyn MenuService>;

    /// 托盘；没有时是 `None`
    fn tray(&self) -> Option<&dyn TrayService>;

    /// 单实例和应用被要求打开的网址、文件
    fn single_instance(&self) -> &dyn SingleInstanceService;

    /// 触发一次系统触感反馈（仅在支持的移动平台上生效，桌面默认什么都不做）
    fn haptic(&self, kind: Haptic) {
        let _ = kind;
    }

    /// 让屏幕不暗、系统不因为没人操作而睡（`true`），或者恢复（`false`）。返回做到了没有。在主线程上调用；
    /// 计数由调用方管，这里只有开和关
    fn set_keep_awake(&self, on: bool) -> bool {
        let _ = on;
        false
    }

    /// 锁定屏幕方向（只在应用声明支持的方向里选）。返回做到了没有；桌面上没有，返回 `false`。在主线程上调用
    fn set_orientation(&self, orientation: Orientation) -> bool {
        let _ = orientation;
        false
    }

    /// 应用图标上的数字，`0` 去掉。返回做到了没有。在主线程上调用
    fn set_badge(&self, count: u32) -> bool {
        let _ = count;
        false
    }

    /// 读安全存储里应用的一条（`key`），没有时是 `Ok(None)`。会等系统（解锁钥匙串、密钥环可能弹出窗口），
    /// 不要在主线程上调用；任何线程都行
    fn read_secret(&self, key: &str) -> Result<Option<Vec<u8>>, PlatformError> {
        let _ = key;
        Err(PlatformError::Unsupported("这个平台没有安全存储".into()))
    }

    /// 写安全存储里应用的一条，有了就换掉。同 [`PlatformBackend::read_secret`]，不要在主线程上调用
    fn write_secret(&self, key: &str, value: &[u8]) -> Result<(), PlatformError> {
        let _ = (key, value);
        Err(PlatformError::Unsupported("这个平台没有安全存储".into()))
    }

    /// 删掉安全存储里应用的一条，本来没有也算成功。同 [`PlatformBackend::read_secret`]，不要在主线程上调用
    fn delete_secret(&self, key: &str) -> Result<(), PlatformError> {
        let _ = key;
        Err(PlatformError::Unsupported("这个平台没有安全存储".into()))
    }

    /// 登记全局快捷键，返回编号（[`PlatformBackend::unregister_hotkey`] 用）。按下时调用 `on_press`（可能在别的线程上）。
    /// 在主线程上调用；被别的程序占了、已经登记过时是 `Denied`
    fn register_hotkey(&self, hotkey: &crate::HotKey, on_press: crate::OnHotKey) -> Result<u32, PlatformError> {
        let _ = (hotkey, on_press);
        Err(PlatformError::Unsupported("这个平台没有全局快捷键".into()))
    }

    /// 取消全局快捷键；不认识的编号什么都不做。在主线程上调用
    fn unregister_hotkey(&self, id: u32) {
        let _ = id;
    }

    /// 开机（登录）时自动启动这个应用，或者不再自动启动
    fn set_launch_at_login(&self, on: bool) -> Result<(), PlatformError> {
        let _ = on;
        Err(PlatformError::Unsupported("这个平台不能设开机自启".into()))
    }

    /// 此刻是不是会在开机（登录）时自动启动（用户在系统设置里关掉了的不算）
    fn launches_at_login(&self) -> bool {
        false
    }

    /// 能用的生物识别（有硬件、录入了）；没有时是 `None`。会问系统，可能要一会儿：不要每帧调用
    fn biometric_kind(&self) -> Option<crate::BiometricKind> {
        None
    }

    /// 弹出系统的生物识别确认，做完时调用 `done`（可能在别的线程上）
    fn authenticate(&self, request: crate::BiometricRequest, done: crate::BiometricDone) {
        let _ = request;
        done(Err(crate::BiometricFailure::Unavailable("这个平台没有生物识别".into())));
    }

    /// 开始位置更新，返回编号（[`PlatformBackend::stop_location`] 用）。有新位置、出错时调用 `on_fix`（可能在别的线程上）；
    /// 还没问过用户时系统先问。在主线程上调用
    fn start_location(&self, request: crate::LocationRequest, on_fix: crate::OnFix) -> Result<u32, PlatformError> {
        let _ = (request, on_fix);
        Err(PlatformError::Unsupported("这个平台没有定位".into()))
    }

    /// 停掉位置更新；不认识的编号什么都不做。在主线程上调用
    fn stop_location(&self, id: u32) {
        let _ = id;
    }

}

/// 窗口内容区的大小（物理像素）马上要变了：按它出一帧、呈现，返回之后系统才真的改（见 [`WindowService::watch_live_resize`]）
pub type OnLiveResize = Box<dyn Fn([u32; 2])>;

/// 窗口相关的服务。都只在主线程上有效
pub trait WindowService: Send + Sync {
    /// 窗口所在显示器的颜色能力；不知道时是 `None`（调用方按普通显示器处理）
    fn display_color(&self, window: &dyn HasWindowHandle) -> Option<DisplayColor>;

    /// 窗口所在的显示器接在哪块 GPU 上（Windows：双显卡的台式机上显示器常接在独立显卡上）。渲染先用这块，
    /// 画好的画面不用跨显卡拷过去。不知道、只有一块 GPU 的平台是 `None`
    fn display_adapter(&self, window: &dyn HasWindowHandle) -> Option<crate::DisplayAdapter> {
        let _ = window;
        None
    }

    /// 指针此刻在窗口内容区里的位置（逻辑像素，左上角为原点，可能在窗口外）。拖文件时窗口收不到指针移动事件，用它
    fn pointer_position(&self, window: &dyn HasWindowHandle) -> Option<[f32; 2]>;

    /// 把窗口带到最前面（取消隐藏、还原最小化、成为主窗口）
    fn bring_to_front(&self, window: &dyn HasWindowHandle) -> Result<(), PlatformError>;

    /// 显示窗口但不抢焦点（正在别的窗口里拖动时打开的窗口，抢了焦点那边的拖动就断了）。
    /// 返回做了没有：没做时调用方照常显示（窗口库建窗口时已经按"不激活"处理的平台不用做）
    fn show_inactive(&self, window: &dyn HasWindowHandle) -> bool {
        let _ = window;
        false
    }

    /// 把窗口放到同层窗口的最前面，但不激活、不抢焦点（拖动中让目标窗口盖住被拖的窗口）。返回做了没有
    fn raise_inactive(&self, window: &dyn HasWindowHandle) -> bool {
        let _ = window;
        false
    }

    /// 暂时藏起窗口：看不见，但窗口还在原处、不关、不失去焦点，正在进行的拖动照常收到移动和松开。返回做了没有
    fn set_cloaked(&self, window: &dyn HasWindowHandle, cloaked: bool) -> bool {
        let _ = (window, cloaked);
        false
    }

    /// 按屏幕上从前到后的叠放顺序重排 `windows` 的下标（最前面的窗口排在最前）；
    /// 平台问不到全局叠放顺序（如 Wayland）时返回 `None`，由运行时按最近激活/置前次序回退
    fn sort_windows_front_to_back(&self, windows: &[&dyn HasWindowHandle]) -> Option<Vec<usize>> {
        let _ = windows;
        None
    }

    /// 启动、主窗口显示出来以后调用：没打包成 .app（从终端直接运行可执行文件）时把应用设成普通的前台应用并激活，
    /// 不然窗口出来了却拿不到键盘；打包后由系统按 Info.plist 管，不做。返回做了没有。
    /// 只在 macOS 的主线程上有事做，其他平台返回 `false`
    fn activate_if_unpackaged(&self) -> bool;

    /// 现在正在处理的系统事件是不是滚轮事件。只在 macOS 的主线程上可能是 `true`：那里的窗口库处理滚轮事件时，
    /// 先按滚轮事件自己带的位置补发一个指针移动，这个位置可能是旧的，运行时要靠它认出来
    fn is_handling_wheel_event(&self) -> bool;

    /// 开始把内容拖到应用外面，`at` 是起点（窗口里的逻辑像素）。内容和剪贴板的一样（文件、文字、带格式的文字、图片、
    /// 应用自己定的格式），接收的程序挑自己认的；可以是空的，这时只有这个进程自己的窗口认得
    /// （[`crate::external_drag::ExternalDataKinds::own`]）。开始了返回 `Ok`，结束时调用 `on_end`（是否放下了）
    fn begin_drag_out(
        &self,
        window: &dyn HasWindowHandle,
        content: &crate::ClipboardContent,
        at: [f32; 2],
        on_end: Box<dyn FnOnce(bool)>,
    ) -> Result<(), PlatformError>;

    /// 取消正在进行的拖到应用外面的会话（应用要退出时）：会话按没被接住结束（调用 `on_end(false)`）。
    /// 系统的会话在等指针松开时，应用的事件循环退不出来（macOS），所以退出前先取消。
    /// 取消了返回 `true`；没有进行中的会话、会话不挡着退出的平台什么都不做，返回 `false`
    fn cancel_drag_out(&self) -> bool {
        false
    }

    /// 开始接收别的应用拖来的内容，回调在主线程上。文件窗口库自己接的平台（macOS、Linux）上文件照旧走窗口库的事件。
    /// 窗口库只提供文件的平台（Linux）返回"不支持"，文件照样能拖
    fn listen_external_drag(&self, window: &dyn HasWindowHandle, on_drag: OnExternalDrag) -> Result<(), PlatformError> {
        let _ = (window, on_drag);
        Err(PlatformError::Unsupported("这个平台的窗口库只提供文件拖放".into()))
    }

    /// 不再接收（关窗口前调用）
    fn stop_external_drag(&self, window: &dyn HasWindowHandle) {
        let _ = window;
    }

    /// 密码框有焦点（窗口在前面）时打开系统的安全输入，`on` 为假时关上：打开期间别的程序的键盘监听读不到按键。
    /// 整个进程一份，重复打开、关上没有影响。macOS 是 `EnableSecureEventInput`；别的平台没有对应的系统设置，
    /// 返回"不支持"（密码框照样不开输入法）
    fn set_secure_input(&self, on: bool) -> Result<(), PlatformError> {
        let _ = on;
        Err(PlatformError::Unsupported("这个平台没有系统的安全输入".into()))
    }

    /// 系统的安全输入此刻开着（本进程或别的进程打开的都算；不支持的平台是 `false`）
    fn is_secure_input_enabled(&self) -> bool {
        false
    }

    /// 让窗口的输入法放弃正在组的字（没确定的字丢掉，候选框收起）。界面放弃了组字（点了别处、换了焦点）时在关、开输入法之前调用：
    /// Windows 上关、开输入法只是把输入法的上下文摘下、挂回，组到一半的字还留在里面（下一个键接着组，或者被当成确定的字送回来），
    /// 要通知输入法取消（`ImmNotifyIME` 的 `CPS_CANCEL`）。返回通知了没有；别的平台关、开输入法就够了，什么都不做，返回 `false`
    fn cancel_ime_composition(&self, window: &dyn HasWindowHandle) -> bool {
        let _ = window;
        false
    }

    /// 窗口隐藏了标题栏（`TitleBar::Hidden`），窗口库的窗口属性已经设好：平台补上窗口库不管的那些
    /// （macOS 摆系统窗口按钮、盯着 AppKit 重新摆放；Windows 回答窗口边缘和最大化按钮的命中）。
    /// 度量变了调用 `on_change`，调用方再读 [`Self::title_bar_metrics`]
    fn attach_title_bar(&self, window: &dyn HasWindowHandle, options: TitleBarOptions, on_change: OnTitleBarChange) -> Result<(), PlatformError> {
        let _ = (window, options, on_change);
        Err(PlatformError::Unsupported("这个平台不能隐藏标题栏".into()))
    }

    /// 窗口要关了：放掉 [`Self::attach_title_bar`] 和材质留着的东西
    fn detach_title_bar(&self, window: &dyn HasWindowHandle) {
        let _ = window;
    }

    /// 改系统窗口按钮的位置。没有系统窗口按钮的平台什么都不做
    fn set_title_bar_options(&self, window: &dyn HasWindowHandle, options: TitleBarOptions) -> Result<(), PlatformError> {
        let _ = (window, options);
        Ok(())
    }

    /// 系统可能重新摆放了标题栏（比如改了窗口标题）：再摆一次
    fn refresh_title_bar(&self, window: &dyn HasWindowHandle) {
        let _ = window;
    }

    /// 隐藏了的标题栏此刻占了多少；不支持时是 `None`
    fn title_bar_metrics(&self, window: &dyn HasWindowHandle) -> Option<TitleBarMetrics> {
        let _ = window;
        None
    }

    /// 应用自己画的最大化按钮的范围（内容区里的逻辑像素，`[x, y, 宽, 高]`）：系统按最大化按钮对待它（Windows 11 悬停时弹贴靠布局）。
    /// 没有这回事的平台什么都不做
    fn set_maximize_button_area(&self, window: &dyn HasWindowHandle, area: Option<[f32; 4]>) {
        let _ = (window, area);
    }

    /// 隐藏了标题栏的窗口在内容区外面还有多宽的系统边框（物理像素，左右两条加起来、下边一条）：
    /// Windows 上留着系统的边框好在窗口外面拖着改大小，窗口库却按"无边框的窗口内容区就是整个窗口"换算要的大小，
    /// 要内容区是某个大小时把它加上再要。没有这回事（别的平台、没隐藏标题栏、最大化、全屏）时是 `None`
    fn hidden_title_bar_frame(&self, window: &dyn HasWindowHandle) -> Option<[u32; 2]> {
        let _ = window;
        None
    }

    /// 系统设置里双击标题栏该做什么
    fn title_bar_action(&self) -> TitleBarAction {
        TitleBarAction::Zoom
    }

    /// 带系统标题栏的窗口，标题栏和边框由系统（窗口管理器、合成器）画。`false` 时框架自己画标题栏：
    /// Linux 上没有服务端装饰的 Wayland 合成器（GNOME），窗口库自己画的那一套标题不按字回退，中文显示成方块
    fn server_side_decorations(&self, display: &dyn HasDisplayHandle) -> bool {
        let _ = display;
        true
    }

    /// 框架自己画标题栏时窗口按钮怎么摆：系统设置里的布局，读不到时三个都在右边
    fn window_buttons(&self) -> WindowButtons {
        WindowButtons::default()
    }

    /// 等这次系统事件处理完，在窗口库的事件回调外面执行 `f`（主线程）。
    /// macOS 上窗口缩放的动画在调用里同步跑完：在窗口库的回调里开始的话，动画期间窗口改大小的事件被窗口库攒到回调返回才交出来，
    /// 这期间一帧也出不了。所以投递到主线程的运行循环，下一次转起来时执行。别的平台没有这回事，直接执行
    fn run_outside_event_callback(&self, f: Box<dyn FnOnce()>) {
        f();
    }

    /// 窗口的大小真正变之前回调 `on_resize`（主线程，在系统改大小的那次调用里面）：调用方按新大小出一帧、呈现，
    /// 返回之后系统才把新的窗口大小交给合成器，画面和窗口大小同时变（Windows：在 `WM_NCCALCSIZE` 里）。
    /// 回调里引起的改大小不再回调。没有这条路的平台返回"不支持"，调用方照旧在大小变了以后出帧
    fn watch_live_resize(&self, window: &dyn HasWindowHandle, on_resize: OnLiveResize) -> Result<(), PlatformError> {
        let _ = (window, on_resize);
        Err(PlatformError::Unsupported("这个平台改窗口大小时没有先出帧的机会".into()))
    }

    /// 窗口自己的位图（Windows：画面放在系统合成的对象上时垫在下面，改大小时没赶上的地方露出来）用这个颜色填（8 位 sRGB），
    /// `None` 不填。要在 [`Self::watch_live_resize`] 之后调用；没有这回事的平台什么都不做
    fn set_window_background(&self, window: &dyn HasWindowHandle, color: Option<[u8; 3]>) {
        let _ = (window, color);
    }

    /// 主线程此刻在系统自己的模态循环里（Windows：拖动窗口、改窗口大小，菜单打开着）。这期间窗口库照常交出窗口事件和
    /// 投递的事件，但不报告"这一轮处理完了"，也不按截止时间醒来：运行时要在收到的事件里自己推进一轮，
    /// 截止时间交给 [`Self::wake_in_modal_loop`]。别的平台没有这回事，是 `false`
    fn is_in_modal_loop(&self) -> bool {
        false
    }

    /// 过 `after` 用 `waker` 叫醒事件循环一次，系统的模态循环里也算数（之前定的作废）；`None` 只取消。
    /// 窗口库自己按截止时间醒来、没有模态循环的平台什么都不做
    fn wake_in_modal_loop(&self, after: Option<Duration>, waker: &std::task::Waker) {
        let _ = (after, waker);
    }

    /// 窗口的外框（标题栏、边框、窗口材质的底色）用深色还是浅色，跟着应用的外观。`backdrop` 是窗口此刻的材质。
    /// Windows 的材质默认按浅色画：在窗口上写深色的标记（要在设材质类型之前），已经有材质时再设一次材质类型颜色才换。
    /// macOS、Linux 由窗口库的主题管，默认什么都不做
    fn set_window_dark(&self, window: &dyn HasWindowHandle, dark: bool, backdrop: WindowMaterial) -> Result<(), PlatformError> {
        let _ = (window, dark, backdrop);
        Ok(())
    }

    /// 窗口刚显示：macOS 上把这次的图层改动马上交给系统合成（`CATransaction::flush`），不等主线程回到事件循环。
    /// 窗口早一点上屏，系统也早一点把它算成看得见的（看不见的窗口 wgpu 不给画布，第一帧要等到那时才画得上）。
    /// 别的平台什么都不做
    fn window_shown(&self, window: &dyn HasWindowHandle) {
        let _ = window;
    }

    /// 窗口背后的材质。不支持时返回"不支持"，窗口照常不透明
    fn set_window_backdrop(&self, window: &dyn HasWindowHandle, backdrop: WindowMaterial) -> Result<(), PlatformError> {
        let _ = (window, backdrop);
        Err(PlatformError::Unsupported("这个平台没有窗口材质".into()))
    }

    /// 窗口的交换链要放在系统合成的对象上才能带透明时（Windows）给它建一个；窗口的表面本来就能带透明的平台返回 `Ok(None)`
    fn composition_target(&self, window: &dyn HasWindowHandle) -> Result<Option<Box<dyn CompositionTarget>>, PlatformError> {
        let _ = window;
        Ok(None)
    }
}

/// 窗口上一个系统合成的对象（Windows 的 DirectComposition）：渲染的交换链放在它上面才能带透明
pub trait CompositionTarget {
    /// 视觉对象（`IDCompositionVisual`）的指针，建表面时要。对象活着时一直有效
    fn visual(&self) -> *mut std::ffi::c_void;

    /// 表面配置好以后提交，系统才开始合成它
    fn commit(&self) -> Result<(), PlatformError>;
}

/// 系统外观的服务
pub trait AppearanceService: Send + Sync {
    /// 系统是不是深色外观；不知道时是 `None`
    fn is_dark_mode(&self) -> Option<bool>;

    /// 托盘所在的任务栏、面板是不是深色（托盘图标按它着色）；不用知道时是 `None`
    fn is_panel_dark(&self) -> Option<bool>;

    /// 系统的强调色（sRGB）
    fn accent_color(&self) -> Option<[u8; 3]>;

    /// 打开了"减少动态效果"
    fn is_motion_reduced(&self) -> bool;

    /// 在后台监视系统设置，深浅色、强调色、减少动态效果变了时调用 `on_change`（在后台线程里）
    fn watch_settings(&self, on_change: SettingsChanged);
}

/// 运行环境的服务
pub trait EnvironmentService: Send + Sync {
    /// 用户首选的语言（BCP 47，如 `"zh-Hans-CN"`、`"en-US"`）
    fn preferred_language(&self) -> Option<String>;

    /// 开着低电量模式（macOS 上窗口画面会被限制在 60fps）
    fn is_low_power_mode(&self) -> bool;

    /// 打包后的应用名；没打包时是 `None`
    fn bundle_name(&self) -> Option<String>;
}

/// 剪贴板的服务。整个进程共用一个剪贴板实例。读的时候没有这种内容不算错（`Ok(None)`、空列表），
/// 这个平台做不到才是"不支持"
pub trait ClipboardService: Send + Sync {
    /// 剪贴板里的文字；没有文字时是 `Ok(None)`
    fn read_text(&self) -> Result<Option<String>, PlatformError>;

    /// 把文字放进剪贴板
    fn write_text(&self, text: &str) -> Result<(), PlatformError>;

    /// 现在剪贴板上有哪些格式，按文件、图片、带格式的文字、纯文字排
    fn formats(&self) -> Result<Vec<ClipFormat>, PlatformError>;

    /// 剪贴板里带格式的文字（RTF，见 [`crate::clipboard::rtf`]）
    fn read_rich_text(&self) -> Result<Option<Vec<u8>>, PlatformError>;

    /// 剪贴板里的图片。访达、资源管理器复制文件时可能带着文件的图标：有文件时先看文件
    fn read_image(&self) -> Result<Option<RgbaImage>, PlatformError>;

    /// 剪贴板里的文件
    fn read_files(&self) -> Result<Vec<PathBuf>, PlatformError>;

    /// 剪贴板里应用自己定的格式 `format` 的字节（见 [`crate::ClipboardContent::custom`]），原样交回；没有这种格式时是 `Ok(None)`。
    /// 默认不支持（[`Capabilities::supports_clipboard_custom`]）
    fn read_custom(&self, format: &str) -> Result<Option<Vec<u8>>, PlatformError> {
        let _ = format;
        Err(PlatformError::Unsupported("这个平台的剪贴板放不了应用自己定的格式".into()))
    }

    /// 换掉剪贴板的内容，一次放几种格式；什么都没有时是清空。
    /// 一次只能放一种的平台（[`Capabilities::supports_clipboard_multiple_formats`]）放最优先的一种：文件、图片、文字
    fn write(&self, content: &ClipboardContent) -> Result<(), PlatformError>;
}

/// 对话框的服务
pub trait DialogService: Send + Sync {
    /// 弹出文件对话框，马上返回；用户选好或取消后调用 `done`（取消时是空列表）。
    /// macOS 上只能在主线程打开、在主线程完成；Windows、Linux 在对话框自己的线程里完成
    fn file_dialog(&self, options: DialogOptions, parent: Option<&dyn HasWindowHandle>, done: DialogDone);

    /// 像用户点"取消"一样关掉所有开着的文件对话框，返回关掉了几个
    fn cancel_file_dialogs(&self) -> usize;

    /// 模态的出错提示框，用户关掉后返回（只在主线程；没有提示框的平台什么都不做）
    fn alert(&self, title: &str, message: &str);

    /// 弹出系统的打印对话框（选打印机、纸张、份数），用户关掉后调用 `done`：选好是 `Ok(Some(..))`，取消是 `Ok(None)`。
    /// 选好以后不管印不印都要交一次 [`Self::print`]（不印时交空的页），对话框给的打印机才释放。
    /// macOS 上只能在主线程打开，有 `parent` 时是它的表单，在主线程完成；Windows 要有 `parent`，在对话框自己的线程里完成。
    /// 默认不支持（[`Capabilities::supports_print`]）
    fn print_dialog(&self, parent: Option<&dyn HasWindowHandle>, done: crate::PrintDialogDone) {
        let _ = parent;
        done(Err(PlatformError::Unsupported("这个平台还不能打印".into())));
    }

    /// 把画好的每一页交给对话框选好的打印机：每页铺满能印到的范围（[`crate::PrintSetup::printable`]，按它的比例画），
    /// `title` 是打印队列里的名字。交给系统的打印队列以后调用 `done`（用户在系统接着弹的界面里取消了是 `Ok(false)`）：
    /// macOS 上显示进度、印完才返回，在主线程完成；Windows 在自己的线程里印、完成。没有页时只释放打印机
    fn print(&self, setup: crate::PrintSetup, title: &str, pages: Vec<crate::RgbaImage>, done: crate::PrintDone) {
        let _ = (setup, title, pages);
        done(Err(PlatformError::Unsupported("这个平台还不能打印".into())));
    }

    /// 弹出系统的照片选择（最多 `limit` 张，`include_videos` 时视频也能选），选好的拷进应用的缓存目录，
    /// 选好或取消时调用 `done`（取消时是空列表，可能在别的线程）。默认没有（[`Capabilities::supports_photo_picker`]）：马上交回空的
    fn pick_photos(&self, limit: usize, include_videos: bool, done: DialogDone) {
        let _ = (limit, include_videos);
        done(Vec::new());
    }

    /// 弹出系统的相机拍一张，拍好的放在应用的缓存目录里：拍好时 `done` 收到它的路径，取消时是空列表（可能在别的线程）。
    /// 默认没有相机（[`Capabilities::supports_camera`]）：马上交回空的
    fn take_photo(&self, done: DialogDone) {
        done(Vec::new());
    }
}

/// 外壳的服务：用默认应用打开、在文件管理器里显示
pub trait ShellService: Send + Sync {
    /// 用系统默认的应用打开网址（`https:`、`mailto:`、自定义协议……）
    fn open_url(&self, url: &str) -> Result<(), PlatformError>;

    /// 用默认应用打开文件，文件夹在文件管理器里打开。不存在时是错误，不调用系统
    fn open_path(&self, path: &Path) -> Result<(), PlatformError>;

    /// 在文件管理器里显示并选中。不存在时是错误，不调用系统
    fn reveal_path(&self, path: &Path) -> Result<(), PlatformError>;

    /// 弹出系统的分享面板：文字、网址、文件（绝对路径）；`title` 是面板的标题（有的系统不显示）。
    /// 默认没有（[`Capabilities::supports_share`]）
    fn share(&self, content: &ShareContent) -> Result<(), PlatformError> {
        let _ = content;
        Err(PlatformError::Unsupported("这个平台没有分享面板".into()))
    }
}

/// 要分享的内容（[`ShellService::share`]）
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ShareContent {
    /// 文字
    pub text: Option<String>,
    /// 网址
    pub url: Option<String>,
    /// 文件（绝对路径）
    pub files: Vec<PathBuf>,
    /// 面板的标题
    pub title: Option<String>,
}

impl ShareContent {
    /// 文字、网址、文件、标题
    pub fn new(text: Option<String>, url: Option<String>, files: Vec<PathBuf>, title: Option<String>) -> Self {
        Self { text, url, files, title }
    }
}

/// 一条要发的通知
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotificationRequest {
    /// 标题
    pub title: String,
    /// 正文
    pub body: String,
    /// 动作按钮的文字。回答里按下标说是哪一个
    pub actions: Vec<String>,
    /// 附带的数据：发通知的进程已经不在了（应用退出过）时再点，原样交给 [`NotificationService::listen_activations`]
    pub data: String,
}

impl NotificationRequest {
    /// 标题是 `title`、正文是 `body`、动作按钮是 `actions` 的通知
    pub fn new(title: impl Into<String>, body: impl Into<String>, actions: Vec<String>) -> Self {
        Self { title: title.into(), body: body.into(), actions, data: String::new() }
    }
}

/// 用户对通知做了什么
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NotificationResponse {
    /// 点了通知本身
    Click,
    /// 点了第几个动作按钮（从 0 数）
    Action(usize),
}

/// 用户点了通知（在系统的线程或主线程上调用，调用方自己转回主线程）
pub type OnNotificationResponse = Arc<dyn Fn(NotificationResponse) + Send + Sync>;

/// 用户点了别的进程发的通知：同一个应用以前（上一次运行时）发的，那次的回调已经不在了
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct NotificationActivation {
    /// 发通知时的 [`NotificationRequest::data`]
    pub data: String,
    /// 点了什么
    pub response: NotificationResponse,
}

impl NotificationActivation {
    /// 构造一次历史通知激活事件
    pub fn new(data: impl Into<String>, response: NotificationResponse) -> Self {
        Self { data: data.into(), response }
    }
}

/// 收到 [`NotificationActivation`]（在系统的线程上调用，调用方自己转回主线程）
pub type OnNotificationActivation = Box<dyn Fn(NotificationActivation) + Send + Sync>;

/// 系统通知的服务
pub trait NotificationService: Send + Sync {
    /// 发通知。交给系统（或者排进发送的队列）了返回 `Ok`
    fn notify(&self, title: &str, body: &str) -> Result<(), PlatformError>;

    /// 发带动作按钮的通知，用户点了调用 `on_response`。前提和 [`Self::notify`] 一样：
    /// macOS 没打包时是 [`PlatformError::NotPackaged`]
    fn show(&self, request: NotificationRequest, on_response: OnNotificationResponse) -> Result<(), PlatformError>;

    /// 开始接收应用的通知被点了：这个进程发的交给发的时候给的回调，以前的进程发的交给 `on_activation`。
    /// 要在启动早期、声明了应用标识以后调用一次。
    ///
    /// Windows 上登记通知的激活器（COM 的类工厂，CLSID 由应用标识算出来）：横幅收进通知中心以后再点也收得到，
    /// 应用没在运行时系统按快捷方式和注册表里的登记启动应用，把这次点击交到这里。
    /// 别的平台什么都不做：macOS 上以前的通知的回答这里没有接，Linux 的通知随进程结束一起失效
    fn listen_activations(&self, on_activation: OnNotificationActivation) {
        let _ = on_activation;
    }

    /// 通知里显示的应用名（Linux 用；macOS 读 Info.plist，Windows 按应用标识）
    fn set_app_name(&self, name: &str);

    /// 放一下系统的提示音（用户在系统设置里选的那一个），比如按了做不了的键。没有这回事的平台返回"不支持"
    fn beep(&self) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("这个平台没有系统提示音".into()))
    }
}

/// 菜单项的编号：调用方给，点击时原样送回
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MenuItemId(pub u64);

impl MenuItemId {
    /// 平台在应用菜单里补上的"退出"：点了送回这个编号，调用方按自己的方式退出（先问窗口能不能关，再关窗口、结束事件循环）。
    /// macOS 上从程序坞退出、注销时系统请应用退出，也送这个编号。
    /// 调用方自己的菜单项不要用它
    pub const QUIT: Self = Self(u64::MAX);
}

/// 一份菜单：菜单栏的各个菜单，或者托盘的菜单
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuModel {
    /// 依次排列的项
    pub entries: Vec<MenuEntry>,
}

/// 菜单里的一项
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuEntry {
    /// 能点的项
    Item(MenuItemModel),
    /// 子菜单
    Submenu(SubmenuModel),
    /// 分隔线
    Separator,
}

/// 能点的菜单项
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItemModel {
    /// 编号，点击时送回
    pub id: MenuItemId,
    /// 文字
    pub text: String,
    /// 快捷键（如 `"CmdOrCtrl+S"`）
    pub shortcut: Option<String>,
    /// 不能点
    pub disabled: bool,
    /// 有勾选状态时是 `Some`
    pub checked: Option<bool>,
}

/// 子菜单
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmenuModel {
    /// 标题
    pub title: String,
    /// 里面的项
    pub entries: Vec<MenuEntry>,
    /// 是应用菜单（macOS 菜单栏的第一个，系统补上关于、服务、隐藏、退出）
    pub is_application_menu: bool,
}

/// 改一个菜单项：`None` 的不改
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuItemUpdate {
    /// 新的文字
    pub text: Option<String>,
    /// 能不能点
    pub disabled: Option<bool>,
    /// 勾选
    pub checked: Option<bool>,
    /// 快捷键，写法同 [`MenuItemModel::shortcut`]，空的是去掉
    pub shortcut: Option<String>,
}

/// 菜单项被点了（在系统的线程或主线程上调用，调用方自己转回主线程）
pub type OnMenuItem = Arc<dyn Fn(MenuItemId) + Send + Sync>;

/// 菜单栏的服务。只在主线程上用（菜单对象建在主线程上）
pub trait MenuService: Send + Sync {
    /// 装上菜单栏，换掉之前的。macOS 把菜单栏的第一项当作应用菜单：第一项不是应用菜单（[`SubmenuModel::is_application_menu`]）时
    /// 补上一个，名字是 `app_name`。点了菜单项调用 `on_item`（可能不在主线程）
    fn set_menu_bar(&self, menu: MenuModel, app_name: &str, on_item: OnMenuItem) -> Result<(), PlatformError>;

    /// 改一个菜单项
    fn update_item(&self, id: MenuItemId, update: MenuItemUpdate) -> Result<(), PlatformError>;

    /// 新窗口创建好了：菜单栏长在窗口里的平台（Windows）把菜单栏挂上去
    fn attach_window(&self, window: &dyn HasWindowHandle) -> Result<(), PlatformError>;

    /// 窗口要关了：摘下菜单栏
    fn detach_window(&self, window: &dyn HasWindowHandle);
}

/// 托盘图标的位图
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayImage {
    /// RGBA 像素，一行接一行，`size × size` 个
    pub rgba: Vec<u8>,
    /// 边长（像素）
    pub size: u32,
    /// 模板图标：系统按菜单栏的深浅着色（macOS），只看透明度
    pub template: bool,
}

/// 托盘图标要的位图：几种边长、单色图标画成什么颜色、是不是模板图标。调用方按它画好再交过来
/// （[`TrayModel::icons`]、[`TrayService::set_icon`]）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayIconFormat {
    /// 边长（像素），几种都要时每种画一张，按这个顺序给
    pub sizes: Vec<u32>,
    /// 单色图标的颜色（sRGB）：按任务栏、面板的深浅是白色或接近黑色；模板图标是黑色
    pub rgb: [u8; 3],
    /// 画成模板图标（系统按菜单栏的深浅着色，只看透明度）
    pub template: bool,
}

/// 一个托盘图标
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayModel {
    /// 图标：同一个图标的几种边长（按 [`TrayService::icon_format`] 画的），没有图标时是空的
    pub icons: Vec<TrayImage>,
    /// 指针停在上面时的提示
    pub tooltip: Option<String>,
    /// 图标旁边的文字（只有 macOS 显示）
    pub title: Option<String>,
    /// 菜单
    pub menu: Option<MenuModel>,
}

/// 托盘图标被点了（左键）
pub type OnTrayClick = Arc<dyn Fn() + Send + Sync>;

/// 托盘的服务。只在主线程上用
pub trait TrayService: Send + Sync {
    /// 托盘图标此刻该画成什么样（几种边长、颜色、是不是模板图标）。任务栏、面板的深浅变了以后再问一次，颜色可能变了
    fn icon_format(&self) -> TrayIconFormat;

    /// 放上托盘图标，换掉之前的。有 `on_click` 时左键点图标调用它，没有时左键也打开菜单。
    /// 点了菜单项、图标时调用的回调可能不在主线程
    fn set_tray(&self, tray: TrayModel, on_item: OnMenuItem, on_click: Option<OnTrayClick>) -> Result<(), PlatformError>;

    /// 改托盘菜单里的一项
    fn update_item(&self, id: MenuItemId, update: MenuItemUpdate) -> Result<(), PlatformError>;

    /// 改图标旁边的文字
    fn set_title(&self, title: Option<&str>) -> Result<(), PlatformError>;

    /// 换图标（几种边长）
    fn set_icon(&self, icons: Vec<TrayImage>) -> Result<(), PlatformError>;

    /// 拿掉托盘图标
    fn remove_tray(&self);
}

/// 单实例和打开请求的服务
pub trait SingleInstanceService: Send + Sync {
    /// 按标识决定这个进程是第一个实例还是后启动的（见 [`crate::single_instance::acquire`]）
    fn acquire(&self, id: &str, wait: bool) -> Result<InstanceRole, PlatformError>;

    /// 系统会不会把打开网址、文档的请求作为事件送来（macOS 打包后）
    fn delivers_open_events(&self) -> bool;

    /// 开始接收系统送来的打开请求（主线程上调用，回调也在主线程）
    fn listen_open_events(&self, on_open: OnOpen);

    /// 启动过程中收下系统送来的打开请求，最多等 `timeout`（后启动的进程转发前用）
    fn collect_launch_events(&self, timeout: Duration) -> Opened;
}
