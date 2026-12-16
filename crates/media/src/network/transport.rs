//! HTTP 只负责传输。范围校验、缓存、超时和重试对所有传输实现统一生效。

use std::future::Future;
use std::io;
use std::pin::Pin;

use bytes::Bytes;
use futures_util::{Stream, TryStreamExt};
use http::{Request, Response};

/// 流式响应体。每项是一段连续的字节，结束表示响应已完整读完。
pub type Body = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>;
/// 返回响应头和流式响应体的请求。
pub type ResponseFuture<'a> = Pin<Box<dyn Future<Output = io::Result<Response<Body>>> + Send + 'a>>;

/// 适合本地缓存或测试的单块响应。
pub fn body(data: impl Into<Bytes>) -> Body {
    let bytes = data.into();
    Box::pin(futures_util::stream::once(async move { Ok(bytes) }))
}

/// 可替换的传输。输入是 GET 请求，输出遵守 HTTP 200 或 206 的范围语义。
/// 在引擎的网络运行循环里调用，不能同步阻塞。取消时引擎直接丢弃等待中的 future 和响应流。
pub trait Transport: Send + Sync + 'static {
    /// 发送请求。连接中断等暂时错误返回 `io::Error`，HTTP 状态码原样交给引擎。
    fn send(&self, request: Request<()>) -> ResponseFuture<'_>;
}

/// 默认 HTTP/HTTPS 传输。可以注入已有的 reqwest 客户端（需关闭会改变字节位置的内容解压）。
pub struct HttpTransport(reqwest::Client);

impl HttpTransport {
    /// 在多次打开之间共享连接池和客户端设置。
    pub fn new(client: reqwest::Client) -> Self {
        Self(client)
    }

    pub(super) fn standard(custom_headers: bool) -> io::Result<Self> {
        reqwest::Client::builder()
            .no_gzip().no_brotli().no_deflate().no_zstd()
            .referer(false)
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() >= 8 {
                    attempt.error("重定向次数过多")
                } else if attempt.previous().last().is_some_and(|url| url.scheme() == "https") && attempt.url().scheme() != "https" {
                    attempt.error("拒绝降级到非加密连接")
                } else if custom_headers && attempt.previous().last().is_some_and(|url| url.origin() != attempt.url().origin()) {
                    attempt.error("携带自定义请求头时禁止跨源重定向")
                } else {
                    attempt.follow()
                }
            }))
            .build().map(Self).map_err(error)
    }
}

// URL 可能包含临时签名，不进入日志或错误提示。
fn error(e: reqwest::Error) -> io::Error {
    let kind = if e.is_builder() || e.is_redirect() { io::ErrorKind::InvalidInput } else { io::ErrorKind::Other };
    io::Error::new(kind, e.without_url())
}

impl Transport for HttpTransport {
    fn send(&self, request: Request<()>) -> ResponseFuture<'_> {
        Box::pin(async move {
            let (parts, ()) = request.into_parts();
            let mut response = self.0.get(parts.uri.to_string()).headers(parts.headers).send().await.map_err(error)?;
            let out = Response::builder().status(response.status()).extension(response.url().clone());
            let headers = std::mem::take(response.headers_mut());
            let stream: Body = Box::pin(response.bytes_stream().map_err(error));
            let mut response = out.body(stream).map_err(io::Error::other)?;
            *response.headers_mut() = headers;
            Ok(response)
        })
    }
}
