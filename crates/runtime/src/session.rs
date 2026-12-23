//! 桌面和移动端共用的窗口启动与驱动逻辑：选 GPU 和建表面、挂元素树、起渲染线程、
//! 帧时钟回调、颜色输出状态、补交图集、开发工具登记、录制输入与系统设置初始化。

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use platform::{CompositionTarget, FrameClock, FrameClockOptions, FrameTime, WindowMaterial};
use raw_window_handle::HasWindowHandle;
use reactive::{Effect, Scope};
use render::{Gpu, GpuPreference, GpuRequirements, PresentMode};
use scene::{Color, Viewport};

use aureole_core::host::{self, FrameReport, HostWindow, Recorder, WindowHost, WindowTree};
use aureole_core::{Appearance, AppearanceMode, Element, Prop};

use crate::display_color::{ColorOutput, DisplayColor, OutputState};
use crate::native_window::{NativeWindow, sync_state};
use crate::plugin::{FrameInfo, Hooks};
use crate::render_thread::{RenderMsg, RenderThread};
use crate::window::{self, WindowHandle};

/// 编译好的管线存在哪（后端支持时，见渲染器的 `set_pipeline_cache_dir`）：用户的缓存目录下，按可执行文件的名字分开
pub(crate) fn pipeline_cache_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let app = exe.file_stem()?.to_owned();
    Some(platform::user_cache_dir()?.join(app).join("gpu-pipelines"))
}

/// 系统设置（外观、减少动态效果、强调色）变了（后台线程投递过来）：重新读，托盘图标按新的深浅重画
pub(crate) fn settings_changed() {
    crate::system::settings_changed();
    #[cfg(feature = "menus")]
    crate::menu::refresh_appearance();
}

/// 装上平台后端、读取初始系统外观/减少动态效果/强调色、启动后台设置监听并设置应用名（主线程唤醒器装好后调用）
pub(crate) fn init_system_services(main_title: &Prop<String>) -> String {
    let start = Instant::now();
    crate::system::install();
    let _ = (aureole_core::system_appearance(), aureole_core::is_motion_reduced(), aureole_core::system_accent_color());
    // Windows、Linux：后台线程监视系统设置（外观、减少动态效果、强调色），变了投递到主线程重新读
    let main = aureole_core::main_thread_sender();
    crate::system::backend().appearance().watch_settings(Box::new(move || {
        main.send(settings_changed);
    }));
    let app_name = crate::system::backend().environment().bundle_name().unwrap_or_else(|| match main_title {
        Prop::Static(title) => title.clone(),
        Prop::Dynamic(f) => f(),
    });
    // Linux 的通知里显示应用名
    crate::system::backend().notification().set_app_name(&app_name);
    crate::performance::startup_step("系统设置、外观、应用名", start);
    app_name
}

/// 为窗口创建表面或选 GPU 时的失败分类
pub(crate) enum AcquireGpuError {
    /// 创建窗口表面失败
    Surface(String),
    /// 选适配器或建逻辑设备失败
    Gpu(String),
}

/// 所有窗口共用的 GPU 实例与设备状态（第一个窗口选适配器，后续窗口复用，设备丢失时恢复）
pub(crate) struct SharedGpu {
    instance: wgpu::Instance,
    /// 实例开了全部的后端（Windows 上默认只开 DX12，找不到能用的适配器时换成全部的）
    all_backends: bool,
    /// 后台提前建好的 GPU 设备（Windows）：第一个窗口选好 GPU 以后在后台放掉
    gpu_warmup: Option<platform::GpuWarmup>,
    /// 所有窗口共用一个 GPU 设备，第一个窗口创建时选适配器
    gpu: Option<Arc<Gpu>>,
    preference: GpuPreference,
    requirements: GpuRequirements,
}

impl SharedGpu {
    pub(crate) fn new(
        instance: wgpu::Instance,
        gpu_warmup: Option<platform::GpuWarmup>,
        preference: GpuPreference,
        requirements: GpuRequirements,
    ) -> Self {
        Self {
            instance,
            all_backends: !render::only_native_backend(),
            gpu_warmup,
            gpu: None,
            preference: GpuPreference::from_env().unwrap_or(preference),
            requirements,
        }
    }

    pub(crate) fn instance(&self) -> &wgpu::Instance {
        &self.instance
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn gpu(&self) -> Option<&Arc<Gpu>> {
        self.gpu.as_ref()
    }

    /// 为窗口建表面并取得可用的 GPU 设备（复用、恢复或首次选卡，必要时在 Windows 上切到全部后端重试）
    pub(crate) fn acquire_for_window(
        &mut self,
        window: &dyn NativeWindow,
        fallback_instance: impl FnOnce() -> Option<wgpu::Instance>,
    ) -> Result<(wgpu::Surface<'static>, Arc<Gpu>), AcquireGpuError> {
        let start = Instant::now();
        let mut surface = window.create_surface(&self.instance).map_err(|error| AcquireGpuError::Surface(format!("创建表面失败：{error}")))?;
        crate::performance::startup_step("建表面", start);

        let start = Instant::now();
        // 第一个窗口选适配器；之后的窗口共用（设备丢失过时用重新创建的那个）
        let gpu = match self.gpu.clone() {
            Some(gpu) if !gpu.is_lost() => Ok(gpu),
            Some(lost) => lost.recover(Some(&surface)),
            None => {
                // 省电偏好下先用驱动窗口所在显示器的那块 GPU（Windows 的台式机上显示器常接在独立显卡上）
                let display = crate::system::backend().window().display_adapter(window);
                let display = display.map(|d| render::DisplayGpu { vendor: d.vendor, device: d.device });
                let first = Gpu::request_for_display_with_requirements(&self.instance, Some(&surface), self.preference, display, &self.requirements);
                match first {
                    // 只开了 DX12（Windows）、一个能用的适配器都没有：开全部的后端（Vulkan、GL）再来
                    Err(error) if render::only_native_backend() && !self.all_backends => {
                        tracing::warn!("DX12 上没有能用的 GPU，换别的图形接口再试：{error}");
                        self.all_backends = true;
                        if let Some(instance) = fallback_instance() {
                            self.instance = instance;
                            surface = window
                                .create_surface(&self.instance)
                                .map_err(|error| AcquireGpuError::Surface(format!("创建表面失败：{error}")))?;
                            Gpu::request_for_display_with_requirements(&self.instance, Some(&surface), self.preference, display, &self.requirements)
                        } else {
                            Err(error)
                        }
                    }
                    other => other,
                }
                .map(Arc::new)
            }
        }
        .map_err(|error| AcquireGpuError::Gpu(error.to_string()))?;

        gpu.prepare_ui();
        self.gpu = Some(gpu.clone());
        // wgpu 已经拿回了提前建好的设备：放掉留着的，没选中的适配器的设备在后台线程上销毁（设备销毁前等它放完）
        if let Some(warmup) = self.gpu_warmup.take() {
            render::release_in_background(move || warmup.release());
        }
        crate::print::set_gpu(&gpu);
        crate::performance::startup_step("选 GPU、要设备", start);
        Ok((surface, gpu))
    }
}

/// 建元素树、挂到窗口登记表、建窗口作用域并挂载根元素。
/// `before_mount` 在 `attach_metrics` 之后、`tree.mount` 之前调用（桌面用于设隐藏标题栏和动态标题绑定）
pub(crate) fn mount_window_tree(
    handle: WindowHandle,
    native: Rc<dyn NativeWindow>,
    viewport: Viewport,
    initial_title: &str,
    build: Box<dyn FnOnce() -> Element>,
    before_mount: impl FnOnce(&WindowTree),
) -> (WindowTree, Scope) {
    let start = Instant::now();
    let tree = WindowTree::new([viewport.width as f32 / viewport.scale_factor, viewport.height as f32 / viewport.scale_factor]);
    tree.set_scale(viewport.scale_factor);
    window::attach(handle, native.clone());
    sync_state(handle, &*native);

    // 窗口自己的作用域：关窗口时，里面的绑定、信号、副作用一起释放
    let scope = Scope::new();
    tree.set_accessibility_title(initial_title.to_owned());
    window::with_current(handle, || {
        scope.run(|| {
            // 窗口大小的信号：这个窗口里的绑定按它切换尺寸档
            tree.attach_metrics(Some(handle.id()));
            before_mount(&tree);
            tree.mount(build());
        })
    });
    crate::performance::startup_step("建元素树、挂载界面", start);
    (tree, scope)
}

/// 启动渲染线程与帧时钟所需的参数
pub(crate) struct RenderSessionConfig<'a> {
    pub handle: WindowHandle,
    pub native: &'a dyn NativeWindow,
    pub tree: &'a WindowTree,
    pub surface: wgpu::Surface<'static>,
    #[cfg(target_os = "windows")]
    pub target: crate::render_thread::SurfaceTarget,
    pub caps: wgpu::SurfaceCapabilities,
    pub gpu: Arc<Gpu>,
    pub viewport: Viewport,
    pub background: Option<Color>,
    pub backdrop: WindowMaterial,
    pub present_mode: PresentMode,
    pub max_frame_latency: u32,
    pub color_output: ColorOutput,
    pub initial_title: String,
    pub clock_options: FrameClockOptions,
    pub composition: Option<&'a dyn CompositionTarget>,
}

/// 已建好的渲染线程、通道、帧时钟和颜色输出状态
pub(crate) struct StartedRender {
    pub sender: Sender<RenderMsg>,
    pub output: OutputState,
    pub refill: Arc<AtomicBool>,
    pub clock: Box<dyn FrameClock>,
    pub render_thread: JoinHandle<()>,
}

/// 建帧时钟、初始化并启动渲染线程，同时把显示颜色和材质写进窗口状态
pub(crate) fn start_render_session(config: RenderSessionConfig<'_>) -> Result<StartedRender, String> {
    let RenderSessionConfig {
        handle,
        native,
        tree,
        surface,
        #[cfg(target_os = "windows")]
        target,
        caps,
        gpu,
        viewport,
        background,
        backdrop,
        present_mode,
        max_frame_latency,
        color_output,
        initial_title,
        clock_options,
        composition,
    } = config;

    let (sender, receiver) = mpsc::channel();
    // 没有固定的背景色时：不透明的窗口是默认的底色，有材质的窗口是透明的
    let initial = crate::title_bar::clear_color(background, backdrop);
    let handback = tree.handback();
    // 表面支不支持扩展范围的输出（广色域、HDR）；用不用由主线程按显示器和画面内容决定，见 `display`
    let display = crate::system::backend().window().display_color(native).unwrap_or_default();
    let output = OutputState::new(color_output, render::supports_extended(&caps), display);
    initialize_output(handle, display, backdrop);
    let refill = Arc::new(AtomicBool::new(false));
    let clock = crate::system::backend().frame_clock(native, clock_options);
    tracing::debug!(window = %initial_title, clock = clock.kind().as_str(), "帧时钟");
    let feedback = clock.present_feedback();
    let main = aureole_core::main_thread_sender();
    let start = Instant::now();
    let render = RenderThread::new(
        surface,
        #[cfg(target_os = "windows")]
        target,
        caps,
        gpu,
        viewport,
        initial,
        !backdrop.is_opaque(),
        present_mode,
        max_frame_latency,
        initial_title,
        handback,
        refill.clone(),
        feedback,
        main,
    )
    .map_err(|error| format!("初始化渲染线程失败：{error}"))?;
    // 表面配置好了（交换链放到了系统合成的对象上）：提交，系统才开始合成它
    if let Some(Err(error)) = composition.map(CompositionTarget::commit) {
        tracing::warn!("提交不了系统合成的对象：{error}");
    }
    crate::performance::startup_step("配置表面、建渲染器", start);
    let render_thread = render.spawn(handle, receiver, false)?;
    Ok(StartedRender { sender, output, refill, clock, render_thread })
}

fn initialize_output(handle: WindowHandle, display: platform::DisplayColor, backdrop: WindowMaterial) {
    // 界面已经挂载，写初值会同步重跑绑定。此时没有当前窗口会让 display_color() 退回
    // 普通色域，绑定也会因此失去对原窗口的订阅。
    window::with_current(handle, || {
        if let Some(state) = window::state(handle) {
            state.display.set(DisplayColor::from_platform(display, false));
            state.backdrop.set_if_changed(backdrop);
        }
    });
}

#[test]
fn display_binding_keeps_its_window_during_initialization() {
    use std::cell::Cell;
    let handle = crate::Window::new(aureole_core::rect).open();
    let seen = Rc::new(Cell::new(DisplayColor::SDR));
    let observer = seen.clone();
    let scope = Scope::new();
    window::with_current(handle, || scope.run(|| Effect::new(move || observer.set(crate::display_color()))));
    let wide = platform::DisplayColor { wide_gamut: true, ..platform::DisplayColor::SDR };
    initialize_output(handle, wide, WindowMaterial::Window);
    assert_eq!(seen.get(), DisplayColor::from_platform(wide, false));
    window::with_current(handle, || window::state(handle).unwrap().display.set(DisplayColor::from_platform(wide, true)));
    assert!(seen.get().extended, "初值送达后仍订阅窗口的输出变化");
    scope.dispose();
    window::detach(handle);
    let _ = window::take_requests();
}

/// 监听应用外观变化：切换浅色/深色时通知窗口更新标题栏/状态栏与清屏色
pub(crate) fn attach_appearance_effect<W: HostWindow + 'static>(
    scope: &Scope,
    host: &Rc<WindowHost<W>>,
    apply: impl Fn(&W, AppearanceMode, Appearance) + 'static,
) {
    let host = Rc::downgrade(host);
    scope.run(|| {
        Effect::new(move || {
            let (mode, appearance) = (aureole_core::appearance_mode(), aureole_core::appearance());
            if let Some(host) = host.upgrade() {
                apply(host.window(), mode, appearance);
            }
        });
    });
}

/// 环境变量 `AUREOLE_RECORD` 指定了路径时开始录制窗口输入
pub(crate) fn attach_recorder<W: HostWindow>(host: &WindowHost<W>, path: Option<PathBuf>, viewport: Viewport) {
    let Some(path) = path else { return };
    let size = [viewport.width as f32 / viewport.scale_factor, viewport.height as f32 / viewport.scale_factor];
    match Recorder::create(&path, size, viewport.scale_factor, Some(std::env::consts::OS)) {
        Ok(recorder) => {
            tracing::info!(path = %path.display(), "开始录制输入（关掉窗口时结束）");
            host.record(recorder);
        }
        Err(error) => tracing::error!(path = %path.display(), "录制输入失败：{error}"),
    }
}

/// 向开发工具代理登记窗口
#[cfg(feature = "devtools")]
pub(crate) fn register_devtools(handle: WindowHandle, window: &dyn NativeWindow, tree: &WindowTree) {
    devtools::agent::add_window(handle.raw(), window.title(), window.refresh_rate(), tree.downgrade());
}

/// 渲染线程换了新的 GPU 设备：把图集和图片的完整内容交给它。还没交出去的增量更新作废（完整内容里都有），
/// 之后的帧只带新的增量
pub(crate) fn send_refill(tree: &WindowTree, sender: &Sender<RenderMsg>, refill: &AtomicBool, on_refill: impl FnOnce()) {
    if refill.load(Ordering::Relaxed) && refill.swap(false, Ordering::AcqRel) {
        drop(tree.take_atlas_updates());
        let _ = sender.send(RenderMsg::Refill { atlas: tree.atlas_snapshot(), list: tree.display_list() });
        on_refill();
    }
}

/// 帧时钟每帧调用的闭包：推进这个窗口的一帧 UI，返回这一帧的结果（有没有做事、接下来要什么时候的帧）。
/// 帧时间用预计上屏的时刻，和输入事件的时间戳、定时器、`sleep` 一样读统一的时钟（核心的 `timer::now`）
pub(crate) fn window_ticker<W: HostWindow + 'static>(
    handle: WindowHandle,
    host: &Rc<WindowHost<W>>,
    sender: Sender<RenderMsg>,
    refill: &Arc<AtomicBool>,
    hooks: &Rc<Hooks>,
    mut before_frame: impl FnMut(&WindowHost<W>) + 'static,
    mut on_refill: impl FnMut(&W) + 'static,
    mut after_frame: impl FnMut(&FrameReport) + 'static,
) -> impl FnMut(FrameTime) -> FrameReport + 'static {
    let (host, refill, hooks) = (host.clone(), refill.clone(), hooks.clone());
    let mut first = true;
    #[cfg(feature = "testing")]
    let playback = window::playback(handle).expect("创建帧时钟前窗口已经登记");
    #[cfg(feature = "testing")]
    let mut source = aureole_core::testing::Source::default();
    move |time| {
        let now = host::clock::time_at(time.target_instant());
        window::with_current(handle, || {
            #[cfg(feature = "testing")]
            let _tick = playback.enter();
            // 插件每帧的钩子：没有时不用算帧的信息
            let frame = hooks.has_frame_hooks().then(|| FrameInfo { window: handle, time: Duration::from_secs_f64(now), stats: None });
            if let Some(frame) = &frame {
                hooks.frame_start(frame);
            }
            let start = Instant::now();
            // 开发工具在模拟慢的 CPU：这一帧干完按用的 CPU 时间多等几倍
            #[cfg(feature = "devtools")]
            let work = devtools::perf::begin(devtools::perf::Lane::Main);
            before_frame(&host);
            send_refill(host.tree(), &sender, &refill, || on_refill(host.window()));
            // 第一帧先确定命中区域，避免在窗口打开时提交的第一批输入落空。
            #[cfg(feature = "testing")]
            if !first {
                playback.dispatch(&mut source, &host);
            }
            let report = host.frame(now);
            after_frame(&report);
            #[cfg(feature = "devtools")]
            {
                devtools::perf::main_frame(handle.raw(), start.elapsed(), report.next == aureole_core::kinds::NextFrame::Continuous);
                work.end();
            }
            if std::mem::take(&mut first) {
                crate::performance::startup_step("第一帧：主线程（布局、排版、生成图元）", start);
            }
            if let Some(frame) = frame {
                hooks.frame_end(&FrameInfo { stats: Some(report.stats), ..frame });
            }
            #[cfg(feature = "testing")]
            let report = playback.next(report);
            report
        })
    }
}

/// 一个窗口的颜色输出状态更新器，桌面和移动端共用
pub(crate) struct WindowOutput<'a> {
    pub state: &'a RefCell<OutputState>,
    pub window: &'a dyn HasWindowHandle,
    pub handle: WindowHandle,
}

impl WindowOutput<'_> {
    /// 隔一会儿问一次显示器，按画面里有没有扩展范围的内容（这一帧重画了时 `content` 有值）决定表面；
    /// 决定变了就告诉渲染线程（在这一帧的内容之前），并更新窗口的 [`WindowHandle::display_color`]
    pub(crate) fn update(&self, content: Option<bool>, sender: &Sender<RenderMsg>) {
        // 帧时钟暂停时也要问显示器：读统一的时钟，不用帧给的时间
        let now = host::clock::now();
        let mut state = self.state.borrow_mut();
        let before = state.display;
        if state.due(now) {
            state.polled(now, crate::system::backend().window().display_color(self.window));
        }
        let decided = state.update(now, content);
        let display = state.display;
        drop(state);
        if let Some((extended, headroom)) = decided {
            let _ = sender.send(RenderMsg::Output { extended, headroom });
        }
        if (decided.is_some() || display != before)
            && let Some(state) = window::state(self.handle)
        {
            let extended = decided.map_or_else(|| state.display.get_untracked().extended, |d| d.0);
            state.display.set(DisplayColor::from_platform(display, extended));
        }
    }
}

/// 没有能用的 GPU（启动时找不到，设备丢失后换不了，渲染线程投递过来；或者窗口的渲染线程短时间内反复出错）：
/// 记一条错误说明原因，应用没装日志的接收方时直接写到标准错误（马上就要退出，不能什么都不留）；
/// 不是从终端启动时（双击打开的应用）在 macOS、Windows 上弹出提示框；以退出码 1 结束
pub(crate) fn gpu_failed(error: &dyn std::fmt::Display) -> ! {
    use std::io::IsTerminal;
    if tracing::dispatcher::has_been_set() {
        tracing::error!("无法显示窗口：{error}");
    } else {
        // 马上就要退出，应用又没装日志的接收方：这是唯一能留下原因的地方
        #[allow(clippy::print_stderr, reason = "退出前的最后一句话，tracing 没有接收方")]
        {
            eprintln!("无法显示窗口：{error}");
        }
    }
    if !std::io::stderr().is_terminal() && std::env::var_os("CI").is_none() {
        // macOS / iOS 没有软件渲染的适配器，不提示
        let hint = if cfg!(any(target_os = "macos", target_os = "ios")) { "" } else { "\n\n可以设置环境变量 AUREOLE_GPU=software 改用软件渲染试试。" };
        crate::system::backend().dialog().alert("没有可用的 GPU", &format!("{error}{hint}"));
    }
    std::process::exit(1)
}
