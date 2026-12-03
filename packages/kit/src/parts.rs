//! 组件包的部位：每个组件里的每一块一个 [`Part`]，和基础控件的部位（`aureole::parts`）一样，外观能改它们
//! （`Theme::part(&aureole_kit::parts::page::TITLE, |s| ..)`）。默认的样子按外观的尺寸建，颜色读调色板，
//! 所以换外观、换深浅、换强调色时组件跟着变。
//!
//! 一个组件一个模块；部位的名字以 `kit.` 开头。

use aureole::prelude::*;
use aureole::theme::{Metrics, Part, tone};

/// 文字的样子：字号、粗细、颜色
fn words(size: f32, weight: f32) -> Style {
    Style::new().font_size(size).font_weight(weight)
}

/// 文字角色（[`crate::title`]、[`crate::heading`]、[`crate::body`]、[`crate::muted`]、[`crate::caption`]）
pub mod text {
    use super::*;

    /// 标题：页面、窗口里最大的字
    pub static TITLE: Part = Part::new("kit.text.title", |_| words(24.0, 650.0).color(tone(|p| p.text)));
    /// 小标题：一段内容的标题
    pub static HEADING: Part = Part::new("kit.text.heading", |_| words(16.0, 600.0).color(tone(|p| p.text)));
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

/// 页面（[`crate::page`]）
pub mod page {
    use super::*;

    /// 整页：窗口底色，占满
    pub static ROOT: Part = Part::new("kit.page", |_| Style::new().grow(1).min_height(0).min_width(0).background(tone(|p| p.background)));
    /// 滚动的内容：四边的留白、块之间的间距
    pub static BODY: Part = Part::new("kit.page.body", |_| Style::new().padding_x(28).padding_y(22).gap(18));
    /// 页头：标题、说明、右上角的动作
    pub static HEADER: Part = Part::new("kit.page.header", |_| Style::new().gap(12).align(Align::Center));
    /// 标题
    pub static TITLE: Part = Part::new("kit.page.title", |_| words(24.0, 650.0).color(tone(|p| p.text)));
    /// 标题下面的说明
    pub static NOTE: Part = Part::new("kit.page.note", |_| words(13.0, 400.0).color(tone(|p| p.muted)));
    /// 顶上的提示横幅外面的留白：左右和内容对齐
    pub static BANNER: Part = Part::new("kit.page.banner", |_| Style::new().padding_x(28).padding_top(16).padding_bottom(6));
}

/// 底部的动作条（[`crate::actions`]）
pub mod actions {
    use super::*;

    /// 动作条：按钮靠右
    pub static ROOT: Part = Part::new("kit.actions", |_| Style::new().gap(8).align(Align::Center).padding_x(28).padding_y(12).background(tone(|p| p.background)));
    /// 动作条上面的细线
    pub static LINE: Part = Part::new("kit.actions.line", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
}

/// 设置分组、设置行（[`crate::group`]、[`crate::setting`]）
pub mod group {
    use super::*;

    /// 一组：标题和下面的块
    pub static ROOT: Part = Part::new("kit.group", |_| Style::new().gap(6));
    /// 组的标题
    pub static TITLE: Part = Part::new("kit.group.title", |_| words(13.0, 600.0).color(tone(|p| p.muted)).padding_x(4));
    /// 装行的块：表面色，行之间一条细线
    pub static BOX: Part = Part::new("kit.group.box", |m| Style::new().radius(m.panel_radius).background(tone(|p| p.surface)).padding_x(16).clip(true));
    /// 行之间的细线
    pub static DIVIDER: Part = Part::new("kit.group.divider", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
}

/// 设置的一行（[`crate::setting`]）
pub mod setting {
    use super::*;

    /// 一行：左边名字、右边控件
    pub static ROOT: Part = Part::new("kit.setting", |_| Style::new().min_height(56).padding_y(10).gap(20).align(Align::Center).justify(Justify::SpaceBetween));
    /// 名字和说明
    pub static LABEL: Part = Part::new("kit.setting.label", |_| Style::new().gap(2).shrink(1).min_width(0));
    /// 名字
    pub static NAME: Part = Part::new("kit.setting.name", |m| words(m.font_size, 400.0).color(tone(|p| p.text)));
    /// 说明
    pub static NOTE: Part = Part::new("kit.setting.note", |m| words(m.small_font_size, 400.0).color(tone(|p| p.muted)));
    /// 右边的控件
    pub static CONTROLS: Part = Part::new("kit.setting.controls", |_| Style::new().gap(14).align(Align::Center).shrink(0));
    /// 控件后面的值（`value`）
    pub static VALUE: Part = Part::new("kit.setting.value", |m| words(m.font_size, 400.0).color(tone(|p| p.muted)).min_width(40).tabular_numbers(true));
}

/// 应用外壳（[`crate::shell`]）
pub mod shell {
    use super::*;

    /// 整个窗口：侧栏和内容区排成一行
    pub static ROOT: Part = Part::new("kit.shell", |_| Style::new().grow(1).min_height(0).background(tone(|p| p.background)));
    /// 侧栏。窗口窄时盖在内容上面是展开状态：不透明，有投影
    pub static SIDEBAR: Part = Part::new("kit.shell.sidebar", |m: &Metrics| {
        let shadow = m.overlay_shadow;
        Style::new().padding_x(8).padding_bottom(8).gap(2).background(tone(|p| p.fill)).open(|s| s.background(tone(|p| p.surface)).shadow(shadow))
    });
    /// 侧栏盖在内容上面时，内容上的一层遮罩
    pub static SCRIM: Part = Part::new("kit.shell.scrim", |_| Style::new().background(Color::rgba(0, 0, 0, 0.16)));
    /// 侧栏和内容区之间的细线
    pub static LINE: Part = Part::new("kit.shell.line", |_| Style::new().width(1).shrink(0).background(tone(|p| p.line)));
    /// 内容左边的空：侧栏在旁边时是展开状态。默认没有；内容浮在窗口上的外观，侧栏藏起来以后这里要留出一条
    pub static EDGE: Part = Part::new("kit.shell.edge", |_| Style::new().width(0).shrink(0));
    /// 侧栏最上面空出来的一条：系统的窗口按钮、收起按钮在这里，按住能拖动窗口
    pub static STRIP: Part = Part::new("kit.shell.strip", |_| Style::new().shrink(0));
    /// 收起、展开侧栏的按钮；侧栏开着（按钮在侧栏上面）时是展开状态
    pub static TOGGLE: Part = Part::new("kit.shell.toggle", |m| {
        Style::new()
            .size(icon_button::SMALL, icon_button::SMALL)
            .shrink(0)
            .radius(icon_button::small_radius(m))
            .align(Align::Center)
            .justify(Justify::Center)
            .color(tone(|p| p.muted))
            .hovered(|s| s.background(tone(|p| p.fill_pressed)))
    });
    /// 一项：图标和名字，选中的是表面色的块
    pub static ITEM: Part = Part::new("kit.shell.item", |m| {
        Style::new()
            .height(36)
            .shrink(0)
            .padding_x(12)
            .gap(12)
            .radius(m.radius)
            .align(Align::Center)
            .color(tone(|p| p.text))
            .font_size(m.font_size)
            .hovered(|s| s.background(tone(|p| p.fill_pressed)))
            .selected(|s| s.background(tone(|p| p.surface)).font_weight(600.0).shadow(Shadow::new(0.0, 1.0, 2.0, Color::rgba(0, 0, 0, 0.06))))
    });
    /// 一项的图标：选中时强调色
    pub static ICON: Part = Part::new("kit.shell.icon", |_| {
        Style::new().size(16, 16).shrink(0).align(Align::Center).justify(Justify::Center).color(tone(|p| p.muted)).selected(|s| s.color(tone(|p| p.accent_text)))
    });
    /// 一项的名字
    pub static LABEL: Part = Part::new("kit.shell.label", |_| Style::new().grow(1).min_width(0).max_lines(1));
    /// 一项后面的数（未读、待办）；那一项选中时是选中状态
    pub static BADGE: Part = Part::new("kit.shell.badge", |_| {
        Style::new()
            .min_width(18)
            .height(18)
            .padding_x(5)
            .radius(9)
            .align(Align::Center)
            .justify(Justify::Center)
            .background(tone(|p| p.accent))
            .color(tone(|p| p.on_accent))
            .font_size(11)
            .font_weight(600.0)
            .tabular_numbers(true)
    });
    /// 分段的标题
    pub static SECTION: Part = Part::new("kit.shell.section", |m| words(m.small_font_size, 400.0).color(tone(|p| p.placeholder)).padding_x(12).padding_top(14).padding_bottom(4).max_lines(1));
    /// 侧栏底部（`footer`）
    pub static FOOTER: Part = Part::new("kit.shell.footer", |m| words(m.font_size, 400.0).margin_top(Length::Auto).shrink(0).padding(6).gap(10).align(Align::Center).color(tone(|p| p.muted)));
    /// 内容区；顶上有标题栏（[`crate::top_bar`]）时是展开状态
    pub static CONTENT: Part = Part::new("kit.shell.content", |_| Style::new().grow(1).min_width(0).min_height(0));
}

/// 窗口顶上单独的标题栏（[`crate::top_bar`]）
pub mod top_bar {
    use super::*;

    /// 一条：高由外壳定（和系统的窗口按钮对齐）
    pub static ROOT: Part = Part::new("kit.top_bar", |_| Style::new().shrink(0).align(Align::Center).background(tone(|p| p.background)));
    /// 左边的按钮：收起侧栏的和应用加的
    pub static LEADING: Part = Part::new("kit.top_bar.leading", |_| Style::new().gap(4).align(Align::Center).shrink(0));
    /// 标题：放不下时末尾省略
    pub static TITLE: Part = Part::new("kit.top_bar.title", |m| words(m.font_size, 500.0).color(tone(|p| p.text)).grow(1).min_width(0).max_lines(1).padding_left(14).padding_right(14));
    /// 右边的按钮
    pub static TRAILING: Part = Part::new("kit.top_bar.trailing", |_| Style::new().gap(4).align(Align::Center).shrink(0).padding_right(10));
    /// 下面的细线
    pub static LINE: Part = Part::new("kit.top_bar.line", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
}

/// 标签页（[`crate::tabs`]）
pub mod tabs {
    use super::*;

    /// 整条：一排标签，下面一条细线
    pub static ROOT: Part = Part::new("kit.tabs", |_| Style::new().gap(4));
    /// 标签下面的细线
    pub static LINE: Part = Part::new("kit.tabs.line", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
    /// 一个标签：次要文字，悬停、选中时正文颜色，选中时加粗
    pub static TAB: Part = Part::new("kit.tabs.tab", |m| {
        Style::new()
            .height(36)
            .padding_x(12)
            .radius(m.radius)
            .justify(Justify::Center)
            .color(tone(|p| p.muted))
            .font_size(m.font_size)
            .hovered(|s| s.color(tone(|p| p.text)).background(tone(|p| p.fill)))
            .selected(|s| s.color(tone(|p| p.text)).font_weight(600.0))
    });
    /// 选中那个标签下面的一条：换标签时滑过去
    pub static INK: Part = Part::new("kit.tabs.ink", |_| Style::new().height(2).radius(1).background(tone(|p| p.accent)));
}

/// 列表（[`crate::list`]、[`crate::list_row`]）
pub mod list {
    use super::*;

    /// 装行的块：表面色，行之间一条细线
    pub static ROOT: Part = Part::new("kit.list", |m| Style::new().gap(1).radius(m.panel_radius).background(tone(|p| p.line)).clip(true));
    /// 一行：图标、标题和说明、右边的东西
    pub static ROW: Part = Part::new("kit.list.row", |_| {
        Style::new()
            .min_height(56)
            .padding_x(16)
            .padding_y(10)
            .gap(12)
            .align(Align::Center)
            .background(tone(|p| p.surface))
            .hovered(|s| s.background(tone(|p| p.fill)))
            .pressed(|s| s.background(tone(|p| p.fill_pressed)))
    });
    /// 左边的图标：强调色淡底的方块
    pub static LEADING: Part = Part::new("kit.list.leading", |m| {
        Style::new().size(32, 32).shrink(0).radius(m.radius).align(Align::Center).justify(Justify::Center).background(tone(|p| p.accent_soft)).color(tone(|p| p.accent_text))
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
        Style::new().padding_x(20).padding_y(44).gap(6).align(Align::Center).radius(m.panel_radius).background(tone(|p| p.surface))
    });
    /// 图标：中性底的圆
    pub static ICON: Part = Part::new("kit.empty.icon", |_| {
        Style::new().size(44, 44).radius(22).align(Align::Center).justify(Justify::Center).background(tone(|p| p.fill)).color(tone(|p| p.muted)).margin_bottom(6)
    });
    /// 标题
    pub static TITLE: Part = Part::new("kit.empty.title", |_| words(15.0, 600.0).color(tone(|p| p.text)));
    /// 说明
    pub static NOTE: Part = Part::new("kit.empty.note", |m| words(m.font_size - 1.0, 400.0).color(tone(|p| p.muted)).text_align(TextAlign::Center).max_width(320));
    /// 下面的按钮（`action`）
    pub static ACTION: Part = Part::new("kit.empty.action", |_| Style::new().margin_top(10));
}

/// 对话框（[`crate::confirm`]、[`crate::prompt`]）
pub mod dialog {
    use super::*;

    /// 对话框：表面色、浮层的投影
    pub static ROOT: Part = Part::new("kit.dialog", |m: &Metrics| {
        Style::new()
            .width(380)
            .max_width(pct(100))
            .padding_x(22)
            .padding_top(22)
            .padding_bottom(18)
            .gap(10)
            .radius(m.panel_radius + 2.0)
            .background(tone(|p| p.surface))
            .shadow(m.overlay_shadow)
    });
    /// 标题
    pub static TITLE: Part = Part::new("kit.dialog.title", |_| words(16.0, 600.0).color(tone(|p| p.text)));
    /// 说明
    pub static MESSAGE: Part = Part::new("kit.dialog.message", |m| words(m.font_size, 400.0).color(tone(|p| p.muted)).line_height(1.5));
    /// 按钮
    pub static ACTIONS: Part = Part::new("kit.dialog.actions", |_| Style::new().gap(8).justify(Justify::End).margin_top(8));
}

/// 轻提示（[`crate::toast`]）
pub mod toast {
    use super::*;

    /// 几条叠在一起：窗口底部中间
    pub static STACK: Part = Part::new("kit.toast.stack", |_| Style::new().gap(8).align(Align::Center));
    /// 一条：和窗口底色反过来的颜色，胶囊形
    pub static ROOT: Part = Part::new("kit.toast", |m| {
        Style::new()
            .padding_x(16)
            .padding_y(9)
            .gap(8)
            .radius(999)
            .align(Align::Center)
            .background(tone(|p| p.text))
            .color(tone(|p| p.background))
            .font_size(m.font_size - 1.0)
            .shadow(m.overlay_shadow)
    });
}

/// 只有图标的按钮（[`crate::icon_button`]）
pub mod icon_button {
    use super::*;

    /// 小一号的按钮多大：标题栏里的、收起侧栏的
    pub(crate) const SMALL: f32 = 26.0;
    /// 里面的图标多大
    pub(crate) const SMALL_ICON: f32 = 14.0;

    /// 小一号的圆角：和普通的同样的弯度
    pub(crate) fn small_radius(m: &Metrics) -> f32 {
        m.radius * SMALL / m.control_height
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
    pub static COMPACT: Part = Part::new("kit.icon_button.compact", |m| Style::new().size(SMALL, SMALL).radius(small_radius(m)));
    /// 小一号时图标外面的一层：16 的图标缩到 14
    pub static COMPACT_ICON: Part = Part::new("kit.icon_button.compact_icon", |_| Style::new().scale(SMALL_ICON / 16.0));
    /// 能开能关的（[`crate::icon_toggle`]），叠在上面：开着是勾选状态
    pub static TOGGLE: Part = Part::new("kit.icon_button.toggle", |_| {
        Style::new().checked(|s| {
            s.background(tone(|p| p.accent_soft))
                .color(tone(|p| p.accent_text))
                .hovered(|s| s.background(tone(|p| p.accent_soft_pressed)).color(tone(|p| p.accent_text)))
                .pressed(|s| s.background(tone(|p| p.accent_soft_pressed)).color(tone(|p| p.accent_text)))
        })
    });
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

    /// 外框：以输入框的框为底，里面的字有焦点时描边换成强调色
    pub static ROOT: Part = Part::new("kit.search", |m| {
        aureole::theme::FIELD.style().height(m.control_height).width(240).padding_x(8).gap(6).align(Align::Center).focused(|s| s.border_color(tone(|p| p.accent)))
    });
    /// 放大镜
    pub static ICON: Part = Part::new("kit.search.icon", |_| Style::new().shrink(0).color(tone(|p| p.placeholder)));
    /// 里面的字：没有自己的底和描边，外框画
    pub static INPUT: Part = Part::new("kit.search.input", |m| {
        Style::new()
            .grow(1)
            .min_width(0)
            .width(Length::Auto)
            .height(m.control_height - 2.0)
            .padding_x(0)
            .radius(0)
            .background(Color::TRANSPARENT)
            .border(0, Color::TRANSPARENT)
            .focused(|s| s.background(Color::TRANSPARENT).border_color(Color::TRANSPARENT))
            .hovered(|s| s.background(Color::TRANSPARENT).border_color(Color::TRANSPARENT))
    });
    /// 清除按钮
    pub static CLEAR: Part = Part::new("kit.search.clear", |_| {
        Style::new().size(18, 18).shrink(0).radius(9).align(Align::Center).justify(Justify::Center).color(tone(|p| p.muted)).hovered(|s| s.background(tone(|p| p.fill_pressed)))
    });
}

/// 徽标（[`crate::badge`]）：颜色由 `Tone` 定，这里是形状
pub mod badge {
    use super::*;

    /// 实底的小胶囊
    pub static ROOT: Part = Part::new("kit.badge", |_| {
        Style::new().min_width(18).height(18).padding_x(6).radius(9).align(Align::Center).justify(Justify::Center).shrink(0).font_size(11).font_weight(600.0).tabular_numbers(true)
    });
}

/// 标签（[`crate::tag`]）：颜色由 `Tone` 定，这里是形状
pub mod tag {
    use super::*;

    /// 淡底的小块
    pub static ROOT: Part = Part::new("kit.tag", |m| {
        Style::new().height(22).padding_x(8).radius(m.radius).align(Align::Center).justify(Justify::Center).shrink(0).font_size(12).font_weight(500.0)
    });
}

/// 头像（[`crate::avatar`]）：大小、底色由头像自己定，这里是剩下的
pub mod avatar {
    use super::*;

    /// 圆，内容居中，裁掉外面
    pub static ROOT: Part = Part::new("kit.avatar", |_| Style::new().shrink(0).align(Align::Center).justify(Justify::Center).clip(true));
}

/// 折叠面板（[`crate::collapsible`]）
pub mod collapsible {
    use super::*;

    /// 整块
    pub static ROOT: Part = Part::new("kit.collapsible", |_| Style::new());
    /// 标题那一行：悬停时铺中性的底
    pub static HEADER: Part = Part::new("kit.collapsible.header", |m| {
        Style::new().min_height(40).padding_x(8).gap(8).radius(m.radius).align(Align::Center).hovered(|s| s.background(tone(|p| p.fill)))
    });
    /// 箭头：展开时转下来
    pub static CHEVRON: Part = Part::new("kit.collapsible.chevron", |_| Style::new().size(12, 12).shrink(0).color(tone(|p| p.muted)));
    /// 标题
    pub static TITLE: Part = Part::new("kit.collapsible.title", |m| words(m.font_size, 500.0).color(tone(|p| p.text)).grow(1).min_width(0));
    /// 标题右边的说明
    pub static NOTE: Part = Part::new("kit.collapsible.note", |m| words(m.small_font_size, 400.0).color(tone(|p| p.muted)));
    /// 里面的内容：和标题的字对齐
    pub static BODY: Part = Part::new("kit.collapsible.body", |_| Style::new().padding_left(28).padding_right(8).padding_y(8).gap(8));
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
            .radius(m.radius)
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

/// 加载中（[`crate::spinner`]、[`crate::loading`]、[`crate::skeleton`]）
pub mod loading {
    use super::*;

    /// 整块的"正在加载"：居中
    pub static ROOT: Part = Part::new("kit.loading", |_| Style::new().padding_y(40).gap(10).align(Align::Center).justify(Justify::Center).grow(1));
    /// 转圈：强调色
    pub static SPINNER: Part = Part::new("kit.loading.spinner", |_| Style::new().size(20, 20).shrink(0).color(tone(|p| p.accent)));
    /// 下面的字
    pub static LABEL: Part = Part::new("kit.loading.label", |m| words(m.font_size - 1.0, 400.0).color(tone(|p| p.muted)));
    /// 骨架的一块：中性的底
    pub static SKELETON: Part = Part::new("kit.loading.skeleton", |m| Style::new().width(pct(100)).height(14).radius(m.radius).background(tone(|p| p.fill_pressed)));
}

/// 菜单（[`crate::MenuExt`]）
pub mod menu {
    use super::*;

    /// 弹出的那一块：表面色、淡描边、浮层的投影
    pub static LIST: Part = Part::new("kit.menu", |m| {
        Style::new()
            .min_width(180)
            .padding(4)
            .gap(1)
            .radius(m.panel_radius)
            .background(tone(|p| p.surface))
            .border(1, tone(|p| p.line))
            .shadow(m.overlay_shadow)
            .color(tone(|p| p.text))
            .font_size(m.font_size)
    });
    /// 一项：悬停、键盘焦点在上面时铺中性的底
    pub static ITEM: Part = Part::new("kit.menu.item", |m| {
        Style::new()
            .height(m.control_height - 2.0)
            .padding_x(10)
            .gap(16)
            .radius(m.radius)
            .align(Align::Center)
            .hovered(|s| s.background(tone(|p| p.fill)))
            .focused(|s| s.background(tone(|p| p.fill)))
            .pressed(|s| s.background(tone(|p| p.fill_pressed)))
    });
    /// 危险的一项：叠在一项上面
    pub static DANGER: Part = Part::new("kit.menu.danger", |_| {
        Style::new().color(tone(|p| p.danger)).hovered(|s| s.background(tone(|p| p.danger_soft))).focused(|s| s.background(tone(|p| p.danger_soft)))
    });
    /// 右边的快捷键
    pub static SHORTCUT: Part = Part::new("kit.menu.shortcut", |m| words(m.small_font_size, 400.0).color(tone(|p| p.placeholder)));
    /// 分隔线
    pub static SEPARATOR: Part = Part::new("kit.menu.separator", |_| Style::new().height(1).shrink(0).margin_top(4).margin_bottom(4).margin_left(6).margin_right(6).background(tone(|p| p.line)));
}

/// 提示横幅（[`crate::banner`]）：底色、图标的颜色由 `Tone` 定，这里是形状
pub mod banner {
    use super::*;

    /// 一条：图标、文字、按钮、叉
    pub static ROOT: Part = Part::new("kit.banner", |m| Style::new().min_height(m.control_height + 12.0).padding_x(14).padding_y(6).gap(10).radius(m.panel_radius).align(Align::Center));
    /// 左边的图标
    pub static ICON: Part = Part::new("kit.banner.icon", |_| Style::new().size(16, 16).shrink(0));
    /// 标题和补充：放得下时在一行里
    pub static TEXTS: Part = Part::new("kit.banner.texts", |_| Style::new().grow(1).min_width(0).gap(8).wrap(true).align(Align::Center));
    /// 标题
    pub static TITLE: Part = Part::new("kit.banner.title", |m| words(m.font_size, 600.0).color(tone(|p| p.text)));
    /// 补充
    pub static NOTE: Part = Part::new("kit.banner.note", |m| words(m.font_size, 400.0).color(tone(|p| p.muted)));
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

/// 侧边抽屉（[`crate::drawer`]）
pub mod drawer {
    use super::*;

    /// 整块：贴着窗口右边，从上到下。宽度由 `Drawer::width` 定
    pub static ROOT: Part = Part::new("kit.drawer", |m: &Metrics| Style::new().max_width(pct(100)).background(tone(|p| p.surface)).shadow(m.overlay_shadow));
    /// 顶上：标题、说明、叉
    pub static HEADER: Part = Part::new("kit.drawer.header", |_| Style::new().shrink(0).padding_left(28).padding_right(16).padding_top(18).padding_bottom(6).gap(12).align(Align::Center));
    /// 标题
    pub static TITLE: Part = Part::new("kit.drawer.title", |_| words(18.0, 600.0).color(tone(|p| p.text)));
    /// 标题下面的说明
    pub static NOTE: Part = Part::new("kit.drawer.note", |_| words(13.0, 400.0).color(tone(|p| p.muted)));
    /// 滚动的内容
    pub static BODY: Part = Part::new("kit.drawer.body", |_| Style::new().padding_x(28).padding_y(12).gap(18));
    /// 底部的动作条：叠在动作条自己的样子上
    pub static ACTIONS: Part = Part::new("kit.drawer.actions", |_| Style::new().background(Color::TRANSPARENT));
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
    pub static HEADER: Part = Part::new("kit.check_list.header", |_| Style::new().min_height(40).padding_x(16).align(Align::Center).background(tone(|p| p.surface)));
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
    });
}

/// 树（[`crate::tree`]）
pub mod tree {
    use super::*;

    /// 整棵树
    pub static ROOT: Part = Part::new("kit.tree", |_| Style::new().gap(1));
    /// 和内容一样高时的一块（不是 `fill`），叠在整棵树上面：表面色
    pub static BOX: Part = Part::new("kit.tree.box", |m| Style::new().padding(8).radius(m.panel_radius).background(tone(|p| p.surface)));
    /// 一行：选中时强调色的淡底，键盘走到时一圈强调色的描边。左边按第几层再缩进
    pub static ROW: Part = Part::new("kit.tree.row", |m| {
        Style::new()
            .height(m.control_height)
            .padding_x(8)
            .gap(6)
            .radius(m.radius)
            .align(Align::Center)
            .color(tone(|p| p.text))
            .font_size(m.font_size)
            .hovered(|s| s.background(tone(|p| p.fill)))
            .focused(|s| s.border(1, tone(|p| p.accent)))
            .selected(|s| s.background(tone(|p| p.accent_soft)).hovered(|s| s.background(tone(|p| p.accent_soft))))
    });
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

/// 命令面板（[`crate::commands`]）
pub mod palette {
    use super::*;

    /// 整块：窗口上方中间
    pub static ROOT: Part = Part::new("kit.palette", |m: &Metrics| {
        Style::new().width(560).max_width(pct(100)).radius(m.panel_radius + 2.0).background(tone(|p| p.surface)).border(1, tone(|p| p.line)).shadow(m.overlay_shadow).clip(true)
    });
    /// 顶上输入的一行
    pub static SEARCH: Part = Part::new("kit.palette.search", |_| Style::new().height(48).shrink(0).padding_x(16).gap(10).align(Align::Center));
    /// 输入框：没有自己的底和描边
    pub static INPUT: Part = Part::new("kit.palette.input", |m| search::INPUT.style().font_size(m.font_size + 1.0));
    /// 输入和列表之间的细线
    pub static LINE: Part = Part::new("kit.palette.line", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
    /// 找到的命令
    pub static LIST: Part = Part::new("kit.palette.list", |_| Style::new().padding(6).gap(1));
    /// 一组的标题
    pub static GROUP: Part = Part::new("kit.palette.group", |m| words(m.small_font_size, 400.0).color(tone(|p| p.placeholder)).padding_x(10).padding_top(8).padding_bottom(4));
    /// 一条命令：选中的是回车会执行的那条
    pub static ITEM: Part = Part::new("kit.palette.item", |m| {
        Style::new().height(m.control_height + 4.0).padding_x(10).gap(10).radius(m.radius).align(Align::Center).color(tone(|p| p.text)).font_size(m.font_size).selected(|s| s.background(tone(|p| p.fill)))
    });
    /// 命令的图标
    pub static ICON: Part = Part::new("kit.palette.icon", |_| Style::new().size(16, 16).shrink(0).align(Align::Center).justify(Justify::Center).color(tone(|p| p.muted)));
    /// 命令的名字
    pub static LABEL: Part = Part::new("kit.palette.label", |_| Style::new().grow(1).min_width(0).max_lines(1));
    /// 右边的快捷键
    pub static SHORTCUT: Part = Part::new("kit.palette.shortcut", |m| words(m.small_font_size, 400.0).color(tone(|p| p.placeholder)).shrink(0));
    /// 没找到时的一句
    pub static NOTHING: Part = Part::new("kit.palette.nothing", |m| words(m.font_size, 400.0).color(tone(|p| p.muted)).padding_x(16).padding_y(28).text_align(TextAlign::Center));
}

/// 自己画的窗口按钮（[`crate::shell_window`]，Windows、Linux）
pub mod window {
    use super::*;

    /// 三个按钮，贴着窗口的右上角
    pub static CONTROLS: Part = Part::new("kit.window", |_| Style::new().shrink(0).align(Align::Stretch));
    /// 一个按钮
    pub static CONTROL: Part = Part::new("kit.window.control", |_| {
        Style::new()
            .width(46)
            .shrink(0)
            .align(Align::Center)
            .justify(Justify::Center)
            .color(tone(|p| p.text))
            .hovered(|s| s.background(tone(|p| p.fill)))
            .pressed(|s| s.background(tone(|p| p.fill_pressed)))
    });
    /// 关闭按钮，叠在一个按钮上面
    pub static CLOSE: Part = Part::new("kit.window.close", |_| {
        Style::new().hovered(|s| s.background(Color::hex(0xc42b1c)).color(Color::WHITE)).pressed(|s| s.background(Color::hex(0xb3271a)).color(Color::WHITE))
    });
}
