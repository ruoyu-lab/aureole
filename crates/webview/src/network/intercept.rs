//! 请求发出去之前、响应回来以后过一遍（按配置：[`crate::WebProfile::set_interceptor`]、
//! [`crate::WebProfile::set_response_hook`]）：
//!
//! - 请求（[`InterceptedRequest`]）：看地址、方法、请求头、内容，拦掉、改地址、改请求头，或者应用直接答复（不发出去）；
//! - 响应（[`InterceptedResponse`]）：看状态码、类型、响应头，要改内容的给一个函数，整个内容收齐以后交给它换掉。
//!
//! 配置改了 User-Agent、语言的，请求头在这里换；加载现成的页面内容（`document`）也在这里接住。
//! 内核在它的网络线程上、每个请求发出之前问一次页面要不要过一遍（`resource_request_handler`），
//! 什么都不用做的时候不过（没有开销）。一个请求一个处理器，请求的几步之间的事记在它里面。

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cef::rc::Rc as _;
use cef::{
    Browser, Callback, CefString, CefStringMultimap, Frame, ImplFrame, ImplRequest, ImplResourceRequestHandler, ImplResponse, ImplResponseFilter, Request,
    ResourceHandler, ResourceRequestHandler, ResourceType, Response, ResponseFilter, ResponseFilterStatus, ReturnValue, WrapResourceRequestHandler,
    WrapResponseFilter, wrap_resource_request_handler, wrap_response_filter,
};

use super::message::{WebResponse, body, headers};
use super::serve::Slot;
use crate::state::Page;

/// 拦截请求的函数（在内核的网络线程上调用）
pub(crate) type Interceptor = dyn Fn(&mut InterceptedRequest) + Send + Sync;
/// 看响应的函数（在内核的网络线程上调用）
pub(crate) type ResponseHook = dyn Fn(&mut InterceptedResponse) + Send + Sync;
/// 换掉响应内容的函数
type Transform = Box<dyn FnOnce(Vec<u8>) -> Vec<u8> + Send>;

/// 请求要的是什么
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResourceKind {
    /// 页面本身
    MainFrame,
    /// 嵌进来的框架
    SubFrame,
    /// 样式表
    Stylesheet,
    /// 脚本
    Script,
    /// 图片
    Image,
    /// 字体
    Font,
    /// 音频、视频
    Media,
    /// 脚本发的请求（`fetch`、`XMLHttpRequest`）
    Fetch,
    /// 别的（预取、`ping`、Service Worker……）
    Other,
}

pub(crate) fn kind(resource: ResourceType) -> ResourceKind {
    match resource {
        ResourceType::MAIN_FRAME => ResourceKind::MainFrame,
        ResourceType::SUB_FRAME => ResourceKind::SubFrame,
        ResourceType::STYLESHEET => ResourceKind::Stylesheet,
        ResourceType::SCRIPT => ResourceKind::Script,
        ResourceType::IMAGE | ResourceType::FAVICON => ResourceKind::Image,
        ResourceType::FONT_RESOURCE => ResourceKind::Font,
        ResourceType::MEDIA => ResourceKind::Media,
        ResourceType::XHR => ResourceKind::Fetch,
        _ => ResourceKind::Other,
    }
}

/// 要发出去的一个请求（[`crate::WebProfile::set_interceptor`]）：读它，拦掉、改地址、改请求头，或者直接答复
pub struct InterceptedRequest<'a> {
    request: &'a Request,
    url: String,
    method: String,
    kind: ResourceKind,
    blocked: bool,
    redirect: Option<String>,
    response: Option<WebResponse>,
}

impl InterceptedRequest<'_> {
    /// 地址
    pub fn url(&self) -> &str {
        &self.url
    }

    /// 方法（`GET`、`POST`……）
    pub fn method(&self) -> &str {
        &self.method
    }

    /// 要的是什么
    pub fn kind(&self) -> ResourceKind {
        self.kind
    }

    /// 请求头 `name` 的值（没有时 `None`）
    pub fn header(&self, name: &str) -> Option<String> {
        let value = CefString::from(&self.request.header_by_name(Some(&CefString::from(name)))).to_string();
        (!value.is_empty()).then_some(value)
    }

    /// 全部请求头
    pub fn headers(&self) -> Vec<(String, String)> {
        headers(self.request)
    }

    /// 设请求头（有同名的换掉）
    pub fn set_header(&mut self, name: &str, value: &str) {
        self.request.set_header_by_name(Some(&CefString::from(name)), Some(&CefString::from(value)), 1);
    }

    /// 去掉请求头 `name`
    pub fn remove_header(&mut self, name: &str) {
        let mut map = CefStringMultimap::new();
        self.request.header_map(Some(&mut map));
        let kept: Vec<(String, Vec<String>)> = map.into_iter().filter(|(key, _)| !key.eq_ignore_ascii_case(name)).collect();
        let mut rebuilt = CefStringMultimap::new();
        for (key, values) in kept {
            for value in values {
                rebuilt.append(&key, &value);
            }
        }
        self.request.set_header_map(Some(&mut rebuilt));
    }

    /// 请求的内容（`POST` 的表单、`fetch` 发的数据）；没有、或者是要上传的文件时是 `None`
    pub fn body(&self) -> Option<Vec<u8>> {
        body(self.request)
    }

    /// 不发了（页面看到的是请求失败）
    pub fn block(&mut self) {
        self.blocked = true;
    }

    /// 改成请求 `url`（页面看到的是重定向）
    pub fn redirect(&mut self, url: &str) {
        self.redirect = Some(url.to_owned());
    }

    /// 不发出去，应用直接答复 `response`（页面看到的就是它，地址不变）
    pub fn respond(&mut self, response: WebResponse) {
        self.response = Some(response);
    }
}

/// 回来的一个响应（[`crate::WebProfile::set_response_hook`]）：看它，要改内容的给 [`InterceptedResponse::transform_body`]
pub struct InterceptedResponse<'a> {
    response: &'a Response,
    url: String,
    kind: ResourceKind,
    transform: Option<Transform>,
}

impl InterceptedResponse<'_> {
    /// 请求的地址
    pub fn url(&self) -> &str {
        &self.url
    }

    /// 请求要的是什么
    pub fn kind(&self) -> ResourceKind {
        self.kind
    }

    /// 状态码
    pub fn status(&self) -> u16 {
        u16::try_from(self.response.status()).unwrap_or_default()
    }

    /// 内容类型（不含字符集）
    pub fn mime_type(&self) -> String {
        CefString::from(&self.response.mime_type()).to_string()
    }

    /// 响应头 `name` 的值（没有时 `None`）
    pub fn header(&self, name: &str) -> Option<String> {
        let value = CefString::from(&self.response.header_by_name(Some(&CefString::from(name)))).to_string();
        (!value.is_empty()).then_some(value)
    }

    /// 全部响应头
    pub fn headers(&self) -> Vec<(String, String)> {
        let mut map = CefStringMultimap::new();
        self.response.header_map(Some(&mut map));
        map.into_iter().flat_map(|(key, values)| values.into_iter().map(move |value| (key.clone(), value))).collect()
    }

    /// 换掉内容：内容收齐以后交给 `transform`（在内核的网络线程上），页面拿到的是它返回的。
    /// 要等整个内容收齐，页面开始显示得晚一点；视频这类很大的、一直在来的不要改
    pub fn transform_body(&mut self, transform: impl FnOnce(Vec<u8>) -> Vec<u8> + Send + 'static) {
        self.transform = Some(Box::new(transform));
    }
}

/// 内核的网络线程上：这个页面的请求要不要过一遍
pub(crate) fn handler(page: &Arc<Page>) -> Option<ResourceRequestHandler> {
    (page.profile().watches_requests() || page.has_document()).then(|| PageResources::new(page.clone(), Default::default()))
}

/// 一个请求的几步之间记着的事
#[derive(Default)]
struct Steps {
    /// 应用直接答复的、加载的现成内容
    response: Option<WebResponse>,
    /// 换掉响应内容的
    transform: Option<Transform>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 应用的函数 panic 了不往内核里抛
fn guarded(what: &str, url: &str, f: impl FnOnce()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
        tracing::error!(%url, "{what}的函数 panic 了，照常进行");
    }
}

wrap_resource_request_handler! {
    struct PageResources {
        page: Arc<Page>,
        steps: Arc<Mutex<Steps>>,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            let Some(request) = request else { return ReturnValue::CONTINUE };
            let url = CefString::from(&request.url()).to_string();
            let kind = kind(request.resource_type());
            // 加载的现成内容：主框架去它的地址时直接给
            if kind == ResourceKind::MainFrame && frame.is_none_or(|frame| frame.is_main() != 0)
                && let Some(html) = self.page.take_document(&url)
            {
                lock(&self.steps).response = Some(WebResponse::new(html, "text/html"));
                return ReturnValue::CONTINUE;
            }
            let profile = self.page.profile();
            if let Some(user_agent) = profile.user_agent() {
                request.set_header_by_name(Some(&CefString::from("User-Agent")), Some(&CefString::from(user_agent.as_str())), 1);
            }
            if let Some(languages) = profile.accept_languages() {
                request.set_header_by_name(Some(&CefString::from("Accept-Language")), Some(&CefString::from(languages.as_str())), 1);
            }
            let Some(intercept) = profile.interceptor() else { return ReturnValue::CONTINUE };
            let request: &Request = request;
            let method = CefString::from(&request.method()).to_string();
            let mut intercepted = InterceptedRequest { request, url, method, kind, blocked: false, redirect: None, response: None };
            let url = intercepted.url.clone();
            guarded("拦截请求", &url, || intercept(&mut intercepted));
            if intercepted.blocked {
                return ReturnValue::CANCEL;
            }
            if let Some(response) = intercepted.response.take() {
                lock(&self.steps).response = Some(response);
            } else if let Some(url) = intercepted.redirect.take() {
                request.set_url(Some(&CefString::from(url.as_str())));
            }
            ReturnValue::CONTINUE
        }

        /// 应用直接答复的、现成的内容：不发出去，由这里给
        fn resource_handler(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _request: Option<&mut Request>) -> Option<ResourceHandler> {
            let response = lock(&self.steps).response.take()?;
            Some(Slot::ready(response).handler())
        }

        fn on_resource_response(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, request: Option<&mut Request>, response: Option<&mut Response>) -> ::std::os::raw::c_int {
            let (Some(request), Some(response)) = (request, response) else { return 0 };
            let Some(hook) = self.page.profile().response_hook() else { return 0 };
            let response: &Response = response;
            let mut intercepted = InterceptedResponse { response, url: CefString::from(&request.url()).to_string(), kind: kind(request.resource_type()), transform: None };
            let url = intercepted.url.clone();
            guarded("看响应", &url, || hook(&mut intercepted));
            if let Some(transform) = intercepted.transform.take() {
                lock(&self.steps).transform = Some(transform);
            }
            0
        }

        fn resource_response_filter(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _request: Option<&mut Request>, _response: Option<&mut Response>) -> Option<ResponseFilter> {
            let transform = lock(&self.steps).transform.take()?;
            Some(BodyFilter::new(Arc::new(Mutex::new(Filtering { input: Vec::new(), output: None, at: 0, transform: Some(transform) }))))
        }
    }
}

/// 换掉内容：先把内容收齐，输入结束时交给应用的函数，再分几次交出去
struct Filtering {
    input: Vec<u8>,
    output: Option<Vec<u8>>,
    at: usize,
    transform: Option<Transform>,
}

impl Filtering {
    /// 一轮：`input` 是新来的（`None` 是没有了），往 `out` 里写。返回读了多少、写了多少、完了没有
    fn step(&mut self, input: Option<&[u8]>, out: &mut [u8]) -> (usize, usize, bool) {
        let read = match input {
            Some(data) => {
                self.input.extend_from_slice(data);
                data.len()
            }
            None => {
                if self.output.is_none() {
                    let input = std::mem::take(&mut self.input);
                    let output = match self.transform.take() {
                        Some(transform) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| transform(input.clone()))).unwrap_or_else(|_| {
                            tracing::error!("换掉响应内容的函数 panic 了，照原样给");
                            input
                        }),
                        None => input,
                    };
                    self.output = Some(output);
                }
                0
            }
        };
        let Some(output) = &self.output else { return (read, 0, false) };
        let count = (output.len() - self.at).min(out.len());
        out[..count].copy_from_slice(&output[self.at..self.at + count]);
        self.at += count;
        (read, count, self.at == output.len())
    }
}

wrap_response_filter! {
    struct BodyFilter {
        state: Arc<Mutex<Filtering>>,
    }

    impl ResponseFilter {
        fn init_filter(&self) -> ::std::os::raw::c_int {
            1
        }

        fn filter(&self, data_in: Option<&mut Vec<u8>>, data_in_read: Option<&mut usize>, data_out: Option<&mut Vec<u8>>, data_out_written: Option<&mut usize>) -> ResponseFilterStatus {
            let mut empty = Vec::new();
            let out = data_out.unwrap_or(&mut empty);
            let (read, written, done) = lock(&self.state).step(data_in.as_deref().map(Vec::as_slice), out);
            if let Some(slot) = data_in_read {
                *slot = read;
            }
            if let Some(slot) = data_out_written {
                *slot = written;
            }
            if done { ResponseFilterStatus::DONE } else { ResponseFilterStatus::NEED_MORE_DATA }
        }
    }
}
