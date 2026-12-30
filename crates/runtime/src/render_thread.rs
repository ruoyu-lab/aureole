//! 渲染线程：上传图元、推进合成层动画和滚动、绘制和呈现，UI 逻辑全在主线程。
//!
//! 平时跟着主线程的节奏：主线程每帧发一条消息，显示列表变了、合成层在动或者在滚动才重画。
//! 合成层有动画在动（或者有视口在滑、在弹）、而主线程超过约 1.5 帧没来消息（卡在同步 IO、大量计算上）时，
//! 渲染线程不再等它，按垂直同步自己出帧，每帧只上传层的变换，这些动画和滚动照样流畅；
//! 滚动推进到的状态交回主线程（恢复后命中测试、虚拟列表用它）。主线程恢复后回到它的节奏。
//! 窗口被完全挡住时主线程自己放慢（每秒最多一帧，见运行时的 `pacing`），这时不自己出帧。表面给不出纹理（窗口最小化、被挡住，显示器睡着、锁着屏）时
//! 这一帧跳过，不按刷新间隔重试：等下一条消息（主线程的帧、遮挡变化、改大小）来了再画，画面静止时渲染线程照样睡着。
//! 这样没画出来的一轮里上传过东西（被挡着的窗口在动画，主线程还在出帧）时，上传的单独提交给 GPU：wgpu 的上传跟着提交才交出去、
//! 做完才回收暂存区，一直不提交就一直攒，显存和内存跟着涨。
//!
//! 改窗口大小时不用旧布局抢着画（旧布局画在新尺寸上位置是错的，下一帧又弹回来）：[`RenderMsg::Resize`] 之后等
//! [`RenderMsg::ResizeFrameDone`]，主线程在这之间按新大小出一帧。macOS 上这一帧画好后交回主线程呈现（[`DrawnFrame`]），
//! 进系统改窗口大小的事务，画面和窗口的新大小同时生效；Windows 上渲染线程画完自己呈现，呈现了告诉在改大小的消息里等着的主线程
//! （[`ResizeSync::Presented`]），新画面赶上窗口新大小的那一次合成；别的平台画完直接呈现。积压的几次改大小只按最后一次配置表面。
//!
//! 表面平时是 8 位 sRGB；主线程决定要扩展范围的输出（画面里有广色域、HDR 的内容，显示器又支持，
//! 见 `display`）时发 [`RenderMsg::Output`]，这里换成半精度浮点、线性扩展 sRGB 的表面，并记下显示器的余量。
//!
//! GPU 设备丢失（驱动重置、显卡被拔掉）时，第一个发现的渲染线程重新创建设备（几个窗口共用新设备），
//! 用它重建渲染器、重新配置表面，再请主线程把图集和图片的完整内容、此刻的显示列表交过来（[`RenderMsg::Refill`]），之后照常出帧。
//! 重新创建出来的设备刚用上不久又丢失、或者重新创建失败时，交给主线程说明原因后退出（[`render::Gpu::recover`]）。
//!
//! 渲染线程里出错（panic）时不让窗口停住：接住它，记一条错误，把渲染线程的状态（表面、设备、合成层）
//! 连同收消息的一端交回主线程（[`take_crashed`]），线程结束。主线程为这个窗口重建渲染线程（[`Crashed::restart`]）：
//! 新线程重新配置表面、重建渲染器，主线程下一帧交来图集和图片的完整内容、此刻的显示列表，和设备丢失后的重建同一条路。
//!
//! 显示列表上传完就放手，不留着整份：主线程只修补了几个图元时直接改它那一份（没人拿着就不用复制），整个重新生成时
//! 拿上一份的容量来写（双缓冲）。积压的几帧里的显示列表只上传最后一份；都只修补过时合起来，只上传改过的几段。
//! 同一个窗口 10 秒内第三次出错时不再重建，按没有可用的 GPU 处理（说明原因后退出）。

use aureole_core::MainThreadSender;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use platform::PresentFeedback;
use render::{Gpu, PresentMode, Renderer, clamp_max_frame_latency};
use scene::{AtlasUpdate, Color, DisplayList, Viewport};

use aureole_core::host::{Compositor, Handback, LayerUpdates, Scene};

mod caret;
mod acquire;
mod crash;

use caret::{CaretState, CaretWork};
use crash::{CrashHistory, SimulatedPanic, guarded};
pub(crate) use crash::{Crashed, take_crashed};

use crate::window::WindowHandle;
use crate::latency::FrameInput;

/// 分组缓存的统计（[`group_cache_stats`]）
pub use render::CacheStats as GroupCacheStats;

/// 所有窗口的分组缓存的统计：累计用缓存合成了多少次、画进离屏纹理多少次，此刻缓存了多少个分组、占多少显存
pub fn group_cache_stats() -> GroupCacheStats {
    render::cache_stats()
}

/// 每个窗口的分组缓存最多占多少字节的显存（默认 64 MB），超出时最久没用的先赶出去；0 表示不缓存
pub fn set_group_cache_budget(bytes: u64) {
    render::set_cache_budget(bytes);
}

/// 改大小时把画好的一帧交回主线程呈现。没有缓冲：主线程等不及先走了的话，渲染线程当场知道，自己呈现
pub(crate) type PresentHandoff = SyncSender<DrawnFrame>;

/// 改大小之后的这一帧怎么和窗口的新大小对上
#[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
pub(crate) enum ResizeSync {
    /// 画好的纹理交回主线程呈现，进系统改窗口大小的事务（macOS）
    Handoff(PresentHandoff),
    /// 渲染线程自己呈现，呈现了发一条（Windows）：主线程在改大小的消息里等着，等到了才让系统接着改，
    /// 新画面赶上窗口新大小的那一次合成。没画就放掉，主线程马上不等
    Presented(SyncSender<()>),
}

/// 渲染线程画好、等主线程呈现的一帧。呈现完渲染线程才接着走：一个表面同时只能取出一张纹理
pub(crate) struct DrawnFrame {
    texture: wgpu::SurfaceTexture,
    queue: wgpu::Queue,
    /// 放掉就是告诉渲染线程呈现完了
    _presented: SyncSender<()>,
}

impl DrawnFrame {
    /// 呈现：进调用线程的系统动画事务（渲染线程取纹理前设好了，见 [`render::set_surface_present_in_transaction`]）
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    pub(crate) fn present(self) {
        present(&self.queue, self.texture);
    }
}

pub(crate) enum RenderMsg {
    /// 主线程推进了一帧。`scene` 为 `None` 表示显示列表没变；
    /// `supply` 是显示列表未变、渲染线程经 `Handback` 请求补给时顺带附上的此刻显示列表（只用来重建局部重画历史，不上传 GPU，用完即放手）；
    /// `layers` 是合成层的变化（动画的新状态、卸载的层、改过的滚动状态、这一帧的时间；放在堆上，消息本身小）；
    /// `atlas` 是这一帧新放进字形图集的内容，必须在绘制前上传
    /// `caret` 是插入点交给系统闪烁、收回来
    Frame {
        scene: Option<Scene>,
        supply: Option<Arc<DisplayList>>,
        layers: Box<LayerUpdates>,
        atlas: Vec<AtlasUpdate>,
        caret: Option<aureole_core::host::CaretHandoff>,
        input: Option<Box<FrameInput>>,
    },
    /// 只有外部纹理或零拷贝 GPU 表面更新、2D 显示列表未变化时的轻量合成唤醒（零堆分配、不重建 2D 图元）
    ExternalFrame(f64, Option<Box<FrameInput>>),
    LateProbe(crate::InputLatency),
    Resize(Viewport),
    /// 改大小之后这一帧的消息发完了（[`RenderMsg::Resize`] 之后到这条之前不画：新布局还没到，旧布局画在新尺寸上位置是错的）。
    /// 带着 [`ResizeSync`] 时，这一帧按它和窗口的新大小对上
    ResizeFrameDone(Option<ResizeSync>),
    /// 窗口被完全挡住 / 重新露出来
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    Occluded(bool),
    /// 表面的颜色输出：扩展范围（广色域、HDR）还是 8 位 sRGB，显示器此刻的余量（8 位时是 1）
    Output { extended: bool, headroom: f32 },
    /// 窗口的材质在透明和不透明之间换了：表面的透明度模式、清屏的颜色
    Backdrop { transparent: bool, background: Color },
    /// 窗口显式帧率上限变了（含窗口上限、开发工具限帧与低电量限制的最小值）：渲染线程自驱动时遵循它
    MaxFrameRate(Option<f32>),
    /// 设备丢失、渲染线程出错重建后：图集和图片的完整内容（之前的增量更新作废），和此刻完整的显示列表
    /// （渲染线程上传完就放手，不留着整份列表）
    Refill { atlas: Vec<AtlasUpdate>, list: Arc<DisplayList> },
    /// 进入后台（iOS、Android）：清理缓存、等待在途 GPU 工作完成后交还表面并挂起，完成后经通道确认
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    Suspend(SyncSender<()>),
    /// 回到前台（iOS、Android）：装回已在主线程配置好的表面，恢复绘制（UIKit 要求 `CAMetalLayer` 属性修改在主线程执行；
    /// Android 进后台时系统收回了表面，回来是一个新的）
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    Resume {
        surface: wgpu::Surface<'static>,
        caps: wgpu::SurfaceCapabilities,
        config: wgpu::SurfaceConfiguration,
        viewport: Viewport,
    },
    /// 旋转 / 尺寸变化前由主线程借出表面在主线程配置（iOS：`UIView` 的 `CAMetalLayer` 不允许在后台线程改属性）
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    TakeSurface(SyncSender<(Option<wgpu::Surface<'static>>, wgpu::SurfaceConfiguration)>),
    /// 主线程配置完表面后归还渲染线程（iOS）
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    ReturnSurface {
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
        viewport: Viewport,
    },
    /// 系统内存紧张：立即释放可重建的分组缓存与未使用离屏纹理
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    MemoryWarning,
    /// 前面的消息都处理完了就确认（Android：旧活动的表面要没了，确认渲染线程已经换到新表面、不再碰它）
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    Barrier(SyncSender<()>),
    Quit,
}

/// 确定窗口格式以后立即预热基础管线，和主线程的首帧布局并行。
/// 同时默认打开按代价切换的局部重画（可用 `AUREOLE_PARTIAL_REDRAW=0` 关掉）
fn window_renderer(gpu: &Gpu, format: wgpu::TextureFormat, transparent: bool) -> Renderer {
    let mut renderer = Renderer::from_gpu(gpu, format);
    renderer.prepare_window(&gpu.device);
    renderer.set_transparent_output(transparent);
    renderer.set_partial_redraw(true);
    renderer
}

/// 表面的透明度模式：透明的窗口（有窗口材质）用预乘透明度，别的窗口不透明（有的话；系统合成的对象上的表面默认的第一种是"自动"，
/// 交换链按未指定建），没有时用表面默认的第一种（空表时回退 `Auto`）
fn alpha_mode(caps: &wgpu::SurfaceCapabilities, transparent: bool) -> wgpu::CompositeAlphaMode {
    let transparent = transparent.then(|| render::transparent_alpha_mode(caps)).flatten();
    let opaque = caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque).then_some(wgpu::CompositeAlphaMode::Opaque);
    transparent.or(opaque).or_else(|| caps.alpha_modes.first().copied()).unwrap_or(wgpu::CompositeAlphaMode::Auto)
}

/// 表面重建时按当前是否开启扩展范围输出（HDR / 广色域）、透明状态与期望呈现方式更新配置，保留 HDR 格式与色彩空间
fn apply_rebuild_capabilities(
    config: &mut wgpu::SurfaceConfiguration,
    caps: &wgpu::SurfaceCapabilities,
    extended: bool,
    transparent: bool,
    present_mode: PresentMode,
) {
    if let Some((format, color_space, _)) = render::surface_format(caps, extended) {
        config.format = format;
        config.color_space = color_space;
    }
    config.present_mode = present_mode.resolve(caps);
    config.alpha_mode = alpha_mode(caps, transparent);
}

/// 积压的消息里要上传的显示列表：整份新的，或者只修补过（改过的几段，几帧的合在一起）
enum Upload {
    Full(Arc<DisplayList>),
    Patch(Arc<DisplayList>, Vec<std::ops::Range<u32>>),
}

impl Upload {
    /// 积压的又一份：整份新的就换成它；只修补过的接在前面的上（前面有整份新的时，还是按整份上传最新的这份）
    fn merge(before: Option<Self>, list: Arc<DisplayList>, patch: Option<Vec<std::ops::Range<u32>>>) -> Self {
        match (before, patch) {
            (_, None) | (Some(Self::Full(_)), Some(_)) => Self::Full(list),
            (None, Some(quads)) => Self::Patch(list, quads),
            (Some(Self::Patch(_, mut earlier)), Some(quads)) => {
                earlier.extend(quads);
                earlier.sort_by_key(|r| r.start);
                Self::Patch(list, earlier)
            }
        }
    }
}

/// 积压的消息里要上传或补给的显示列表：新列表覆盖更早的补给，同一批里只保留最后一份
#[derive(Default)]
struct FrameBatch {
    upload: Option<Upload>,
    supply: Option<Arc<DisplayList>>,
}

impl FrameBatch {
    fn push_scene(&mut self, scene: Scene) {
        self.push_upload(scene.list, scene.patch.map(|p| p.quads));
    }

    fn push_upload(&mut self, list: Arc<DisplayList>, patch: Option<Vec<std::ops::Range<u32>>>) {
        self.upload = Some(Upload::merge(self.upload.take(), list, patch));
        // 来了新列表或修补，同一批次里更早的补给立即作废
        self.supply = None;
    }

    fn push_supply(&mut self, list: Arc<DisplayList>) {
        if self.upload.is_none() {
            self.supply = Some(list);
        }
    }

    fn clear(&mut self) {
        self.upload = None;
        self.supply = None;
    }
}

/// 所有窗口的渲染线程共用一个设备。配置表面时 wgpu 要先等设备空闲，等的时候别的线程提交了就算配置失败（`GpuWaitTimeout`），
/// 表面留在旧大小、渲染器却按新大小画：一个窗口改大小时另一个窗口在动画就会碰上。配置拿写锁，提交一帧拿读锁：
/// 窗口之间照常一起画，配置的那一下没人提交
static DEVICE_GATE: RwLock<()> = RwLock::new(());

// wgpu 在 present 时也可能提交格式转换或清屏命令。呈现和配置必须互斥。
// 只锁实际提交，不能拿着锁等主线程接手、等 GPU 或等另一扇窗口。
fn present(queue: &wgpu::Queue, texture: wgpu::SurfaceTexture) {
    let _submitting = DEVICE_GATE.read().unwrap_or_else(|e| e.into_inner());
    queue.present(texture);
}

/// 根据表面能力、视口、是否扩展色域、透明模式、呈现方式与最大帧延迟构造表面配置
pub(crate) fn surface_config(
    caps: &wgpu::SurfaceCapabilities,
    viewport: Viewport,
    extended: bool,
    transparent: bool,
    present_mode: PresentMode,
    max_frame_latency: u32,
) -> Option<wgpu::SurfaceConfiguration> {
    let (format, color_space, _) = render::surface_format(caps, extended)?;
    Some(wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        color_space,
        width: viewport.width.clamp(1, scene::max_texture_size()),
        height: viewport.height.clamp(1, scene::max_texture_size()),
        present_mode: present_mode.resolve(caps),
        desired_maximum_frame_latency: clamp_max_frame_latency(max_frame_latency),
        alpha_mode: alpha_mode(caps, transparent),
        view_formats: vec![],
    })
}

/// 配置表面（见 [`DEVICE_GATE`]）。在 iOS 上必须在主线程调用，因为 `UIView` 的 `CAMetalLayer` 不允许后台线程改属性
pub(crate) fn configure(surface: &wgpu::Surface<'_>, device: &wgpu::Device, config: &wgpu::SurfaceConfiguration) {
    let _exclusive = DEVICE_GATE.write().unwrap_or_else(|e| e.into_inner());
    surface.configure(device, config);
}

/// 改大小的那一帧呈现以后最多等 GPU 这么久（一般不到 1 毫秒）
const RESIZE_GPU_WAIT: Duration = Duration::from_millis(20);

/// 主线程两帧之间的间隔，开始时按 60Hz 估计，之后按实际测量
const INITIAL_INTERVAL: Duration = Duration::from_micros(16_667);

/// DX12 交换链绑定在创建设备的队列上。换设备后要为同一个窗口重新建表面。
#[cfg(target_os = "windows")]
pub(crate) struct SurfaceTarget {
    pub instance: wgpu::Instance,
    pub window: Arc<winit::window::Window>,
    pub visual: Option<usize>,
}

#[cfg(target_os = "windows")]
impl SurfaceTarget {
    fn create(&self) -> Result<wgpu::Surface<'static>, wgpu::CreateSurfaceError> {
        if let Some(visual) = self.visual {
            // SAFETY: 原表面持有这个 IDCompositionVisual 的引用，直到新表面取得自己的引用后才释放。
            // 窗口关闭时先等渲染线程退出再放掉合成目标。提交仍由主线程在补交完整内容时执行。
            unsafe { self.instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CompositionVisual(visual as *mut _)) }
        } else {
            self.instance.create_surface(self.window.clone())
        }
    }
}

pub(crate) struct RenderThread {
    /// 窗口表面；进入后台挂起期间（iOS）释放为 `None`，回到前台后重建装回
    surface: Option<wgpu::Surface<'static>>,
    #[cfg(target_os = "windows")]
    target: SurfaceTarget,
    /// 表面支持的格式和色彩空间：换输出方式时从里面选
    caps: wgpu::SurfaceCapabilities,
    gpu: Arc<Gpu>,
    config: wgpu::SurfaceConfiguration,
    scale: f32,
    renderer: Renderer,
    background: Color,
    /// 窗口透明（有窗口材质）：表面带透明度，最后一步换算成系统合成要的样子
    transparent: bool,
    /// 显示列表里有随时间变化的自定义着色器：每帧都要重画（时间是动画时间，和合成层的动画同一个时钟）
    animated_shaders: bool,
    compositor: Compositor,
    /// 主线程每帧消息的平均间隔（约等于刷新间隔）
    tick_interval: Duration,
    /// 窗口当前的有效帧率上限（窗口设置、开发工具模拟、低电量限制取最小）；`None` 表示不限
    max_frame_rate: Option<f32>,
    /// 窗口被完全挡住：只跟着主线程（它看不见时每秒最多一帧，隔得久不是卡住），不自己出帧
    occluded: bool,
    /// 应用进入后台挂起（iOS）：表面已交还，严禁触碰 GPU，直到收到 [`RenderMsg::Resume`]
    suspended: bool,
    /// 挂起期间跳过了图集或显示列表更新，恢复前台时请主线程补交完整内容
    needs_refill_on_resume: bool,
    needs_redraw: bool,
    /// 只有合成层的滚动偏移（或者纹理的内容：动图换帧）变了：重画一次，不用重新上传图元
    needs_composite: bool,
    /// 上次画的时候外部纹理的登记表的版本（[`render::external_revision`]）：变了要重画，显示列表没变也一样
    external: u64,
    /// 取纹理失败时保留待重画内容，按截止时间重试。遮挡和挂起时不主动重试。
    retry: acquire::SurfaceRetry,
    #[cfg(debug_assertions)]
    simulate_timeouts: u8,
    /// Android：上一帧在第几次刷新里、什么时候呈现的；一次刷新里呈现了两帧时（打开、回到前台、改大小时的那几帧）
    /// 系统的缓冲队列里就多压了一帧，之后每次刷新一帧、一直排不掉，每帧晚一次刷新上屏。这时让帧时钟空过一次刷新，排掉它
    #[cfg(target_os = "android")]
    last_present: Option<(u64, Instant)>,
    /// 最近一帧主线程的时间，和收到它的时刻：主线程卡住时滚动、合成层的动画按这个对应关系往后推
    anchor: Option<(f64, Instant)>,
    /// 合成层的动画推进到的宿主时刻：跟着主线程时是它最近一帧的时刻，主线程卡住时往后推，不往回走
    host: f64,
    /// 窗口标题：提示里分得清是哪个窗口
    label: String,
    /// 窗口期望的呈现方式（设备丢失/表面重建时按新表面能力重新解析）
    present_mode: PresentMode,
    /// 当前是否开启扩展范围输出（HDR / 广色域）：重建表面与渲染器时保持一致
    extended: bool,
    /// 显示器此刻的余量：换了新设备后交给新的渲染器
    headroom: f32,
    /// 换了新设备、在等主线程交来图集的完整内容：这期间不画，帧消息里的增量图集更新丢掉
    awaiting_refill: bool,
    /// 改了大小、新布局还没到：这期间不画（旧布局画在新尺寸上，位置是错的）
    awaiting_resize_frame: bool,
    /// 下一帧画好后交给主线程呈现，或者呈现了告诉它
    handoff: Option<ResizeSync>,
    /// 表面现在设成了呈现时进系统动画事务
    present_in_transaction: bool,
    /// 和主线程共用：置位后主线程下一帧发 [`RenderMsg::Refill`]
    refill: Arc<AtomicBool>,
    /// 测试设备丢失的恢复：到这个时刻主动销毁设备（环境变量 `AUREOLE_SIMULATE_DEVICE_LOSS`，秒）
    simulate_loss: Option<Instant>,
    /// 测试出错后的重建：到时主动 panic（环境变量 `AUREOLE_SIMULATE_RENDER_PANIC`）
    simulate_panic: Option<SimulatedPanic>,
    /// 这个窗口的渲染线程最近出错的时刻：主线程据此决定重建还是放弃
    crashes: CrashHistory,
    /// 呈现返回后回报时刻：没有呈现回调的帧时钟（计时器）把之后的帧对齐到它
    feedback: Option<PresentFeedback>,
    late_probe: Option<crate::InputLatency>,
    /// 投递到主线程：换了新设备时叫醒它，换不了时让它说明原因后退出
    main: MainThreadSender,
    /// 交回主线程的东西：交给系统闪烁的插入点做不了、自己停下了时退回（滚动的状态由合成器经它交回）
    handback: Arc<Handback>,
    /// 插入点交给系统闪烁
    caret: CaretState,
    /// 这一轮最后收到的显示列表（交出插入点时看它是不是叠画在最后也一样）
    caret_list: Option<Arc<DisplayList>>,
    /// 这一帧要对插入点做的（`render` 里做）
    caret_work: Option<CaretWork>,
    /// 开发工具的时间线开着时量的这一轮的分段（`devtools` 特性）
    #[cfg(feature = "devtools")]
    timing: Timing,
}

/// 开发工具的时间线开着时，渲染线程这一轮各段用的时间；性能页、模拟慢的机器要的
#[cfg(feature = "devtools")]
#[derive(Default)]
struct Timing {
    /// 窗口的编号（开发工具认窗口用）
    window: u64,
    upload: Duration,
    composite: Duration,
    /// 量每帧的 GPU 时间：性能页开着、在模拟慢的 GPU 时才建（设备不支持时间戳查询时建不出来）
    gpu_timer: Option<render::GpuTimer>,
    /// 模拟着显存紧，渲染器不留分组缓存
    tight_vram: bool,
}

impl RenderThread {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        surface: wgpu::Surface<'static>,
        #[cfg(target_os = "windows")] target: SurfaceTarget,
        caps: wgpu::SurfaceCapabilities,
        gpu: Arc<Gpu>,
        viewport: Viewport,
        background: Color,
        transparent: bool,
        present_mode: PresentMode,
        max_frame_latency: u32,
        label: String,
        handback: Arc<Handback>,
        refill: Arc<AtomicBool>,
        feedback: Option<PresentFeedback>,
        main: MainThreadSender,
    ) -> Result<Self, String> {
        // 先用 8 位 sRGB；要扩展范围的输出时主线程会发 `RenderMsg::Output`
        let config = surface_config(&caps, viewport, false, transparent, present_mode, max_frame_latency)
            .ok_or_else(|| "表面没有可用的格式".to_owned())?;
        let format = config.format;
        configure(&surface, &gpu.device, &config);
        render::keep_surface_contents_unscaled(&surface);
        // 测试恢复用的开关：只在调试构建里读，发布的应用没有这条路
        let simulate_loss = cfg!(debug_assertions).then(|| {
            let seconds = std::env::var("AUREOLE_SIMULATE_DEVICE_LOSS").ok()?.parse().ok()?;
            Instant::now().checked_add(Duration::try_from_secs_f64(seconds).ok()?)
        }).flatten();
        let simulate_panic = cfg!(debug_assertions).then(|| std::env::var("AUREOLE_SIMULATE_RENDER_PANIC").ok().and_then(|s| SimulatedPanic::parse(&s))).flatten();
        Ok(Self {
            renderer: window_renderer(&gpu, format, transparent),
            surface: Some(surface),
            #[cfg(target_os = "windows")]
            target,
            caps,
            gpu,
            config,
            scale: viewport.scale_factor,
            background,
            transparent,
            animated_shaders: false,
            compositor: Compositor::new(Some(handback.clone())),
            handback,
            caret: CaretState::default(),
            caret_list: None,
            caret_work: None,
            tick_interval: INITIAL_INTERVAL,
            max_frame_rate: None,
            occluded: false,
            suspended: false,
            needs_refill_on_resume: false,
            needs_redraw: true,
            needs_composite: false,
            external: render::external_revision(),
            retry: acquire::SurfaceRetry::default(),
            #[cfg(debug_assertions)]
            simulate_timeouts: std::env::var("AUREOLE_SIMULATE_SURFACE_TIMEOUT").ok().and_then(|s| s.parse().ok()).unwrap_or(0),
            #[cfg(target_os = "android")]
            last_present: None,
            anchor: None,
            host: f64::NEG_INFINITY,
            label,
            present_mode,
            extended: false,
            headroom: 1.0,
            awaiting_refill: false,
            awaiting_resize_frame: false,
            handoff: None,
            present_in_transaction: false,
            refill,
            simulate_loss,
            simulate_panic,
            crashes: CrashHistory::default(),
            feedback,
            late_probe: None,
            main,
            #[cfg(feature = "devtools")]
            timing: Timing::default(),
        })
    }

    /// 在新的线程上运行。`rebuild`：出错后重建的，先重建 GPU 那一侧（[`Self::rebuild`]）。
    /// 线程里出错（panic）时接住：记一条错误，把渲染线程连同收消息的一端交回主线程（[`take_crashed`]），线程结束
    pub(crate) fn spawn(mut self, window: WindowHandle, receiver: Receiver<RenderMsg>, rebuild: bool) -> Result<JoinHandle<()>, String> {
        #[cfg(feature = "devtools")]
        {
            self.timing.window = window.raw();
        }
        std::thread::Builder::new()
            .name(format!("render: {}", self.label))
            .spawn(move || {
                if let Some(simulate) = &mut self.simulate_panic {
                    simulate.arm(Instant::now());
                }
                let outcome = guarded(|| {
                    if rebuild {
                        // 错误处理期间设备也可能丢失，不能用失效的设备重新配置表面。
                        if self.gpu.is_lost() {
                            if !self.recover() { return; }
                        } else {
                            self.rebuild();
                        }
                    }
                    self.run(&receiver);
                });
                if let Err(message) = outcome {
                    crate::performance::update_render_health(|h| h.panics += 1);
                    tracing::error!(window = %self.label, "渲染线程出错（panic），交给主线程处理：{message}");
                    let main = self.main.clone();
                    let crashed = Crashed { window, render: self, receiver, message };
                    // 主线程已经不在（应用在退出）时没人接，直接丢掉
                    main.send(move || crash::keep(crashed));
                }
            })
            .map_err(|error| format!("启动渲染线程失败：{error}"))
    }

    fn run(&mut self, receiver: &Receiver<RenderMsg>) {
        let mut last_message = Instant::now();
        // 主线程在按时出帧；为假时说明它卡住了，渲染线程自己出帧
        let mut main_alive = true;
        // 渲染线程自己出上一帧的开始时刻（用于按上限或刷新率节流，同时在等待中立即可被主线程消息打断）
        let mut last_self_frame: Option<Instant> = None;
        loop {
            // Immediate 窗口下且显示列表包含开启了 `uncapped` 的连续出帧 GPU 表面时，渲染线程不再阻塞等主线程帧时钟，
            // 而是非阻塞顺手收消息并持续以硬件吞吐提交新帧，从而突破显示器刷新率限制；
            // 主线程仍按显示器刷新率响应 UI 与事件，不空转 CPU。窗口被遮挡、挂起、改大小或关掉 uncapped 时立即恢复按需休眠。
            let uncapped_wait = self.uncapped_gpu_active();
            let anim_pace = self.animation_interval();
            let first = if self.suspended || self.surface.is_none() {
                // 后台挂起或表面借回主线程配置期间：绝不碰 GPU、不定时醒来，只等恢复/归还/退出消息
                match receiver.recv() {
                    Ok(msg) => Some(msg),
                    Err(_) => return,
                }
            } else if uncapped_wait {
                match receiver.try_recv() {
                    Ok(msg) => Some(msg),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            } else if self.occluded || self.retry.blocked() || (anim_pace.is_none() && !self.needs_composite) {
                // 没有合成层动画，或者窗口看不见、表面给不出纹理：一切跟着主线程。
                // 渲染器还留着离屏纹理时，等到它们空闲满了醒来归还显存（测试开关模拟出错时，到时也醒来）
                let simulate = self.simulate_panic.as_ref().and_then(|s| s.wait(Instant::now()));
                let retry = if self.occluded { None } else { self.retry.wait(Instant::now()) };
                let wait = match self.renderer.next_release().into_iter().chain(simulate).chain(retry).min() {
                    Some(wait) => receiver.recv_timeout(wait),
                    None => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                match wait {
                    Ok(msg) => Some(msg),
                    Err(RecvTimeoutError::Timeout) => {
                        self.renderer.release_idle();
                        self.maybe_simulate_panic();
                        if self.occluded || !self.retry.take_due(Instant::now()) { continue; }
                        self.needs_redraw = true;
                        None
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else if anim_pace.is_none() {
                // 动画刚停下、上一帧近似地用了缓存的分组：主线程可能已经没事做了（帧时钟会暂停），
                // 最多等它一帧，然后自己按此刻的变换再画一次
                match receiver.recv_timeout(self.tick_interval) {
                    Ok(msg) => Some(msg),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else if main_alive {
                // 合成层在动：按预期帧间隔等主线程这一帧；只有带帧率上限的动画或窗口限帧时，
                // 预期间隔拉宽到上限的格子间隔，不把主线程按格子出帧误判成卡住
                let (expected, _) = anim_pace.expect("上面已判断 Some");
                let stall_timeout = expected.mul_f32(1.5).max(expected + self.tick_interval);
                match receiver.recv_timeout(stall_timeout) {
                    Ok(msg) => Some(msg),
                    Err(RecvTimeoutError::Timeout) => {
                        main_alive = false;
                        None
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                // 主线程卡着：按上限或刷新率间隔自驱动出帧，等待期间收到主线程消息立刻恢复
                let (expected, is_capped) = anim_pace.expect("上面已判断 Some");
                let pace = if is_capped { expected } else { expected.mul_f32(0.9) };
                match last_self_frame.and_then(|t| pace.checked_sub(t.elapsed())).filter(|d| !d.is_zero()) {
                    Some(rest) => match receiver.recv_timeout(rest) {
                        Ok(msg) => Some(msg),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => return,
                    },
                    None => match receiver.try_recv() {
                        Ok(msg) => Some(msg),
                        Err(TryRecvError::Empty) => None,
                        Err(TryRecvError::Disconnected) => return,
                    },
                }
            };
            // 这一轮的工作从这里开始（之前是在等主线程）
            let work = Instant::now();
            // 开发工具在模拟慢的 CPU：这一轮干完按用的 CPU 时间多等几倍
            #[cfg(feature = "devtools")]
            let throttle = devtools::perf::begin(devtools::perf::Lane::Render);
            let was_capped = anim_pace.is_some_and(|(_, capped)| capped);
            if first.is_some() {
                let now = Instant::now();
                let interval = now - last_message;
                last_message = now;
                if main_alive && !was_capped && interval < Duration::from_millis(50) {
                    self.tick_interval = self.tick_interval.mul_f32(0.9) + interval.mul_f32(0.1);
                }
                main_alive = true;
                last_self_frame = None;
                self.retry.message();
            }

            // 一次取完积压的消息，只画最新的一帧：积压的几份显示列表只上传最后一份（只修补过的合起来上传改过的几段）
            let mut batch = FrameBatch::default();
            let mut resized: Option<Viewport> = None;
            // 这一轮收到了主线程的帧（没有时要画的是渲染线程自己要画的：交给系统的插入点要收回来）
            let mut from_main = false;
            let mut frame_input = None;
            for msg in first.into_iter().chain(receiver.try_iter()) {
                match msg {
                    RenderMsg::Frame { scene, supply: frame_supply, layers, atlas, caret, input } => {
                        FrameInput::receive(&mut frame_input, input);
                        from_main = true;
                        self.caret.receive(caret);
                        if let Some(scene) = &scene {
                            self.caret_list = Some(scene.list.clone());
                        }
                        // 合并帧时也要按顺序应用每一帧的图集更新。只有纹理变了（动图换帧）时显示列表不变，重画一次。
                        // 换了新设备、还没收到完整内容时，增量更新作废（完整内容里都有）；挂起期间不碰 GPU，留到恢复时补交
                        if self.suspended {
                            if !atlas.is_empty() || scene.is_some() {
                                self.needs_refill_on_resume = true;
                            }
                        } else if !self.awaiting_refill {
                            self.renderer.apply_atlas(&self.gpu.device, &self.gpu.queue, &atlas);
                        }
                        self.needs_composite |= !atlas.is_empty();
                        // 外部纹理（内嵌的 CEF 视图）出了新的一帧：显示列表可能没变，也要重画
                        let external = render::external_revision();
                        self.needs_composite |= external != self.external;
                        self.external = external;
                        // 滚动先推进到主线程这一帧的时间，再收下主线程改过的状态（已经在这个时间上）
                        self.needs_composite |= self.compositor.advance_scrolls(layers.time);
                        self.anchor = Some((layers.time, Instant::now()));
                        if let Some(scene) = scene {
                            // 合成层表按顺序换（只修补过图元的帧，层表没变）；显示列表等积压的都看完再上传。
                            // 换了新设备、在等完整内容时不用管：完整内容里带着此刻的列表
                            if scene.patch.is_none() {
                                self.compositor.set_layers(scene.layers.clone());
                            }
                            if !self.suspended && !self.awaiting_refill {
                                batch.push_scene(scene);
                            }
                        } else if let Some(list) = frame_supply
                            && !self.suspended
                            && !self.awaiting_refill
                        {
                            batch.push_supply(list);
                        }
                        self.needs_composite |= self.compositor.apply(*layers);
                    }
                    RenderMsg::ExternalFrame(time, input) => {
                        FrameInput::receive(&mut frame_input, input);
                        from_main = true;
                        let external = render::external_revision();
                        self.needs_composite |= external != self.external;
                        self.external = external;
                        self.anchor = Some((time, Instant::now()));
                    }
                    RenderMsg::LateProbe(probe) => self.late_probe = Some(probe),
                    RenderMsg::Resize(viewport) => {
                        self.retry = acquire::SurfaceRetry::default();
                        resized = Some(viewport);
                        if !self.suspended {
                            self.awaiting_resize_frame = true;
                        }
                    }
                    RenderMsg::ResizeFrameDone(handoff) => {
                        self.awaiting_resize_frame = false;
                        self.handoff = handoff;
                        self.needs_redraw = true;
                    }
                    RenderMsg::Occluded(occluded) => {
                        if !occluded && self.retry.visible(self.occluded) {
                            self.needs_redraw = true;
                        }
                        self.occluded = occluded;
                    }
                    RenderMsg::Output { extended, headroom } => self.set_output(extended, headroom),
                    RenderMsg::Backdrop { transparent, background } => self.set_backdrop(transparent, background),
                    RenderMsg::MaxFrameRate(fps) => self.max_frame_rate = fps,
                    RenderMsg::Refill { atlas, list } => {
                        if self.suspended {
                            self.needs_refill_on_resume = true;
                        } else {
                            self.renderer.apply_atlas(&self.gpu.device, &self.gpu.queue, &atlas);
                            batch.upload = Some(Upload::Full(list));
                            batch.supply = None;
                            self.awaiting_refill = false;
                            self.needs_redraw = true;
                        }
                    }
                    RenderMsg::Suspend(ack) => {
                        self.suspend(ack);
                        batch.clear();
                        resized = None;
                    }
                    RenderMsg::Resume { surface, caps, config, viewport } => {
                        self.resume(surface, caps, config, viewport);
                        resized = None;
                    }
                    RenderMsg::TakeSurface(tx) => {
                        // 主线程可能已结束等待。交接失败时仍保留原表面，不能永久等一帧不会来的归还。
                        match tx.send((self.surface.take(), self.config.clone())) {
                            Ok(()) => self.awaiting_resize_frame = true,
                            Err(error) => self.surface = error.0.0,
                        }
                    }
                    RenderMsg::ReturnSurface { surface, config, viewport } => {
                        self.surface = Some(surface);
                        self.config = config;
                        self.scale = viewport.scale_factor;
                        self.retry = acquire::SurfaceRetry::default();
                        self.needs_redraw = true;
                        resized = None;
                    }
                    RenderMsg::MemoryWarning => {
                        if !self.suspended {
                            self.renderer.release_caches();
                        }
                    }
                    RenderMsg::Barrier(ack) => {
                        let _ = ack.send(());
                    }
                    RenderMsg::Quit => return,
                }
            }

            // 仍处于后台挂起状态：只记下尺寸变化，绝不碰 GPU 或提交命令
            if self.suspended {
                if let Some(viewport) = resized {
                    let max = scene::max_texture_size();
                    self.config.width = viewport.width.clamp(1, max);
                    self.config.height = viewport.height.clamp(1, max);
                    self.scale = viewport.scale_factor;
                }
                self.handoff = None;
                #[cfg(feature = "devtools")]
                throttle.end();
                continue;
            }

            // 积压的几次改大小只按最后一次配置表面：重建交换链一次要十几毫秒，拖动窗口边缘时每秒几百次改大小，
            // 一次次重建的话一帧都画不出来，松手后还要把排着的重建做完画面才跟上
            if let Some(viewport) = resized {
                self.resize(viewport);
            }
            #[cfg(feature = "devtools")]
            let uploading = Instant::now();
            if let Some(upload) = batch.upload {
                self.upload(upload);
            } else if let Some(list) = batch.supply
                && !self.awaiting_refill
            {
                // 只用来重建局部重画的历史副本，不重新上传 GPU，交给渲染器后立刻放手
                self.renderer.supply_display_list(&list);
            }
            #[cfg(feature = "devtools")]
            {
                self.timing.upload = uploading.elapsed();
            }
            // 宿主时刻：跟着主线程时是它最近一帧的时刻（和主线程对同一个时刻采样，值一样）；主线程卡住或
            // Immediate 窗口下不限帧率 GPU 表面自驱动出帧时按收到上一帧之后过去的时间往后推，不往回走
            let uncapped_frame = !from_main && self.uncapped_gpu_active();
            if let Some((time, at)) = self.anchor {
                let host = if main_alive && !uncapped_frame { time } else { time + at.elapsed().as_secs_f64() };
                self.host = self.host.max(host);
            }
            if uncapped_frame && self.renderer.mark_uncapped_gpu_surfaces_dirty() {
                self.needs_composite = true;
            }
            // 主线程卡住：滚动推进到这个时刻，推进到的状态交回主线程
            if !main_alive && self.anchor.is_some() {
                self.needs_composite |= self.compositor.advance_scrolls(self.host);
                self.compositor.publish();
            }
            if self.simulate_loss.is_some_and(|at| Instant::now() >= at) {
                self.simulate_loss = None;
                tracing::debug!(window = %self.label, "测试：主动销毁 GPU 设备");
                self.gpu.device.destroy();
                // 销毁要等队列里的工作做完才算丢失（丢失的回调在这之后调用）
                let _ = self.gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(Duration::from_secs(1)) });
            }
            self.maybe_simulate_panic();
            // 设备丢失：换新设备；换不了时主线程说明原因后退出，这个线程不再画
            if self.gpu.is_lost() && !self.recover() {
                return;
            }
            // 合成层动画推进到这个宿主时刻，按主线程交来的动画时钟换算成动画时间。不截断：渲染线程被耽误后，
            // 进行中的动画按真实时间追上。凡是本帧实际要重画（包含仅零拷贝外部 GPU 表面更新的帧），也同步推进
            // 动画时间，避免无 2D 过渡动画时 `GpuFrameContext::time` / `dt` 停滞为 0。
            let start = Instant::now();
            let animating = self.compositor.has_moving_layers() || self.shaders_animating();
            // 刚停下的动画也要把终值画出来，之后回到等主线程的节奏。滚动变了的帧由 `needs_composite` 标出来
            // 等待期间仍消费最新场景与上传，只有实际取帧受限。同步窗口交接不能等下一轮。
            let drawing = (animating || self.needs_redraw || self.needs_composite)
                && !self.awaiting_refill && !self.awaiting_resize_frame
                && (self.handoff.is_some() || self.retry.ready(start));
            if animating || drawing {
                self.compositor.advance(self.host);
            }
            #[cfg(feature = "devtools")]
            {
                self.timing.composite = start.elapsed();
            }
            // 插入点的交接：这一帧做（交出、收回）；不画时交出的退回、收回的马上藏起来。渲染线程自己要画的一帧收回交给系统的
            self.caret_work = self.caret.take_work(self.host, drawing && !from_main);
            if drawing {
                self.render(work, frame_input.map(|input| *input));
            }
            self.settle_caret(!from_main);
            self.caret_list = None;
            // 上传了却没画出来（窗口看不见、表面给不出纹理、在等新布局或完整内容）：上传的单独提交，不然一直攒着
            self.submit_uploads();
            // 这一轮没有画（在等完整内容）：放开等着的主线程
            self.handoff = None;
            #[cfg(feature = "devtools")]
            throttle.end();
            if !main_alive {
                last_self_frame = Some(start);
            }
        }
    }

    /// 合成层在动、有视口在滚动，或者有随时间变化的自定义着色器时，返回期望帧间隔及是否受帧率上限限制。
    /// 只有带上限的动画或窗口限帧时返回放宽后的间隔，防止把主线程按上限出帧误判成卡住，也避免主线程真卡住时满帧空转
    fn animation_interval(&self) -> Option<(Duration, bool)> {
        let anim_cap = if self.shaders_animating() {
            None
        } else {
            self.compositor.animation_rate()?
        };
        let speed = self.compositor.clock_speed().max(1e-6);
        let anim_gap = anim_cap.map(|fps| Duration::from_secs_f64((1.0 / (f64::from(fps) * speed)).clamp(0.001, 10.0)));
        let window_gap = self.max_frame_rate.map(|fps| Duration::from_secs_f64((1.0 / f64::from(fps)).clamp(0.001, 10.0)));
        match (anim_gap, window_gap) {
            (Some(a), Some(b)) => Some((a.max(b).max(self.tick_interval), true)),
            (Some(gap), None) | (None, Some(gap)) => Some((gap.max(self.tick_interval), true)),
            (None, None) => Some((self.tick_interval, false)),
        }
    }

    /// 当前窗口是否处于 `Immediate` 立即呈现模式、可见且包含开启了不限帧率连续出帧的 GPU 表面
    fn uncapped_gpu_active(&self) -> bool {
        self.config.present_mode == wgpu::PresentMode::Immediate
            && !self.occluded
            && !self.suspended
            && !self.retry.blocked()
            && !self.awaiting_refill
            && !self.awaiting_resize_frame
            && self.anchor.is_some()
            && self.renderer.has_uncapped_gpu_surface()
    }

    /// 有随时间变化的自定义着色器，动画时钟也在走（暂停时它们的时间也停着，不用重画）
    fn shaders_animating(&self) -> bool {
        self.animated_shaders && self.compositor.is_clock_running()
    }

    /// 进入后台挂起（iOS）：清缓存、等在途 GPU 命令完成、释放表面并通知主线程
    fn suspend(&mut self, ack: SyncSender<()>) {
        if !self.suspended {
            // 上一帧留下的上传也要交给 GPU，避免后台仍占用暂存区。
            self.submit_uploads();
            self.renderer.release_caches();
            let _ = self.gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(Duration::from_secs(1)) });
            self.surface = None;
            self.suspended = true;
            self.present_in_transaction = false;
            self.handoff = None;
            self.awaiting_resize_frame = false;
        }
        let _ = ack.send(());
    }

    /// 回到前台恢复（iOS）：装回已在主线程配置好的表面，必要时请求主线程补交完整图集和显示列表
    fn resume(&mut self, surface: wgpu::Surface<'static>, caps: wgpu::SurfaceCapabilities, config: wgpu::SurfaceConfiguration, viewport: Viewport) {
        self.caps = caps;
        self.config = config;
        self.scale = viewport.scale_factor;
        self.surface = Some(surface);
        self.suspended = false;
        self.retry = acquire::SurfaceRetry::default();
        self.awaiting_resize_frame = false;
        self.needs_redraw = true;
        if std::mem::take(&mut self.needs_refill_on_resume) {
            self.awaiting_refill = true;
            self.refill.store(true, Ordering::Release);
            self.main.send(|| {});
        }
    }

    fn resize(&mut self, viewport: Viewport) {
        if viewport.width == 0 || viewport.height == 0 {
            return;
        }
        // 比设备的纹理边长上限还大的窗口：表面按上限，而不是配置失败（多出来的地方 macOS 上没有内容，别的平台由系统拉伸）
        let max = scene::max_texture_size();
        self.config.width = viewport.width.min(max);
        self.config.height = viewport.height.min(max);
        self.scale = viewport.scale_factor;
        #[cfg(not(target_os = "ios"))]
        if let Some(surface) = &self.surface {
            configure(surface, &self.gpu.device, &self.config);
        }
        self.needs_redraw = true;
    }

    /// 换表面的格式和色彩空间（扩展范围 / 8 位 sRGB），记下显示器的余量。sRGB 的内容在两种表面上一样
    fn set_output(&mut self, extended: bool, headroom: f32) {
        self.extended = extended;
        self.headroom = headroom;
        self.renderer.set_headroom(headroom);
        if let Some((format, color_space, _)) = render::surface_format(&self.caps, extended)
            && (format, color_space) != (self.config.format, self.config.color_space)
        {
            self.config.format = format;
            self.config.color_space = color_space;
            #[cfg(not(target_os = "ios"))]
            if let Some(surface) = &self.surface {
                configure(surface, &self.gpu.device, &self.config);
            }
        }
        self.needs_redraw = true;
    }

    /// 窗口的材质在透明和不透明之间换了：换表面的透明度模式、清屏的颜色，透明时最后一步要换算，重画
    fn set_backdrop(&mut self, transparent: bool, background: Color) {
        self.transparent = transparent;
        self.background = background;
        self.renderer.set_transparent_output(transparent);
        let mode = alpha_mode(&self.caps, transparent);
        if mode != self.config.alpha_mode {
            self.config.alpha_mode = mode;
            #[cfg(not(target_os = "ios"))]
            if let Some(surface) = &self.surface {
                configure(surface, &self.gpu.device, &self.config);
            }
        }
        self.needs_redraw = true;
    }

    /// 测试开关 `AUREOLE_SIMULATE_RENDER_PANIC` 到时了：主动 panic
    fn maybe_simulate_panic(&mut self) {
        if self.simulate_panic.as_mut().is_some_and(|s| s.due(Instant::now())) {
            panic!("测试：模拟渲染线程出错（AUREOLE_SIMULATE_RENDER_PANIC）");
        }
    }

    /// 出错后在新的线程上重建 GPU 那一侧（见模块说明）：重新配置表面、重建渲染器；
    /// 图集、图片和显示列表等主线程交来完整内容（主线程重建时已经置位了 `refill`），在那之前不画。合成层的状态沿用出错前的
    fn rebuild(&mut self) {
        tracing::info!(window = %self.label, "重建渲染线程");
        self.rebuild_renderer();
    }

    /// 重新配置表面、重建渲染器，之后在等主线程交来图集和显示列表的完整内容（设备丢失、出错后的重建共用）。
    /// 保留当前扩展范围输出（HDR / 广色域）的像素格式与色彩空间，不意外回退到 SDR
    fn rebuild_renderer(&mut self) {
        // 两种恢复都会废弃旧表面上的阻塞状态，不能等待已经丢失的缩放帧。
        self.awaiting_resize_frame = false;
        self.needs_redraw = true;
        self.retry = acquire::SurfaceRetry::default();
        let Some(surface) = &self.surface else { return };
        self.caps = surface.get_capabilities(&self.gpu.adapter);
        apply_rebuild_capabilities(&mut self.config, &self.caps, self.extended, self.transparent, self.present_mode);
        configure(surface, &self.gpu.device, &self.config);
        render::keep_surface_contents_unscaled(surface);
        self.renderer = window_renderer(&self.gpu, self.config.format, self.transparent);
        self.renderer.set_headroom(self.headroom);
        self.awaiting_refill = true;
        // 计时器的查询属于旧设备；新渲染器用全局的缓存预算
        #[cfg(feature = "devtools")]
        {
            self.timing.gpu_timer = None;
            self.timing.tight_vram = false;
        }
    }

    /// 上传积压的消息里最后一份显示列表：整份的全部上传，只修补过的只传改过的几段。上传完就放手
    fn upload(&mut self, upload: Upload) {
        let (list, patch) = match upload {
            Upload::Full(list) => (list, None),
            Upload::Patch(list, quads) => (list, Some(quads)),
        };
        match patch {
            Some(quads) => self.renderer.patch_display_list(&self.gpu.device, &self.gpu.queue, &list, &quads),
            None => self.renderer.set_display_list(&self.gpu.device, &self.gpu.queue, &list),
        }
        self.animated_shaders = list.animated;
        self.needs_redraw = true;
    }

    /// 这一轮上传了（显示列表、图集、图片）却没有画出一帧时，把上传的单独提交给 GPU。
    /// wgpu 的每次上传都先放进一块新的暂存缓冲区，跟着下一次提交交给 GPU、做完才回收；窗口被挡住时主线程还在出帧（macOS、X11 上每秒一帧，
    /// Windows 最小化时每秒一帧，Wayland 上照样跟着显示器）、渲染线程照样上传，表面却一直给不出纹理、一直不提交，暂存区就一直攒（显存和内存一起涨）。
    /// 显示列表照样上传完就放手（主线程原地修补要它放手，见模块说明），不留到露出来再传
    fn submit_uploads(&mut self) {
        if self.renderer.has_unsubmitted_uploads() {
            let _submitting = DEVICE_GATE.read().unwrap_or_else(|e| e.into_inner());
            self.renderer.submit_uploads(&self.gpu.queue);
        }
    }

    /// 设备丢失后换新设备（见模块说明）：重建渲染器和计时器、重新配置表面，请主线程交来图集和显示列表的完整内容。
    /// 换不了时把原因交给主线程（说明后退出），返回 `false`
    fn recover(&mut self) -> bool {
        crate::performance::update_render_health(|h| h.device_losses += 1);
        let gpu = match self.gpu.recover(self.surface.as_ref()) {
            Ok(gpu) => gpu,
            Err(error) => return self.recovery_failed(error.to_string()),
        };
        #[cfg(target_os = "windows")]
        if self.gpu.adapter.get_info().backend == wgpu::Backend::Dx12 && self.surface.is_some() {
            // ResizeBuffers 成功也不会换队列。原表面要在新表面配置交换链之前放掉。
            match self.target.create() {
                Ok(surface) => self.surface = Some(surface),
                Err(error) => return self.recovery_failed(format!("换设备后重建窗口表面失败：{error}")),
            }
        }
        tracing::info!(window = %self.label, gpu = %gpu.info, "换用新的 GPU 设备");
        self.gpu = gpu;
        self.rebuild_renderer();
        crate::performance::update_render_health(|h| h.device_recoveries += 1);
        self.refill.store(true, Ordering::Release);
        // 主线程可能停着（画面静止时不出帧）：叫醒它，所有窗口恢复帧时钟，下一帧交来图集
        self.main.send(|| {});
        true
    }

    fn recovery_failed(&self, message: String) -> bool {
        crate::performance::update_render_health(|h| h.failures += 1);
        tracing::error!(window = %self.label, "{message}");
        if !self.main.send(move || crate::app::gpu_failed(&message)) {
            std::process::exit(1);
        }
        false
    }

    /// `work`：这一轮的工作开始的时刻（记录每帧耗时用）
    fn render(&mut self, work: Instant, input: Option<FrameInput>) {
        let handoff = self.handoff.take();
        let viewport = Viewport { width: self.config.width, height: self.config.height, scale_factor: self.scale };
        let layers = self.compositor.transforms();
        // 模糊、滤镜在渲染线程上动着的分组：按合成器此刻的值画。在准备插入点之前给：那一步离屏画一遍这一帧
        self.renderer.set_group_changes(self.compositor.group_changes());
        let time = Duration::from_secs_f64(self.compositor.animation_time().max(0.0));
        // 插入点：交给系统的先画好那一小块（做不了时退回）；收回的这一帧叠画它。改大小时不同步（见 `settle_caret`）。
        // 先定下来这一帧有没有要和呈现一起生效的交接，再决定呈现进不进系统事务：交接做不了时这一帧照常呈现，
        // 要是已经设成了进事务、又没有人提交，这一帧就丢了、画布也不还，几次以后交换链给不出画布，画面停住
        let caret = if cfg!(target_os = "macos") && handoff.is_none() { self.caret_work.take() } else { None };
        let caret = caret.and_then(|work| self.prepare_caret(work, viewport, &layers, time));
        // 改大小（macOS：`ResizeSync::Handoff`）或系统光标交接时临时打开 `presentsWithTransaction`，
        // 让这一帧随主线程的 `CATransaction` 同步生效；即便窗口处于 `PresentMode::Immediate`（`displaySyncEnabled = false`），
        // CoreAnimation 的事务提交优先级仍高于 `displaySyncEnabled`，改完大小的下一帧关掉它即可恢复立即呈现。
        let in_transaction = matches!(handoff, Some(ResizeSync::Handoff(_))) || caret.is_some();
        let Some(surface) = &self.surface else {
            self.abandon_caret(caret);
            return;
        };
        if in_transaction != self.present_in_transaction {
            self.present_in_transaction = in_transaction;
            render::set_surface_present_in_transaction(surface, self.present_in_transaction);
        }
        let acquire = Instant::now();
        #[cfg(debug_assertions)]
        if self.simulate_timeouts > 0 {
            self.simulate_timeouts -= 1;
            tracing::info!("测试：模拟表面超时");
            self.retry.failed(acquire);
            self.abandon_caret(caret);
            return;
        }
        #[cfg(not(target_os = "ios"))]
        let mut current = surface.get_current_texture();
        #[cfg(target_os = "ios")]
        let current = surface.get_current_texture();
        // 交换链过时了（Vulkan 上窗口刚改了大小）：重新配置后马上再取一次，不然这一帧丢了、要画的留到下一条消息才画
        #[cfg(not(target_os = "ios"))]
        if matches!(current, wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost) {
            configure(surface, &self.gpu.device, &self.config);
            current = surface.get_current_texture();
        }
        let surface_texture = match current {
            wgpu::CurrentSurfaceTexture::Success(texture) | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.retry.failed(Instant::now());
                self.abandon_caret(caret);
                return;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                // 设备失效了（丢失、被销毁）：轮询一次，让 wgpu 调用丢失的回调，下一轮换新设备
                let _ = self.gpu.device.poll(wgpu::PollType::Poll);
                self.retry.failed(Instant::now());
                self.abandon_caret(caret);
                return;
            }
            // 仅有一帧的静止内容也要能恢复，达到重试上限后休眠。
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                self.retry.failed(Instant::now());
                self.abandon_caret(caret);
                return;
            }
        };
        self.retry = acquire::SurfaceRetry::default();
        // 等交换链给出纹理的时间不算这一帧的工作
        let waited = acquire.elapsed();
        // 开发工具：模拟显存紧时不留分组缓存；要量 GPU 时间时带上计时器
        #[cfg(feature = "devtools")]
        let measuring = self.devtools_frame();
        #[cfg(feature = "devtools")]
        let encoding = Instant::now();
        {
            let _submitting = DEVICE_GATE.read().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "devtools")]
            let timer = if measuring { self.timing.gpu_timer.as_mut() } else { None };
            #[cfg(not(feature = "devtools"))]
            let timer = None;
            self.renderer.render(&self.gpu, &surface_texture.texture, viewport, &layers, time, self.background, timer);
        }
        if self.renderer.take_display_list_request() {
            self.handback.request_display_list();
        }
        #[cfg(feature = "devtools")]
        let (encode, presenting) = (encoding.elapsed(), Instant::now());
        // 直接在三维绘制回调中消费的输入可以晚于本帧主线程消息，甚至晚于交换链等待。
        let input = self.late_probe.as_ref().and_then(crate::InputLatency::consumed).or(input);
        let submitted = input.map(|stamp| (stamp, Instant::now()));
        match handoff {
            Some(ResizeSync::Handoff(main)) => hand_over(&main, surface_texture, self.gpu.queue.clone()),
            Some(ResizeSync::Presented(done)) => {
                present(&self.gpu.queue, surface_texture);
                // 等 GPU 画完再告诉主线程：主线程一返回系统就把新的窗口大小交给合成器，这一帧那时要能上屏
                let _ = self.gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(RESIZE_GPU_WAIT) });
                let _ = done.try_send(());
            }
            None => match caret {
                Some(caret) => self.present_with_caret(surface_texture, caret),
                None => present(&self.gpu.queue, surface_texture),
            },
        }
        if let Some((input, time)) = submitted {
            input.presented(waited, time, Instant::now());
        }
        if let Some(feedback) = &self.feedback {
            feedback.record_present(Instant::now());
        }
        #[cfg(target_os = "android")]
        {
            let (vsync, now) = (platform::frame::vsync_count(), Instant::now());
            // 同一次刷新里、隔得不到一次刷新又呈现了一帧（帧时钟停过以后的第一帧不算：那时刷新的次数没走）
            if self.last_present.is_some_and(|(last, at)| last == vsync && now - at < self.tick_interval.max(Duration::from_millis(4))) {
                platform::frame::skip_next_vsync();
            }
            self.last_present = Some((vsync, now));
        }
        crate::performance::presented();
        aureole_core::host::record_render(work.elapsed().saturating_sub(waited));
        // 性能页：这一帧渲染线程用的时间，量到的 GPU 时间（晚一两帧）；模拟慢的 GPU 时按它多等
        #[cfg(feature = "devtools")]
        {
            devtools::perf::render_frame(self.timing.window, work.elapsed().saturating_sub(waited));
            if measuring && let Some(took) = self.timing.gpu_timer.as_ref().and_then(|timer| timer.collect(&self.gpu.device)) {
                devtools::perf::gpu_frame(self.timing.window, took);
                devtools::perf::wait(devtools::perf::Lane::Gpu, took);
            }
        }
        // 开发工具在看这个窗口的帧：各段交给它，按宿主时刻和主线程的那一帧对上
        #[cfg(feature = "devtools")]
        if devtools::render::is_watched(self.timing.window) {
            let ms = |d: Duration| d.as_secs_f32() * 1000.0;
            let phases = devtools::protocol::RenderPhases {
                total: ms(work.elapsed().saturating_sub(waited)),
                upload: ms(self.timing.upload),
                composite: ms(self.timing.composite),
                encode: ms(encode),
                present: ms(presenting.elapsed()),
                groups_drawn: self.renderer.stats().groups_drawn,
                cache_hits: self.renderer.stats().cache_hits,
            };
            // 跟着主线程时是主线程那一帧的时刻；主线程卡住时是往后推的时刻（这一帧只有渲染线程画了）
            devtools::render::record(self.timing.window, self.host, phases);
        }
        self.needs_redraw = false;
        // 有分组在动、近似地用了缓存的纹理：停下以后再画一帧，按此刻的变换重画它们
        self.needs_composite = self.renderer.needs_refine();
    }
}

#[cfg(feature = "devtools")]
impl RenderThread {
    /// 每帧开始画之前：模拟显存紧时不留分组缓存（换了才设）；返回这一帧要不要量 GPU 时间（要时没有计时器就建一个）
    fn devtools_frame(&mut self) -> bool {
        let tight = devtools::perf::is_vram_tight();
        if tight != self.timing.tight_vram {
            self.timing.tight_vram = tight;
            self.renderer.set_cache_budget(tight.then_some(0));
        }
        let measuring = devtools::perf::measures_gpu();
        if measuring && self.timing.gpu_timer.is_none() {
            self.timing.gpu_timer = render::GpuTimer::new(&self.gpu.device, &self.gpu.queue);
        }
        measuring
    }
}

/// 画好的一帧交给主线程呈现，等它呈现完。主线程等不及先走了：这里呈现，自己提交系统动画事务
fn hand_over(main: &PresentHandoff, texture: wgpu::SurfaceTexture, queue: wgpu::Queue) {
    let (presented, wait) = sync_channel(0);
    match main.send(DrawnFrame { texture, queue, _presented: presented }) {
        Ok(()) => {
            let _ = wait.recv();
        }
        Err(unwanted) => {
            unwanted.0.present();
            render::flush_surface_transaction();
        }
    }
}
