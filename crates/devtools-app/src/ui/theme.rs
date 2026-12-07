//! 工具窗口的样子：白底、细线分区，字分三级深浅。输入框、按钮、盒子、浮层都不用整圈的线，靠几级浅灰的底色分开
//! （浮层靠投影）；细线只用来分区。只有一种强调色（蓝），用在"指着的、此刻的"；红色只给出了问题的
//! （超出预算的帧、红框）。选中的一行是深色的底、浅色的字，一眼看得出在哪。跟着系统的深浅色。
//!
//! 颜色都是函数：传给属性（`.color(theme::ink2)`）就是一个绑定，系统外观变了自己更新。

use aureole::prelude::*;
use aureole::system_appearance;

/// 一套颜色
struct Palette {
    pane: Color,
    chrome: Color,
    strip: Color,
    strip_hover: Color,
    line: Color,
    line2: Color,
    ink: Color,
    ink2: Color,
    ink3: Color,
    hover: Color,
    mark: Color,
    mark_soft: Color,
    warn: Color,
    warn_soft: Color,
    padding_band: Color,
    fill: Color,
    fill_focus: Color,
    band1: Color,
    band2: Color,
    float: Color,
    live: Color,
    layer: Color,
    code_number: Color,
    code_string: Color,
    code_name: Color,
}

const LIGHT: Palette = Palette {
    pane: Color::hex(0xffffff),
    chrome: Color::hex(0xf6f6f7),
    strip: Color::hex(0xe8e8eb),
    strip_hover: Color::hex(0xdcdce0),
    line: Color::hex(0xe4e4e7),
    line2: Color::hex(0xd1d1d6),
    ink: Color::hex(0x18181b),
    ink2: Color::hex(0x55555d),
    ink3: Color::hex(0x9e9ea6),
    hover: Color::hex(0xf2f2f4),
    mark: Color::hex(0x2f6bff),
    mark_soft: Color::rgba(47, 107, 255, 0.12),
    warn: Color::hex(0xe5484d),
    warn_soft: Color::rgba(229, 72, 77, 0.12),
    padding_band: Color::rgba(92, 190, 120, 0.3),
    fill: Color::hex(0xefeff1),
    fill_focus: Color::hex(0xe6e6e9),
    band1: Color::hex(0xf5f5f7),
    band2: Color::hex(0xeaeaed),
    float: Color::hex(0xffffff),
    live: Color::hex(0x30a46c),
    layer: Color::hex(0xd97f1e),
    code_number: Color::hex(0x1750b8),
    code_string: Color::hex(0xa04a10),
    code_name: Color::hex(0x7a3cc2),
};

const DARK: Palette = Palette {
    pane: Color::hex(0x18181b),
    chrome: Color::hex(0x1e1e22),
    strip: Color::hex(0x0e0e10),
    strip_hover: Color::hex(0x232327),
    line: Color::hex(0x2b2b30),
    line2: Color::hex(0x3a3a41),
    ink: Color::hex(0xf4f4f5),
    ink2: Color::hex(0xa9a9b2),
    ink3: Color::hex(0x6c6c75),
    hover: Color::hex(0x222227),
    mark: Color::hex(0x5b8cff),
    mark_soft: Color::rgba(91, 140, 255, 0.16),
    warn: Color::hex(0xff6369),
    warn_soft: Color::rgba(255, 99, 105, 0.14),
    padding_band: Color::rgba(92, 190, 120, 0.26),
    fill: Color::hex(0x242429),
    fill_focus: Color::hex(0x2d2d33),
    band1: Color::hex(0x1f1f23),
    band2: Color::hex(0x29292e),
    float: Color::hex(0x232328),
    live: Color::hex(0x3dd68c),
    layer: Color::hex(0xf0a24a),
    code_number: Color::hex(0x8ab4ff),
    code_string: Color::hex(0xf0a868),
    code_name: Color::hex(0xc8a2ff),
};

fn palette() -> &'static Palette {
    if system_appearance().is_dark() { &DARK } else { &LIGHT }
}

/// 一个颜色一个函数
macro_rules! tokens {
    ($($(#[doc = $doc:literal])* $name:ident)*) => { $(
        $(#[doc = $doc])*
        pub fn $name() -> Color {
            palette().$name
        }
    )* };
}

tokens! {
    /// 内容的底
    pane
    /// 时间线的表头、泳道名那一列
    chrome
    /// 标题栏：比内容深一点，选中的页签和下面的内容连成一片
    strip
    /// 标题栏里指着的页签、图标
    strip_hover
    /// 分区的细线
    line
    /// 输入框、按钮的边
    line2
    /// 字
    ink
    /// 次要的字
    ink2
    /// 最不重要的字
    ink3
    /// 指着的一行
    hover
    /// 强调色：指着的、此刻的、改过的
    mark
    /// 强调色的浅底
    mark_soft
    /// 出了问题的
    warn
    /// 出了问题的浅底
    warn_soft
    /// 内边距那一圈
    padding_band
    /// 输入框、按钮、标签的底（没有边，靠它）
    fill
    /// 有焦点、指着时的底
    fill_focus
    /// 大块的浅底（值、盒子的外边距那一圈、时间条）
    band1
    /// 比 band1 深一档（盒子的内边距那一圈）
    band2
    /// 浮起来的一块（菜单、候选、⌘K）：浅色时是白的，深色时比内容亮一点（只靠投影分开）
    float
    /// 连着、实时的绿点；只补了几块的帧
    live
    /// 合成层
    layer
    /// 代码里的数、颜色、长度
    code_number
    /// 代码里的文字
    code_string
    /// 代码里的固定写法（对齐、方向、开关）
    code_name
}

/// 窗口的底色（建窗口时读一次）
pub fn window_color() -> Color {
    untracked(pane)
}

/// 浮起来的一块（⌘K、菜单）的投影
pub fn float_shadow() -> Shadows {
    let dark = system_appearance().is_dark();
    Shadows::new([Shadow::new(0.0, 18.0, 50.0, Color::BLACK.with_alpha(if dark { 0.5 } else { 0.16 })), Shadow::new(0.0, 2.0, 6.0, Color::BLACK.with_alpha(if dark { 0.3 } else { 0.06 }))])
}

/// 等宽字：代码、数字、时刻
pub fn mono() -> &'static str {
    if cfg!(target_os = "macos") {
        "Menlo"
    } else if cfg!(windows) {
        "Consolas"
    } else {
        "DejaVu Sans Mono"
    }
}

/// 字的粗细
pub const MEDIUM: f32 = 500.0;
/// 标题
pub const SEMIBOLD: f32 = 650.0;

/// 图标：24 的画布，只有线条
pub mod icon {
    /// 暂停
    pub const PAUSE: &str = "M8.5 5 V19 M15.5 5 V19";
    /// 播放
    pub const PLAY: &str = "M8 5 V19 L19 12 Z";
    /// 指针：在应用里选取
    pub const POINTER: &str = "M6 4 L18 10.5 L12.5 12 L10.5 17.5 Z M12.5 12 L18 17.5";
    /// 说明：圈里一个问号（指着看说明）
    pub const HELP: &str = "M20.5 12 A8.5 8.5 0 1 1 3.5 12 A8.5 8.5 0 1 1 20.5 12 M9.6 9.6 C9.6 8.2 10.7 7.2 12 7.2 C13.4 7.2 14.4 8.2 14.4 9.4 C14.4 10.7 13.3 11.2 12.6 11.7 C12.1 12.1 12 12.5 12 13.4 M12 16.4 V16.6";
    /// 在应用里画什么：两层叠着的框
    pub const DRAW: &str = "M4.5 8.5 H15.5 V19.5 H4.5 Z M8.5 4.5 H19.5 V15.5 M8.5 4.5 V8.5";
    /// 搜索
    pub const SEARCH: &str = "M17 11 A6 6 0 1 1 5 11 A6 6 0 1 1 17 11 M20 20 L15.5 15.5";
    /// 向下的三角
    pub const DOWN: &str = "M8 10 L12 14 L16 10";
    /// 向右的三角
    pub const RIGHT: &str = "M10 8 L14 12 L10 16";
    /// 勾
    pub const CHECK: &str = "M6 12 L10 16 L18 8";
    /// 眼睛：预览（在应用里强制一个状态）
    pub const EYE: &str = "M2.5 12 C5 7.5 8.3 5.5 12 5.5 C15.7 5.5 19 7.5 21.5 12 C19 16.5 15.7 18.5 12 18.5 C8.3 18.5 5 16.5 2.5 12 Z M14.6 12 A2.6 2.6 0 1 1 9.4 12 A2.6 2.6 0 1 1 14.6 12";
    /// 减号：看更长一段
    pub const MINUS: &str = "M6.5 12 H17.5";
    /// 加号：看更短一段
    pub const PLUS: &str = "M6.5 12 H17.5 M12 6.5 V17.5";
    /// 复制
    pub const COPY: &str = "M9 9 H19 V19 H9 Z M5 15 V5 H15";
    /// 叉：去掉
    pub const CLOSE: &str = "M7 7 L17 17 M17 7 L7 17";
    /// 左边一栏的窗口：显示、收起左边
    pub const SIDEBAR: &str = "M4.5 5 H19.5 V19 H4.5 Z M10 5 V19";
    /// 圆圈里一道斜线：清空
    pub const CLEAR: &str = "M19.5 12 A7.5 7.5 0 1 1 4.5 12 A7.5 7.5 0 1 1 19.5 12 M6.7 17.3 L17.3 6.7";
    /// 三角里一个感叹号：警告
    pub const WARN: &str = "M12 4.5 L20.5 19 H3.5 Z M12 10 V13.8 M12 16.4 V16.5";
    /// 圆圈里一个叉：错误
    pub const ERROR: &str = "M19.5 12 A7.5 7.5 0 1 1 4.5 12 A7.5 7.5 0 1 1 19.5 12 M9.3 9.3 L14.7 14.7 M14.7 9.3 L9.3 14.7";
    /// 底下有一条的窗口：时间线显示着
    pub const TIMELINE_SHOWN: &str = "M4.5 5 H19.5 V19 H4.5 Z M4.5 13.5 H19.5 M7.5 16.3 H12";
    /// 底下那一条是空的：时间线收起来了
    pub const TIMELINE_HIDDEN: &str = "M4.5 5 H19.5 V19 H4.5 Z M4.5 13.5 H19.5";
}

/// 一个图标。颜色跟着外面的字
pub fn icon(data: &'static str, size: f32) -> Element {
    path(VectorPath::svg(data).view_box(0.0, 0.0, 24.0, 24.0)).size(size, size).shrink(0).stroke(Stroke::new(1.8).round())
}

/// 按钮：没有边，浅灰的底（指着时深一点）；`on` 时深色的底（开着的开关）
pub fn button(name: impl Into<String>, label: impl IntoProp<String>, on: impl Fn() -> bool + Copy + 'static, click: impl Fn() + 'static) -> Element {
    let hovered = signal(false);
    row()
        .name(name.into())
        .focusable(true)
        .accessibility_role(Role::Button)
        .shrink(0)
        .height(30)
        .padding_x(11)
        .gap(6)
        .radius(7)
        .align(Align::Center)
        .font_size(13)
        .background(move || if on() { ink() } else if hovered.get() { fill_focus() } else { fill() })
        .color(move || if on() { pane() } else { ink() })
        .cursor(aureole::Cursor::Pointer)
        .on_hover(move |inside| hovered.set(inside))
        .on_click(click)
        .child(text(label).max_lines(1))
}

/// 标题栏里只有图标的小按钮（圆角方块）：`on` 时（开着的开关）是强调色的浅底和强调色的图标；指着时说它是做什么的
pub fn icon_button(name: impl Into<String>, glyph: &'static str, tip: &'static str, on: impl Fn() -> bool + Copy + 'static, click: impl Fn() + 'static) -> Element {
    let hovered = signal(false);
    rect()
        .name(name.into())
        .focusable(true)
        .accessibility_role(Role::Button)
        .accessibility_name(tip)
        .size(24, 24)
        .shrink(0)
        .radius(6)
        .align(Align::Center)
        .justify(Justify::Center)
        .background(move || if on() { mark_soft() } else if hovered.get() { strip_hover() } else { Color::TRANSPARENT })
        .color(move || if on() { mark() } else if hovered.get() { ink() } else { ink2() })
        .cursor(aureole::Cursor::Pointer)
        .tooltip(tip)
        .on_hover(move |inside| hovered.set(inside))
        .on_click(click)
        .child(icon(glyph, 15.0))
}

/// 小一号的按钮（检查器里的操作）
pub fn small_button(name: impl Into<String>, label: impl IntoProp<String>, click: impl Fn() + 'static) -> Element {
    button(name, label, || false, click).height(26).padding_x(9).font_size(12.5)
}

/// 按钮后面淡一点的快捷键
pub fn kbd(keys: &'static str) -> Element {
    text(keys).font_family(mono()).font_size(10.5).color(ink3)
}

/// 找东西的框：没有边，浅灰的底，前面一个放大镜，有焦点时底深一点。`name` 是里面输入框的名字；
/// 返回外面那一行，后面还能接东西（个数）
pub fn search_field(name: impl Into<String>, value: Signal<String>, placeholder: impl IntoProp<String>) -> Element {
    let focused = signal(false);
    let handle = FocusHandle::new();
    let field = text_field(value)
        .name(name.into())
        .grow(1)
        .min_width(0)
        .height(30)
        .padding_x(0)
        .font_size(13)
        .placeholder(placeholder)
        .background(Color::TRANSPARENT)
        .border_width(0)
        .color(ink)
        .selection_color(move || mark().with_alpha(0.25))
        .focus_handle(handle)
        .on_focus(move |on| focused.set(on));
    row()
        .height(30)
        .min_width(0)
        .padding_x(10)
        .gap(7)
        .radius(8)
        .align(Align::Center)
        .cursor(aureole::Cursor::Text)
        .background(move || if focused.get() { fill_focus() } else { fill() })
        .color(move || if focused.get() { ink2() } else { ink3() })
        .on_click(move || handle.focus())
        .child(icon(icon::SEARCH, 14.0))
        .child(field)
}

/// 小输入框：没有边，浅灰的底，有焦点时深一点（动画的参数这些）
pub fn input(name: impl Into<String>, value: Signal<String>) -> Element {
    let focused = signal(false);
    text_field(value)
        .name(name.into())
        .height(26)
        .padding_x(8)
        .radius(6)
        .font_family(mono())
        .font_size(12.5)
        .background(move || if focused.get() { fill_focus() } else { fill() })
        .border_width(0)
        .color(ink)
        .selection_color(move || mark().with_alpha(0.25))
        .on_focus(move |on| focused.set(on))
}

/// 可以点的字：下划线，指着时变成强调色
pub fn link(name: impl Into<String>, label: impl IntoProp<String>, click: impl Fn() + 'static) -> Element {
    let hovered = signal(false);
    text(label)
        .name(name.into())
        .focusable(true)
        .accessibility_role(Role::Link)
        .max_lines(1)
        .underline(true)
        .cursor(aureole::Cursor::Pointer)
        .color(move || if hovered.get() { mark() } else { ink() })
        .on_hover(move |inside| hovered.set(inside))
        .on_click(click)
}

/// 检查器里的一节：标题一行（右边淡色的说明），下面是内容，底下一条细线
pub fn section(title: impl Into<String>, note: impl IntoProp<String>, content: Element) -> Element {
    column()
        .child(
            column()
                .padding_x(20)
                .padding_top(14)
                .padding_bottom(16)
                .child(
                    row()
                        .margin_bottom(10)
                        .gap(10)
                        .align(Align::Baseline)
                        .child(text(title.into()).font_size(12.5).font_weight(600.0).color(ink2).shrink(0))
                        .child(rect().grow(1))
                        .child(text(note).font_size(12).color(ink3).max_lines(1).shrink(1).min_width(0)),
                )
                .child(content),
        )
        .child(hline())
}

/// 横的细线
pub fn hline() -> Element {
    rect().height(1).shrink(0).background(line)
}

/// 竖的细线
pub fn vline() -> Element {
    rect().width(1).shrink(0).background(line)
}

/// 小标签：浅灰的底（`warn` 是红色的）
pub fn chip(label: impl IntoProp<String>, warn: bool) -> Element {
    text(label)
        .height(20)
        .padding_x(7)
        .radius(5)
        .font_size(12)
        .max_lines(1)
        .shrink(0)
        .background(move || if warn { warn_soft() } else { hover() })
        .color(move || if warn { self::warn() } else { ink2() })
}

/// 下拉菜单容器：外圆角 10、内边距 4 与子项圆角 6 严格同心；保留合理最小宽度防止切换抖动，内容更宽自然撑开
pub fn menu_panel(name: &'static str, min_width: f32) -> Element {
    column()
        .name(name)
        .accessibility_role(Role::Menu)
        .min_width(min_width)
        .width(aureole::max_content())
        .padding(4)
        .radius(10)
        .background(float)
        .shadow(float_shadow)
        .font_size(12.5)
        .color(ink)
}

/// 淡色的一句话（没东西时）
pub fn empty(message: impl IntoProp<String>) -> Element {
    text(message).font_size(13).color(ink3)
}

/// 名字和值两列
pub fn kv(rows: Vec<(String, String)>) -> Element {
    column().gap(7).children(rows.into_iter().map(|(k, v)| {
        row()
            .gap(10)
            .align(Align::Baseline)
            .child(text(k).width(70).shrink(0).font_size(13).color(ink2))
            .child(text(v).font_family(mono()).font_size(12.5).color(ink).selectable(true).grow(1).min_width(0))
    }))
}

/// 页签字的左右留白、顶上离那一条的边多远、圆角
pub const TAB: (f32, f32, f32) = (14.0, 4.0, 8.0);

/// 页签条（标题栏、检查器顶上）里的一个页签，放在高 `bar` 的一条里，那一条的底色是 [`strip`]。
/// 中间那块外面一层裁掉超出的部分、里面那块比它高一个圆角，所以只有上面两个角是圆的，下边贴着内容；
/// 选中时和下面的内容同一个底色，两边各一个向外弯的小脚圆滑地接上。两只脚伸到页签外面（左右的外边距是负的），
/// 不占排列，盖在旁边页签的下角上；页签挨在一起，选中的画在最上面
pub fn tab(name: impl Into<String>, label: &'static str, bar: f32, selected: impl Fn() -> bool + Copy + 'static, click: impl Fn() + 'static) -> Element {
    tab_with(name, label, bar, selected, click, None)
}

/// 同 [`tab`]，字后面多一样东西（控制台页签上新来的错误几条；它自己留和字之间的空）
pub fn tab_with(name: impl Into<String>, label: &'static str, bar: f32, selected: impl Fn() -> bool + Copy + 'static, click: impl Fn() + 'static, extra: Option<Element>) -> Element {
    let hovered = signal(false);
    let (pad, top, radius) = TAB;
    let height = bar - top;
    // 指着时的底：和选中的一样的形状，下边贴着内容
    let hover_shape = rect()
        .inset_top(0)
        .inset_bottom(-radius)
        .inset_left(0)
        .inset_right(0)
        .radius(radius)
        .background(move || if hovered.get() && !selected() { strip_hover() } else { Color::TRANSPARENT });
    let body = column().height(height).shrink(0).clip(true).child(hover_shape).child(
        row()
            .height(height + radius)
            .shrink(0)
            .padding_bottom(radius)
            .padding_x(pad)
            .radius(radius)
            .align(Align::Center)
            .justify(Justify::Center)
            .background(move || if selected() { pane() } else { Color::TRANSPARENT })
            .child(
                text(label)
                    .font_size(12.5)
                    .font_weight(move || if selected() { MEDIUM } else { 400.0 })
                    .color(move || if selected() || hovered.get() { ink() } else { ink2() }),
            )
            .children(extra),
    );
    row()
        .name(name.into())
        .focusable(true)
        .accessibility_role(Role::Tab)
        .accessibility_selected(selected)
        .accessibility_name(label)
        .align(Align::End)
        .shrink(0)
        .margin_x(-radius)
        .stack_order(move || i32::from(selected()))
        .cursor(aureole::Cursor::Pointer)
        .on_hover(move |inside| hovered.set(inside))
        .on_click(click)
        .child(tab_foot(selected, true))
        .child(body)
        .child(tab_foot(selected, false))
}

/// 选中的页签底下的一只脚：只画内容底色的那一小块（方块减去圆心在上角的四分之一圆），露出一段向外弯的弧。
/// 别的地方是透明的，盖在旁边页签的下角上也看得到旁边页签自己的底色
fn tab_foot(selected: impl Fn() -> bool + Copy + 'static, left_side: bool) -> Element {
    let r = TAB.2;
    let shape = if left_side { format!("M{r} 0 L{r} {r} L0 {r} A{r} {r} 0 0 0 {r} 0 Z") } else { format!("M0 0 L0 {r} L{r} {r} A{r} {r} 0 0 1 0 0 Z") };
    let shape = VectorPath::svg(&shape);
    canvas(move |cx| {
        if selected() {
            cx.fill_path(&shape, pane());
        }
    })
    .size(r, r)
    .shrink(0)
}
