//! 外观：框架自带的样子从这里取，换样子也在这里换。
//!
//! 一套外观（[`Theme`]）分三层，越往下越细：
//! - **调色板**（[`Palette`]）：浅色、深色各一套。窗口底色、默认的文字和选区、占位文字、焦点环、滚动条、提示、浮层的表面，
//!   基础控件的每一种颜色都从这里取。只换强调色用 [`Theme::accent`]，悬停、按下、淡底、选区、强调色上的字跟着算好。
//! - **尺寸**（[`Metrics`]）：控件的高度、圆角、字号、禁用时的透明度、浮层的投影。默认的样子都按它画，改一处所有控件一起变。
//! - **部位**（[`Part`]）：控件里的每一块（按钮、复选框的方框、下拉列表的一项……）都有一个默认的样式对象，
//!   [`Theme::part`] 在默认的上面改，或者整个换掉。基础控件的部位在 `aureole::parts`；输入框是核心的元素，
//!   它的部位在这里（[`FIELD`]、[`TEXT_FIELD`]、[`TEXT_AREA`]），`aureole::parts` 里也能找到。
//!
//! 启动时装一套（`App::theme(..)`），或者任何时候 [`set_theme`]；不装就是框架自带的：中性的灰加一个偏蓝的强调色，
//! 1 像素细线、小圆角，不发光、不用重投影。
//!
//! **装了外观照样能单独改**：元素上直接设的 > 用在元素上的样式对象（控件部位的 `.xxx_style(..)`）> 外观给的默认。
//!
//! **什么时候生效**：颜色是读调色板的绑定，换外观、换深浅、换强调色，已经建好的界面马上跟着变；尺寸和部位在控件**建的时候**取，
//! 换了以后新建的控件用新的，已经建好的不变。所以整套外观在挂载界面之前装，运行中只换颜色（强调色、深浅）随时都行。
//!
//! 自己做的控件（组件包、第三方的控件）也照这样：每一块定义一个 `static` 的 [`Part`]，构建时用 [`Part::style`] 取，
//! 外观就能改它，开发者不用知道它是谁做的。
//!
//! ```
//! use aureole_core::prelude::*;
//! use aureole_core::theme::{self, Theme, tone};
//!
//! let soft = Theme::new()
//!     .accent(Color::hex(0x138a84))
//!     .metrics(|m| {
//!         m.radius = 6.0;
//!         m.control_height = 32.0;
//!     })
//!     .part(&theme::TEXT_FIELD, |s| s.background(tone(|p| p.fill)).border_color(Color::TRANSPARENT));
//! theme::set_theme(soft);
//! ```

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use animation::{Curve, Spring, Tween};
use reactive::{Signal, signal};
use scene::Color;
use smallvec::SmallVec;

use crate::shadow::Shadow;
use crate::style::Style;
use crate::system::Appearance;

// ---- 调色板 ----

/// 一套颜色。外观有浅色、深色两套，[`palette`] 按应用此刻的外观取。
/// 框架自带的是 [`Palette::LIGHT`]、[`Palette::DARK`]；自己的一套先取一套再改字段（`let mut p = Palette::LIGHT; p.background = ..;`）
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Palette {
    /// 窗口底色
    pub background: Color,
    /// 控件、浮层的表面
    pub surface: Color,
    /// 正文文字，也是输入框插入点的颜色
    pub text: Color,
    /// 次要文字
    pub muted: Color,
    /// 输入框的占位文字
    pub placeholder: Color,
    /// 控件的描边：按钮、输入框、下拉框、步进按钮
    pub border: Color,
    /// 悬停时控件的描边
    pub border_hover: Color,
    /// 浮层、面板的描边和分隔线（比控件的淡）
    pub line: Color,
    /// 勾选框、单选圆这些小东西的描边：比控件的描边显眼一点，小了也看得清
    pub indicator: Color,
    /// 中性的底色：按钮悬停、日历的一天悬停
    pub fill: Color,
    /// 中性的底色按下时
    pub fill_pressed: Color,
    /// 滑块、进度条的轨道，开关关着时的轨道
    pub track: Color,
    /// 开关关着时轨道悬停
    pub track_hover: Color,
    /// 开关关着时轨道按下
    pub track_pressed: Color,
    /// 强调色：焦点、选区、勾选、打开的开关、进度
    pub accent: Color,
    /// 强调色悬停时
    pub accent_hover: Color,
    /// 强调色按下时
    pub accent_pressed: Color,
    /// 强调色上的字和记号：复选框的勾、日历选中的那天
    pub on_accent: Color,
    /// 用强调色写的字（在表面、淡底上）：文字按钮、选中的选项。深色时比强调色亮一些，看得清
    pub accent_text: Color,
    /// 强调色的淡底：下拉列表里键盘、指针所在的那一项
    pub accent_soft: Color,
    /// 强调色的淡底按下时
    pub accent_soft_pressed: Color,
    /// 危险：删除、退出这类不能撤回的操作（危险按钮的字、实底的危险按钮的底）
    pub danger: Color,
    /// 危险色悬停时
    pub danger_hover: Color,
    /// 危险色按下时
    pub danger_pressed: Color,
    /// 危险色上的字
    pub on_danger: Color,
    /// 危险色的淡底
    pub danger_soft: Color,
    /// 成功、完成（状态的字和记号）
    pub success: Color,
    /// 成功色的淡底
    pub success_soft: Color,
    /// 警告、需要注意（状态的字和记号）
    pub warning: Color,
    /// 警告色的淡底
    pub warning_soft: Color,
    /// 文字选区（半透明的强调色）
    pub selection: Color,
    /// 没有焦点时的文字选区（半透明的灰）
    pub selection_inactive: Color,
    /// 行内代码的底（半透明）
    pub code: Color,
    /// 滚动条（半透明）
    pub scrollbar: Color,
    /// 提示的底
    pub tooltip: Color,
    /// 提示里的文字
    pub on_tooltip: Color,
}

impl Palette {
    /// 浅色：浅灰的窗口底、白色的表面、深灰的字
    pub const LIGHT: Self = Self {
        background: Color::hex(0xf6f7f9),
        surface: Color::WHITE,
        text: Color::hex(0x1f2328),
        muted: Color::hex(0x5c6570),
        placeholder: Color::hex(0x8c949e),
        border: Color::hex(0xc4cad2),
        border_hover: Color::hex(0x98a1ac),
        line: Color::hex(0xd9dde3),
        indicator: Color::hex(0x8f98a3),
        fill: Color::hex(0xf0f2f5),
        fill_pressed: Color::hex(0xe3e7ec),
        track: Color::hex(0xd5dae0),
        track_hover: Color::hex(0xc7cdd5),
        track_pressed: Color::hex(0xbac1ca),
        accent: Color::hex(0x2563eb),
        accent_hover: Color::hex(0x1f55d0),
        accent_pressed: Color::hex(0x1b48b0),
        on_accent: Color::WHITE,
        accent_text: Color::hex(0x2563eb),
        accent_soft: Color::hex(0xe7effd),
        accent_soft_pressed: Color::hex(0xd8e4fb),
        danger: Color::hex(0xd1242f),
        danger_hover: Color::hex(0xb81f29),
        danger_pressed: Color::hex(0xa01b24),
        on_danger: Color::WHITE,
        danger_soft: Color::hex(0xfdecec),
        success: Color::hex(0x1a7f37),
        success_soft: Color::hex(0xe6f4ea),
        warning: Color::hex(0x9a6700),
        warning_soft: Color::hex(0xfff4d6),
        selection: Color::rgba(37, 99, 235, 0.353),
        selection_inactive: Color::rgba(0, 0, 0, 0.22),
        code: Color::rgba(0, 0, 0, 0.118),
        scrollbar: Color::rgba(0, 0, 0, 0.55),
        tooltip: Color::hex(0x2b3036),
        on_tooltip: Color::WHITE,
    };

    /// 深色：深灰的窗口底、稍亮一点的表面、浅灰的字；强调色和浅色一样
    pub const DARK: Self = Self {
        background: Color::hex(0x1b1d20),
        surface: Color::hex(0x25282c),
        text: Color::hex(0xe3e6ea),
        muted: Color::hex(0x9aa2ac),
        placeholder: Color::hex(0x6f7782),
        border: Color::hex(0x41464d),
        border_hover: Color::hex(0x5b626b),
        line: Color::hex(0x34383e),
        indicator: Color::hex(0x6c747e),
        fill: Color::hex(0x2f3338),
        fill_pressed: Color::hex(0x383d43),
        track: Color::hex(0x42474e),
        track_hover: Color::hex(0x4c5259),
        track_pressed: Color::hex(0x565d65),
        accent: Color::hex(0x2563eb),
        accent_hover: Color::hex(0x1f55d0),
        accent_pressed: Color::hex(0x1b48b0),
        on_accent: Color::WHITE,
        accent_text: Color::hex(0x7aa2f7),
        accent_soft: Color::hex(0x1f3358),
        accent_soft_pressed: Color::hex(0x273e69),
        danger: Color::hex(0xe5534b),
        danger_hover: Color::hex(0xcc463f),
        danger_pressed: Color::hex(0xb33c36),
        on_danger: Color::WHITE,
        danger_soft: Color::hex(0x3d2326),
        success: Color::hex(0x3fb950),
        success_soft: Color::hex(0x1c3326),
        warning: Color::hex(0xd29922),
        warning_soft: Color::hex(0x3a2f17),
        selection: Color::rgba(37, 99, 235, 0.45),
        selection_inactive: Color::rgba(255, 255, 255, 0.18),
        code: Color::rgba(255, 255, 255, 0.12),
        scrollbar: Color::rgba(255, 255, 255, 0.45),
        tooltip: Color::hex(0x3a3f46),
        on_tooltip: Color::WHITE,
    };

    /// 换强调色，跟着它的几种一起算好：悬停、按下（各暗一点）、淡底（在表面上铺一层强调色，深色的表面上铺得浓一点）、
    /// 选区（半透明的强调色）、强调色上的字（强调色浅时用深色的字，深时用白字）、用强调色写的字（深色的表面上往白里走一些）
    pub fn with_accent(mut self, accent: Color) -> Self {
        let dark = lightness(self.surface) < 0.5;
        self.accent = accent;
        self.accent_hover = mix(accent, Color::BLACK, 0.12);
        self.accent_pressed = mix(accent, Color::BLACK, 0.24);
        self.on_accent = if lightness(accent) > 0.72 { Color::hex(0x111418) } else { Color::WHITE };
        self.accent_text = if dark && lightness(accent) < 0.72 { mix(accent, Color::WHITE, 0.35) } else { accent };
        let soft = if dark { 0.28 } else { 0.1 };
        self.accent_soft = mix(self.surface, accent, soft);
        self.accent_soft_pressed = mix(self.surface, accent, soft + 0.08);
        self.selection = accent.with_alpha(if dark { 0.45 } else { 0.353 });
        self
    }

    /// 链接：平时、悬停、按下
    pub const fn link(&self) -> [Color; 3] {
        [self.accent, self.accent_hover, self.accent_pressed]
    }
}

/// 感知上的明度（Oklab 的 L，0 黑、1 白）
fn lightness(color: Color) -> f32 {
    color.to_oklab()[0]
}

/// `a` 往 `b` 走 `t`（0 到 1），在 Oklab 里混，深浅变化均匀、色相不漂
fn mix(a: Color, b: Color, t: f32) -> Color {
    let (a, b) = (a.to_oklab(), b.to_oklab());
    Color::from_oklab(std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t))
}

// ---- 尺寸 ----

/// 默认的样子按它画的尺寸：控件的高度、圆角、字号，禁用时的透明度，浮层的投影。
/// 自己的一套用 [`Theme::metrics`] 改（`|m| m.radius = 6.0`），或者先取 [`Metrics::DEFAULT`] 再改字段
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Metrics {
    /// 按钮、输入框、下拉框、数字输入、日期时间选择的高度
    pub control_height: f32,
    /// 控件的圆角
    pub radius: f32,
    /// 浮层、面板的圆角：下拉列表、日历、颜色面板
    pub panel_radius: f32,
    /// 控件里的字号
    pub font_size: f32,
    /// 小字：日历的星期
    pub small_font_size: f32,
    /// 禁用时整体的透明度
    pub disabled_opacity: f32,
    /// 浮层（下拉列表、弹出的面板、拖起来的元素）的投影
    pub overlay_shadow: Shadow,
}

impl Metrics {
    /// 框架自带的：高 30、圆角 4、浮层圆角 6、字号 14、小字 12，禁用时一半透明，浮层的投影向下 4、模糊 12、很淡
    pub const DEFAULT: Self = Self {
        control_height: 30.0,
        radius: 4.0,
        panel_radius: 6.0,
        font_size: 14.0,
        small_font_size: 12.0,
        disabled_opacity: 0.5,
        overlay_shadow: Shadow::new(0.0, 4.0, 12.0, Color::rgba(16, 24, 32, 0.18)),
    };
}

impl Default for Metrics {
    fn default() -> Self {
        Self::DEFAULT
    }
}

// ---- 部位 ----

/// 控件里的一块：一个名字和一个按尺寸建的默认样式对象（颜色用 [`tone`]，跟着调色板变）。
/// 定义成 `static`（外观按它的地址认它）；构建控件时用 [`Part::style`] 取此刻外观里的样子，
/// 再接上使用的人给这一块的样式对象（`el.style(&PART.style()).style(&custom)`），使用的人的优先。
///
/// ```
/// use aureole_core::prelude::*;
/// use aureole_core::theme::{Part, tone};
///
/// /// 自己做的标签页里的一个标签
/// pub static TAB: Part = Part::new("my_kit.tab", |m| {
///     Style::new()
///         .height(m.control_height)
///         .padding_x(12)
///         .radius(m.radius)
///         .color(tone(|p| p.muted))
///         .selected(|s| s.color(tone(|p| p.text)))
/// });
/// let tab = text("收件箱").style(&TAB.style());
/// ```
pub struct Part {
    name: &'static str,
    default: fn(&Metrics) -> Style,
}

impl Part {
    /// `name` 只用来认它（调试、开发工具里显示），惯例是"包名.控件.部位"，框架自己的省掉包名（`select.option`）
    pub const fn new(name: &'static str, default: fn(&Metrics) -> Style) -> Self {
        Self { name, default }
    }

    /// 名字
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// 按 `metrics` 建的默认样子，不看外观改过的这个部位。以别的部位为底的（下拉框以 [`FIELD`] 为底）取的是那个部位此刻的样子
    pub fn default_style(&self, metrics: &Metrics) -> Style {
        (self.default)(metrics)
    }

    /// 此刻外观里的样子：按外观的尺寸建默认的，再按顺序用上外观对这个部位的改动（[`Theme::part`]）。
    /// 每个线程、每套外观只建一次，之后克隆只加引用计数；不订阅外观（建控件时取一次，见模块说明）
    pub fn style(&'static self) -> Style {
        let key = self.key();
        if let Some(style) = RESOLVED.with(|resolved| resolved.borrow().get(&key).cloned()) {
            return style;
        }
        let (metrics, restyles) = reactive::untracked(|| {
            current().with(|theme| {
                let restyles: SmallVec<[Restyle; 2]> = theme.data.parts.iter().filter(|(part, _)| *part == key).map(|(_, f)| f.clone()).collect();
                (theme.data.metrics, restyles)
            })
        });
        // 建的时候可能取别的部位（下拉框以输入框的框为底），表不能借着
        let style = restyles.iter().fold(self.default_style(&metrics), |style, restyle| restyle(style));
        RESOLVED.with(|resolved| resolved.borrow_mut().insert(key, style.clone()));
        style
    }

    fn key(&'static self) -> usize {
        std::ptr::from_ref(self) as usize
    }
}

impl fmt::Debug for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Part").field(&self.name).finish()
    }
}

/// 像按钮、输入框一样的表面加细线框：悬停时描边显眼一点，禁用时变淡、铺上中性的底。
/// 输入框、下拉框、数字输入、日期时间选择、文件选择都以它为底，改它这几样一起变
pub static FIELD: Part = Part::new("field", |m| {
    let faded = m.disabled_opacity;
    Style::new()
        .radius(m.radius)
        .background(tone(|p| p.surface))
        .border(1, tone(|p| p.border))
        .color(tone(|p| p.text))
        .font_size(m.font_size)
        .hovered(|s| s.border_color(tone(|p| p.border_hover)))
        .disabled(|s| s.opacity(faded).background(tone(|p| p.fill)))
});

/// 单行输入框（`text_field`）：以 [`FIELD`] 为底，宽 200、高一个控件、左右 8，有焦点时描边换成强调色
pub static TEXT_FIELD: Part = Part::new("text_field", |m| {
    FIELD.style().width(200).height(m.control_height).padding_x(8).focused(|s| s.border_color(tone(|p| p.accent)))
});

/// 多行输入框（`text_area`）：以 [`FIELD`] 为底，宽 320、至少高 64、四边 8，有焦点时描边换成强调色
pub static TEXT_AREA: Part = Part::new("text_area", |_| {
    FIELD.style().width(320).min_height(64).padding(8).focused(|s| s.border_color(tone(|p| p.accent)))
});

// ---- 外观 ----

/// 一套外观：两套调色板、尺寸、对部位的改动。克隆只加引用计数。[`Theme::new`] 是框架自带的那一套，在它上面改：
///
/// ```
/// use aureole_core::prelude::*;
/// use aureole_core::theme::{TEXT_FIELD, Theme, tone};
///
/// let theme = Theme::new()
///     .accent(Color::hex(0x138a84))                    // 强调色，悬停、按下、淡底跟着算
///     .dark(|p| p.background = Color::hex(0x15171a))   // 只改深色的窗口底
///     .metrics(|m| m.radius = 6.0)                     // 所有控件的圆角
///     .part(&TEXT_FIELD, |s| s.width(260));            // 单行输入框在默认的上面改
/// ```
#[derive(Clone)]
pub struct Theme {
    data: Rc<ThemeData>,
}

#[derive(Clone)]
struct ThemeData {
    light: Palette,
    dark: Palette,
    metrics: Metrics,
    /// 对部位的改动，按加的先后（同一个部位改几次，依次用上）
    parts: Vec<(usize, Restyle)>,
}

/// 对一个部位的改动：拿到它到这一步为止的样子，给出新的样子
type Restyle = Rc<dyn Fn(Style) -> Style>;

impl Theme {
    /// 框架自带的一套：[`Palette::LIGHT`]、[`Palette::DARK`]、[`Metrics::DEFAULT`]，部位都是默认的
    pub fn new() -> Self {
        Self { data: Rc::new(ThemeData { light: Palette::LIGHT, dark: Palette::DARK, metrics: Metrics::DEFAULT, parts: Vec::new() }) }
    }

    /// 换掉两套调色板
    pub fn palettes(mut self, light: Palette, dark: Palette) -> Self {
        let data = self.data_mut();
        data.light = light;
        data.dark = dark;
        self
    }

    /// 改浅色的一套：`|p| p.background = Color::hex(0xfafafa)`
    pub fn light(mut self, edit: impl FnOnce(&mut Palette)) -> Self {
        edit(&mut self.data_mut().light);
        self
    }

    /// 改深色的一套
    pub fn dark(mut self, edit: impl FnOnce(&mut Palette)) -> Self {
        edit(&mut self.data_mut().dark);
        self
    }

    /// 两套都换强调色（[`Palette::with_accent`]：悬停、按下、淡底、选区、强调色上的字跟着算）。
    /// 跟着系统的强调色：`Theme::new().accent(system_accent_color().unwrap_or(默认色))`
    pub fn accent(mut self, accent: Color) -> Self {
        let data = self.data_mut();
        data.light = data.light.with_accent(accent);
        data.dark = data.dark.with_accent(accent);
        self
    }

    /// 改尺寸：`|m| { m.radius = 6.0; m.control_height = 32.0; }`。默认的样子都按它画
    pub fn metrics(mut self, edit: impl FnOnce(&mut Metrics)) -> Self {
        edit(&mut self.data_mut().metrics);
        self
    }

    /// 改一个部位：`restyle` 拿到默认的样子（按这套外观的尺寸建的；这个部位改过几次时是上一次改完的），给出新的。
    /// 在默认的上面接着写（`|s| s.radius(8)`，写了的属性盖掉默认的），或者不管它、给一个全新的（`|_| Style::new()..`）
    pub fn part(mut self, part: &'static Part, restyle: impl Fn(Style) -> Style + 'static) -> Self {
        self.data_mut().parts.push((part.key(), Rc::new(restyle)));
        self
    }

    /// 这一套里 `appearance` 用的调色板
    pub fn palette(&self, appearance: Appearance) -> Palette {
        match appearance {
            Appearance::Dark => self.data.dark,
            _ => self.data.light,
        }
    }

    fn data_mut(&mut self) -> &mut ThemeData {
        Rc::make_mut(&mut self.data)
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Theme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Theme").field("light", &self.data.light).field("dark", &self.data.dark).field("metrics", &self.data.metrics).field("parts", &self.data.parts.len()).finish()
    }
}

thread_local! {
    /// 这个线程装着的外观（第一次用到时建，建在所有作用域之外）
    static CURRENT: Cell<Option<Signal<Theme>>> = const { Cell::new(None) };
    /// 这套外观里建好的部位，按部位的地址；换外观时清空
    static RESOLVED: RefCell<HashMap<usize, Style>> = RefCell::default();
}

fn current() -> Signal<Theme> {
    CURRENT.with(|cell| {
        cell.get().unwrap_or_else(|| {
            let theme = reactive::detached(|| signal(Theme::new()));
            cell.set(Some(theme));
            theme
        })
    })
}

/// 装一套外观，全应用（这个线程上的所有窗口）一个。颜色马上跟着变；尺寸、部位用在之后新建的控件上（见模块说明）。
/// 启动时装用 `App::theme`。收 [`Theme`]，或者外观包里能变成它的
pub fn set_theme(theme: impl Into<Theme>) {
    let theme = theme.into();
    RESOLVED.with(|resolved| resolved.borrow_mut().clear());
    current().set(theme);
}

/// 装着的外观，响应式。运行中只换强调色：`set_theme(theme().accent(c))`
pub fn theme() -> Theme {
    current().get()
}

/// 应用此刻的外观（[`crate::appearance`]）用的那套颜色，响应式：在绑定、样式对象的闭包里读，换外观、换深浅时跟着变
/// （`Style::new().background(|| palette().surface)`）。直接写 `.background(palette().surface)` 只取了当时的颜色，
/// 之后不会变；放进链式方法、样式对象时用 [`tone`] 更不容易写错
pub fn palette() -> Palette {
    let appearance = crate::system::appearance();
    current().with(|theme| theme.palette(appearance))
}

/// 调色板里的一种颜色，跟着外观变：给链式方法、样式对象的是一个读调色板的绑定，同 `|| pick(&palette())`
///
/// ```
/// # use aureole_core::prelude::*;
/// use aureole_core::theme::tone;
/// let card = Style::new().background(tone(|p| p.surface)).border(1, tone(|p| p.border)).hovered(|s| s.background(tone(|p| p.fill)));
/// rect().style(&card).color(tone(|p| p.text));
/// ```
pub fn tone(pick: fn(&Palette) -> Color) -> impl Fn() -> Color + Clone + 'static {
    move || pick(&palette())
}

/// 装着的外观的尺寸。自己做的控件要和基础控件一样高、一样圆时在建的时候读它；和部位一样不订阅外观
/// （在绑定、按条件建的子元素里读也不会因为换外观重新执行）
pub fn metrics() -> Metrics {
    reactive::untracked(|| current().with(|theme| theme.data.metrics))
}

// ---- 框架自己的动效 ----

/// 框架里本来就是动画的东西（拖动排序的行让位、松手后落位、共享元素在原地淡入）用的曲线。
/// 系统打开"减少动态效果"时滑动立即到位
pub(crate) fn slide() -> Curve {
    if crate::system::is_motion_reduced() { Curve::Tween(Tween::new(Duration::ZERO)) } else { Spring::new(Duration::from_millis(280), 1.0).into() }
}

/// 淡入淡出
pub const FADE: Tween = Tween::new(Duration::from_millis(150)).ease_out();
