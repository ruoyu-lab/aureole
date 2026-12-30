//! 帧渲染器：把显示列表画到目标纹理上。
//!
//! 一帧分两段：先规划（`plan.rs`，纯函数）决定哪些分组离屏、哪些用缓存、每个目标画哪几段、每段用哪种管线变体，
//! 再由编码器（`encoder.rs`）照着计划写命令。这里管的是两段之间的东西：GPU 上的资源（管线、绑定、图集、缓冲区、
//! 纹理池、图片纹理），换显示列表时的上传和整理，以及每帧的提交和统计。
//!
//! 没有分组和特效时，整帧就是一次实例化 draw call。分组（分组透明度、模糊、滤镜、遮罩、混合模式）先由内向外
//! 画进离屏纹理，再作为一个图元合成；内容没变的分组直接用上一次画好的纹理（见 `cache.rs`）。
//! 背景模糊、混合模式要读取已经画好的内容，在那里断开渲染通道，拷出背后的区域再接着画（共用内存的设备上画一遍，`copy_pass.rs`）。
//! 离屏纹理来自纹理池，跨帧复用。
//! 小图片在图片图集里，和其他图元同一次 draw call；大图片各有纹理，画到它时换一次绑定。
//! 字形、路径的图集和图片经队列上传；共用内存的设备上改成直接写、再用渲染通道画进去（`texture_writer.rs`）。

use std::collections::HashSet;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bytemuck::Zeroable;

use crate::cache::{Cache, DEFAULT_CACHE_BUDGET};
use crate::dirty::{DirtyTracker, FrameDirty};
use crate::encoder::{BlurParams, Encoder, Frame, Globals};
use crate::image::Images;
use crate::memory::{self, GpuMemory, Kind, Ledger, Tracked};
use crate::partial_pass::{BaseKey, BaseTexture, PartialPass};
use crate::pipeline::{self, Pipelines, Sources};
use crate::plan::{FrameInfo, ListInfo, PartialInput, PartialMode, PartialPlan, PartialPolicy, RenderPlan, Variants};
use crate::pool::{Pool, PoolLayouts, Target};
use crate::texture_writer::TextureWriter;
use crate::uploads::{BindInputs, Current, FrameData, FrameSizes, Uploads};
use crate::{AtlasKind, AtlasUpdate, Clip, Color, DisplayList, Gpu, GpuTimer, GroupChange, LayerTransform, Quad, Viewport};

/// 一帧的绘制统计（[`Renderer::stats`]）：测试和性能分析用
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct RenderStats {
    /// 渲染通道数（含模糊的通道）
    pub passes: u32,
    /// 绘制调用数
    pub draws: u32,
    /// 画进离屏纹理的分组（重画了内容或遮罩的）
    pub groups_drawn: u32,
    /// 直接用缓存的纹理合成的分组
    pub cache_hits: u32,
    /// 其中分组在动、按此刻的变换近似贴上去的（停下以后重画一次）
    pub cache_approximations: u32,
    /// 这一帧被赶出缓存的分组（超出预算、很久没用）
    pub cache_evictions: u32,
    /// 缓存里的分组数
    pub cache_entries: u32,
    /// 缓存的纹理占用的字节数（和 [`Renderer::gpu_memory`] 的 `cache` 一样）
    pub cache_bytes: u64,
    /// 这一帧走了局部重画（贴底图并只在活动区里重画）
    pub partial_redraw: bool,
    /// 局部重画时活动区的物理像素范围 `[x, y, 宽, 高]`；整窗重画时是 `[0; 4]`
    pub active_rect: [u32; 4],
}

/// 所有渲染器的分组缓存加在一起的统计（[`cache_stats`]）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CacheStats {
    /// 累计：直接用缓存合成的次数
    pub hits: u64,
    /// 累计：画进离屏纹理的次数（没有缓存、内容变了、停下后重画）
    pub draws: u64,
    /// 此刻缓存里的分组数
    pub entries: u64,
    /// 此刻缓存的纹理占用的字节数
    pub bytes: u64,
}

static TOTAL_HITS: AtomicU64 = AtomicU64::new(0);
static TOTAL_DRAWN: AtomicU64 = AtomicU64::new(0);
static TOTAL_ENTRIES: AtomicU64 = AtomicU64::new(0);
static TOTAL_BYTES: AtomicU64 = AtomicU64::new(0);
static BUDGET: AtomicU64 = AtomicU64::new(DEFAULT_CACHE_BUDGET);

/// 分组缓存和离屏纹理池里的纹理空闲（没有画、没有合成）这么久就释放，归还显存。
/// 按最近用到的时刻算，不按帧数：帧率不同、画面静止不出帧时都一样
pub const IDLE_RELEASE: Duration = Duration::from_secs(2);

/// 所有窗口的分组缓存的统计
pub fn cache_stats() -> CacheStats {
    CacheStats {
        hits: TOTAL_HITS.load(Ordering::Relaxed),
        draws: TOTAL_DRAWN.load(Ordering::Relaxed),
        entries: TOTAL_ENTRIES.load(Ordering::Relaxed),
        bytes: TOTAL_BYTES.load(Ordering::Relaxed),
    }
}

/// 每个渲染器（窗口）的分组缓存最多占多少字节的纹理，移动端默认 32 MiB，桌面默认 64 MiB，0 表示不缓存
pub fn set_cache_budget(bytes: u64) {
    BUDGET.store(bytes, Ordering::Relaxed);
}

/// 渲染器在 GPU 上的资源：管线、绑定、图集、缓冲区、纹理池、图片纹理。编码器借用它们写命令
pub(crate) struct Resources {
    pub pipelines: Pipelines,
    layout: wgpu::BindGroupLayout,
    effect_layout: wgpu::BindGroupLayout,
    /// 带滤镜、遮罩、混合模式的分组合成：内容和遮罩两张纹理
    composite_layout: wgpu::BindGroupLayout,
    placeholder: wgpu::TextureView,
    pub no_effect: wgpu::BindGroup,
    sampler: wgpu::Sampler,
    mask_atlas: Tracked<wgpu::Texture>,
    color_atlas: Tracked<wgpu::Texture>,
    path_atlas: Tracked<wgpu::Texture>,
    /// 显示列表、每帧的数据怎么交给 GPU：经队列，或者共用内存的设备上直接写（`uploads.rs`）
    uploads: Uploads,
    /// 这一帧编码时用的绑定组、图元、额外的图元（每帧开始时由 `uploads` 给）
    current: Option<Current>,
    /// 共用内存的设备上字形、路径、图片的像素直接写、经渲染通道画进纹理（`texture_writer.rs`）；经队列时没有
    texture_writer: Option<TextureWriter>,
    /// 共用内存的设备上拷出背后的内容用的渲染通道（`copy_pass.rs`），第一次用到时建
    copy_pass: Option<crate::copy_pass::CopyPass>,
    blur_layout: wgpu::BindGroupLayout,
    /// 显存的账：分配的纹理和缓冲区
    ledger: Arc<Ledger>,
    pub pool: Pool,
    /// 图片图集和大图纹理（第 2 组绑定）
    pub images: Images,
    /// 窗口透明时最后一步的管线：第一次用到时建
    transparent: Option<crate::transparent::TransparentOutput>,
    /// 局部重画贴回底图与活动区清屏用的管线：第一次用到时建
    partial_pass: Option<PartialPass>,
}

impl Resources {
    /// 窗口透明时最后一步的管线（换了目标格式时重建）
    pub fn transparent_output(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> &crate::transparent::TransparentOutput {
        self.transparent.take_if(|output| output.format() != format);
        self.transparent.get_or_insert_with(|| crate::transparent::TransparentOutput::new(device, format))
    }

    /// 局部重画用的 `(贴回底图管线, 活动区清屏管线)`（按目标格式延迟创建）
    pub fn partial_pipelines(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> (wgpu::RenderPipeline, wgpu::RenderPipeline) {
        let pass = self.partial_pass.get_or_insert_with(|| PartialPass::new(device, &self.layout, &self.effect_layout));
        (pass.blit(device, format).clone(), pass.clear(device, format).clone())
    }

    /// 按当前目标格式与大小新建一张局部重画底图纹理（显存记入 `GpuMemory::offscreen`）
    pub fn base_texture(&self, device: &wgpu::Device, key: BaseKey, now: Instant) -> BaseTexture {
        BaseTexture::new(device, &self.ledger, &self.effect_layout, key, self.uploads.is_direct(), now)
    }

    fn new(device: &wgpu::Device, gpu: Option<&crate::Gpu>, direct: bool) -> Self {
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let storage_entry = |binding, visibility| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let uniform_entry = |binding, visibility, size: usize| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: wgpu::BufferSize::new(size as u64),
            },
            count: None,
        };
        let sampler_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let vertex_fragment = wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("quad"),
            entries: &[
                uniform_entry(0, vertex_fragment, size_of::<Globals>()),
                texture_entry(1),
                texture_entry(2),
                sampler_entry(3),
                storage_entry(4, vertex_fragment),
                storage_entry(5, wgpu::ShaderStages::FRAGMENT),
                texture_entry(6),
                storage_entry(7, vertex_fragment),
                storage_entry(8, wgpu::ShaderStages::FRAGMENT),
            ],
        });
        let effect_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("quad effect"),
            entries: &[texture_entry(0)],
        });
        let ledger = memory::ledger();
        let images = Images::new(device, &ledger, direct);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("quad"),
            bind_group_layouts: &[Some(&layout), Some(&effect_layout), Some(images.layout())],
            immediate_size: 0,
        });
        let composite_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("composite"),
            entries: &[texture_entry(0), texture_entry(1)],
        });
        let composite_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("composite"),
            bind_group_layouts: &[Some(&layout), Some(&composite_layout), Some(images.layout()), Some(&effect_layout)],
            immediate_size: 0,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear clamp"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let blur_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blur"),
            entries: &[texture_entry(0), sampler_entry(1), uniform_entry(2, wgpu::ShaderStages::FRAGMENT, size_of::<BlurParams>())],
        });
        let sources = Sources {
            modules: gpu.map(|g| g.modules.clone()).unwrap_or_default(),
            quad_layout: pipeline_layout,
            composite_layout: composite_pipeline_layout,
            blur_layout: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("blur"),
                bind_group_layouts: &[Some(&blur_layout)],
                immediate_size: 0,
            }),
            disk: gpu.and_then(|g| g.disk.clone()),
        };

        // 收到图集的 Reset 之前先用 1x1 的占位纹理
        let mask_atlas = atlas_texture(device, &ledger, AtlasKind::Mask, 1, direct);
        let color_atlas = atlas_texture(device, &ledger, AtlasKind::Color, 1, direct);
        let path_atlas = atlas_texture(device, &ledger, AtlasKind::Path, 1, direct);
        let placeholder = create_texture(device, &ledger, "no effect", wgpu::TextureFormat::Rgba8Unorm, 1, direct).create_view(&Default::default());
        let no_effect = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("no effect"),
            layout: &effect_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&placeholder) }],
        });
        let pipelines = Pipelines::new(sources);
        Self {
            pipelines,
            layout,
            effect_layout,
            composite_layout,
            placeholder,
            no_effect,
            sampler,
            mask_atlas,
            color_atlas,
            path_atlas,
            uploads: Uploads::new(device, &ledger, direct),
            current: None,
            texture_writer: direct.then(|| TextureWriter::new(device, &ledger)),
            copy_pass: None,
            blur_layout,
            pool: Pool::new(ledger.clone()),
            images,
            transparent: None,
            partial_pass: None,
            ledger,
        }
    }

    /// 图集换了：绑定组下一帧重建
    fn rebind(&mut self) {
        self.uploads.invalidate_binds();
    }

    /// 这一帧编码时用的绑定组、图元、额外的图元（每帧开始时给，编码时用）
    pub fn current(&self) -> &Current {
        self.current.as_ref().expect("一帧开始前就要编码")
    }

    /// 模糊着色器采样 `source` 用的绑定组：经队列时是纹理池里那一块自己的，直接写时按这一帧的模糊参数现建
    pub fn blur_bind(&self, device: &wgpu::Device, source: &Target) -> wgpu::BindGroup {
        if let Some(bind) = &source.blur {
            return bind.clone();
        }
        let params = self.current().blur.as_ref().expect("直接写时每帧有自己的模糊参数");
        crate::pool::blur_bind_group(device, &self.blur_layout, &self.sampler, &source.view, params)
    }

    /// 字形、路径的图集
    fn atlas(&self, kind: AtlasKind) -> &wgpu::Texture {
        match kind {
            AtlasKind::Mask => &self.mask_atlas,
            AtlasKind::Color => &self.color_atlas,
            AtlasKind::Path => &self.path_atlas,
        }
    }

    /// 拷出背后内容用的渲染通道：只有共用内存的设备上有（经队列时用拷贝命令）
    pub fn copy_pass(&mut self, device: &wgpu::Device) -> Option<&mut crate::copy_pass::CopyPass> {
        self.copy_pass_slot().map(|slot| slot.get_or_insert_with(|| crate::copy_pass::CopyPass::new(device)))
    }

    /// 同上，还没建时不建：用不用得上由调用的地方决定（外部纹理没有要搬的内容时不建）
    pub fn copy_pass_slot(&mut self) -> Option<&mut Option<crate::copy_pass::CopyPass>> {
        self.uploads.is_direct().then_some(&mut self.copy_pass)
    }

    /// 从纹理池借一块至少 `width` x `height` 的纹理
    pub fn acquire(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat, width: u32, height: u32) -> Target {
        let layouts = PoolLayouts {
            effect: &self.effect_layout,
            blur: &self.blur_layout,
            sampler: &self.sampler,
            blur_params: self.uploads.pool_blur_params(),
            raw_views: self.uploads.is_direct(),
        };
        self.pool.acquire(device, &layouts, format, width, height)
    }

    /// 合成带滤镜、遮罩、混合模式的分组用的绑定：内容和遮罩（没有遮罩时用占位）
    pub fn composite_bind(&self, device: &wgpu::Device, content: &Target, mask: Option<&Target>) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("composite"),
            layout: &self.composite_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&content.view) },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(mask.map_or(&self.placeholder, |m| &m.view)),
                },
            ],
        })
    }
}

/// 每帧和上传复用的工作缓冲区：跨帧保留容量，避免每帧新建工作 `Vec` 和无条件克隆 `layers` / `clips`
#[derive(Default)]
struct FrameScratch {
    globals: Vec<u8>,
    extras: Vec<Quad>,
    blur: Vec<u8>,
    layers: Vec<LayerTransform>,
    clips: Vec<Clip>,
}

/// 把 [`DisplayList`] 画到目标纹理上
pub struct Renderer {
    res: Resources,
    submission: crate::submission::Submission,
    list: ListInfo,
    /// 分组画好的纹理，跨帧复用
    cache: Cache,
    /// 只给这个渲染器的缓存预算（测试用）；`None` 用全局的（[`set_cache_budget`]）
    budget: Option<u64>,
    /// 上一帧有分组按近似的变换用了缓存：停下以后要再画一帧
    refine: bool,
    stats: RenderStats,
    /// 报给全局统计的缓存大小（换算成增减）
    reported: (u64, u64),
    /// 扩展范围的目标上显示器此刻的余量，见 [`Renderer::set_headroom`]
    headroom: f32,
    /// 上一帧分组纹理合成时的实际输出。8 位目标为 None，扩展目标为当时的显示余量。
    cached_output: Option<f32>,
    /// 管线变体怎么选（测试里换成整页选，和按区间选对照）
    variants: Variants,
    /// 最终渲染目标（窗口表面）的格式
    format: wgpu::TextureFormat,
    /// 窗口透明，见 [`Renderer::set_transparent_output`]
    transparent: bool,
    /// 外部纹理的登记表上次对到哪（`external.rs`）
    external: crate::external::Seen,
    /// 上传了还没随一帧提交的数据（显示列表、图集、图片），见 [`Renderer::submit_uploads`]
    unsubmitted: bool,
    /// 下一帧画完根以后在最终目标上叠画的图元（见 [`Renderer::set_overlay`]）
    overlay: Option<(Quad, scene::ShaderFeatures)>,
    /// 模糊、滤镜在渲染线程上动着的分组（[`Renderer::set_group_changes`]）
    changes: Vec<GroupChange>,
    /// 跨帧复用的编码/上传工作缓冲
    scratch: FrameScratch,
    /// 局部重画开关（窗口默认自动开启，离屏渲染与测试默认关闭）
    partial_mode: PartialMode,
    /// 局部重画的滞回与热身状态机
    partial_policy: PartialPolicy,
    /// 两帧之间的变化计算与代价估算
    dirty: DirtyTracker,
    /// 局部重画留存的整窗底图纹理（空闲满 `IDLE_RELEASE` 或内存紧张时归还）
    base: Option<BaseTexture>,
    /// 测试用：覆盖目标的 `COPY_SRC` 判定（模拟不能拷贝的窗口表面）
    copyable_override: Option<bool>,
}

/// 环境变量 `AUREOLE_PARTIAL_REDRAW=0` 关掉局部重画（对照、排查用）
fn partial_redraw_env() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("AUREOLE_PARTIAL_REDRAW").map_or(true, |v| v != "0"))
}

impl Renderer {
    /// `format` 是最终渲染目标（窗口表面）的格式。只编译着色器模块、建绑定和缓冲区，一条管线都不编译：
    /// 第一帧用到哪条编哪条
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        Self::build(device, format, None, crate::uploads::direct_writes(device))
    }

    /// 和 [`Renderer::new`] 一样，但显示列表、每帧的数据总是经队列上传（`queue.write_buffer`），共用内存的设备上也不直接写。
    /// 测试、对照用
    #[doc(hidden)]
    pub fn queued(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        Self::build(device, format, None, false)
    }

    /// 显示列表、每帧的数据是直接写进 GPU 读的缓冲区的（共用内存的设备，见 `uploads.rs`）
    #[doc(hidden)]
    pub fn writes_directly(&self) -> bool {
        self.res.uploads.is_direct()
    }

    /// 和 [`Renderer::new`] 一样，编译管线时用这个设备的管线缓存（设了目录、后端支持时，见
    /// [`crate::set_pipeline_cache_dir`]）。窗口的渲染器用它：下次启动不用从头编译
    pub fn from_gpu(gpu: &crate::Gpu, format: wgpu::TextureFormat) -> Self {
        Self::build(&gpu.device, format, Some(gpu), crate::uploads::direct_writes(&gpu.device))
    }

    fn build(device: &wgpu::Device, format: wgpu::TextureFormat, gpu: Option<&crate::Gpu>, direct: bool) -> Self {
        Self {
            res: Resources::new(device, gpu, direct),
            submission: gpu.map_or_else(|| crate::submission::Submission::new(device), crate::submission::Submission::for_gpu),
            list: ListInfo::default(),
            cache: Cache::default(),
            budget: None,
            refine: false,
            stats: RenderStats::default(),
            reported: (0, 0),
            headroom: 1.0,
            cached_output: None,
            variants: Variants::default(),
            format,
            transparent: false,
            external: crate::external::Seen::default(),
            unsubmitted: false,
            overlay: None,
            changes: Vec::new(),
            scratch: FrameScratch::default(),
            partial_mode: PartialMode::Off,
            partial_policy: PartialPolicy::default(),
            dirty: DirtyTracker::default(),
            base: None,
            copyable_override: None,
        }
    }

    /// 开关局部重画（画面重、变化小时保留一张底图，只在活动区里重画）：窗口的渲染器默认打开，
    /// 离屏渲染与测试默认关闭。设环境变量 `AUREOLE_PARTIAL_REDRAW=0` 时不启用，方便对照排查
    #[doc(hidden)]
    pub fn set_partial_redraw(&mut self, enabled: bool) {
        let mode = if enabled && partial_redraw_env() { PartialMode::Auto } else { PartialMode::Off };
        self.set_partial_mode(mode);
    }

    /// 强制启用局部重画（跳过代价估算与连续帧热身，忽略环境变量）：对照测试用
    #[doc(hidden)]
    pub fn force_partial_redraw(&mut self, forced: bool) {
        self.set_partial_mode(if forced { PartialMode::Force } else { PartialMode::Off });
    }

    /// 覆盖目标是否可拷贝的判断（`Some(false)` 可在可回读的离屏目标上测窗口表面不能拷贝的路径）：测试用
    #[doc(hidden)]
    pub fn set_copyable_override(&mut self, copyable: Option<bool>) {
        self.copyable_override = copyable;
    }

    /// 局部重画因连续大变丢弃列表副本后、连着几帧未收到新列表也没收到修补（例如只剩合成层动画在动），
    /// 且画面代价值得时返回 `true`，提示调用方经 [`Renderer::supply_display_list`] 补给此刻的显示列表
    pub fn needs_display_list(&self) -> bool {
        if self.partial_mode == PartialMode::Off || self.transparent || self.list.count == 0 {
            return false;
        }
        let Some(area) = self.dirty.last_screen_logical_area() else {
            return false;
        };
        self.dirty.needs_display_list(area)
    }

    /// 同 [`Renderer::needs_display_list`]，并记下已发过请求，补给到达或收到新列表前不再重复返回 `true`（渲染线程用）
    #[doc(hidden)]
    pub fn take_display_list_request(&mut self) -> bool {
        if self.partial_mode == PartialMode::Off || self.transparent || self.list.count == 0 {
            return false;
        }
        let Some(area) = self.dirty.last_screen_logical_area() else {
            return false;
        };
        self.dirty.take_display_list_request(area)
    }

    /// 响应 [`Renderer::needs_display_list`]，把此刻未变化的 [`DisplayList`] 交给渲染器重建局部重画的历史副本。
    /// 不重新上传 GPU、不保留 `Arc`；若补给到达前列表已更新、内容对不上或无需补给则忽略并返回 `false`
    pub fn supply_display_list(&mut self, list: &DisplayList) -> bool {
        if self.partial_mode == PartialMode::Off || self.transparent || self.list.count == 0 {
            return false;
        }
        if list.quads.len() as u32 != self.list.count
            || list.groups != self.list.groups
            || list.quad_effects != self.list.quad_effects
            || list.shaders != self.list.shaders
        {
            return false;
        }
        self.dirty.supply_display_list(list, true, self.partial_mode == PartialMode::Auto)
    }

    fn set_partial_mode(&mut self, mode: PartialMode) {
        if self.partial_mode == mode {
            return;
        }
        self.partial_mode = mode;
        self.invalidate_base();
        self.dirty.reset_for_mode(mode == PartialMode::Off);
    }

    fn invalidate_base(&mut self) {
        self.base = None;
        self.partial_policy.reset();
    }

    /// 窗口透明（透出系统的窗口材质）：根先画进一张中间纹理，最后换算成系统合成要的样子写进目标。
    /// 系统把 8 位表面的像素当作"sRGB 编码的值，按编码后的值预乘"，渲染器画出来的是线性的值预乘，直接交出去半透明的地方会亮很多。
    /// 不透明的窗口不开：没有中间纹理、没有多的通道。见 `shaders/transparent.wgsl`
    pub fn set_transparent_output(&mut self, transparent: bool) {
        self.transparent = transparent;
    }

    /// 窗口确定目标格式后，在后台预编译基础图元和常用变体。传入创建渲染器的设备。
    /// 同一个 GPU 上已经完成的编译会直接复用。离屏渲染默认按需编译。
    pub fn prepare_window(&mut self, device: &wgpu::Device) {
        self.res.pipelines.precompile(device, self.format);
    }

    /// 当场把这几条管线编译好（试一个能力打了折扣的设备能不能用时）
    pub(crate) fn compile(&mut self, device: &wgpu::Device, keys: &[pipeline::Key]) {
        for &(entry, format, features) in keys {
            self.res.pipelines.get(device, entry, format, features);
        }
    }

    /// 这个渲染器此刻分配的显存（纹理和缓冲区，不含交换链）
    pub fn gpu_memory(&self) -> GpuMemory {
        self.res.ledger.read()
    }

    /// 上一帧的绘制统计
    pub fn stats(&self) -> RenderStats {
        self.stats
    }

    /// 只给这个渲染器的分组缓存预算（字节，0 表示不缓存）；`None` 用全局的（[`set_cache_budget`]）
    pub fn set_cache_budget(&mut self, bytes: Option<u64>) {
        self.budget = bytes;
    }

    /// 上一帧有分组在动、按近似的变换用了缓存的纹理：画面停下以后应该再画一帧（按此刻的变换重画那些分组，回到逐像素清晰）
    pub fn needs_refine(&self) -> bool {
        self.refine
    }

    /// 分组缓存和局部重画底图全部作废
    pub fn clear_cache(&mut self) {
        self.cache.clear(&mut self.res.pool);
        self.invalidate_base();
    }

    /// 立即释放全部可重建的 GPU 缓存：作废分组缓存、局部重画底图并回收所有未使用的离屏纹理（系统内存紧张或进入后台时调用）
    pub fn release_caches(&mut self) {
        self.cache.clear(&mut self.res.pool);
        self.invalidate_base();
        self.res.pool.clear_unused();
        self.report(self.cache.state.len() as u64, self.cache.state.bytes());
    }

    /// 显示器此刻比 SDR 白还能亮几倍（EDR 的余量，1 表示没有）。只对扩展范围的目标（[`crate::EXTENDED_FORMAT`]）
    /// 有用：比它亮的颜色、HDR 图片在着色器里压到它以内；8 位的目标总是按 1 算
    pub fn set_headroom(&mut self, headroom: f32) {
        self.headroom = if headroom.is_finite() { headroom.max(1.0) } else { 1.0 };
    }

    /// 上传了、还没提交的数据（显示列表、图集、图片）提交给 GPU，不画；返回提交了没有（没有要提交的时什么都不做）。
    ///
    /// 上传先放进队列里攒着，跟着下一次提交（[`Renderer::render`]）一起交给 GPU：每次写入 wgpu 都新建一块暂存缓冲区，
    /// 提交了、GPU 做完才回收。上传了却一直不画（窗口看不见，表面给不出纹理）时，暂存区和记下的复制命令就一直攒着，
    /// 显存和内存都跟着涨；这时调用它。只交复制，GPU 上几乎没有活
    pub fn submit_uploads(&mut self, queue: &wgpu::Queue) -> bool {
        if !std::mem::take(&mut self.unsubmitted) {
            return false;
        }
        match &mut self.res.texture_writer {
            Some(writer) if writer.has_pending() => writer.submit(queue, self.submission),
            _ => {
                self.submission.submit(queue, None);
            }
        }
        true
    }

    /// 有上传了、还没提交的数据（见 [`Renderer::submit_uploads`]）
    pub fn has_unsubmitted_uploads(&self) -> bool {
        self.unsubmitted
    }

    /// 按顺序应用字形图集的更新：重建纹理或上传新字形
    pub fn apply_atlas(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, updates: &[AtlasUpdate]) {
        self.unsubmitted |= !updates.is_empty();
        let mut rebind = false;
        for update in updates {
            match update {
                &AtlasUpdate::Reset { kind, size } => {
                    let res = &mut self.res;
                    let texture = atlas_texture(device, &res.ledger, kind, size, res.texture_writer.is_some());
                    let old = match kind {
                        AtlasKind::Mask => std::mem::replace(&mut res.mask_atlas, texture),
                        AtlasKind::Color => std::mem::replace(&mut res.color_atlas, texture),
                        AtlasKind::Path => std::mem::replace(&mut res.path_atlas, texture),
                    };
                    let new = res.atlas(kind).clone();
                    if let Some(writer) = &mut res.texture_writer {
                        // 写给旧纹理还没画进去的不要了；新的那张第一次写时整张清掉
                        writer.discard(&old);
                        writer.created(&new);
                    }
                    rebind = true;
                    // 图集重建：缓存的分组和局部重画底图里可能有旧位置上的字形、路径
                    self.clear_cache();
                    if self.dirty.is_tracking() {
                        match kind {
                            AtlasKind::Mask => self.dirty.atlas.mask_reset = true,
                            AtlasKind::Color => self.dirty.atlas.color_reset = true,
                            AtlasKind::Path => self.dirty.atlas.path_reset = true,
                        }
                    }
                }
                AtlasUpdate::Image(update) => {
                    self.res.images.apply(device, queue, update, self.res.texture_writer.as_mut());
                    // 图片的内容（动图换帧）、位置可能变了：有图片的分组不能再用缓存
                    self.cache.state.images += 1;
                    if self.dirty.is_tracking() {
                        match update {
                            crate::ImageUpdate::ResetAtlas { .. } => self.dirty.atlas.image_atlas_reset = true,
                            crate::ImageUpdate::Atlas { x, y, image } => {
                                let [aw, ah] = self.res.images.atlas_size();
                                let [iw, ih] = image.storage();
                                let pad = crate::IMAGE_ATLAS_ALIGN as f32;
                                let (aw, ah) = (aw.max(1) as f32, ah.max(1) as f32);
                                let uv = [
                                    (*x as f32 - pad) / aw,
                                    (*y as f32 - pad) / ah,
                                    ((*x + iw) as f32 + pad) / aw,
                                    ((*y + ih) as f32 + pad) / ah,
                                ];
                                self.dirty.atlas.push_image_uv(uv);
                            }
                            crate::ImageUpdate::Create { id, .. }
                            | crate::ImageUpdate::Write { id, .. }
                            | crate::ImageUpdate::Release { id } => {
                                self.dirty.atlas.push_texture(*id);
                            }
                        }
                    }
                }
                AtlasUpdate::Upload { kind, x, y, width, height, pixels } => {
                    // 路径图集里预留的一块会原地重写（路径变形、画布重画）：有路径的分组不能再用缓存
                    if *kind == AtlasKind::Path {
                        self.cache.state.images += 1;
                    }
                    let texture = self.res.atlas(*kind).clone();
                    if self.dirty.is_tracking() {
                        let size = texture.size();
                        let (aw, ah) = (size.width.max(1) as f32, size.height.max(1) as f32);
                        let uv = [
                            (*x as f32 - 1.0) / aw,
                            (*y as f32 - 1.0) / ah,
                            ((*x + *width) as f32 + 1.0) / aw,
                            ((*y + *height) as f32 + 1.0) / ah,
                        ];
                        self.dirty.atlas.push_atlas_uv(*kind, uv);
                    }
                    if let Some(writer) = &mut self.res.texture_writer {
                        writer.push(&texture, 0, [*x, *y], [*width, *height], pixels);
                        continue;
                    }
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d { x: *x, y: *y, z: 0 },
                            aspect: wgpu::TextureAspect::All,
                        },
                        pixels,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(width * kind.bytes_per_pixel()),
                            rows_per_image: Some(*height),
                        },
                        wgpu::Extent3d { width: *width, height: *height, depth_or_array_layers: 1 },
                    );
                }
            }
        }
        if rebind {
            self.res.rebind();
        }
    }

    /// 只有普通图元（没有裁剪、分组、特效）时的快捷方式
    pub fn set_quads(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, quads: &[Quad]) {
        self.scratch.clips.clear();
        self.scratch.clips.push(Clip::zeroed());
        self.unsubmitted |= self.res.uploads.list(device, queue, quads, &self.scratch.clips, &[], None);
        self.list = ListInfo::plain(quads.len() as u32);
        self.dirty.set_quads(quads, self.partial_mode != PartialMode::Off, self.partial_mode == PartialMode::Auto, self.base.is_some());
        if !self.dirty.is_tracking() {
            self.invalidate_base();
        }
    }

    /// 新的显示列表：上传图元、裁剪区域和渐变，整理出每帧规划要用的部分（分组的父子关系、内容签名、着色器特性的区间）
    pub fn set_display_list(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, list: &DisplayList) {
        // 下标 0 表示"不裁剪"，放一个占位，跨次复用缓冲容量
        self.scratch.clips.clear();
        self.scratch.clips.push(Clip::zeroed());
        self.scratch.clips.extend_from_slice(&list.clips);
        self.unsubmitted |= self.res.uploads.list(device, queue, &list.quads, &self.scratch.clips, &list.gradients, None);
        self.list = ListInfo::new(list);
        // 新的显示列表里没有的分组不用再缓存
        if self.cache.state.len() > 0 {
            let keys: HashSet<u64> = self.list.signatures.iter().flatten().map(|s| s.key).collect();
            self.cache.retain(&keys, &mut self.res.pool);
        }
        self.dirty.set_display_list(list, self.partial_mode != PartialMode::Off, self.partial_mode == PartialMode::Auto, self.base.is_some());
        if !self.dirty.is_tracking() {
            self.invalidate_base();
        }
    }

    /// 原地修补过的显示列表：结构、图元个数、裁剪、分组、渐变都和上一份一样，只有 `quads` 这几段图元变了（颜色、圆角、
    /// 边框、一层外投影或画布内容）。只上传这几段，更新受影响的分组签名和每层图元的范围。
    /// 和上一份对不上（图元个数不一样）时按整份新的处理
    pub fn patch_display_list(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, list: &DisplayList, quads: &[Range<u32>]) {
        let fits = quads.iter().all(|r| r.start <= r.end && r.end as usize <= list.quads.len());
        if list.quads.len() as u32 != self.list.count || !fits {
            self.set_display_list(device, queue, list);
            return;
        }
        if quads.is_empty() {
            return;
        }
        // 直接写时轮到的那一份可能要整份补上：裁剪未变时直接复用上次缓存好的 `scratch.clips`，避免每次修补整份克隆
        if self.res.uploads.is_direct() && self.scratch.clips.len() != list.clips.len() + 1 {
            self.scratch.clips.clear();
            self.scratch.clips.push(Clip::zeroed());
            self.scratch.clips.extend_from_slice(&list.clips);
        }
        let clips = if self.res.uploads.is_direct() { self.scratch.clips.as_slice() } else { &[] };
        self.unsubmitted |= self.res.uploads.list(device, queue, &list.quads, clips, &list.gradients, Some(quads));
        if !self.list.effect_info.is_empty() {
            for (effect, info) in self.list.quad_effects.iter().zip(&mut self.list.effect_info) {
                let q = effect.quad();
                if quads.iter().any(|r| r.start <= q && q < r.end) {
                    info.quad = list.quads[q as usize];
                }
            }
        }
        if !self.list.groups.is_empty() {
            self.list.layer_bounds.clone_from(&list.layer_bounds);
            // 改过的图元在要缓存的分组里：内容签名重算（内容变了，缓存的纹理作废）
            let touched = |g: &scene::Group| quads.iter().any(|r| r.start < g.quads.end && g.quads.start < r.end);
            // 分组结构和标识不变。嵌套分组和祖先都会命中，无关分组直接保留原签名。
            for (i, (signature, group)) in self.list.signatures.iter_mut().zip(&self.list.groups).enumerate() {
                if signature.is_some() && touched(group) {
                    *signature = crate::cache::signature(list, i);
                }
            }
        }
        self.dirty.patch_display_list(list, quads, self.partial_mode != PartialMode::Off, self.partial_mode == PartialMode::Auto);
    }

    /// 空闲满 [`IDLE_RELEASE`] 的分组缓存、局部重画底图和离屏纹理归还显存。每帧结束时自动做一次；渲染器不出帧（画面静止）时，
    /// 调用方在 [`Renderer::next_release`] 给的时候调用它
    pub fn release_idle(&mut self) {
        self.release_idle_at(Instant::now());
    }

    /// 再过多久有空闲满 [`IDLE_RELEASE`]、可以归还的分组缓存、局部重画底图或离屏纹理（已经到了是 0）；什么都没留着时是 `None`。
    /// 渲染器不出帧时，调用方等到这个时候调用 [`Renderer::release_idle`]
    pub fn next_release(&self) -> Option<Duration> {
        let base = self.base.as_ref().map(|b| b.last_used + IDLE_RELEASE);
        let at = [self.cache.state.next_release(), self.res.pool.next_release(), base].into_iter().flatten().min()?;
        Some(at.saturating_duration_since(Instant::now()))
    }

    fn release_idle_at(&mut self, now: Instant) {
        self.cache.release_idle(now, &mut self.res.pool);
        self.res.pool.end_frame(now);
        if self.base.as_ref().is_some_and(|b| now.saturating_duration_since(b.last_used) >= IDLE_RELEASE) {
            self.invalidate_base();
        }
        self.report(self.cache.state.len() as u64, self.cache.state.bytes());
    }

    /// 把 `source` 里从 `from` 开始的 `size` 一块按原样（字节不变）写到 `target` 的左上角，提交。共用内存的设备上用渲染通道
    /// （`copy_pass.rs`：两张纹理不编码的格式一样，sRGB 的带着不编码的视图格式）；别的设备上 `source` 要能拷贝，用拷贝命令。
    /// 插入点交给系统闪烁时，渲染线程把画好的那一小块放进系统的图层用
    #[doc(hidden)]
    pub fn copy_region(&mut self, gpu: &Gpu, source: &wgpu::Texture, from: [u32; 2], target: &wgpu::Texture, size: [u32; 2]) -> wgpu::SubmissionIndex {
        let mut commands = gpu.device.create_command_encoder(&Default::default());
        match self.res.copy_pass(&gpu.device) {
            Some(pass) => pass.encode(&gpu.device, &mut commands, source, from, target, [0, 0], size, true),
            None => commands.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo { texture: source, mip_level: 0, origin: wgpu::Origin3d { x: from[0], y: from[1], z: 0 }, aspect: wgpu::TextureAspect::All },
                target.as_image_copy(),
                wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            ),
        }
        gpu.submit(commands.finish())
    }

    /// 下一次 [`Renderer::render`] 画完根以后，在最终目标上叠画 `quad`（`features` 是画它要的着色器特性），只用这一次。
    /// 插入点交给系统闪烁时渲染线程补画光标用：图元不在离屏分组里、后面没有别的盖到它时，和它画在显示列表里
    /// 最后一样（见 [`crate::caret_overlay_fits`]）
    #[doc(hidden)]
    pub fn set_overlay(&mut self, overlay: Option<(Quad, scene::ShaderFeatures)>) {
        self.overlay = overlay;
    }

    /// 之后各帧模糊、滤镜在渲染线程上动着的分组的样子：分组这一帧的模糊、颜色矩阵，按分组自己的层号对上。
    /// 窗口的渲染线程每帧从合成器取（`Compositor::group_changes`）；空的时候照显示列表画
    #[doc(hidden)]
    pub fn set_group_changes(&mut self, changes: Vec<GroupChange>) {
        self.changes = changes;
    }

    /// 当前显示列表是否引用了处于不限帧率连续出帧模式的零拷贝 GPU 表面（无表面开启时零锁零分配返回 `false`）
    #[doc(hidden)]
    pub fn has_uncapped_gpu_surface(&self) -> bool {
        if !crate::gpu_surface::any_uncapped() {
            return false;
        }
        let used = crate::external::used_ids(&self.list.quad_effects);
        crate::gpu_surface::has_uncapped(&used)
    }

    /// 将当前显示列表引用的不限帧率连续出帧 GPU 表面标脏（供 `Immediate` 窗口的渲染线程突破刷新率连续渲染）
    #[doc(hidden)]
    pub fn mark_uncapped_gpu_surfaces_dirty(&self) -> bool {
        if !crate::gpu_surface::any_uncapped() {
            return false;
        }
        let used = crate::external::used_ids(&self.list.quad_effects);
        crate::gpu_surface::mark_uncapped_dirty(&used)
    }

    /// 画一帧并提交。`layers` 是合成层此刻的变换（空表示只有根层），`time` 给自定义着色器
    pub fn render(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::Texture,
        viewport: Viewport,
        layers: &[LayerTransform],
        time: Duration,
        clear: Color,
        timer: Option<&mut GpuTimer>,
    ) -> wgpu::SubmissionIndex {
        self.render_at(gpu, target, viewport, layers, time, clear, timer, Instant::now(), None)
    }

    /// 同 [`Renderer::render`]，`now` 是这一帧的时刻（离屏资源按它算空闲了多久）
    pub(crate) fn render_at(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::Texture,
        viewport: Viewport,
        layers: &[LayerTransform],
        time: Duration,
        clear: Color,
        mut timer: Option<&mut GpuTimer>,
        now: Instant,
        readback: Option<wgpu::TexelCopyBufferInfo<'_>>,
    ) -> wgpu::SubmissionIndex {
        let device = &gpu.device;
        let extended = target.format() == crate::EXTENDED_FORMAT;
        let output = extended.then_some(self.headroom);
        if output != self.cached_output {
            // 分组中缓存的是已按显示余量映射过的像素。暂停时换屏也要从原纹理重新合成。
            self.clear_cache();
            self.cached_output = output;
        }
        // 先为本帧显示列表实际引用的零拷贝 GPU 表面准备目标纹理（登记进外部纹理表），随后的 external::sync 立刻建好绑定组
        let used_externals = crate::external::used_ids(&self.list.quad_effects);
        let prepared_surfaces = crate::gpu_surface::prepare(gpu, &used_externals);
        // 外部纹理换了、内容变了：绑定组跟上，有图片的分组不能再用缓存；有追踪局部重画时记下变了的编号
        let mut changed_externals = Vec::new();
        if crate::external::sync(&mut self.res.images, gpu, &mut self.external, &mut changed_externals) {
            self.cache.state.images += 1;
        }
        if self.dirty.is_tracking() {
            for id in changed_externals {
                self.dirty.atlas.push_texture(id);
            }
            for prepared in &prepared_surfaces {
                self.dirty.atlas.push_texture(prepared.id());
            }
        }
        let input_layers = if layers.is_empty() { std::slice::from_ref(&LayerTransform::IDENTITY) } else { layers };
        let budget = self.budget.unwrap_or_else(|| BUDGET.load(Ordering::Relaxed));
        self.cache.state.begin_frame();

        // 1. 规划：哪些分组离屏、用不用缓存，每个目标画哪几段、每段用哪种管线变体；重画面时叠加局部重画规划
        let copyable = self.copyable_override.unwrap_or_else(|| target.usage().contains(wgpu::TextureUsages::COPY_SRC));
        let base_key = BaseKey {
            width: viewport.width,
            height: viewport.height,
            scale_bits: viewport.scale_factor.to_bits(),
            format: target.format(),
            clear,
            headroom_bits: self.headroom.to_bits(),
            transparent: self.transparent,
            variants: self.variants,
        };
        if self.base.as_ref().is_some_and(|b| b.key != base_key) {
            self.invalidate_base();
        }
        let scale = f64::from(viewport.scale_factor.max(1e-3));
        let screen_logical_area = (f64::from(viewport.width) / scale) * (f64::from(viewport.height) / scale);
        let skip_cheap = self.partial_mode == PartialMode::Off
            || (self.partial_mode == PartialMode::Auto && self.dirty.is_cheap(screen_logical_area));
        let skip_backoff = !skip_cheap && self.partial_mode == PartialMode::Auto && self.dirty.can_skip_render_planning();
        if skip_cheap && (self.base.is_some() || self.dirty.is_tracking()) {
            self.invalidate_base();
            self.dirty.drop_history();
        } else if skip_backoff && self.base.is_some() {
            self.invalidate_base();
        }
        let frame_info = FrameInfo {
            layers: input_layers,
            width: viewport.width,
            height: viewport.height,
            scale_factor: viewport.scale_factor,
            budget,
            copyable,
            // 浮点的目标是线性的，系统合成时按线性算，不用换算
            transparent: self.transparent && target.format().is_srgb(),
            max_texture: crate::max_texture_size(),
            variants: self.variants,
            changes: &self.changes,
        };
        let (plan, commit_state) = if skip_cheap || skip_backoff {
            (crate::plan::plan(&self.list, &frame_info, &self.cache.state), None)
        } else {
            let was_committed = self.dirty.is_committed();
            let had_list_change = self.dirty.had_full_list_pending();
            let prepared = crate::plan::prepare_groups(&self.list, &frame_info, &self.cache.state);
            let curr_groups = prepared.snapshots(&self.list, &frame_info);
            let eligible = !frame_info.transparent && self.overlay.is_none() && viewport.width > 0 && viewport.height > 0;
            let has_base = self.base.as_ref().is_some_and(|b| b.key == base_key);
            let early_exit_area = if self.partial_mode == PartialMode::Auto {
                let limit = if has_base { crate::plan::ACTIVE_MAX_AREA } else { crate::plan::ENTER_MAX_AREA };
                Some((f64::from(viewport.width) * f64::from(viewport.height) * limit) as u64)
            } else {
                Some(u64::from(viewport.width) * u64::from(viewport.height))
            };
            let frame_dirty = if eligible {
                self.dirty.diff_frame(input_layers, &curr_groups, viewport, time, early_exit_area)
            } else {
                FrameDirty::Full
            };
            let quad_cost = if frame_dirty == FrameDirty::Full || self.partial_mode == PartialMode::Force {
                0.0
            } else {
                self.dirty.quad_cost(viewport)
            };
            let plan = crate::plan::finish_plan(
                &self.list,
                &frame_info,
                prepared,
                Some(PartialInput { mode: self.partial_mode, eligible, has_base, frame_dirty, quad_cost, policy: &mut self.partial_policy }),
            );
            (plan, Some((curr_groups, had_list_change, was_committed)))
        };
        self.refine = plan.approximate > 0;

        // 按计划维护底图纹理：拍底图时复用或新建，局部重画时记下此刻用过，退回整窗时立即释放显存
        match plan.partial {
            PartialPlan::Full => {
                self.base = None;
            }
            PartialPlan::Capture => {
                if let Some(base) = self.base.as_mut().filter(|b| b.key == base_key) {
                    base.last_used = now;
                } else {
                    self.base = Some(self.res.base_texture(device, base_key, now));
                }
            }
            PartialPlan::Redraw { .. } => {
                if let Some(base) = self.base.as_mut() {
                    base.last_used = now;
                }
            }
        }

        // 2. 编码：照着计划写命令。外部纹理要复制进来的新内容先复制（见 `external`）
        let mut commands = device.create_command_encoder(&Default::default());
        // 直接写时攒下的字形、路径、图片先画进纹理：这一帧的通道要用
        if let Some(writer) = &mut self.res.texture_writer {
            writer.encode(&mut commands);
        }
        let mut copied = crate::external::encode_copies(gpu, &mut commands, &used_externals, self.res.copy_pass_slot());
        copied.extend(crate::gpu_surface::encode(gpu, &mut commands, prepared_surfaces, time));
        let timestamps = timer.as_deref_mut().and_then(|timer| timer.begin_frame(&mut commands));
        // 这一帧用哪一份缓冲区、绑定组（够大，图集换了时重建）。`layers` 含合成分组时加的层
        let res = &mut self.res;
        let inputs = BindInputs { layout: &res.layout, sampler: &res.sampler, atlases: [&res.mask_atlas, &res.color_atlas, &res.path_atlas] };
        let sizes = FrameSizes { targets: plan.targets, extras: plan.extras, layers: input_layers.len() + plan.composites, filters: plan.filters.len() };
        let current = res.uploads.begin_frame(device, sizes, &inputs);
        res.current = Some(current);
        let mut globals = std::mem::take(&mut self.scratch.globals);
        let mut extras = std::mem::take(&mut self.scratch.extras);
        let mut blur = std::mem::take(&mut self.scratch.blur);
        let mut frame_layers = std::mem::take(&mut self.scratch.layers);
        globals.clear();
        extras.clear();
        blur.clear();
        frame_layers.clear();
        let frame = Frame {
            stats: RenderStats::default(),
            timestamps,
            first_pass: true,
            globals,
            extras,
            blur,
            blur_passes: 0,
            base_layers: input_layers,
            layers: frame_layers,
            scale_factor: viewport.scale_factor,
            time: time.as_secs_f32(),
            // 扩展范围的目标（半精度浮点）才能显示负的分量和比白亮的颜色
            extended,
            headroom: if extended { self.headroom } else { 1.0 },
        };
        let mut encoder = Encoder::new(device, commands, &mut self.res, &self.list, frame);
        let results = encoder.groups(&plan, &mut self.cache, budget, now);
        encoder.root(&plan, target, [viewport.width, viewport.height], clear, &results, self.base.as_ref());
        if let Some((quad, features)) = self.overlay.take() {
            encoder.overlay(target, [viewport.width, viewport.height], quad, features);
        }
        drop(results);
        let (mut commands, frame) = encoder.finish();
        // 读回和绘制共用一次提交。窗口和只取纹理的调用方不传目的缓冲。
        if let Some(dst) = readback {
            commands.copy_texture_to_buffer(target.as_image_copy(), dst, target.size());
        }

        // 3. 写入这一帧攒下的数据，提交（没有合成分组追加层时直接借用调用方的 `input_layers`，零拷贝）
        let data = FrameData { layers: frame.all_layers(), globals: &frame.globals, extras: &frame.extras, blur: &frame.blur, filters: &plan.filters };
        self.res.uploads.write_frame(&gpu.queue, &data);
        // 归还工作缓冲以跨帧复用容量
        let Frame { stats, globals, extras, blur, layers: frame_layers, .. } = frame;
        self.scratch.globals = globals;
        self.scratch.extras = extras;
        self.scratch.blur = blur;
        self.scratch.layers = frame_layers;
        // 之前上传的跟着这一帧一起交给 GPU
        let index = gpu.submit(commands.finish());
        self.res.uploads.submitted(&index);
        self.res.current = None;
        self.unsubmitted = false;
        crate::external::release_after(gpu, copied);
        if let Some(timer) = timer {
            timer.after_submit();
        }
        // 这一帧状态提交给变化追踪器，供下一帧比较；退避/试探跳过规划时按实际渲染帧推进退避计数
        if let Some((groups, had_list_change, was_committed)) = commit_state {
            self.dirty.commit_frame(input_layers, groups, viewport, time);
            self.dirty.report_outcome(
                self.partial_mode == PartialMode::Auto,
                plan.partial,
                self.partial_policy.streak(),
                had_list_change,
                was_committed,
            );
        } else if skip_backoff {
            self.dirty.end_skipped_frame(viewport);
        }
        // 空闲满 IDLE_RELEASE 的缓存、局部重画底图和离屏纹理归还显存（按时间，不按帧数：帧率不同、断断续续出帧时都一样）
        self.release_idle_at(now);
        self.finish_stats(stats, &plan);
        self.res.pipelines.submitted();
        index
    }

    /// 这一帧的统计，并把缓存的变化报给全局统计
    fn finish_stats(&mut self, mut stats: RenderStats, plan: &RenderPlan) {
        stats.cache_hits = plan.hits;
        stats.cache_approximations = plan.approximate;
        stats.cache_evictions = self.cache.state.evictions;
        stats.cache_entries = self.cache.state.len() as u32;
        stats.cache_bytes = self.cache.state.bytes();
        match plan.partial {
            PartialPlan::Redraw { active } => {
                stats.partial_redraw = true;
                stats.active_rect = active.map_or([0; 4], |r| [r.x as u32, r.y as u32, r.w, r.h]);
            }
            PartialPlan::Full | PartialPlan::Capture => {
                stats.partial_redraw = false;
                stats.active_rect = [0; 4];
            }
        }
        self.stats = stats;
        TOTAL_HITS.fetch_add(stats.cache_hits as u64, Ordering::Relaxed);
        TOTAL_DRAWN.fetch_add(stats.groups_drawn as u64, Ordering::Relaxed);
        self.report(stats.cache_entries as u64, stats.cache_bytes);
    }

    fn report(&mut self, entries: u64, bytes: u64) {
        let (old_entries, old_bytes) = std::mem::replace(&mut self.reported, (entries, bytes));
        TOTAL_ENTRIES.fetch_add(entries.wrapping_sub(old_entries), Ordering::Relaxed);
        TOTAL_BYTES.fetch_add(bytes.wrapping_sub(old_bytes), Ordering::Relaxed);
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // 这个渲染器的缓存不再算进全局统计
        self.report(0, 0);
    }
}

/// 字形、路径的图集（`direct`：经渲染通道写入，见 `texture_writer.rs`）
fn atlas_texture(device: &wgpu::Device, ledger: &Arc<Ledger>, kind: AtlasKind, size: u32, direct: bool) -> Tracked<wgpu::Texture> {
    let (label, format) = match kind {
        AtlasKind::Mask => ("mask atlas", wgpu::TextureFormat::R8Unorm),
        AtlasKind::Color => ("color atlas", wgpu::TextureFormat::Rgba8UnormSrgb),
        AtlasKind::Path => ("path atlas", wgpu::TextureFormat::R8Unorm),
    };
    create_texture(device, ledger, label, format, size, direct)
}

/// 采样用的纹理。`direct`（共用内存的设备）时能当渲染目标、不能当拷贝的目标：内容经渲染通道写入，wgpu 清空新纹理时
/// 也用渲染通道，都不用拷贝命令；sRGB 的还能按不编码的格式写（字节原样不变）
fn create_texture(device: &wgpu::Device, ledger: &Arc<Ledger>, label: &str, format: wgpu::TextureFormat, size: u32, direct: bool) -> Tracked<wgpu::Texture> {
    let plain = [format.remove_srgb_suffix()];
    let (usage, view_formats): (_, &[wgpu::TextureFormat]) = if direct {
        (wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT, if format.is_srgb() { &plain } else { &[] })
    } else {
        (wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, &[])
    };
    memory::texture(
        device,
        ledger,
        Kind::Atlas,
        &wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats,
        },
    )
}
