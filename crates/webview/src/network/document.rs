//! 加载一段现成的页面内容（[`WebController::load_html`]）：主框架照常去 `base_url`，这个请求在发出去之前被接住，
//! 内容换成应用给的（`intercept`）。所以页面的地址、来源就是 `base_url`：相对地址按它解析，本地存储、Cookie、
//! `window.aureole` 的来源检查都按它算，和真的从那里加载一样。只接一次：之后刷新是真的去那个地址。

use crate::{WebController, WebError};

impl WebController {
    /// 显示 `html` 这段页面内容，就像它是从 `base_url` 加载的（相对地址、来源都按它）。`base_url` 要是 `http`、`https`
    /// 或者登记过的自定义协议（[`crate::register_scheme`]，比如 `app://local/`）的地址；别的是 [`WebError::Refused`]
    pub fn load_html(&self, html: impl Into<String>, base_url: &str) -> Result<(), WebError> {
        let url = crate::client::fix_url(base_url);
        let scheme = url.split_once("://").map(|(scheme, _)| scheme.to_ascii_lowercase()).unwrap_or_default();
        if !(scheme == "http" || scheme == "https" || crate::network::scheme::is_registered(&scheme)) {
            return Err(WebError::Refused(format!("{base_url} 不能当现成内容的地址（要 http、https 或者登记过的协议）")));
        }
        self.shared.page.set_document(normalize(&url), html.into().into_bytes());
        crate::client::load(&self.shared, url);
        Ok(())
    }
}

/// 比较地址用：去掉片段，协议和主机小写，没有路径的补上 `/`（和内核发出去的请求的地址一样）
pub(crate) fn normalize(url: &str) -> String {
    let url = url.split('#').next().unwrap_or_default().trim();
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_owned() };
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (host, tail) = rest.split_at(end);
    let tail = if tail.starts_with('/') { tail.to_owned() } else { format!("/{tail}") };
    format!("{}://{}{tail}", scheme.to_ascii_lowercase(), host.to_ascii_lowercase())
}
