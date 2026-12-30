//! 基础控件的部位：每个控件里的每一块一个 [`Part`]，默认的样子按外观的尺寸（[`Metrics`]）建，
//! 颜色读调色板（[`tone`]），跟着外观的深浅、强调色变。外观（[`aureole_core::theme::Theme::part`]）按部位改，
//! 一处改了所有这种控件一起变；只改一个控件时用控件上对应的方法（`.style(&s)`、`Slider::thumb_style(&s)`……），它在外观的上面。
//!
//! 一个控件一个模块，`ROOT` 是控件最外面的元素，其余是里面的部位（和控件上 `.xxx_style(..)` 的名字对应）。
//! 输入框是核心的元素，它的部位也列在这里（[`field`]、[`text_field`]、[`text_area`]）。
//! 默认的样子朴素：中性的灰加一个强调色，1 像素细线、小圆角；**没有动画**，状态一变立即换（要动画就在外观里给部位加过渡）。
//!
//! ```
//! use aureole_core::prelude::*;
//! use aureole_core::theme::{Theme, tone};
//! use aureole_controls::parts;
//!
//! let theme = Theme::new()
//!     .part(&parts::button::ROOT, |s| s.padding_x(16).font_weight(500.0))
//!     .part(&parts::checkbox::BOX, |s| s.radius(5))
//!     .part(&parts::select::LIST, |s| s.background(tone(|p| p.background)));
//! ```

use aureole_core::theme::{FIELD, Metrics, tone};
use aureole_core::{Align, Color, Direction, Justify, Shadow, Style, max_content, pct};

pub use aureole_core::theme::Part;

// 无装饰时只剩表示状态、数值或遮挡下层内容所必需的绘制。
// 仍通过部位提供，保证外观层和实例的显式样式能够改写它们。
fn outline(s: Style, _: &Metrics) -> Style {
    s.border(1, tone(|p| p.text))
}

fn mark(s: Style, _: &Metrics) -> Style {
    s.background(tone(|p| p.text))
}

fn track(s: Style, _: &Metrics) -> Style {
    s.background(tone(|p| p.track))
}

fn popup(s: Style, _: &Metrics) -> Style {
    s.background(tone(|p| p.background))
}

fn selection(s: Style, _: &Metrics) -> Style {
    s.selected(|s| s.background(tone(|p| p.fill_pressed)))
        .focused(|s| s.border(1, tone(|p| p.text)))
}

/// 禁用时变淡
fn dim(m: &Metrics) -> Style {
    let faded = m.disabled_opacity;
    Style::new().disabled(|s| s.opacity(faded))
}

/// 复选框、开关的外壳：一行，按内容的宽度，禁用时变淡
fn toggle_root(m: &Metrics) -> Style {
    dim(m).gap(8).align(Align::Center).width(max_content()).max_width(pct(100)).radius(m.radius).font_size(m.font_size)
}

/// 勾选框、单选圆：表面的底、显眼一点的描边，勾上时强调色实底
fn indicator() -> Style {
    Style::new()
        .size(16, 16)
        .shrink(0)
        .align(Align::Center)
        .justify(Justify::Center)
        .background(tone(|p| p.surface))
        .border(1, tone(|p| p.indicator))
        .color(tone(|p| p.on_accent))
        .hovered(|s| s.border_color(tone(|p| p.muted)))
        .pressed(|s| s.background(tone(|p| p.fill_pressed)))
        .checked(|s| {
            s.background(tone(|p| p.accent))
                .border_color(tone(|p| p.accent))
                .hovered(|s| s.background(tone(|p| p.accent_hover)).border_color(tone(|p| p.accent_hover)))
                .pressed(|s| s.background(tone(|p| p.accent_pressed)).border_color(tone(|p| p.accent_pressed)))
        })
}

/// 输入框里嵌着的文字框（数字输入、日期时间颜色选择）：没有自己的底和描边，外框画
fn embedded_field(m: &Metrics) -> Style {
    Style::new()
        .height(m.control_height - 2.0)
        .grow(1)
        .min_width(0)
        .radius(0)
        .background(Color::TRANSPARENT)
        .border(0, Color::TRANSPARENT)
        .focused(|s| s.border_color(Color::TRANSPARENT))
        .hovered(|s| s.border_color(Color::TRANSPARENT))
        .disabled(|s| s.background(Color::TRANSPARENT).opacity(1.0))
}

/// 内框从外沿退进多少，圆角就扣去多少。
fn inner_radius(outer: f32, inset: f32) -> f32 {
    (outer - inset).max(0.)
}

/// 输入框外框里的小按钮（数字输入的加减、日期时间选择打开面板）
fn embedded_button(m: &Metrics) -> Style {
    Style::new()
        .size(m.control_height - 2.0, m.control_height - 2.0)
        .shrink(0)
        .radius(inner_radius(m.radius, 1.0))
        .align(Align::Center)
        .justify(Justify::Center)
        .hovered(|s| s.background(tone(|p| p.fill)))
        .pressed(|s| s.background(tone(|p| p.fill_pressed)))
        .disabled(|s| s.color(tone(|p| p.placeholder)))
}

/// 浮在上面的面板（日历、时间、颜色）：表面的底、淡描边，高度按内容（和更高的东西并排放时不被拉高）
fn panel(m: &Metrics) -> Style {
    Style::new()
        .padding(8)
        .radius(m.panel_radius)
        .height(max_content())
        .background(tone(|p| p.surface))
        .border(1, tone(|p| p.line))
        .color(tone(|p| p.text))
        .font_size(m.font_size)
}

/// 悬停、按下时铺中性的底（日历的一天、时间的一项、表格的一行……）
fn hover_fill(style: Style) -> Style {
    style.hovered(|s| s.background(tone(|p| p.fill))).pressed(|s| s.background(tone(|p| p.fill_pressed)))
}

/// 输入框（核心的元素）：单行、多行共用的框，下拉框、数字输入、日期时间选择也以它为底
pub mod field {
    pub use aureole_core::theme::FIELD as ROOT;
}

/// 单行输入框（`text_field`）
pub mod text_field {
    pub use aureole_core::theme::TEXT_FIELD as ROOT;
}

/// 多行输入框（`text_area`）
pub mod text_area {
    pub use aureole_core::theme::TEXT_AREA as ROOT;
}

/// 按钮（[`crate::button`]）
pub mod button {
    use super::*;

    /// 高一个控件、左右 12、按内容的宽度；表面的底加控件的描边，悬停、按下时铺中性的底；禁用时变淡
    pub static ROOT: Part = Part::new("button", |m| {
        let faded = m.disabled_opacity;
        Style::new()
            .height(m.control_height)
            .padding_x(12)
            .gap(6)
            .radius(m.radius)
            .align(Align::Center)
            .justify(Justify::Center)
            .width(max_content())
            .max_width(pct(100))
            .clip(true)
            .background(tone(|p| p.surface))
            .border(1, tone(|p| p.border))
            .color(tone(|p| p.text))
            .font_size(m.font_size)
            .hovered(|s| s.background(tone(|p| p.fill)).border_color(tone(|p| p.border_hover)))
            .pressed(|s| s.background(tone(|p| p.fill_pressed)).border_color(tone(|p| p.border_hover)))
            .disabled(|s| s.opacity(faded))
    });
}

/// 标签（[`crate::label`]）
pub mod label {
    use super::*;

    /// 正文颜色、控件的字号
    pub static ROOT: Part = Part::new("label", |m| Style::new().color(tone(|p| p.text)).font_size(m.font_size));
}

/// 复选框（[`crate::Checkbox`]）
pub mod checkbox {
    use super::*;

    /// 外壳：方框和文字排成一行
    pub static ROOT: Part = Part::new("checkbox", toggle_root);
    /// 方框（`indicator_style`）：勾上、半选时强调色实底
    pub static BOX: Part = Part::new("checkbox.box", |m| indicator().radius(if m.radius <= 0.0 { 0.0 } else { m.radius.min(4.0) })).unstyled(outline);
    /// 勾和横线（`mark_style`）：颜色继承方框的文字颜色，平时透明、勾选时显示
    pub static MARK: Part = Part::new("checkbox.mark", |_| Style::new().opacity(0.0).checked(|s| s.opacity(1.0)));
}

/// 开关（[`crate::Switch`]）
pub mod switch {
    use super::*;

    /// 外壳：轨道和文字排成一行
    pub static ROOT: Part = Part::new("switch", toggle_root);
    /// 轨道（`track_style`）：关着是中性的轨道色，开着是强调色
    pub static TRACK: Part = Part::new("switch.track", |_| {
        Style::new()
            .size(32, 18)
            .align(Align::Center)
            .shrink(0)
            .padding(2)
            .radius(9)
            .background(tone(|p| p.track))
            .hovered(|s| s.background(tone(|p| p.track_hover)))
            .pressed(|s| s.background(tone(|p| p.track_pressed)))
            .checked(|s| {
                s.justify(Justify::End).background(tone(|p| p.accent))
                    .hovered(|s| s.background(tone(|p| p.accent_hover)))
                    .pressed(|s| s.background(tone(|p| p.accent_pressed)))
            })
    }).unstyled(outline);
    /// 圆点（`thumb_style`）：关着白色，开着移到右边、用强调色上的颜色
    pub static THUMB: Part = Part::new("switch.thumb", |_| {
        Style::new().size(14, 14).radius(7).background(Color::WHITE).checked(|s| s.background(tone(|p| p.on_accent)))
    }).unstyled(mark);
}

/// 单选组（[`crate::RadioGroup`]）
pub mod radio {
    use super::*;

    /// 竖着排的外壳
    pub static GROUP: Part = Part::new("radio", |m| {
        dim(m).gap(8).width(max_content()).max_width(pct(100)).align(Align::Start).radius(m.radius).font_size(m.font_size)
    });
    /// 横排单选项不够一行时整项换行。
    pub static ROW: Part = Part::new("radio.row", |m| {
        dim(m).direction(Direction::Row).wrap(true).gap(16).gap_y(8).width(max_content()).max_width(pct(100)).align(Align::Center).radius(m.radius).font_size(m.font_size)
    });
    /// 一项：圆和文字（`item_style`）
    pub static ITEM: Part = Part::new("radio.item", |_| Style::new().gap(8).min_width(0).max_width(pct(100)).align(Align::Center));
    /// 圆（`indicator_style`）：选中时强调色实底
    pub static CIRCLE: Part = Part::new("radio.circle", |_| indicator().radius(8)).unstyled(|s, m| outline(s, m).radius(8));
    /// 圆里的点（`mark_style`）：尺寸、圆角与配色统一由部位控制，平时透明、选中时显示
    pub static MARK: Part = Part::new("radio.mark", |_| {
        Style::new().size(6, 6).radius(3).background(tone(|p| p.on_accent)).opacity(0.0).checked(|s| s.opacity(1.0))
    }).unstyled(|s, m| mark(s, m).radius(3));
}

/// 分段选择（[`crate::Segmented`]）
pub mod segmented {
    use super::*;

    /// 外壳：中性的底，高一个控件
    pub static ROOT: Part = Part::new("segmented", |m| {
        dim(m)
            .direction(Direction::Row)
            .height(m.control_height)
            .padding(2)
            .gap(2)
            .radius(m.radius)
            .width(max_content())
            .max_width(pct(100))
            .background(tone(|p| p.fill))
            .font_size(m.font_size)
    });
    /// 一段（`item_style`）：次要文字，悬停和选中时正文颜色
    pub static ITEM: Part = Part::new("segmented.item", |m| {
        Style::new()
            .grow(1)
            .min_width(0)
            .padding_x(2)
            .radius(inner_radius(m.radius, 2.0))
            .align(Align::Center)
            .justify(Justify::Center)
            .color(tone(|p| p.muted))
            .hovered(|s| s.color(tone(|p| p.text)))
            .checked(|s| s.color(tone(|p| p.text)))
    });
    /// 选中那一段下面的块（`indicator_style`）：表面的底加淡描边
    pub static INDICATOR: Part = Part::new("segmented.indicator", |m| Style::new().radius(inner_radius(m.radius, 2.0)).background(tone(|p| p.surface)).border(1, tone(|p| p.line))).unstyled(outline);
}

/// 下拉选择（[`crate::Select`]）
pub mod select {
    use super::*;

    pub(crate) const MAX_LIST_HEIGHT: f32 = 300.0;

    pub(crate) fn option_height(m: &Metrics) -> f32 {
        m.control_height - 2.0
    }

    /// 框（`.style(..)`）：以输入框的框为底，打开时描边换成强调色
    pub static ROOT: Part = Part::new("select", |m| {
        FIELD.style().height(m.control_height).padding_x(8).gap(8).align(Align::Center).width(m.control_height * 4.).max_width(pct(100)).open(|s| s.border_color(tone(|p| p.accent)))
    });
    /// 框右边的箭头（`arrow_style`）
    pub static ARROW: Part = Part::new("select.arrow", |_| Style::new().size(12, 12).shrink(0).color(tone(|p| p.muted)));
    /// 弹出的列表（`list_style`）：表面的底、淡描边、浮层的投影
    pub static LIST: Part = Part::new("select.list", |m| {
        Style::new()
            .padding(4)
            .radius(m.panel_radius)
            .background(tone(|p| p.surface))
            .border(1, tone(|p| p.line))
            .shadow(m.overlay_shadow)
            .color(tone(|p| p.text))
            .font_size(m.font_size)
            .max_height(MAX_LIST_HEIGHT)
    }).unstyled(popup);
    /// 列表里的一项（`option_style`）：键盘、指针在上面时强调色的淡底，当前的值用强调色；圆角与列表外框保持同心
    pub static OPTION: Part = Part::new("select.option", |m| {
        Style::new()
            .height(option_height(m))
            .padding_x(8)
            .gap(8)
            .radius(inner_radius(m.panel_radius, 4.0))
            .align(Align::Center)
            .color(tone(|p| p.text))
            .focused(|s| s.background(tone(|p| p.accent_soft)))
            .pressed(|s| s.background(tone(|p| p.accent_soft_pressed)))
            .selected(|s| s.color(tone(|p| p.accent_text)))
    }).unstyled(|s, _| s.focused(|s| s.border(1, tone(|p| p.text))));
    /// 当前选项末尾的勾（`mark_style`）：平时透明、选中时显示
    pub static MARK: Part = Part::new("select.mark", |_| Style::new().opacity(0.0).selected(|s| s.opacity(1.0)));
}

/// 滑块（[`crate::Slider`]）
pub mod slider {
    use super::*;

    /// 横着的外壳：宽 200
    pub static ROOT: Part = Part::new("slider", |m| dim(m).width(200).max_width(pct(100)).height(16).radius(8));
    /// 竖着的外壳（`Slider::direction`）：高 200
    pub static ROOT_VERTICAL: Part = Part::new("slider.vertical", |m| dim(m).width(16).height(200).radius(8));
    /// 横着的轨道（`track_style`）
    pub static TRACK: Part = Part::new("slider.track", |_| Style::new().height(4).radius(2).background(tone(|p| p.track))).unstyled(track);
    /// 竖着的轨道
    pub static TRACK_VERTICAL: Part = Part::new("slider.track_vertical", |_| Style::new().width(4).radius(2).background(tone(|p| p.track))).unstyled(track);
    /// 轨道上已经走过的一段（`fill_style`）：强调色
    pub static FILL: Part = Part::new("slider.fill", |_| Style::new().radius(2).background(tone(|p| p.accent))).unstyled(mark);
    /// 圆点（`thumb_style`）：表面的底加描边，悬停、按下时描边换成强调色
    pub static THUMB: Part = Part::new("slider.thumb", |_| {
        Style::new()
            .size(16, 16)
            .radius(8)
            .background(tone(|p| p.surface))
            .border(1, tone(|p| p.indicator))
            .hovered(|s| s.border_color(tone(|p| p.accent)))
            .pressed(|s| s.border_color(tone(|p| p.accent)).background(tone(|p| p.fill)))
    }).unstyled(|s, m| outline(s, m).background(tone(|p| p.background)));
}

/// 进度条（[`crate::ProgressBar`]）
pub mod progress {
    use super::*;

    /// 轨道：宽 200、高 6
    pub static ROOT: Part = Part::new("progress", |_| Style::new().width(200).max_width(pct(100)).height(6).radius(3).background(tone(|p| p.track))).unstyled(track);
    /// 已完成的一段（`fill_style`）：强调色
    pub static FILL: Part = Part::new("progress.fill", |_| Style::new().radius(3).background(tone(|p| p.accent))).unstyled(mark);
}

/// 数字输入（[`crate::NumberField`]）
pub mod number {
    use super::*;

    use aureole_core::{GridAreas, Stroke, Track, VectorPath, auto, fr, property};

    /// 外框，输入框有焦点时描边换成强调色。
    pub static ROOT: Part = Part::new("number", |m| {
        FIELD.style().height(m.control_height).width(max_content()).max_width(pct(100)).padding(1).align(Align::Stretch)
            .focused(|s| s.border_color(tone(|p| p.accent)))
    });
    /// 输入区占满余宽，右侧两个按钮平分高度。按钮只占半高，按整组的内沿裁剪才能保住胶囊形描边。
    pub static LAYOUT: Part = Part::new("number.layout", |m| {
        let fill = Track::min_max(0, fr(1));
        Style::new().grow(1).min_width(0).clip(true).radius((m.radius - 1.).max(0.))
            .columns([fill, auto().into()])
            .rows([fill; 2])
            .grid_areas(GridAreas::new(["field increase", "field decrease"]).unwrap())
            .align(Align::Stretch)
    });
    /// 输入区的自然宽度容纳约六个等宽数字，外框变宽或变窄时随之伸缩。
    pub static FIELD_TEXT: Part = Part::new("number.field", |m| {
        embedded_field(m).height(auto()).width(m.font_size * 5.0).padding_x(8.0_f32.max(m.radius - 1.0))
    });
    /// 步进按钮（`button_style`），宽度与选择器的内嵌按钮一致。
    pub static BUTTON: Part = Part::new("number.button", |m| embedded_button(m).height(auto()).color(tone(|p| p.text)));

    fn arrow(shape: VectorPath) -> Style {
        Style::new()
            .size(12, 12)
            .shrink(0)
            .set(property::PATH, shape)
            .stroke(Stroke::new(1.5).round())
    }

    /// 上方按钮图标。使用 12 × 12 画布，继承按钮的颜色。
    pub static INCREASE_ICON: Part = Part::new("number.increase_icon", |_| arrow(crate::icons::INCREASE.clone()));
    /// 下方按钮图标。使用 12 × 12 画布，继承按钮的颜色。
    pub static DECREASE_ICON: Part = Part::new("number.decrease_icon", |_| arrow(crate::icons::DECREASE.clone()));
}

/// 日期选择、时间选择、颜色选择的外框（[`crate::DatePicker`]、[`crate::TimePicker`]、[`crate::ColorPicker`] 共用）
pub mod picker {
    use super::*;

    /// 弹出时用的衬底，独立日历和调色板不需要它。
    pub static POPUP: Part = Part::new("picker.popup", |m| Style::new().shadow(m.overlay_shadow)).unstyled(popup);

    /// 外框：以输入框的框为底，有焦点、打开时描边换成强调色
    pub static ROOT: Part = Part::new("picker", |m| {
        FIELD.style()
            .height(m.control_height)
            .padding(1)
            .align(Align::Center)
            .width(max_content())
            .max_width(pct(100))
            .focused(|s| s.border_color(tone(|p| p.accent)))
            .open(|s| s.border_color(tone(|p| p.accent)))
    });
    /// 里面的文字框（`field_style`）：没有自己的底和描边（日期、时间选择默认宽 104，颜色选择默认宽 136）
    pub static FIELD_TEXT: Part = Part::new("picker.field", |m| embedded_field(m).height(pct(100)).padding_left(8).padding_right(2));
    /// 打开面板的按钮（`button_style`）
    pub static BUTTON: Part = Part::new("picker.button", |m| embedded_button(m).width(aureole_core::auto()).height(pct(100)).aspect_ratio(1.).color(tone(|p| p.muted)));
}

/// 日历（[`crate::Calendar`]，日期选择弹出的面板也是它）
pub mod calendar {
    use super::*;

    /// 面板
    pub static ROOT: Part = Part::new("calendar", |m| panel(m).gap(6).width(max_content()).max_width(pct(100)));
    /// 顶上的一行：月份和翻页按钮
    pub static HEADER: Part = Part::new("calendar.header", |_| Style::new().gap(2).min_height(28).align(Align::Center));
    /// 翻页按钮（`nav_style`）
    pub static NAV: Part = Part::new("calendar.nav", |m| {
        let faded = m.disabled_opacity;
        hover_fill(Style::new().size(26, 26).shrink(0).radius(m.radius).align(Align::Center).justify(Justify::Center).color(tone(|p| p.muted))).disabled(|s| s.opacity(faded))
    });
    /// 星期几（`weekday_style`）：次要文字、小字
    pub static WEEKDAY: Part = Part::new("calendar.weekday", |m| {
        Style::new().size(32, 24).grow(1).min_width(0).align(Align::Center).justify(Justify::Center).color(tone(|p| p.muted)).font_size(m.small_font_size)
    });
    /// 一天（`day_style`）：今天强调色描边，选中的强调色实底，不能选的变淡
    pub static DAY: Part = Part::new("calendar.day", |m| {
        hover_fill(Style::new().size(32, 28).grow(1).min_width(0).radius(m.radius).align(Align::Center).justify(Justify::Center).border(1, Color::TRANSPARENT).color(tone(|p| p.text)))
            .checked(|s| s.border_color(tone(|p| p.accent)))
            .selected(|s| {
                s.background(tone(|p| p.accent))
                    .border_color(tone(|p| p.accent))
                    .color(tone(|p| p.on_accent))
                    .hovered(|s| s.background(tone(|p| p.accent_hover)).border_color(tone(|p| p.accent_hover)))
                    .pressed(|s| s.background(tone(|p| p.accent_pressed)).border_color(tone(|p| p.accent_pressed)))
            })
            .disabled(|s| s.color(tone(|p| p.placeholder)).background(Color::TRANSPARENT).border_color(Color::TRANSPARENT))
    }).unstyled(|s, m| {
        s.checked(|s| s.border(1, tone(|p| p.text)))
            .selected(|s| s.background(tone(|p| p.fill_pressed)))
            .disabled(|s| s.opacity(m.disabled_opacity))
    });
    /// 底下的一行：今天、清除这些按钮
    pub static FOOTER: Part = Part::new("calendar.footer", |_| Style::new().gap(4).justify(Justify::End).align(Align::Center));
    /// 底下的文字按钮（`action_style`，时间选择的"现在""确定"也是它）：强调色的字，悬停时强调色的淡底
    pub static ACTION: Part = Part::new("calendar.action", |m| {
        Style::new()
            .height(26)
            .padding_x(8)
            .font_size(m.font_size - 1.0)
            .background(Color::TRANSPARENT)
            .border_color(Color::TRANSPARENT)
            .color(tone(|p| p.accent_text))
            .hovered(|s| s.background(tone(|p| p.accent_soft)).border_color(Color::TRANSPARENT))
            .pressed(|s| s.background(tone(|p| p.accent_soft_pressed)).border_color(Color::TRANSPARENT))
    });
}

/// 时间选择弹出的面板（[`crate::TimePicker`]），面板本身和底下的按钮用 [`calendar`] 的
pub mod time {
    use super::*;

    /// 一列（时、分、秒）：宽 60，高 224（隐藏窄列内叠加滚动条见 `time_picker`）
    pub static COLUMN: Part = Part::new("time.column", |_| Style::new().width(60).height(224));
    /// 一列里的一项：选中的强调色实底
    pub static ITEM: Part = Part::new("time.item", |m| {
        hover_fill(Style::new().height(28).shrink(0).radius(m.radius).align(Align::Center).justify(Justify::Center).color(tone(|p| p.text)))
            .selected(|s| {
                s.background(tone(|p| p.accent))
                    .color(tone(|p| p.on_accent))
                    .hovered(|s| s.background(tone(|p| p.accent_hover)))
                    .pressed(|s| s.background(tone(|p| p.accent_pressed)))
            })
            .disabled(|s| s.color(tone(|p| p.placeholder)).background(Color::TRANSPARENT))
    }).unstyled(|s, m| selection(s, m).disabled(|s| s.opacity(m.disabled_opacity)));
}

/// 颜色选择（[`crate::ColorPicker`]、[`crate::ColorPanel`]）
pub mod color {
    use super::*;

    /// 面板：宽 264
    pub static PANEL: Part = Part::new("color", |m| panel(m).gap(8).width(264).max_width(pct(100)));
    /// 饱和度、明度的方块
    pub static AREA: Part = Part::new("color.area", |m| Style::new().grow(1).min_width(0).height(150).radius(m.radius));
    /// 色相条
    pub static HUE: Part = Part::new("color.hue", |_| Style::new().width(pct(100)).height(16).align(Align::Center));
    /// 透明度条
    pub static ALPHA: Part = Part::new("color.alpha", |_| Style::new().width(16).shrink(0).align(Align::Center));
    /// 色相、透明度条的轨道（`slider_track_style`）
    pub static SLIDER_TRACK: Part = Part::new("color.slider_track", |_| Style::new().radius(8));
    /// 色相、透明度条上的圆钮（`slider_thumb_style`，叠在滑块默认圆钮之上）
    pub static SLIDER_THUMB: Part = Part::new("color.slider_thumb", |_| Style::new());
    /// 输入框旁边的颜色预览（`preview_style`）：30 见方
    pub static PREVIEW: Part = Part::new("color.preview", |_| Style::new().size(30, 30).shrink(0));
    /// 面板里的颜色值输入框（`value_field_style`）：铺满一行剩余宽度
    pub static VALUE_FIELD: Part = Part::new("color.value_field", |_| Style::new().width(0).grow(1).min_width(0));
    /// 格式切换和数值（`format_style`）
    pub static FORMAT: Part = Part::new("color.format", |_| Style::new().width(max_content()).min_width(0).padding_x(6).gap(2).shrink(0));
    /// 方块、条上的圆点：白边加一圈淡影，在任何颜色上都看得见
    pub static THUMB: Part = Part::new("color.thumb", |_| {
        Style::new().size(14, 14).radius(7).border(2, Color::WHITE).shadow(Shadow::new(0.0, 0.0, 2.0, Color::rgba(0, 0, 0, 0.5)))
    }).unstyled(|s, _| s.border(2, Color::WHITE));
    /// 预设的色块：选中的强调色描边
    pub static SWATCH: Part = Part::new("color.swatch", |m| {
        Style::new()
            .size(20, 20)
            .padding(2)
            .radius(if m.radius <= 0.0 { 0.0 } else { m.radius.min(5.0) })
            .border(1, Color::TRANSPARENT)
            .hovered(|s| s.border_color(tone(|p| p.border_hover)))
            .selected(|s| s.border_color(tone(|p| p.accent)))
    }).unstyled(|s, _| s.selected(|s| s.border(1, tone(|p| p.text))));
}

/// 文件选择（[`crate::FilePicker`]）
pub mod file {
    use super::*;

    /// 文件名变化不挤动邻居。默认宽度随控件度量变化，显式宽度和窄栏都能收窄。
    pub static ROOT: Part = Part::new("file", |m| {
        let pad = 2.0;
        let outer_radius = if m.radius > 0.0 { m.radius + pad } else { 0.0 };
        dim(m)
            .gap(4)
            .align(Align::Center)
            .min_width(0)
            .width((m.control_height * 8.).round())
            .max_width(pct(100))
            .padding(pad)
            .radius(outer_radius)
            .border(1, Color::TRANSPARENT)
            .font_size(m.font_size)
            .open(|s| s.border_color(tone(|p| p.accent)))
    });
    /// 选择文件的按钮（在按钮的样子上改，`button_style`）
    pub static BUTTON: Part = Part::new("file.button", |_| Style::new().shrink(0).max_width(pct(50)).padding_x(6));
    /// 文件名（`label_style`）：没选时是占位文字的颜色
    pub static LABEL: Part = Part::new("file.label", |_| Style::new().color(tone(|p| p.placeholder)).selected(|s| s.color(tone(|p| p.text))));
    /// 清除按钮（`clear_style`）：与左侧选择按钮同高，保证上/右/下距外框等距且同心圆角
    pub static CLEAR: Part = Part::new("file.clear", |m| {
        let size = m.control_height;
        let r = m.radius.min(size / 2.0).max(0.0);
        hover_fill(Style::new().size(size, size).shrink(0).radius(r).align(Align::Center).justify(Justify::Center).color(tone(|p| p.muted)))
    });
}

/// 表格（[`crate::Table`]）
pub mod table {
    use super::*;

    /// 外框：表面的底、淡描边，占满一行、高 320
    pub static ROOT: Part = Part::new("table", |m| {
        dim(m)
            .width(pct(100))
            .height(320)
            .radius(m.radius)
            .background(tone(|p| p.surface))
            .border(1, tone(|p| p.line))
            .color(tone(|p| p.text))
            .font_size(m.font_size)
            .padding(1)
            .clip(true)
    });
    /// 表头
    pub static HEADER: Part = Part::new("table.header", |m| Style::new().height(32).font_size(m.font_size - 1.0).font_weight(600.0));
    /// 表头下面的线
    pub static DIVIDER: Part = Part::new("table.divider", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
    /// 表头的一格（`header_style`）：次要文字，排序的那一列正文颜色
    pub static HEADER_CELL: Part = Part::new("table.header_cell", |_| {
        hover_fill(Style::new().height(pct(100)).padding_x(10).color(tone(|p| p.muted))).selected(|s| s.color(tone(|p| p.text)))
    });
    /// 一行（`row_style`）：选中的强调色淡底，键盘焦点在的那一行强调色描边
    pub static ROW: Part = Part::new("table.row", |_| {
        hover_fill(Style::new()).focused(|s| s.border(1, tone(|p| p.accent))).selected(|s| {
            s.background(tone(|p| p.accent_soft))
                .hovered(|s| s.background(tone(|p| p.accent_soft)))
                .pressed(|s| s.background(tone(|p| p.accent_soft_pressed)))
        })
    }).unstyled(selection);
    /// 一格（`cell_style`）
    pub static CELL: Part = Part::new("table.cell", |_| Style::new().padding_x(10));
    /// 可选择格子的底色与活动框，状态切换不改变尺寸。
    pub static GRID_CELL: Part = Part::new("table.grid_cell", |_| {
        Style::new().background(tone(|p| p.surface))
            .selected(|s| s.background(tone(|p| p.accent_soft)))
            .focused(|s| s.border(1, tone(|p| p.accent)))
    }).unstyled(selection);
    /// 列宽的拖动把手
    pub static RESIZER: Part = Part::new("table.resizer", |_| Style::new().width(6).hovered(|s| s.background(tone(|p| p.border))).pressed(|s| s.background(tone(|p| p.accent))));
}
