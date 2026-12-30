//! 列表与树形数据展示相关部位：`list`、`empty`、`check_list`、`sortable`、`tree`。

use aureole::prelude::*;
use aureole::theme::{Metrics, Part, tone};

use super::{clamped_radius, lerp, words};

/// 列表（[`crate::list`]、[`crate::list_row`]）
pub mod list {
    use super::*;

    /// 装行的块：表面色，行之间一条细线
    pub static ROOT: Part = Part::new("kit.list", |m| Style::new().gap(1).radius(m.panel_radius).background(tone(|p| p.line)).clip(true));
    /// 一行：图标、标题和说明、右边的东西
    pub static ROW: Part = Part::new("kit.list.row", |m| {
        Style::new()
            .min_height(lerp(m, 44.0, 56.0))
            .padding_x(lerp(m, 12.0, 16.0))
            .padding_y(lerp(m, 8.0, 10.0))
            .gap(lerp(m, 10.0, 12.0))
            .align(Align::Center)
            .background(tone(|p| p.surface))
            .hovered(|s| s.background(tone(|p| p.fill)))
            .pressed(|s| s.background(tone(|p| p.fill_pressed)))
    });
    /// 左边的图标：强调色淡底的方块
    pub static LEADING: Part = Part::new("kit.list.leading", |m| {
        let s = lerp(m, 26.0, 32.0);
        Style::new().size(s, s).shrink(0).radius(clamped_radius(m.radius, s)).align(Align::Center).justify(Justify::Center).background(tone(|p| p.accent_soft)).color(tone(|p| p.accent_text))
    });
    /// 标题和说明
    pub static TEXTS: Part = Part::new("kit.list.texts", |_| Style::new().gap(1).grow(1).min_width(0));
    /// 标题
    pub static TITLE: Part = Part::new("kit.list.title", |m| words(m.font_size, 500.0).color(tone(|p| p.text)).max_lines(1));
    /// 说明
    pub static NOTE: Part = Part::new("kit.list.note", |m| words(m.small_font_size, 400.0).color(tone(|p| p.muted)).max_lines(1));
    /// 右边的东西
    pub static TRAILING: Part = Part::new("kit.list.trailing", |_| Style::new().gap(8).align(Align::Center).shrink(0).color(tone(|p| p.placeholder)));
}

/// 空状态（[`crate::empty`]）
pub mod empty {
    use super::*;

    /// 整块：表面色，内容居中
    pub static ROOT: Part = Part::new("kit.empty", |m| {
        Style::new().padding_x(lerp(m, 16.0, 20.0)).padding_y(lerp(m, 32.0, 44.0)).gap(6).align(Align::Center).radius(m.panel_radius).background(tone(|p| p.surface))
    });
    /// 图标：中性底的圆
    pub static ICON: Part = Part::new("kit.empty.icon", |m| {
        let s = lerp(m, 36.0, 44.0);
        Style::new().size(s, s).radius(s / 2.0).align(Align::Center).justify(Justify::Center).background(tone(|p| p.fill)).color(tone(|p| p.muted)).margin_bottom(6)
    });
    /// 标题
    pub static TITLE: Part = Part::new("kit.empty.title", |m| words(lerp(m, 13.0, 15.0), 600.0).color(tone(|p| p.text)));
    /// 说明
    pub static NOTE: Part = Part::new("kit.empty.note", |m| words(m.font_size - 1.0, 400.0).color(tone(|p| p.muted)).text_align(TextAlign::Center).max_width(320));
    /// 下面的按钮（`action`）
    pub static ACTION: Part = Part::new("kit.empty.action", |_| Style::new().margin_top(10));
}

/// 多选列表、批量动作（[`crate::check_list`]、[`crate::selection_bar`]），叠在列表的部位上面
pub mod check_list {
    use super::*;

    /// 装行的一块，行之间一条细线
    pub static ROWS: Part = Part::new("kit.check_list.rows", |_| Style::new().gap(1));
    /// 一行：选中时强调色的淡底，键盘走到时一圈强调色的描边
    pub static ROW: Part = Part::new("kit.check_list.row", |_| {
        Style::new().focused(|s| s.border(1, tone(|p| p.accent))).selected(|s| {
            s.background(tone(|p| p.accent_soft)).hovered(|s| s.background(tone(|p| p.accent_soft))).pressed(|s| s.background(tone(|p| p.accent_soft_pressed)))
        })
    });
    /// 勾选框外面能点的一块：比方框大一圈
    pub static CHECK: Part = Part::new("kit.check_list.check", |_| Style::new().size(32, 32).margin_left(-8).margin_right(-8).shrink(0).align(Align::Center).justify(Justify::Center));
    /// 总的勾选框那一行
    pub static HEADER: Part = Part::new("kit.check_list.header", |m| Style::new().min_height(lerp(m, 34.0, 40.0)).padding_x(lerp(m, 12.0, 16.0)).align(Align::Center).background(tone(|p| p.surface)));
    /// 批量动作左边的"已选 3 项"
    pub static COUNT: Part = Part::new("kit.check_list.count", |m| words(m.font_size, 500.0).color(tone(|p| p.text)).tabular_numbers(true).margin_right(6));
}

/// 能拖动排序的列表（[`crate::sortable`]），叠在列表的部位上面
pub mod sortable {
    use super::*;

    /// 装行的块：拖走一行时露出来的底
    pub static ROOT: Part = Part::new("kit.sortable", |m| Style::new().radius(m.panel_radius).background(tone(|p| p.line)).clip(true));
    /// 前面的六个点
    pub static GRIP: Part = Part::new("kit.sortable.grip", |_| Style::new().size(16, 16).margin_left(-4).shrink(0).color(tone(|p| p.placeholder)));
    /// 正在拖的一行：选中状态，浮层的投影
    pub static ROW: Part = Part::new("kit.sortable.row", |m: &Metrics| {
        let (radius, shadow) = (m.radius, m.overlay_shadow);
        Style::new().selected(|s| s.radius(radius).shadow(shadow).background(tone(|p| p.surface)).hovered(|s| s.background(tone(|p| p.surface))))
    }).unstyled(crate::parts::selection);
}

/// 树（[`crate::tree`]）
pub mod tree {
    use super::*;

    /// 每深一层的缩进量（按密度由 Metrics 推导：Small=16, Medium=18, Large=20）
    pub(crate) fn indent(m: &Metrics) -> f32 {
        lerp(m, 16.0, 20.0).round()
    }

    /// 整棵树
    pub static ROOT: Part = Part::new("kit.tree", |_| Style::new().gap(1));
    /// 和内容一样高时的一块（非撑满模式），叠在整棵树上面：表面色
    pub static BOX: Part = Part::new("kit.tree.box", |m| Style::new().padding(8).radius(m.panel_radius).background(tone(|p| p.surface)));
    /// 一行：选中时强调色的淡底，键盘走到时一圈强调色的描边。左边按第几层再缩进
    pub static ROW: Part = Part::new("kit.tree.row", |m| {
        Style::new()
            .height(m.control_height)
            .padding_x(8)
            .gap(6)
            .radius(clamped_radius(m.radius, m.control_height))
            .align(Align::Center)
            .color(tone(|p| p.text))
            .font_size(m.font_size)
            .hovered(|s| s.background(tone(|p| p.fill)))
            .focused(|s| s.border(1, tone(|p| p.accent)))
            .selected(|s| s.background(tone(|p| p.accent_soft)).hovered(|s| s.background(tone(|p| p.accent_soft))))
    }).unstyled(crate::parts::selection);
    /// 前面的箭头，展开时转下来；没有下级的这里空着
    pub static CHEVRON: Part = Part::new("kit.tree.chevron", |_| Style::new().size(16, 16).shrink(0).align(Align::Center).justify(Justify::Center).color(tone(|p| p.muted)));
    /// 图标
    pub static ICON: Part = Part::new("kit.tree.icon", |_| Style::new().shrink(0).color(tone(|p| p.muted)));
    /// 名字
    pub static LABEL: Part = Part::new("kit.tree.label", |_| Style::new().grow(1).min_width(0).max_lines(1));
    /// 右边的东西
    pub static TRAILING: Part = Part::new("kit.tree.trailing", |m| Style::new().gap(8).align(Align::Center).shrink(0).color(tone(|p| p.placeholder)).font_size(m.small_font_size));
    /// 下级正在加载时的一行
    pub static LOADING: Part = Part::new("kit.tree.loading", |m| Style::new().height(m.control_height).padding_x(8).gap(8).align(Align::Center).color(tone(|p| p.muted)).font_size(m.small_font_size));
}
