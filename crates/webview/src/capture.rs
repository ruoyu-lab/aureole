//! 把页面截成图片（[`WebController::capture`]）：经 DevTools 协议（`Page.captureScreenshot`），内核按页面的样子重新画一张，
//! 和视图现在显示的一样（页面的缩放、底色都算），框架盖在上面的东西不算。整页的先量出内容多大
//! （`Page.getLayoutMetrics`），再按整页截。
//!
//! 给的是编码好的图片（PNG、JPEG、WebP），要显示的交给图片元素（`ImageSource::bytes`），要存的直接写文件。

use base64::Engine as _;
use serde_json::json;

use crate::reply::{Reply, Responder, reply};
use crate::state::Shared;
use crate::{WebController, WebError};

/// 图片的格式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum CaptureFormat {
    /// PNG（不丢细节，默认）
    #[default]
    Png,
    /// JPEG，质量 0 到 100
    Jpeg(u8),
    /// WebP，质量 0 到 100
    Webp(u8),
}

impl CaptureFormat {
    fn name(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg(_) => "jpeg",
            Self::Webp(_) => "webp",
        }
    }

    fn quality(self) -> Option<u8> {
        match self {
            Self::Png => None,
            Self::Jpeg(quality) | Self::Webp(quality) => Some(quality.min(100)),
        }
    }
}

/// 截哪里、截成什么样（[`WebController::capture`]）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptureOptions {
    /// 图片的格式
    pub format: CaptureFormat,
    /// 只截这一块：页面里的位置和大小（`[x, y, 宽, 高]`，页面自己的像素，100% 缩放时和逻辑像素一样；相对页面的左上角，
    /// 不是视图里看到的位置）；`None` 是视图里现在看到的
    pub region: Option<[f64; 4]>,
    /// 截整页（包括滚出去的部分）；给了 `region` 时不看它
    pub full_page: bool,
    /// 图片的像素是页面像素的几倍（1 是一个页面像素一个点；高分屏上要清楚的给 2）
    pub scale: f64,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self { format: CaptureFormat::Png, region: None, full_page: false, scale: 1.0 }
    }
}

/// 截好的图片
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Capture {
    /// 编码好的图片
    pub bytes: Vec<u8>,
    /// 它的格式
    pub format: CaptureFormat,
}

impl WebController {
    /// 把页面截成图片（[`CaptureOptions`]）。网页没打开时是 [`WebError::NotOpen`]
    pub fn capture(&self, options: &CaptureOptions) -> Reply<Capture> {
        let (reply, responder) = reply();
        let options = *options;
        match (options.region, options.full_page) {
            (Some(region), _) => shoot(&self.shared, options, Some(region), responder),
            (None, true) => {
                crate::devtools::call(&self.shared, "Page.getLayoutMetrics", serde_json::Value::Null, move |shared, metrics| match metrics {
                    Ok(metrics) => {
                        let size = &metrics["cssContentSize"];
                        let (width, height) = (size["width"].as_f64().unwrap_or_default(), size["height"].as_f64().unwrap_or_default());
                        shoot(shared, options, Some([0.0, 0.0, width.ceil(), height.ceil()]), responder);
                    }
                    Err(error) => responder.respond(Err(error)),
                });
            }
            (None, false) => shoot(&self.shared, options, None, responder),
        }
        reply
    }
}

/// 截：`region` 是页面里的一块（`None` 是看到的）
fn shoot(shared: &std::rc::Rc<Shared>, options: CaptureOptions, region: Option<[f64; 4]>, responder: Responder<Capture>) {
    let mut params = json!({ "format": options.format.name(), "fromSurface": true });
    if let Some(quality) = options.format.quality() {
        params["quality"] = quality.into();
    }
    let scale = if options.scale > 0.0 { options.scale } else { 1.0 };
    match region {
        Some([x, y, width, height]) => {
            if width <= 0.0 || height <= 0.0 {
                return responder.respond(Err(WebError::Refused("要截的一块是空的".into())));
            }
            params["clip"] = json!({ "x": x, "y": y, "width": width, "height": height, "scale": scale });
            params["captureBeyondViewport"] = options.full_page.into();
        }
        None if scale != 1.0 => {
            // 看到的这一块按缩放截：要先知道看到的是哪一块
            return crate::devtools::call(shared, "Page.getLayoutMetrics", serde_json::Value::Null, move |shared, metrics| match metrics {
                Ok(metrics) => {
                    let viewport = &metrics["cssVisualViewport"];
                    let get = |key: &str| viewport[key].as_f64().unwrap_or_default();
                    let region = [get("pageX"), get("pageY"), get("clientWidth"), get("clientHeight")];
                    shoot(shared, CaptureOptions { full_page: false, ..options }, Some(region), responder);
                }
                Err(error) => responder.respond(Err(error)),
            });
        }
        None => {}
    }
    let format = options.format;
    crate::devtools::call(shared, "Page.captureScreenshot", params, move |_, result| {
        responder.respond(result.and_then(|value| decode(&value).map(|bytes| Capture { bytes, format })));
    });
}

/// 结果里的 `data`（base64）解出来
fn decode(result: &serde_json::Value) -> Result<Vec<u8>, WebError> {
    let data = result["data"].as_str().ok_or_else(|| WebError::Data("截图的结果里没有 data".into()))?;
    base64::engine::general_purpose::STANDARD.decode(data).map_err(|error| WebError::Data(error.to_string()))
}
