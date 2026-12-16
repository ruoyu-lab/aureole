//! 零拷贝 GPU 渲染表面元素：把自定义 `wgpu` 渲染通道做成一等 UI 元素 [`gpu_surface`]。
//!
//! - 渲染回调直接运行在渲染线程当帧的同一个 `wgpu::CommandEncoder` 里，画进目标纹理后由界面通道原地采样合成，
//!   天然具备圆角裁剪、阴影、透明度、浮层遮罩与停靠拆栏能力，且零中间像素复制；
//! - 主线程的 [`GpuSurfaceView::prepare`] 闭包运行在响应式追踪作用域中：读取的任何 `Signal` / `Memo`
//!   变化，或元素尺寸 / 缩放比例变化，都会自动重新执行并触发重绘；
//! - 画面静止时框架帧时钟自动休眠（0 draw call）；开启 [`GpuSurfaceView::continuous`] 或通过
//!   [`GpuSurfaceHandle::request_redraw`]（支持从任意后台线程调用）即可精准按显示器刷新率出帧，且不会触发 2D 界面显示列表重建。

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use aureole_core::kinds::{
    ElementKind, InputTarget, KindHooks, KindInfo, NextFrame, PaintContext, TargetContext, TextInputClient, TickContext, UnmountContext, UpdateContext,
};
use aureole_core::property::Dirty;
use aureole_core::{
    Element, ElementMethods, ImePurpose, IntoProp, MainThreadSender, Prop, Rect, Signal, View, main_thread_sender, signal, untracked,
};
pub use render::{
    Gpu, GpuFrameContext, GpuRequirements, GpuSurface, GpuSurfaceOptions, GpuSurfaceRenderer, OffscreenSurface, OffscreenTimings, SurfaceFormat, UiTextureTarget,
    granted_features, granted_limits, wgpu,
};
pub use crate::ui_texture::UiTexture;

/// 窗口共用的 GPU 设备（任何线程都能取；不拉住它，设备归事件循环）
static WINDOW_GPU: Mutex<std::sync::Weak<Gpu>> = Mutex::new(std::sync::Weak::new());
/// 没有窗口时离屏画用的设备（第一次用时建，丢了重建）
static HEADLESS_GPU: Mutex<Option<Arc<Gpu>>> = Mutex::new(None);

/// 窗口选好、换了 GPU 设备时记下来，离屏画时优先用它
pub(crate) fn remember_window_gpu(gpu: &Arc<Gpu>) {
    *WINDOW_GPU.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(gpu);
}

/// 离屏画（[`OffscreenSurface`]）用的 GPU 设备：开着窗口时就是窗口共用的那个（任何线程上都是；
/// 已经传到这块 GPU 上的网格、贴图直接复用）；还没有窗口（命令行工具、服务端、测试）时是进程里另建的一个，
/// 第一次用时按 `AUREOLE_GPU` 选（没设时省电），设备丢了下次重建。找不到能用的 GPU 时返回原因
pub fn offscreen_gpu() -> Result<Arc<Gpu>, render::GpuError> {
    if let Some(gpu) = WINDOW_GPU.lock().unwrap_or_else(PoisonError::into_inner).upgrade().filter(|g| !g.is_lost()) {
        return Ok(gpu);
    }
    let mut headless = HEADLESS_GPU.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(gpu) = headless.as_ref().filter(|g| !g.is_lost()) {
        return Ok(Arc::clone(gpu));
    }
    let preference = render::GpuPreference::from_env().unwrap_or_default();
    let gpu = Arc::new(Gpu::request(&render::instance(), None, preference)?);
    *headless = Some(Arc::clone(&gpu));
    Ok(gpu)
}

/// 已经有的共用 GPU 设备：开着窗口时是窗口的，没有窗口时是之前离屏画建过的那个；都没有时返回 `None`，不新建。
/// 给要在同一块 GPU 上准备资源、但不该为此建设备的代码用（视频解码器问"画面会在哪块 GPU 上画"）
pub fn current_gpu() -> Option<Arc<Gpu>> {
    if let Some(gpu) = WINDOW_GPU.lock().unwrap_or_else(PoisonError::into_inner).upgrade().filter(|g| !g.is_lost()) {
        return Some(gpu);
    }
    HEADLESS_GPU.lock().unwrap_or_else(PoisonError::into_inner).as_ref().filter(|g| !g.is_lost()).cloned()
}

/// 按指定的能力要求（[`GpuRequirements`]）创建一个独立的离屏 GPU 设备（例如离屏测试压缩纹理直传、自定义限额或时间戳查询）
pub fn offscreen_gpu_with_requirements(requirements: &GpuRequirements) -> Result<Arc<Gpu>, render::GpuError> {
    let preference = render::GpuPreference::from_env().unwrap_or_default();
    Gpu::request_with_requirements(&render::instance(), None, preference, requirements).map(Arc::new)
}

static NEXT_WAKE_TOKEN: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// 主线程唤醒信号表：让跨线程 [`GpuSurfaceHandle`] 无需持有 `!Send` 的 `Signal` 即可安全唤醒主线程元素树
    static WAKE_SIGNALS: RefCell<HashMap<u64, Signal<u64>>> = RefCell::new(HashMap::new());
}

fn register_wake_signal(token: u64, sig: Signal<u64>) {
    WAKE_SIGNALS.with(|map| {
        map.borrow_mut().insert(token, sig);
    });
}

fn unregister_wake_signal(token: u64) {
    WAKE_SIGNALS.with(|map| {
        map.borrow_mut().remove(&token);
    });
}

fn bump_wake_signal(token: u64) {
    WAKE_SIGNALS.with(|map| {
        if let Some(sig) = map.borrow().get(&token).copied() {
            sig.update(|n| *n = n.wrapping_add(1));
        }
    });
}

struct GeometrySnapshot {
    logical_size: [f32; 2],
    physical_size: [u32; 2],
    scale_factor: f32,
}

struct Attachment {
    surface: Weak<GpuSurface>,
    sender: MainThreadSender,
    wake_token: u64,
}

struct HandleInner {
    pending_redraw: AtomicBool,
    continuous: AtomicBool,
    uncapped: AtomicBool,
    wake_queued: AtomicBool,
    geometry: Mutex<GeometrySnapshot>,
    attachment: Mutex<Option<Attachment>>,
}

impl HandleInner {
    fn wake_main_thread(self: &Arc<Self>) {
        let attach = self.attachment.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(att) = attach.as_ref() else { return };
        if let Some(surface) = att.surface.upgrade() {
            surface.mark_dirty();
        }
        if !self.wake_queued.swap(true, Ordering::AcqRel) {
            let sender = att.sender.clone();
            let token = att.wake_token;
            let weak_self = Arc::downgrade(self);
            drop(attach);
            if !sender.send(move || {
                if let Some(inner) = weak_self.upgrade() {
                    inner.wake_queued.store(false, Ordering::Release);
                }
                bump_wake_signal(token);
            }) {
                self.wake_queued.store(false, Ordering::Release);
            }
        }
    }
}

/// [`gpu_surface`] 的跨线程控制句柄（`Clone + Send + Sync`）：
/// 可在事件处理器或任意后台线程中按需请求重绘、开关连续帧模式，或查询当前逻辑/物理视口尺寸与缩放系数。
#[derive(Clone)]
pub struct GpuSurfaceHandle {
    inner: Arc<HandleInner>,
}

impl fmt::Debug for GpuSurfaceHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GpuSurfaceHandle")
            .field("continuous", &self.is_continuous())
            .field("physical_size", &self.physical_size())
            .field("scale_factor", &self.scale_factor())
            .finish()
    }
}

impl Default for GpuSurfaceHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuSurfaceHandle {
    /// 创建一个新的控制器句柄，随后经 [`GpuSurfaceView::handle`] 绑定到元素上
    pub fn new() -> Self {
        Self {
            inner: Arc::new(HandleInner {
                pending_redraw: AtomicBool::new(false),
                continuous: AtomicBool::new(false),
                uncapped: AtomicBool::new(false),
                wake_queued: AtomicBool::new(false),
                geometry: Mutex::new(GeometrySnapshot { logical_size: [0.0, 0.0], physical_size: [0, 0], scale_factor: 1.0 }),
                attachment: Mutex::new(None),
            }),
        }
    }

    /// 请求在下一帧重绘本表面：可在主线程或任意后台线程调用，即便窗口正处于空闲休眠也会自动唤醒出一帧
    pub fn request_redraw(&self) {
        self.inner.pending_redraw.store(true, Ordering::Release);
        self.inner.wake_main_thread();
    }

    /// 开关连续出帧模式（开启时跟随显示器刷新率持续出帧，关闭后画面静止时自动零功耗休眠）
    pub fn set_continuous(&self, continuous: bool) {
        let prev = self.inner.continuous.swap(continuous, Ordering::AcqRel);
        if continuous && !prev {
            self.inner.pending_redraw.store(true, Ordering::Release);
            self.inner.wake_main_thread();
        }
    }

    /// 当前句柄侧是否处于连续出帧模式
    pub fn is_continuous(&self) -> bool {
        self.inner.continuous.load(Ordering::Acquire)
    }

    /// 开关不限帧率连续出帧模式（需同时处于连续出帧且窗口采用 `PresentMode::Immediate` 时才会突破显示器刷新率；
    /// 非 `Immediate` 窗口下自动按显示器刷新率出帧，不会空转）
    pub fn set_uncapped(&self, uncapped: bool) {
        let prev = self.inner.uncapped.swap(uncapped, Ordering::AcqRel);
        if uncapped != prev {
            self.inner.wake_main_thread();
        }
    }

    /// 当前句柄侧是否请求不限帧率连续出帧
    pub fn is_uncapped(&self) -> bool {
        self.inner.uncapped.load(Ordering::Acquire)
    }

    /// 最近一次布局测得的逻辑像素尺寸 `[width, height]`
    pub fn logical_size(&self) -> [f32; 2] {
        self.inner.geometry.lock().unwrap_or_else(PoisonError::into_inner).logical_size
    }

    /// 最近一次布局换算后的物理像素尺寸 `[width, height]`
    pub fn physical_size(&self) -> [u32; 2] {
        self.inner.geometry.lock().unwrap_or_else(PoisonError::into_inner).physical_size
    }

    /// 最近一次同步的窗口缩放系数（逻辑像素 → 物理像素）
    pub fn scale_factor(&self) -> f32 {
        self.inner.geometry.lock().unwrap_or_else(PoisonError::into_inner).scale_factor
    }

    /// 绑定后的底层外部纹理编号；尚未挂载或已卸载时为 `None`
    pub fn surface_id(&self) -> Option<u32> {
        self.inner
            .attachment
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|a| a.surface.upgrade())
            .map(|s| s.id())
    }

    /// 运行时更新目标表面配置（如切换 `Srgb8` / `Hdr16`）
    pub fn set_config(&self, config: GpuSurfaceOptions) {
        let attach = self.inner.attachment.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(surface) = attach.as_ref().and_then(|a| a.surface.upgrade()) {
            surface.set_config(config);
            drop(attach);
            self.inner.wake_main_thread();
        }
    }

    fn attach(&self, surface: &Arc<GpuSurface>, wake_token: u64) {
        let mut att = self.inner.attachment.lock().unwrap_or_else(PoisonError::into_inner);
        *att = Some(Attachment { surface: Arc::downgrade(surface), sender: main_thread_sender(), wake_token });
        drop(att);
        if self.inner.pending_redraw.load(Ordering::Acquire) || self.inner.continuous.load(Ordering::Acquire) {
            surface.mark_dirty();
        }
    }

    fn detach(&self) {
        let mut att = self.inner.attachment.lock().unwrap_or_else(PoisonError::into_inner);
        *att = None;
    }

    fn update_geometry(&self, logical_size: [f32; 2], physical_size: [u32; 2], scale_factor: f32) {
        let mut g = self.inner.geometry.lock().unwrap_or_else(PoisonError::into_inner);
        g.logical_size = logical_size;
        g.physical_size = physical_size;
        g.scale_factor = scale_factor;
    }

    fn take_pending_redraw(&self) -> bool {
        self.inner.pending_redraw.swap(false, Ordering::AcqRel)
    }

    fn has_pending_redraw(&self) -> bool {
        self.inner.pending_redraw.load(Ordering::Acquire)
    }
}

/// GPU 表面上画的东西自己接文字输入（[`GpuSurfaceView::text_input`]），比如贴在三维表面上的界面里的输入框。
///
/// 表面元素有焦点、[`Self::wants_text_input`] 为真时，窗口打开系统的输入法，候选框放在 [`Self::caret_area`] 旁边，
/// 预编辑和提交交给它；普通的按键照常走元素上的 `on_key_down`（组字期间的按键标着 `composing`，是给输入法的）。
/// 窗口失去焦点、焦点换走、在别处按下时元素树调用 [`Self::cancel_composition`]
pub trait SurfaceTextInput {
    /// 现在要不要文字输入（焦点在里面的输入框上）
    fn wants_text_input(&self) -> bool;

    /// 插入点（组字时是预编辑文字）的区域，表面元素自己的坐标（逻辑像素）
    fn caret_area(&self) -> Rect;

    /// 用途：密码不开输入法
    fn purpose(&self) -> ImePurpose {
        ImePurpose::Normal
    }

    /// 预编辑文字（例如拼音 "ni"）和其中的插入点（字节范围）；空文字是清掉
    fn set_preedit(&self, text: &str, cursor: Option<Range<usize>>);

    /// 提交的文字
    fn commit(&self, text: &str);

    /// 放弃正在组的字
    fn cancel_composition(&self);
}

/// 零拷贝 GPU 渲染表面元素构建器：由 [`gpu_surface`] 创建，实现 [`View`] 与 [`ElementMethods`]，
/// 可直接链式设置尺寸、圆角、阴影、边框、指针/滚轮/拖拽手势并放入任意容器或停靠面板中。
pub struct GpuSurfaceView {
    config: GpuSurfaceOptions,
    renderer: Box<dyn GpuSurfaceRenderer>,
    prepare: Option<Box<dyn FnMut()>>,
    continuous: Prop<bool>,
    uncapped: Prop<bool>,
    handle: Option<GpuSurfaceHandle>,
    text_input: Option<Rc<dyn SurfaceTextInput>>,
    mods: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

/// 创建一个零拷贝 GPU 渲染表面元素。
///
/// `renderer` 运行在渲染线程当帧的同一个 `wgpu::CommandEncoder` 中（离屏截图时运行在截图线程），
/// 可传入任意实现 [`GpuSurfaceRenderer`] 的类型或闭包 `move |cx: &mut GpuFrameContext<'_>| { ... }`。
pub fn gpu_surface(renderer: impl GpuSurfaceRenderer) -> GpuSurfaceView {
    GpuSurfaceView {
        config: GpuSurfaceOptions::new(),
        renderer: Box::new(renderer),
        prepare: None,
        continuous: Prop::Static(false),
        uncapped: Prop::Static(false),
        handle: None,
        text_input: None,
        mods: Vec::new(),
    }
}

impl GpuSurfaceView {
    /// 设置目标纹理配置（格式、HDR 峰值亮度、额外用途）
    pub fn config(mut self, config: GpuSurfaceOptions) -> Self {
        self.config = config;
        self
    }

    /// 快捷设置目标纹理格式（[`SurfaceFormat::Srgb8`] 或 [`SurfaceFormat::Hdr16`]）
    pub fn format(mut self, format: SurfaceFormat) -> Self {
        self.config.format = format;
        self
    }

    /// 是否按显示器刷新率连续出帧（支持静态 `bool` 或响应式闭包 `move || playing.get()`）。
    /// 关闭时仅在尺寸变化、[`Self::prepare`] 依赖的信号变化或 [`GpuSurfaceHandle::request_redraw`] 被调用时出帧，静置零功耗。
    pub fn continuous(mut self, continuous: impl IntoProp<bool>) -> Self {
        self.continuous = continuous.into_prop();
        self
    }

    /// 连续出帧时是否取消帧率上限（默认 `false`）。
    ///
    /// 仅在同时开启连续出帧且窗口采用 `PresentMode::Immediate`（且硬件支持）时生效：渲染线程会绕过显示器刷新率节拍、
    /// 持续提交新帧，从而突破刷新率限制；主线程 UI 仍按刷新率响应事件。窗口切到 `Vsync` / `LowLatency`、被遮挡或暂停连续出帧时
    /// 自动退回按刷新率驱动或休眠。
    pub fn uncapped(mut self, uncapped: impl IntoProp<bool>) -> Self {
        self.uncapped = uncapped.into_prop();
        self
    }

    /// 注册主线程响应式准备回调：每次首次获得非零尺寸、元素尺寸/缩放变化，或闭包内读取过的任意 `Signal` / `Memo` 变化时自动调用，
    /// 并将渲染表面标脏以在当帧重绘（适合把 UI 信号打包进共享帧数据供渲染线程读取）。
    pub fn prepare(mut self, prepare: impl FnMut() + 'static) -> Self {
        self.prepare = Some(Box::new(prepare));
        self
    }

    /// 绑定一个跨线程控制器句柄（[`GpuSurfaceHandle`]）
    pub fn handle(mut self, handle: GpuSurfaceHandle) -> Self {
        self.handle = Some(handle);
        self
    }

    /// 表面上画的东西自己接文字输入（见 [`SurfaceTextInput`]）：表面元素要能获得焦点（`focusable(true)`）
    pub fn text_input(mut self, input: impl SurfaceTextInput + 'static) -> Self {
        self.text_input = Some(Rc::new(input));
        self
    }

    /// 消费构建器生成底层 [`Element`]
    pub fn build(self) -> Element {
        let wake_token = NEXT_WAKE_TOKEN.fetch_add(1, Ordering::Relaxed);
        let extended = Arc::new(AtomicBool::new(self.config.format == SurfaceFormat::Hdr16));
        let renderer = BoxedRenderer { inner: self.renderer, extended: extended.clone(), wake_token, sender: main_thread_sender() };
        let surface = Arc::new(GpuSurface::new(self.config, renderer));
        let redraw_tick = untracked(|| signal(0u64));
        register_wake_signal(wake_token, redraw_tick);
        if let Some(handle) = &self.handle {
            handle.attach(&surface, wake_token);
        }
        let kind = GpuSurfaceElement {
            surface,
            extended,
            prepare: self.prepare,
            continuous: self.continuous,
            prop_continuous: false,
            uncapped: self.uncapped,
            prop_uncapped: false,
            handle: self.handle,
            text_input: self.text_input,
            redraw_tick,
            wake_token,
            last_physical: [0, 0],
            unregistered: false,
        };
        let mut el = Element::from_kind(kind);
        for m in self.mods {
            el = m(el);
        }
        el
    }
}

impl View for GpuSurfaceView {
    fn into_element(self) -> Element {
        self.build()
    }
}

impl ElementMethods for GpuSurfaceView {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.mods.push(Box::new(f));
        self
    }
}

struct BoxedRenderer {
    inner: Box<dyn GpuSurfaceRenderer>,
    extended: Arc<AtomicBool>,
    sender: MainThreadSender,
    wake_token: u64,
}

impl GpuSurfaceRenderer for BoxedRenderer {
    fn frame_config(&mut self, config: GpuSurfaceOptions) -> GpuSurfaceOptions {
        let config = self.inner.frame_config(config);
        let extended = config.format == SurfaceFormat::Hdr16;
        // 只在 SDR 和扩展范围之间切换时唤醒主线程。换帧和亮度变化不重建显示列表。
        if self.extended.load(Ordering::Relaxed) != extended {
            self.extended.store(extended, Ordering::Release);
            let token = self.wake_token;
            self.sender.send(move || bump_wake_signal(token));
        }
        config
    }

    fn render(&mut self, cx: &mut GpuFrameContext<'_>) {
        self.inner.render(cx);
    }
}

struct GpuSurfaceElement {
    surface: Arc<GpuSurface>,
    extended: Arc<AtomicBool>,
    prepare: Option<Box<dyn FnMut()>>,
    continuous: Prop<bool>,
    prop_continuous: bool,
    uncapped: Prop<bool>,
    prop_uncapped: bool,
    handle: Option<GpuSurfaceHandle>,
    text_input: Option<Rc<dyn SurfaceTextInput>>,
    redraw_tick: Signal<u64>,
    wake_token: u64,
    last_physical: [u32; 2],
    unregistered: bool,
}

impl GpuSurfaceElement {
    fn is_continuous(&self) -> bool {
        self.prop_continuous || self.handle.as_ref().is_some_and(GpuSurfaceHandle::is_continuous)
    }

    fn is_uncapped(&self) -> bool {
        self.prop_uncapped || self.handle.as_ref().is_some_and(GpuSurfaceHandle::is_uncapped)
    }

    fn sync_uncapped(&self) {
        let active = self.is_continuous() && self.is_uncapped() && self.last_physical[0] > 0 && self.last_physical[1] > 0;
        self.surface.set_uncapped(active);
    }

    fn sync_size(&mut self, logical: [f32; 2], scale: f32) -> bool {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let pw = (logical[0] * scale).round().max(0.0) as u32;
        let ph = (logical[1] * scale).round().max(0.0) as u32;
        let physical = [pw, ph];
        self.last_physical = physical;
        if let Some(handle) = &self.handle {
            handle.update_geometry(logical, physical, scale);
        }
        self.surface.set_size(physical, scale);
        pw > 0 && ph > 0
    }

    fn cleanup(&mut self) {
        if !self.unregistered {
            self.unregistered = true;
            self.surface.set_uncapped(false);
            unregister_wake_signal(self.wake_token);
            if let Some(handle) = &self.handle {
                handle.detach();
            }
        }
    }
}

impl Drop for GpuSurfaceElement {
    fn drop(&mut self) {
        self.cleanup();
    }
}

impl ElementKind for GpuSurfaceElement {
    fn name(&self) -> &'static str {
        "gpu_surface"
    }

    fn hooks(&self) -> KindHooks {
        KindHooks::UPDATE | KindHooks::TICK | KindHooks::SCALE_FACTOR
    }

    fn update(&mut self, cx: &mut UpdateContext) {
        // 订阅跨线程唤醒信号与连续帧属性
        let _ = self.redraw_tick.get();
        self.prop_continuous = match &self.continuous {
            Prop::Static(v) => *v,
            Prop::Dynamic(f) => f(),
        };
        self.prop_uncapped = match &self.uncapped {
            Prop::Static(v) => *v,
            Prop::Dynamic(f) => f(),
        };
        let non_empty = self.sync_size(cx.size(), cx.scale_factor());
        self.sync_uncapped();
        if let Some(prepare) = self.prepare.as_mut() {
            prepare();
        }
        let requested = self.handle.as_ref().is_some_and(GpuSurfaceHandle::take_pending_redraw);
        if non_empty && (requested || self.prepare.is_some() || self.is_continuous()) {
            self.surface.mark_dirty();
        }
    }

    fn tick(&mut self, _cx: &TickContext) -> Dirty {
        self.sync_uncapped();
        let requested = self.handle.as_ref().is_some_and(GpuSurfaceHandle::take_pending_redraw);
        if (self.is_continuous() || requested) && self.last_physical[0] > 0 && self.last_physical[1] > 0 {
            // 只标记底层 GPU 表面为脏，返回 Dirty::empty() 避免重建 2D 界面显示列表；
            // 窗口宿主通过比较 external_revision() 自动发送轻量合成帧给渲染线程。
            self.surface.mark_dirty();
        }
        Dirty::empty()
    }

    fn next_frame(&self, _now: Duration) -> NextFrame {
        if self.is_continuous() || self.handle.as_ref().is_some_and(GpuSurfaceHandle::has_pending_redraw) {
            NextFrame::Continuous
        } else {
            NextFrame::Idle
        }
    }

    fn paint(&mut self, cx: &mut PaintContext) {
        // 兜底确保首帧在特殊路径下也已同步目标尺寸
        let _ = self.sync_size(cx.size(), cx.scale_factor());
        cx.external_texture(self.surface.id(), self.extended.load(Ordering::Acquire));
    }

    fn unmount(&mut self, _cx: &mut UnmountContext) {
        self.cleanup();
    }

    fn describe(&self, info: &mut KindInfo) {
        let [w, h] = self.last_physical;
        let mode = if self.is_continuous() { "continuous" } else { "on-demand" };
        info.summary = Some(format!("{w}x{h} ({mode})"));
    }

    // 接文字输入的表面才有输入目标和文字输入客户端（别的表面和以前一样，事件只交给元素上的处理器）
    fn input_target(&self) -> Option<&dyn InputTarget> {
        self.text_input.is_some().then_some(self as &dyn InputTarget)
    }

    fn input_target_mut(&mut self) -> Option<&mut dyn InputTarget> {
        if self.text_input.is_some() { Some(self) } else { None }
    }

    fn text_input_client(&self) -> Option<&dyn TextInputClient> {
        self.text_input.is_some().then_some(self as &dyn TextInputClient)
    }

    fn text_input_client_mut(&mut self) -> Option<&mut dyn TextInputClient> {
        if self.text_input.is_some() { Some(self) } else { None }
    }
}

impl InputTarget for GpuSurfaceElement {
    fn wants_text_input(&self) -> bool {
        self.text_input.as_ref().is_some_and(|t| t.wants_text_input())
    }
}

impl TextInputClient for GpuSurfaceElement {
    fn purpose(&self) -> ImePurpose {
        self.text_input.as_ref().map_or(ImePurpose::Normal, |t| t.purpose())
    }

    fn caret_area(&self) -> Rect {
        self.text_input.as_ref().map_or(Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }, |t| t.caret_area())
    }

    fn set_preedit(&mut self, text: &str, cursor: Option<Range<usize>>, _: &mut TargetContext) {
        if let Some(t) = &self.text_input {
            t.set_preedit(text, cursor);
        }
    }

    fn commit(&mut self, text: &str, _: &mut TargetContext) {
        if let Some(t) = &self.text_input {
            t.commit(text);
        }
    }

    fn cancel_composition(&mut self, _: &mut TargetContext) {
        if let Some(t) = &self.text_input {
            t.cancel_composition();
        }
    }
}
