//! 状态、反馈与加载相关部位：`badge`、`tag`、`avatar`、`banner`、`loading`。

use aureole::prelude::*;
use aureole::theme::{Part, tone};

use crate::Tone;

use super::{clamped_radius, lerp, words};

/// 徽标（[`crate::badge`]）：形状由 `ROOT` 定，各语义色调默认配色由 `NEUTRAL`/`ACCENT`/`SUCCESS`/`WARNING`/`DANGER` 提供；
/// 覆写 `ROOT` 的背景/文字色可统一覆盖全部色调
pub mod badge {
    use super::*;

    /// 实底的小胶囊（形状与字号）
    pub static ROOT: Part = Part::new("kit.badge", |m| {
        let h = lerp(m, 16.0, 18.0);
        Style::new().min_width(h).height(h).padding_x(lerp(m, 5.0, 6.0)).radius(h / 2.0).align(Align::Center).justify(Justify::Center).shrink(0).font_size(lerp(m, 10.0, 11.0)).font_weight(600.0).tabular_numbers(true)
    });
    /// 中性色调默认配色
    pub static NEUTRAL: Part = Part::new("kit.badge.neutral", |_| {
        Style::new().background(tone(|p| Tone::Neutral.solid(p).0)).color(tone(|p| Tone::Neutral.solid(p).1))
    });
    /// 强调色调默认配色
    pub static ACCENT: Part = Part::new("kit.badge.accent", |_| {
        Style::new().background(tone(|p| Tone::Accent.solid(p).0)).color(tone(|p| Tone::Accent.solid(p).1))
    });
    /// 成功色调默认配色
    pub static SUCCESS: Part = Part::new("kit.badge.success", |_| {
        Style::new().background(tone(|p| Tone::Success.solid(p).0)).color(tone(|p| Tone::Success.solid(p).1))
    });
    /// 警告色调默认配色
    pub static WARNING: Part = Part::new("kit.badge.warning", |_| {
        Style::new().background(tone(|p| Tone::Warning.solid(p).0)).color(tone(|p| Tone::Warning.solid(p).1))
    });
    /// 危险色调默认配色
    pub static DANGER: Part = Part::new("kit.badge.danger", |_| {
        Style::new().background(tone(|p| Tone::Danger.solid(p).0)).color(tone(|p| Tone::Danger.solid(p).1))
    });

    /// 按语义色调取对应的配色部位
    pub(crate) fn for_tone(tone: Tone) -> &'static Part {
        match tone {
            Tone::Neutral => &NEUTRAL,
            Tone::Accent => &ACCENT,
            Tone::Success => &SUCCESS,
            Tone::Warning => &WARNING,
            Tone::Danger => &DANGER,
        }
    }
}

/// 标签（[`crate::tag`]）：形状由 `ROOT` 定，各语义色调默认配色由 `NEUTRAL`/`ACCENT`/`SUCCESS`/`WARNING`/`DANGER` 提供；
/// 覆写 `ROOT` 的背景/文字色可统一覆盖全部色调
pub mod tag {
    use super::*;

    /// 淡底的小块（形状与字号）
    pub static ROOT: Part = Part::new("kit.tag", |m| {
        let h = lerp(m, 20.0, 22.0);
        Style::new().height(h).padding_x(lerp(m, 6.0, 8.0)).radius(clamped_radius(m.radius, h)).align(Align::Center).justify(Justify::Center).shrink(0).font_size(lerp(m, 11.0, 12.0)).font_weight(500.0)
    });
    /// 中性色调默认配色
    pub static NEUTRAL: Part = Part::new("kit.tag.neutral", |_| {
        Style::new().background(tone(|p| Tone::Neutral.soft(p).0)).color(tone(|p| Tone::Neutral.soft(p).1))
    });
    /// 强调色调默认配色
    pub static ACCENT: Part = Part::new("kit.tag.accent", |_| {
        Style::new().background(tone(|p| Tone::Accent.soft(p).0)).color(tone(|p| Tone::Accent.soft(p).1))
    });
    /// 成功色调默认配色
    pub static SUCCESS: Part = Part::new("kit.tag.success", |_| {
        Style::new().background(tone(|p| Tone::Success.soft(p).0)).color(tone(|p| Tone::Success.soft(p).1))
    });
    /// 警告色调默认配色
    pub static WARNING: Part = Part::new("kit.tag.warning", |_| {
        Style::new().background(tone(|p| Tone::Warning.soft(p).0)).color(tone(|p| Tone::Warning.soft(p).1))
    });
    /// 危险色调默认配色
    pub static DANGER: Part = Part::new("kit.tag.danger", |_| {
        Style::new().background(tone(|p| Tone::Danger.soft(p).0)).color(tone(|p| Tone::Danger.soft(p).1))
    });

    /// 按语义色调取对应的配色部位
    pub(crate) fn for_tone(tone: Tone) -> &'static Part {
        match tone {
            Tone::Neutral => &NEUTRAL,
            Tone::Accent => &ACCENT,
            Tone::Success => &SUCCESS,
            Tone::Warning => &WARNING,
            Tone::Danger => &DANGER,
        }
    }
}

/// 头像（[`crate::avatar`]）：大小、底色由头像自己定，这里是剩下的
pub mod avatar {
    use super::*;

    /// 圆，内容居中，裁掉外面
    pub static ROOT: Part = Part::new("kit.avatar", |_| Style::new().shrink(0).align(Align::Center).justify(Justify::Center).clip(true));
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
    pub static SKELETON: Part = Part::new("kit.loading.skeleton", |m| {
        let h = m.font_size;
        Style::new().width(pct(100)).height(h).radius(clamped_radius(m.radius, h)).background(tone(|p| p.fill_pressed))
    }).unstyled(|s, _| s.background(tone(|p| p.fill_pressed)));
}

/// 提示横幅（[`crate::banner`]）：形状由 `ROOT`/`ICON` 定，各色调底色与图标色由对应色调部位提供；
/// 覆写 `ROOT` 或 `ICON` 的颜色可统一覆盖全部色调
pub mod banner {
    use super::*;

    /// 一条：图标、文字、按钮、叉（左侧与 16px 图标上/左/下等距；右侧默认同左，有按钮或关闭键时用 [`TRAILING`] 收齐到与按钮上/下等距）
    pub static ROOT: Part = Part::new("kit.banner", |m| {
        let side = ((m.control_height + 12.0 - 16.0) * 0.5).max(8.0);
        Style::new().min_height(m.control_height + 12.0).padding_left(side).padding_right(side).padding_y(6).gap(10).radius(m.panel_radius).align(Align::Center)
    });
    /// 中性色调横幅底色
    pub static NEUTRAL: Part = Part::new("kit.banner.neutral", |_| Style::new().background(tone(|p| Tone::Neutral.soft(p).0)));
    /// 强调色调横幅底色
    pub static ACCENT: Part = Part::new("kit.banner.accent", |_| Style::new().background(tone(|p| Tone::Accent.soft(p).0)));
    /// 成功色调横幅底色
    pub static SUCCESS: Part = Part::new("kit.banner.success", |_| Style::new().background(tone(|p| Tone::Success.soft(p).0)));
    /// 警告色调横幅底色
    pub static WARNING: Part = Part::new("kit.banner.warning", |_| Style::new().background(tone(|p| Tone::Warning.soft(p).0)));
    /// 危险色调横幅底色
    pub static DANGER: Part = Part::new("kit.banner.danger", |_| Style::new().background(tone(|p| Tone::Danger.soft(p).0)));
    /// 右侧带按钮或关闭键时叠在 [`ROOT`] 上：右边距收齐到 6，与控件的上/下留白一致
    pub static TRAILING: Part = Part::new("kit.banner.trailing", |_| Style::new().padding_right(6));
    /// 左边的图标（尺寸；各色调默认色由 `ICON_*` 提供）
    pub static ICON: Part = Part::new("kit.banner.icon", |_| Style::new().size(16, 16).shrink(0));
    /// 中性色调图标色
    pub static ICON_NEUTRAL: Part = Part::new("kit.banner.icon.neutral", |_| Style::new().color(tone(|p| Tone::Neutral.soft(p).1)));
    /// 强调色调图标色
    pub static ICON_ACCENT: Part = Part::new("kit.banner.icon.accent", |_| Style::new().color(tone(|p| Tone::Accent.soft(p).1)));
    /// 成功色调图标色
    pub static ICON_SUCCESS: Part = Part::new("kit.banner.icon.success", |_| Style::new().color(tone(|p| Tone::Success.soft(p).1)));
    /// 警告色调图标色
    pub static ICON_WARNING: Part = Part::new("kit.banner.icon.warning", |_| Style::new().color(tone(|p| Tone::Warning.soft(p).1)));
    /// 危险色调图标色
    pub static ICON_DANGER: Part = Part::new("kit.banner.icon.danger", |_| Style::new().color(tone(|p| Tone::Danger.soft(p).1)));
    /// 右边的按钮和叉：窄的时候不被文字挤小（文字自己折行）
    pub static CONTROL: Part = Part::new("kit.banner.control", |_| Style::new().shrink(0));
    /// 标题和补充：放得下时在一行里
    pub static TEXTS: Part = Part::new("kit.banner.texts", |_| Style::new().grow(1).min_width(0).gap(8).wrap(true).align(Align::Center));
    /// 标题
    pub static TITLE: Part = Part::new("kit.banner.title", |m| words(m.font_size, 600.0).color(tone(|p| p.text)));
    /// 补充
    pub static NOTE: Part = Part::new("kit.banner.note", |m| words(m.font_size, 400.0).color(tone(|p| p.muted)));
}

/// 数字滚动（[`crate::rolling_number`]）：默认不硬设字号与颜色，全部从上下文继承
pub mod rolling_number {
    use super::*;

    /// 根元素
    pub static ROOT: Part = Part::new("kit.rolling_number", |_| Style::new().shrink(0));
}
