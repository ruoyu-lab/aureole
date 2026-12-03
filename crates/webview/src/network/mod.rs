//! 网络这一层：应用自己答复请求、在请求发出去之前和响应回来以后过一遍。
//!
//! | 模块 | 做什么 |
//! |---|---|
//! | `message` | 请求（[`WebRequest`]）和响应（[`WebResponse`]）的样子 |
//! | `serve` | 把应用给的响应交给内核：边读边给、按范围给（视频拖进度条要），能晚点再给 |
//! | `scheme` | 自定义协议（`app://` 和应用登记的）：请求交给应用答复 |
//! | `intercept` | 请求发出去之前（拦掉、改、直接答复）和响应回来以后（看、改内容），按配置 |
//! | `document` | 加载一段现成的页面内容（[`crate::WebController::load_html`]） |
//!
//! 应用的函数都在内核的网络线程上调用，要能跨线程；不能读写信号。

pub(crate) mod document;
pub(crate) mod intercept;
mod message;
pub(crate) mod scheme;
mod serve;

pub use intercept::{InterceptedRequest, InterceptedResponse, ResourceKind};
pub use message::{Body, WebRequest, WebResponse, mime_type_of};
pub use scheme::{APP_SCHEME, SchemeResponder, register_scheme, serve_directory};
