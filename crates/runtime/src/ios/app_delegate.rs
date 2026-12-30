//! iOS 应用代理（`AureoleAppDelegate`）与场景代理（`AureoleSceneDelegate`）。
//!
//! 场景代理的类名固定为 `AureoleSceneDelegate`，与 `Info.plist` 中 `UISceneDelegateClassName` 保持一致。

use std::panic::AssertUnwindSafe;

use objc2::rc::Retained;
use objc2::{ClassType, MainThreadOnly, define_class, msg_send};
use objc2_foundation::{NSObjectProtocol, NSSet};
use objc2_ui_kit::{
    UIApplication, UIApplicationDelegate, UIOpenURLContext, UIResponder, UIScene, UISceneConnectionOptions, UISceneDelegate, UISceneSession,
    UIWindowSceneDelegate,
};

use super::view::{AureoleView, AureoleViewController};

/// 应用代理在 Objective-C 运行时里的类名
pub(super) const APP_DELEGATE_CLASS: &str = "AureoleAppDelegate";

define_class!(
    // SAFETY: `UIResponder` 允许子类化，应用代理仅在主线程由 UIKit 驱动
    #[unsafe(super(UIResponder))]
    #[thread_kind = MainThreadOnly]
    #[name = "AureoleAppDelegate"]
    pub(super) struct AureoleAppDelegate;

    unsafe impl NSObjectProtocol for AureoleAppDelegate {}

    unsafe impl UIApplicationDelegate for AureoleAppDelegate {
        #[unsafe(method(applicationDidReceiveMemoryWarning:))]
        fn did_receive_memory_warning(&self, _application: &UIApplication) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(super::on_memory_warning));
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _application: &UIApplication) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(super::on_terminate));
        }
    }
);

define_class!(
    // SAFETY: `UIResponder` 允许子类化，场景代理仅在主线程由 UIKit 驱动；类名固定为 `AureoleSceneDelegate`
    #[unsafe(super(UIResponder))]
    #[thread_kind = MainThreadOnly]
    #[name = "AureoleSceneDelegate"]
    pub(super) struct AureoleSceneDelegate;

    unsafe impl NSObjectProtocol for AureoleSceneDelegate {}

    unsafe impl UISceneDelegate for AureoleSceneDelegate {
        #[unsafe(method(scene:willConnectToSession:options:))]
        fn will_connect(&self, scene: &UIScene, _session: &UISceneSession, options: &UISceneConnectionOptions) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: `-[UISceneConnectionOptions URLContexts]` 在普通启动时可能返回 `nil`，
                // `objc2-ui-kit` 生成的签名标了 non-null 会直接 panic，这里按可空读取
                let contexts: Option<Retained<NSSet<UIOpenURLContext>>> = unsafe { msg_send![options, URLContexts] };
                if let Some(contexts) = contexts {
                    let urls = extract_urls(&contexts);
                    if !urls.is_empty() {
                        super::on_open_urls(urls, true);
                    }
                }
                super::on_scene_connect(scene);
            }));
        }

        #[unsafe(method(scene:openURLContexts:))]
        fn open_url_contexts(&self, scene: &UIScene, contexts: &NSSet<UIOpenURLContext>) {
            if !super::owns_scene(scene) { return; }
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let urls = extract_urls(contexts);
                if !urls.is_empty() {
                    super::on_open_urls(urls, false);
                }
            }));
        }

        #[unsafe(method(sceneDidDisconnect:))]
        fn did_disconnect(&self, scene: &UIScene) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| super::on_scene_disconnect(scene)));
        }

        #[unsafe(method(sceneDidBecomeActive:))]
        fn did_become_active(&self, scene: &UIScene) {
            if !super::owns_scene(scene) { return; }
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                super::on_become_active(scene);
            }));
        }

        #[unsafe(method(sceneWillResignActive:))]
        fn will_resign_active(&self, scene: &UIScene) {
            if !super::owns_scene(scene) { return; }
            let _ = std::panic::catch_unwind(AssertUnwindSafe(super::on_resign_active));
        }

        #[unsafe(method(sceneWillEnterForeground:))]
        fn will_enter_foreground(&self, scene: &UIScene) {
            if !super::owns_scene(scene) { return; }
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                super::on_enter_foreground(scene);
            }));
        }

        #[unsafe(method(sceneDidEnterBackground:))]
        fn did_enter_background(&self, scene: &UIScene) {
            if !super::owns_scene(scene) { return; }
            let _ = std::panic::catch_unwind(AssertUnwindSafe(super::on_enter_background));
        }
    }

    unsafe impl UIWindowSceneDelegate for AureoleSceneDelegate {}
);

/// 从 `UIOpenURLContext` 集合中提取要打开的网址字符串
fn extract_urls(contexts: &NSSet<UIOpenURLContext>) -> Vec<String> {
    contexts
        .allObjects()
        .to_vec()
        .into_iter()
        .filter_map(|ctx| ctx.URL().absoluteString().map(|s| s.to_string()))
        .filter(|u| !u.is_empty())
        .collect()
}

/// 在调用 `UIApplicationMain` 之前把全部自定义 Objective-C 类登记进运行时，
/// 确保系统按 `Info.plist` 里的类名找得到 `AureoleSceneDelegate` 和 `AureoleAppDelegate`
pub(super) fn register_classes() {
    let _ = AureoleAppDelegate::class();
    let _ = AureoleSceneDelegate::class();
    let _ = AureoleViewController::class();
    let _ = AureoleView::class();
}
