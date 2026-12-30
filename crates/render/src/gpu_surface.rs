//! 零拷贝帧内 GPU 渲染通道：
//! 3D 场景与自定义 GPU 管线直接在渲染线程当帧的同一个 `wgpu::CommandEncoder` 里画进目标纹理，
//! 紧接着界面渲染通道在同一次 GPU 提交里原地采样合成，零中间复制、零复制编码器额外显存开销、
//! 天然支持圆角裁剪、阴影、透明度、浮层遮罩与无头离屏截图测试。
//!
//! - **空闲零开销**：没有任何已登记表面、或所有表面未标脏且设备未切换时，[`prepare`] 走无锁原子快路径；
//! - **线程与死锁安全**：全局登记表只在取出 `Arc<SurfaceHandle>` 时微秒级加锁，立刻释放，绝不持全局锁回调用户渲染代码；
//! - **设备丢失与尺寸自适应**：检测到 [`Gpu::id`]、物理像素尺寸或 [`SurfaceFormat`] 变化时自动重建目标纹理并通过
//!   [`GpuFrameContext::device_changed`] / [`GpuFrameContext::resized`] 通知渲染器重建附属资源（如深度缓冲或管线）。

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::external::ExternalTexture;
use crate::{Gpu, IMAGE_FLOAT_FORMAT, IMAGE_FORMAT};

/// GPU 渲染表面的目标纹理格式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SurfaceFormat {
    /// 8 位 sRGB（`Rgba8UnormSrgb`），预乘 Alpha；常规三维与自定义着色器默认选用
    #[default]
    Srgb8,
    /// 16 位线性半精度浮点（`Rgba16Float`），预乘 Alpha；支持超出 1.0 的 HDR 高光与广色域输出
    Hdr16,
}

impl SurfaceFormat {
    /// 对应的 `wgpu::TextureFormat`
    pub const fn wgpu_format(self) -> wgpu::TextureFormat {
        match self {
            Self::Srgb8 => IMAGE_FORMAT,
            Self::Hdr16 => IMAGE_FLOAT_FORMAT,
        }
    }
}

/// GPU 渲染表面的配置（纹理格式、HDR 峰值参考亮度与额外纹理用途）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuSurfaceOptions {
    /// 目标纹理格式，默认 [`SurfaceFormat::Srgb8`]
    pub format: SurfaceFormat,
    /// [`SurfaceFormat::Hdr16`] 时的峰值亮度参考（SDR 白的倍数，至少按 1.0 算），用于合成阶段色调映射
    pub hdr_peak: f32,
    /// 除框架必需的 `RENDER_ATTACHMENT | TEXTURE_BINDING` 外附加的纹理用途（例如 `COPY_SRC` 便于截图读回）
    pub extra_usages: wgpu::TextureUsages,
}

impl Default for GpuSurfaceOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuSurfaceOptions {
    /// 默认配置：8 位 sRGB、标准峰值亮度、无额外用途
    pub const fn new() -> Self {
        Self { format: SurfaceFormat::Srgb8, hdr_peak: 1.0, extra_usages: wgpu::TextureUsages::empty() }
    }

    /// 设置目标纹理格式
    pub const fn format(mut self, format: SurfaceFormat) -> Self {
        self.format = format;
        self
    }

    /// 输出预乘透明度的线性半浮点颜色。峰值以 SDR 白的倍数表示，由合成器按实际显示余量映射。
    pub const fn hdr_output(mut self, peak: f32) -> Self {
        self.format = SurfaceFormat::Hdr16;
        self.hdr_peak = peak;
        self
    }

    // 统一处理构建器、公开字段和渲染回调提供的配置。有限上限对应半浮点可表示的最大亮度。
    fn content_peak(self) -> Option<f32> {
        match self.format {
            SurfaceFormat::Srgb8 => None,
            SurfaceFormat::Hdr16 => Some(if self.hdr_peak.is_finite() { self.hdr_peak.clamp(1.0, 65504.0) } else { 1.0 }),
        }
    }

    /// 附加额外纹理用途（如 `wgpu::TextureUsages::COPY_SRC`）
    pub const fn extra_usages(mut self, usages: wgpu::TextureUsages) -> Self {
        self.extra_usages = usages;
        self
    }
}

/// 渲染线程调用 [`GpuSurfaceRenderer::render`] 时传入的当帧上下文
pub struct GpuFrameContext<'a> {
    /// 共用的 GPU 适配器
    pub adapter: &'a wgpu::Adapter,
    /// 共用的逻辑设备
    pub device: &'a wgpu::Device,
    /// 共用的命令队列
    pub queue: &'a wgpu::Queue,
    /// 当前设备编号（[`Gpu::id`]）：设备丢失重建后会变化
    pub gpu_id: u64,
    /// 渲染线程当帧的命令编码器：在此直接编码 3D 渲染/计算通道，与后续界面合成同批提交
    pub encoder: &'a mut wgpu::CommandEncoder,
    /// 本表面的目标纹理（格式为 [`Self::format`]，尺寸为 [`Self::size`]，颜色应按预乘 Alpha 输出）
    pub target: &'a wgpu::Texture,
    /// 本表面目标纹理的默认 2D 视图，可直接放入 `RenderPassColorAttachment`
    pub target_view: &'a wgpu::TextureView,
    /// 目标纹理的物理像素宽高（保证至少 `[1, 1]`）
    pub size: [u32; 2],
    /// 逻辑像素到物理像素的缩放系数
    pub scale_factor: f32,
    /// 目标纹理的实际格式
    pub format: wgpu::TextureFormat,
    /// 宿主累计时间。同一帧所有表面共用，保留宿主时钟精度
    pub time: Duration,
    /// 距本表面上一次绘制的时间增量（秒，首帧为 0）
    pub dt: f32,
    /// 本帧目标尺寸、格式或用途是否刚变化（适合据此重建深度缓冲、MSAA 纹理等）
    pub resized: bool,
    /// 本帧是否刚切换到新 GPU 设备（适合据此重建渲染管线、缓冲区与贴图）
    pub device_changed: bool,
    gpu: &'a Gpu,
    keep: &'a mut Vec<Box<dyn Any + Send>>,
}

impl GpuFrameContext<'_> {
    /// 独立提交已完成的命令缓冲。仅跨视口资源或提前回读时使用，
    /// 一般绘制直接写到 [`Self::encoder`]，与窗口合并提交。
    pub fn submit(&self, commands: wgpu::CommandBuffer) -> wgpu::SubmissionIndex {
        self.gpu.submit(commands)
    }

    /// 挂起一份需要在本次 GPU 提交执行完毕后再释放的资源（例如临时暂存缓冲或跨帧对象）
    pub fn keep_alive(&mut self, resource: impl Any + Send + 'static) {
        self.keep.push(Box::new(resource));
    }

    /// 在当前共享 GPU 设备上将 [`crate::UiTextureTarget`] 零拷贝渲染为 `Rgba8UnormSrgb` 纹理（未变更时直接复用缓存纹理）
    pub fn render_ui_texture(&self, target: &crate::UiTextureTarget) -> Option<(wgpu::Texture, u64)> {
        target.sync_gpu(self.gpu, self.time.as_secs_f32())
    }

    /// 当前 GPU 设备是否启用了硬件光线查询（`EXPERIMENTAL_RAY_QUERY`）：需要应用开启 `gpu-ray-tracing` 特性或通过 `GpuRequirements` 请求且适配器支持
    pub fn supports_ray_query(&self) -> bool {
        self.device.features().contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY)
    }

    /// 当前 GPU 设备最终启用的全部特性（等价于 `self.device.features()`）
    pub fn granted_features(&self) -> wgpu::Features {
        self.device.features()
    }

    /// 当前 GPU 设备最终生效的全部限额（等价于 `self.device.limits()`）
    pub fn granted_limits(&self) -> wgpu::Limits {
        self.device.limits()
    }
}

/// 渲染线程上的自定义 GPU 绘制器：把当帧画面直接编码到 [`GpuFrameContext::target_view`]
pub trait GpuSurfaceRenderer: Send + 'static {
    /// 界面合成前，在渲染线程决定本帧的目标格式和内容峰值。只在需要绘制时调用。
    /// `config` 为应用指定的基础配置。显式指定格式的独立离屏绘制不经过这一步。
    fn frame_config(&mut self, config: GpuSurfaceOptions) -> GpuSurfaceOptions { config }

    /// 编码本帧 GPU 命令（运行在渲染线程，或离屏截图调用线程）
    fn render(&mut self, cx: &mut GpuFrameContext<'_>);
}

impl<F> GpuSurfaceRenderer for F
where
    F: FnMut(&mut GpuFrameContext<'_>) + Send + 'static,
{
    fn render(&mut self, cx: &mut GpuFrameContext<'_>) {
        self(cx);
    }
}

struct SurfaceSlot {
    desired_size: [u32; 2],
    scale_factor: f32,
    config: GpuSurfaceOptions,
    active_device: Option<u64>,
    active_size: [u32; 2],
    active_format: Option<wgpu::TextureFormat>,
    active_extra_usages: wgpu::TextureUsages,
    active_hdr_peak: Option<f32>,
    target: Option<(wgpu::Texture, wgpu::TextureView)>,
    last_time: Option<Duration>,
    renderer: Box<dyn GpuSurfaceRenderer>,
}

struct SurfaceHandle {
    id: u32,
    dirty: AtomicBool,
    uncapped: AtomicBool,
    active_device: AtomicU64,
    slot: Mutex<SurfaceSlot>,
}

impl SurfaceHandle {
    fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
        crate::external::bump_revision();
    }

    fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }
}

struct SurfaceRegistry {
    entries: Mutex<BTreeMap<u32, Arc<SurfaceHandle>>>,
    /// 已登记的表面总数：为 0 时纯 2D 应用完全跳过
    total: AtomicUsize,
    /// 处于不限帧率连续出帧模式的表面总数：为 0 时渲染线程零锁跳过检查
    uncapped_total: AtomicUsize,
}

static SURFACES: SurfaceRegistry = SurfaceRegistry {
    entries: Mutex::new(BTreeMap::new()),
    total: AtomicUsize::new(0),
    uncapped_total: AtomicUsize::new(0),
};

fn lock_entries() -> std::sync::MutexGuard<'static, BTreeMap<u32, Arc<SurfaceHandle>>> {
    SURFACES.entries.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 一块登记在渲染器里的零拷贝 GPU 渲染表面：持有底层 [`ExternalTexture`] 编号，丢掉时自动注销并回收目标纹理
pub struct GpuSurface {
    external: ExternalTexture,
    handle: Arc<SurfaceHandle>,
}

impl fmt::Debug for GpuSurface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GpuSurface")
            .field("id", &self.handle.id)
            .field("dirty", &self.handle.dirty.load(Ordering::Relaxed))
            .finish()
    }
}

impl GpuSurface {
    /// 登记一块新的零拷贝 GPU 渲染表面；首次 [`Self::set_size`] 给出非零物理尺寸后即会在下一帧绘制
    pub fn new(config: GpuSurfaceOptions, renderer: impl GpuSurfaceRenderer) -> Self {
        let external = ExternalTexture::new();
        let id = external.id();
        let handle = Arc::new(SurfaceHandle {
            id,
            dirty: AtomicBool::new(false),
            uncapped: AtomicBool::new(false),
            active_device: AtomicU64::new(u64::MAX),
            slot: Mutex::new(SurfaceSlot {
                desired_size: [0, 0],
                scale_factor: 1.0,
                config,
                active_device: None,
                active_size: [0, 0],
                active_format: None,
                active_extra_usages: wgpu::TextureUsages::empty(),
                active_hdr_peak: None,
                target: None,
                last_time: None,
                renderer: Box::new(renderer),
            }),
        });
        {
            let mut entries = lock_entries();
            entries.insert(id, Arc::clone(&handle));
            SURFACES.total.fetch_add(1, Ordering::Release);
        }
        Self { external, handle }
    }

    /// 显示列表里引用本表面用的外部纹理编号（传给 `PaintContext::external_texture`）
    pub fn id(&self) -> u32 {
        self.external.id()
    }

    /// 更新期望的物理像素尺寸与缩放系数：仅在实际变化时标脏并通知渲染线程
    pub fn set_size(&self, size: [u32; 2], scale_factor: f32) {
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 { scale_factor } else { 1.0 };
        let mut slot = self.handle.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = slot.desired_size != size || (slot.scale_factor - scale).abs() > 1e-4;
        if !changed {
            return;
        }
        slot.desired_size = size;
        slot.scale_factor = scale;
        let non_empty = size[0] > 0 && size[1] > 0;
        drop(slot);
        if non_empty {
            self.handle.mark_dirty();
        }
    }

    /// 更新表面配置并请求重绘。格式或用途变化时重建纹理，只改变峰值时复用纹理。
    pub fn set_config(&self, config: GpuSurfaceOptions) {
        let mut slot = self.handle.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.config == config {
            return;
        }
        slot.config = config;
        let non_empty = slot.desired_size[0] > 0 && slot.desired_size[1] > 0;
        drop(slot);
        if non_empty {
            self.handle.mark_dirty();
        }
    }

    /// 标记本表面需要重绘一帧（幂等，重复调用不会重复计数）
    pub fn mark_dirty(&self) {
        self.handle.mark_dirty();
    }

    /// 当前是否正等待下一帧重绘
    pub fn is_dirty(&self) -> bool {
        self.handle.dirty.load(Ordering::Acquire)
    }

    /// 开关不限帧率连续出帧标记：仅在窗口实际运行于 `PresentMode::Immediate` 时由渲染线程生效，
    /// 允许表面绕过显示器刷新率节拍连续提交；非 `Immediate` 窗口下自动退回按刷新率驱动
    pub fn set_uncapped(&self, uncapped: bool) {
        let prev = self.handle.uncapped.swap(uncapped, Ordering::AcqRel);
        if uncapped && !prev {
            SURFACES.uncapped_total.fetch_add(1, Ordering::Release);
            self.handle.mark_dirty();
        } else if !uncapped && prev {
            SURFACES.uncapped_total.fetch_sub(1, Ordering::Release);
        }
    }

    /// 当前是否开启了不限帧率连续出帧标记
    pub fn is_uncapped(&self) -> bool {
        self.handle.uncapped.load(Ordering::Acquire)
    }
}

impl Drop for GpuSurface {
    fn drop(&mut self) {
        if self.handle.uncapped.swap(false, Ordering::AcqRel) {
            SURFACES.uncapped_total.fetch_sub(1, Ordering::Release);
        }
        {
            let mut entries = lock_entries();
            if entries.remove(&self.handle.id).is_some() {
                SURFACES.total.fetch_sub(1, Ordering::Release);
            }
        }
        // 清理未消费的脏计数，保持 pending 原子守恒
        let _ = self.handle.take_dirty();
        // 释放目标纹理引用
        if let Ok(mut slot) = self.handle.slot.lock() {
            slot.target = None;
        }
        // `self.external` 在此之后 Drop，自动从 external::REGISTRY 移除并通知渲染器释放绑定组
    }
}

/// 快速判断全局是否有任何开启了不限帧率连续出帧的 GPU 表面（无锁快路径）
#[inline]
pub(crate) fn any_uncapped() -> bool {
    SURFACES.uncapped_total.load(Ordering::Acquire) > 0
}

/// 判断给定外部纹理编号集合中是否包含至少一个开启了不限帧率连续出帧的 GPU 表面
pub(crate) fn has_uncapped(used_ids: &[u32]) -> bool {
    if !any_uncapped() || used_ids.is_empty() {
        return false;
    }
    let entries = lock_entries();
    used_ids.iter().any(|id| entries.get(id).is_some_and(|h| h.uncapped.load(Ordering::Acquire)))
}

/// 将给定外部纹理编号集合中所有处于不限帧率连续出帧状态的 GPU 表面标脏，返回是否至少标脏了一个
pub(crate) fn mark_uncapped_dirty(used_ids: &[u32]) -> bool {
    if !any_uncapped() || used_ids.is_empty() {
        return false;
    }
    let handles: Vec<Arc<SurfaceHandle>> = {
        let entries = lock_entries();
        used_ids
            .iter()
            .filter_map(|id| entries.get(id).filter(|h| h.uncapped.load(Ordering::Acquire)).cloned())
            .collect()
    };
    if handles.is_empty() {
        return false;
    }
    for handle in handles {
        handle.mark_dirty();
    }
    true
}

/// 已经准备好目标纹理、待本帧编码执行的表面项
pub(crate) struct PreparedSurface {
    handle: Arc<SurfaceHandle>,
    target: wgpu::Texture,
    target_view: wgpu::TextureView,
    size: [u32; 2],
    scale_factor: f32,
    format: wgpu::TextureFormat,
    resized: bool,
    device_changed: bool,
}

impl PreparedSurface {
    /// 这个表面对应的外部纹理编号
    pub(crate) fn id(&self) -> u32 {
        self.handle.id
    }
}

/// 渲染帧开始、[`crate::external::sync`] 之前调用：
/// 仅针对本帧显示列表实际引用的零拷贝 GPU 表面，按需创建/复用目标纹理并登记进外部纹理表。
/// 多窗口/多设备彼此完全隔离；被隐藏的表面自动跳过；空闲表面走无锁快路径。
pub(crate) fn prepare(gpu: &Gpu, used_ids: &[u32]) -> Vec<PreparedSurface> {
    if SURFACES.total.load(Ordering::Acquire) == 0 || used_ids.is_empty() {
        return Vec::new();
    }

    // 仅微秒级持有全局表锁提取本帧实际用到的句柄，随后释放全局锁，避免任何嵌套锁或跨窗口抢脏
    let handles: Vec<Arc<SurfaceHandle>> = {
        let entries = lock_entries();
        used_ids.iter().filter_map(|id| entries.get(id).cloned()).collect()
    };
    if handles.is_empty() {
        return Vec::new();
    }

    let gpu_id = gpu.id();
    let max_dim = crate::max_texture_size().max(1);
    let mut prepared = Vec::new();

    for handle in handles {
        // 无锁快路径：该表面未标脏且已在当前设备就绪，直接复用上一帧目标纹理
        if !handle.dirty.load(Ordering::Acquire) && handle.active_device.load(Ordering::Acquire) == gpu_id {
            continue;
        }
        let was_dirty = handle.take_dirty();
        let mut slot = handle.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let [raw_w, raw_h] = slot.desired_size;
        if raw_w == 0 || raw_h == 0 {
            continue;
        }
        let size = [raw_w.min(max_dim), raw_h.min(max_dim)];
        let base = slot.config;
        let config = slot.renderer.frame_config(base);
        let format = config.format.wgpu_format();
        let extra = config.extra_usages;
        let hdr_peak = config.content_peak();

        let device_changed = slot.active_device != Some(gpu_id);
        let size_changed = slot.active_size != size;
        let format_changed = slot.active_format != Some(format) || slot.active_extra_usages != extra;
        let peak_changed = slot.active_hdr_peak != hdr_peak;
        let needs_recreate = slot.target.is_none() || device_changed || size_changed || format_changed;

        if !was_dirty && !needs_recreate && !peak_changed {
            handle.active_device.store(gpu_id, Ordering::Release);
            continue;
        }

        if needs_recreate {
            let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("aureole gpu_surface"),
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | extra,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            crate::external::set_for_id(handle.id, gpu, texture.clone(), hdr_peak.map_or(crate::external::Colors::Srgb8, |peak| crate::external::Colors::Float16 { peak }));
            slot.active_device = Some(gpu_id);
            slot.active_size = size;
            slot.active_format = Some(format);
            slot.active_extra_usages = extra;
            slot.active_hdr_peak = hdr_peak;
            slot.target = Some((texture, view));
        } else if peak_changed {
            // 峰值只影响合成绑定，不重新分配整张纹理，也不触发尺寸变化。
            if let Some((texture, _)) = &slot.target {
                crate::external::set_for_id(handle.id, gpu, texture.clone(), hdr_peak.map_or(crate::external::Colors::Srgb8, |peak| crate::external::Colors::Float16 { peak }));
            }
            slot.active_hdr_peak = hdr_peak;
        } else {
            crate::external::changed_for_id(handle.id);
        }
        handle.active_device.store(gpu_id, Ordering::Release);

        if let Some((target, target_view)) = slot.target.as_ref() {
            prepared.push(PreparedSurface {
                handle: Arc::clone(&handle),
                target: target.clone(),
                target_view: target_view.clone(),
                size,
                scale_factor: slot.scale_factor,
                format,
                resized: size_changed || format_changed,
                device_changed,
            });
        }
    }

    prepared
}

/// 在渲染线程当帧的 `commands` 里依次编码所有已准备好的 GPU 表面绘制通道；
/// 返回需要等到本次 GPU 提交完成后再释放的资源列表（交给 [`crate::external::release_after`]）。
pub(crate) fn encode(gpu: &Gpu, commands: &mut wgpu::CommandEncoder, prepared: Vec<PreparedSurface>, time: Duration) -> Vec<Box<dyn Any + Send>> {
    if prepared.is_empty() {
        return Vec::new();
    }
    let mut keep = Vec::new();
    for item in prepared {
        let mut slot = item.handle.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let dt = slot.last_time.map_or(0.0, |prev| time.saturating_sub(prev).as_secs_f32());
        slot.last_time = Some(time);
        let mut cx = GpuFrameContext {
            adapter: &gpu.adapter,
            device: &gpu.device,
            queue: &gpu.queue,
            gpu_id: gpu.id(),
            encoder: commands,
            target: &item.target,
            target_view: &item.target_view,
            size: item.size,
            scale_factor: item.scale_factor,
            format: item.format,
            time,
            dt,
            resized: item.resized,
            device_changed: item.device_changed,
            gpu,
            keep: &mut keep,
        };
        slot.renderer.render(&mut cx);
    }
    keep
}

/// 同步离屏绘制的 CPU 墙钟分段。等待包括未完成的 GPU 工作、驱动回调与主机调度。
/// GPU 通道时间与这些区间会重叠，不能相加。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OffscreenTimings {
    /// 获取目标、准备并编码渲染命令。
    pub encode: Duration,
    /// 结束命令编码并提交队列。
    pub submit: Duration,
    /// 等待这次提交完成，包括同步执行的映射回调。
    pub wait: Duration,
}

/// 不进窗口画一个 GPU 表面渲染器：在调用线程上用给定的设备画一帧、读回像素（缩略图、导出图片、命令行或服务端出图）。
/// 目标纹理和渲染器跨帧留着（尺寸和设备没变时复用），连续出很多帧不用每帧重建。
/// 会等 GPU 画完再返回：在主线程上画大图会卡住界面，放到别的线程上画
pub struct OffscreenSurface<R> {
    renderer: R,
    target: Option<OffscreenTarget>,
    last_time: Option<Duration>,
}

struct OffscreenTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    gpu_id: u64,
    size: [u32; 2],
    scale_factor: f32,
}

impl<R> fmt::Debug for OffscreenSurface<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OffscreenSurface").field("size", &self.target.as_ref().map(|t| t.size)).finish()
    }
}

impl<R: GpuSurfaceRenderer> OffscreenSurface<R> {
    /// 包一个渲染器（第一次 [`Self::render`] 时才建目标纹理）
    pub fn new(renderer: R) -> Self {
        Self { renderer, target: None, last_time: None }
    }

    /// 里面的渲染器
    pub fn renderer(&self) -> &R {
        &self.renderer
    }

    /// 里面的渲染器（改它的设置）
    pub fn renderer_mut(&mut self) -> &mut R {
        &mut self.renderer
    }

    /// 拿回渲染器
    pub fn into_renderer(self) -> R {
        self.renderer
    }

    /// 只编码并提交一帧（不读回像素），配合 [`Self::read_back`] 可在读回前连续推进多帧（例如路径追踪渐进累积）。
    /// 每次提交后会等这一帧在 GPU 上跑完，避免连续多批提交把队列堆满，同时保证临时资源安全释放
    pub fn render_frame(&mut self, gpu: &Gpu, size: [u32; 2], scale_factor: f32, time: f32) -> Result<(), String> {
        self.render_frame_in(gpu, size, scale_factor, time, SurfaceFormat::Srgb8)
    }

    /// 按指定格式绘制并等待完成。线性半浮点目标可用 [`Self::read_back_hdr`] 读回。
    pub fn render_frame_in(&mut self, gpu: &Gpu, size: [u32; 2], scale_factor: f32, time: f32, format: SurfaceFormat) -> Result<(), String> {
        self.draw(gpu, size, scale_factor, time, format, None)
    }

    /// 与 [`Self::render_frame_in`] 相同，另外测量编码、提交与等待。常规入口不读取分段时钟。
    pub fn render_frame_profiled(
        &mut self, gpu: &Gpu, size: [u32; 2], scale_factor: f32, time: f32, format: SurfaceFormat,
    ) -> Result<OffscreenTimings, String> {
        let mut timings = OffscreenTimings::default();
        self.draw(gpu, size, scale_factor, time, format, Some(&mut timings))?;
        Ok(timings)
    }

    fn draw(
        &mut self, gpu: &Gpu, size: [u32; 2], scale_factor: f32, time: f32, format: SurfaceFormat,
        timings: Option<&mut OffscreenTimings>,
    ) -> Result<(), String> {
        let start = timings.is_some().then(std::time::Instant::now);
        let format = format.wgpu_format();
        let size = size.map(|v| v.max(1));
        let max = gpu.device.limits().max_texture_dimension_2d;
        if size[0] > max || size[1] > max {
            return Err(format!("{} × {} 超过了这块 GPU 能画的最大边长 {max}", size[0], size[1]));
        }
        let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 { scale_factor } else { 1.0 };
        let time = Duration::try_from_secs_f32(time).map_err(|_| "离屏时间必须是有限的非负秒数")?;
        let previous = self.target.take();
        let device_changed = previous.as_ref().is_none_or(|t| t.gpu_id != gpu.id());
        let target = match previous {
            Some(t) if !device_changed && t.size == size && t.texture.format() == format => t,
            _ => {
                let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("aureole offscreen gpu_surface"),
                    size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                OffscreenTarget { texture, view, gpu_id: gpu.id(), size: [0, 0], scale_factor }
            }
        };
        let resized = target.size != size;
        let target = OffscreenTarget { size, scale_factor, ..target };
        let dt = self.last_time.map_or(0.0, |prev| time.saturating_sub(prev).as_secs_f32());
        self.last_time = Some(time);

        let mut keep = Vec::new();
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("aureole offscreen gpu_surface") });
        let mut cx = GpuFrameContext {
            adapter: &gpu.adapter,
            device: &gpu.device,
            queue: &gpu.queue,
            gpu_id: gpu.id(),
            encoder: &mut encoder,
            target: &target.texture,
            target_view: &target.view,
            size,
            scale_factor,
            format,
            time,
            dt,
            resized,
            device_changed,
            gpu,
            keep: &mut keep,
        };
        self.renderer.render(&mut cx);
        let encoded = start.map(|_| std::time::Instant::now());
        let done = gpu.submit(encoder.finish());
        let submitted = start.map(|_| std::time::Instant::now());
        gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(done), timeout: None })
            .map_err(|e| format!("等待离屏绘制完成失败：{e}"))?;
        if let (Some(out), Some(start), Some(encoded), Some(submitted)) = (timings, start, encoded, submitted) {
            out.encode = encoded - start;
            out.submit = submitted - encoded;
            out.wait = submitted.elapsed();
        }
        // 已经等这次提交跑完，渲染器交来的临时资源这时可以安全放掉
        drop(keep);
        self.target = Some(target);
        Ok(())
    }

    /// 读回最近一次 [`Self::render_frame`] 画出的像素（RGBA8、sRGB、直通 alpha）
    pub fn read_back(&self, gpu: &Gpu) -> Result<Vec<u8>, String> {
        let mut pixels = self.read_pixels(gpu, SurfaceFormat::Srgb8)?;
        unpremultiply_srgb(&mut pixels);
        Ok(pixels)
    }

    /// 从半浮点目标读取线性扩展 sRGB、直通 alpha 的 RGBA 分量，保留超白和负值。
    pub fn read_back_hdr(&self, gpu: &Gpu) -> Result<Vec<f32>, String> {
        let bytes = self.read_pixels(gpu, SurfaceFormat::Hdr16)?;
        let mut pixels = Vec::with_capacity(bytes.len() / 2);
        for pixel in bytes.as_chunks::<8>().0 {
            let component = |i: usize| half::f16::from_bits(u16::from_ne_bytes([pixel[i], pixel[i + 1]])).to_f32();
            let alpha = component(6);
            if alpha > 0.0 {
                pixels.extend([component(0) / alpha, component(2) / alpha, component(4) / alpha, alpha]);
            } else {
                pixels.extend([0.0; 4]);
            }
        }
        Ok(pixels)
    }

    fn read_pixels(&self, gpu: &Gpu, format: SurfaceFormat) -> Result<Vec<u8>, String> {
        let target = self.target.as_ref().ok_or_else(|| "还没有画过任何一帧".to_owned())?;
        if target.gpu_id != gpu.id() || target.texture.format() != format.wgpu_format() {
            return Err("离屏读回必须与绘制时的设备和目标格式一致".into());
        }
        let viewport = crate::Viewport { width: target.size[0], height: target.size[1], scale_factor: target.scale_factor };
        crate::offscreen::read_pixels(gpu, &target.texture, viewport).map_err(|(error, _)| error)
    }

    /// 画一帧、读回像素：RGBA8、sRGB、直通（未预乘）alpha，从左上角一行一行紧密排列。
    ///
    /// `size` 是物理像素（至少 1×1），`scale_factor` 是逻辑像素到物理像素的倍数（渲染器里按逻辑像素算的东西跟着它放大），
    /// `time` 是秒（渲染器按两次之间的差推进动画；第一帧的差是 0）。
    /// 尺寸超过这块 GPU 的上限、读回失败（设备丢了）时返回原因
    pub fn render(&mut self, gpu: &Gpu, size: [u32; 2], scale_factor: f32, time: f32) -> Result<Vec<u8>, String> {
        self.render_frame(gpu, size, scale_factor, time)?;
        self.read_back(gpu)
    }
}

/// 预乘 alpha 的 sRGB 像素改成直通 alpha。在线性空间里除（目标纹理存的是"线性颜色乘 alpha"再编码），半透明的边缘颜色才对
fn unpremultiply_srgb(pixels: &mut [u8]) {
    for px in pixels.as_chunks_mut::<4>().0 {
        match px[3] {
            0 => *px = [0; 4],
            255 => {}
            a => {
                let inv = 255.0 / f32::from(a);
                for c in &mut px[..3] {
                    let linear = crate::decode_srgb(f32::from(*c) / 255.0) * inv;
                    *c = (crate::encode_srgb(linear.clamp(0.0, 1.0)) * 255.0 + 0.5) as u8;
                }
            }
        }
    }
}
