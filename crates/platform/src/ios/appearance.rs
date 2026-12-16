//! iOS 系统外观（深浅色、强调色 `tintColor`、减少动态效果）读取与变化通知。
//!
//! UIKit 的 `UIWindow` 和 `traitCollection` 必须在主线程访问：这里用原子变量缓存最新的深浅色与强调色，
//! 宿主视图在初始化、`traitCollectionDidChange:` 和回到前台时调用 [`sync_appearance_from_window`] 刷新缓存，
//! 并在发生变化时经与桌面相同的 [`watch_settings`] 回调通道通知运行时更新核心信号。

use std::ptr::NonNull;
use std::sync::atomic::{AtomicI8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::MainThreadMarker;
use objc2_core_foundation::CGFloat;
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol};
use objc2_ui_kit::{
    UIAccessibilityIsReduceMotionEnabled, UIAccessibilityReduceMotionStatusDidChangeNotification, UIColor, UITraitCollection, UITraitEnvironment,
    UIUserInterfaceStyle, UIWindow,
};

use crate::system::SettingsChanged;

/// -1 表示尚未同步，0 表示浅色，1 表示深色
static CACHED_DARK: AtomicI8 = AtomicI8::new(-1);
/// 0 表示未知，否则高字节为 1、低三字节依次为 R/G/B
static CACHED_ACCENT: AtomicU32 = AtomicU32::new(0);

static SETTINGS_WATCHERS: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(Vec::new());
static SETTINGS_OBSERVER: Mutex<Option<ObserverGuard>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn pack_accent(color: Option<[u8; 3]>) -> u32 {
    match color {
        Some([r, g, b]) => (1u32 << 24) | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b),
        None => 0,
    }
}

fn unpack_accent(raw: u32) -> Option<[u8; 3]> {
    ((raw >> 24) != 0).then_some([((raw >> 16) & 0xff) as u8, ((raw >> 8) & 0xff) as u8, (raw & 0xff) as u8])
}

/// 把 `UIColor` 在给定的 `UITraitCollection` 下解析成 sRGB `[r, g, b]`
fn resolve_rgb(color: &UIColor, traits: &UITraitCollection) -> Option<[u8; 3]> {
    let resolved = color.resolvedColorWithTraitCollection(traits);
    let (mut r, mut g, mut b, mut a): (CGFloat, CGFloat, CGFloat, CGFloat) = (0.0, 0.0, 0.0, 0.0);
    // SAFETY: 四个指针均指向栈上有效局部变量
    let ok = unsafe { resolved.getRed_green_blue_alpha(&mut r, &mut g, &mut b, &mut a) };
    if !ok {
        return None;
    }
    let ch = |v: CGFloat| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some([ch(r), ch(g), ch(b)])
}

/// 在主线程从 `UIWindow` 读取深浅色和强调色
fn read_window(window: &UIWindow) -> (Option<bool>, Option<[u8; 3]>) {
    let traits = window.traitCollection();
    // SAFETY: 仅在主线程读取窗口当前的 `UITraitCollection::userInterfaceStyle`
    let style = unsafe { traits.userInterfaceStyle() };
    let dark = match style {
        UIUserInterfaceStyle::Dark => Some(true),
        UIUserInterfaceStyle::Light => Some(false),
        _ => None,
    };
    let accent = window.tintColor().and_then(|c| resolve_rgb(&c, &traits));
    (dark, accent)
}

/// 通知全部已登记的设置监听者
fn notify_watchers() {
    let watchers = lock(&SETTINGS_WATCHERS).clone();
    for watcher in watchers {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&*watcher)).is_err() {
            tracing::error!("iOS 系统设置变化回调里发生了 panic，已拦截");
        }
    }
}

/// 由 UIKit 宿主在窗口创建、`traitCollectionDidChange:` 或回到前台时调用：
/// 更新缓存的深浅色与强调色，有变化时沿 `watch_settings` 通道通知运行时
pub fn sync_appearance_from_window(dark: Option<bool>, accent: Option<[u8; 3]>) {
    let mut changed = false;
    if let Some(dark) = dark {
        let next = i8::from(dark);
        if CACHED_DARK.swap(next, Ordering::AcqRel) != next {
            changed = true;
        }
    }
    if accent.is_some() {
        let next = pack_accent(accent);
        if CACHED_ACCENT.swap(next, Ordering::AcqRel) != next {
            changed = true;
        }
    }
    if changed {
        notify_watchers();
    }
}

/// 系统当前是不是深色外观（主线程优先实时读活跃窗口，后台线程读缓存）
pub(crate) fn is_dark_mode() -> Option<bool> {
    if let Some(mtm) = MainThreadMarker::new()
        && let Some(window) = super::active_window(mtm)
    {
        let (dark, accent) = read_window(&window);
        if let Some(d) = dark {
            CACHED_DARK.store(i8::from(d), Ordering::Release);
            if accent.is_some() {
                CACHED_ACCENT.store(pack_accent(accent), Ordering::Release);
            }
            return Some(d);
        }
    }
    match CACHED_DARK.load(Ordering::Acquire) {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// 窗口当前的强调色（`tintColor`），sRGB
pub(crate) fn accent_color() -> Option<[u8; 3]> {
    if let Some(mtm) = MainThreadMarker::new()
        && let Some(window) = super::active_window(mtm)
    {
        let (_, accent) = read_window(&window);
        if let Some(rgb) = accent {
            CACHED_ACCENT.store(pack_accent(Some(rgb)), Ordering::Release);
            return Some(rgb);
        }
    }
    unpack_accent(CACHED_ACCENT.load(Ordering::Acquire))
}

/// 辅助功能是否开启了"减少动态效果"
pub(crate) fn is_motion_reduced() -> bool {
    UIAccessibilityIsReduceMotionEnabled()
}

struct ObserverToken(Retained<ProtocolObject<dyn NSObjectProtocol>>);

// SAFETY: 观察者令牌仅交给线程安全的 `NSNotificationCenter::removeObserver`，不跨线程访问内部状态
unsafe impl Send for ObserverToken {}

struct ObserverGuard {
    reduce_motion: ObserverToken,
}

impl Drop for ObserverGuard {
    fn drop(&mut self) {
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: 令牌由 `defaultCenter().addObserverForName_object_queue_usingBlock` 返回
        unsafe { center.removeObserver(self.reduce_motion.0.as_ref()) };
    }
}

/// 订阅减少动态效果通知；深浅色与强调色变化由宿主视图调用 [`sync_appearance_from_window`] 推送到同一组回调
pub(crate) fn watch_settings(on_change: SettingsChanged) {
    lock(&SETTINGS_WATCHERS).push(Arc::from(on_change));
    let mut guard = lock(&SETTINGS_OBSERVER);
    if guard.is_none() {
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            notify_watchers();
        });
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: `UIAccessibilityReduceMotionStatusDidChangeNotification` 是 UIKit 导出的全局常量，进程期内有效
        let token = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(UIAccessibilityReduceMotionStatusDidChangeNotification),
                None,
                None,
                &block,
            )
        };
        *guard = Some(ObserverGuard { reduce_motion: ObserverToken(token) });
    }
}
