//! 组件包的部位：每个组件里的每一块一个 [`Part`](aureole::theme::Part)，和基础控件的部位（`aureole::parts`）一样，外观能改它们
//! （`Theme::part(&aureole_kit::parts::page::TITLE, |s| ..)`）。默认的样子按外观的尺寸建，颜色读调色板，
//! 所以换外观、换深浅、换强调色时组件跟着变。
//!
//! 一个组件一个模块；部位的名字以 `kit.` 开头。

mod chat;
mod controls;
mod data;
mod feedback;
mod layout;
pub mod markdown;
mod navigation;
mod overlay;

use aureole::prelude::*;
use aureole::theme::Metrics;

pub use chat::{composer, message_feed};
pub use controls::{button, combobox, field, icon_button, search, shortcut, tag_input, text, toolbar};
pub use data::{check_list, empty, list, sortable, tree};
pub use feedback::{avatar, badge, banner, loading, rolling_number, tag};
pub use layout::{actions, group, page, setting, shell, split, status_bar, top_bar, window};
pub use navigation::{breadcrumb, collapsible, pagination, stepper, tabs};
pub use overlay::{dialog, drawer, menu, palette, popover, toast};

// 浮层遮挡下方文字，选中行保留方向键的操作目标。仅填充缺省部位，以便应用覆盖。
fn overlay_surface(s: Style, _: &Metrics) -> Style {
    s.background(aureole::theme::tone(|p| p.surface)).color(aureole::theme::tone(|p| p.text))
}

fn selection(s: Style, _: &Metrics) -> Style {
    s.selected(|s| s.background(aureole::theme::tone(|p| p.fill_pressed)))
}

/// 文字的样子：字号、粗细
pub(super) fn words(size: f32, weight: f32) -> Style {
    Style::new().font_size(size).font_weight(weight)
}

/// 把当前控件高度换算成从紧密（`0.0`）到宽松（`1.0`）的一档
pub(super) fn density(m: &Metrics) -> f32 {
    ((m.control_height - 26.0) / 8.0).clamp(0.0, 1.5)
}

/// 按当前紧密程度在两档数值间线性取值
pub(super) fn lerp(m: &Metrics, small: f32, large: f32) -> f32 {
    small + (large - small) * density(m)
}

/// 同心嵌套圆角推导：关闭圆角（`outer <= 0`）严格保持 `0`；有圆角时优先取 `outer - pad`，
/// 当 `outer <= pad`（小圆角档位）时不再塌陷成直角，保底保留柔和微圆角，胶囊风格下不超过自身高度的一半
pub(super) fn inner_radius(outer: f32, pad: f32, height: f32) -> f32 {
    if outer <= 0.0 || height <= 0.0 {
        return 0.0;
    }
    let floor = (outer * 0.6).min(2.5);
    (outer - pad).max(floor).min(height * 0.5)
}

/// 按当前控件弧度比例缩放圆角：锐角保持 0，普通圆角与主控件统一弯度且档位清晰，胶囊风格自动贴合自身半高
pub(super) fn scaled_radius(m: &Metrics, height: f32) -> f32 {
    if m.radius <= 0.0 || height <= 0.0 || m.control_height <= 0.0 {
        return 0.0;
    }
    clamped_radius(m.radius * height / m.control_height, height)
}

/// 当前外观是否处于胶囊圆角风格
pub(super) fn is_pill(m: &Metrics) -> bool {
    m.control_height > 0.0 && m.radius >= m.control_height * 0.5 - 0.5
}

/// 单个元素的圆角上限钳制（锐角保持 0，胶囊风格不超过自身高度的一半）
pub(super) fn clamped_radius(radius: f32, height: f32) -> f32 {
    radius.max(0.0).min((height * 0.5).max(0.0))
}

/// 浮层卡片外框圆角（锐角主题保持 0，圆角主题比普通面板略大 2px）
pub(super) fn overlay_radius(m: &Metrics) -> f32 {
    if m.panel_radius > 0.0 { m.panel_radius + 2.0 } else { 0.0 }
}
