//! 请求（[`WebRequest`]）和响应（[`WebResponse`]）：自定义协议的请求交给应用时、应用直接答复请求时用。

use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};

use cef::{CefString, CefStringMultimap, ImplPostData, ImplPostDataElement, ImplRequest};

use super::intercept::{ResourceKind, kind};

/// 一个请求（自定义协议的请求，[`crate::register_scheme`]）
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebRequest {
    /// 整个地址
    pub url: String,
    /// 方法（`GET`、`POST`……）
    pub method: String,
    /// 请求头
    pub headers: Vec<(String, String)>,
    /// 请求的内容（`POST` 的表单、`fetch` 发的数据）；没有、或者是要上传的文件时是 `None`
    pub body: Option<Vec<u8>>,
    /// 要的是什么
    pub kind: Option<ResourceKind>,
}

impl WebRequest {
    /// 内核的请求读出来
    pub(crate) fn of(request: &cef::Request) -> Self {
        Self {
            url: CefString::from(&request.url()).to_string(),
            method: CefString::from(&request.method()).to_string(),
            headers: headers(request),
            body: body(request),
            kind: Some(kind(request.resource_type())),
        }
    }

    /// 请求头 `name` 的值（不分大小写；没有时 `None`）
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    /// 地址里的主机名（`app://local/a.html` 里的 `local`），小写
    pub fn host(&self) -> String {
        split(&self.url).0.to_ascii_lowercase()
    }

    /// 地址里的路径，解开了百分号编码，以 `/` 开头（不含查询和片段）
    pub fn path(&self) -> String {
        percent_decode(split(&self.url).1)
    }

    /// 地址里的查询（`?` 后面的，没有时是空的）
    pub fn query(&self) -> &str {
        split(&self.url).2
    }
}

/// 拆开地址：主机、路径、查询
fn split(url: &str) -> (&str, &str, &str) {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = rest.split('#').next().unwrap_or_default();
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    match rest.find('/') {
        Some(slash) => (&rest[..slash], &rest[slash..], query),
        None => (rest, "/", query),
    }
}

/// 解开百分号编码（不是合法的 UTF-8 时按有损的办）
pub(crate) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(byte) = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 内核的请求的请求头
pub(crate) fn headers(request: &cef::Request) -> Vec<(String, String)> {
    let mut map = CefStringMultimap::new();
    request.header_map(Some(&mut map));
    map.into_iter().flat_map(|(key, values)| values.into_iter().map(move |value| (key.clone(), value))).collect()
}

/// 内核的请求的内容：只有字节的部分（要上传的文件不读）
pub(crate) fn body(request: &cef::Request) -> Option<Vec<u8>> {
    let data = request.post_data()?;
    // 内核按给的长度填：先放好那么多个位置
    let mut elements = vec![None; data.element_count()];
    data.elements(Some(&mut elements));
    let mut body = Vec::new();
    for element in elements.into_iter().flatten() {
        let count = element.bytes_count();
        if count == 0 {
            continue;
        }
        let start = body.len();
        body.resize(start + count, 0);
        let read = element.bytes(count, body[start..].as_mut_ptr());
        body.truncate(start + read);
    }
    Some(body)
}

/// 响应的内容（[`WebResponse::body`]）
#[non_exhaustive]
pub enum Body {
    /// 现成的字节
    Bytes(Vec<u8>),
    /// 磁盘上的文件：边读边给，能按范围给（视频、音频拖进度条要）
    File(PathBuf),
    /// 边读边给的数据：大小不知道，不能按范围给
    Stream(Box<dyn Read + Send>),
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bytes(bytes) => write!(f, "Bytes({} 字节)", bytes.len()),
            Self::File(path) => f.debug_tuple("File").field(path).finish(),
            Self::Stream(_) => f.write_str("Stream"),
        }
    }
}

/// 一个响应：自定义协议的答复（[`crate::SchemeResponder::send`]）、应用直接答复的请求（[`crate::InterceptedRequest::respond`]）
#[derive(Debug)]
pub struct WebResponse {
    /// 状态码，默认 200
    pub status: u16,
    /// 内容类型（`text/html`……）。文本类的（`text/*`、脚本、JSON、SVG、XML）没写字符集时按 UTF-8
    pub mime_type: String,
    /// 别的响应头
    pub headers: Vec<(String, String)>,
    /// 内容
    pub body: Body,
}

impl WebResponse {
    /// 200，内容是 `body`，类型是 `mime_type`
    pub fn new(body: impl Into<Vec<u8>>, mime_type: impl Into<String>) -> Self {
        Self { status: 200, mime_type: mime_type.into(), headers: Vec::new(), body: Body::Bytes(body.into()) }
    }

    /// 文件 `path`：类型按扩展名猜（[`mime_type_of`]），边读边给，能按范围给。文件不存在、读不了时 `None`
    pub fn file(path: impl AsRef<Path>) -> Option<Self> {
        let path = path.as_ref();
        if !path.is_file() {
            return None;
        }
        Some(Self { status: 200, mime_type: mime_type_of(path).to_owned(), headers: Vec::new(), body: Body::File(path.to_path_buf()) })
    }

    /// 边读边给的内容（大小不知道）
    pub fn stream(reader: impl Read + Send + 'static, mime_type: impl Into<String>) -> Self {
        Self { status: 200, mime_type: mime_type.into(), headers: Vec::new(), body: Body::Stream(Box::new(reader)) }
    }

    /// 404
    pub fn not_found() -> Self {
        Self::new(b"not found".to_vec(), "text/plain").status(404)
    }

    /// 重定向到 `url`（302）
    pub fn redirect(url: &str) -> Self {
        Self::new(Vec::new(), "text/plain").status(302).header("Location", url)
    }

    /// 换状态码
    pub fn status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    /// 加一个响应头
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

/// 按扩展名猜内容类型；认不出时是 `application/octet-stream`
pub fn mime_type_of(path: &Path) -> &'static str {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match extension.as_str() {
        "html" | "htm" => "text/html",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" | "map" => "application/json",
        "txt" => "text/plain",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        "xml" => "application/xml",
        _ => "application/octet-stream",
    }
}

/// 内容类型拆成类型和字符集：写了 `; charset=…` 的用它；文本类的（`text/*`、脚本、JSON、SVG、XML）没写时按 UTF-8，
/// 不然内核按西欧的编码解读，没写编码声明的中文页面成了乱码
pub(crate) fn content_type(mime: &str) -> (&str, Option<&str>) {
    let mut parts = mime.split(';');
    let base = parts.next().unwrap_or_default().trim();
    let given = parts.find_map(|p| {
        let (key, value) = p.split_once('=')?;
        key.trim().eq_ignore_ascii_case("charset").then(|| value.trim().trim_matches('"'))
    });
    let lower = base.to_ascii_lowercase();
    let textual = lower.starts_with("text/") || ["application/javascript", "application/json", "application/xml", "image/svg+xml"].contains(&lower.as_str());
    (base, given.or(textual.then_some("utf-8")))
}
