//! 可交互图例组件：支持点击开关系列显隐与悬停高亮联动（Emphasis / Blur）。

use aureole::prelude::*;
use aureole::{Cursor, Role, State, States};

use crate::parts;

/// 图例在图表容器中的摆放位置。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LegendPosition {
    /// 放在画布上方（默认，适合多数卡片与仪表盘）。
    #[default]
    Top,
    /// 放在画布下方。
    Bottom,
    /// 隐藏图例。
    None,
}

/// 单个图例项的渲染描述。
#[derive(Clone, Debug, PartialEq)]
pub struct LegendEntry {
    /// 对应系列或切片索引。
    pub index: usize,
    /// 展示名称。
    pub name: String,
    /// 标识色块颜色。
    pub color: Color,
    /// 当前是否处于显示状态。
    pub visible: bool,
}

/// 构建交互式图例栏：点击触发 `on_toggle(index)`，悬停触发 `on_hover(Some(index)) / on_hover(None)`。
pub fn build_legend(
    entries: impl Fn() -> Vec<LegendEntry> + 'static,
    legend_style: Style,
    item_style: Style,
    on_toggle: impl Fn(usize) + Clone + 'static,
    on_hover: impl Fn(Option<usize>) + Clone + 'static,
) -> Element {
    row()
        .name("charts:legend")
        .style(&parts::LEGEND.style())
        .style(&legend_style)
        .accessibility_role(Role::Group)
        .accessibility_name("图表图例")
        .each(
            entries,
            |e| (e.index, e.name.clone(), e.color.0, e.visible),
            move |entry| {
                let idx = entry.index;
                let toggle = on_toggle.clone();
                let hover = on_hover.clone();
                let states = States::new().when(State::Disabled, !entry.visible);
                let dot_radius = if parts::reactive_metrics().radius <= 0.0 { 0.0 } else { 4.0 };
                row()
                    .name(format!("charts:legend-item:{idx}"))
                    .style_with(&parts::LEGEND_ITEM.style(), &states)
                    .style_with(&item_style, &states)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .accessibility_role(Role::Button)
                    .accessibility_name(format!("{} {}", if entry.visible { "隐藏" } else { "显示" }, entry.name))
                    .on_click(move || toggle(idx))
                    .on_hover(move |inside| hover(if inside { Some(idx) } else { None }))
                    .child(rect().size(8, 8).radius(dot_radius).background(entry.color).shrink(0))
                    .child(text(entry.name).max_lines(1))
            },
        )
}
