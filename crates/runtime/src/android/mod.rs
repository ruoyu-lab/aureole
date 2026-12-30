//! Android 宿主：
//!
//! 不经过窗口库。打包工具给每个应用带一个薄的 Java 活动（`org.aureole.AureoleActivity`），它把系统的表面、触摸、
//! 按键、输入法、让开的边、深浅色和生命周期经 JNI 交过来（[`jni`]）。应用的 `main` 跑在框架自己的主线程上，
//! `App::run` 在这里跑事件循环（[`run`]）：等收件箱里的事件或下一个该醒的时刻，处理完跑一轮 [`turn`]。
//! 窗口登记表、渲染线程、帧时钟、元素树和桌面、iOS 共用（[`crate::session`]）。
//!
//! - 只有一个窗口，铺满活动；第一次拿到表面时打开。
//! - 表面没了（进后台）：渲染线程放下表面、停止出帧；回来是一个新表面，在主线程建好、配好交给渲染线程。
//! - 返回键：交给应用一个 `Escape`，没人处理时活动退到后台。

mod accessibility;
mod jni;
mod window;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

use ::jni::objects::JValue;
use platform::{FrameClockOptions, FrameRateRange, WindowMaterial};

use aureole_core::host::{self, MainThreadWaker, WindowHost};
use aureole_core::{Appearance, InputEvent, InputKind, Key, KeyInput, Modifiers, NamedKey, Prop};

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

use self::jni::{Lifecycle, Msg, NativeWindowPtr, release_window};
use self::window::{AndroidHostWindow, AndroidNativeWindow, AndroidOpenWindow};

/// 表面没了时等渲染线程放下表面的上限
const SUSPEND_WAIT: Duration = Duration::from_secs(2);

struct AndroidRuntime {
    pending_main: Option<Window>,
    hooks: Rc<Hooks>,
    gpu: RefCell<SharedGpu>,
    record: Option<PathBuf>,
    window: Option<Rc<AndroidOpenWindow>>,
    /// 每逻辑像素几个物理像素（`DisplayMetrics.density`）
    density: f64,
    refresh: Option<f32>,
    /// 下一次该醒的时刻（帧时钟、定时器）
    deadline: Option<Instant>,
    /// 最近一次交来的让开的边和软键盘高度（物理像素）：系统常在窗口打开之前就交了，打开时补上
    insets: ([f32; 4], f32),
    generation: crate::mobile::SurfaceGeneration,
    _instance: Option<platform::single_instance::Listening>,
}

thread_local! {
    static RUNTIME: RefCell<Option<AndroidRuntime>> = const { RefCell::new(None) };
}

fn current_open_window() -> Option<Rc<AndroidOpenWindow>> {
    RUNTIME.with(|slot| slot.borrow().as_ref().and_then(|rt| rt.window.clone()))
}

fn current_hooks() -> Option<Rc<Hooks>> {
    RUNTIME.with(|slot| slot.borrow().as_ref().map(|rt| rt.hooks.clone()))
}

fn density() -> f64 {
    RUNTIME.with(|slot| slot.borrow().as_ref().map_or(1.0, |rt| rt.density))
}

/// 调活动上的一个方法
fn call_activity(name: &str, sig: &str, args: &[JValue]) {
    platform::android::with_activity(name, |env, activity| env.call_method(activity, name, sig, args).map(|_| ()));
}

/// 呈现第一帧后通知活动，系统把这一时刻另记为 Fully drawn。
pub(crate) fn report_first_frame() {
    call_activity("aureoleFirstFrame", "()V", &[]);
}

/// Android 应用的入口（`App::run`，在框架的主线程上）：装唤醒器、初始化系统服务，然后跑事件循环（不返回）
pub(crate) fn run(prepared: PreparedApp) -> ! {
    #[cfg(feature = "menus")]
    {
        if prepared.menu.is_some() {
            tracing::debug!("Android 没有菜单栏，已忽略 App::menu 设置");
        }
        if prepared.tray.is_some() {
            tracing::debug!("Android 没有系统托盘，已忽略 App::tray 设置");
        }
    }
    let PreparedApp { main, hooks, gpu_preference, gpu_requirements, gpu_warmup, _instance, .. } = prepared;
    host::set_main_thread_waker(MainThreadWaker::new(jni::wake));
    open::attach();
    let _app_name = session::init_system_services(&main.title);

    let start = Instant::now();
    render::set_pipeline_cache_dir(session::pipeline_cache_dir());
    let instance = render::instance();
    crate::performance::startup_step("GPU 实例", start);

    let runtime = AndroidRuntime {
        pending_main: Some(main),
        hooks,
        gpu: RefCell::new(SharedGpu::new(instance, gpu_warmup, gpu_preference, gpu_requirements)),
        record: std::env::var_os("AUREOLE_RECORD").map(PathBuf::from),
        window: None,
        density: 1.0,
        refresh: None,
        deadline: None,
        insets: ([0.0; 4], 0.0),
        generation: Default::default(),
        _instance,
    };
    RUNTIME.with(|slot| *slot.borrow_mut() = Some(runtime));

    let mut msgs = Vec::new();
    loop {
        let deadline = RUNTIME.with(|slot| slot.borrow().as_ref().and_then(|rt| rt.deadline));
        jni::wait(deadline, &mut msgs);
        if msgs.is_empty() && deadline.is_some_and(|d| Instant::now() >= d) {
            crate::performance::woke_on_schedule();
        }
        for msg in msgs.drain(..) {
            handle(msg);
        }
        turn();
    }
}

fn handle(msg: Msg) {
    match msg {
        Msg::Config { density, dark, refresh } => on_config(f64::from(density), dark, refresh),
        Msg::Surface(window, size) => on_surface(window, size),
        Msg::SurfaceDestroyed(generation, ack) => {
            on_surface_destroyed(generation);
            let _ = ack.send(());
        }
        Msg::Insets { safe, keyboard } => on_insets(safe, keyboard),
        Msg::Touch(phase, batch) => on_touches(phase, &batch),
        Msg::Key { down, code, unicode, meta, repeat } => on_key(down, code, unicode, meta, repeat),
        Msg::Text(batch) => {
            for action in batch.actions {
                if !jni::text().as_ref().is_some_and(|q| q.id() == batch.session) { break; }
                on_text_edit_action(action);
            }
            let complete = jni::text().as_mut().is_some_and(|q| q.complete(batch.session));
            if complete && let Some(open) = current_open_window() {
                open.host.confirm_text_input();
            }
        }
        Msg::Back => on_back(),
        Msg::Focus(focused) => {
            if let Some(open) = current_open_window() && open.surface.set_focused(focused) {
                focus_changed(&open, focused);
            }
        }
        Msg::Lifecycle(event) => on_lifecycle(event),
        Msg::AccessibilityActivate => {
            if let Some(open) = current_open_window() {
                let full = open.host.tree().activate_accessibility();
                open.host.window().accessibility.activate(full);
                open.pacer.borrow().wake_up();
            }
        }
        Msg::AccessibilityAction(request) => {
            if let Some(open) = current_open_window() {
                win_reg::with_current(open.handle, || open.host.tree().perform_accessibility_action(request));
                open.pacer.borrow().wake_up();
            }
        }
        Msg::OpenUrl(url, launch) => {
            let source = if launch { open::OpenSource::Launch } else { open::OpenSource::System };
            open::push(open::OpenRequest::new(source).urls(vec![url]));
        }
        Msg::Shared(text, files) => {
            // 什么都没拿到（文件都拷不了）时不交给应用
            let request = open::shared_request(text, files);
            if !request.is_empty() {
                open::push(request);
            }
        }
    }
}

// Choreographer 跟随系统刷新，配置读数仅给计时器和初始间隔作参考；窗口设上限时同步压低 max 与 preferred。
fn android_rate(refresh: Option<f32>, cap: Option<f32>) -> FrameRateRange {
    let hz = refresh.unwrap_or(60.0);
    let base = FrameRateRange::new(hz.min(60.0), 1000.0, hz).sanitized();
    match cap {
        Some(cap) => FrameRateRange::new(base.min.min(cap), base.max.min(cap), base.preferred.min(cap)).sanitized(),
        None => base,
    }
}

/// 系统配置变了（第一次是活动建好时）：屏幕密度、深浅色、刷新率
fn on_config(density: f64, dark: bool, refresh: f32) {
    let density = if density.is_finite() && density > 0.0 { density } else { 1.0 };
    let refresh = (refresh.is_finite() && refresh > 0.0).then_some(refresh);
    RUNTIME.with(|slot| {
        if let Some(rt) = slot.borrow_mut().as_mut() {
            rt.density = density;
            rt.refresh = refresh;
        }
    });
    host::set_system_appearance(if dark { Appearance::Dark } else { Appearance::Light });
    crate::system::refresh_settings();
    if let Some(open) = current_open_window() {
        open.native.set_refresh_rate(refresh);
        open.pacer.borrow().set_rate_hint(android_rate(refresh, open.max_frame_rate.get()));
        let size = open.native.inner_size();
        on_layout(size, density);
        open.pacer.borrow().wake_up();
    }
}

/// 拿到表面（建好或改了大小）：第一次时打开窗口；进过后台的话装回新表面；同一个表面改了大小时跟着改
fn on_surface(surface: NativeWindowPtr, size: [u32; 2]) {
    if !RUNTIME.with(|slot| slot.borrow_mut().as_mut().is_some_and(|rt| rt.generation.accept(surface.generation))) {
        release_window(surface);
        return;
    }
    let Some(open) = current_open_window() else {
        open_main_window(surface, size);
        return;
    };
    match open.native.window() {
        Some(current) if current.generation == surface.generation && current.raw == surface.raw => {
            // 同一个表面：每次回调都多拿了一份引用，放掉
            release_window(surface);
            if open.surface.suspended() {
                open.native.update_metrics(size, density());
                open.surface.detach();
                resume_surface(&open);
            } else {
                on_layout(size, density());
            }
        }
        _ => {
            suspend_surface(&open);
            if let Some(old) = open.native.replace_window(Some(surface)) {
                release_window(old);
            }
            open.native.update_metrics(size, density());
            resume_surface(&open);
            // 活动重建过时视图换了：读屏的适配器装到新视图上
            open.host.window().accessibility.attach();
        }
    }
}

/// 表面要没了：让渲染线程放下表面、停止出帧，放掉我们拿着的引用。
/// 没了的不是正在用的表面（旧活动的，新活动的表面已经装上）时不停出帧，只等渲染线程确认已经换走
fn on_surface_destroyed(generation: i64) {
    RUNTIME.with(|slot| {
        if let Some(rt) = slot.borrow_mut().as_mut() { rt.generation.destroy(generation); }
    });
    let Some(open) = current_open_window() else { return };
    let Some(current) = open.native.window() else { return };
    if current.generation != generation {
        let (ack_tx, ack_rx) = sync_channel(1);
        if open.host.window().sender.send(RenderMsg::Barrier(ack_tx)).is_ok() && ack_rx.recv_timeout(SUSPEND_WAIT).is_err() {
            tracing::warn!("旧表面没了，等渲染线程换到新表面超时");
        }
        return;
    }
    suspend_surface(&open);
    if let Some(old) = open.native.replace_window(None) {
        release_window(old);
    }
}

fn suspend_surface(open: &AndroidOpenWindow) {
    if open.surface.detach() {
        open.pacer.borrow().set_suspended(true);
        open.host.tree().set_occluded(true);
        cancel_active_touches(open);
        let (ack_tx, ack_rx) = sync_channel(1);
        if open.host.window().sender.send(RenderMsg::Suspend(ack_tx)).is_ok() && ack_rx.recv_timeout(SUSPEND_WAIT).is_err() {
            tracing::warn!("表面没了，等渲染线程放下表面超时");
        }
    }
}

/// 新表面：在主线程建好、配好，交给渲染线程，恢复出帧并马上补画一帧
fn resume_surface(open: &AndroidOpenWindow) {
    if open.native.window().is_none() { return; }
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
    sync_state(open.handle, &*open.native);
    sync_insets(open);
    let viewport = physical_viewport(open.native.inner_size(), open.native.scale_factor());
    let logical = [viewport.width as f32 / viewport.scale_factor, viewport.height as f32 / viewport.scale_factor];
    let event = InputEvent::new(host::clock::now_duration(), InputKind::Resize { size: logical, scale_factor: viewport.scale_factor });
    win_reg::with_current(open.handle, || {
        open.host.input(event);
    });
    let frame_now = open.pacer.borrow().frame_now_handle();
    let _ = frame_now.run();
    open.pacer.borrow().wake_up();
}

/// 第一次拿到表面：打开唯一的窗口（挂元素树、起渲染线程和帧时钟）
fn open_main_window(surface: NativeWindowPtr, size: [u32; 2]) {
    let Some((main_window, hooks, record, scale, refresh)) = RUNTIME.with(|slot| {
        let mut guard = slot.borrow_mut();
        let rt = guard.as_mut()?;
        Some((rt.pending_main.take()?, rt.hooks.clone(), rt.record.take(), rt.density, rt.refresh))
    }) else {
        release_window(surface);
        return;
    };

    let main_handle = main_window.open();
    let mut main_options = None;
    for req in win_reg::take_requests() {
        match req {
            Request::Open(h, w) if h == main_handle => main_options = Some(w),
            Request::Open(h, _) => {
                tracing::warn!("Android 只有一个窗口，忽略再开的窗口");
                win_reg::detach(h);
            }
            _ => {}
        }
    }
    let Some(options) = main_options else {
        release_window(surface);
        return;
    };
    let Window { build, title, background, backdrop, color_output, present_mode, max_frame_latency, max_frame_rate, input_latency, .. } = options;
    if !backdrop.is_opaque() {
        tracing::debug!(?backdrop, "Android 不支持窗口材质，窗口保持不透明背景");
    }
    let initial_title = match &title {
        Prop::Static(t) => t.clone(),
        Prop::Dynamic(f) => f(),
    };

    let native = Rc::new(AndroidNativeWindow::new(surface, size, scale, refresh, initial_title.clone()));
    let native_dyn: Rc<dyn NativeWindow> = native.clone();
    let (surface, gpu) = RUNTIME.with(|slot| {
        let guard = slot.borrow();
        let rt = guard.as_ref().expect("Android 运行时已初始化");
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

    // 显示同步（Choreographer）：时钟线程等到刷新叫醒主线程
    let clock_options = FrameClockOptions { rate: android_rate(refresh, max_frame_rate), waker: Some(jni::frame_waker()) };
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
    let host_window = AndroidHostWindow {
        input_latency,
        handle: main_handle,
        native: native.clone(),
        sender: sender.clone(),
        output: RefCell::new(output),
        background,
        last_external: Cell::new(render::external_revision()),
        surface: surface_state.clone(),
        ime: Cell::new(None),
        accessibility: Default::default(),
    };
    let host = Rc::new(WindowHost::new(tree, host_window));
    session::attach_appearance_effect(&scope, &host, AndroidHostWindow::apply_appearance);
    session::attach_recorder(&host, record, viewport);
    let pacer = FramePacer::new(clock, session::window_ticker(main_handle, &host, sender, &refill, &hooks, |_| {}, |_| {}, |_| {}));
    pacer.set_max_frame_rate(max_frame_rate);
    let _ = host.window().sender.send(RenderMsg::MaxFrameRate(max_frame_rate));

    let open = Rc::new(AndroidOpenWindow {
        handle: main_handle,
        native,
        pacer: RefCell::new(pacer),
        host,
        scope,
        render_thread: RefCell::new(Some(render_thread)),
        touches: RefCell::new(Default::default()),
        surface: surface_state,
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

    open.host.window().accessibility.attach();
    crate::system::refresh_settings();
    sync_insets(&open);
    win_reg::set_focused(main_handle, true);
    win_reg::with_current(main_handle, || hooks.window_open(main_handle));
    open::set_ready();
    open.pacer.borrow().wake_up();
}

/// 表面大小或屏幕密度变了（旋转、分屏、改显示大小）：渲染线程按新大小配表面，元素树按新大小排版，马上画一帧
fn on_layout(size: [u32; 2], scale: f64) {
    let Some(open) = current_open_window() else { return };
    let previous_scale = open.native.scale_factor();
    if !open.native.update_metrics(size, scale) {
        return;
    }
    if previous_scale != open.native.scale_factor() {
        cancel_active_touches(&open);
        sync_insets(&open);
    }
    let viewport = physical_viewport(size, open.native.scale_factor());
    let logical = [viewport.width as f32 / viewport.scale_factor, viewport.height as f32 / viewport.scale_factor];
    sync_state(open.handle, &*open.native);
    let _ = open.host.window().sender.send(RenderMsg::Resize(viewport));
    let event = InputEvent::new(host::clock::now_duration(), InputKind::Resize { size: logical, scale_factor: viewport.scale_factor });
    win_reg::with_current(open.handle, || {
        open.host.input(event);
    });
    if open.surface.suspended() {
        return;
    }
    let frame_now = open.pacer.borrow().frame_now_handle();
    let _ = frame_now.run();
    let _ = open.host.window().sender.send(RenderMsg::ResizeFrameDone(None));
    open.pacer.borrow().wake_up();
}

/// 让开的边（状态栏、导航栏、刘海）和软键盘挡住的高度，物理像素换成逻辑像素
fn on_insets(safe: [f32; 4], keyboard: f32) {
    RUNTIME.with(|slot| {
        if let Some(rt) = slot.borrow_mut().as_mut() {
            rt.insets = (safe, keyboard);
        }
    });
    let Some(open) = current_open_window() else { return };
    sync_insets(&open);
}

fn sync_insets(open: &AndroidOpenWindow) {
    let Some(insets) = RUNTIME.with(|slot| slot.borrow().as_ref().map(|rt| rt.insets)) else { return };
    let (safe, keyboard) = crate::mobile::logical_insets(insets, open.native.scale_factor() as f32);
    win_reg::with_current(open.handle, || {
        open.host.tree().set_safe_area(safe);
        open.host.tree().set_keyboard_inset(keyboard);
    });
    if open.host.tree().needs_frame() {
        open.pacer.borrow().wake_up();
    }
}

fn on_touches(phase: TouchPhase, batch: &[(usize, [f32; 2])]) {
    let Some(open) = current_open_window() else { return };
    let scale = open.native.scale_factor() as f32;
    if !open.surface.accepts_input() { return; }
    if phase == TouchPhase::Cancelled {
        cancel_active_touches(&open);
        return;
    }
    let events = open.touches.borrow_mut().batch(phase, batch, scale, host::clock::now_duration());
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

fn on_key(down: bool, code: i32, unicode: u32, meta: i32, repeat: bool) {
    let Some(open) = current_open_window() else { return };
    if !open.surface.accepts_input() { return; }
    let Some(key) = crate::android_keys::key_input(code, unicode, meta, repeat, false) else { return };
    let kind = if down { InputKind::KeyDown(key) } else { InputKind::KeyUp(key) };
    win_reg::with_current(open.handle, || {
        open.host.input(InputEvent::new(host::clock::now_duration(), kind));
    });
    open.pacer.borrow().wake_up();
}

/// 输入法改了文字：交给核心（和 iOS 的文字输入协议走同一套动作）
fn on_text_edit_action(action: TextEditAction) {
    let Some(open) = current_open_window() else { return };
    if !open.surface.accepts_input() { return; }
    let time = host::clock::now_duration();
    if let Some(probe) = &open.host.window().input_latency {
        probe.native();
    }
    let press = |named: NamedKey| {
        let key = KeyInput::new(Key::Named(named), Modifiers::empty());
        open.host.input(InputEvent::new(time, InputKind::KeyDown(key.clone())));
        open.host.input(InputEvent::new(time, InputKind::KeyUp(key)));
    };
    win_reg::with_current(open.handle, || match action {
        TextEditAction::Ime(ime) => {
            open.host.input(InputEvent::new(time, InputKind::Ime(ime)));
        }
        TextEditAction::Enter => press(NamedKey::Enter),
        TextEditAction::Backspace => press(NamedKey::Backspace),
    });
    open.pacer.borrow().wake_up();
}

/// 系统的返回：交给应用一个 `Escape`（关掉对话框、抽屉、菜单），没人处理时活动退到后台
fn on_back() {
    let Some(open) = current_open_window() else {
        call_activity("aureoleMoveToBack", "()V", &[]);
        return;
    };
    if !open.surface.accepts_input() { return; }
    let time = host::clock::now_duration();
    let key = KeyInput::new(Key::Named(NamedKey::Escape), Modifiers::empty());
    let handled = win_reg::with_current(open.handle, || {
        let down = open.host.input(InputEvent::new(time, InputKind::KeyDown(key.clone())));
        let up = open.host.input(InputEvent::new(time, InputKind::KeyUp(key)));
        down || up
    });
    if handled {
        open.pacer.borrow().wake_up();
    } else {
        call_activity("aureoleMoveToBack", "()V", &[]);
    }
}

fn focus_changed(open: &AndroidOpenWindow, focused: bool) {
    if !focused {
        cancel_active_touches(open);
    }
    let event = InputEvent::new(host::clock::now_duration(), InputKind::WindowFocus(focused));
    win_reg::with_current(open.handle, || {
        open.host.input(event);
    });
    open.pacer.borrow().wake_up();
}

fn on_lifecycle(event: Lifecycle) {
    let Some(hooks) = current_hooks() else { return };
    match event {
        Lifecycle::Start => {
            if let Some(open) = current_open_window() {
                if !open.surface.transition(false) { return; }
                resume_surface(&open);
            }
            hooks.lifecycle(LifecycleEvent::Foreground);
        }
        Lifecycle::Stop => {
            if let Some(open) = current_open_window() {
                if !open.surface.transition(true) { return; }
                if open.surface.set_active(false) { focus_changed(&open, false); }
                suspend_surface(&open);
            }
            host::clear_image_cache();
            hooks.lifecycle(LifecycleEvent::Background);
        }
        Lifecycle::Pause | Lifecycle::Resume => {
            let active = matches!(event, Lifecycle::Resume);
            if let Some(open) = current_open_window() && open.surface.set_active(active) {
                focus_changed(&open, active);
            }
        }
        Lifecycle::LowMemory => {
            host::clear_image_cache();
            if let Some(open) = current_open_window() {
                let _ = open.host.window().sender.send(RenderMsg::MemoryWarning);
            }
            hooks.lifecycle(LifecycleEvent::MemoryWarning);
        }
        Lifecycle::Destroy => {
            if let Some(open) = current_open_window() {
                open.host.window().accessibility.detach();
                open.host.window().ime.set(None);
                *jni::text() = None;
            }
        }
    }
}

fn cancel_active_touches(open: &AndroidOpenWindow) {
    let events = open.touches.borrow_mut().cancel_all(host::clock::now_duration());
    if events.is_empty() {
        return;
    }
    win_reg::with_current(open.handle, || {
        for event in events {
            open.host.input(event);
        }
    });
}

/// 事件循环的一轮收尾：主线程任务、重启出错的渲染线程、定时器、窗口请求、帧时钟，算出下一次该醒的时刻
fn turn() {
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

    let now = Instant::now();
    let deadline = match current_open_window() {
        Some(open) if !open.surface.suspended() => {
            if ran || fired || open.host.tree().needs_frame() {
                open.pacer.borrow().wake_up();
            }
            open.pacer.borrow_mut().dispatch(now);
            if open.host.tree().needs_frame() {
                open.pacer.borrow().wake_up();
            }
            open.pacer.borrow().maybe_sleep(false);
            let now = Instant::now();
            next_wake([open.pacer.borrow().deadline(), next_timer.and_then(|d| now.checked_add(d))])
        }
        Some(open) => next_wake([open.surface.deadline(), next_timer.and_then(|d| now.checked_add(d))]),
        None => next_timer.and_then(|d| now.checked_add(d)),
    };
    RUNTIME.with(|slot| {
        if let Some(rt) = slot.borrow_mut().as_mut() {
            rt.deadline = deadline;
        }
    });
}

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

/// 窗口请求：只有一个窗口，不再开新的；应用要退出时关掉渲染线程、结束活动和进程
fn process_requests() {
    loop {
        let requests = win_reg::take_requests();
        if requests.is_empty() {
            return;
        }
        for request in requests {
            match request {
                Request::Open(handle, _) => {
                    tracing::warn!("Android 只有一个窗口，忽略再开窗口的请求");
                    win_reg::detach(handle);
                }
                Request::Close(handle) | Request::AskClose(handle) => {
                    tracing::debug!(?handle, "应用关了唯一的窗口：结束活动");
                    quit()
                }
                Request::Quit | Request::AskQuit => quit(),
                Request::MaxFrameRate(handle, fps) => {
                    if let Some(open) = current_open_window().filter(|w| w.handle == handle) {
                        open.max_frame_rate.set(fps);
                        open.pacer.borrow().set_rate_hint(android_rate(open.native.refresh_rate(), fps));
                        open.pacer.borrow().set_max_frame_rate(fps);
                        let _ = open.host.window().sender.send(RenderMsg::MaxFrameRate(fps));
                    }
                }
                Request::Backdrop(..) | Request::TitleBarChanged(_) => {}
            }
        }
    }
}

fn quit() -> ! {
    let open = RUNTIME.with(|slot| slot.borrow_mut().as_mut().and_then(|rt| rt.window.take()));
    let hooks = current_hooks();
    if let Some(open) = open {
        if let Some(hooks) = &hooks {
            win_reg::with_current(open.handle, || hooks.window_close(open.handle));
        }
        if let Some((path, count)) = open.host.finish_recording(host::clock::now()) {
            tracing::info!(path = %path.display(), "录制结束：{count} 次输入");
        }
        open.shutdown();
        win_reg::detach(open.handle);
    }
    if let Some(hooks) = hooks {
        hooks.exit();
    }
    call_activity("aureoleFinish", "()V", &[]);
    std::process::exit(0)
}
