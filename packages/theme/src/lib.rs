//! Aureole 的外观包：给基础控件和组件包换一套样子，只用框架公开的外观接口（`aureole::theme`）写成。
//!
//! 一套样子是一个 [`Look`]：先挑一个现成的——通透 [`Look::clear`]、浮起 [`Look::floating`]、淡彩 [`Look::tinted`]，
//! 再按自己的意思换其中几样（侧栏、内容区、分组、控件、圆角、大小、强调色），怎么搭都行：
//!
//! ```no_run
//! use aureole::prelude::*;
//! use aureole_kit::prelude::*;
//! use aureole_theme::{Corners, Look};
//!
//! App::new(|| shell(signal(0)).item(0, "首页", text("⌂")))
//!     .theme(Look::floating().corners(Corners::Pill).accent(Color::hex(0x138a84)))
//!     .window(shell_window) // 没有系统的标题栏，侧栏背后透出系统的材质
//!     .run();
//! ```
//!
//! 共同的：内容区是白的（深色时近黑），只有侧栏有颜色或者透明，层次靠它们的对比，不是灰块叠在灰底上。
//!
//! 外观只换样子，不加组件、不改行为。装了以后照样能接着改：`Theme::from(look).part(&parts::button::ROOT, |s| ..)`，
//! 或者在任何控件上用样式对象。运行中换一套（让用户自己挑）：[`aureole::theme::set_theme`]，颜色马上变，
//! 圆角、分组这些在控件建的时候取，所以把界面放进 `child_keyed(move || look.get(), ..)` 里，换了就重建
//! （仓库里的示例 `packages/notes` 就是这样）。

#[cfg(feature = "charts")]
mod charts;
mod controls;
#[cfg(feature = "dock")]
mod dock;
#[cfg(feature = "media")]
mod media;
mod shell;

use aureole::prelude::*;
use aureole::{Appearance, appearance, capabilities};

/// 侧栏的底
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Sidebar {
    /// 系统的材质上铺一层薄薄的白（深色时是黑）：亮、通透
    #[default]
    Light,
    /// 系统的材质，什么都不铺。系统没有窗口材质时，这两种都是浅灰
    Translucent,
    /// 强调色的淡底，选中的一项是强调色实底
    Tinted,
    /// 深色的底、浅色的字，内容区是浅色时也是
    Dark,
}

/// 内容区怎么放
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Content {
    /// 贴着窗口的边，和侧栏隔一条细线
    #[default]
    Flush,
    /// 一块圆角的面板浮在窗口上，四周留很窄的一条边（6 像素；要别的宽度改部位 `aureole_kit::parts::shell` 的 `CONTENT`、`EDGE`）
    Floating,
}

/// 设置分组、列表、树这些块的边界
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Groups {
    /// 一圈细线
    #[default]
    Outlined,
    /// 很浅的底，没有线框
    Soft,
    /// 没有框也没有底，只有行之间的横线
    Lines,
}

/// 按钮、输入框、下拉框这些控件
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Controls {
    /// 一圈描边
    #[default]
    Outlined,
    /// 填充色，没有描边；次要按钮是强调色的淡底
    Filled,
}

/// 圆角
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Corners {
    /// 关闭圆角：控件 0，面板 0（直角）
    None,
    /// 控件 4，面板 8
    Small,
    /// 控件 6，面板 10
    #[default]
    Medium,
    /// 控件 8，面板 12
    Large,
    /// 控件两头全圆，面板 16
    Pill,
}

impl Corners {
    /// 控件的、面板的圆角，逻辑像素
    fn radii(self, size: Size) -> [f32; 2] {
        match self {
            Corners::None => [0.0, 0.0],
            Corners::Small => [4.0, 8.0],
            Corners::Medium => [6.0, 10.0],
            Corners::Large => [8.0, 12.0],
            Corners::Pill => [size.control_height() / 2.0, 16.0],
        }
    }
}

/// 控件和字的疏密：默认适中，可以按窗口大小和信息密度挑小一号或大一号
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Size {
    /// 小：紧凑，适合信息密的工具面板（控件高 26，正文 13）
    Small,
    /// 适中：默认，大多数桌面应用（控件高 30，正文 14）
    #[default]
    Medium,
    /// 大：宽松，留白和字号更大（控件高 34，正文 15）
    Large,
}

impl Size {
    /// 控件的高，逻辑像素
    pub(crate) fn control_height(self) -> f32 {
        match self {
            Size::Small => 26.0,
            Size::Medium => 30.0,
            Size::Large => 34.0,
        }
    }

    /// 正文字号，逻辑像素
    fn font_size(self) -> f32 {
        match self {
            Size::Small => 13.0,
            Size::Medium => 14.0,
            Size::Large => 15.0,
        }
    }

    /// 辅助文字字号，逻辑像素
    fn small_font_size(self) -> f32 {
        match self {
            Size::Small => 11.0,
            Size::Medium => 12.0,
            Size::Large => 13.0,
        }
    }

    /// 图标宽高，逻辑像素
    fn icon_size(self) -> f32 {
        match self {
            Size::Small => 14.0,
            Size::Medium => 15.0,
            Size::Large => 16.0,
        }
    }
}

/// 一套样子。从 [`Look::clear`]、[`Look::floating`]、[`Look::tinted`] 里挑一个，再换其中几样。
/// 交给 `App::theme`、[`aureole::theme::set_theme`]，或者 `Theme::from(look)` 接着改部位
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// 侧栏的底
    pub sidebar: Sidebar,
    /// 内容区怎么放
    pub content: Content,
    /// 分组、列表这些块的边界
    pub groups: Groups,
    /// 控件
    pub controls: Controls,
    /// 圆角
    pub corners: Corners,
    /// 疏密大小
    pub size: Size,
    /// 强调色
    pub accent: Color,
}

impl Look {
    /// 强调色：青碧，通透和淡彩默认用它
    pub const TEAL: Color = Color::hex(0x138a84);
    /// 强调色：蓝，浮起默认用它
    pub const BLUE: Color = Color::hex(0x2f6fed);
    /// 强调色：紫
    pub const VIOLET: Color = Color::hex(0x6b5ae0);
    /// 强调色：墨黑
    pub const INK: Color = Color::hex(0x24292f);

    /// 触摸设备默认使用大号疏密（[`Size::Large`]），桌面保持适中（[`Size::Medium`]）；应用调用 `.size(..)` 时以应用为准
    fn default_size() -> Size {
        if capabilities().touch_primary { Size::Large } else { Size::Medium }
    }

    /// 通透：偏白的透明侧栏，内容区贴着边，细线框，描边的控件，圆角 6，桌面适中 / 触摸屏大号，青碧
    pub fn clear() -> Self {
        Self { sidebar: Sidebar::Light, content: Content::Flush, groups: Groups::Outlined, controls: Controls::Outlined, corners: Corners::Medium, size: Self::default_size(), accent: Self::TEAL }
    }

    /// 浮起：偏白的透明侧栏，内容区是浮在窗口上的面板，浅底的分组，填充的控件，圆角 8，桌面适中 / 触摸屏大号，蓝
    pub fn floating() -> Self {
        Self { sidebar: Sidebar::Light, content: Content::Floating, groups: Groups::Soft, controls: Controls::Filled, corners: Corners::Large, size: Self::default_size(), accent: Self::BLUE }
    }

    /// 淡彩：强调色淡底的侧栏，内容区贴着边，只有横线的分组，填充的控件，胶囊形，桌面适中 / 触摸屏大号，青碧
    pub fn tinted() -> Self {
        Self { sidebar: Sidebar::Tinted, content: Content::Flush, groups: Groups::Lines, controls: Controls::Filled, corners: Corners::Pill, size: Self::default_size(), accent: Self::TEAL }
    }

    /// 换侧栏的底
    pub fn sidebar(mut self, sidebar: Sidebar) -> Self {
        self.sidebar = sidebar;
        self
    }

    /// 换内容区的放法
    pub fn content(mut self, content: Content) -> Self {
        self.content = content;
        self
    }

    /// 换分组、列表这些块的边界
    pub fn groups(mut self, groups: Groups) -> Self {
        self.groups = groups;
        self
    }

    /// 换控件
    pub fn controls(mut self, controls: Controls) -> Self {
        self.controls = controls;
        self
    }

    /// 换圆角
    pub fn corners(mut self, corners: Corners) -> Self {
        self.corners = corners;
        self
    }

    /// 换疏密大小
    pub fn size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }

    /// 换强调色，悬停、淡底、上面的字这些跟着算
    pub fn accent(mut self, accent: Color) -> Self {
        self.accent = accent;
        self
    }
}

impl Default for Look {
    /// 通透
    fn default() -> Self {
        Self::clear()
    }
}

impl From<Look> for Theme {
    fn from(look: Look) -> Theme {
        let [radius, panel_radius] = look.corners.radii(look.size);
        let icon = look.size.icon_size();
        let theme = Theme::new()
            .light(|p| {
                p.background = Color::WHITE;
                p.surface = Color::WHITE;
                p.text = Color::hex(0x1d1f22);
                p.muted = Color::hex(0x6a7078);
                p.placeholder = Color::hex(0x8f959d);
                p.fill = Color::hex(0xf4f5f7);
                p.fill_pressed = Color::hex(0xeaecef);
                p.line = Color::hex(0xeaecef);
                p.border = Color::hex(0xdcdfe3);
            })
            .dark(|p| {
                p.background = Color::hex(0x1f1f1f);
                p.surface = Color::hex(0x262626);
                p.text = Color::hex(0xececec);
                p.muted = Color::hex(0x949494);
                p.placeholder = Color::hex(0x666666);
                p.fill = Color::hex(0x2c2c2c);
                p.fill_pressed = Color::hex(0x353535);
                p.line = Color::hex(0x2d2d2d);
                p.border = Color::hex(0x393939);
                p.border_hover = Color::hex(0x4c4c4c);
                p.track = Color::hex(0x373737);
                p.track_hover = Color::hex(0x434343);
                p.track_pressed = Color::hex(0x4f4f4f);
                p.selection_inactive = Color::rgba(180, 180, 180, 0.055);
                p.code = Color::rgba(180, 180, 180, 0.032);
                p.scrollbar = Color::rgba(192, 192, 192, 0.14);
            })
            // 淡底按表面算：先改好表面再换强调色
            .accent(look.accent)
            .metrics(move |m| {
                m.control_height = look.size.control_height();
                m.font_size = look.size.font_size();
                m.small_font_size = look.size.small_font_size();
                m.radius = radius;
                m.panel_radius = panel_radius;
                m.overlay_shadow = Shadow::new(0.0, 12.0, 36.0, Color::rgba(16, 24, 32, 0.18));
            })
            .part(&aureole_kit::icons::ICON, move |s| s.size(icon, icon));
        let theme = controls::apply(theme, look);
        #[cfg(feature = "charts")]
        let theme = charts::apply(theme, look);
        #[cfg(feature = "dock")]
        let theme = dock::apply(theme, look);
        #[cfg(feature = "media")]
        let theme = media::apply(theme, look);
        shell::apply(theme, look)
    }
}

/// 浅色、深色时各用一种颜色
fn pick(light: Color, dark: Color) -> impl Fn() -> Color + Clone + 'static {
    move || if appearance() == Appearance::Dark { dark } else { light }
}

/// 透出窗口材质的底：系统没有窗口材质时浅色用填充色、深色用比内容区更深一档的暗底以托出内容边界
fn over_backdrop(light: Color, dark: Color) -> impl Fn() -> Color + Clone + 'static {
    let color = pick(light, dark);
    move || {
        if capabilities().supports_window_backdrop {
            color()
        } else if appearance() == Appearance::Dark {
            Color::hex(0x121212)
        } else {
            aureole::theme::palette().fill
        }
    }
}
