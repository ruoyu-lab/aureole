//! 工作台停靠布局的部位（[`Part`]）定义。
//!
//! 每个可视块都对应一个以 `dock.` 开头的静态部位：默认跟随当前 [`Theme`] 的调色板与尺寸，
//! 也可在任意外观或 `Theme::part(&aureole_dock::parts::..., ..)` 中精细覆写。

use aureole::prelude::*;
use aureole::theme::{Metrics, Part, palette, tone};

/// 在 Oklab 感知空间里把 `a` 往 `b` 混合 `t`（0..=1），用于自适应推导浅深色下的底槽与悬停阶梯。
/// 工作台根容器（浮岛模式下露出组间呼吸缝底色，由外观包按需设为透明以透出系统窗口材质）。
pub static ROOT: Part = Part::new("dock.root", |_| {
    Style::new()
        .background(move || {
            let p = palette();
            if aureole::appearance() == aureole::Appearance::Dark {
                p.background.mix(Color::BLACK, 0.36)
            } else {
                p.fill
            }
        })
        .clip(true)
});

/// 空工作台占位文字区域。
pub static EMPTY: Part = Part::new("dock.empty", |m: &Metrics| {
    Style::new()
        .background(tone(|p| p.background))
        .color(tone(|p| p.muted))
        .font_size(m.font_size)
        .align(Align::Center)
        .justify(Justify::Center)
});

/// 主网格与独立窗口内单个面板组的卡片外框（与页面底色 `p.background` 一致，避免内嵌页面盖住卡片边界）。
pub static GROUP: Part = Part::new("dock.group", |_| {
    Style::new().background(tone(|p| p.background)).shadow(|| {
        if aureole::appearance() == aureole::Appearance::Dark {
            Shadow::new(0.0, 2.0, 6.0, Color::rgba(0, 0, 0, 0.32))
        } else {
            Shadow::new(0.0, 1.0, 3.0, Color::rgba(0, 0, 0, 0.045))
        }
    })
});

/// 面板组卡片开启描边（`group_border_width > 0`）时叠加的细描边颜色。
pub static GROUP_BORDER: Part = Part::new("dock.group.border", |_| Style::new().border_color(tone(|p| p.line)));

/// 组标题栏（胶囊 / 极简下划线标签形态：与面板卡片同色融为一体）。
pub static HEADER: Part = Part::new("dock.header", |_| {
    Style::new().background(tone(|p| p.background)).align(Align::Center).clip(true)
});

/// 连接式标签（`TabStyle::Attached`）时的组标题栏底槽：略深于前景标签以凸显连接感。
pub static HEADER_ATTACHED: Part = Part::new("dock.header.attached", |_| {
    Style::new()
        .background(move || {
            let p = palette();
            if aureole::appearance() == aureole::Appearance::Dark {
                p.background.mix(Color::BLACK, 0.16)
            } else {
                p.fill
            }
        })
        .align(Align::Center)
        .clip(true)
});

/// 弧角曲面式标签（`TabStyle::Curved`）时的组标题栏底槽：与面板卡片自然拉开明度层次，无底部分隔线。
pub static HEADER_CURVED: Part = Part::new("dock.header.curved", |_| {
    Style::new()
        .background(move || {
            let p = palette();
            if aureole::appearance() == aureole::Appearance::Dark {
                p.background.mix(Color::BLACK, 0.24)
            } else {
                p.fill
            }
        })
        .align(Align::Center)
        .clip(true)
});

/// 标题栏与面板内容区之间的 1px 分隔细线。
pub static HEADER_LINE: Part = Part::new("dock.header.line", |_| Style::new().background(tone(|p| p.line)));

/// 未选中的标签项（水平留白与间距由标签栏按形态与关闭按钮几何推导，避免覆盖等距留白）。
pub static TAB: Part = Part::new("dock.tab", |m: &Metrics| {
    Style::new()
        .align(Align::Center)
        .font_size((m.font_size - 1.0).max(11.0))
        .color(tone(|p| p.muted))
        .hovered(|s| s.background(tone(|p| p.fill)).color(tone(|p| p.text)))
});

/// 连接式（`TabStyle::Attached`）当前前景标签项：与面板内容同色连成一体。
pub static TAB_ACTIVE: Part = Part::new("dock.tab.active", |m: &Metrics| {
    Style::new()
        .align(Align::Center)
        .font_size((m.font_size - 1.0).max(11.0))
        .font_weight(500.0)
        .background(tone(|p| p.background))
        .color(tone(|p| p.text))
});

/// 胶囊浮片式（`TabStyle::Pill`）当前前景标签项：柔和圆角底块，轻盈通透。
pub static TAB_PILL_ACTIVE: Part = Part::new("dock.tab.pill.active", |m: &Metrics| {
    Style::new()
        .align(Align::Center)
        .font_size((m.font_size - 1.0).max(11.0))
        .font_weight(500.0)
        .background(tone(|p| p.fill))
        .color(tone(|p| p.text))
});

/// 极简下划线式（`TabStyle::Underline`）当前前景标签项：无框透明底，靠下划线与文字层级凸显。
pub static TAB_UNDERLINE_ACTIVE: Part = Part::new("dock.tab.underline.active", |m: &Metrics| {
    Style::new()
        .align(Align::Center)
        .font_size((m.font_size - 1.0).max(11.0))
        .font_weight(500.0)
        .color(tone(|p| p.text))
});

/// 弧角曲面式（`TabStyle::Curved`）未选中的标签项：透明底色，悬停底块由独立内缩圆角浮片绘制，不贴边不粘连。
pub static TAB_CURVED: Part = Part::new("dock.tab.curved", |m: &Metrics| {
    Style::new()
        .align(Align::Center)
        .font_size((m.font_size - 1.0).max(11.0))
        .color(tone(|p| p.muted))
        .hovered(|s| s.color(tone(|p| p.text)))
});

/// 弧角曲面式（`TabStyle::Curved`）未选中标签悬停时浮现的微亮弧角底色（同时提供背景与耳翼填充色，亮度介于底槽与活动标签之间）。
pub static TAB_CURVED_HOVER: Part = Part::new("dock.tab.curved.hover", |_| {
    let hover_color = || {
        let p = palette();
        let slot = if aureole::appearance() == aureole::Appearance::Dark {
            p.background.mix(Color::BLACK, 0.24)
        } else {
            p.fill
        };
        slot.mix(p.background, 0.5)
    };
    Style::new().background(hover_color).color(hover_color)
});

/// 弧角曲面式（`TabStyle::Curved`）当前前景标签项：与面板卡片同色无缝融合，外侧凸圆角、内容侧外翻凹弧角。
pub static TAB_CURVED_ACTIVE: Part = Part::new("dock.tab.curved.active", |m: &Metrics| {
    Style::new()
        .align(Align::Center)
        .font_size((m.font_size - 1.0).max(11.0))
        .font_weight(500.0)
        .background(tone(|p| p.background))
        .color(tone(|p| p.text))
});

/// 弧角曲面式（`TabStyle::Curved`）活动标签外翻凹弧角耳翼颜色（需与 [`TAB_CURVED_ACTIVE`] 背景色一致）。
pub static TAB_CURVED_EAR: Part = Part::new("dock.tab.curved.ear", |_| Style::new().color(tone(|p| p.background)));

/// 选中标签的强调指示条（活动组用强调色，非活动组用淡边框色）。
pub static TAB_INDICATOR: Part = Part::new("dock.tab.indicator", |_| {
    Style::new().background(tone(|p| p.border)).selected(|s| s.background(tone(|p| p.accent)))
}).unstyled(|s, _| s.background(tone(|p| p.muted)).selected(|s| s.background(tone(|p| p.text))));

/// 连接式 / 弧角式标签之间的细分隔线（横向标签栏为竖线，竖向标签栏为横线）。
pub static TAB_DIVIDER: Part = Part::new("dock.tab.divider", |_| Style::new().height(14).background(tone(|p| p.line)));

/// 响应式读取当前主题尺寸度量（切换外观或圆角时自动重新求值）。
pub(crate) fn reactive_metrics() -> Metrics {
    let _ = aureole::theme::theme();
    aureole::theme::metrics()
}

/// 推导浮岛面板组卡片在当前主题下的自动圆角：直接采用 `metrics.panel_radius`（`None=0 / Small=8 / Medium=10 / Large=12 / Pill=16`），
/// 与距卡片边缘内缩 `4px` 的胶囊标签（`radius = 0 / 4 / 6 / 8 / 13`）天然构成同心圆弧。
pub(crate) fn theme_group_radius(m: &Metrics) -> f32 {
    m.panel_radius.max(0.0)
}

/// 按当前控件弧度比例缩放圆角：关闭圆角（`m.radius <= 0`）保持 `0`，有圆角时按高度等比缩放且档位清晰，胶囊风格贴合半高。
pub(crate) fn scaled_radius(m: &Metrics, height: f32) -> f32 {
    if m.radius <= 0.0 || height <= 0.0 || m.control_height <= 0.0 {
        return 0.0;
    }
    (m.radius * height / m.control_height).clamp(0.0, height * 0.5)
}

/// 推导标签关闭按钮尺寸（随密度三档缩放并保持偶数：16 / 18 / 20）。
pub(crate) fn tab_close_size(m: &Metrics) -> f32 {
    ((m.control_height * 0.6) * 0.5).round().clamp(8.0, 11.0) * 2.0
}

/// 推导组标题栏右侧操作按钮尺寸（随密度三档缩放：18 / 22 / 26）。
pub(crate) fn action_button_size(m: &Metrics) -> f32 {
    (m.control_height - 8.0).clamp(18.0, 26.0)
}

/// 推导胶囊标签圆角：直接使用 `metrics.radius` 并钳制不超过半高，与浮岛面板外框 `panel_radius = radius + 4` 保持严格光学同心。
pub(crate) fn pill_tab_radius(m: &Metrics, pill_height: f32) -> f32 {
    if m.radius <= 0.0 || pill_height <= 0.0 {
        return 0.0;
    }
    m.radius.clamp(0.0, pill_height * 0.5)
}

/// 推导弧角标签（`TabStyle::Curved`）的外侧凸圆角与内容侧外翻凹弧角半径 `(outer_radius, ear_radius)`。
pub(crate) fn curved_tab_radii(m: &Metrics, tab_extent: f32) -> (f32, f32) {
    if m.radius <= 0.0 || tab_extent <= 0.0 {
        return (0.0, 0.0);
    }
    let ratio = if m.control_height > 0.0 { (m.radius / m.control_height).clamp(0.0, 0.5) } else { 0.2 };
    let outer = (5.0 + ratio * 16.0).round().clamp(6.0, (tab_extent * 0.36).min(10.0));
    let ear = (outer - 1.0).clamp(5.0, 8.0).min(outer);
    (outer, ear)
}

/// 标签上的关闭按钮（尺寸与圆角弧度随主题度量联动）。
pub static TAB_CLOSE: Part = Part::new("dock.tab.close", |m: &Metrics| {
    let size = tab_close_size(m);
    let r = scaled_radius(m, size);
    Style::new()
        .size(size, size)
        .radius(r)
        .align(Align::Center)
        .justify(Justify::Center)
        .color(tone(|p| p.muted))
        .hovered(|s| s.background(tone(|p| p.fill)).color(tone(|p| p.text)))
        .pressed(|s| s.background(tone(|p| p.fill_pressed)).color(tone(|p| p.text)))
});

/// 组标题栏右侧的操作按钮（更多标签、最大化/还原、浮动/停靠；尺寸与圆角弧度随主题度量联动）。
pub static ACTION_BUTTON: Part = Part::new("dock.action", |m: &Metrics| {
    let size = action_button_size(m);
    let r = scaled_radius(m, size);
    Style::new()
        .size(size, size)
        .radius(r)
        .align(Align::Center)
        .justify(Justify::Center)
        .color(tone(|p| p.muted))
        .hovered(|s| s.background(tone(|p| p.fill)).color(tone(|p| p.text)))
        .pressed(|s| s.background(tone(|p| p.fill_pressed)).color(tone(|p| p.text)))
});

/// 相邻网格组之间的分隔线（悬停或拖动时亮起强调色）。
pub static SASH: Part = Part::new("dock.sash", |_| {
    Style::new()
        .background(tone(|p| p.line))
        .hovered(|s| s.background(tone(|p| p.accent)))
        .selected(|s| s.background(tone(|p| p.accent)))
}).unstyled(|s, _| s.background(tone(|p| p.line)).hovered(|s| s.background(tone(|p| p.muted))).selected(|s| s.background(tone(|p| p.text))));

/// 浮动窗口外框：默认无边框、仅以圆角和柔和悬浮阴影与主网格区分层次；
/// 若需显式描边，可在 [`FloatingOptions::bordered`](crate::FloatingOptions::bordered) 中开启并由 [`FLOATING_BORDER`] 控制颜色。
pub static FLOATING: Part = Part::new("dock.floating", |m: &Metrics| {
    let idle = [
        Shadow::new(0.0, 2.0, 8.0, Color::rgba(0, 0, 0, 0.09)),
        Shadow::new(0.0, 12.0, 32.0, Color::rgba(0, 0, 0, 0.18)),
    ];
    let active = [
        Shadow::new(0.0, 4.0, 12.0, Color::rgba(0, 0, 0, 0.14)),
        Shadow::new(0.0, 18.0, 44.0, Color::rgba(0, 0, 0, 0.26)),
    ];
    Style::new()
        .radius(m.panel_radius)
        .background(tone(|p| p.surface))
        .shadow(idle)
        .clip(true)
        .selected(move |s| s.shadow(active))
}).unstyled(|s, _| s.background(tone(|p| p.surface)));

/// 浮动窗口开启外边框（`floating.bordered = true`）时叠加的描边样式。
pub static FLOATING_BORDER: Part = Part::new("dock.floating.border", |_| {
    Style::new().border_color(tone(|p| p.border)).selected(|s| s.border_color(tone(|p| p.accent)))
});

/// 面板内容承载槽（底色由所属组外框或浮动窗口提供，自身透明以免遮挡浮动窗口的圆角边框）。
pub static CONTENT: Part = Part::new("dock.content", |_| Style::new().clip(true));

/// 拖放目标区域的通透半透明高亮预览框（绝不实心遮挡底层内容）。
pub static DROP_PREVIEW: Part = Part::new("dock.drop.preview", |m: &Metrics| {
    Style::new()
        .radius(m.radius)
        .background(tone(|p| p.accent.with_alpha(0.15)))
        .border(1.5, tone(|p| p.accent.with_alpha(0.75)))
}).unstyled(|s, _| s.border(1.0, tone(|p| p.text)));

/// 拖入标签栏时的 2px 插入指示线（横向标签栏为竖线，竖向标签栏为横线）。
pub static DROP_MARKER: Part = Part::new("dock.drop.marker", |_| Style::new().radius(1).background(tone(|p| p.accent))).unstyled(|s, _| s.background(tone(|p| p.text)));

/// 拖动标签/整组时跟随指针的浮标胶囊。
pub static GHOST: Part = Part::new("dock.ghost", |m: &Metrics| {
    let shadow = m.overlay_shadow;
    Style::new()
        .padding_x(10)
        .padding_y(6)
        .radius(m.radius)
        .background(tone(|p| p.surface))
        .border(1, tone(|p| p.accent))
        .color(tone(|p| p.text))
        .font_size((m.font_size - 1.0).max(11.0))
        .font_weight(500.0)
        .shadow(shadow)
}).unstyled(|s, _| s.background(tone(|p| p.surface)).color(tone(|p| p.text)));
