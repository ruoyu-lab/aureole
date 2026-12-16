//! macOS 与 iOS 共用的系统通知实现（`UserNotifications` 框架）。
//!
//! 两个平台都要求应用打包成 `.app`（有包标识符），否则调用 `UNUserNotificationCenter` 会抛异常；
//! 没打包时直接返回 [`PlatformError::NotPackaged`]。
//! 通知的自定义数据放在 `userInfo["aureole_data"]`：如果用户点击通知时对应的内存回调已不在
//! （例如应用上次运行发出的通知），且已通过 [`listen_activations`] 登记激活回调，则通过它回到 `App::on_open`。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{AllocAnyThread, define_class, msg_send};
use objc2_foundation::{NSArray, NSBundle, NSDictionary, NSError, NSObject, NSObjectProtocol, NSSet, NSString, ns_string};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification, UNNotificationAction, UNNotificationActionOptions, UNNotificationCategory,
    UNNotificationCategoryOptions, UNNotificationDefaultActionIdentifier, UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
    UNNotificationSound, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};

use super::portable;
use crate::{NotificationActivation, NotificationRequest, NotificationResponse, OnNotificationActivation, OnNotificationResponse, PlatformError};

/// 有包标识符（打包成了 .app）才能发通知
pub(crate) fn notification_available() -> bool {
    NSBundle::mainBundle().bundleIdentifier().is_some()
}

/// 系统没给权限：记下来，带上系统说的原因
fn denied(error: *mut NSError) {
    // SAFETY: 系统传来的要么是空，要么是这次回调期间有效的 NSError
    let reason = unsafe { error.as_ref() }.map(|error| error.localizedDescription().to_string());
    tracing::error!(reason = reason.as_deref().unwrap_or("用户没有允许"), "没有发通知的权限（系统设置 → 通知）");
}

/// 发系统通知（第一次会请求权限）。`UNUserNotificationCenter` 要求应用打包成 .app：
/// 没有包标识符时直接调用会抛异常，所以这时什么都不做，返回"需要打包"
pub(crate) fn notify(title: &str, body: &str) -> Result<(), PlatformError> {
    if !notification_available() {
        return Err(PlatformError::NotPackaged("没有打包成 .app（没有包标识符）".into()));
    }
    install_delegate();
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = format!("aureole-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let (title, body) = (title.to_owned(), body.to_owned());
    // 授权的回调在系统的后台队列里执行，这里只用线程安全的对象
    let handler = RcBlock::new(move |granted: Bool, error: *mut NSError| {
        if !granted.as_bool() {
            denied(error);
            return;
        }
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&title));
        content.setBody(&NSString::from_str(&body));
        content.setSound(Some(&UNNotificationSound::defaultSound()));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(&id), &content, None);
        UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&request, None);
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound, &handler);
    Ok(())
}

/// 等用户点的通知：请求的标识 → 回调。系统不一定告诉我们通知被划掉了，太老的忘掉
static WAITING: Mutex<VecDeque<(String, OnNotificationResponse)>> = Mutex::new(VecDeque::new());
/// 回调最多留多少条
const KEPT: usize = 256;
/// 用过的动作按钮组合：类别要整张表一起交给系统，每种组合一个类别
static CATEGORIES: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());
type SharedActivation = Arc<dyn Fn(NotificationActivation) + Send + Sync>;
/// 历史通知（或无内存回调的通知）被点击时的激活回调
static ACTIVATION: Mutex<Option<SharedActivation>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

define_class!(
    // SAFETY: NSObject 没有子类化要求；这个类没有实例变量，没有实现 Drop
    #[unsafe(super(NSObject))]
    #[thread_kind = AllocAnyThread]
    struct NotificationDelegate;

    // SAFETY: 协议的方法都由父类 NSObject 实现
    unsafe impl NSObjectProtocol for NotificationDelegate {}

    // SAFETY: 这两个方法的参数和返回类型都和协议的声明一致；都调用了系统给的完成回调
    unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
        /// 应用在前面时系统默认不显示通知：照样显示
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            done.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List | UNNotificationPresentationOptions::Sound,));
        }

        /// 用户点了通知或者按钮：系统在它自己的队列上调用，回调自己转回主线程
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(&self, _center: &UNUserNotificationCenter, response: &UNNotificationResponse, done: &DynBlock<dyn Fn()>) {
            let request = response.notification().request();
            let id = request.identifier().to_string();
            let action = response.actionIdentifier();
            // SAFETY: 这个常量是系统导出的不可变字符串，链接后一直有效
            let answer = if action.isEqualToString(unsafe { UNNotificationDefaultActionIdentifier }) {
                Some(NotificationResponse::Click)
            } else {
                portable::notification_response(&action.to_string())
            };
            // 划掉（系统的 dismiss 标识）不算点，留着也没用了：一起忘掉
            let waiting = {
                let mut waiting = lock(&WAITING);
                waiting.iter().position(|(key, _)| *key == id).and_then(|index| waiting.remove(index)).map(|(_, on_response)| on_response)
            };
            if let Some(answer) = answer {
                if let Some(on_response) = waiting {
                    on_response(answer);
                } else if let Some(on_activation) = lock(&ACTIVATION).clone() {
                    let data = extract_user_data(&request.content().userInfo());
                    on_activation(NotificationActivation::new(data, answer));
                }
            }
            done.call(());
        }
    }
);

/// 从 `userInfo` 字典里取出附带的字符串数据
fn extract_user_data(info: &NSDictionary<AnyObject, AnyObject>) -> String {
    let key: &AnyObject = ns_string!("aureole_data").as_ref();
    let Some(value) = info.objectForKey(key) else {
        return String::new();
    };
    value
        .downcast::<NSString>()
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// 装上通知中心的代理（整个进程一次）。中心对代理是弱引用，这个对象留到进程结束
fn install_delegate() {
    if !notification_available() {
        return;
    }
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        // SAFETY: init 是 NSObject 的初始化方法，返回初始化好的同一个对象；这个类没有实例变量要设
        let delegate: Retained<NotificationDelegate> = unsafe { msg_send![NotificationDelegate::alloc(), init] };
        UNUserNotificationCenter::currentNotificationCenter().setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        std::mem::forget(delegate);
    });
}

/// 登记历史通知激活回调并在应用打包后安装通知中心代理
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn listen_activations(on_activation: OnNotificationActivation) {
    *lock(&ACTIVATION) = Some(Arc::from(on_activation));
    install_delegate();
}

/// 这组按钮的类别的标识；用过的组合一起交给系统（`setNotificationCategories` 是整张表替换）
fn category_for(actions: &[String]) -> String {
    let mut categories = lock(&CATEGORIES);
    let index = categories.iter().position(|known| known == actions).unwrap_or_else(|| {
        categories.push(actions.to_vec());
        let all: Vec<Retained<UNNotificationCategory>> = categories
            .iter()
            .enumerate()
            .map(|(index, titles)| {
                let buttons: Vec<Retained<UNNotificationAction>> = titles
                    .iter()
                    .enumerate()
                    .map(|(button, title)| {
                        // 点了按钮把应用带到前面：处理器多半要显示什么
                        UNNotificationAction::actionWithIdentifier_title_options(
                            &NSString::from_str(&portable::notification_action_id(button)),
                            &NSString::from_str(title),
                            UNNotificationActionOptions::Foreground,
                        )
                    })
                    .collect();
                UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
                    &NSString::from_str(&format!("aureole-category-{index}")),
                    &NSArray::from_retained_slice(&buttons),
                    &NSArray::new(),
                    UNNotificationCategoryOptions::empty(),
                )
            })
            .collect();
        UNUserNotificationCenter::currentNotificationCenter().setNotificationCategories(&NSSet::from_retained_slice(&all));
        categories.len() - 1
    });
    format!("aureole-category-{index}")
}

/// 发带按钮的通知。要打包成 .app：没有包标识符时直接调用通知中心会抛异常，所以这时什么都不做，返回"需要打包"
pub(crate) fn show_notification(request: NotificationRequest, on_response: OnNotificationResponse) -> Result<(), PlatformError> {
    if !notification_available() {
        return Err(PlatformError::NotPackaged("没有打包成 .app（没有包标识符）".into()));
    }
    install_delegate();
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = format!("aureole-action-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    {
        let mut waiting = lock(&WAITING);
        if waiting.len() >= KEPT {
            waiting.pop_front();
        }
        waiting.push_back((id.clone(), on_response));
    }
    let category = (!request.actions.is_empty()).then(|| category_for(&request.actions));
    let NotificationRequest { title, body, data, .. } = request;
    // 授权的回调在系统的后台队列里执行，这里只用线程安全的对象
    let handler = RcBlock::new(move |granted: Bool, error: *mut NSError| {
        if !granted.as_bool() {
            denied(error);
            return;
        }
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&title));
        content.setBody(&NSString::from_str(&body));
        content.setSound(Some(&UNNotificationSound::defaultSound()));
        if !data.is_empty() {
            let value = NSString::from_str(&data);
            let keys: [&NSString; 1] = [ns_string!("aureole_data")];
            let values: [&AnyObject; 1] = [value.as_ref()];
            let dict = NSDictionary::from_slices(&keys, &values);
            // SAFETY: `NSDictionary<&NSString, &AnyObject>` 的键和值都是有效的 Objective-C 对象，满足 `setUserInfo:` 对字典的要求
            unsafe {
                let _: () = msg_send![&*content, setUserInfo: &*dict];
            }
        }
        if let Some(category) = &category {
            content.setCategoryIdentifier(&NSString::from_str(category));
        }
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(&id), &content, None);
        UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&request, None);
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound, &handler);
    Ok(())
}
