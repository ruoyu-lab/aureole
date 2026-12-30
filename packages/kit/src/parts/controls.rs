//! 文本、按钮、工具栏、搜索、表单与快捷键相关部位：`text`、`button`、`icon_button`、`toolbar`、`search`、`field`、`shortcut`。

use aureole::prelude::*;
use aureole::theme::{Metrics, Part, tone};

use super::{inner_radius, lerp, scaled_radius, words};

/// 文字角色（[`crate::title`]、[`crate::heading`]、[`crate::body`]、[`crate::muted`]、[`crate::caption`]）
pub mod text {
    use super::*;

    /// 标题：页面、窗口里最大的字
    pub static TITLE: Part = Part::new("kit.text.title", |m| words(lerp(m, 20.0, 24.0), 650.0).color(tone(|p| p.text)));
    /// 小标题：一段内容的标题
    pub static HEADING: Part = Part::new("kit.text.heading", |m| words(lerp(m, 14.0, 16.0), 600.0).color(tone(|p| p.text)));
    /// 正文
    pub static BODY: Part = Part::new("kit.text.body", |m| words(m.font_size, 400.0).color(tone(|p| p.text)).line_height(1.6));
    /// 次要文字：说明、补充
    pub static MUTED: Part = Part::new("kit.text.muted", |m| words(m.font_size, 400.0).color(tone(|p| p.muted)));
    /// 说明：最小的字，日期、版权这类
    pub static CAPTION: Part = Part::new("kit.text.caption", |m| words(m.small_font_size, 400.0).color(tone(|p| p.placeholder)));
}

/// 按钮的变体（[`crate::ButtonVariant`]），叠在基础控件的按钮（`aureole::parts::button::ROOT`）上面
pub mod button {
    use super::*;

    /// 主要：强调色实底
    pub static PRIMARY: Part = Part::new("kit.button.primary", |_| {
        Style::new()
            .background(tone(|p| p.accent))
            .color(tone(|p| p.on_accent))
            .border_color(Color::TRANSPARENT)
            .hovered(|s| s.background(tone(|p| p.accent_hover)).border_color(Color::TRANSPARENT))
            .pressed(|s| s.background(tone(|p| p.accent_pressed)).border_color(Color::TRANSPARENT))
    });
    /// 危险：危险色淡底、危险色的字（删除、退出这类入口）
    pub static DANGER: Part = Part::new("kit.button.danger", |_| {
        Style::new()
            .background(tone(|p| p.danger_soft))
            .border_color(Color::TRANSPARENT)
            .color(tone(|p| p.danger))
            .hovered(|s| s.background(tone(|p| p.danger_soft)).border_color(tone(|p| p.danger)))
            .pressed(|s| s.background(tone(|p| p.danger_soft)).border_color(tone(|p| p.danger)))
    });
    /// 危险的主要：危险色实底（对话框里确认删除）
    pub static DANGER_PRIMARY: Part = Part::new("kit.button.danger_primary", |_| {
        Style::new()
            .background(tone(|p| p.danger))
            .color(tone(|p| p.on_danger))
            .border_color(Color::TRANSPARENT)
            .hovered(|s| s.background(tone(|p| p.danger_hover)).border_color(Color::TRANSPARENT))
            .pressed(|s| s.background(tone(|p| p.danger_pressed)).border_color(Color::TRANSPARENT))
    });
}

/// 只有图标的按钮（[`crate::icon_button`]）
pub mod icon_button {
    use super::*;

    /// 小一号的按钮多大：标题栏里的、收起侧栏的；小和适中保持 26，大号同步放大到 28
    pub(crate) fn small_size(m: &Metrics) -> f32 {
        if m.control_height > 30.0 { (26.0 + (m.control_height - 30.0) * 0.5).min(30.0) } else { 26.0 }
    }

    /// 里面的图标多大：和按钮一起保持四周 5 像素留白（小、适中 16，大号 18）
    pub(crate) fn small_icon(m: &Metrics) -> f32 {
        small_size(m) - 10.0
    }

    /// 小一号的圆角：和普通的同样的弯度
    pub(crate) fn small_radius(m: &Metrics) -> f32 {
        m.radius * small_size(m) / m.control_height
    }

    /// 方的，没有底和描边，悬停、按下时铺中性的底
    pub static ROOT: Part = Part::new("kit.icon_button", |m| {
        let faded = m.disabled_opacity;
        Style::new()
            .size(m.control_height, m.control_height)
            .shrink(0)
            .radius(m.radius)
            .align(Align::Center)
            .justify(Justify::Center)
            .color(tone(|p| p.muted))
            .hovered(|s| s.background(tone(|p| p.fill)).color(tone(|p| p.text)))
            .pressed(|s| s.background(tone(|p| p.fill_pressed)).color(tone(|p| p.text)))
            .disabled(|s| s.opacity(faded))
    });
    /// 小一号的（标题栏里自动是它），叠在上面
    pub static COMPACT: Part = Part::new("kit.icon_button.compact", |m| {
        let size = small_size(m);
        Style::new().size(size, size).radius(small_radius(m))
    });
    /// 小一号里的图标：随整体大小与收起按钮保持统一尺寸
    pub static COMPACT_ICON: Part = Part::new("kit.icon_button.compact_icon", |m| {
        let icon = small_icon(m);
        Style::new().size(icon, icon)
    });
    /// 能开能关的（[`crate::icon_toggle`]），叠在上面：开着是勾选状态
    pub static TOGGLE: Part = Part::new("kit.icon_button.toggle", |_| {
        Style::new().checked(|s| {
            s.background(tone(|p| p.accent_soft))
                .color(tone(|p| p.accent_text))
                .hovered(|s| s.background(tone(|p| p.accent_soft_pressed)).color(tone(|p| p.accent_text)))
                .pressed(|s| s.background(tone(|p| p.accent_soft_pressed)).color(tone(|p| p.accent_text)))
        })
    }).unstyled(|s, _| s.checked(|s| s.background(tone(|p| p.fill_pressed))));
}

/// 工具栏（[`crate::toolbar`]）
pub mod toolbar {
    use super::*;

    /// 一排，间距小
    pub static ROOT: Part = Part::new("kit.toolbar", |_| Style::new().gap(4).align(Align::Center).min_width(0));
    /// 分组的竖线
    pub static SEPARATOR: Part = Part::new("kit.toolbar.separator", |m| Style::new().width(1).height(m.control_height * 0.6).shrink(0).margin_left(4).margin_right(4).background(tone(|p| p.line)));
}

/// 搜索框（[`crate::search_field`]）
pub mod search {
    use super::*;

    /// 清除按钮到外框相邻边（上、下、右）的等距留白（边框向内绘制不占布局空间）
    fn clear_inset(m: &Metrics) -> f32 {
        lerp(m, 3.0, 5.0).round()
    }

    /// 清除按钮边长：由 `control_height - 2 * clear_inset` 几何推导，确保四边像素对齐且上/右/下严格等距
    fn clear_size(m: &Metrics) -> f32 {
        (m.control_height - 2.0 * clear_inset(m)).max(16.0)
    }

    /// 外框：以输入框的框为底，里面的字有焦点时描边换成强调色；左放大镜与右清除键各自满足上/侧/下等距
    pub static ROOT: Part = Part::new("kit.search", |m| {
        let icon_inset = ((m.control_height - 14.0) * 0.5).max(6.0);
        aureole::theme::FIELD
            .style()
            .height(m.control_height)
            .width(lerp(m, 216.0, 264.0))
            .padding_left(icon_inset)
            .padding_right(clear_inset(m))
            .gap(6)
            .align(Align::Center)
            .focused(|s| s.border_color(tone(|p| p.accent)))
    });
    /// 放大镜
    pub static ICON: Part = Part::new("kit.search.icon", |_| Style::new().shrink(0).color(tone(|p| p.placeholder)));
    /// 里面的字：没有自己的底和描边，外框向内描边不占布局空间，高度与外框 `control_height` 一致
    pub static INPUT: Part = Part::new("kit.search.input", |m| {
        Style::new()
            .grow(1)
            .min_width(0)
            .width(Length::Auto)
            .height(m.control_height)
            .padding_x(0)
            .radius(0)
            .background(Color::TRANSPARENT)
            .border(0, Color::TRANSPARENT)
            .focused(|s| s.background(Color::TRANSPARENT).border_color(Color::TRANSPARENT))
            .hovered(|s| s.background(Color::TRANSPARENT).border_color(Color::TRANSPARENT))
    });
    /// 清除按钮（尺寸与同心圆角按外框度量和留白几何推导）
    pub static CLEAR: Part = Part::new("kit.search.clear", |m| {
        let inset = clear_inset(m);
        let size = clear_size(m);
        Style::new()
            .size(size, size)
            .shrink(0)
            .radius(inner_radius(m.radius, inset, size))
            .align(Align::Center)
            .justify(Justify::Center)
            .color(tone(|p| p.muted))
            .hovered(|s| s.background(tone(|p| p.fill_pressed)))
    });
}

/// 表单的一项（[`crate::field`]）
pub mod field {
    use super::*;

    /// 一项：名字、控件、说明竖着排
    pub static ROOT: Part = Part::new("kit.field", |_| Style::new().gap(6).width(pct(100)).max_width(420).align(Align::Start));
    /// 名字这一行
    pub static TITLE: Part = Part::new("kit.field.title", |_| Style::new().gap(4).align(Align::Center));
    /// 名字
    pub static LABEL: Part = Part::new("kit.field.label", |m| words(m.font_size, 500.0).color(tone(|p| p.text)));
    /// 必填的星号
    pub static REQUIRED: Part = Part::new("kit.field.required", |m| words(m.font_size, 500.0).color(tone(|p| p.danger)));
    /// 占满一行的控件，叠在控件自己的样子上；有错时是选中状态：描边换成危险色
    pub static CONTROL: Part = Part::new("kit.field.control", |_| {
        Style::new().width(pct(100)).selected(|s| {
            s.border_color(tone(|p| p.danger)).hovered(|s| s.border_color(tone(|p| p.danger))).focused(|s| s.border_color(tone(|p| p.danger)))
        })
    });
    /// 下面的说明；有错时是选中状态：说哪里错，危险色
    pub static HINT: Part = Part::new("kit.field.hint", |m| words(m.small_font_size, 400.0).color(tone(|p| p.muted)).selected(|s| s.color(tone(|p| p.danger))));
}

/// 快捷键胶囊与录入框（[`crate::kbd`]、[`crate::shortcut_field`]）
pub mod shortcut {
    use super::*;

    /// 单个按键帽的高度（取偶数，配合标准控件高度让上下留白严格对称）
    fn cap_height(m: &Metrics) -> f32 {
        (lerp(m, 20.0, 24.0) * 0.5).round() * 2.0
    }

    /// 录入框四边等距内边距（边框向内画不占布局空间，直接按 `(控件高 - 按键帽高) / 2` 计算，让四边留白完全一致）
    fn inset(m: &Metrics) -> f32 {
        ((m.control_height - cap_height(m)) * 0.5).max(2.0)
    }

    /// 快捷键录入框外框（宽度随内容自动伸缩，四边留白一致，录入中进入 `selected` 状态高亮描边）
    pub static ROOT: Part = Part::new("kit.shortcut", |m| {
        let faded = m.disabled_opacity;
        aureole::theme::FIELD
            .style()
            .width(aureole::max_content())
            .min_width(m.control_height)
            .max_width(pct(100))
            .height(m.control_height)
            .padding(inset(m))
            .align(Align::Center)
            .justify(Justify::Center)
            .shrink(0)
            .hovered(|s| s.border_color(tone(|p| p.border_hover)))
            .selected(|s| s.border_color(tone(|p| p.accent)).background(tone(|p| p.accent_soft)))
            .disabled(|s| s.opacity(faded))
    }).unstyled(crate::parts::selection);
    /// 单个按键帽胶囊（`⌘`、`⇧`、`Ctrl`、`K`；圆角按当前主题控件弧度等比缩放，小/中/大/胶囊档位清晰统一）
    pub static CAP: Part = Part::new("kit.shortcut.cap", |m| {
        let h = cap_height(m);
        Style::new()
            .min_width(h)
            .height(h)
            .padding_x(5)
            .radius(scaled_radius(m, h))
            .align(Align::Center)
            .justify(Justify::Center)
            .shrink(0)
            .background(tone(|p| p.fill))
            .border(1, tone(|p| p.border))
            .color(tone(|p| p.text))
            .font_size(m.small_font_size)
            .font_weight(500.0)
    });
    /// Windows / Linux 按键帽之间的 `+`
    pub static SEP: Part = Part::new("kit.shortcut.sep", |m| words(m.small_font_size, 400.0).color(tone(|p| p.placeholder)));
    /// 未设置快捷键时的占位文字
    pub static PLACEHOLDER: Part = Part::new("kit.shortcut.placeholder", |m| words(m.small_font_size, 400.0).color(tone(|p| p.placeholder)).padding_x(4).max_lines(1));
    /// 正在等待按下组合键时的提示文字
    pub static RECORDING: Part = Part::new("kit.shortcut.recording", |m| words(m.small_font_size, 500.0).color(tone(|p| p.accent_text)).padding_x(4).max_lines(1));
}

/// 可搜索下拉组合框与多选下拉（[`crate::combobox`]、[`crate::multi_select`]）
pub mod combobox {
    use super::*;

    /// 多选胶囊高度（取偶数，使上下留白严格对称）
    pub(crate) fn chip_height(m: &Metrics) -> f32 {
        (lerp(m, 20.0, 24.0) * 0.5).round() * 2.0
    }

    /// 外框内边距（使胶囊与外框四边严格等距）
    pub(crate) fn chip_inset(m: &Metrics) -> f32 {
        ((m.control_height - chip_height(m)) * 0.5).max(2.0)
    }

    /// 弹窗内单条选项高度（与虚拟列表槽位保持一致）
    pub(crate) fn option_height(m: &Metrics) -> f32 {
        m.control_height
    }

    /// 弹窗最小宽度（由度量推导，防弹出或搜索结果切换时宽度抖动）
    pub(crate) fn popup_min_width(m: &Metrics) -> f32 {
        (m.control_height * 6.5).round()
    }

    /// 单选与多选外框共用的右侧水平内边距（确保右侧清除键与下拉箭头像素严格对齐）
    pub(crate) fn field_pad_x(m: &Metrics) -> f32 {
        lerp(m, 8.0, 10.0).round()
    }

    /// 触发外框：以基础输入框为底，打开/聚焦时高亮描边，保留度量最小底宽防止切换值时抖动
    pub static ROOT: Part = Part::new("kit.combobox", |m| {
        let faded = m.disabled_opacity;
        let pad_x = field_pad_x(m);
        aureole::theme::FIELD
            .style()
            .min_width((m.control_height * 6.0).round())
            .min_height(m.control_height)
            .padding_x(pad_x)
            .gap(6)
            .align(Align::Center)
            .hovered(|s| s.border_color(tone(|p| p.border_hover)))
            .focused(|s| s.border_color(tone(|p| p.accent)))
            .selected(|s| s.border_color(tone(|p| p.accent)))
            .disabled(|s| s.opacity(faded))
    });
    /// 多选触发外框：左/上/下内边距与胶囊高度严格等距，右侧内边距与间距同 [`ROOT`] 保持清除键和下拉箭头严格垂直对齐
    pub static MULTI_ROOT: Part = Part::new("kit.combobox.multi", |m| {
        let faded = m.disabled_opacity;
        let inset = chip_inset(m);
        let pad_x = field_pad_x(m);
        aureole::theme::FIELD
            .style()
            .min_width((m.control_height * 7.0).round())
            .min_height(m.control_height)
            .padding_top(inset)
            .padding_bottom(inset)
            .padding_left(inset)
            .padding_right(pad_x)
            .gap(6)
            .align(Align::Center)
            .hovered(|s| s.border_color(tone(|p| p.border_hover)))
            .focused(|s| s.border_color(tone(|p| p.accent)))
            .selected(|s| s.border_color(tone(|p| p.accent)))
            .disabled(|s| s.opacity(faded))
    });
    /// 选中文字
    pub static VALUE: Part = Part::new("kit.combobox.value", |m| words(m.font_size, 400.0).color(tone(|p| p.text)).grow(1).min_width(0).max_lines(1));
    /// 未选中时的占位提示文字
    pub static PLACEHOLDER: Part = Part::new("kit.combobox.placeholder", |m| words(m.font_size, 400.0).color(tone(|p| p.placeholder)).grow(1).min_width(0).max_lines(1));
    /// 右侧下拉箭头
    pub static ARROW: Part = Part::new("kit.combobox.arrow", |_| Style::new().size(14, 14).shrink(0).align(Align::Center).justify(Justify::Center).color(tone(|p| p.muted)));
    /// 右侧一键清除按钮
    pub static CLEAR: Part = Part::new("kit.combobox.clear", |m| {
        let size = chip_height(m);
        Style::new()
            .size(size, size)
            .shrink(0)
            .radius(scaled_radius(m, size))
            .align(Align::Center)
            .justify(Justify::Center)
            .color(tone(|p| p.muted))
            .hovered(|s| s.background(tone(|p| p.fill_pressed)).color(tone(|p| p.text)))
    });
    /// 多选已选胶囊（圆角按当前主题弧度等比缩放，右侧留白与移除按钮上下留白等距）
    pub static CHIP: Part = Part::new("kit.combobox.chip", |m| {
        let h = chip_height(m);
        let size = (h - 4.0).max(14.0);
        let right_pad = ((h - size) * 0.5).max(2.0);
        Style::new()
            .height(h)
            .padding_left(7)
            .padding_right(right_pad)
            .gap(3)
            .shrink(0)
            .radius(scaled_radius(m, h))
            .align(Align::Center)
            .background(tone(|p| p.fill))
            .color(tone(|p| p.text))
            .font_size(m.small_font_size)
    });
    /// 多选胶囊内的移除按钮（圆角按当前主题弧度等比缩放：锐角为方、小/中/大层次清晰、胶囊风格为圆）
    pub static CHIP_REMOVE: Part = Part::new("kit.combobox.chip_remove", |m| {
        let size = (chip_height(m) - 4.0).max(14.0);
        Style::new()
            .size(size, size)
            .shrink(0)
            .radius(scaled_radius(m, size))
            .align(Align::Center)
            .justify(Justify::Center)
            .color(tone(|p| p.muted))
            .hovered(|s| s.background(tone(|p| p.fill_pressed)).color(tone(|p| p.text)))
    });
    /// 弹出面板卡片
    pub static POPUP: Part = Part::new("kit.combobox.popup", |m| {
        Style::new()
            .min_width(popup_min_width(m))
            .padding(4)
            .gap(4)
            .radius(m.panel_radius)
            .background(tone(|p| p.surface))
            .border(1, tone(|p| p.line))
            .shadow(m.overlay_shadow)
            .color(tone(|p| p.text))
            .font_size(m.font_size)
    }).unstyled(crate::parts::overlay_surface);
    /// 弹窗顶部的搜索栏
    pub static SEARCH: Part = Part::new("kit.combobox.search", |m| {
        let h = m.control_height;
        Style::new()
            .height(h)
            .padding_x(8)
            .gap(6)
            .align(Align::Center)
            .radius(inner_radius(m.panel_radius, 4.0, h))
            .background(tone(|p| p.fill))
    });
    /// 弹窗内的一条选项（`focused` 表示键盘/悬停高亮，`selected` 表示已选）
    pub static OPTION: Part = Part::new("kit.combobox.option", |m| {
        let faded = m.disabled_opacity;
        let h = option_height(m);
        Style::new()
            .height(h)
            .padding_x(8)
            .gap(8)
            .radius(inner_radius(m.panel_radius, 4.0, h))
            .align(Align::Center)
            .color(tone(|p| p.text))
            .font_size(m.font_size)
            .hovered(|s| s.background(tone(|p| p.fill)))
            .focused(|s| s.background(tone(|p| p.fill)))
            .selected(|s| s.color(tone(|p| p.accent_text)).font_weight(500.0))
            .disabled(|s| s.opacity(faded).background(Color::TRANSPARENT))
    });
    /// 选项右侧对勾图标槽
    pub static CHECK: Part = Part::new("kit.combobox.check", |_| Style::new().size(14, 14).shrink(0).align(Align::Center).justify(Justify::Center).color(tone(|p| p.accent_text)));
    /// 搜索无匹配结果时的提示文字
    pub static EMPTY: Part = Part::new("kit.combobox.empty", |m| words(m.small_font_size, 400.0).color(tone(|p| p.muted)).padding_x(10).padding_y(14).text_align(TextAlign::Center));
}

/// 标签输入框（[`crate::tag_input`]）
pub mod tag_input {
    use super::*;

    fn chip_height(m: &Metrics) -> f32 {
        combobox::chip_height(m)
    }

    fn inset(m: &Metrics) -> f32 {
        combobox::chip_inset(m)
    }

    /// 外框：以输入框为底，四边留白与标签高度严格等距，标签多时自动换行
    pub static ROOT: Part = Part::new("kit.tag_input", |m| {
        let faded = m.disabled_opacity;
        let pad = inset(m);
        aureole::theme::FIELD
            .style()
            .min_width((m.control_height * 7.0).round())
            .min_height(m.control_height)
            .padding(pad)
            .gap(pad)
            .align(Align::Center)
            .hovered(|s| s.border_color(tone(|p| p.border_hover)))
            .focused(|s| s.border_color(tone(|p| p.accent)))
            .disabled(|s| s.opacity(faded))
    });
    /// 单个标签胶囊（圆角按当前主题弧度等比缩放，右侧留白与移除按钮上下留白等距）
    pub static TAG: Part = Part::new("kit.tag_input.tag", |m| {
        let h = chip_height(m);
        let size = (h - 4.0).max(14.0);
        let right_pad = ((h - size) * 0.5).max(2.0);
        Style::new()
            .height(h)
            .padding_left(7)
            .padding_right(right_pad)
            .gap(3)
            .shrink(0)
            .radius(scaled_radius(m, h))
            .align(Align::Center)
            .background(tone(|p| p.fill))
            .color(tone(|p| p.text))
            .font_size(m.small_font_size)
    });
    /// 标签文字
    pub static TAG_LABEL: Part = Part::new("kit.tag_input.tag_label", |m| words(m.small_font_size, 400.0).color(tone(|p| p.text)).max_lines(1));
    /// 标签上的移除按钮（圆角按当前主题弧度等比缩放：锐角为方、小/中/大层次清晰、胶囊风格为圆）
    pub static TAG_REMOVE: Part = Part::new("kit.tag_input.tag_remove", |m| {
        let size = (chip_height(m) - 4.0).max(14.0);
        Style::new()
            .size(size, size)
            .shrink(0)
            .radius(scaled_radius(m, size))
            .align(Align::Center)
            .justify(Justify::Center)
            .color(tone(|p| p.muted))
            .hovered(|s| s.background(tone(|p| p.fill_pressed)).color(tone(|p| p.text)))
    });
    /// 框内行内输入框：无独立边框与底色，与标签胶囊同高对齐
    pub static INPUT: Part = Part::new("kit.tag_input.input", |m| {
        Style::new()
            .grow(1)
            .min_width(88)
            .width(Length::Auto)
            .height(chip_height(m))
            .padding_x(4)
            .radius(0)
            .background(Color::TRANSPARENT)
            .border(0, Color::TRANSPARENT)
            .font_size(m.font_size)
            .focused(|s| s.background(Color::TRANSPARENT).border_color(Color::TRANSPARENT))
            .hovered(|s| s.background(Color::TRANSPARENT).border_color(Color::TRANSPARENT))
    });
}
