//! 导航与折叠相关部位：`tabs`、`stepper`、`breadcrumb`、`pagination`、`collapsible`。

use aureole::prelude::*;
use aureole::theme::{Metrics, Part, tone};

use super::{clamped_radius, lerp, words};

/// 标签页（[`crate::tabs`]）
pub mod tabs {
    use super::*;

    /// 整条：一排标签，下面一条细线
    pub static ROOT: Part = Part::new("kit.tabs", |_| Style::new().gap(4));
    /// 标签下面的细线
    pub static LINE: Part = Part::new("kit.tabs.line", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
    /// 一个标签：次要文字，悬停、选中时正文颜色，选中时加粗
    pub static TAB: Part = Part::new("kit.tabs.tab", |m| {
        let h = lerp(m, 30.0, 36.0);
        Style::new()
            .height(h)
            .padding_x(lerp(m, 10.0, 12.0))
            .radius(clamped_radius(m.radius, h))
            .justify(Justify::Center)
            .color(tone(|p| p.muted))
            .font_size(m.font_size)
            .hovered(|s| s.color(tone(|p| p.text)).background(tone(|p| p.fill)))
            .selected(|s| s.color(tone(|p| p.text)).font_weight(600.0))
    });
    /// 选中那个标签下面的一条：换标签时滑过去
    pub static INK: Part = Part::new("kit.tabs.ink", |_| Style::new().height(2).radius(1).background(tone(|p| p.accent))).unstyled(|s, _| s.background(tone(|p| p.text)));
}

/// 折叠面板（[`crate::collapsible`]）
pub mod collapsible {
    use super::*;

    /// 整块
    pub static ROOT: Part = Part::new("kit.collapsible", |_| Style::new());
    /// 标题那一行：悬停时铺中性的底
    pub static HEADER: Part = Part::new("kit.collapsible.header", |m| {
        let h = lerp(m, 32.0, 40.0);
        Style::new().min_height(h).padding_x(8).gap(8).radius(clamped_radius(m.radius, h)).align(Align::Center).hovered(|s| s.background(tone(|p| p.fill)))
    });
    /// 箭头：展开时转下来
    pub static CHEVRON: Part = Part::new("kit.collapsible.chevron", |_| Style::new().size(12, 12).shrink(0).color(tone(|p| p.muted)));
    /// 标题
    pub static TITLE: Part = Part::new("kit.collapsible.title", |m| words(m.font_size, 500.0).color(tone(|p| p.text)).grow(1).min_width(0));
    /// 标题右边的说明
    pub static NOTE: Part = Part::new("kit.collapsible.note", |m| words(m.small_font_size, 400.0).color(tone(|p| p.muted)));
    /// 里面的内容：和标题的字对齐
    pub static BODY: Part = Part::new("kit.collapsible.body", |m| Style::new().padding_left(lerp(m, 24.0, 28.0)).padding_right(8).padding_y(8).gap(8));
}

/// 分页（[`crate::pagination`]）
pub mod pagination {
    use super::*;

    /// 一排，在放它的地方居中
    pub static ROOT: Part = Part::new("kit.pagination", |_| Style::new().gap(4).align(Align::Center).justify(Justify::Center));
    /// 页码、上一页、下一页：当前页强调色的淡底
    pub static BUTTON: Part = Part::new("kit.pagination.button", |m| {
        let faded = m.disabled_opacity;
        Style::new()
            .min_width(m.control_height)
            .height(m.control_height)
            .padding_x(6)
            .radius(clamped_radius(m.radius, m.control_height))
            .align(Align::Center)
            .justify(Justify::Center)
            .text_align(TextAlign::Center)
            .color(tone(|p| p.text))
            .font_size(m.font_size)
            .tabular_numbers(true)
            .hovered(|s| s.background(tone(|p| p.fill)))
            .pressed(|s| s.background(tone(|p| p.fill_pressed)))
            .selected(|s| s.background(tone(|p| p.accent_soft)).color(tone(|p| p.accent_text)).font_weight(600.0))
            .disabled(|s| s.opacity(faded).background(Color::TRANSPARENT))
    });
}

/// 步骤条（[`crate::stepper`]、[`crate::step`]）
pub mod stepper {
    use super::*;

    /// 序号圆圈直径（取偶数，确保内部对勾与数字像素居中）
    pub(crate) fn badge_size(m: &Metrics) -> f32 {
        if m.control_height < 28.0 {
            22.0
        } else if m.control_height > 32.0 {
            28.0
        } else {
            24.0
        }
    }

    /// 圆圈内对勾与错误图标边长（取偶数，与圆圈同心）
    pub(crate) fn mark_size(m: &Metrics) -> f32 {
        if m.control_height > 32.0 { 14.0 } else { 12.0 }
    }

    /// 横向连接线最小宽度（按密度推导）
    pub(crate) fn connector_min_width(m: &Metrics) -> f32 {
        lerp(m, 18.0, 24.0).round()
    }

    /// 横向连接线左右间距（按密度推导）
    pub(crate) fn connector_gap_x(m: &Metrics) -> f32 {
        lerp(m, 8.0, 12.0).round()
    }

    /// 纵向连接线最小高度（按密度推导）
    pub(crate) fn connector_min_height(m: &Metrics) -> f32 {
        lerp(m, 14.0, 18.0).round()
    }

    /// 纵向步骤底部间距（按密度推导）
    pub(crate) fn vertical_step_gap(m: &Metrics) -> f32 {
        lerp(m, 12.0, 16.0).round()
    }

    /// 整条步骤条外层容器
    pub static ROOT: Part = Part::new("kit.stepper", |_| Style::new().width(pct(100)).min_width(0));
    /// 单步外层容器（左圆圈 + 右文字）
    pub static ITEM: Part = Part::new("kit.stepper.item", |m| Style::new().gap(lerp(m, 8.0, 10.0)).min_width(0));
    /// 序号 / 完成 / 出错圆圈（形状与字号；各状态默认配色由 `BADGE_*` 提供，在这里设颜色会覆盖全部状态）
    pub static BADGE: Part = Part::new("kit.stepper.badge", |m| {
        let size = badge_size(m);
        Style::new()
            .size(size, size)
            .shrink(0)
            .radius(size * 0.5)
            .border_width(1)
            .align(Align::Center)
            .justify(Justify::Center)
            .font_size(m.small_font_size)
            .font_weight(600.0)
    });
    /// 圆圈在「未开始」状态的配色
    pub static BADGE_PENDING: Part = Part::new("kit.stepper.badge.pending", |_| {
        Style::new().background(tone(|p| p.fill)).border_color(tone(|p| p.border)).color(tone(|p| p.muted))
    });
    /// 圆圈在「当前步骤」状态的配色
    pub static BADGE_ACTIVE: Part = Part::new("kit.stepper.badge.active", |_| {
        Style::new().background(tone(|p| p.accent)).border_color(tone(|p| p.accent)).color(tone(|p| p.on_accent))
    });
    /// 圆圈在「已完成」状态的配色
    pub static BADGE_DONE: Part = Part::new("kit.stepper.badge.done", |_| {
        Style::new().background(tone(|p| p.accent_soft)).border_color(tone(|p| p.accent_soft)).color(tone(|p| p.accent_text))
    });
    /// 圆圈在「出错」状态的配色
    pub static BADGE_ERROR: Part = Part::new("kit.stepper.badge.error", |_| {
        Style::new().background(tone(|p| p.danger_soft)).border_color(tone(|p| p.danger)).color(tone(|p| p.danger))
    });
    /// 步骤标题（字号与行高；各状态默认文字色与字重由 `TITLE_*` 提供，在这里设会覆盖全部状态）
    pub static TITLE: Part = Part::new("kit.stepper.title", |m| Style::new().font_size(m.font_size).line_height(1.35));
    /// 标题在「未开始」状态的文字色与字重
    pub static TITLE_PENDING: Part = Part::new("kit.stepper.title.pending", |_| Style::new().color(tone(|p| p.muted)).font_weight(500.0));
    /// 标题在「当前步骤」状态的文字色与字重
    pub static TITLE_ACTIVE: Part = Part::new("kit.stepper.title.active", |_| Style::new().color(tone(|p| p.text)).font_weight(600.0));
    /// 标题在「已完成」状态的文字色与字重
    pub static TITLE_DONE: Part = Part::new("kit.stepper.title.done", |_| Style::new().color(tone(|p| p.text)).font_weight(500.0));
    /// 标题在「出错」状态的文字色与字重
    pub static TITLE_ERROR: Part = Part::new("kit.stepper.title.error", |_| Style::new().color(tone(|p| p.danger)).font_weight(500.0));
    /// 步骤标题下方的次要说明
    pub static NOTE: Part = Part::new("kit.stepper.note", |m| words(m.small_font_size, 400.0).color(tone(|p| p.muted)).line_height(1.4));
    /// 相邻步骤之间的连接线（前一步已完成时进入 `selected` 状态亮起强调色）
    pub static CONNECTOR: Part = Part::new("kit.stepper.connector", |_| {
        Style::new().radius(1).shrink(0).background(tone(|p| p.line)).selected(|s| s.background(tone(|p| p.accent)))
    });
}

/// 面包屑路径导航（[`crate::breadcrumb`]）
pub mod breadcrumb {
    use super::*;

    /// 整条路径行
    pub static ROOT: Part = Part::new("kit.breadcrumb", |_| Style::new().gap(2).align(Align::Center).min_width(0));
    /// 可点击的上层路径
    pub static ITEM: Part = Part::new("kit.breadcrumb.item", |m| {
        let h = lerp(m, 22.0, 26.0);
        Style::new()
            .height(h)
            .padding_x(6)
            .radius(clamped_radius(m.radius, h))
            .align(Align::Center)
            .shrink(0)
            .color(tone(|p| p.muted))
            .font_size(m.small_font_size)
            .font_weight(400.0)
            .hovered(|s| s.background(tone(|p| p.fill)).color(tone(|p| p.text)))
            .pressed(|s| s.background(tone(|p| p.fill_pressed)).color(tone(|p| p.text)))
    });
    /// 当前所在层级（末尾）
    pub static CURRENT: Part = Part::new("kit.breadcrumb.current", |m| {
        Style::new()
            .height(lerp(m, 22.0, 26.0))
            .padding_x(6)
            .align(Align::Center)
            .shrink(0)
            .color(tone(|p| p.text))
            .font_size(m.small_font_size)
            .font_weight(600.0)
    });
    /// 层级之间的分隔小箭头
    pub static SEPARATOR: Part = Part::new("kit.breadcrumb.separator", |_| Style::new().shrink(0).color(tone(|p| p.placeholder)));
}
