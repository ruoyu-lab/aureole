//! 页面里的框架：主框架和嵌进来的框架（`<iframe>`）。应用按编号指定在哪个框架里执行脚本、发消息
//! （[`crate::WebController::frames`]、[`crate::WebController::evaluate_in`]、[`crate::Bridge::post_to`]），
//! 页面发来的消息、调用带着它是从哪个框架来的（[`WebFrame`]）。
//!
//! 来源（[`origin_of`]）按地址算：协议、主机、端口（默认端口不写），和页面里的 `location.origin` 一样；
//! `file:`、`data:`、`about:` 这类没有来源的地址是 `null`。

use cef::{CefString, CefStringList, ImplBrowser, ImplFrame};

use crate::state::Shared;

/// 一个框架的编号：内核给的，框架在就不变（框架里换了文档也不变）
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrameId(pub(crate) String);

impl FrameId {
    /// 编号的文字
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 一个框架此刻的样子
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebFrame {
    /// 编号
    pub id: FrameId,
    /// 嵌进来的框架的名字（`<iframe name>`），主框架的一般是空的
    pub name: String,
    /// 现在的地址
    pub url: String,
    /// 来源（[`origin_of`]）
    pub origin: String,
    /// 是主框架
    pub main: bool,
    /// 包着它的框架；主框架是 `None`
    pub parent: Option<FrameId>,
}

impl WebFrame {
    /// 内核的框架现在的样子
    pub(crate) fn of(frame: &cef::Frame) -> Self {
        let url = CefString::from(&frame.url()).to_string();
        Self {
            id: FrameId(CefString::from(&frame.identifier()).to_string()),
            name: CefString::from(&frame.name()).to_string(),
            origin: origin_of(&url),
            url,
            main: frame.is_main() != 0,
            parent: frame.parent().map(|parent| FrameId(CefString::from(&parent.identifier()).to_string())),
        }
    }
}

/// 打开着的网页里现在的所有框架（主框架在最前）；网页没打开时是空的
pub(crate) fn all(shared: &Shared) -> Vec<WebFrame> {
    let Some(browser) = shared.browser.borrow().clone() else { return Vec::new() };
    let mut ids = CefStringList::new();
    browser.frame_identifiers(Some(&mut ids));
    let mut frames: Vec<WebFrame> =
        ids.into_iter().filter_map(|id| browser.frame_by_identifier(Some(&CefString::from(id.as_str())))).map(|frame| WebFrame::of(&frame)).collect();
    frames.sort_by_key(|frame| !frame.main);
    frames
}

/// 编号是 `id` 的框架；`None` 是主框架。网页没打开、没有这个框架时是 `None`
pub(crate) fn find(shared: &Shared, id: Option<&FrameId>) -> Option<cef::Frame> {
    let browser = shared.browser.borrow().clone()?;
    match id {
        None => browser.main_frame(),
        Some(id) => browser.frame_by_identifier(Some(&CefString::from(id.as_str()))),
    }
}

/// 地址的来源：`协议://主机[:端口]`，默认端口（http 的 80、https 的 443）不写；没有主机的地址（`file:`、`data:`、
/// `about:`、`blob:` 以外解析不了的）是 `null`。`blob:` 地址的来源是它包着的那个地址的
pub fn origin_of(url: &str) -> String {
    let url = url.trim();
    let url = url.strip_prefix("blob:").unwrap_or(url);
    let Some((scheme, rest)) = url.split_once("://") else { return "null".into() };
    let scheme = scheme.to_ascii_lowercase();
    if scheme == "file" || scheme.is_empty() || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return "null".into();
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // 去掉用户名、密码
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, host)| host).to_ascii_lowercase();
    if host_port.is_empty() {
        return "null".into();
    }
    let default_port = match scheme.as_str() {
        "http" | "ws" => Some("80"),
        "https" | "wss" => Some("443"),
        _ => None,
    };
    let host_port = match (host_port.rsplit_once(':'), default_port) {
        // `[::1]:80` 这种：冒号在方括号外面才是端口
        (Some((host, port)), Some(default)) if port == default && !host.ends_with(':') && !port.contains(']') => host.to_owned(),
        _ => host_port,
    };
    format!("{scheme}://{host_port}")
}
