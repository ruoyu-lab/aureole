//! 聊天与流式消息交互相关部位：`message_feed`、`composer`。

use aureole::prelude::*;
use aureole::theme::{Metrics, Part, tone};

use super::{lerp, scaled_radius};

/// 贴底虚拟消息流（[`crate::message_feed`]）
pub mod message_feed {
    use super::*;

    /// 外层相对定位容器：撑满父容器剩余空间
    pub static ROOT: Part = Part::new("kit.message_feed", |_| Style::new().grow(1).min_height(0).min_width(0));
    /// 虚拟列表视口
    pub static LIST: Part = Part::new("kit.message_feed.list", |_| Style::new().grow(1).min_height(0).min_width(0));
    /// 离开底部时浮现的“回到底部 / N 条新消息”按钮：圆角按当前统一弧度推导，细描边加浮层阴影清晰分离背景消息
    pub static JUMP: Part = Part::new("kit.message_feed.jump", |m: &Metrics| {
        let h = lerp(m, 28.0, 34.0).round();
        Style::new()
            .height(h)
            .padding_x(12)
            .gap(6)
            .radius(scaled_radius(m, h))
            .align(Align::Center)
            .justify(Justify::Center)
            .background(tone(|p| p.surface))
            .border(1, tone(|p| p.border))
            .shadow(m.overlay_shadow)
            .color(tone(|p| p.text))
            .font_size(m.small_font_size)
            .font_weight(500.0)
            .hovered(|s| s.background(tone(|p| p.fill)))
            .pressed(|s| s.background(tone(|p| p.fill_pressed)))
    }).unstyled(crate::parts::overlay_surface);
}

/// 自适应多行输入栏（[`crate::composer`]）
pub mod composer {
    use super::*;

    /// 发送/停止按钮边长（由度量推导，确保按钮与外框底/右等距且圆角同心）
    pub(crate) fn action_size(m: &Metrics) -> f32 {
        lerp(m, 28.0, 34.0).round()
    }

    /// 外框内边距（使右下发送按钮与底边、右边等距）
    pub(crate) fn inset(m: &Metrics) -> f32 {
        lerp(m, 8.0, 10.0).round()
    }

    /// 单行估算行高（用于 `min_rows`～`max_rows` 自动增高计算）
    pub(crate) fn row_height(m: &Metrics) -> f32 {
        (m.font_size * 1.5).ceil()
    }

    /// 整块卡片外框：表面色、细边框、聚焦高亮描边
    pub static ROOT: Part = Part::new("kit.composer", |m: &Metrics| {
        let faded = m.disabled_opacity;
        let pad = inset(m);
        Style::new()
            .width(pct(100))
            .padding(pad)
            .gap(6)
            .radius(m.panel_radius)
            .background(tone(|p| p.surface))
            .border(1, tone(|p| p.border))
            .focused(|s| s.border_color(tone(|p| p.accent)))
            .disabled(|s| s.opacity(faded))
    });
    /// 顶部附件条
    pub static ATTACHMENTS: Part = Part::new("kit.composer.attachments", |_| Style::new().gap(6).align(Align::Center).wrap(true));
    /// 多行输入框：透明底无边框，融入外框卡片；清零默认 `min_height` 以由 `min_rows`～`max_rows` 精确驱动高度
    pub static INPUT: Part = Part::new("kit.composer.input", |m: &Metrics| {
        Style::new()
            .width(pct(100))
            .min_height(0)
            .padding_x(4)
            .padding_y(2)
            .radius(0)
            .background(Color::TRANSPARENT)
            .border(0, Color::TRANSPARENT)
            .color(tone(|p| p.text))
            .font_size(m.font_size)
            .line_height(1.5)
            .focused(|s| s.background(Color::TRANSPARENT).border_color(Color::TRANSPARENT))
            .hovered(|s| s.background(Color::TRANSPARENT).border_color(Color::TRANSPARENT))
    });
    /// 底部工具与发送按钮行
    pub static BAR: Part = Part::new("kit.composer.bar", |_| Style::new().gap(6).align(Align::Center).min_width(0));
    /// 发送按钮（强调色实底，圆角按当前主题统一控件弧度推导）
    pub static SEND: Part = Part::new("kit.composer.send", |m: &Metrics| {
        let faded = m.disabled_opacity;
        let size = action_size(m);
        Style::new()
            .size(size, size)
            .shrink(0)
            .radius(scaled_radius(m, size))
            .align(Align::Center)
            .justify(Justify::Center)
            .background(tone(|p| p.accent))
            .color(tone(|p| p.on_accent))
            .hovered(|s| s.background(tone(|p| p.accent_hover)))
            .pressed(|s| s.background(tone(|p| p.accent_pressed)))
            .disabled(|s| s.opacity(faded).background(tone(|p| p.fill)).color(tone(|p| p.muted)))
    });
    /// 流式生成中的停止按钮（与发送按钮严格同尺寸同圆角，切换零抖动）
    pub static STOP: Part = Part::new("kit.composer.stop", |m: &Metrics| {
        let size = action_size(m);
        Style::new()
            .size(size, size)
            .shrink(0)
            .radius(scaled_radius(m, size))
            .align(Align::Center)
            .justify(Justify::Center)
            .background(tone(|p| p.danger))
            .color(tone(|p| p.on_danger))
            .hovered(|s| s.background(tone(|p| p.danger_hover)))
            .pressed(|s| s.background(tone(|p| p.danger_pressed)))
    });
}
