//! 浮层、弹窗、抽屉、菜单与命令面板相关部位：`dialog`、`popover`、`toast`、`drawer`、`menu`、`palette`。

use aureole::prelude::*;
use aureole::theme::{Metrics, Part, tone};

use super::{inner_radius, is_pill, lerp, overlay_radius, scaled_radius, search, words};

/// 对话框（[`crate::confirm`]、[`crate::prompt`]、[`crate::dialog`]）
pub mod dialog {
    use super::*;

    /// 确认/输入对话框：表面色、浮层的投影
    pub static ROOT: Part = Part::new("kit.dialog", |m: &Metrics| {
        Style::new()
            .width(380)
            .max_width(pct(100))
            .padding_x(lerp(m, 18.0, 22.0))
            .padding_top(lerp(m, 18.0, 22.0))
            .padding_bottom(lerp(m, 14.0, 18.0))
            .gap(10)
            .radius(overlay_radius(m))
            .background(tone(|p| p.surface))
            .shadow(m.overlay_shadow)
    }).unstyled(crate::parts::overlay_surface);
    /// 自定义内容对话框外框（头部 + 滚动内容 + 底部动作条）
    pub static CUSTOM: Part = Part::new("kit.dialog.custom", |m: &Metrics| {
        Style::new()
            .radius(overlay_radius(m))
            .background(tone(|p| p.surface))
            .border(1, tone(|p| p.line))
            .shadow(m.overlay_shadow)
            .clip(true)
    }).unstyled(crate::parts::overlay_surface);
    /// 自定义对话框顶部标题栏
    pub static HEADER: Part = Part::new("kit.dialog.header", |m| {
        Style::new()
            .padding_left(lerp(m, 18.0, 22.0))
            .padding_right(lerp(m, 12.0, 16.0))
            .padding_top(lerp(m, 14.0, 18.0))
            .padding_bottom(lerp(m, 10.0, 12.0))
            .gap(12)
            .align(Align::Center)
    });
    /// 标题
    pub static TITLE: Part = Part::new("kit.dialog.title", |m| words(lerp(m, 14.0, 16.0), 600.0).color(tone(|p| p.text)));
    /// 自定义对话框标题下方的说明
    pub static NOTE: Part = Part::new("kit.dialog.note", |m| words(m.small_font_size, 400.0).color(tone(|p| p.muted)));
    /// 说明
    pub static MESSAGE: Part = Part::new("kit.dialog.message", |m| words(m.font_size, 400.0).color(tone(|p| p.muted)).line_height(1.5));
    /// 自定义对话框滚动正文区
    pub static BODY: Part = Part::new("kit.dialog.body", |m| {
        Style::new().padding_x(lerp(m, 18.0, 22.0)).padding_top(4).padding_bottom(lerp(m, 16.0, 20.0)).gap(lerp(m, 12.0, 16.0))
    });
    /// 确认/输入对话框按钮行（极窄屏自动换行）
    pub static ACTIONS: Part = Part::new("kit.dialog.actions", |_| Style::new().gap(8).wrap(true).justify(Justify::End).margin_top(8));
    /// 自定义对话框底部动作条覆写
    pub static CUSTOM_ACTIONS: Part = Part::new("kit.dialog.custom_actions", |m| {
        Style::new().padding_x(lerp(m, 18.0, 22.0)).padding_y(lerp(m, 10.0, 12.0)).background(tone(|p| p.surface))
    });
}

/// 气泡面板（[`crate::popover`]、[`crate::PopoverExt`]）
pub mod popover {
    use super::*;

    /// 弹出的自定义卡片：表面色、细边框、浮层投影（按 Metrics 推导最小宽度防止弹出抖动，内容更宽时自然撑开）
    pub static ROOT: Part = Part::new("kit.popover", |m: &Metrics| {
        Style::new()
            .min_width((m.control_height * 6.0).round())
            .padding(lerp(m, 12.0, 14.0))
            .gap(lerp(m, 8.0, 10.0))
            .radius(m.panel_radius)
            .background(tone(|p| p.surface))
            .border(1, tone(|p| p.line))
            .shadow(m.overlay_shadow)
            .color(tone(|p| p.text))
            .font_size(m.font_size)
    }).unstyled(crate::parts::overlay_surface);
}

/// 轻提示（[`crate::toast`]、[`crate::Toast`]）
pub mod toast {
    use super::*;

    /// 几条叠在一起的纵向堆叠容器（对齐方式由 [`crate::ToastPosition`] 决定）
    pub static STACK: Part = Part::new("kit.toast.stack", |_| Style::new().gap(8));
    /// 一条轻提示：圆角跟随当前外观弧度（锐角为 0，普通圆角为 `panel_radius`，胶囊风格为全圆胶囊）
    pub static ROOT: Part = Part::new("kit.toast", |m| {
        let r = if m.radius <= 0.0 {
            0.0
        } else if is_pill(m) {
            999.0
        } else {
            m.panel_radius
        };
        Style::new()
            .padding_x(12)
            .padding_y(8)
            .gap(8)
            .radius(r)
            .align(Align::Center)
            .background(tone(|p| p.text))
            .color(tone(|p| p.background))
            .font_size(m.font_size - 1.0)
            .shadow(m.overlay_shadow)
    }).unstyled(crate::parts::overlay_surface);
    /// 强调语义轻提示（叠在 `ROOT` 之上）
    pub static TONE_ACCENT: Part = Part::new("kit.toast.tone_accent", |_| {
        Style::new().background(tone(|p| p.surface)).color(tone(|p| p.text)).border(1, tone(|p| p.accent))
    });
    /// 成功语义轻提示（叠在 `ROOT` 之上）
    pub static TONE_SUCCESS: Part = Part::new("kit.toast.tone_success", |_| {
        Style::new().background(tone(|p| p.surface)).color(tone(|p| p.text)).border(1, tone(|p| p.success))
    });
    /// 警告语义轻提示（叠在 `ROOT` 之上）
    pub static TONE_WARNING: Part = Part::new("kit.toast.tone_warning", |_| {
        Style::new().background(tone(|p| p.surface)).color(tone(|p| p.text)).border(1, tone(|p| p.warning))
    });
    /// 危险/错误语义轻提示（叠在 `ROOT` 之上）
    pub static TONE_DANGER: Part = Part::new("kit.toast.tone_danger", |_| {
        Style::new().background(tone(|p| p.surface)).color(tone(|p| p.text)).border(1, tone(|p| p.danger))
    });
    /// 前置图标容器
    pub static ICON: Part = Part::new("kit.toast.icon", |_| Style::new().size(16, 16).shrink(0).align(Align::Center).justify(Justify::Center));
    /// 提示文字
    pub static TEXT: Part = Part::new("kit.toast.text", |_| Style::new().shrink(1).min_width(0));
    /// 轻提示内的操作按钮（如“撤销”“查看”）：克制淡强调底，悬停转为实底，圆角按当前主题弧度推导
    pub static ACTION: Part = Part::new("kit.toast.action", |m| {
        Style::new()
            .height(24)
            .padding_x(10)
            .radius(scaled_radius(m, 24.0))
            .shrink(0)
            .align(Align::Center)
            .justify(Justify::Center)
            .font_size(m.small_font_size)
            .font_weight(600.0)
            .background(tone(|p| p.accent_soft))
            .color(tone(|p| p.accent_text))
            .hovered(|s| s.background(tone(|p| p.accent)).color(tone(|p| p.on_accent)))
            .pressed(|s| s.background(tone(|p| p.accent_pressed)).color(tone(|p| p.on_accent)))
    });
    /// 轻提示右侧关闭按钮（与操作按钮同高 24px，使上/右/下三边均为 8px 等距；圆角按当前主题统一弧度推导）
    pub static CLOSE: Part = Part::new("kit.toast.close", |m| {
        Style::new()
            .size(24, 24)
            .radius(scaled_radius(m, 24.0))
            .shrink(0)
            .align(Align::Center)
            .justify(Justify::Center)
            .opacity(0.75)
            .hovered(|s| s.opacity(1.0).background(tone(|p| p.fill)))
    });
}

/// 侧边抽屉（[`crate::drawer`]）
pub mod drawer {
    use super::*;

    /// 整块：贴着窗口右边，从上到下。宽度由 `Drawer::width` 定
    pub static ROOT: Part = Part::new("kit.drawer", |m: &Metrics| Style::new().max_width(pct(100)).background(tone(|p| p.surface)).shadow(m.overlay_shadow)).unstyled(crate::parts::overlay_surface);
    /// 顶上：标题、说明、叉
    pub static HEADER: Part = Part::new("kit.drawer.header", |m| Style::new().shrink(0).padding_left(lerp(m, 20.0, 28.0)).padding_right(16).padding_top(lerp(m, 14.0, 18.0)).padding_bottom(6).gap(12).align(Align::Center));
    /// 标题
    pub static TITLE: Part = Part::new("kit.drawer.title", |m| words(lerp(m, 16.0, 18.0), 600.0).color(tone(|p| p.text)));
    /// 标题下面的说明
    pub static NOTE: Part = Part::new("kit.drawer.note", |m| words(lerp(m, 12.0, 13.0), 400.0).color(tone(|p| p.muted)));
    /// 滚动的内容
    pub static BODY: Part = Part::new("kit.drawer.body", |m| Style::new().padding_x(lerp(m, 20.0, 28.0)).padding_y(12).gap(lerp(m, 14.0, 18.0)));
    /// 底部的动作条：叠在动作条自己的样子上
    pub static ACTIONS: Part = Part::new("kit.drawer.actions", |_| Style::new().background(Color::TRANSPARENT));
}

/// 菜单（[`crate::MenuExt`]）
pub mod menu {
    use super::*;

    /// 弹出的那一块：表面色、淡描边、浮层的投影（按 Metrics 推导最小宽度防止弹出抖动，内容更宽时自然撑开）
    pub static LIST: Part = Part::new("kit.menu", |m| {
        Style::new()
            .min_width((m.control_height * 6.0).round())
            .padding(4)
            .gap(1)
            .radius(m.panel_radius)
            .background(tone(|p| p.surface))
            .border(1, tone(|p| p.line))
            .shadow(m.overlay_shadow)
            .color(tone(|p| p.text))
            .font_size(m.font_size)
    }).unstyled(crate::parts::overlay_surface);
    /// 一项：悬停、键盘焦点在上面或子菜单展开（`selected`）时铺中性的底（内圆角与菜单框同心）
    pub static ITEM: Part = Part::new("kit.menu.item", |m| {
        let faded = m.disabled_opacity;
        Style::new()
            .height(m.control_height)
            .padding_x(10)
            .gap(8)
            .radius(inner_radius(m.panel_radius, 4.0, m.control_height))
            .align(Align::Center)
            .hovered(|s| s.background(tone(|p| p.fill)))
            .focused(|s| s.background(tone(|p| p.fill)))
            .selected(|s| s.background(tone(|p| p.fill)))
            .pressed(|s| s.background(tone(|p| p.fill_pressed)))
            .disabled(|s| s.opacity(faded).background(Color::TRANSPARENT))
    });
    /// 菜单项前置图标/勾选槽（有图标或勾选项时统一占位对齐）
    pub static ICON: Part = Part::new("kit.menu.icon", |_| Style::new().size(16, 16).shrink(0).align(Align::Center).justify(Justify::Center).color(tone(|p| p.muted)));
    /// 同时含图标和勾选态时的尾随对勾槽
    pub static CHECK: Part = Part::new("kit.menu.check", |_| Style::new().size(14, 14).shrink(0).align(Align::Center).justify(Justify::Center).color(tone(|p| p.accent_text)));
    /// 子菜单项右侧的小箭头
    pub static CHEVRON: Part = Part::new("kit.menu.chevron", |_| Style::new().shrink(0).color(tone(|p| p.placeholder)));
    /// 菜单分组小标题
    pub static HEADER: Part = Part::new("kit.menu.header", |m| {
        words(m.small_font_size - 0.5, 600.0).color(tone(|p| p.placeholder)).padding_x(10).padding_top(6).padding_bottom(3)
    });
    /// 危险的一项：叠在一项上面
    pub static DANGER: Part = Part::new("kit.menu.danger", |_| {
        Style::new().color(tone(|p| p.danger)).hovered(|s| s.background(tone(|p| p.danger_soft))).focused(|s| s.background(tone(|p| p.danger_soft)))
    });
    /// 右边的快捷键
    pub static SHORTCUT: Part = Part::new("kit.menu.shortcut", |m| words(m.small_font_size, 400.0).color(tone(|p| p.placeholder)).margin_left(12));
    /// 分隔线
    pub static SEPARATOR: Part = Part::new("kit.menu.separator", |_| Style::new().height(1).shrink(0).margin_top(4).margin_bottom(4).margin_left(6).margin_right(6).background(tone(|p| p.line)));
}

/// 命令面板（[`crate::commands`]）
pub mod palette {
    use super::*;

    /// 整块：窗口上方中间
    pub static ROOT: Part = Part::new("kit.palette", |m: &Metrics| {
        Style::new().width(560).max_width(pct(100)).radius(overlay_radius(m)).background(tone(|p| p.surface)).border(1, tone(|p| p.line)).shadow(m.overlay_shadow).clip(true)
    }).unstyled(crate::parts::overlay_surface);
    /// 顶上输入的一行
    pub static SEARCH: Part = Part::new("kit.palette.search", |m| Style::new().height(lerp(m, 40.0, 48.0)).shrink(0).padding_x(lerp(m, 12.0, 16.0)).gap(10).align(Align::Center));
    /// 输入框：没有自己的底和描边
    pub static INPUT: Part = Part::new("kit.palette.input", |m| search::INPUT.style().font_size(m.font_size + 1.0));
    /// 输入和列表之间的细线
    pub static LINE: Part = Part::new("kit.palette.line", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
    /// 分组标题行高（由度量推导，与虚拟列表槽位高度一致）
    pub(crate) fn group_height(m: &Metrics) -> f32 {
        (m.small_font_size * 1.4).ceil() + 12.0
    }
    /// 命令条目行高（由度量推导，与虚拟列表槽位高度一致）
    pub(crate) fn item_height(m: &Metrics) -> f32 {
        m.control_height + 4.0
    }
    /// 找到的命令
    pub static LIST: Part = Part::new("kit.palette.list", |_| Style::new().padding(6).gap(1));
    /// 一组的标题
    pub static GROUP: Part = Part::new("kit.palette.group", |m| {
        words(m.small_font_size, 400.0).height(group_height(m)).color(tone(|p| p.placeholder)).padding_x(10).padding_top(8).padding_bottom(4)
    });
    /// 一条命令：选中的是回车会执行的那条（内圆角与命令面板外框同心）
    pub static ITEM: Part = Part::new("kit.palette.item", |m| {
        let h = item_height(m);
        Style::new()
            .height(h)
            .padding_x(10)
            .gap(10)
            .radius(inner_radius(overlay_radius(m), 6.0, h))
            .align(Align::Center)
            .color(tone(|p| p.text))
            .font_size(m.font_size)
            .selected(|s| s.background(tone(|p| p.fill)))
    }).unstyled(crate::parts::selection);
    /// 命令的图标
    pub static ICON: Part = Part::new("kit.palette.icon", |_| Style::new().size(16, 16).shrink(0).align(Align::Center).justify(Justify::Center).color(tone(|p| p.muted)));
    /// 命令的名字
    pub static LABEL: Part = Part::new("kit.palette.label", |_| Style::new().grow(1).min_width(0).max_lines(1));
    /// 右边的快捷键
    pub static SHORTCUT: Part = Part::new("kit.palette.shortcut", |m| words(m.small_font_size, 400.0).color(tone(|p| p.placeholder)).shrink(0));
    /// 没找到时的一句
    pub static NOTHING: Part = Part::new("kit.palette.nothing", |m| words(m.font_size, 400.0).color(tone(|p| p.muted)).padding_x(16).padding_y(28).text_align(TextAlign::Center));
}
