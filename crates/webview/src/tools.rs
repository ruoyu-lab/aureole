//! 页面的几样工具：网页全屏、缩放、页内查找、打印网页（系统的打印对话框、存成 PDF）。
//!
//! 都是原语：网页全屏只告诉应用页面要全屏了（[`crate::WebController::fullscreen`]），窗口要不要全屏、视图要不要铺满由应用定；
//! 查找给出匹配的个数和第几个，查找框由应用自己画。

use std::os::raw::c_int;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use cef::rc::Rc as _;
use cef::{
    Browser, CefString, FindHandler, ImplBrowserHost, ImplFindHandler, ImplPdfPrintCallback, PdfPrintCallback, PdfPrintSettings, Rect, WrapFindHandler,
    WrapPdfPrintCallback, wrap_find_handler, wrap_pdf_print_callback,
};

use crate::WebError;
use crate::reply::{Reply, Responder, reply};
use crate::state::{Page, Shared};

/// 页内查找的结果（[`crate::WebController::find_result`]）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FindResult {
    /// 一共几处匹配
    pub matches: u32,
    /// 当前选中的是第几处（从 1 起；没有匹配时是 0）
    pub active: u32,
}

/// 缩放的倍数换成 CEF 的缩放级别（每一级是 1.2 倍，0 是 100%）
pub(crate) fn zoom_level(factor: f64) -> f64 {
    if factor > 0.0 { factor.ln() / 1.2f64.ln() } else { 0.0 }
}

fn host(shared: &Shared) -> Option<cef::BrowserHost> {
    shared.browser.borrow().as_ref().and_then(cef::ImplBrowser::host)
}

/// 缩放：`factor` 是倍数（1.0 是 100%）
pub(crate) fn set_zoom(shared: &Shared, factor: f64) {
    let factor = if factor > 0.0 { factor } else { 1.0 };
    shared.zoom.set_if_changed(factor);
    if let Some(host) = host(shared) {
        host.set_zoom_level(zoom_level(factor));
    }
}

/// 网页打开以后：按记着的倍数缩放（打开之前设的）
pub(crate) fn apply_zoom(shared: &Shared) {
    let factor = shared.zoom.get_untracked();
    if factor != 1.0
        && let Some(host) = host(shared)
    {
        host.set_zoom_level(zoom_level(factor));
    }
}

/// 页内查找：和上次是同一段文字时找下一处（`forward` 是往后），否则从头找。
/// 总是按"接着找"发：文字、大小写变了时内核自己从头开始；按"重新找"发的第一次只数匹配，不选中任何一处
pub(crate) fn find(shared: &Shared, text: &str, forward: bool, match_case: bool) {
    let Some(host) = host(shared) else { return };
    if text.is_empty() {
        return stop_finding(shared, false);
    }
    host.find(Some(&CefString::from(text)), c_int::from(forward), c_int::from(match_case), 1);
}

/// 停止查找；`keep_selection` 时当前选中的那处留着选中
pub(crate) fn stop_finding(shared: &Shared, keep_selection: bool) {
    shared.find_result.set_if_changed(FindResult::default());
    if let Some(host) = host(shared) {
        host.stop_finding(c_int::from(!keep_selection));
    }
}

/// 打印网页：内核自己弹系统的打印对话框、排版、交给打印机
pub(crate) fn print(shared: &Shared) {
    if let Some(host) = host(shared) {
        host.print();
    }
}

/// 存成 PDF 的设置（[`crate::WebController::print_to_pdf`]）。长度都是毫米
#[derive(Clone, Debug, PartialEq)]
pub struct PdfOptions {
    /// 横着放
    pub landscape: bool,
    /// 带上背景的颜色和图片（默认带）
    pub background: bool,
    /// 缩放，0.1 到 2（默认 1）
    pub scale: f64,
    /// 纸的宽和高（默认 A4：210 × 297）
    pub paper: [f64; 2],
    /// 页边距
    pub margins: PdfMargins,
    /// 只要这些页，按打印对话框的写法（`1-5, 8, 11-13`，从 1 起）；空的是全部
    pub pages: String,
    /// 页面的打印样式里写了纸张大小的，按页面写的
    pub page_size_from_page: bool,
    /// 每页的页眉、页脚：内容是一段页面片段，里面 `class` 为 `date`、`title`、`url`、`pageNumber`、`totalPages`
    /// 的元素填上对应的值。`None` 是不要
    pub header_footer: Option<HeaderFooter>,
    /// 生成带结构的 PDF（读屏软件、复制文字用得上）
    pub tagged: bool,
    /// 按标题生成目录（书签）
    pub outline: bool,
}

impl Default for PdfOptions {
    fn default() -> Self {
        Self {
            landscape: false,
            background: true,
            scale: 1.0,
            paper: [210.0, 297.0],
            margins: PdfMargins::Default,
            pages: String::new(),
            page_size_from_page: false,
            header_footer: None,
            tagged: false,
            outline: false,
        }
    }
}

/// 页眉和页脚（[`PdfOptions::header_footer`]）
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeaderFooter {
    /// 页眉；空的是内核默认的（日期和标题）
    pub header: String,
    /// 页脚；空的是内核默认的（地址和页码）
    pub footer: String,
}

/// 页边距（[`PdfOptions::margins`]）
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum PdfMargins {
    /// 内核默认的（约 1 厘米）
    Default,
    /// 没有边距
    None,
    /// 上、右、下、左，毫米
    Custom([f64; 4]),
}

const MM_PER_INCH: f64 = 25.4;

/// 设置换成内核的（内核的长度是英寸）
fn pdf_settings(options: &PdfOptions) -> PdfPrintSettings {
    let inches = |mm: f64| mm.max(0.0) / MM_PER_INCH;
    let (margin_type, [top, right, bottom, left]) = match options.margins {
        PdfMargins::Default => (cef::PdfPrintMarginType::DEFAULT, [0.0; 4]),
        PdfMargins::None => (cef::PdfPrintMarginType::NONE, [0.0; 4]),
        PdfMargins::Custom(margins) => (cef::PdfPrintMarginType::CUSTOM, margins.map(inches)),
    };
    let (header, footer) = options.header_footer.as_ref().map_or((String::new(), String::new()), |h| (h.header.clone(), h.footer.clone()));
    PdfPrintSettings {
        landscape: c_int::from(options.landscape),
        print_background: c_int::from(options.background),
        scale: options.scale.clamp(0.1, 2.0),
        paper_width: inches(options.paper[0]),
        paper_height: inches(options.paper[1]),
        prefer_css_page_size: c_int::from(options.page_size_from_page),
        margin_type,
        margin_top: top,
        margin_right: right,
        margin_bottom: bottom,
        margin_left: left,
        page_ranges: CefString::from(options.pages.as_str()),
        display_header_footer: c_int::from(options.header_footer.is_some()),
        header_template: CefString::from(header.as_str()),
        footer_template: CefString::from(footer.as_str()),
        generate_tagged_pdf: c_int::from(options.tagged),
        generate_document_outline: c_int::from(options.outline),
        ..Default::default()
    }
}

/// 存成 PDF：页面按打印的样式排版，存到 `path`。写完时答复；内核写不了（路径不能写、页码范围不对）是 [`WebError::Refused`]
pub(crate) fn print_to_pdf(shared: &Shared, path: &Path, options: &PdfOptions) -> Reply<()> {
    let Some(host) = host(shared) else { return Reply::ready(Err(WebError::NotOpen)) };
    let (reply, responder) = reply();
    let mut callback = PdfFinished::new(Arc::new(Mutex::new(Some(responder))));
    host.print_to_pdf(Some(&CefString::from(path.to_string_lossy().as_ref())), Some(&pdf_settings(options)), Some(&mut callback));
    reply
}

wrap_pdf_print_callback! {
    struct PdfFinished {
        responder: Arc<Mutex<Option<Responder<()>>>>,
    }

    impl PdfPrintCallback {
        fn on_pdf_print_finished(&self, _path: Option<&CefString>, ok: c_int) {
            if let Some(responder) = self.responder.lock().unwrap_or_else(PoisonError::into_inner).take() {
                responder.respond(if ok != 0 { Ok(()) } else { Err(WebError::Refused("内核没能写出 PDF".into())) });
            }
        }
    }
}

wrap_find_handler! {
    struct PageFind {
        page: Arc<Page>,
    }

    impl FindHandler {
        fn on_find_result(
            &self,
            _browser: Option<&mut Browser>,
            _identifier: c_int,
            count: c_int,
            _selection_rect: Option<&Rect>,
            active_match_ordinal: c_int,
            _final_update: c_int,
        ) {
            let result = FindResult { matches: count.max(0) as u32, active: active_match_ordinal.max(0) as u32 };
            self.page.on_main(move |shared| {
                shared.find_result.set_if_changed(result);
            });
        }
    }
}

/// 给网页的客户端：查找的结果
pub(crate) fn find_handler(page: &Arc<Page>) -> FindHandler {
    PageFind::new(page.clone())
}
