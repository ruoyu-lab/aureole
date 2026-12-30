//! 布局、窗口骨架与设置页相关部位：`page`、`actions`、`group`、`setting`、`shell`、`split`、`top_bar`、`status_bar`、`window`。

use aureole::prelude::*;
use aureole::theme::{Metrics, Part, tone};

use super::{clamped_radius, icon_button, inner_radius, lerp, words};

/// 页面（[`crate::page`]）
pub mod page {
    use super::*;

    /// 页头内多个动作之间的间距。
    pub(crate) fn header_gap(m: &Metrics) -> f32 {
        lerp(m, 10.0, 12.0)
    }

    fn title_size(m: &Metrics) -> f32 {
        lerp(m, 20., 24.)
    }

    /// 整页：窗口底色，占满
    pub static ROOT: Part = Part::new("kit.page", |_| Style::new().grow(1).min_height(0).min_width(0).background(tone(|p| p.background)));
    /// 滚动的内容：四边的留白、块之间的间距
    pub static BODY: Part = Part::new("kit.page.body", |m| Style::new().padding_x(lerp(m, 20.0, 28.0)).padding_y(lerp(m, 16.0, 22.0)).gap(lerp(m, 14.0, 18.0)));
    /// 标题和操作区之间至少留一个标题字宽。空间不足时，整组操作换到下一行左对齐。
    pub static HEADER: Part = Part::new("kit.page.header", |m| Style::new().gap_x(title_size(m)).gap_y(lerp(m, 8.0, 10.0)).wrap(true).align(Align::Center));
    /// 标题
    pub static TITLE: Part = Part::new("kit.page.title", |m| words(title_size(m), 650.0).color(tone(|p| p.text)));
    /// 标题下面的说明
    pub static NOTE: Part = Part::new("kit.page.note", |m| words(lerp(m, 12.0, 13.0), 400.0).color(tone(|p| p.muted)));
    /// 顶上的提示横幅外面的留白：左右和内容对齐
    pub static BANNER: Part = Part::new("kit.page.banner", |m| Style::new().padding_x(lerp(m, 20.0, 28.0)).padding_top(lerp(m, 12.0, 16.0)).padding_bottom(6));
}

/// 底部的动作条（[`crate::actions`]）
pub mod actions {
    use super::*;

    /// 动作条：按钮靠右（极窄屏自动换行）
    pub static ROOT: Part = Part::new("kit.actions", |m| Style::new().gap(8).wrap(true).align(Align::Center).padding_x(lerp(m, 20.0, 28.0)).padding_y(lerp(m, 10.0, 12.0)).background(tone(|p| p.background)));
    /// 动作条上面的细线
    pub static LINE: Part = Part::new("kit.actions.line", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
}

/// 设置分组、设置行（[`crate::group`]、[`crate::setting`]）
pub mod group {
    use super::*;

    /// 一组：标题和下面的块
    pub static ROOT: Part = Part::new("kit.group", |_| Style::new().gap(6));
    /// 组的标题
    pub static TITLE: Part = Part::new("kit.group.title", |m| words(lerp(m, 12.0, 13.0), 600.0).color(tone(|p| p.muted)).padding_x(4));
    /// 装行的块：表面色，行之间一条细线
    pub static BOX: Part = Part::new("kit.group.box", |m| Style::new().radius(m.panel_radius).background(tone(|p| p.surface)).padding_x(lerp(m, 12.0, 16.0)).clip(true));
    /// 组内每一行的容器：为表单项、设置行或自定义行统一提供对称上下呼吸留白
    pub static ROW: Part = Part::new("kit.group.row", |m| Style::new().padding_y(lerp(m, 10.0, 12.0)));
    /// 行之间的细线
    pub static DIVIDER: Part = Part::new("kit.group.divider", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
}

/// 设置的一行（[`crate::setting`]）
pub mod setting {
    use super::*;

    /// 一行：左边名字、右边控件（上下呼吸留白由外层 [`group::ROW`] 统一承载；窄屏放不下时控件换到下一行左对齐）
    pub static ROOT: Part = Part::new("kit.setting", |m| Style::new().min_height(lerp(m, 24.0, 32.0)).gap(lerp(m, 14.0, 20.0)).gap_y(lerp(m, 8.0, 10.0)).wrap(true).align(Align::Center).justify(Justify::SpaceBetween));
    /// 名字和说明
    pub static LABEL: Part = Part::new("kit.setting.label", |_| Style::new().gap(2).shrink(1).min_width(0).max_width(pct(100)));
    /// 名字
    pub static NAME: Part = Part::new("kit.setting.name", |m| words(m.font_size, 400.0).color(tone(|p| p.text)));
    /// 说明
    pub static NOTE: Part = Part::new("kit.setting.note", |m| words(m.small_font_size, 400.0).color(tone(|p| p.muted)));
    /// 右边的控件（多个控件窄屏自动换行，不撑出卡片）
    pub static CONTROLS: Part = Part::new("kit.setting.controls", |_| Style::new().gap(14).gap_y(8).wrap(true).align(Align::Center).shrink(0).max_width(pct(100)));
    /// 控件后面的值（`value`）
    pub static VALUE: Part = Part::new("kit.setting.value", |m| words(m.font_size, 400.0).color(tone(|p| p.muted)).min_width(40).tabular_numbers(true));
}

/// 应用外壳（[`crate::shell`]）
pub mod shell {
    use super::*;

    /// 侧栏宽，逻辑像素
    pub(crate) fn sidebar_width(m: &Metrics) -> f32 {
        lerp(m, 200.0, 224.0)
    }

    /// 没有系统窗口按钮时，收起按钮里图标的左边位置（和侧栏第一项里的图标对齐）
    pub(crate) fn sidebar_icon_x(m: &Metrics) -> f32 {
        lerp(m, 6.0, 8.0) + lerp(m, 8.0, 12.0)
    }

    /// 整体放大时顶栏多出的高度（小、适中保持 0，大号多出 6 像素，让红绿灯与大按钮同步舒展）
    pub(crate) fn strip_extra(m: &Metrics) -> f32 {
        if m.control_height > 30.0 { ((m.control_height - 30.0) * 1.5).min(10.0) } else { 0.0 }
    }

    /// 整个窗口：侧栏和内容区排成一行
    pub static ROOT: Part = Part::new("kit.shell", |_| Style::new().grow(1).min_height(0).background(tone(|p| p.background)));
    /// 侧栏。窗口窄时盖在内容上面是展开状态：不透明，有投影
    pub static SIDEBAR: Part = Part::new("kit.shell.sidebar", |m: &Metrics| {
        let shadow = m.overlay_shadow;
        Style::new().padding_x(lerp(m, 6.0, 8.0)).padding_bottom(lerp(m, 6.0, 8.0)).gap(2).background(tone(|p| p.fill)).open(|s| s.background(tone(|p| p.surface)).shadow(shadow))
    }).unstyled(|s, _| s.open(|s| s.background(tone(|p| p.surface))));
    /// 侧栏盖在内容上面时，内容上的一层遮罩
    pub static SCRIM: Part = Part::new("kit.shell.scrim", |_| Style::new().background(Color::rgba(0, 0, 0, 0.16)));
    /// 侧栏和内容区之间的细线
    pub static LINE: Part = Part::new("kit.shell.line", |_| Style::new().width(1).shrink(0).background(tone(|p| p.line)));
    /// 拖动侧栏边界时悬停、拖动状态的提示线（浮起外观可设为透明，只保留调整光标）
    pub static RESIZE_LINE: Part = Part::new("kit.shell.resize_line", |_| {
        Style::new().hovered(|s| s.background(tone(|p| p.border))).selected(|s| s.background(tone(|p| p.accent)))
    });
    /// 内容左边的空：侧栏在旁边时是展开状态。默认没有；内容浮在窗口上的外观，侧栏藏起来以后这里要留出一条
    pub static EDGE: Part = Part::new("kit.shell.edge", |_| Style::new().width(0).shrink(0));
    /// 侧栏最上面空出来的一条：系统的窗口按钮、收起按钮在这里，按住能拖动窗口
    pub static STRIP: Part = Part::new("kit.shell.strip", |_| Style::new().shrink(0));
    /// 收起、展开侧栏的按钮；侧栏开着（按钮在侧栏上面）时是展开状态
    pub static TOGGLE: Part = Part::new("kit.shell.toggle", |m| {
        let size = icon_button::small_size(m);
        Style::new()
            .size(size, size)
            .shrink(0)
            .radius(icon_button::small_radius(m))
            .align(Align::Center)
            .justify(Justify::Center)
            .color(tone(|p| p.muted))
            .hovered(|s| s.background(tone(|p| p.fill_pressed)).color(tone(|p| p.text)))
            .pressed(|s| s.background(tone(|p| p.border)).color(tone(|p| p.text)))
    });
    /// 一项：图标和名字，选中的是表面色的块
    pub static ITEM: Part = Part::new("kit.shell.item", |m| {
        let h = lerp(m, 30.0, 36.0);
        Style::new()
            .height(h)
            .shrink(0)
            .padding_x(lerp(m, 8.0, 12.0))
            .gap(lerp(m, 8.0, 12.0))
            .radius(clamped_radius(m.radius, h))
            .align(Align::Center)
            .color(tone(|p| p.text))
            .font_size(m.font_size)
            .hovered(|s| s.background(tone(|p| p.fill_pressed)))
            .selected(|s| s.background(tone(|p| p.surface)).font_weight(600.0).shadow(Shadow::new(0.0, 1.0, 2.0, Color::rgba(0, 0, 0, 0.06))))
    }).unstyled(crate::parts::selection);
    /// 一项的图标：选中时强调色
    pub static ICON: Part = Part::new("kit.shell.icon", |m| {
        let icon = lerp(m, 14.0, 16.0);
        Style::new().size(icon, icon).shrink(0).align(Align::Center).justify(Justify::Center).color(tone(|p| p.muted)).selected(|s| s.color(tone(|p| p.accent_text)))
    });
    /// 一项的名字
    pub static LABEL: Part = Part::new("kit.shell.label", |_| Style::new().grow(1).min_width(0).max_lines(1));
    /// 一项后面的数（未读、待办）；那一项选中时是选中状态
    pub static BADGE: Part = Part::new("kit.shell.badge", |m| {
        let h = lerp(m, 16.0, 18.0);
        Style::new()
            .min_width(h)
            .height(h)
            .padding_x(5)
            .radius(h / 2.0)
            .align(Align::Center)
            .justify(Justify::Center)
            .background(tone(|p| p.accent))
            .color(tone(|p| p.on_accent))
            .font_size(lerp(m, 10.0, 11.0))
            .font_weight(600.0)
            .tabular_numbers(true)
    });
    /// 分段的标题
    pub static SECTION: Part = Part::new("kit.shell.section", |m| words(m.small_font_size, 400.0).color(tone(|p| p.placeholder)).padding_x(lerp(m, 8.0, 12.0)).padding_top(lerp(m, 10.0, 14.0)).padding_bottom(4).max_lines(1));
    /// 侧栏底部（`footer`）
    pub static FOOTER: Part = Part::new("kit.shell.footer", |m| words(m.font_size, 400.0).margin_top(Length::Auto).shrink(0).padding(6).gap(10).align(Align::Center).color(tone(|p| p.muted)));
    /// 内容区；顶上有标题栏（[`crate::top_bar`]）时是展开状态
    pub static CONTENT: Part = Part::new("kit.shell.content", |_| Style::new().grow(1).min_width(0).min_height(0));
}

/// 可拖动分栏（[`crate::split`]）
pub mod split {
    use super::*;

    /// 整块：按方向排两栏，占满可用空间
    pub static ROOT: Part = Part::new("kit.split", |_| Style::new().grow(1).min_width(0).min_height(0));
    /// 其中一栏：允许在容器缩小时收窄，不撑破布局
    pub static PANE: Part = Part::new("kit.split.pane", |_| Style::new().min_width(0).min_height(0));
    /// 拖动把手：左右或上下扩出好抓的区域，悬停时切调整光标
    pub static HANDLE: Part = Part::new("kit.split.handle", |_| Style::new().shrink(0).align(Align::Center).justify(Justify::Center));
    /// 分界线：平时 1 像素，悬停时稍深，拖动时强调色（`selected`）
    pub static LINE: Part = Part::new("kit.split.line", |_| {
        Style::new()
            .background(tone(|p| p.line))
            .hovered(|s| s.background(tone(|p| p.border)))
            .selected(|s| s.background(tone(|p| p.accent)))
    }).unstyled(|s, _| s.background(tone(|p| p.border)));
}

/// 窗口顶上单独的标题栏（[`crate::top_bar`]）
pub mod top_bar {
    use super::*;

    /// 一条：高由外壳定（和系统的窗口按钮对齐）
    pub static ROOT: Part = Part::new("kit.top_bar", |_| Style::new().shrink(0).align(Align::Center).background(tone(|p| p.background)));
    /// 一体模式：内容区顶上的标题行，底和内容区一体
    pub static INTEGRATED: Part = Part::new("kit.top_bar.integrated", |_| Style::new().shrink(0).align(Align::Center));
    /// 左边的按钮：收起侧栏的和应用加的
    pub static LEADING: Part = Part::new("kit.top_bar.leading", |_| Style::new().gap(4).align(Align::Center).shrink(0));
    /// 一体模式左边叠在侧栏上的应用按钮，让深色侧栏能一起改浅色
    pub static LEADING_ITEM: Part = Part::new("kit.top_bar.leading_item", |_| Style::new());
    /// 图标和标题排成一行（设置了标题栏图标时使用）
    pub static TITLE_ROW: Part = Part::new("kit.top_bar.title_row", |_| Style::new().gap(5).align(Align::Center).grow(1).min_width(0).padding_left(14).padding_right(14));
    /// 标题前的图标
    pub static ICON: Part = Part::new("kit.top_bar.icon", |_| Style::new().shrink(0).color(tone(|p| p.muted)));
    /// 标题：放不下时末尾省略
    pub static TITLE: Part = Part::new("kit.top_bar.title", |m| words(m.font_size, 500.0).color(tone(|p| p.text)).grow(1).min_width(0).max_lines(1).padding_left(14).padding_right(14));
    /// 右边的按钮（右边距由标题栏按顶栏高度和按钮尺寸对齐，和上边距相等）
    pub static TRAILING: Part = Part::new("kit.top_bar.trailing", |_| Style::new().gap(4).align(Align::Center).shrink(0));
    /// 下面的细线（单独一条标题栏用）
    pub static LINE: Part = Part::new("kit.top_bar.line", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
    /// 一体模式下内容区顶栏和下方滚动内容之间的 1 像素分割线
    pub static INTEGRATED_LINE: Part = Part::new("kit.top_bar.integrated_line", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
    /// 侧栏藏起来后，左边导航按钮和右侧内容标题之间的 1 像素竖线（自动显隐）
    pub static DIVIDER: Part = Part::new("kit.top_bar.divider", |m| Style::new().width(1).height(icon_button::small_icon(m)).margin_left(8).shrink(0).background(tone(|p| p.border)));
}

/// 底部状态栏（[`crate::status_bar`]、[`crate::status_item`]）
pub mod status_bar {
    use super::*;

    /// 状态栏顶部的 1 像素细线（实底模式）
    pub static LINE: Part = Part::new("kit.status_bar.line", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
    /// 状态栏顶部的 1 像素细线（系统材质透底模式，浮起内容区下外观可将其隐藏）
    pub static TRANSLUCENT_LINE: Part = Part::new("kit.status_bar.translucent_line", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
    /// 状态栏整条（默认实底）
    pub static ROOT: Part = Part::new("kit.status_bar", |m| {
        Style::new()
            .height(lerp(m, 24.0, 28.0))
            .padding_x(lerp(m, 8.0, 12.0))
            .gap(8)
            .align(Align::Center)
            .background(tone(|p| p.background))
            .color(tone(|p| p.muted))
            .font_size(m.small_font_size)
    });
    /// 系统材质透底模式叠在 `ROOT` 之上：透出窗口材质与侧栏/顶栏统一
    pub static TRANSLUCENT: Part = Part::new("kit.status_bar.translucent", |_| Style::new().background(Color::TRANSPARENT));
    /// 整条里面横着滑的那一行（左右两组和中间的空）：放得下时撑满整条，放不下时横着滑，不截掉
    pub static CONTENT: Part = Part::new("kit.status_bar.content", |_| Style::new().gap(8).align(Align::Center));
    /// 左侧或右侧的组合行
    pub static GROUP: Part = Part::new("kit.status_bar.group", |_| Style::new().gap(2).align(Align::Center).shrink(0));
    /// 单项状态条目
    pub static ITEM: Part = Part::new("kit.status_bar.item", |m| {
        let h = lerp(m, 20.0, 22.0);
        Style::new()
            .height(h)
            .padding_x(6)
            .gap(5)
            .radius(inner_radius(m.radius, 2.0, h))
            .align(Align::Center)
            .shrink(0)
            .tabular_numbers(true)
    });
    /// 可点击或挂有浮层的状态项交互态
    pub static INTERACTIVE: Part = Part::new("kit.status_bar.interactive", |_| {
        Style::new()
            .color(tone(|p| p.muted))
            .hovered(|s| s.background(tone(|p| p.fill)).color(tone(|p| p.text)))
            .pressed(|s| s.background(tone(|p| p.fill_pressed)).color(tone(|p| p.text)))
    });
    /// 状态项之间的竖向分隔细线
    pub static SEPARATOR: Part = Part::new("kit.status_bar.separator", |_| Style::new().width(1).height(12).margin_left(4).margin_right(4).shrink(0).background(tone(|p| p.line)));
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
