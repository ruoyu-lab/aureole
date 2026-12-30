//! 画面元素自带控件的部位（和基础控件一样的写法，见 `aureole_controls::parts`）：外观（`Theme::part`）按部位改，
//! 所有播放器一起变；默认的样子朴素：白色的进度、系统面板色的弹出层。
//!
//! 弹出层（设置菜单、音量）的圆角从外观的面板圆角（[`Metrics::panel_radius`]）推出来，换了外观的圆角档就跟着变，
//! 外观不用专门为播放器写规则；进度、音量用不用强调色由外观决定（默认白色，外观包换成强调色）。
//!
//! ```
//! use aureole_core::theme::{Theme, tone};
//! use aureole_media::parts;
//!
//! let theme = Theme::new()
//!     .part(&parts::SEEK_FILL, |s| s.background(tone(|p| p.accent)))
//!     .part(&parts::SEEK_THUMB, |s| s.background(tone(|p| p.accent)));
//! ```

use aureole_core::theme::{Metrics, Part, tone};
use aureole_core::{Color, Shadow, Style};

/// 弹出层的圆角：面板圆角加 6（方角外观时是 0）
fn popup_radius(m: &Metrics) -> f32 {
    if m.panel_radius <= 0.0 { 0.0 } else { m.panel_radius + 6.0 }
}

/// 弹出层：系统的面板色，跟着深浅色
fn popup(m: &Metrics) -> Style {
    Style::new()
        .background(tone(|p| p.surface))
        .color(tone(|p| p.text))
        .radius(popup_radius(m))
        .shadow(Shadow::new(0.0, 6.0, 18.0, Color::rgba(0, 0, 0, 0.22)))
}

// 媒体的白色进度标识放在视频遮罩上，浮层和音量标识使用中性表面与文字色。
fn progress(s: Style, _: &Metrics) -> Style { s.background(Color::WHITE) }
fn volume(s: Style, _: &Metrics) -> Style { s.background(tone(|p| p.text)) }
fn surface(s: Style, _: &Metrics) -> Style { s.background(tone(|p| p.surface)).color(tone(|p| p.text)) }

/// 进度条上已经放过的一段：白色
pub static SEEK_FILL: Part = Part::new("media.video.seek_fill", |_| Style::new().background(Color::WHITE)).unstyled(progress);
/// 进度条的圆点（指上去、拖动时才出来）：白色
pub static SEEK_THUMB: Part = Part::new("media.video.seek_thumb", |_| Style::new().size(12, 12).radius(6).background(Color::WHITE)).unstyled(progress);
pub(super) const MENU_ROW: f32 = 28.0;
pub(super) const MENU_PADDING: f32 = 4.0;

/// 设置菜单：宽 184，一圈细线
pub static MENU: Part = Part::new("media.video.menu", |m| popup(m).width(184).padding(MENU_PADDING).border(1, tone(|p| p.border))).unstyled(surface);
/// 设置菜单里的一行：高 28，圆角和菜单同心（菜单圆角减去 4 的内边距）
pub static MENU_ITEM: Part = Part::new("media.video.menu_item", |m| {
    Style::new().height(MENU_ROW).radius((popup_radius(m) - MENU_PADDING).max(0.0)).hovered(|s| s.background(tone(|p| p.fill)))
});
/// 音量弹出层：喇叭正上方，宽 32，没有描边，圆角最多是一半的宽（两头正圆）
pub static VOLUME: Part = Part::new("media.video.volume", |m| popup(m).radius(popup_radius(m).min(16.0))).unstyled(surface);
/// 音量条上的音量：文字色
pub static VOLUME_FILL: Part = Part::new("media.video.volume_fill", |_| Style::new().background(tone(|p| p.text))).unstyled(volume);
/// 音量条的圆点：文字色
pub static VOLUME_THUMB: Part = Part::new("media.video.volume_thumb", |_| Style::new().size(10, 10).radius(5).background(tone(|p| p.text))).unstyled(volume);
