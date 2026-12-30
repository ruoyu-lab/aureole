//! 窗口：打开多个窗口、管理窗口、查询当前窗口。
//!
//! 所有窗口在同一个主线程、共享同一个响应式运行时：窗口之间通信就是共享信号，
//! 一个窗口改了信号，另一个窗口里绑定它的属性自动更新。每个窗口有自己的元素树、
//! 帧时钟和渲染线程，GPU 设备共用一个。
//!
//! [`Window::open`] 可以在任何地方调用（包括处理器）：请求排进队列，事件循环下一轮创建窗口。
//! [`WindowHandle`] 像信号一样是 `Copy` 的句柄，窗口的大小、位置、焦点、全屏状态都是响应式的，
//! 可以直接绑定到界面上。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use raw_window_handle::HasWindowHandle;
use reactive::{Scope, Signal, signal};
use platform::{TitleBar, TitleBarOptions, WindowMaterial};
use render::{DEFAULT_MAX_FRAME_LATENCY, PresentMode, clamp_max_frame_latency};
use scene::{Color, Number};

use crate::display_color::{ColorOutput, DisplayColor};
use crate::native_window::NativeWindow;
use aureole_core::host::{WindowId, current_window_id, run_in_window};
use aureole_core::{Builtin, DisplayInfo, Element, IntoHandler, IntoProp, Prop, TitleBarInfo, View};

/// 叫醒事件循环的原因。要在主线程上做的事（后台任务做完、图片解码好、文件读好、菜单和托盘被点了、
/// 系统设置变了、打开请求、渲染线程换不了 GPU）都投递进核心的收件箱（`MainThreadSender`），这里只剩叫醒：
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[derive(Debug)]
pub(crate) enum UserEvent {
    /// 收件箱从空变成非空（核心的 `MainThreadWaker`）；窗口请求（打开、关闭、退出）也用它叫醒
    Wake,
    /// 帧时钟的后台线程等到了一帧（Windows）：只把帧交出去，不恢复别的窗口的时钟
    Frame,
    /// 辅助技术要树、请求操作。无障碍适配器的接口只收事件循环代理，带着它要的事件类型，所以单独一种
    Accessibility(accesskit_winit::Event),
    /// 平台层接到的文件拖放（窗口库不管文件的平台）：换成窗口库一样的窗口事件，走同一条路
    Window(winit::window::WindowId, winit::event::WindowEvent),
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl From<accesskit_winit::Event> for UserEvent {
    fn from(event: accesskit_winit::Event) -> Self {
        Self::Accessibility(event)
    }
}

/// 一个窗口的描述，[`Window::open`] 之后才创建。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # fn settings() -> impl View { rect() }
/// let count = signal(0);
/// let handle = Window::new(move || text(move || format!("点了 {} 次", count.get())))
///     .title("计数")
///     .size(320, 200)
///     .always_on_top(true)
///     .open();
/// ```
pub struct Window {
    #[cfg(all(feature = "devtools", not(any(target_os = "android", target_os = "ios"))))]
    pub(crate) restore_id: Option<String>,
    pub(crate) build: Box<dyn FnOnce() -> Element>,
    pub(crate) title: Prop<String>,
    pub(crate) size: [f32; 2],
    pub(crate) position: Option<[f32; 2]>,
    pub(crate) min_size: Option<[f32; 2]>,
    pub(crate) resizable: bool,
    pub(crate) always_on_top: bool,
    pub(crate) active: bool,
    pub(crate) fullscreen: bool,
    pub(crate) decorations: bool,
    pub(crate) background: Option<Color>,
    pub(crate) on_close_request: Option<OnCloseRequest>,
    pub(crate) color_output: ColorOutput,
    pub(crate) title_bar: TitleBar,
    pub(crate) title_bar_options: TitleBarOptions,
    pub(crate) backdrop: WindowMaterial,
    pub(crate) present_mode: PresentMode,
    pub(crate) max_frame_latency: u32,
    pub(crate) max_frame_rate: Option<f32>,
    pub(crate) input_latency: Option<crate::InputLatency>,
}

/// 修整帧率上限：只接受正的有限值，最高 1000Hz
pub(crate) fn sanitize_frame_rate(fps: f32) -> Option<f32> {
    (fps.is_finite() && fps > 0.0).then_some(fps.min(1000.0))
}

/// 关窗口前问一下的处理器
pub(crate) type OnCloseRequest = Rc<dyn Fn(&CloseRequest)>;

/// 用户请求关闭窗口的原因，见 [`CloseRequest::reason`]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CloseReason {
    /// 关闭这个窗口（点了窗口的关闭按钮、按了关闭窗口的快捷键等）
    Window,
    /// 退出整个应用（应用菜单里的"退出"、`Cmd+Q`、程序坞里的"退出"、系统注销等）
    Quit,
}

/// 用户请求关闭窗口（点了关闭按钮、按了关闭快捷键，或者用户要退出整个应用），见 [`Window::on_close_request`]
#[derive(Debug)]
pub struct CloseRequest {
    reason: CloseReason,
    prevented: Cell<Builtin>,
}

impl Default for CloseRequest {
    fn default() -> Self {
        Self::new(CloseReason::Window)
    }
}

impl CloseRequest {
    pub(crate) fn new(reason: CloseReason) -> Self {
        Self { reason, prevented: Cell::new(Builtin::empty()) }
    }

    /// 这次关闭请求的原因：关闭单个窗口（[`CloseReason::Window`]），还是退出整个应用（[`CloseReason::Quit`]）
    pub fn reason(&self) -> CloseReason {
        self.reason
    }

    /// 取消内置行为：`Builtin::CLOSE`（或 `Builtin::ALL`）是不关窗口
    pub fn prevent_builtin(&self, builtin: Builtin) {
        self.prevented.set(self.prevented.get() | builtin);
    }

    /// 这些内置行为是不是已经被取消了
    pub fn is_builtin_prevented(&self, builtin: Builtin) -> bool {
        self.prevented.get().contains(builtin)
    }
}

impl Window {
    /// `build` 在窗口创建后调用一次，返回根视图；这时 [`current_window`] 就是这个窗口
    pub fn new<V: View>(build: impl FnOnce() -> V + 'static) -> Self {
        Self::from_builder(Box::new(move || build().into_element()))
    }

    fn from_builder(build: Box<dyn FnOnce() -> Element>) -> Self {
        Self {
            #[cfg(all(feature = "devtools", not(any(target_os = "android", target_os = "ios"))))]
            restore_id: None,
            build,
            title: Prop::Static("Aureole".into()),
            size: [960.0, 640.0],
            position: None,
            min_size: None,
            resizable: true,
            always_on_top: false,
            active: true,
            fullscreen: false,
            decorations: true,
            background: None,
            on_close_request: None,
            color_output: ColorOutput::Auto,
            title_bar: TitleBar::System,
            title_bar_options: TitleBarOptions::default(),
            backdrop: WindowMaterial::Opaque,
            present_mode: PresentMode::Vsync,
            max_frame_latency: DEFAULT_MAX_FRAME_LATENCY,
            max_frame_rate: None,
            input_latency: None,
        }
    }

    /// 标题，可以绑定信号
    pub fn title<S: Into<String> + 'static>(mut self, title: impl IntoProp<S>) -> Self {
        self.title = title.into_prop().map(S::into);
        self
    }

    /// 内容区的初始大小，逻辑像素；整数、浮点数都行（`.size(960, 640)`）
    pub fn size(mut self, width: impl Number, height: impl Number) -> Self {
        self.size = [width.to_f32(), height.to_f32()];
        self
    }

    /// 初始位置（整个窗口连同标题栏的左上角，在屏幕上的逻辑像素坐标）；不指定时由系统决定。
    /// 和 [`WindowHandle::position`]、[`WindowHandle::set_position`] 是同一个点：存下的位置下次照样放回去
    pub fn position(mut self, x: impl Number, y: impl Number) -> Self {
        self.position = Some([x.to_f32(), y.to_f32()]);
        self
    }

    /// 用户拖动缩放时的最小大小
    pub fn min_size(mut self, width: impl Number, height: impl Number) -> Self {
        self.min_size = Some([width.to_f32(), height.to_f32()]);
        self
    }

    /// 用户能否拖动改变大小，默认能
    pub fn resizable(mut self, resizable: bool) -> Self {
        self.resizable = resizable;
        self
    }

    /// 置顶：总在其他窗口上面
    pub fn always_on_top(mut self, on_top: bool) -> Self {
        self.always_on_top = on_top;
        self
    }

    /// 打开时是否成为前台窗口、拿到键盘（默认是）。`false` 时显示出来但不抢焦点：
    /// 正在别的窗口里拖动时打开窗口要这样，焦点被抢走那边的拖动就取消了。之后要它到前面用 [`WindowHandle::focus`]
    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    /// 以全屏打开
    pub fn fullscreen(mut self, fullscreen: bool) -> Self {
        self.fullscreen = fullscreen;
        self
    }

    /// 是否有系统的标题栏和边框
    pub fn decorations(mut self, decorations: bool) -> Self {
        self.decorations = decorations;
        self
    }

    /// 窗口的背景色。不设置时是调色板的窗口底色（跟着应用的外观）；有窗口材质（[`Window::backdrop`]）时不设置是透明的，设了就是盖在材质上的一层，可以带透明度
    pub fn background(mut self, color: Color) -> Self {
        self.background = Some(color);
        self
    }

    /// 窗口的标题栏。[`TitleBar::Hidden`]：内容铺满整个窗口，标题栏透明、不显示标题文字，标题栏由应用自己画，
    /// 元素上用 `window_drag_area` 声明哪里能拖动窗口，用 `title_bar_info()` 读标题栏占了多少。
    /// macOS 上系统的窗口按钮（红绿灯）还在；Windows、Linux 上按钮也要自己画（有没有见 [`crate::Capabilities::supports_title_bar_controls`]）。
    /// Windows 上这样的窗口不挂菜单栏（菜单栏长在系统的标题栏下面）
    ///
    /// ```no_run
    /// # use aureole::prelude::*;
    /// use aureole::{TitleBar, title_bar_info};
    /// Window::new(|| {
    ///     column().child(
    ///         row()
    ///             .window_drag_area(true)
    ///             .height(move || px(title_bar_info().height))
    ///             .child(text("我的应用").margin_left(move || px(title_bar_info().inset_left))),
    ///     )
    /// })
    /// .title_bar(TitleBar::Hidden)
    /// .open();
    /// ```
    pub fn title_bar(mut self, title_bar: TitleBar) -> Self {
        self.title_bar = title_bar;
        self
    }

    /// 系统窗口按钮（macOS 的红绿灯）的位置：第一个按钮的左边、上边离窗口左上角多远，逻辑像素。窗口缩放、进出全屏后保持。
    /// 标题栏的高度跟着变成"按钮的高度加两倍的上边距"，按钮在这一条里竖直居中。只有隐藏了标题栏（[`Window::title_bar`]）的窗口有用；
    /// 没有系统窗口按钮的平台上不起作用
    pub fn title_bar_controls_position(mut self, x: impl Number, y: impl Number) -> Self {
        self.title_bar_options.controls_position = Some([x.to_f32(), y.to_f32()]);
        self
    }

    /// 窗口背后透出系统的材质（默认 [`WindowMaterial::Opaque`]：不透明，渲染路径和开销都和没有这个功能时一样）。
    /// 窗口清屏成透明（有 [`Window::background`] 时清成它），没被不透明的元素盖住的地方透出后面的东西；窗口失去焦点时的样子跟系统。
    /// 这个平台没有窗口材质（见 [`crate::Capabilities::supports_window_backdrop`]）时照常画不透明的背景。
    /// Windows 上要在打开窗口时就设（表面建在系统合成的对象上才能带透明），之后才能用 [`WindowHandle::set_backdrop`] 切换
    pub fn backdrop(mut self, backdrop: WindowMaterial) -> Self {
        self.backdrop = backdrop;
        self
    }

    /// 表面的颜色输出（默认 [`ColorOutput::Auto`]：画面里有广色域、HDR 的内容，显示器又支持时
    /// 才用扩展范围的表面）。见 [`aureole_core::WideColor`]、[`WindowHandle::display_color`]
    pub fn color_output(mut self, output: ColorOutput) -> Self {
        self.color_output = output;
        self
    }

    /// 窗口表面的呈现方式（默认 [`PresentMode::Vsync`]：垂直同步）。
    ///
    /// - [`PresentMode::LowLatency`]：优先 `Mailbox`，不支持时退回 `Fifo`；
    /// - [`PresentMode::Immediate`]：优先 `Immediate`，不支持时依次退回 `Mailbox`、`Fifo`；
    ///   搭配开启了 `uncapped(true)` 的连续出帧 `gpu_surface` 时，渲染线程可绕过显示器刷新率连续提交。
    pub fn present_mode(mut self, mode: PresentMode) -> Self {
        self.present_mode = mode;
        self
    }

    /// 窗口交换链允许排队的最大在途帧延迟（合法范围 `1..=3`，默认 `2`，超出范围自动夹取）。
    ///
    /// 设为 `1` 可降低输入到显示的排队延迟，但可能略微降低吞吐；底层图形驱动还会按硬件支持范围再裁剪（例如 Metal 上限为 2）
    pub fn max_frame_latency(mut self, latency: u32) -> Self {
        self.max_frame_latency = clamp_max_frame_latency(latency);
        self
    }

    /// 限制整个窗口的出帧上限（每秒最多 `fps` 帧）；同时存在开发工具限帧或系统低电量模式时取较小值。
    /// 输入到达后的第一帧不跳过；运行期可用 [`WindowHandle::set_max_frame_rate`] 动态修改或取消。
    /// 非正数或非有限值视为不限
    pub fn max_frame_rate(mut self, fps: f32) -> Self {
        self.max_frame_rate = sanitize_frame_rate(fps);
        self
    }

    /// 采集本窗口的输入到呈现延迟。每个窗口单独使用一个 [`crate::InputLatency`]。
    pub fn input_latency(mut self, probe: crate::InputLatency) -> Self {
        self.input_latency = Some(probe);
        self
    }

    /// 用户点关闭按钮、从应用菜单或程序坞退出时先问一下：调用 `e.prevent_builtin(Builtin::CLOSE)` 就不关
    /// （比如有没保存的修改），用 [`CloseRequest::reason`] 区分是关单个窗口（[`CloseReason::Window`]）还是退出整个应用（[`CloseReason::Quit`]）。
    /// 退出时每个窗口都问，有一个不让关就不退出。[`WindowHandle::close`] 和 [`quit`] 不经过这里
    ///
    /// 关窗口时收起来、退出时先问的写法：
    ///
    /// ```no_run
    /// # use aureole::prelude::*;
    /// # use aureole::{Builtin, CloseReason, CloseRequest};
    /// let dirty = signal(true);
    /// let asking_quit = signal(false);
    /// Window::new(|| text("编辑器")).on_close_request(move |e: &CloseRequest| {
    ///     match e.reason() {
    ///         CloseReason::Window => {
    ///             // 点关闭按钮时收起来，不关窗口
    ///             e.prevent_builtin(Builtin::CLOSE);
    ///             if let Some(w) = current_window() {
    ///                 w.set_minimized(true);
    ///             }
    ///         }
    ///         CloseReason::Quit if dirty.get_untracked() => {
    ///             // 退出应用时有未保存修改：先拦下，确认后再调 `aureole::quit()`
    ///             e.prevent_builtin(Builtin::CLOSE);
    ///             asking_quit.set(true);
    ///         }
    ///         _ => {}
    ///     }
    /// });
    /// ```
    ///
    /// 处理器只收 `Fn(&CloseRequest)`、返回 `()`：以前返回 `false` 表示不关，现在要调
    /// `prevent_builtin(Builtin::CLOSE)`。返回 `bool` 的旧写法编译不过，不会被悄悄丢掉
    pub fn on_close_request(mut self, handler: impl Fn(&CloseRequest) + 'static) -> Self {
        self.on_close_request = Some(IntoHandler::<CloseRequest, fn(&CloseRequest)>::into_handler(handler));
        self
    }

    /// 开发重启时，按稳定标识恢复这个窗口的几何、具名焦点和滚动位置。
    /// 主窗口已有默认标识。子窗口需由应用重新打开，并给每个窗口不同的标识。
    #[cfg(all(feature = "devtools", not(any(target_os = "android", target_os = "ios"))))]
    pub fn restore_id(mut self, id: impl Into<String>) -> Self {
        let id = id.into();
        self.restore_id = (!id.trim().is_empty()).then(|| format!("child:{id}"));
        self
    }

    /// 打开窗口：事件循环下一轮创建。返回的句柄马上就能用（窗口创建前的设置会在创建后补上）
    pub fn open(self) -> WindowHandle {
        let handle = with_registry(|r| {
            r.next += 1;
            let handle = WindowHandle(r.next);
            // 每个窗口有独立作用域（脱离调用方的当前作用域），关窗时随条目一起释放
            let scope = reactive::detached(Scope::new);
            let [w, h] = self.size;
            let state = scope.run(|| State {
                open: signal(true),
                size: signal([w, h]),
                position: signal(self.position.unwrap_or([0.0, 0.0])),
                focused: signal(false),
                fullscreen: signal(self.fullscreen),
                minimized: signal(false),
                maximized: signal(false),
                display: signal(DisplayColor::SDR),
                title_bar: signal(TitleBarInfo::default()),
                backdrop: signal(self.backdrop),
                cursor_locked: signal(false),
                title: signal(String::new()),
                drawn_title_bar: signal(false),
            });
            let entry = Entry {
                window: None, state, scope, pending: Vec::new(), raw_motion: Vec::new(),
                #[cfg(feature = "testing")]
                playback: Rc::default(),
            };
            r.windows.insert(handle.0, entry);
            r.requests.push(Request::Open(handle, self));
            handle
        });
        wake();
        handle
    }
}

/// 窗口的句柄。像信号一样是 `Copy` 的，可以随便放进闭包。
/// 读取状态的方法是响应式的：在绑定里读，窗口状态变化时自动更新
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowHandle(u64);

impl WindowHandle {
    /// 核心里的身份
    pub(crate) fn id(self) -> WindowId {
        WindowId(self.0)
    }

    /// 编号（开发工具的协议里认窗口用）
    #[cfg(feature = "devtools")]
    pub(crate) fn raw(self) -> u64 {
        self.0
    }

    fn state(self) -> Option<State> {
        with_registry(|r| r.windows.get(&self.0).map(|entry| entry.state))
    }

    /// 开着时读信号（响应式），关了以后读关窗那一刻留下的值
    fn read<T>(self, live: impl FnOnce(State) -> Option<T>, last: impl FnOnce(&Last) -> T) -> Option<T> {
        match self.state() {
            Some(state) => live(state),
            None => with_registry(|r| r.closed.get(&self.0).map(last)),
        }
    }

    /// 还开着（关掉以后变成 `false`）
    pub fn is_open(self) -> bool {
        self.state().and_then(|s| s.open.try_get()).unwrap_or(false)
    }

    /// 内容区大小，逻辑像素
    pub fn size(self) -> [f32; 2] {
        self.read(|s| s.size.try_get(), |l| l.size).unwrap_or([0.0; 2])
    }

    /// 窗口左上角在屏幕上的位置，逻辑像素
    pub fn position(self) -> [f32; 2] {
        self.read(|s| s.position.try_get(), |l| l.position).unwrap_or([0.0; 2])
    }

    /// 内容区左上角此刻在屏幕上的位置，逻辑像素（不含系统标题栏，和事件的窗口坐标同一个原点）。
    /// 直接问系统、不是响应式的；窗口还没建好、问不到时为 `None`
    pub fn content_position(self) -> Option<[f32; 2]> {
        let window = native(self)?;
        let [x, y] = window.inner_position()?;
        let scale = window.scale_factor();
        Some([(x as f64 / scale) as f32, (y as f64 / scale) as f32])
    }

    /// 指针此刻相对内容区左上角的位置，逻辑像素，可能在窗口外。直接问系统，不等事件：
    /// 拖着窗口自己移动时事件里的窗口坐标可能还是移动前的，用它才跟手。平台问不到时为 `None`
    pub fn pointer_position(self) -> Option<[f32; 2]> {
        let window = native(self)?;
        crate::system::backend().window().pointer_position(&*window)
    }

    /// 是否是当前接收键盘输入的窗口
    pub fn is_focused(self) -> bool {
        self.state().and_then(|s| s.focused.try_get()).unwrap_or(false)
    }

    /// 是否全屏
    pub fn is_fullscreen(self) -> bool {
        self.read(|s| s.fullscreen.try_get(), |l| l.fullscreen).unwrap_or(false)
    }

    /// 是否最小化了：[`WindowHandle::set_minimized`] 马上反映出来，用户从系统里最小化、还原时跟着窗口事件更新；
    /// 平台支持直接查询时以系统实时状态为准（最小化动画结束后即使没有紧跟着新事件也不滞后）。
    /// Wayland 不告诉应用窗口最小化了没有，那里一直是最后一次 `set_minimized` 的值
    pub fn is_minimized(self) -> bool {
        let cached = self.read(|s| s.minimized.try_get(), |l| l.minimized).unwrap_or(false);
        native(self).and_then(|w| w.is_minimized()).unwrap_or(cached)
    }

    /// 是否最大化了：[`WindowHandle::set_maximized`] 马上反映出来，用户从系统里最大化、还原时跟着窗口事件更新
    pub fn is_maximized(self) -> bool {
        self.read(|s| s.maximized.try_get(), |l| l.maximized).unwrap_or(false)
    }

    /// 窗口所在显示器的刷新率，赫兹（刷新率可变的屏幕是系统报的那一档，一般是上限，比如 120）。
    /// 窗口还没建好、系统问不到时为 `None`。每次调用都问一次系统，不要每帧调。
    /// 给自己按屏幕的节奏出画面的东西用（内嵌的 CEF 视图让内核按它出帧）
    pub fn refresh_rate(self) -> Option<f32> {
        native(self)?.refresh_rate()
    }

    /// 窗口所在显示器的颜色能力（广色域、HDR 的余量）和窗口此刻的输出方式。
    /// 窗口挪到别的显示器、调亮度、开始显示 HDR 内容时会变（每 0.5 秒问一次显示器）
    pub fn display_color(self) -> DisplayColor {
        self.read(|s| s.display.try_get(), |l| l.display).unwrap_or(DisplayColor::SDR)
    }

    /// 隐藏了的标题栏（[`Window::title_bar`]）占了多少：高度、系统窗口按钮在哪、标题栏的内容要让开多少。
    /// 窗口缩放、进出全屏、挪了按钮时变。在窗口自己的视图里用 `aureole::title_bar_info()` 更方便（测试工具里也有）
    pub fn title_bar_info(self) -> TitleBarInfo {
        self.read(|s| s.title_bar.try_get(), |l| l.title_bar).unwrap_or_default()
    }

    /// 窗口此刻的材质（[`Window::backdrop`]）。平台不支持、设不上时是 [`WindowMaterial::Opaque`]
    pub fn backdrop(self) -> WindowMaterial {
        self.read(|s| s.backdrop.try_get(), |l| l.backdrop).unwrap_or(WindowMaterial::Opaque)
    }

    /// 换窗口的材质。透明和不透明之间切换时窗口换清屏的颜色，下一帧生效。平台不支持、设不上时记一条警告，窗口保持原样。
    /// Windows 上打开窗口时没有设材质的，之后也设不上
    pub fn set_backdrop(self, backdrop: WindowMaterial) {
        request(Request::Backdrop(self, backdrop));
    }

    /// 动态设置或取消整个窗口的帧率上限（`None` 或非正、非有限值表示不限，回到显示器刷新率）。
    /// 同时存在开发工具限帧或系统低电量模式时取较小值；输入到达后的第一帧不跳过
    pub fn set_max_frame_rate(self, fps: Option<f32>) {
        request(Request::MaxFrameRate(self, fps.and_then(sanitize_frame_rate)));
    }

    /// 改系统窗口按钮（macOS 的红绿灯）的位置，见 [`Window::title_bar_controls_position`]
    pub fn set_title_bar_controls_position(self, x: impl Number, y: impl Number) {
        let options = TitleBarOptions { controls_position: Some([x.to_f32(), y.to_f32()]) };
        self.with_window(move |w| {
            if let Err(error) = crate::system::backend().window().set_title_bar_options(w, options) {
                tracing::warn!("挪不了窗口按钮：{error}");
            }
        });
    }

    /// 关闭窗口（不经过 [`Window::on_close_request`]）
    pub fn close(self) {
        with_registry(|r| r.requests.push(Request::Close(self)));
        wake();
    }

    /// 把窗口带到最前面并获得焦点；最小化了先还原（macOS 上隐藏了的应用也先显示出来）
    pub fn focus(self) {
        self.with_window(move |w| {
            if crate::system::backend().window().bring_to_front(w).is_err() {
                w.set_minimized(false);
                w.focus_window();
            }
            move_to_front(self);
        });
    }

    /// 放到最前面，但不抢焦点、不激活应用、不还原最小化（拖动中让目标窗口盖住被拖着的窗口：焦点被抢走那边的拖动就取消了）。
    /// 要拿到焦点用 [`WindowHandle::focus`]；平台做不到或窗口已最小化时什么也不做
    pub fn raise(self) {
        self.with_window(move |w| {
            if w.is_minimized() != Some(true) && crate::system::backend().window().raise_inactive(w) {
                move_to_front(self);
            }
        });
    }

    /// 暂时藏起窗口：看不见、不挡别的窗口，但窗口还在原处、不关、不丢焦点，正在进行的拖动照常收到移动和松开
    /// （拖着窗口停到别的窗口的落点上时用）。`false` 原样出现。平台做不到时什么也不做
    pub fn set_cloaked(self, cloaked: bool) {
        self.with_window(move |w| {
            crate::system::backend().window().set_cloaked(w, cloaked);
        });
    }

    /// 改标题
    pub fn set_title(self, title: impl Into<String>) {
        let title = title.into();
        if let Some(state) = self.state() {
            state.title.set_if_changed(title.clone());
        }
        self.with_window(move |w| {
            w.set_title(&title);
            // 改标题时系统可能重新摆放标题栏
            crate::system::backend().window().refresh_title_bar(w);
        });
    }

    /// 改内容区大小，逻辑像素（整数、浮点数都行，同 [`Window::size`]）
    pub fn set_size(self, width: impl Number, height: impl Number) {
        let (width, height) = (width.to_f64(), height.to_f64());
        self.with_window(move |w| {
            // 隐藏了标题栏的窗口（Windows）：窗口库换算大小时不知道内容区外面还留着系统的边框，加上再要
            match crate::system::backend().window().hidden_title_bar_frame(w) {
                Some([extra_width, extra_height]) => {
                    let scale = w.scale_factor();
                    let pw = (width * scale).round() as u32;
                    let ph = (height * scale).round() as u32;
                    w.request_inner_size_physical(pw + extra_width, ph + extra_height);
                }
                None => {
                    w.request_inner_size_logical(width, height + f64::from(drawn_title_bar_height(self)));
                }
            }
        });
    }

    /// 把窗口左上角移到屏幕上的 (x, y)，逻辑像素（整数、浮点数都行，同 [`Window::position`]）
    pub fn set_position(self, x: impl Number, y: impl Number) {
        let (x, y) = (x.to_f64(), y.to_f64());
        self.with_window(move |w| w.set_outer_position(x, y));
    }

    /// iOS 窗口的根视图，可用来挂载系统提供的子视图。窗口尚未建好或已经关闭时返回 `None`。
    #[cfg(target_os = "ios")]
    pub fn ui_view(self) -> Option<objc2::rc::Retained<objc2_ui_kit::UIView>> {
        use raw_window_handle::RawWindowHandle;
        let window = native(self)?;
        let RawWindowHandle::UiKit(handle) = window.window_handle().ok()?.as_raw() else { return None };
        // SAFETY: 登记表和 UIKit 都只在主线程访问，借用原生窗口期间它持有有效的 UIView。
        unsafe { objc2::rc::Retained::retain(handle.ui_view.cast().as_ptr()) }
    }

    /// 当前窗口所在的显示器。窗口还未建好或平台无法识别时为 `None`。
    pub fn current_display(self) -> Option<DisplayInfo> {
        native(self)?.current_display()
    }

    /// 在指定显示器上进入全屏。用 [`crate::displays`] 返回的显示器快照匹配，避免拔屏后投到其他屏幕。
    /// 窗口还没建好、显示器已变更或平台不支持时返回 `false`。
    pub fn set_fullscreen_on(self, display: &DisplayInfo) -> bool {
        let Some(window) = native(self) else { return false };
        if !window.fullscreen_on(display) {
            return false;
        }
        if let Some(state) = self.state() {
            state.fullscreen.set(true);
        }
        true
    }

    /// 进入或退出全屏
    pub fn set_fullscreen(self, fullscreen: bool) {
        self.with_window(move |w| w.set_fullscreen(fullscreen));
        if let Some(state) = self.state() {
            state.fullscreen.set(fullscreen);
        }
    }

    /// 置顶：总在其他窗口上面
    pub fn set_always_on_top(self, on_top: bool) {
        self.with_window(move |w| w.set_always_on_top(on_top));
    }

    /// 最小化或还原
    pub fn set_minimized(self, minimized: bool) {
        self.with_window(move |w| w.set_minimized(minimized));
        if let Some(state) = self.state() {
            state.minimized.set_if_changed(minimized);
        }
    }

    /// 最大化或还原
    pub fn set_maximized(self, maximized: bool) {
        // macOS 的缩放动画在调用里同步跑完，要在窗口库的事件回调外面开始，动画的每一步才收得到改大小的事件、出得了帧
        self.with_window(move |_| {
            crate::system::backend().window().run_outside_event_callback(Box::new(move || {
                let Some(window) = native(self) else { return };
                ZOOMING.with(|z| z.set(Some(self)));
                window.set_maximized(maximized);
                ZOOMING.with(|z| z.set(None));
            }));
        });
        if let Some(state) = self.state() {
            state.maximized.set_if_changed(maximized);
        }
    }

    /// 是否处于指针锁定模式（[`WindowHandle::set_cursor_locked`]），失去窗口焦点或关窗时自动释放为 `false`
    pub fn is_cursor_locked(self) -> bool {
        self.state().and_then(|s| s.cursor_locked.try_get()).unwrap_or(false)
    }

    /// 锁定或释放系统鼠标指针（适用于 3D 自由飞行、第一人称视角等相对位移操控）。
    /// 锁定时优先使用系统硬件指针锁定并隐藏光标（不支持时退回窗口内限位），窗口失焦或关闭时自动解锁并恢复光标
    pub fn set_cursor_locked(self, locked: bool) {
        self.with_window(move |w| w.set_cursor_locked(locked));
        if let Some(state) = self.state() {
            state.cursor_locked.set_if_changed(locked);
        }
    }

    /// 注册硬件相对鼠标位移监听（仅在窗口获焦时触发，单位为设备原始位移 `[dx, dy]`），
    /// 自动绑定到当前响应式作用域并在作用域释放时自动退订；常与 [`WindowHandle::set_cursor_locked`] 配合驱动 3D 自由漫游视角
    pub fn on_raw_mouse_delta(self, handler: impl Fn([f64; 2]) + 'static) {
        let cb: Rc<dyn Fn([f64; 2])> = Rc::new(handler);
        let token = with_registry(|r| {
            r.next_motion += 1;
            let token = r.next_motion;
            if let Some(entry) = r.windows.get_mut(&self.0) {
                entry.raw_motion.push((token, cb));
            }
            token
        });
        reactive::on_cleanup(move || {
            with_registry(|r| {
                if let Some(entry) = r.windows.get_mut(&self.0) {
                    entry.raw_motion.retain(|(id, _)| *id != token);
                }
            });
        });
    }

    /// 窗口已经创建就马上执行；还在排队就等创建后执行。
    /// 不在借用登记表的时候调用，闭包里可以再用窗口的方法
    fn with_window(self, f: impl FnOnce(&dyn NativeWindow) + 'static) {
        let mut f = Some(f);
        let window = with_registry(|r| {
            let entry = r.windows.get_mut(&self.0)?;
            match &entry.window {
                Some(window) => Some(window.clone()),
                None => {
                    entry.pending.extend(f.take().map(|f| Box::new(f) as Box<dyn FnOnce(&dyn NativeWindow)>));
                    None
                }
            }
        });
        if let (Some(window), Some(f)) = (window, f) {
            f(&*window);
        }
    }
}

/// 正在构建视图、处理事件或推进帧的窗口。在 `Harness` 里是 `None`
pub fn current_window() -> Option<WindowHandle> {
    current_window_id().map(|id| WindowHandle(id.0))
}

/// 当前所有已打开的窗口，按屏幕上从前到后的叠放顺序排列（最前面的窗口排在最前）。
///
/// 直接向系统查询实时叠放次序（非响应式）；平台问不到全局叠放顺序时（如 Wayland）按最近获得焦点或置前的次序返回。
/// 无头测试环境里没有真实窗口时返回空列表
pub fn windows() -> Vec<WindowHandle> {
    let list: Vec<(WindowHandle, Rc<dyn NativeWindow>)> = with_registry(|r| {
        r.z_order
            .iter()
            .filter_map(|&h| r.windows.get(&h.0).and_then(|e| e.window.clone()).map(|w| (h, w)))
            .collect()
    });
    if list.len() <= 1 {
        return list.into_iter().map(|(h, _)| h).collect();
    }
    let refs: Vec<&dyn HasWindowHandle> = list.iter().map(|(_, w)| &**w as &dyn HasWindowHandle).collect();
    match crate::system::backend().window().sort_windows_front_to_back(&refs) {
        Some(order) if order.len() == list.len() => order.into_iter().map(|i| list[i].0).collect(),
        _ => list.into_iter().map(|(h, _)| h).collect(),
    }
}

/// 关闭所有窗口，退出应用
pub fn quit() {
    with_registry(|r| r.requests.push(Request::Quit));
    wake();
}

/// 用户要退出（应用菜单里的"退出"、程序坞）：先问每个窗口的 [`Window::on_close_request`]，有一个不让关就不退
#[cfg(feature = "menus")]
pub(crate) fn ask_to_quit() {
    with_registry(|r| r.requests.push(Request::AskQuit));
    wake();
}

/// 窗口的响应式状态，信号放在该窗口自己的作用域里，关窗时释放；旧句柄读到关窗那一刻的值（见 `Last`）
#[derive(Clone, Copy)]
pub(crate) struct State {
    pub open: Signal<bool>,
    pub size: Signal<[f32; 2]>,
    pub position: Signal<[f32; 2]>,
    pub focused: Signal<bool>,
    pub fullscreen: Signal<bool>,
    pub minimized: Signal<bool>,
    pub maximized: Signal<bool>,
    pub display: Signal<DisplayColor>,
    pub title_bar: Signal<TitleBarInfo>,
    pub backdrop: Signal<WindowMaterial>,
    pub cursor_locked: Signal<bool>,
    /// 此刻的标题（框架自己画的标题栏显示它）
    pub title: Signal<String>,
    /// 标题栏由框架画在内容区的最上面（Linux 上合成器不画装饰时，见 `title_bar.rs`）：内容区的大小不算它
    pub drawn_title_bar: Signal<bool>,
}

/// 关窗那一刻的状态：信号释放了，旧句柄从这里读（开着、焦点关了以后总是 `false`，不用记）
#[derive(Clone, Copy)]
struct Last {
    size: [f32; 2],
    position: [f32; 2],
    fullscreen: bool,
    minimized: bool,
    maximized: bool,
    display: DisplayColor,
    title_bar: TitleBarInfo,
    backdrop: WindowMaterial,
}

impl Last {
    fn of(state: &State) -> Self {
        Self {
            size: state.size.get_untracked(),
            position: state.position.get_untracked(),
            fullscreen: state.fullscreen.get_untracked(),
            minimized: state.minimized.get_untracked(),
            maximized: state.maximized.get_untracked(),
            display: state.display.get_untracked(),
            title_bar: state.title_bar.get_untracked(),
            backdrop: state.backdrop.get_untracked(),
        }
    }
}

pub(crate) enum Request {
    Open(WindowHandle, Window),
    Close(WindowHandle),
    /// 像点了系统标题栏上的关闭按钮：先问 [`Window::on_close_request`]（框架自己画的标题栏上的关闭按钮）
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    AskClose(WindowHandle),
    Quit,
    /// 用户要退出：每个窗口都让关才退出
    #[cfg_attr(not(feature = "menus"), allow(dead_code))]
    AskQuit,
    /// 换窗口的材质
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    Backdrop(WindowHandle, WindowMaterial),
    /// 改窗口的帧率上限
    MaxFrameRate(WindowHandle, Option<f32>),
    /// 隐藏了的标题栏的度量可能变了（平台通知过来）：重新读
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    TitleBarChanged(WindowHandle),
}

/// 排一个窗口请求（事件循环下一轮处理）
pub(crate) fn request(request: Request) {
    with_registry(|r| r.requests.push(request));
    wake();
}

type Pending = Vec<Box<dyn FnOnce(&dyn NativeWindow)>>;
type RawMotionHandler = Rc<dyn Fn([f64; 2])>;

struct Entry {
    window: Option<Rc<dyn NativeWindow>>,
    state: State,
    scope: Scope,
    /// 窗口创建前调用的设置，创建后补上
    pending: Pending,
    /// 硬件相对鼠标位移订阅表
    raw_motion: Vec<(u64, RawMotionHandler)>,
    #[cfg(feature = "testing")]
    playback: Rc<crate::testing::playback::Playback>,
}

#[derive(Default)]
struct Registry {
    next: u64,
    next_motion: u64,
    windows: HashMap<u64, Entry>,
    /// 关了的窗口最后的状态（几十个字节一个，不含信号）
    closed: HashMap<u64, Last>,
    /// 已打开窗口的兜底从前到后次序（打开、获焦、置前时移到最前，平台不支持查询叠放次序时直接用它）
    z_order: Vec<WindowHandle>,
    requests: Vec<Request>,
    /// 最近获得焦点的窗口
    last_focused: Option<WindowHandle>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::default();
    /// 正在按 [`WindowHandle::set_maximized`] 缩放的窗口（macOS 上缩放动画同步跑完，期间不断收到改大小的事件）
    static ZOOMING: Cell<Option<WindowHandle>> = const { Cell::new(None) };
}

fn with_registry<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    REGISTRY.with(|r| f(&mut r.borrow_mut()))
}

/// 有了窗口请求：叫醒事件循环处理（事件循环还没开始时什么都不做，开始后先处理排着的请求）
pub(crate) fn wake() {
    if let Some(waker) = aureole_core::host::main_thread_waker() {
        waker.wake();
    }
}

#[cfg(feature = "testing")]
pub(crate) fn playback(handle: WindowHandle) -> Option<Rc<crate::testing::playback::Playback>> {
    with_registry(|r| r.windows.get(&handle.0).map(|entry| entry.playback.clone()))
}

pub(crate) fn take_requests() -> Vec<Request> {
    with_registry(|r| std::mem::take(&mut r.requests))
}

pub(crate) fn state(handle: WindowHandle) -> Option<State> {
    handle.state()
}

/// 此刻的标题（响应式）：框架自己画的标题栏显示它
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn title(handle: WindowHandle) -> String {
    handle.state().map(|s| s.title.get()).unwrap_or_default()
}

/// 框架画在内容区最上面的标题栏此刻占多高（逻辑像素，不响应式）：没有、全屏时是 0。
/// 窗口库的内容区含着它，告诉应用的内容区大小要减掉、按应用要的大小改窗口时要加上
pub(crate) fn drawn_title_bar_height(handle: WindowHandle) -> f32 {
    let Some(state) = handle.state() else { return 0.0 };
    if state.drawn_title_bar.get_untracked() && !state.fullscreen.get_untracked() { crate::title_bar::DRAWN_HEIGHT } else { 0.0 }
}

/// 窗口正在按 [`WindowHandle::set_maximized`] 缩放：动画的中间几步窗口还不算最大化，不要拿来改已经设好的 `is_maximized`
pub(crate) fn is_zooming(handle: WindowHandle) -> bool {
    ZOOMING.with(|z| z.get() == Some(handle))
}

/// 已经创建的窗口（给需要原生窗口的系统功能，比如作为文件对话框的父窗口）
pub(crate) fn native(handle: WindowHandle) -> Option<Rc<dyn NativeWindow>> {
    with_registry(|r| r.windows.get(&handle.0).and_then(|entry| entry.window.clone()))
}

/// 应用的另一个窗口（开着、显示着、没最小化）盖着窗口 `handle` 的 `point`（窗口坐标，逻辑像素，在窗口外面）。
/// 问不到窗口位置（Wayland）时是 `false`。macOS 的屏幕坐标是逻辑的（每个窗口按自己的缩放换算），Windows 的是物理像素
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) fn app_window_at(handle: WindowHandle, point: [f32; 2]) -> bool {
    /// 窗口内容区在屏幕上的范围：左上角、大小
    fn area(window: &dyn NativeWindow) -> Option<([f64; 2], [f64; 2])> {
        let [px, py] = window.inner_position()?;
        let [pw, ph] = window.inner_size();
        let scale = if cfg!(target_os = "macos") { window.scale_factor() } else { 1.0 };
        Some(([px as f64 / scale, py as f64 / scale], [pw as f64 / scale, ph as f64 / scale]))
    }
    with_registry(|r| {
        let Some(source) = r.windows.get(&handle.0).and_then(|e| e.window.as_deref()) else { return false };
        let Some((origin, _)) = area(source) else { return false };
        let scale = if cfg!(target_os = "macos") { 1.0 } else { source.scale_factor() };
        let at = [origin[0] + f64::from(point[0]) * scale, origin[1] + f64::from(point[1]) * scale];
        r.windows.iter().filter(|(id, _)| **id != handle.0).filter_map(|(_, e)| e.window.as_deref()).any(|window| {
            window.is_visible() != Some(false)
                && window.is_minimized() != Some(true)
                && area(window).is_some_and(|(start, size)| (0..2).all(|i| at[i] >= start[i] && at[i] < start[i] + size[i]))
        })
    })
}

fn move_to_front(handle: WindowHandle) {
    with_registry(|r| {
        if r.windows.get(&handle.0).is_some_and(|e| e.window.is_some()) {
            r.z_order.retain(|&h| h != handle);
            r.z_order.insert(0, handle);
        }
    });
}

/// 窗口获得或失去焦点
pub(crate) fn set_focused(handle: WindowHandle, focused: bool) {
    if focused {
        with_registry(|r| {
            r.last_focused = Some(handle);
            if r.windows.get(&handle.0).is_some_and(|e| e.window.is_some()) {
                r.z_order.retain(|&h| h != handle);
                r.z_order.insert(0, handle);
            }
        });
    }
    if let Some(state) = handle.state() {
        state.focused.set(focused);
        if !focused && state.cursor_locked.get_untracked() {
            handle.set_cursor_locked(false);
        }
    }
}

/// 将系统原始相对鼠标位移分发给当前获焦窗口的订阅者
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) fn dispatch_raw_mouse_delta(delta: [f64; 2]) {
    let listeners: Vec<(WindowHandle, Vec<RawMotionHandler>)> = with_registry(|r| {
        r.windows
            .iter()
            .filter_map(|(&id, entry)| {
                if !entry.raw_motion.is_empty() && entry.state.focused.get_untracked() {
                    Some((WindowHandle(id), entry.raw_motion.iter().map(|(_, cb)| Rc::clone(cb)).collect()))
                } else {
                    None
                }
            })
            .collect()
    });
    for (handle, cbs) in listeners {
        with_current(handle, || {
            for cb in &cbs {
                cb(delta);
            }
        });
    }
}

/// 该带到最前面的窗口：最近获得焦点、还开着的；都没获得过焦点时是最早打开的
pub(crate) fn front_window() -> Option<WindowHandle> {
    with_registry(|r| {
        let open = |h: &WindowHandle| r.windows.get(&h.0).is_some_and(|e| e.window.is_some());
        let earliest = r.windows.iter().filter(|(_, e)| e.window.is_some()).map(|(&id, _)| id).min().map(WindowHandle);
        r.last_focused.filter(open).or(earliest)
    })
}

/// 窗口创建好了：记下它，补上排队的设置
pub(crate) fn attach(handle: WindowHandle, window: Rc<dyn NativeWindow>) {
    let pending = with_registry(|r| {
        r.z_order.retain(|&h| h != handle);
        r.z_order.insert(0, handle);
        r.windows.get_mut(&handle.0).map(|entry| {
            entry.window = Some(window.clone());
            std::mem::take(&mut entry.pending)
        })
    });
    for f in pending.into_iter().flatten() {
        f(&*window);
    }
}

/// 窗口关了：从登记表移除，通知订阅者 `is_open` 和 `is_focused` 变成 `false`，然后释放该窗口的状态信号作用域；
/// 之后用旧句柄读到的是关窗那一刻的值（开着、焦点是 `false`）
pub(crate) fn detach(handle: WindowHandle) {
    let removed = with_registry(|r| {
        r.z_order.retain(|&h| h != handle);
        if r.last_focused == Some(handle) {
            r.last_focused = None;
        }
        r.windows.remove(&handle.0)
    });
    if let Some(entry) = removed {
        if entry.state.cursor_locked.get_untracked()
            && let Some(w) = entry.window.as_ref()
        {
            w.set_cursor_locked(false);
        }
        let last = Last::of(&entry.state);
        with_registry(|r| r.closed.insert(handle.0, last));
        reactive::batch(|| {
            entry.state.open.set(false);
            entry.state.focused.set(false);
            entry.state.cursor_locked.set(false);
        });
        entry.scope.dispose();
    }
}

/// 在 `f` 期间把 `handle` 当作当前窗口
pub(crate) fn with_current<R>(handle: WindowHandle, f: impl FnOnce() -> R) -> R {
    run_in_window(handle.id(), f)
}
