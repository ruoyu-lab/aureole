//! iOS UIKit 宿主：
//!
//! 不经过窗口库，直接用核心公开的 [`WindowHost`] 接口和运行时的共用启动逻辑（[`crate::session`]）
//! 驱动 iOS 应用：
//! - `App::run` 完成共用准备后安装主运行循环唤醒器、登记 `AureoleAppDelegate` 与 `AureoleSceneDelegate`
//!   并进入 `UIApplicationMain`；
//! - 场景连上时创建全屏 `UIWindow`、`AureoleViewController` 和 `CAMetalLayer` 根视图 `AureoleView`，
//!   打开唯一的主窗口（再次打开新窗口时不开并记警告）；
//! - 视图覆写布局、安全区、触摸回调，通过 `CADisplayLink` 跑满屏幕最高刷新率（静止时暂停）；
//! - 进后台停止出帧、取消活跃触摸并等待渲染线程交还表面；回前台重建表面并补画一帧；
//!   收到内存警告时清理可重建的图片与 GPU 缓存，并通过 [`LifecycleEvent`] 通知应用。

mod accessibility;
mod app_delegate;
mod keyboard;
mod text_input;
mod view;
mod waker;
mod window;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly, Message};
use objc2_core_foundation::{CGFloat, CGPoint};
use objc2_foundation::NSString;
use objc2_ui_kit::{UIApplication, UIColor, UIScene, UITraitCollection, UITraitEnvironment, UIUserInterfaceStyle, UIView, UIViewAutoresizing, UIWindow, UIWindowScene};
use platform::{FrameClockOptions, FrameRateRange, WindowMaterial};

use aureole_core::host::{self, WindowHost};
use aureole_core::{Appearance, InputEvent, InputKind, Insets, Key, KeyInput, Modifiers, NamedKey, Prop};

use crate::app::PreparedApp;
use crate::text_snapshot::TextEditAction;
use crate::ios_touch::TouchPhase;
use crate::native_window::{NativeWindow, physical_viewport, sync_state};
use crate::open;
use crate::pacing::{FramePacer, next_wake};
use crate::plugin::{Hooks, LifecycleEvent};
use crate::render_thread::{self, RenderMsg};
use crate::session::{self, AcquireGpuError, RenderSessionConfig, SharedGpu, StartedRender, gpu_failed};
use crate::window::{self as win_reg, Request, Window};

use self::accessibility::IosAccessibility;
use self::keyboard::KeyboardObserver;
use self::view::{AureoleView, AureoleViewController, read_safe_area};
use self::waker::MainRunLoopDriver;
use self::window::{IosHostWindow, IosNativeWindow, IosOpenWindow};

/// 进后台等待渲染线程交还表面的超时上限，避免异常情况下无限阻塞系统回调
const SUSPEND_WAIT: Duration = Duration::from_secs(2);

/// 尺寸变化时从渲染线程借出表面到主线程配置的超时上限
const SURFACE_HANDOFF_WAIT: Duration = Duration::from_secs(1);

struct IosRuntime {
    driver: MainRunLoopDriver,
    pending_main: Option<Window>,
    hooks: Rc<Hooks>,
    gpu: RefCell<SharedGpu>,
    record: Option<PathBuf>,
    window: Option<Rc<IosOpenWindow>>,
    _instance: Option<platform::single_instance::Listening>,
}

thread_local! {
    static RUNTIME: RefCell<Option<IosRuntime>> = const { RefCell::new(None) };
    /// 防止运行循环一轮处理重入（例如任务或处理器内同步触发系统回调）
    static IN_TURN: Cell<bool> = const { Cell::new(false) };
}

/// iOS 应用入口：安装主运行循环唤醒器、初始化系统设置、登记代理类后进入 `UIApplicationMain`（不返回）
pub(crate) fn run(prepared: PreparedApp) -> ! {
    #[cfg(feature = "menus")]
    {
        if prepared.menu.is_some() {
            tracing::debug!("iOS 没有原生菜单栏，已忽略 App::menu 设置");
        }
        if prepared.tray.is_some() {
            tracing::debug!("iOS 没有系统托盘，已忽略 App::tray 设置");
        }
    }
    let PreparedApp { main, hooks, gpu_preference, gpu_requirements, gpu_warmup, _instance, .. } = prepared;
    let (driver, main_waker) = MainRunLoopDriver::install();
    aureole_core::host::set_main_thread_waker(main_waker);
    open::attach();
    let _app_name = session::init_system_services(&main.title);

    let start = Instant::now();
    render::set_pipeline_cache_dir(session::pipeline_cache_dir());
    let instance = render::instance();
    crate::performance::startup_step("GPU 实例", start);

    let runtime = IosRuntime {
        driver,
        pending_main: Some(main),
        hooks,
        gpu: RefCell::new(SharedGpu::new(instance, gpu_warmup, gpu_preference, gpu_requirements)),
        record: std::env::var_os("AUREOLE_RECORD").map(PathBuf::from),
        window: None,
        _instance,
    };
    RUNTIME.with(|slot| *slot.borrow_mut() = Some(runtime));

    app_delegate::register_classes();

    let mtm = MainThreadMarker::new().expect("App::run 必须在主线程调用");
    let delegate_name = NSString::from_str(app_delegate::APP_DELEGATE_CLASS);
    UIApplication::main(None, Some(&delegate_name), mtm)
}

/// 取出当前打开的主窗口句柄（短借 `RUNTIME`，不跨用户回调持有借用）
fn current_open_window() -> Option<Rc<IosOpenWindow>> {
    RUNTIME.with(|slot| slot.borrow().as_ref().and_then(|rt| rt.window.clone()))
}

fn current_hooks() -> Option<Rc<Hooks>> {
    RUNTIME.with(|slot| slot.borrow().as_ref().map(|rt| rt.hooks.clone()))
}

/// 从 `UIColor` 解析 sRGB `[r, g, b]`
fn resolve_tint_rgb(color: &UIColor, traits: &UITraitCollection) -> Option<[u8; 3]> {
    let resolved = color.resolvedColorWithTraitCollection(traits);
    let (mut r, mut g, mut b, mut a): (CGFloat, CGFloat, CGFloat, CGFloat) = (0.0, 0.0, 0.0, 0.0);
    // SAFETY: 四个指针均指向栈上有效局部变量
    let ok = unsafe { resolved.getRed_green_blue_alpha(&mut r, &mut g, &mut b, &mut a) };
    if !ok {
        return None;
    }
    let ch = |v: CGFloat| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some([ch(r), ch(g), ch(b)])
}

/// 从 `UIWindowScene` 同步当前系统深浅外观和强调色
fn sync_scene_appearance(scene: &UIWindowScene) {
    let traits = scene.traitCollection();
    // SAFETY: 仅在主线程的 UIKit 场景回调里读取系统外观样式。
    let style = unsafe { traits.userInterfaceStyle() };
    let dark = style == UIUserInterfaceStyle::Dark;
    let accent = scene
        .keyWindow()
        .and_then(|w| w.tintColor())
        .and_then(|c| resolve_tint_rgb(&c, &traits));
    platform::ios::sync_appearance_from_window(Some(dark), accent);
    let appearance = if dark { Appearance::Dark } else { Appearance::Light };
    aureole_core::host::set_system_appearance(appearance);
    crate::system::refresh_settings();
}

/// 视图 `traitCollectionDidChange:` 时同步深浅色与强调色，并走统一的设置变化路径更新核心
pub(super) fn on_trait_collection_changed(view: &UIView) {
    let traits = view.traitCollection();
    // SAFETY: 仅在主线程的 UIView 回调里读取 `userInterfaceStyle`
    let style = unsafe { traits.userInterfaceStyle() };
    let dark = match style {
        UIUserInterfaceStyle::Dark => Some(true),
        UIUserInterfaceStyle::Light => Some(false),
        _ => None,
    };
    let accent = view
        .window()
        .and_then(|w| w.tintColor())
        .or_else(|| view.tintColor())
        .and_then(|c| resolve_tint_rgb(&c, &traits));
    platform::ios::sync_appearance_from_window(dark, accent);
    if let Some(open) = current_open_window() {
        open.pacer.borrow().wake_up();
    }
}

/// 场景启动或运行期收到自定义协议 URL 时转发到 `App::on_open`
pub(super) fn on_open_urls(urls: Vec<String>, is_launch: bool) {
    let source = if is_launch { open::OpenSource::Launch } else { open::OpenSource::System };
    open::push(open::OpenRequest::new(source).urls(urls));
}

fn scene_id(scene: &UIScene) -> usize {
    std::ptr::from_ref(scene).addr()
}

pub(super) fn owns_scene(scene: &UIScene) -> bool {
    current_open_window().is_some_and(|open| open.scene.owns(scene_id(scene)))
}

/// 场景连上时建立全屏 `UIWindow`、`AureoleViewController` 和 `AureoleView`，并打开主窗口
pub(super) fn on_scene_connect(scene: &UIScene) {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::error!("scene:willConnectToSession: 未在主线程调用");
        return;
    };
    let Ok(window_scene) = scene.retain().downcast::<UIWindowScene>() else { return };
    if let Some(open) = current_open_window() {
        if !open.scene.reconnect(scene_id(scene)) {
            tracing::warn!("iOS 仅支持单个窗口，忽略额外的窗口场景");
            return;
        }
        // 根视图构建器只能调用一次。复用原窗口、控制器、信号和编辑状态。
        let scale = window_scene.screen().scale().max(1.0);
        open.ui_window.setWindowScene(Some(&window_scene));
        open.view.setContentScaleFactor(scale);
        open.ui_window.makeKeyAndVisible();
        let size = open.view.bounds().size;
        on_layout(size.width as f32, size.height as f32, scale);
        open.host.tree().set_safe_area(read_safe_area(&open.view));
        open.host.window().accessibility.view_did_appear();
        // 真正恢复 GPU 表面要等 sceneWillEnterForeground。
        return;
    }

    sync_scene_appearance(&window_scene);
    let screen = window_scene.screen();
    let scale = screen.scale().max(1.0);
    let max_fps = screen.maximumFramesPerSecond();
    let refresh_rate = (max_fps > 0).then_some(max_fps as f32);

    let ui_window = UIWindow::initWithWindowScene(UIWindow::alloc(mtm), &window_scene);
    let bounds = ui_window.bounds();
    let dark = reactive::untracked(aureole_core::appearance).is_dark();
    let view_controller = AureoleViewController::new(mtm, dark);
    let view = AureoleView::new(mtm, bounds);
    view.setContentScaleFactor(scale);
    view.setMultipleTouchEnabled(true);
    view.setAutoresizingMask(UIViewAutoresizing::FlexibleWidth | UIViewAutoresizing::FlexibleHeight);
    view_controller.setView(Some(&view));
    ui_window.setRootViewController(Some(&view_controller));
    ui_window.makeKeyAndVisible();

    let Some((main_window, hooks, record)) = RUNTIME.with(|slot| {
        let mut guard = slot.borrow_mut();
        let rt = guard.as_mut()?;
        Some((rt.pending_main.take()?, rt.hooks.clone(), rt.record.take()))
    }) else {
        return;
    };

    // 通过统一的 Window::open 登记窗口句柄并立即消费它的打开请求
    let main_handle = main_window.open();
    let mut main_options = None;
    for req in win_reg::take_requests() {
        match req {
            Request::Open(h, w) if h == main_handle => main_options = Some(w),
            Request::Open(h, _) => {
                tracing::warn!("iOS 仅支持单个窗口，忽略额外打开窗口请求");
                win_reg::detach(h);
            }
            _ => {}
        }
    }
    let Some(options) = main_options else { return };

    let Window { build, title, background, backdrop, color_output, present_mode, max_frame_latency, max_frame_rate, input_latency, .. } = options;
    if !backdrop.is_opaque() {
        tracing::debug!(?backdrop, "iOS 不支持窗口材质，窗口保持不透明背景");
    }
    let initial_title = match &title {
        Prop::Static(t) => t.clone(),
        Prop::Dynamic(f) => f(),
    };

    let view_bounds = view.bounds();
    let phys_w = ((view_bounds.size.width * scale).round() as u32).max(1);
    let phys_h = ((view_bounds.size.height * scale).round() as u32).max(1);
    let native = Rc::new(IosNativeWindow::new(&view, &view_controller, [phys_w, phys_h], scale, refresh_rate, initial_title.clone()));
    let native_dyn: Rc<dyn NativeWindow> = native.clone();

    let (surface, gpu) = RUNTIME.with(|slot| {
        let guard = slot.borrow();
        let rt = guard.as_ref().expect("iOS 运行时已初始化");
        let mut shared = rt.gpu.borrow_mut();
        match shared.acquire_for_window(&*native_dyn, || None) {
            Ok(pair) => pair,
            Err(AcquireGpuError::Surface(error) | AcquireGpuError::Gpu(error)) => gpu_failed(&error),
        }
    });

    let caps = surface.get_capabilities(&gpu.adapter);
    let viewport = physical_viewport(native.inner_size(), native.scale_factor());
    let (tree, scope) = session::mount_window_tree(main_handle, native_dyn.clone(), viewport, &initial_title, build, |_| {});
    tree.set_accessibility_title(&initial_title);
    let accessibility = IosAccessibility::new(&view, main_handle, tree.downgrade());

    let max_rate = refresh_rate.unwrap_or(120.0).max(60.0);
    let rate = ios_rate(max_rate, max_frame_rate);
    let clock_options = FrameClockOptions { rate, waker: None };
    let StartedRender { sender, output, refill, clock, render_thread } = match session::start_render_session(RenderSessionConfig {
        handle: main_handle,
        native: &*native_dyn,
        tree: &tree,
        surface,
        caps,
        gpu,
        viewport,
        background,
        backdrop: WindowMaterial::Opaque,
        present_mode,
        max_frame_latency,
        color_output,
        initial_title,
        clock_options,
        composition: None,
    }) {
        Ok(started) => started,
        Err(error) => {
            scope.dispose();
            win_reg::detach(main_handle);
            gpu_failed(&error)
        }
    };

    let surface_state = Rc::new(crate::mobile::MobileSurface::default());
    if let Some(probe) = input_latency.as_ref().and_then(crate::InputLatency::late_probe) {
        let _ = sender.send(RenderMsg::LateProbe(probe));
    }
    let host_window = IosHostWindow {
        input_latency,
        handle: main_handle,
        native: native.clone(),
        sender: sender.clone(),
        output: RefCell::new(output),
        background,
        last_external: Cell::new(render::external_revision()),
        surface: surface_state.clone(),
        view: view.clone(),
        view_controller: view_controller.clone(),
        ime: Cell::new(None),
        accessibility,
    };
    let host = Rc::new(WindowHost::new(tree, host_window));
    session::attach_appearance_effect(&scope, &host, IosHostWindow::apply_appearance);
    session::attach_recorder(&host, record, viewport);

    let pacer = FramePacer::new(
        clock,
        session::window_ticker(main_handle, &host, sender, &refill, &hooks, |_| {}, |_| {}, |_| {}),
    );
    pacer.set_max_frame_rate(max_frame_rate);
    let _ = host.window().sender.send(RenderMsg::MaxFrameRate(max_frame_rate));
    let keyboard = KeyboardObserver::register(ui_window.clone(), view.clone().into_super());

    let open = Rc::new(IosOpenWindow {
        handle: main_handle,
        native,
        pacer: RefCell::new(pacer),
        host,
        scope,
        render_thread: RefCell::new(Some(render_thread)),
        touches: RefCell::new(Default::default()),
        surface: surface_state,
        scene: crate::mobile::SceneBinding::new(scene_id(scene)),
        ui_window,
        view,
        _keyboard: keyboard,
        present_mode,
        max_frame_latency,
        max_frame_rate: Cell::new(max_frame_rate),
    });

    RUNTIME.with(|slot| {
        if let Some(rt) = slot.borrow_mut().as_mut() {
            rt.window = Some(open.clone());
        }
    });

    #[cfg(feature = "devtools")]
    session::register_devtools(main_handle, &*native_dyn, open.host.tree());

    // 同步初始安全区、外观强调色和焦点状态（makeKeyAndVisible 时安全区与 viewDidAppear 可能已先触发）
    on_trait_collection_changed(&open.view);
    crate::system::refresh_settings();
    let initial_safe = read_safe_area(&open.view);
    open.host.tree().set_safe_area(initial_safe);
    open.host.window().accessibility.view_did_appear();
    win_reg::set_focused(main_handle, true);
    win_reg::with_current(main_handle, || hooks.window_open(main_handle));
    open::set_ready();
    open.pacer.borrow().wake_up();
    turn();
}

/// 根视图尺寸或缩放变化（布局、旋转、分屏）
pub(super) fn on_layout(width: f32, height: f32, scale: f64) {
    let Some(open) = current_open_window() else { return };
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return;
    }
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let phys_w = ((f64::from(width) * scale).round() as u32).max(1);
    let phys_h = ((f64::from(height) * scale).round() as u32).max(1);
    if !open.native.update_metrics([phys_w, phys_h], scale) {
        return;
    }

    let viewport = physical_viewport([phys_w, phys_h], scale);
    let logical = [phys_w as f32 / viewport.scale_factor, phys_h as f32 / viewport.scale_factor];
    sync_state(open.handle, &*open.native);
    if open.surface.suspended() {
        let _ = open.host.window().sender.send(RenderMsg::Resize(viewport));
        let event = InputEvent::new(host::clock::now_duration(), InputKind::Resize { size: logical, scale_factor: viewport.scale_factor });
        win_reg::with_current(open.handle, || {
            open.host.input(event);
        });
        return;
    }

    // UIKit 要求 `UIView` 的 `CAMetalLayer` 属性只能在主线程修改：从渲染线程暂借表面到主线程配置再归还
    let (tx, rx) = sync_channel(1);
    if open.host.window().sender.send(RenderMsg::TakeSurface(tx)).is_ok()
        && let Ok((Some(surface), mut config)) = rx.recv_timeout(SURFACE_HANDOFF_WAIT)
    {
        let max = scene::max_texture_size();
        config.width = viewport.width.clamp(1, max);
        config.height = viewport.height.clamp(1, max);
        RUNTIME.with(|slot| {
            if let Some(rt) = slot.borrow().as_ref()
                && let Some(gpu) = rt.gpu.borrow().gpu()
            {
                render_thread::configure(&surface, &gpu.device, &config);
            }
        });
        let _ = open.host.window().sender.send(RenderMsg::ReturnSurface { surface, config, viewport });
    } else {
        tracing::warn!("视图尺寸变化时借出 GPU 表面到主线程配置失败");
        let _ = open.host.window().sender.send(RenderMsg::Resize(viewport));
    }
    let event = InputEvent::new(host::clock::now_duration(), InputKind::Resize { size: logical, scale_factor: viewport.scale_factor });
    win_reg::with_current(open.handle, || {
        open.host.input(event);
    });
    let frame_now = open.pacer.borrow().frame_now_handle();
    let _ = frame_now.run();
    let _ = open.host.window().sender.send(RenderMsg::ResizeFrameDone(None));
    open.pacer.borrow().wake_up();
}

/// 安全区内缩变化
pub(super) fn on_safe_area(insets: Insets) {
    let Some(open) = current_open_window() else { return };
    win_reg::with_current(open.handle, || {
        open.host.tree().set_safe_area(insets);
    });
    if open.host.tree().needs_frame() {
        open.pacer.borrow().wake_up();
    }
}

/// 软键盘挡住视图底部的高度变化
pub(super) fn on_keyboard_inset(inset: f32) {
    let Some(open) = current_open_window() else { return };
    if open.surface.background() { return; }
    win_reg::with_current(open.handle, || {
        open.host.tree().set_keyboard_inset(inset);
    });
    if open.host.tree().needs_frame() {
        open.pacer.borrow().wake_up();
    }
}

/// 触摸事件批次
pub(super) fn on_touches(phase: TouchPhase, batch: &[(usize, [f32; 2])]) {
    let Some(open) = current_open_window() else { return };
    if !open.surface.accepts_input() { return; }
    let events = open.touches.borrow_mut().batch(phase, batch, 1.0, host::clock::now_duration());
    if events.is_empty() {
        return;
    }
    if let Some(probe) = &open.host.window().input_latency {
        probe.native();
    }
    win_reg::with_current(open.handle, || {
        for event in events {
            open.host.input(event);
        }
    });
    open.pacer.borrow().wake_up();
}

/// 来自 `UITextInput` / `UIKeyInput` 的编辑动作：派发给核心元素树并唤醒下一帧
pub(super) fn on_text_edit_action(action: TextEditAction) {
    let Some(open) = current_open_window() else { return };
    if !open.surface.accepts_input() { return; }
    let time = host::clock::now_duration();
    if let Some(probe) = &open.host.window().input_latency {
        probe.native();
    }
    win_reg::with_current(open.handle, || match action {
        TextEditAction::Ime(ime) => {
            open.host.input(InputEvent::new(time, InputKind::Ime(ime)));
        }
        TextEditAction::Enter => {
            let key = KeyInput::new(Key::Named(NamedKey::Enter), Modifiers::empty());
            open.host.input(InputEvent::new(time, InputKind::KeyDown(key.clone())));
            open.host.input(InputEvent::new(time, InputKind::KeyUp(key)));
        }
        TextEditAction::Backspace => {
            let key = KeyInput::new(Key::Named(NamedKey::Backspace), Modifiers::empty());
            open.host.input(InputEvent::new(time, InputKind::KeyDown(key.clone())));
            open.host.input(InputEvent::new(time, InputKind::KeyUp(key)));
        }
    });
    open.pacer.borrow().wake_up();
}

/// 来自外接硬件键盘的按键事件批次：派发给核心元素树并唤醒下一帧
pub(super) fn on_key_events(events: &[InputEvent]) {
    let Some(open) = current_open_window() else { return };
    if !open.surface.accepts_input() { return; }
    if !events.is_empty() && let Some(probe) = &open.host.window().input_latency {
        probe.native();
    }
    win_reg::with_current(open.handle, || {
        for event in events {
            open.host.input(event.clone());
        }
    });
    open.pacer.borrow().wake_up();
}

/// 根视图显示到屏幕上时通知无障碍适配器
pub(super) fn on_view_did_appear() {
    if let Some(open) = current_open_window() {
        open.host.window().accessibility.view_did_appear();
    }
}

/// 无障碍动作执行后唤醒帧时钟
pub(super) fn wake_for_accessibility() {
    if let Some(open) = current_open_window() {
        open.pacer.borrow().wake_up();
    }
}

pub(super) fn accessibility_is_element() -> bool {
    current_open_window().is_some_and(|open| open.host.window().accessibility.is_accessibility_element())
}

pub(super) fn accessibility_elements() -> *mut AnyObject {
    current_open_window().map_or(std::ptr::null_mut(), |open| open.host.window().accessibility.accessibility_elements())
}

pub(super) fn accessibility_hit_test(point: CGPoint) -> *mut AnyObject {
    current_open_window().map_or(std::ptr::null_mut(), |open| open.host.window().accessibility.hit_test(point))
}

/// 取消所有正在进行的触摸
fn cancel_active_touches(open: &IosOpenWindow) {
    let time = host::clock::now_duration();
    let events = open.touches.borrow_mut().cancel_all(time);
    if events.is_empty() {
        return;
    }
    win_reg::with_current(open.handle, || {
        for event in events {
            open.host.input(event);
        }
    });
}

/// 场景即将失活（来电、控制中心、切换应用）：取消进行中的触摸并通知失焦
pub(super) fn on_resign_active() {
    let Some(open) = current_open_window() else { return };
    if !open.surface.set_active(false) { return; }
    cancel_active_touches(&open);
    open.view.reset_hardware_keys();
    let event = InputEvent::new(host::clock::now_duration(), InputKind::WindowFocus(false));
    win_reg::with_current(open.handle, || {
        open.host.input(event);
    });
}

/// 场景重新活跃：通知获焦并刷新系统深浅外观
pub(super) fn on_become_active(scene: &UIScene) {
    // 分享扩展在别的应用里交来的东西：回到前面时取走，交给 `App::on_open`
    if current_open_window().is_some_and(|open| open.surface.background()) {
        on_enter_foreground(scene);
    }
    for shared in platform::ios::shared::take() {
        let request = open::shared_request(shared.text, shared.files);
        if !request.is_empty() {
            open::push(request);
        }
    }
    if let Ok(window_scene) = scene.retain().downcast::<UIWindowScene>() {
        sync_scene_appearance(&window_scene);
    }
    let Some(open) = current_open_window() else { return };
    // 场景首次回前台时图层可能仍不可用。重新活跃是一次有效的恢复机会，仍遵守重试截止时间。
    if open.surface.suspended() && owns_scene(scene) { resume_surface(&open); }
    if !open.surface.set_active(true) { return; }
    let event = InputEvent::new(host::clock::now_duration(), InputKind::WindowFocus(true));
    win_reg::with_current(open.handle, || {
        open.host.input(event);
    });
    open.pacer.borrow().wake_up();
}

/// 进入后台：停止出帧、取消触摸、等待渲染线程交还 GPU 表面，并通知应用生命周期钩子
pub(super) fn on_enter_background() {
    let Some(open) = current_open_window() else { return };
    if !open.surface.transition(true) { return; }
    // UIKit 可能先送场景失活，也可能直接断开。收起旧键盘时系统未必再通知高度。
    on_resign_active();
    open.host.tree().set_keyboard_inset(0.);
    host::clear_image_cache();
    if open.surface.detach() {
        open.pacer.borrow().set_suspended(true);
        open.host.tree().set_occluded(true);
        // 等待渲染线程清缓存、排空在途 GPU 命令并释放表面（iOS 后台严禁触碰 GPU）
        let (ack_tx, ack_rx) = sync_channel(1);
        if open.host.window().sender.send(RenderMsg::Suspend(ack_tx)).is_ok()
            && ack_rx.recv_timeout(SUSPEND_WAIT).is_err()
        {
            tracing::warn!("进后台等待渲染线程交还表面超时");
        }
    }
    schedule_next(None);
    if let Some(hooks) = current_hooks() {
        hooks.lifecycle(LifecycleEvent::Background);
    }
}

/// 回到前台：重建 GPU 表面、恢复出帧并补画一帧，通知应用生命周期钩子
pub(super) fn on_enter_foreground(scene: &UIScene) {
    if let Ok(window_scene) = scene.retain().downcast::<UIWindowScene>() {
        sync_scene_appearance(&window_scene);
    }
    let Some(open) = current_open_window() else { return };
    if !open.surface.transition(false) { return; }
    resume_surface(&open);
    if let Some(hooks) = current_hooks() {
        hooks.lifecycle(LifecycleEvent::Foreground);
    }
    turn();
}

fn resume_surface(open: &IosOpenWindow) {
    let restored = open.surface.restore(Instant::now(), || {
        RUNTIME.with(|slot| {
            let guard = slot.borrow();
            let Some(rt) = guard.as_ref() else { return false };
            crate::mobile::install(&*open.native, &rt.gpu.borrow(), open.host.window().output.borrow().is_extended(),
                open.present_mode, open.max_frame_latency, &open.host.window().sender)
        })
    });
    if !restored { return; }
    open.host.tree().set_occluded(false);
    open.pacer.borrow().set_suspended(false);
    let frame_now = open.pacer.borrow().frame_now_handle();
    let _ = frame_now.run();
    open.pacer.borrow().wake_up();
}

/// 系统内存紧张：清理图片解码留存缓存与 GPU 分组/离屏纹理缓存，并通知应用
pub(super) fn on_memory_warning() {
    aureole_core::host::clear_image_cache();
    if let Some(open) = current_open_window() {
        let _ = open.host.window().sender.send(RenderMsg::MemoryWarning);
    }
    // TODO(0121-4): 清理字形图集里不再使用的部分（当前字形图集尚未支持逐字形回收）
    if let Some(hooks) = current_hooks() {
        hooks.lifecycle(LifecycleEvent::MemoryWarning);
    }
}

/// 场景断开并不意味着进程退出。归还系统表面，保留唯一的窗口和它的响应式作用域。
pub(super) fn on_scene_disconnect(scene: &UIScene) {
    let Some(open) = current_open_window() else { return };
    if !open.scene.disconnect(scene_id(scene)) { return; }
    on_enter_background();
    open.ui_window.setHidden(true);
    open.ui_window.setWindowScene(None);
}

/// 只有进程结束才真正销毁主窗口。
fn close_main_window() {
    let open = RUNTIME.with(|slot| slot.borrow_mut().as_mut().and_then(|rt| rt.window.take()));
    if let Some(open) = open {
        if let Some(hooks) = current_hooks() {
            win_reg::with_current(open.handle, || hooks.window_close(open.handle));
        }
        if let Some((path, count)) = open.host.finish_recording(host::clock::now()) {
            tracing::info!(path = %path.display(), "录制结束：{count} 次输入");
        }
        open.shutdown();
        win_reg::detach(open.handle);
    }
}

/// 应用即将退出时执行退出钩子
pub(super) fn on_terminate() {
    close_main_window();
    if let Some(hooks) = current_hooks() {
        hooks.exit();
    }
}

/// 主运行循环的一轮事件收尾（`BeforeWaiting`、`CFRunLoopSource`、`CFRunLoopTimer` 共用入口）：
/// 处理主线程收件箱任务、重启出错的渲染线程、到期定时器、窗口请求、帧时钟调度与空闲暂停
pub(super) fn turn() {
    if IN_TURN.with(|flag| flag.replace(true)) {
        return;
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = IN_TURN.try_with(|flag| flag.set(false));
        }
    }
    let _guard = Guard;

    crate::performance::woke();
    let ran = host::run_ready_tasks();
    restart_render_threads();
    let open = current_open_window();
    if let Some(open) = &open && open.surface.deadline().is_some_and(|at| Instant::now() >= at) {
        resume_surface(open);
    }
    let (fired, next_timer) = if open.is_some_and(|w| w.surface.background()) {
        (false, None)
    } else {
        host::run_due_timers()
    };
    process_requests();

    let Some(open) = current_open_window() else {
        schedule_next(next_timer.and_then(|d| Instant::now().checked_add(d)));
        return;
    };
    if open.surface.suspended() {
        schedule_next(next_wake([open.surface.deadline(), next_timer.and_then(|d| Instant::now().checked_add(d))]));
        return;
    }
    if ran || fired || open.host.tree().needs_frame() {
        open.pacer.borrow().wake_up();
    }
    let now = Instant::now();
    open.pacer.borrow_mut().dispatch(now);
    if open.host.tree().needs_frame() {
        open.pacer.borrow().wake_up();
    }
    open.pacer.borrow().maybe_sleep(false);

    let now = Instant::now();
    let deadline = next_wake([open.pacer.borrow().deadline(), next_timer.and_then(|d| now.checked_add(d))]);
    schedule_next(deadline);
}

fn schedule_next(deadline: Option<Instant>) {
    RUNTIME.with(|slot| {
        if let Some(rt) = slot.borrow().as_ref() {
            rt.driver.schedule(deadline);
        }
    });
}

/// 重启出错（panic）后交回的渲染线程
fn restart_render_threads() {
    for crashed in render_thread::take_crashed() {
        let Some(open) = current_open_window().filter(|w| w.handle == crashed.window()) else { continue };
        if let Some(thread) = open.render_thread.borrow_mut().take() {
            let _ = thread.join();
        }
        match crashed.restart() {
            Ok(thread) => {
                *open.render_thread.borrow_mut() = Some(thread);
                open.pacer.borrow().wake_up();
            }
            Err(reason) => gpu_failed(&reason),
        }
    }
}

/// 处理窗口请求：iOS 仅支持单个主窗口，再打开新窗口时不开并记警告
fn process_requests() {
    loop {
        let requests = win_reg::take_requests();
        if requests.is_empty() {
            return;
        }
        for request in requests {
            match request {
                Request::Open(handle, _) => {
                    tracing::warn!("iOS 仅支持单个窗口，忽略再次打开窗口的请求");
                    win_reg::detach(handle);
                }
                Request::Close(handle) | Request::AskClose(handle) => {
                    tracing::warn!(?handle, "iOS 不支持由应用主动关闭主窗口");
                }
                Request::Quit | Request::AskQuit => {
                    tracing::warn!("iOS 应用由系统管理生命周期，忽略主动退出请求");
                }
                Request::Backdrop(_, backdrop) => {
                    if !backdrop.is_opaque() {
                        static LOGGED: std::sync::Once = std::sync::Once::new();
                        LOGGED.call_once(|| {
                            tracing::debug!(?backdrop, "iOS 不支持窗口材质，已忽略");
                        });
                    }
                }
                Request::MaxFrameRate(handle, fps) => {
                    if let Some(open) = current_open_window().filter(|w| w.handle == handle) {
                        open.max_frame_rate.set(fps);
                        let max_rate = open.native.refresh_rate().unwrap_or(120.0).max(60.0);
                        open.pacer.borrow().set_rate_hint(ios_rate(max_rate, fps));
                        open.pacer.borrow().set_max_frame_rate(fps);
                        let _ = open.host.window().sender.send(RenderMsg::MaxFrameRate(fps));
                    }
                }
                Request::TitleBarChanged(_) => {}
            }
        }
    }
}

fn ios_rate(max_rate: f32, cap: Option<f32>) -> FrameRateRange {
    let base = FrameRateRange::up_to(max_rate);
    match cap {
        Some(cap) => FrameRateRange::new(base.min.min(cap), base.max.min(cap), base.preferred.min(cap)).sanitized(),
        None => base.sanitized(),
    }
}
