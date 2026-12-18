//! iOS 平台系统集成：
//!
//! - 运行环境：首选语言（`NSLocale`）、应用名（`NSBundle`）、低电量模式（`NSProcessInfo`）；
//! - 剪贴板（[`clipboard`]）：`UIPasteboard.generalPasteboard` 读写纯文字与 PNG 图片；
//! - 外观与辅助功能（[`appearance`]）：窗口的深浅色（`traitCollection.userInterfaceStyle`）、强调色（`tintColor`）、
//!   减少动态效果（`UIAccessibilityIsReduceMotionEnabled`）及变化通知；
//! - 文档选择器（[`document_picker`]）：`UIDocumentPickerViewController` 选文件、选文件夹与导出文件；
//! - 打开网址：`UIApplication.sharedApplication openURL:options:completionHandler:`；
//! - 触感反馈：`UIImpactFeedbackGenerator`、`UISelectionFeedbackGenerator`、`UINotificationFeedbackGenerator`；
//! - 系统通知：与 macOS 共用 [`crate::system::apple_notifications`]（`UNUserNotificationCenter`）。

pub(crate) mod appearance;
pub(crate) mod clipboard;
mod device;
pub(crate) mod overlay;
pub mod shared;
pub(crate) mod document_picker;
pub(crate) mod media;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{MainThreadMarker, MainThreadOnly, Message};
use objc2_foundation::{NSBundle, NSDictionary, NSLocale, NSProcessInfo, NSString, NSURL, ns_string};
use objc2_ui_kit::{
    UIAlertAction, UIAlertActionStyle, UIAlertController, UIAlertControllerStyle, UIApplication, UIImpactFeedbackGenerator, UIImpactFeedbackStyle,
    UINotificationFeedbackGenerator, UINotificationFeedbackType, UISelectionFeedbackGenerator, UIView, UIViewController, UIWindow, UIWindowScene,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::backend::Haptic;

pub use appearance::sync_appearance_from_window;
pub use device::orientation_mask;
pub(crate) use device::{set_badge, set_keep_awake, set_orientation};

/// 用户首选的语言（BCP 47），例如 `"zh-Hans-CN"`、`"en-US"`
pub(crate) fn preferred_language() -> Option<String> {
    NSLocale::preferredLanguages().firstObject().map(|language| language.to_string())
}

/// 打包后的应用名（优先 `CFBundleDisplayName`，其次 `CFBundleName`）
pub(crate) fn bundle_name() -> Option<String> {
    let bundle = NSBundle::mainBundle();
    let lookup = |key: &NSString| {
        bundle
            .objectForInfoDictionaryKey(key)
            .and_then(|value| value.downcast::<NSString>().ok())
            .map(|text| text.to_string())
            .filter(|text| !text.is_empty())
    };
    lookup(ns_string!("CFBundleDisplayName")).or_else(|| lookup(ns_string!("CFBundleName")))
}

/// 系统是否开启低电量模式
pub(crate) fn is_low_power_mode() -> bool {
    NSProcessInfo::processInfo().isLowPowerModeEnabled()
}

/// 安全取出 `UIApplication.sharedApplication`；在 `UIApplicationMain` 启动前返回 `None` 而不是 panic
pub(crate) fn shared_application(_mtm: MainThreadMarker) -> Option<Retained<UIApplication>> {
    // SAFETY: 主线程调用 `+[UIApplication sharedApplication]`，在 `UIApplicationMain` 进入之前可能返回 `nil`
    unsafe { objc2::msg_send![objc2::class!(UIApplication), sharedApplication] }
}

/// 取出当前活跃场景里的主 `UIWindow`（仅主线程调用）
pub(crate) fn active_window(mtm: MainThreadMarker) -> Option<Retained<UIWindow>> {
    let app = shared_application(mtm)?;
    let mut fallback: Option<Retained<UIWindow>> = None;
    for scene in app.connectedScenes().allObjects() {
        let Ok(window_scene) = scene.downcast::<UIWindowScene>() else { continue };
        if let Some(key) = window_scene.keyWindow() {
            return Some(key);
        }
        for window in window_scene.windows() {
            if window.isKeyWindow() {
                return Some(window);
            }
            if fallback.is_none() {
                fallback = Some(window);
            }
        }
    }
    fallback
}

/// 取出可用于弹出原生界面（文档选择器、警告框）的最顶层 `UIViewController`
pub(crate) fn top_view_controller(mtm: MainThreadMarker, parent: Option<&dyn HasWindowHandle>) -> Option<Retained<UIViewController>> {
    let from_parent = parent.and_then(|window| {
        let RawWindowHandle::UiKit(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        if let Some(vc_ptr) = handle.ui_view_controller {
            // SAFETY: raw-window-handle 保证窗口存活期间 `ui_view_controller` 指向主线程上有效的 `UIViewController`
            let vc: &UIViewController = unsafe { vc_ptr.cast().as_ref() };
            return Some(vc.retain());
        }
        // SAFETY: raw-window-handle 保证窗口存活期间 `ui_view` 指向主线程上有效的 `UIView`
        let view: &UIView = unsafe { handle.ui_view.cast().as_ref() };
        view.window().and_then(|w| w.rootViewController())
    });
    let mut top = from_parent.or_else(|| active_window(mtm).and_then(|w| w.rootViewController()))?;
    while let Some(presented) = top.presentedViewController() {
        top = presented;
    }
    Some(top)
}

/// 用系统默认应用打开网址（需在主线程调用）
pub(crate) fn open_url(url: &str) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!(%url, "iOS 上打开网址必须在主线程调用");
        return false;
    };
    let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(url)) else {
        return false;
    };
    let Some(app) = shared_application(mtm) else {
        tracing::debug!(%url, "UIApplication 尚未就绪，无法打开网址");
        return false;
    };
    let url_owned = url.to_owned();
    let options: Retained<NSDictionary<objc2_ui_kit::UIApplicationOpenExternalURLOptionsKey, AnyObject>> = NSDictionary::new();
    let handler = RcBlock::new(move |opened: Bool| {
        if !opened.as_bool() {
            tracing::warn!(url = %url_owned, "iOS 系统没能打开网址");
        }
    });
    // SAFETY: 在主线程调用 `UIApplication::openURL:options:completionHandler:`，空字典与完成回调均符合 UIKit 约定
    unsafe {
        app.openURL_options_completionHandler(&ns_url, &options, Some(&handler));
    }
    true
}

/// 触发系统触感反馈（仅在主线程生效；非主线程记调试日志并忽略）
pub(crate) fn haptic(kind: Haptic) {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::debug!(?kind, "触感反馈需在主线程触发，已忽略");
        return;
    };
    match kind {
        Haptic::Light => impact(mtm, UIImpactFeedbackStyle::Light),
        Haptic::Medium => impact(mtm, UIImpactFeedbackStyle::Medium),
        Haptic::Heavy => impact(mtm, UIImpactFeedbackStyle::Heavy),
        Haptic::Selection => {
            let generator = UISelectionFeedbackGenerator::new(mtm);
            generator.prepare();
            generator.selectionChanged();
        }
        Haptic::Success => notification_haptic(mtm, UINotificationFeedbackType::Success),
        Haptic::Warning => notification_haptic(mtm, UINotificationFeedbackType::Warning),
        Haptic::Error => notification_haptic(mtm, UINotificationFeedbackType::Error),
    }
}

fn impact(mtm: MainThreadMarker, style: UIImpactFeedbackStyle) {
    #[allow(deprecated)]
    let generator = UIImpactFeedbackGenerator::initWithStyle(UIImpactFeedbackGenerator::alloc(mtm), style);
    generator.prepare();
    generator.impactOccurred();
}

fn notification_haptic(mtm: MainThreadMarker, kind: UINotificationFeedbackType) {
    let generator = UINotificationFeedbackGenerator::new(mtm);
    generator.prepare();
    generator.notificationOccurred(kind);
}

/// 弹出原生错误提示框；没有可用视图控制器时记错误日志
pub(crate) fn alert(title: &str, message: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::error!(%title, %message, "错误提示框未在主线程调用，已记录到日志");
        return;
    };
    let Some(presenter) = top_view_controller(mtm, None) else {
        tracing::error!(%title, %message, "没有可用于展示提示框的视图控制器");
        return;
    };
    let alert = UIAlertController::alertControllerWithTitle_message_preferredStyle(
        Some(&NSString::from_str(title)),
        Some(&NSString::from_str(message)),
        UIAlertControllerStyle::Alert,
        mtm,
    );
    let ok = UIAlertAction::actionWithTitle_style_handler(Some(ns_string!("好")), UIAlertActionStyle::Default, None, mtm);
    alert.addAction(&ok);
    presenter.presentViewController_animated_completion(&alert, true, None);
}

/// 供 `crate::system::imp` 使用的 iOS 系统服务入口
pub(crate) mod system_imp {
    use raw_window_handle::HasWindowHandle;

    use crate::system::{DialogDone, DialogOptions, SettingsChanged, apple_notifications};
    use crate::{NotificationRequest, OnNotificationActivation, OnNotificationResponse, PlatformError};

    pub fn file_dialog(options: DialogOptions, parent: Option<&dyn HasWindowHandle>, done: DialogDone) {
        super::document_picker::file_dialog(options, parent, done);
    }

    pub fn cancel_file_dialogs() -> usize {
        super::document_picker::cancel_file_dialogs()
    }

    pub fn open_url(url: &str) -> bool {
        super::open_url(url)
    }

    pub fn is_dark_mode() -> Option<bool> {
        super::appearance::is_dark_mode()
    }

    pub fn is_panel_dark() -> Option<bool> {
        None
    }

    pub fn accent_color() -> Option<[u8; 3]> {
        super::appearance::accent_color()
    }

    pub fn is_motion_reduced() -> bool {
        super::appearance::is_motion_reduced()
    }

    pub fn watch_settings(on_change: SettingsChanged) {
        super::appearance::watch_settings(on_change);
    }

    pub fn notification_available() -> bool {
        apple_notifications::notification_available()
    }

    pub fn notify(title: &str, body: &str) -> Result<(), PlatformError> {
        apple_notifications::notify(title, body)
    }

    pub fn show_notification(request: NotificationRequest, on_response: OnNotificationResponse) -> Result<(), PlatformError> {
        apple_notifications::show_notification(request, on_response)
    }

    pub fn listen_notification_activations(on_activation: OnNotificationActivation) {
        apple_notifications::listen_activations(on_activation);
    }

    pub fn set_app_name(_name: &str) {}

    pub fn beep() -> Result<(), PlatformError> {
        tracing::debug!("iOS 没有系统提示音接口，请使用触感反馈");
        Err(PlatformError::Unsupported("iOS 没有系统提示音".into()))
    }
}
