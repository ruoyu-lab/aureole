//! 系统的分享面板：把文字、网址、文件交给别的应用（发给好友、存到网盘、用别的应用打开……）。
//! 真正弹出由系统那一侧做（[`crate::host::SystemBackend::share`]）。

use std::path::PathBuf;

/// 交给系统那一侧的分享请求
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ShareRequest {
    /// 文字
    pub text: Option<String>,
    /// 网址
    pub url: Option<String>,
    /// 文件（绝对路径）
    pub files: Vec<PathBuf>,
    /// 面板的标题（Android 的选择面板显示它；iOS 没有标题）
    pub title: Option<String>,
}

/// 系统的分享面板。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole::Share;
/// button("分享").on_click(|| {
///     let shown = Share::new().text("一起来看").url("https://example.com").show();
///     if !shown {
///         // 这个平台没有分享面板（桌面）
///     }
/// });
/// ```
///
/// - iOS 是系统的分享面板（iPad 上从窗口中间弹出），Android 是系统的分享选择；文件经系统转交，别的应用只拿到读它的权限。
/// - 桌面上还没有分享面板：`show` 返回 `false`。
/// - 要在主线程调用
#[derive(Clone, Debug, Default)]
pub struct Share {
    request: ShareRequest,
}

impl Share {
    /// 空的分享（至少放一样再 `show`）
    pub fn new() -> Self {
        Self::default()
    }

    /// 分享的文字
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.request.text = Some(text.into());
        self
    }

    /// 分享的网址
    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.request.url = Some(url.into());
        self
    }

    /// 分享一个文件（绝对路径），可以连着加几个
    pub fn file(mut self, path: impl Into<PathBuf>) -> Self {
        self.request.files.push(path.into());
        self
    }

    /// 面板的标题（Android）
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.request.title = Some(title.into());
        self
    }

    /// 弹出面板；什么都没放、这个平台没有分享面板时返回 `false`
    pub fn show(self) -> bool {
        if self.request.text.is_none() && self.request.url.is_none() && self.request.files.is_empty() {
            return false;
        }
        crate::system::share(self.request)
    }
}
