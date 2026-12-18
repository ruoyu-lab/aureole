//! iOS：WebKit 的网页组件（`WKWebView`），放在一个裁剪的容器视图里，盖在框架画面的视图上面。
//! 绑定库的 WebKit 只有 macOS 的，这里直接发消息、链接 WebKit；代理类用 `define_class!` 定义。都在主线程上。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSData, NSDictionary, NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_ui_kit::{UIColor, UIView};

use aureole_core::Rect;
use aureole_platform::overlay::Overlay;

use super::{Event, WebRequest, WebResponse, event, serve};

#[link(name = "WebKit", kind = "framework")]
unsafe extern "C" {}

/// 怎么走（[`navigate`]）
pub(crate) enum Navigate {
    Reload,
    Stop,
    Back,
    Forward,
}

struct Entry {
    /// 盖在框架画面上面的覆盖层（裁剪容器加网页组件）
    overlay: Overlay,
    /// 网页组件
    web: Retained<AnyObject>,
    _handler: Retained<MessageHandler>,
    _navigation: Retained<NavigationDelegate>,
    _schemes: Retained<SchemeHandler>,
}

thread_local! {
    static VIEWS: RefCell<HashMap<u64, Entry>> = RefCell::new(HashMap::new());
    /// 进行中的自定义协议的请求（系统停掉的不能再答复）
    static TASKS: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
}

struct Ivars {
    id: u64,
}

define_class!(
    // SAFETY: `NSObject` 可以子类化；只在主线程上由 WebKit 回调，没有自定义的 Drop
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "AureoleWebMessageHandler"]
    struct MessageHandler;

    unsafe impl NSObjectProtocol for MessageHandler {}

    impl MessageHandler {
        /// `WKScriptMessageHandler`：页面里 `webkit.messageHandlers.aureole.postMessage(文字)`
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn received(&self, _controller: &AnyObject, message: &AnyObject) {
            // SAFETY: `body` 是页面发来的值；`window.aureole` 发的都是字符串
            let body: Option<Retained<AnyObject>> = unsafe { msg_send![message, body] };
            if let Some(text) = body.and_then(|b| b.downcast::<NSString>().ok()) {
                event(self.ivars().id, Event::Script(text.to_string()));
            }
        }
    }
);

define_class!(
    // SAFETY: 同上
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "AureoleWebNavigationDelegate"]
    struct NavigationDelegate;

    unsafe impl NSObjectProtocol for NavigationDelegate {}

    impl NavigationDelegate {
        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn started(&self, _web: &AnyObject, _navigation: Option<&AnyObject>) {
            event(self.ivars().id, Event::Loading(true));
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn committed(&self, web: &AnyObject, _navigation: Option<&AnyObject>) {
            navigated(self.ivars().id, web);
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, web: &AnyObject, _navigation: Option<&AnyObject>) {
            event(self.ivars().id, Event::Loading(false));
            navigated(self.ivars().id, web);
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn failed(&self, _web: &AnyObject, _navigation: Option<&AnyObject>, _error: &AnyObject) {
            event(self.ivars().id, Event::Loading(false));
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn failed_early(&self, _web: &AnyObject, _navigation: Option<&AnyObject>, _error: &AnyObject) {
            event(self.ivars().id, Event::Loading(false));
        }
    }
);

/// 地址、能不能后退前进
fn navigated(id: u64, web: &AnyObject) {
    // SAFETY: 都是 `WKWebView` 的只读属性
    let (url, back, forward) = unsafe {
        let url: Option<Retained<NSURL>> = msg_send![web, URL];
        let back: bool = msg_send![web, canGoBack];
        let forward: bool = msg_send![web, canGoForward];
        (url.and_then(|u| u.absoluteString()).map(|s| s.to_string()).unwrap_or_default(), back, forward)
    };
    event(id, Event::Navigated { url, back, forward });
}

/// 跨线程带着系统的对象（只在主线程上碰它）
struct MainOnly(Retained<AnyObject>);
// SAFETY: 只在主线程上的闭包里用（经主线程的发送器）
unsafe impl Send for MainOnly {}

define_class!(
    // SAFETY: 同上
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "AureoleWebSchemeHandler"]
    struct SchemeHandler;

    unsafe impl NSObjectProtocol for SchemeHandler {}

    impl SchemeHandler {
        /// `WKURLSchemeHandler`：页面请求登记了的协议的地址，交给应用；答复回到主线程上交给系统
        #[unsafe(method(webView:startURLSchemeTask:))]
        fn start(&self, _web: &AnyObject, task: &AnyObject) {
            let key = task as *const AnyObject as usize;
            TASKS.with(|t| t.borrow_mut().insert(key));
            // SAFETY: 读请求的只读属性
            let request = unsafe {
                let request: Retained<AnyObject> = msg_send![task, request];
                let url: Option<Retained<NSURL>> = msg_send![&*request, URL];
                let method: Option<Retained<NSString>> = msg_send![&*request, HTTPMethod];
                let body: Option<Retained<NSData>> = msg_send![&*request, HTTPBody];
                WebRequest {
                    url: url.and_then(|u| u.absoluteString()).map(|s| s.to_string()).unwrap_or_default(),
                    method: method.map(|m| m.to_string()).unwrap_or_else(|| "GET".into()),
                    headers: Vec::new(),
                    body: body.map(|b| b.to_vec()),
                }
            };
            let url = request.url.clone();
            let task = MainOnly(task.retain());
            let answered = serve(request, move |response| {
                super::on_main(move || finish(task, &url, response));
            });
            if !answered {
                TASKS.with(|t| t.borrow_mut().remove(&key));
            }
        }

        #[unsafe(method(webView:stopURLSchemeTask:))]
        fn stop(&self, _web: &AnyObject, task: &AnyObject) {
            let key = task as *const AnyObject as usize;
            TASKS.with(|t| t.borrow_mut().remove(&key));
        }
    }
);

/// 把应用的答复交给系统（系统已经停掉这个请求时不交）
fn finish(task: MainOnly, url: &str, response: WebResponse) {
    let key = &*task.0 as *const AnyObject as usize;
    if !TASKS.with(|t| t.borrow_mut().remove(&key)) {
        return;
    }
    let Some(class) = AnyClass::get(c"NSHTTPURLResponse") else { return };
    let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(url)) else { return };
    let mut keys = vec![NSString::from_str("Content-Type")];
    let mut values = vec![NSString::from_str(&response.mime_type)];
    for (name, value) in &response.headers {
        keys.push(NSString::from_str(name));
        values.push(NSString::from_str(value));
    }
    let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let headers = NSDictionary::from_retained_objects(&key_refs, &values);
    let data = NSData::with_bytes(&response.body);
    // SAFETY: 按文档的类型传参；任务还在进行（上面查过）
    unsafe {
        let http: Retained<AnyObject> = msg_send![msg_send![class, alloc], initWithURL: &*ns_url, statusCode: response.status as isize, HTTPVersion: &*NSString::from_str("HTTP/1.1"), headerFields: &*headers];
        let _: () = msg_send![&*task.0, didReceiveResponse: &*http];
        let _: () = msg_send![&*task.0, didReceiveData: &*data];
        let _: () = msg_send![&*task.0, didFinish];
    }
}

/// 建网页组件、装好消息通道、注入脚本、自定义协议，放进框架的视图里，打开 `url`
pub(crate) fn create(id: u64, background: u32, url: &str, script: &str, schemes: &[String]) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let (Some(config_class), Some(script_class), Some(web_class)) = (AnyClass::get(c"WKWebViewConfiguration"), AnyClass::get(c"WKUserScript"), AnyClass::get(c"WKWebView"))
    else {
        tracing::warn!("建不了网页组件（没有 WebKit 或者找不到窗口）");
        return;
    };
    let ivars = || Ivars { id };
    // SAFETY: `NSObject::init` 没有参数，实例变量已写入
    let handler: Retained<MessageHandler> = unsafe { msg_send![super(MessageHandler::alloc(mtm).set_ivars(ivars())), init] };
    // SAFETY: 同上
    let navigation: Retained<NavigationDelegate> = unsafe { msg_send![super(NavigationDelegate::alloc(mtm).set_ivars(ivars())), init] };
    // SAFETY: 同上
    let scheme_handler: Retained<SchemeHandler> = unsafe { msg_send![super(SchemeHandler::alloc(mtm).set_ivars(ivars())), init] };
    let [a, r, g, b] = background.to_be_bytes();
    // SAFETY: 下面都是 WebKit、UIKit 的公开接口，按文档的类型传参，在主线程上
    let web = unsafe {
        let config: Retained<AnyObject> = msg_send![config_class, new];
        let content: Retained<AnyObject> = msg_send![&*config, userContentController];
        // 文档建好之前、每个框架都注入
        let user_script: Retained<AnyObject> = msg_send![msg_send![script_class, alloc], initWithSource: &*NSString::from_str(script), injectionTime: 0isize, forMainFrameOnly: false];
        let _: () = msg_send![&*content, addUserScript: &*user_script];
        let _: () = msg_send![&*content, addScriptMessageHandler: &*handler, name: &*NSString::from_str("aureole")];
        for scheme in schemes {
            let _: () = msg_send![&*config, setURLSchemeHandler: &*scheme_handler, forURLScheme: &*NSString::from_str(scheme)];
        }
        let web: Retained<AnyObject> = msg_send![msg_send![web_class, alloc], initWithFrame: CGRect::default(), configuration: &*config];
        let _: () = msg_send![&*web, setNavigationDelegate: &*navigation];
        let color = UIColor::colorWithRed_green_blue_alpha(f64::from(r) / 255.0, f64::from(g) / 255.0, f64::from(b) / 255.0, f64::from(a) / 255.0);
        if a < 255 {
            let _: () = msg_send![&*web, setOpaque: false];
        }
        let _: () = msg_send![&*web, setBackgroundColor: &*color];
        let scroll: Retained<AnyObject> = msg_send![&*web, scrollView];
        let _: () = msg_send![&*scroll, setBackgroundColor: &*color];
        web
    };
    // SAFETY: `WKWebView` 是 `UIView` 的子类
    let web_view: &UIView = unsafe { &*(Retained::as_ptr(&web) as *const UIView) };
    let Some(overlay) = Overlay::new(mtm, web_view) else {
        tracing::warn!("建不了网页组件（找不到框架的窗口）");
        return;
    };
    VIEWS.with(|views| views.borrow_mut().insert(id, Entry { overlay, web, _handler: handler, _navigation: navigation, _schemes: scheme_handler }));
    load(id, url);
}

fn with_web(id: u64, f: impl FnOnce(&Entry)) {
    VIEWS.with(|views| {
        if let Some(entry) = views.borrow().get(&id) {
            f(entry);
        }
    });
}

pub(crate) fn load(id: u64, url: &str) {
    with_web(id, |entry| {
        let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) else {
            tracing::warn!(url, "地址不对，打不开");
            return;
        };
        // SAFETY: 按文档的类型传参
        unsafe {
            let request: Retained<AnyObject> = msg_send![AnyClass::get(c"NSURLRequest").expect("Foundation 有它"), requestWithURL: &*url];
            let _: Option<Retained<AnyObject>> = msg_send![&*entry.web, loadRequest: &*request];
        }
    });
}

pub(crate) fn navigate(id: u64, how: Navigate) {
    with_web(id, |entry| {
        // SAFETY: `WKWebView` 的这几个方法没有参数
        unsafe {
            match how {
                Navigate::Reload => {
                    let _: Option<Retained<AnyObject>> = msg_send![&*entry.web, reload];
                }
                Navigate::Stop => {
                    let _: () = msg_send![&*entry.web, stopLoading];
                }
                Navigate::Back => {
                    let _: Option<Retained<AnyObject>> = msg_send![&*entry.web, goBack];
                }
                Navigate::Forward => {
                    let _: Option<Retained<AnyObject>> = msg_send![&*entry.web, goForward];
                }
            }
        }
    });
}

/// 执行脚本，不要系统给的结果（结果经 `window.aureole` 的消息回来）
pub(crate) fn evaluate(id: u64, script: &str) {
    with_web(id, |entry| {
        // SAFETY: 完成的回调可以是空的
        unsafe {
            let _: () = msg_send![&*entry.web, evaluateJavaScript: &*NSString::from_str(script), completionHandler: std::ptr::null::<AnyObject>()];
        }
    });
}

/// 放到元素的位置上：容器在看得见的部分，网页组件按整个元素的位置放在容器里（切掉看不见的部分）
pub(crate) fn place(id: u64, frame: Rect, visible: Option<Rect>) {
    let rect = |r: Rect| [r.x, r.y, r.width, r.height];
    with_web(id, |entry| entry.overlay.place(rect(frame), visible.map(rect)));
}

pub(crate) fn destroy(id: u64) {
    if let Some(entry) = VIEWS.with(|views| views.borrow_mut().remove(&id)) {
        // SAFETY: 去掉消息通道（它强引用着代理），拿下视图
        unsafe {
            let config: Retained<AnyObject> = msg_send![&*entry.web, configuration];
            let content: Retained<AnyObject> = msg_send![&*config, userContentController];
            let _: () = msg_send![&*content, removeScriptMessageHandlerForName: &*NSString::from_str("aureole")];
        }
        entry.overlay.remove();
    }
}
