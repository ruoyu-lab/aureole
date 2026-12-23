//! 系统集成的平台一侧：运行时用的平台后端（[`backend`]），把它装进核心的注入点（[`SystemBackend`]：系统设置、剪贴板、
//! 打开网址），外观、减少动态效果、强调色变了时报告给核心；另有只在桌面上才有的服务：用默认应用打开文件、在访达里显示、系统通知。
//!
//! 平台相关的都从后端的服务走（三个平台各有实现：macOS 是 AppKit；Windows 是注册表、Shell、WinRT 的通知；
//! Linux 是 D-Bus 上的 XDG 门户和通知服务），各平台的差别见各函数的说明。服务出错时带着原因（`PlatformError`），
//! 这里把原因记进日志，对应用照旧返回 `bool`。
//!
//! 对应用公开的读设置、剪贴板、打开网址的函数先装上平台的实现再交给核心：在 `App::run` 之前（比如 `main` 里）调用也问得到系统

use std::path::Path;
use std::sync::Once;

use platform::system::{DialogKind, DialogOptions, FileFilter};
use platform::{LineEdgeKeys, ModifierKey, PlatformBackend, RedoKeys};
use scene::Color;

use aureole_core::host::SystemBackend;
use aureole_core::{Appearance, Conventions, Date, DisplayInfo, FileDialogDone, FileDialogKind, FileDialogRequest, Haptic, Modifiers, Time};
use raw_window_handle::HasWindowHandle;

/// 运行时用的平台后端：进程里唯一的本机后端。平台相关的事（帧时钟、系统设置、剪贴板、对话框、通知、菜单托盘……）都从它走
pub(crate) fn backend() -> &'static dyn PlatformBackend {
    platform::native()
}

/// 平台的实现：设置、剪贴板、打开网址都问后端。剪贴板是后端里整个进程唯一的实例（X11 上最后一个实例释放时内容会没了）
struct PlatformSystem;

impl SystemBackend for PlatformSystem {
    fn appearance(&self) -> Appearance {
        detect()
    }

    fn is_motion_reduced(&self) -> bool {
        backend().appearance().is_motion_reduced()
    }

    fn accent_color(&self) -> Option<Color> {
        detect_accent()
    }

    fn read_clipboard(&self) -> Option<String> {
        backend().clipboard().read_text().unwrap_or_else(|error| {
            tracing::debug!("读不了剪贴板：{error}");
            None
        })
    }

    fn write_clipboard(&self, text: String) -> bool {
        backend().clipboard().write_text(&text).map_err(|error| tracing::warn!("写不进剪贴板：{error}")).is_ok()
    }

    fn open_url(&self, url: &str) -> bool {
        backend().shell().open_url(url).map_err(|error| tracing::warn!(%url, "打不开网址：{error}")).is_ok()
    }

    fn conventions(&self) -> Conventions {
        conventions(backend().conventions())
    }

    fn file_dialog(&self, request: FileDialogRequest, done: FileDialogDone) {
        // 父窗口：发起的窗口（macOS 上对话框是它的表单）。Windows、Linux 上从菜单栏、托盘、定时器里打开时没有发起的窗口，
        // 用最近有焦点的（再不行最早打开的）：Windows 上没有父窗口的对话框出现在屏幕左上角，窗口也不等它关掉
        let parent = crate::window::current_window()
            .or_else(|| if cfg!(target_os = "macos") { None } else { crate::window::front_window() })
            .and_then(crate::window::native);
        backend().dialog().file_dialog(dialog_options(request), parent.as_deref().map(|w| w as &dyn HasWindowHandle), done);
    }

    /// 系统有照片选择时用它（手机）；没有时是文件对话框，按图片（和视频）的扩展名过滤
    fn pick_photos(&self, request: aureole_core::PhotoRequest, done: FileDialogDone) {
        if backend().capabilities().supports_photo_picker {
            backend().dialog().pick_photos(request.limit, request.include_videos, done);
            return;
        }
        let mut extensions = vec!["png", "jpg", "jpeg", "gif", "webp", "heic", "heif", "bmp", "tiff"];
        if request.include_videos {
            extensions.extend(["mp4", "mov", "m4v", "webm", "mkv"]);
        }
        let mut dialog = FileDialogRequest::new(FileDialogKind::OpenFile);
        dialog.multiple = request.limit > 1;
        dialog.filters.push(aureole_core::FileFilter { name: if request.include_videos { "照片和视频".into() } else { "图片".into() }, extensions: extensions.into_iter().map(String::from).collect() });
        self.file_dialog(dialog, Box::new(move |mut paths: Vec<std::path::PathBuf>| {
            paths.truncate(request.limit.max(1));
            done(paths);
        }));
    }

    fn take_photo(&self, done: FileDialogDone) {
        backend().dialog().take_photo(done);
    }

    fn share(&self, request: aureole_core::ShareRequest) -> bool {
        let content = platform::ShareContent::new(request.text, request.url, request.files, request.title);
        match backend().shell().share(&content) {
            Ok(()) => true,
            Err(error) => {
                tracing::debug!("分享面板：{error}");
                false
            }
        }
    }

    /// 用任意一个打开着的窗口问系统：每个显示器的物理坐标按它自己的缩放比例换成逻辑像素，
    /// 和窗口的 `position()`（按窗口所在显示器的比例换算）在同一个显示器上对得上
    fn displays(&self) -> Vec<DisplayInfo> {
        let Some(window) = crate::window::front_window().and_then(crate::window::native) else { return Vec::new() };
        window.displays()
    }

    fn local_time(&self) -> Option<(Date, Time)> {
        let [year, month, day, hour, minute, second] = platform::system::local_time()?;
        // 闰秒可能报告 60：停在 59
        let time = Time::checked(u8::try_from(hour).ok()?, u8::try_from(minute).ok()?, u8::try_from(second).ok()?.min(59))?;
        Some((Date::checked(year, u8::try_from(month).ok()?, u8::try_from(day).ok()?)?, time))
    }

    fn haptic(&self, kind: Haptic) {
        let kind = match kind {
            Haptic::Light => platform::Haptic::Light,
            Haptic::Medium => platform::Haptic::Medium,
            Haptic::Heavy => platform::Haptic::Heavy,
            Haptic::Selection => platform::Haptic::Selection,
            Haptic::Success => platform::Haptic::Success,
            Haptic::Warning => platform::Haptic::Warning,
            Haptic::Error => platform::Haptic::Error,
            _ => return,
        };
        platform::with_backend(|backend| backend.haptic(kind));
    }

    fn set_keep_awake(&self, on: bool) -> bool {
        platform::with_backend(|backend| backend.set_keep_awake(on))
    }

    fn set_orientation(&self, orientation: aureole_core::Orientation) -> bool {
        let orientation = platform_orientation(orientation);
        platform::with_backend(|backend| backend.set_orientation(orientation))
    }

    fn set_badge(&self, count: u32) -> bool {
        platform::with_backend(|backend| backend.set_badge(count))
    }

    fn secret(&self, request: aureole_core::SecretRequest, done: aureole_core::SecretDone) {
        // 钥匙串、密钥环可能等用户在系统的窗口里解锁：在后台线程上做，做完回调
        let work = move || {
            let result = platform::with_backend(|backend| match &request {
                aureole_core::SecretRequest::Read(key) => backend.read_secret(key),
                aureole_core::SecretRequest::Write(key, value) => backend.write_secret(key, value).map(|()| None),
                aureole_core::SecretRequest::Delete(key) => backend.delete_secret(key).map(|()| None),
                _ => Err(platform::PlatformError::Unsupported("不认识的安全存储请求".into())),
            });
            done(result.map_err(secret_error));
        };
        if let Err(error) = std::thread::Builder::new().name("aureole-secrets".into()).spawn(work) {
            tracing::warn!("安全存储的线程开不出来：{error}");
        }
    }

    fn register_global_shortcut(
        &self,
        modifiers: aureole_core::Modifiers,
        key: &aureole_core::PhysicalKey,
        on_press: aureole_core::OnGlobalShortcut,
    ) -> Result<u32, aureole_core::GlobalShortcutError> {
        let hotkey = platform_hotkey(modifiers, key);
        platform::with_backend(|backend| backend.register_hotkey(&hotkey, on_press)).map_err(|error| match error {
            platform::PlatformError::Denied(reason) => aureole_core::GlobalShortcutError::Taken(reason.into_owned()),
            platform::PlatformError::System(reason) => aureole_core::GlobalShortcutError::Invalid(reason.into_owned()),
            error => aureole_core::GlobalShortcutError::Unsupported(error.reason().to_owned()),
        })
    }

    fn unregister_global_shortcut(&self, id: u32) {
        platform::with_backend(|backend| backend.unregister_hotkey(id));
    }

    fn set_launch_at_login(&self, on: bool) -> Result<(), aureole_core::LaunchAtLoginError> {
        platform::with_backend(|backend| backend.set_launch_at_login(on)).map_err(|error| match error {
            platform::PlatformError::Unsupported(reason) | platform::PlatformError::NotPackaged(reason) => aureole_core::LaunchAtLoginError::Unsupported(reason.into_owned()),
            platform::PlatformError::Denied(reason) => aureole_core::LaunchAtLoginError::Denied(reason.into_owned()),
            error => aureole_core::LaunchAtLoginError::Failed(error.reason().to_owned()),
        })
    }

    fn launches_at_login(&self) -> bool {
        platform::with_backend(|backend| backend.launches_at_login())
    }

    fn biometric_kind(&self) -> Option<aureole_core::BiometricKind> {
        platform::with_backend(|backend| backend.biometric_kind()).map(biometric_kind)
    }

    fn authenticate(&self, request: aureole_core::BiometricRequest, done: aureole_core::BiometricDone) {
        let mut platform_request = platform::BiometricRequest::new(request.reason).allow_passcode(request.allow_passcode);
        if let Some(label) = request.cancel_label {
            platform_request = platform_request.cancel_label(label);
        }
        platform::with_backend(|backend| backend.authenticate(platform_request, Box::new(move |result| done(result.map_err(biometric_error)))));
    }

    fn start_location(&self, request: aureole_core::LocationRequest, on_update: aureole_core::OnLocation) -> Result<u32, aureole_core::LocationError> {
        let mut platform_request = platform::LocationRequest::default();
        platform_request.precise = request.precise;
        platform_request.distance_filter = request.distance_filter;
        let on_fix: platform::OnFix = std::sync::Arc::new(move |result| on_update(result.map(position).map_err(location_error)));
        platform::with_backend(|backend| backend.start_location(platform_request, on_fix)).map_err(|error| match error {
            platform::PlatformError::Denied(_) => aureole_core::LocationError::Denied,
            platform::PlatformError::Unsupported(reason) | platform::PlatformError::NotPackaged(reason) => aureole_core::LocationError::Unavailable(reason.into_owned()),
            error => aureole_core::LocationError::Failed(error.reason().to_owned()),
        })
    }

    fn stop_location(&self, id: u32) {
        platform::with_backend(|backend| backend.stop_location(id));
    }
}

/// 平台层的位置换成核心的
pub(crate) fn position(fix: platform::Fix) -> aureole_core::Position {
    let mut position = aureole_core::Position::new(fix.latitude, fix.longitude, fix.accuracy);
    position.altitude = fix.altitude;
    position.altitude_accuracy = fix.altitude_accuracy;
    position.heading = fix.heading;
    position.speed = fix.speed;
    if fix.timestamp.is_finite() && fix.timestamp >= 0.0 {
        position.timestamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs_f64(fix.timestamp / 1000.0);
    }
    position
}

/// 平台层的定位失败换成核心的
pub(crate) fn location_error(failure: platform::LocationFailure) -> aureole_core::LocationError {
    match failure {
        platform::LocationFailure::Denied => aureole_core::LocationError::Denied,
        platform::LocationFailure::Unavailable(reason) => aureole_core::LocationError::Unavailable(reason),
        platform::LocationFailure::Failed(reason) => aureole_core::LocationError::Failed(reason),
        other => aureole_core::LocationError::Failed(format!("{other:?}")),
    }
}

/// 平台层的生物识别种类换成核心的
pub(crate) fn biometric_kind(kind: platform::BiometricKind) -> aureole_core::BiometricKind {
    match kind {
        platform::BiometricKind::Face => aureole_core::BiometricKind::Face,
        platform::BiometricKind::Fingerprint => aureole_core::BiometricKind::Fingerprint,
        platform::BiometricKind::Iris => aureole_core::BiometricKind::Iris,
        _ => aureole_core::BiometricKind::Other,
    }
}

/// 平台层的确认失败换成核心的
pub(crate) fn biometric_error(failure: platform::BiometricFailure) -> aureole_core::BiometricError {
    match failure {
        platform::BiometricFailure::Canceled => aureole_core::BiometricError::Canceled,
        platform::BiometricFailure::NotEnrolled => aureole_core::BiometricError::NotEnrolled,
        platform::BiometricFailure::Lockout => aureole_core::BiometricError::Lockout,
        platform::BiometricFailure::Unavailable(reason) => aureole_core::BiometricError::Unavailable(reason),
        platform::BiometricFailure::Failed(reason) => aureole_core::BiometricError::Failed(reason),
        other => aureole_core::BiometricError::Failed(format!("{other:?}")),
    }
}

/// 核心的全局快捷键换成平台层的
pub(crate) fn platform_hotkey(modifiers: aureole_core::Modifiers, key: &aureole_core::PhysicalKey) -> platform::HotKey {
    platform::HotKey::new(key.name()).with(
        modifiers.contains(aureole_core::Modifiers::SHIFT),
        modifiers.contains(aureole_core::Modifiers::CONTROL),
        modifiers.contains(aureole_core::Modifiers::ALT),
        modifiers.contains(aureole_core::Modifiers::SUPER),
    )
}

/// 核心的屏幕方向换成平台层的
pub(crate) fn platform_orientation(orientation: aureole_core::Orientation) -> platform::Orientation {
    match orientation {
        aureole_core::Orientation::Portrait => platform::Orientation::Portrait,
        aureole_core::Orientation::Landscape => platform::Orientation::Landscape,
        _ => platform::Orientation::Any,
    }
}

/// 平台层的错误换成安全存储的
pub(crate) fn secret_error(error: platform::PlatformError) -> aureole_core::SecretError {
    match error {
        platform::PlatformError::Unsupported(reason) | platform::PlatformError::NotPackaged(reason) => aureole_core::SecretError::Unsupported(reason.into_owned()),
        platform::PlatformError::Denied(reason) => aureole_core::SecretError::Denied(reason.into_owned()),
        error => aureole_core::SecretError::Failed(error.reason().to_owned()),
    }
}

/// 核心的请求换成平台层的设置
pub(crate) fn dialog_options(request: FileDialogRequest) -> DialogOptions {
    DialogOptions {
        kind: match request.kind {
            FileDialogKind::OpenFile => DialogKind::OpenFile,
            FileDialogKind::OpenDirectory => DialogKind::OpenDirectory,
            FileDialogKind::Save => DialogKind::Save,
        },
        multiple: request.multiple,
        title: request.title,
        directory: request.directory,
        file_name: request.file_name,
        filters: request.filters.into_iter().map(|f| FileFilter { name: f.name, extensions: f.extensions }).collect(),
    }
}

/// 这个平台此刻能做什么（有没有菜单栏、托盘、系统通知，拖不拖得到应用外面……）：
/// 没有的时候把入口放进窗口里，而不是让用户点了没反应。关掉 `menus` 特性时菜单栏和托盘都报告没有。
///
/// ```no_run
/// let can = aureole::capabilities();
/// if !can.supports_tray {
///     // 没有托盘：常驻的状态放在窗口里
/// }
/// ```
pub fn capabilities() -> platform::Capabilities {
    platform::with_backend(|backend| backend.capabilities())
}

/// 平台层的惯例换成核心的
fn conventions(platform: &platform::Conventions) -> Conventions {
    let modifier = |key| match key {
        ModifierKey::Shift => Modifiers::SHIFT,
        ModifierKey::Control => Modifiers::CONTROL,
        ModifierKey::Alt => Modifiers::ALT,
        ModifierKey::Command => Modifiers::SUPER,
    };
    // 平台层的每一项都要换过来：它加了一项而这里没写时编译不过
    let platform::Conventions {
        primary_modifier, word_modifier, line_edge, redo, wheel_line_height, wheel_notch, wheel_scrolls_pages, fractional_wheel_is_precise,
        shift_wheel_scrolls_horizontally, control_wheel_zooms, treats_control_click_as_secondary, long_press_duration, double_click_interval,
        double_click_distance, drag_threshold, word_forward_skips_spaces, accepts_insert_for_clipboard, pads_ime_area,
    } = *platform;
    let mut conventions = Conventions::MACOS;
    conventions.primary_modifier = modifier(primary_modifier);
    conventions.word_modifier = modifier(word_modifier);
    conventions.uses_arrows_for_line_edges = line_edge == LineEdgeKeys::PrimaryArrows;
    conventions.accepts_y_for_redo = redo == RedoKeys::YOrShiftZ;
    conventions.wheel_line_height = wheel_line_height;
    conventions.wheel_notch = wheel_notch;
    conventions.wheel_scrolls_pages = wheel_scrolls_pages;
    conventions.fractional_wheel_is_precise = fractional_wheel_is_precise;
    conventions.shift_wheel_scrolls_horizontally = shift_wheel_scrolls_horizontally;
    conventions.control_wheel_zooms = control_wheel_zooms;
    conventions.treats_control_click_as_secondary = treats_control_click_as_secondary;
    conventions.long_press_duration = long_press_duration;
    conventions.double_click_interval = double_click_interval;
    conventions.double_click_distance = double_click_distance;
    conventions.drag_threshold = drag_threshold;
    conventions.word_forward_skips_spaces = word_forward_skips_spaces;
    conventions.accepts_insert_for_clipboard = accepts_insert_for_clipboard;
    conventions.pads_ime_area = pads_ime_area;
    conventions
}

/// 装上平台的实现（整个进程一次）：`App` 创建时、应用第一次直接用系统设置和剪贴板时
pub(crate) fn install() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| aureole_core::host::set_system_backend(PlatformSystem));
}

fn detect() -> Appearance {
    if backend().appearance().is_dark_mode() == Some(true) { Appearance::Dark } else { Appearance::Light }
}

fn detect_accent() -> Option<Color> {
    backend().appearance().accent_color().map(|[r, g, b]| Color::rgb(r, g, b))
}

/// 窗口库报告了外观（启动时、变化时）：以平台读到的系统设置为准。应用固定了深浅时窗口库报的是窗口自己的外观，
/// 不是系统的；平台读不到时（没有桌面门户）才用报告的
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) fn reported_appearance(theme: winit::window::Theme) -> Appearance {
    match backend().appearance().is_dark_mode() {
        Some(true) => Appearance::Dark,
        Some(false) => Appearance::Light,
        None if theme == winit::window::Theme::Dark => Appearance::Dark,
        None => Appearance::Light,
    }
}

/// 重新问系统"减少动态效果"和强调色：窗口获得焦点、外观变化时调用（几次系统调用，没变时什么都不做）
pub(crate) fn refresh_settings() {
    // 应用固定了深浅时窗口库不再报告系统外观的变化：平台读得到就在这里补上
    if let Some(dark) = backend().appearance().is_dark_mode() {
        aureole_core::host::set_system_appearance(if dark { Appearance::Dark } else { Appearance::Light });
    }
    aureole_core::host::set_motion_reduced(backend().appearance().is_motion_reduced());
    aureole_core::host::set_system_accent_color(detect_accent());
}

/// 后台监视到系统设置变了（Windows 的注册表、Linux 的门户）：重新读外观、减少动态效果、强调色
pub(crate) fn settings_changed() {
    aureole_core::host::set_system_appearance(detect());
    refresh_settings();
}

/// 系统外观（深色 / 浅色），响应式：在绑定里读，用户在系统设置里切换时界面跟着变。
/// 全应用一个，不分窗口。测试工具里固定为浅色，用 `Harness::set_system_appearance` 模拟切换。
///
/// macOS、Windows 由窗口报告变化（Windows 另外监视注册表，只有托盘、没有窗口时也收得到）；
/// Linux 读 XDG 门户的 `color-scheme`，后台线程听它的变化（GNOME、KDE 都支持）
pub fn system_appearance() -> Appearance {
    install();
    aureole_core::system_appearance()
}

/// 应用此刻生效的外观，响应式：固定成浅色、深色（[`aureole_core::set_appearance_mode`]）时是它，跟着系统时是 [`system_appearance`]。
/// 框架自带的样子按它画；自己的颜色要跟着深浅变时在绑定里读它，或者读 `aureole::theme::palette()`
pub fn appearance() -> Appearance {
    install();
    aureole_core::appearance()
}

/// 系统打开了"减少动态效果"（辅助功能设置），响应式。应用自己的动画按它决定要不要用移动和缩放；
/// 框架里本来就动的东西（拖动排序的行让位、共享元素的飞行）在它打开时立即到位或只淡入淡出。
///
/// macOS 读 `NSWorkspace` 的辅助功能设置，Windows 读"动画效果"的系统参数，Linux 读 XDG 门户的
/// `reduced-motion`（以及 GNOME 关掉动画、KDE 把动画速度调到 0）。
/// 启动时读一次，之后窗口重新获得焦点、系统外观变化时再读（在系统设置里改了、回到应用就生效；Linux 上改了马上生效）。
/// 测试工具里固定为 `false`，用 `Harness::set_motion_reduced` 模拟
pub fn is_motion_reduced() -> bool {
    install();
    aureole_core::is_motion_reduced()
}

/// 操作系统首选的界面语言。没有设置时返回 `None`，应用可选用自己的默认文案。
pub fn preferred_language() -> Option<String> {
    platform::with_backend(|backend| backend.environment().preferred_language())
}

/// 系统开着低电量模式。Linux 读取桌面门户的节能状态，未提供该接口时为 `false`。非响应式。
/// Windows 11 24H2 起，应用运行中读取系统最近一次的节能通知。还没收到时查询电池状态。
/// macOS 上开着时系统只把窗口画面显示到每秒 60 帧，框架的帧时钟跟着降到 60，不白画另一半；
/// 应用可以照着少做些动画、少轮询。环境变量 `AUREOLE_LOW_POWER=1`（或 `0`）当作开着（关着），排查、测试用
pub fn is_low_power_mode() -> bool {
    static FORCED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let forced = FORCED.get_or_init(|| match std::env::var("AUREOLE_LOW_POWER").as_deref() {
        Ok("1") => Some(true),
        Ok("0") => Some(false),
        _ => None,
    });
    // 开发工具在模拟低电量
    #[cfg(feature = "devtools")]
    if devtools::perf::is_low_power_mode() {
        return true;
    }
    forced.unwrap_or_else(|| platform::with_backend(|backend| backend.environment().is_low_power_mode()))
}

/// 系统的强调色（macOS：系统设置 → 外观；Windows：个性化 → 颜色；Linux：门户的 `accent-color`，GNOME 47+、KDE），
/// 响应式；读不到时是 `None`。和"减少动态效果"一样在启动时、窗口获得焦点时、系统外观变化时重新读。
///
/// 框架自带的样子不用它（有自己固定的强调色）；想跟着系统时在样式对象、绑定里读它：
/// `move || aureole::system_accent_color().unwrap_or(默认色)`。测试工具里固定为 `None`
pub fn system_accent_color() -> Option<Color> {
    install();
    aureole_core::system_accent_color()
}

/// 接着的显示器，主显示器在最前面：名字、位置、大小（逻辑像素）、缩放比例。每次调用时问系统，不是响应式的；
/// 还没有打开过窗口时是空的。窗口在某个显示器上时，它的 [`crate::WindowHandle::position`] 和这个显示器的位置是同一套坐标，
/// 恢复上次的窗口位置前可以先看那个点还在不在某个显示器上（[`DisplayInfo::contains`]）。
/// 测试工具里是一个 1440 × 900 的主显示器（`Harness::set_displays` 换）
pub fn displays() -> Vec<DisplayInfo> {
    install();
    aureole_core::displays()
}

/// 用系统默认的应用打开网址，例如 `https://…`、`mailto:…`。返回是否交给了系统。
/// 测试工具里不真的打开，记下来（`Harness::opened_urls`）
pub fn open_url(url: &str) -> bool {
    install();
    aureole_core::open_url(url)
}

/// 触发一次触感反馈（[`Haptic`]）。
///
/// 在 iOS 上映射到系统的冲击（`Light`/`Medium`/`Heavy`）、选择（`Selection`）与通知（`Success`/`Warning`/`Error`）反馈；
/// 桌面上什么都不做。测试工具里记录调用列表（`Harness::haptics`）
pub fn haptic(kind: Haptic) {
    install();
    aureole_core::haptic(kind);
}

/// 用默认应用打开文件，文件夹在访达（文件管理器）里打开。不存在时返回 `false`。
/// macOS 用 NSWorkspace，Windows 用 ShellExecuteW，Linux 用 `xdg-open`
pub fn open_path(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    platform::with_backend(|backend| backend.shell().open_path(path)).map_err(|error| tracing::warn!(path = %path.display(), "打不开：{error}")).is_ok()
}

/// 在访达（文件管理器）里显示并选中文件。不存在时返回 `false`。
/// Windows 用 SHOpenFolderAndSelectItems；Linux 用 `org.freedesktop.FileManager1`（GNOME、KDE 的文件管理器都支持），
/// 不支持时打开所在的文件夹
pub fn reveal_path(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    platform::with_backend(|backend| backend.shell().reveal_path(path)).map_err(|error| tracing::warn!(path = %path.display(), "没能在文件管理器里显示：{error}")).is_ok()
}

/// 放一下系统的提示音（用户在系统设置里选的那一个），比如按了做不了的键、输入不合法。返回是否放了。
/// macOS 是 `NSBeep`，Windows 是 `MessageBeep`；Linux 的桌面没有统一的提示音，返回 `false`。
/// 测试工具里不出声，记次数（`Harness::beep_count`）
pub fn beep() -> bool {
    platform::with_backend(|backend| backend.notification().beep()).map_err(|error| tracing::debug!("没有提示音：{error}")).is_ok()
}

/// 发系统通知，返回是否交给了系统。系统通知不可用时把不可用的原因和通知的内容记下来（`tracing` 的 info），返回 `false`：
///
/// - macOS：要求应用打包成 .app（有包标识符），第一次发时系统会请求权限；没打包时（比如 `cargo run`）不可用。
/// - Windows：要有应用标识（AppUserModelID）：从带标识的开始菜单快捷方式启动（安装程序建的）、MSIX 包，
///   或者进程自己设过；直接运行可执行文件（比如 `cargo run`）时不可用。
/// - Linux：发给桌面的通知服务（`org.freedesktop.Notifications`），不用打包；没有通知服务时不可用
pub fn notify(title: &str, body: &str) -> bool {
    match platform::with_backend(|backend| backend.notification().notify(title, body)) {
        Ok(()) => true,
        Err(error) => {
            // 原因由平台给：没打包成 .app、没有应用标识、没有会话总线……
            tracing::info!(%title, %body, "系统通知不可用（{}），通知的内容记在这里", error.reason());
            false
        }
    }
}
