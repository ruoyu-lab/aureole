//! iOS：屏幕常亮（关掉应用的空闲计时器）、屏幕方向（根视图控制器支持的方向，场景按它转过去）、
//! 应用图标上的数字（通知中心的角标，要通知的权限）。都在主线程上。

use std::sync::atomic::{AtomicUsize, Ordering};

use block2::RcBlock;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool};
use objc2::{MainThreadMarker, class, msg_send};

use crate::Orientation;

/// 竖着（正、倒：`UIInterfaceOrientationMaskPortrait | PortraitUpsideDown`，和应用声明的方向取交集）
const PORTRAIT: usize = (1 << 1) | (1 << 2);
/// 横着（左、右）
const LANDSCAPE: usize = (1 << 3) | (1 << 4);
/// 都行
const ALL: usize = PORTRAIT | LANDSCAPE;

/// 根视图控制器支持的方向（`UIInterfaceOrientationMask` 的值）
static MASK: AtomicUsize = AtomicUsize::new(ALL);

/// 应用锁定的方向，框架的根视图控制器的 `supportedInterfaceOrientations` 返回它
pub fn orientation_mask() -> usize {
    MASK.load(Ordering::Relaxed)
}

pub(crate) fn set_keep_awake(on: bool) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let Some(app) = super::shared_application(mtm) else { return false };
    // SAFETY: 主线程上设应用的属性
    let _: () = unsafe { msg_send![&*app, setIdleTimerDisabled: on] };
    true
}

pub(crate) fn set_orientation(orientation: Orientation) -> bool {
    let mask = match orientation {
        Orientation::Portrait => PORTRAIT,
        Orientation::Landscape => LANDSCAPE,
        _ => ALL,
    };
    MASK.store(mask, Ordering::Relaxed);
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let Some(window) = super::active_window(mtm) else { return true };
    // SAFETY: 主线程上：让根视图控制器重新问支持的方向，再请场景转到其中一个
    unsafe {
        if let Some(root) = window.rootViewController() {
            let _: () = msg_send![&*root, setNeedsUpdateOfSupportedInterfaceOrientations];
        }
        let Some(scene) = window.windowScene() else { return true };
        let preferences: Allocated<AnyObject> = msg_send![class!(UIWindowSceneGeometryPreferencesIOS), alloc];
        let preferences: Retained<AnyObject> = msg_send![preferences, initWithInterfaceOrientations: mask];
        let failed = RcBlock::new(|error: *mut AnyObject| {
            if !error.is_null() {
                tracing::warn!("屏幕方向：系统没有转过去（应用声明的方向里可能没有这一种）");
            }
        });
        let _: () = msg_send![&*scene, requestGeometryUpdateWithPreferences: &*preferences, errorHandler: &*failed];
    }
    true
}

pub(crate) fn set_badge(count: u32) -> bool {
    // SAFETY: 通知中心可以在任何线程上用；先要角标的权限（已经有了不再问），拿到以后设数字
    unsafe {
        let center: Retained<AnyObject> = msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
        let target = center.clone();
        let granted = RcBlock::new(move |granted: Bool, _error: *mut AnyObject| {
            if !granted.as_bool() {
                tracing::warn!("应用图标上的数字：用户没有允许通知的角标");
                return;
            }
            let done: Option<&block2::Block<dyn Fn(*mut AnyObject)>> = None;
            let _: () = msg_send![&*target, setBadgeCount: count as isize, withCompletionHandler: done];
        });
        // `UNAuthorizationOptionBadge`
        let _: () = msg_send![&*center, requestAuthorizationWithOptions: 1usize, completionHandler: &*granted];
    }
    true
}
