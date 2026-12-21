//! 应用入口（[`App`]）与桌面、移动端共用的启动准备（[`PreparedApp`]）。

use std::rc::Rc;

use platform::WindowMaterial;
use render::{GpuPreference, GpuRequirements, PresentMode};
use scene::Color;

use aureole_core::{AppearanceMode, IntoProp, Number, View};

#[cfg(feature = "menus")]
use crate::menu::{Menu, Tray};
use crate::open::{self, OpenRequest, SingleInstance};
use crate::plugin::{FrameInfo, Hooks, LifecycleEvent, PlatformEvent, Plugin};
use crate::window::{Window, WindowHandle};

pub(crate) use crate::session::gpu_failed;

/// 应用入口，同时描述主窗口：
///
/// ```no_run
/// # use aureole::prelude::*;
/// # fn app() -> impl View { rect() }
/// App::new(app).title("示例").size(960, 640).run();
/// ```
///
/// 更多窗口用 [`Window::open`] 打开。默认关掉最后一个窗口时退出应用。
///
/// 没有能用的 GPU 时（远程桌面、虚拟机、驱动坏了；选适配器的先后见 [`App::gpu`]），记一条错误说明原因（`tracing`，没装接收方时写到标准错误）；
/// 不是从终端启动时（双击打开的应用）在 macOS、Windows 上弹出提示框，然后以退出码 1 结束
pub struct App {
    main: Window,
    quits_on_last_window_closed: bool,
    #[cfg(feature = "menus")]
    menu: Option<Menu>,
    #[cfg(feature = "menus")]
    tray: Option<Tray>,
    gpu: GpuPreference,
    gpu_requirements: GpuRequirements,
    on_open: Vec<open::Handler>,
    single_instance: SingleInstance,
    /// 换上执行器（[`App::spawner`]）：在 [`App::run`] 里、主线程上装
    pub(crate) spawner: Option<Box<dyn FnOnce()>>,
    /// 还没装上的插件：[`App::run`] 开始时按顺序装
    plugins: Vec<Box<dyn Plugin>>,
    /// 插件和应用挂的钩子
    pub(crate) hooks: Hooks,
}

impl App {
    /// `build` 在主窗口创建后调用一次，返回根视图
    pub fn new<V: View>(build: impl FnOnce() -> V + 'static) -> Self {
        Self {
            main: Window::new(build),
            quits_on_last_window_closed: true,
            #[cfg(feature = "menus")]
            menu: None,
            #[cfg(feature = "menus")]
            tray: None,
            gpu: GpuPreference::LowPower,
            gpu_requirements: GpuRequirements::default(),
            on_open: Vec::new(),
            single_instance: SingleInstance::Off,
            spawner: None,
            plugins: Vec::new(),
            hooks: Hooks::default(),
        }
    }

    /// 装一个插件（[`Plugin`]）：在 [`App::run`] 开始时（事件循环创建之前、主线程上）按装的顺序调用它的
    /// [`Plugin::build`]，插件在那里挂钩子、换执行器、改主窗口，也能再装别的插件。函数 `Fn(App) -> App` 也是插件
    ///
    /// ```no_run
    /// # use aureole::prelude::*;
    /// # fn app() -> impl View { rect() }
    /// App::new(app).plugin(|app: App| app.title("例子")).run();
    /// ```
    pub fn plugin(mut self, plugin: impl Plugin) -> Self {
        self.plugins.push(Box::new(plugin));
        self
    }

    /// 窗口创建好以后调用（根视图挂好、渲染线程开始了），在主线程、在这个窗口里（`current_window` 就是它）。
    /// 每个窗口一次，主窗口是第一个
    pub fn on_window_open(mut self, handler: impl Fn(WindowHandle) + 'static) -> Self {
        self.hooks.window_open.push(Box::new(handler));
        self
    }

    /// 窗口关闭时调用（窗口资源释放之前），在主线程、在这个窗口里（`current_window` 就是它）。每个窗口一次
    pub fn on_window_close(mut self, handler: impl Fn(WindowHandle) + 'static) -> Self {
        self.hooks.window_close.push(Box::new(handler));
        self
    }

    /// 窗口系统交来的事件，在换算成输入事件、交给元素树之前，按挂的顺序调用（[`PlatformEvent`]）。
    /// 处理器用 [`PlatformEvent::stop_propagation`] 把它吃掉，元素树就收不到；窗口自己的处理（改大小、关闭请求……）照常
    pub fn on_platform_event(mut self, handler: impl Fn(&PlatformEvent) + 'static) -> Self {
        self.hooks.platform_event.push(Box::new(handler));
        self
    }

    /// 每个窗口每帧推进之前调用（[`FrameInfo`]，`stats` 是 `None`），在这个窗口里。
    /// 画面静止、帧时钟停着时不出帧，也不调用
    pub fn on_frame_start(mut self, handler: impl Fn(&FrameInfo) + 'static) -> Self {
        self.hooks.frame_start.push(Box::new(handler));
        self
    }

    /// 每个窗口每帧推进之后调用（[`FrameInfo`]，`stats` 是这一帧做了什么），在这个窗口里
    pub fn on_frame_end(mut self, handler: impl Fn(&FrameInfo) + 'static) -> Self {
        self.hooks.frame_end.push(Box::new(handler));
        self
    }

    /// 应用生命周期事件（进后台、回前台、系统内存紧张）时调用，在主线程上（[`LifecycleEvent`]）。
    /// 目前在 iOS 上触发，桌面上不发送
    pub fn on_lifecycle(mut self, handler: impl Fn(LifecycleEvent) + 'static) -> Self {
        self.hooks.lifecycle.push(Box::new(handler));
        self
    }

    /// 应用退出前调用一次（关掉最后一个窗口、[`crate::quit`]），这时窗口都已经关了，事件循环还没结束。
    /// 开发工具重新编译后原地换成新程序时进程直接换掉，不调用
    pub fn on_exit(mut self, handler: impl FnOnce() + 'static) -> Self {
        self.hooks.exit.get_mut().push(Box::new(handler));
        self
    }

    /// 按装的顺序装上插件（装的时候装的插件排在后面，接着装），直到装完；装好的插件留到运行期接收生命周期钩子
    pub(crate) fn build_plugins(mut self) -> Self {
        loop {
            let plugins = std::mem::take(&mut self.plugins);
            if plugins.is_empty() {
                return self;
            }
            for plugin in plugins {
                self = plugin.build(self);
                self.hooks.plugins.get_mut().push(plugin);
            }
        }
    }

    /// 后台任务的执行器（[`aureole_core::Spawner`]）：[`aureole_core::spawn`]、[`aureole_core::spawn_blocking`]、
    /// `resource` 的请求都交给它。默认是内置的线程池（[`aureole_core::PoolSpawner`]）；
    /// 用 tokio 的生态时换成 `TokioSpawner`（`tokio` 特性），依赖 tokio 的 future 直接 `spawn` 就行。
    /// 主线程上的任务（`spawn_local`）、定时器、`resource` 交回主线程的那一半不受影响
    ///
    /// ```no_run
    /// # use aureole::prelude::*;
    /// # fn app() -> impl View { rect() }
    /// # #[cfg(feature = "tokio")]
    /// App::new(app).spawner(aureole::TokioSpawner::default()).run();
    /// ```
    pub fn spawner(mut self, spawner: impl aureole_core::Spawner) -> Self {
        self.spawner = Some(Box::new(move || aureole_core::set_spawner(spawner)));
        self
    }

    /// 选 GPU 的偏好。默认 [`GpuPreference::LowPower`]：双显卡的机器上用集成显卡，不唤醒独立显卡，
    /// 界面应用用它足够快；大量 3D、很重的自定义着色器用 [`GpuPreference::HighPerformance`]。
    /// 环境变量 `AUREOLE_GPU`（`low-power`、`high-performance`、`software`）优先，方便排查驱动问题。
    ///
    /// 偏好的适配器用不了时依次退到：另一种显卡 → 软件渲染（Windows 的 WARP、Linux 的 lavapipe）→
    /// 次要后端（GL）上的显卡和软件渲染（llvmpipe）。选中的适配器见 [`crate::performance::gpu_info`]
    ///
    /// ```no_run
    /// # use aureole::prelude::*;
    /// # fn app() -> impl View { rect() }
    /// App::new(app).gpu(GpuPreference::HighPerformance).run();
    /// ```
    pub fn gpu(mut self, preference: GpuPreference) -> Self {
        self.gpu = preference;
        self
    }

    /// 声明应用对 GPU 设备能力的要求（[`GpuRequirements`]）：可选特性（适配器支持才开）、必须特性（不支持就报清楚的错）、
    /// 更高的设备限额以及是否允许请求 wgpu 的试验性特性（如硬件光线查询）。
    ///
    /// 默认不附带额外要求，与未调用本方法时完全一致；多次调用会覆盖前一次设置。
    ///
    /// ```no_run
    /// # use aureole::prelude::*;
    /// # #[cfg(feature = "gpu")]
    /// # use aureole::gpu::wgpu;
    /// # fn app() -> impl View { rect() }
    /// # #[cfg(feature = "gpu")]
    /// App::new(app)
    ///     .gpu_requirements(
    ///         GpuRequirements::new()
    ///             .optional_features(wgpu::Features::TEXTURE_COMPRESSION_BC | wgpu::Features::TIMESTAMP_QUERY),
    ///     )
    ///     .run();
    /// ```
    pub fn gpu_requirements(mut self, requirements: GpuRequirements) -> Self {
        self.gpu_requirements = requirements;
        self
    }

    /// 主窗口标题，可以绑定信号；也用作应用菜单的名字
    pub fn title<S: Into<String> + 'static>(mut self, title: impl IntoProp<S>) -> Self {
        self.main = self.main.title(title);
        self
    }

    /// 主窗口初始大小，逻辑像素；整数、浮点数都行（`.size(960, 640)`），同 [`Window::size`]
    pub fn size(mut self, width: impl Number, height: impl Number) -> Self {
        self.main = self.main.size(width, height);
        self
    }

    /// 主窗口的背景色。不设置时是调色板的窗口底色（跟着应用的外观）
    pub fn background(mut self, color: Color) -> Self {
        self.main = self.main.background(color);
        self
    }

    /// 应用的外观：跟着系统（默认），或者固定成浅色、深色，同 [`aureole_core::set_appearance_mode`]（运行中也能换）。
    /// 框架自带的样子（窗口底色、默认的文字颜色、基础控件、窗口的标题栏和材质）按它画
    pub fn appearance_mode(self, mode: AppearanceMode) -> Self {
        aureole_core::set_appearance_mode(mode);
        self
    }

    /// 装一套外观（[`aureole_core::theme::Theme`]，或者外观包里能变成它的：调色板、尺寸、对控件部位的改动），同 [`aureole_core::theme::set_theme`]，在挂载界面之前生效：
    /// 所有控件按它建。运行中再换时颜色马上跟着变，尺寸和部位用在之后新建的控件上（见 [`aureole_core::theme`]）
    ///
    /// ```no_run
    /// # use aureole::prelude::*;
    /// let theme = Theme::new().accent(Color::hex(0x138a84)).metrics(|m| m.radius = 6.0);
    /// App::new(|| text("你好")).theme(theme).run();
    /// ```
    pub fn theme(self, theme: impl Into<aureole_core::theme::Theme>) -> Self {
        aureole_core::theme::set_theme(theme);
        self
    }

    /// 主窗口的标题栏：内容铺满整个窗口、自己画标题栏，同 [`Window::title_bar`]
    pub fn title_bar(mut self, title_bar: platform::TitleBar) -> Self {
        self.main = self.main.title_bar(title_bar);
        self
    }

    /// 主窗口背后透出的系统材质，同 [`Window::backdrop`]
    pub fn backdrop(mut self, backdrop: WindowMaterial) -> Self {
        self.main = self.main.backdrop(backdrop);
        self
    }

    /// 主窗口的呈现方式（默认 [`PresentMode::Vsync`]），同 [`Window::present_mode`]
    pub fn present_mode(mut self, mode: PresentMode) -> Self {
        self.main = self.main.present_mode(mode);
        self
    }

    /// 主窗口交换链允许排队的最大帧延迟（`1..=3`，默认 `2`），同 [`Window::max_frame_latency`]
    pub fn max_frame_latency(mut self, latency: u32) -> Self {
        self.main = self.main.max_frame_latency(latency);
        self
    }

    /// 采集主窗口的输入到呈现延迟，见 [`Window::input_latency`]。
    pub fn input_latency(mut self, probe: crate::InputLatency) -> Self {
        self.main = self.main.input_latency(probe);
        self
    }

    /// 开发时用：重新编译（`cargo build` 换掉了可执行文件）后自动换成新程序，主窗口留在原来的位置和大小，
    /// [`crate::restart::persist`] 登记的信号保留原来的值。见 [`crate::restart`]。
    /// 就是装上只开这一项的热加载插件（[`crate::restart::HotReloadPlugin`]）。要打开 `devtools` 特性
    #[cfg(feature = "devtools")]
    pub fn restarts_on_rebuild(self, enabled: bool) -> Self {
        if enabled { self.plugin(crate::restart::HotReloadPlugin::new().reloads_images(false)) } else { self }
    }

    /// 对主窗口做更多设置
    pub fn window(mut self, f: impl FnOnce(Window) -> Window) -> Self {
        self.main = f(self.main);
        self
    }

    /// 关掉最后一个窗口时是否退出（默认是）；只有托盘的应用设成 `false`，用 [`crate::quit`] 退出
    pub fn quits_on_last_window_closed(mut self, quit: bool) -> Self {
        self.quits_on_last_window_closed = quit;
        self
    }

    /// 菜单栏（macOS 屏幕顶部，Windows 窗口标题栏下面）。第一项不是 [`crate::Submenu::app`] 时，
    /// macOS 上自动补上应用菜单；不设菜单栏时 macOS 上也有一个只有应用菜单的菜单栏。
    /// 应用菜单里的应用名：打包成 .app 时用 Info.plist 里的名字，没打包时用主窗口的标题。要打开 `menus` 特性（默认开）
    #[cfg(feature = "menus")]
    pub fn menu(mut self, menu: Menu) -> Self {
        self.menu = Some(menu);
        self
    }

    /// 托盘图标。要打开 `menus` 特性（默认开）
    #[cfg(feature = "menus")]
    pub fn tray(mut self, tray: Tray) -> Self {
        self.tray = Some(tray);
        self
    }

    /// 应用被要求打开网址（自定义协议，如 `myapp://note/42`）或文件时调用，在主线程、批量更新里：
    ///
    /// - 启动时：命令行参数里的网址和存在的文件（以 `-` 开头的选项不算）；macOS 打包后系统为了打开它们而启动应用时交来的；
    /// - 运行中：macOS 打包后系统交来的（在访达里打开文档、点了链接）；开了 [`App::single_instance`] 时再次启动转来的。
    ///
    /// 主窗口建好之后才调用（之前到的先排队），所以处理器里可以直接写界面绑定的信号、打开新窗口。
    /// 协议和文档类型要在打包设置里声明（`url-schemes`、`document-types`，见 `cargo bundle`）。
    ///
    /// ```no_run
    /// # use aureole::prelude::*;
    /// # use aureole::OpenSource;
    /// # fn app() -> impl View { rect() }
    /// App::new(app)
    ///     .single_instance(true)
    ///     .on_open(|request| {
    ///         if let OpenSource::SecondInstance(args) = &request.source {
    ///             println!("又启动了一次，参数 {args:?}");
    ///         }
    ///         for url in &request.urls {
    ///             println!("打开 {url}");
    ///         }
    ///     })
    ///     .run();
    /// ```
    pub fn on_open(mut self, handler: impl Fn(&OpenRequest) + 'static) -> Self {
        self.on_open.push(Rc::new(handler));
        self
    }

    /// 单实例：同一个用户只运行一个。再次启动时，新进程把命令行参数（和里面的网址、文件）转给正在运行的实例，
    /// 然后退出；正在运行的实例把最近用过的窗口带到最前面，再把请求交给 [`App::on_open`]
    /// （[`crate::OpenSource::SecondInstance`]）。
    ///
    /// `true` 时标识是可执行文件名（打包的和 `cargo run` 的一样），也可以给一个字符串当标识（发布的应用最好给，
    /// 比如包标识符：别的应用的可执行文件可能重名）。用每个用户自己的本地套接字（Windows 是命名管道）和一把锁实现：
    /// 两个同时启动也只有一个留下；上次崩溃留下的套接字文件会被清掉。
    /// macOS 上从访达、`open` 启动打包的应用时系统本来就只开一个（之后的文档、网址交给它，是 [`crate::OpenSource::System`]），
    /// 这个设置管的是直接运行可执行文件（`cargo run`、终端里）、`open -n` 和同一个应用的多份拷贝。
    /// 在 [`App::run`] 里、创建事件循环之前决定
    pub fn single_instance(mut self, single: impl Into<SingleInstance>) -> Self {
        self.single_instance = single.into();
        self
    }

    /// 创建主窗口并运行事件循环，直到应用退出。必须在主线程调用。
    /// 开了 [`App::single_instance`] 而已经有实例在运行时，把参数转给它后退出进程，不返回
    pub fn run(self) {
        #[cfg(feature = "agent")]
        if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--aureole-agent")) {
            let mut app = self.build_plugins();
            if let Some(install) = app.spawner.take() {
                install();
            }
            ::testing::agent::run(app.main.size, app.main.background, app.main.build);
            return;
        }
        let prepared = self.prepare();
        #[cfg(target_os = "ios")]
        crate::ios::run(prepared);
        #[cfg(target_os = "android")]
        crate::android::run(prepared);
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        crate::desktop::run(prepared);
    }

    /// 桌面和移动端共用的启动准备：扫系统字体、装插件、装日志和执行器、单实例与通知激活监听
    fn prepare(mut self) -> PreparedApp {
        crate::performance::startup_mark("进入 App::run");
        // 系统字体在后台扫，和下面建事件循环、窗口同时进行：第一个窗口建文字系统时扫好了，主线程不用等
        aureole_core::host::prepare_system_fonts();
        // Windows 上各个 GPU 适配器的 D3D12 设备也在后台先建好：第一个窗口选 GPU 时 wgpu 拿回的是同一批设备，
        // 不用等它一块接一块地建（平台层 gpu_warmup 的说明）
        let gpu_warmup = render::gpu_warmup_allowed().then(platform::warm_up_gpu_devices);
        // 插件最先装：它们可能换执行器、改主窗口、挂钩子
        self = self.build_plugins();
        // 应用和插件都没装订阅者：调试构建里框架的警告打到终端
        crate::debug_log::install();
        if let Some(install) = self.spawner.take() {
            install();
        }
        // 打包时写进可执行文件的包标识符（Windows）：在建第一个窗口之前声明成进程的应用标识，任务栏分组、系统通知都认它，
        // 不管应用是从开始菜单、双击文档、协议链接还是命令行启动的
        if let Some(id) = platform::system::embedded_app_id()
            && !platform::system::set_app_user_model_id(&id)
        {
            tracing::warn!("包标识符 {id} 设不成应用标识");
        }
        // 单实例、命令行参数里的网址和文件：要在创建事件循环之前
        let _instance = open::startup(&self.single_instance, std::mem::take(&mut self.on_open));
        // 接着登记通知的激活器（Windows，按应用标识算出 CLSID）：系统为了一条通知启动应用时在等它，越早越好；
        // 转给正在运行的实例的进程在上面就退出了，不登记
        crate::notification::listen_activations();
        PreparedApp {
            main: self.main,
            hooks: Rc::new(self.hooks),
            gpu_preference: self.gpu,
            gpu_requirements: self.gpu_requirements,
            gpu_warmup,
            quits_on_last_window_closed: self.quits_on_last_window_closed,
            #[cfg(feature = "menus")]
            menu: self.menu,
            #[cfg(feature = "menus")]
            tray: self.tray,
            _instance,
        }
    }
}

/// 启动准备完成后交给平台事件循环的应用状态（桌面和移动端共用）
pub(crate) struct PreparedApp {
    pub main: Window,
    pub hooks: Rc<Hooks>,
    pub gpu_preference: GpuPreference,
    pub gpu_requirements: GpuRequirements,
    pub gpu_warmup: Option<platform::GpuWarmup>,
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    pub quits_on_last_window_closed: bool,
    #[cfg(feature = "menus")]
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    pub menu: Option<Menu>,
    #[cfg(feature = "menus")]
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    pub tray: Option<Tray>,
    pub _instance: Option<platform::single_instance::Listening>,
}
