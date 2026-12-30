//! 管线：图元着色器（`fs_main`）、带滤镜 / 遮罩 / 混合模式的分组合成（`fs_composite`）、模糊、自定义着色器（`fs_custom`），
//! 都按目标格式和着色器特性（[`ShaderFeatures`]）分成变体，第一次用到时创建，之后缓存着。
//! 内置管线的绑定布局固定，同设备的窗口按入口、输出格式、特性共享编译结果。窗口创建期间
//! 优先预编译基础图元管线，与首帧布局重叠。未命中时由最先使用的线程编译，其他线程只等同一个变体。
//! 自定义着色器及其管线仍由各自的渲染器管理。
//!
//! 着色器特性是 `quad.wgsl` 里的管线常量（`override`）：一段少用的代码只编进要它的变体，平常的变体不为它多占寄存器。
//! 规划按绘制区间选变体，所以一帧里可能同时用到几种。每加一种特性变体数就翻一倍，一种目标格式上一个入口的变体数
//! 有上限（[`MAX_VARIANTS_PER_FORMAT`]）：新的效果要么做成离屏的通道（`pass.rs`），要么占一个特性位，
//! 不往 `fs_main` 里加常开的分支。

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use scene::ShaderFeatures;

use crate::Quad;
use crate::disk_cache::DiskCache;
use crate::encoder::OFFSCREEN;

pub(crate) const QUAD_SHADER: &str = concat!(include_str!("shaders/srgb.wgsl"), include_str!("shaders/quad.wgsl"));
const BLUR_SHADER: &str = include_str!("shaders/blur.wgsl");
const CUSTOM_SHADER: &str = include_str!("shaders/custom.wgsl");

/// 着色器、管线的编译耗时记在这个目标下（debug 级别）：启动慢、第一次用到某种效果时卡一下，看这里
pub(crate) const COMPILE_LOG: &str = "aureole::pipeline";

/// 一种目标格式上，一个着色器入口（图元、合成、每个自定义着色器）最多的变体数：特性的每种组合一个
pub(crate) const MAX_VARIANTS_PER_FORMAT: usize = 16;
const _: () = assert!(1 << ShaderFeatures::COUNT <= MAX_VARIANTS_PER_FORMAT, "着色器特性太多：变体数超过上限");

/// 图元的逐实例顶点属性：和 [`Quad`] 的字段、`shaders/quad.wgsl` 里 `QuadIn` 的 `@location` 一一对应
/// （`layout_guard.rs` 核对）
pub(crate) const QUAD_ATTRIBUTES: [wgpu::VertexAttribute; 13] = wgpu::vertex_attr_array![
    0 => Float32x4, // rect
    1 => Float32x4, // radii
    2 => Float32x4, // transform
    3 => Float32x4, // shadow_offset, shadow_blur, border_width
    4 => Unorm8x4,  // fill
    5 => Unorm8x4,  // border_color
    6 => Unorm8x4,  // shadow_color
    7 => Float32,   // opacity
    8 => Float32x4, // uv
    9 => Uint32,    // kind
    10 => Uint32,   // layer
    11 => Uint32,   // clip
    12 => Uint32,   // gradient
];

/// 管线的入口
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Entry {
    /// `fs_main`：所有图元、普通的分组合成
    Quad,
    /// `fs_composite`：带滤镜、遮罩、混合模式的分组合成
    Composite,
    /// 模糊的一遍（`blur.wgsl`）：只有离屏格式、不带特性的一种
    Blur,
}

/// 一条管线：入口、目标格式、着色器特性
pub(crate) type Key = (Entry, wgpu::TextureFormat, ShaderFeatures);

/// 窗口基础图元之后在后台编译的常用管线（目标是窗口表面的格式 `format`），按用到的可能性排：
/// 投影、内阴影（`RICH_SHAPES`）最常见，然后是分组的内容和合成、模糊、分组里的投影
pub(crate) fn common(format: wgpu::TextureFormat) -> [Key; 6] {
    [
        (Entry::Quad, format, ShaderFeatures::RICH_SHAPES),
        (Entry::Quad, OFFSCREEN, ShaderFeatures::NONE),
        (Entry::Composite, format, ShaderFeatures::NONE),
        (Entry::Blur, OFFSCREEN, ShaderFeatures::NONE),
        (Entry::Quad, OFFSCREEN, ShaderFeatures::RICH_SHAPES),
        (Entry::Composite, OFFSCREEN, ShaderFeatures::NONE),
    ]
}

/// 编译一个着色器模块，记下耗时
pub(crate) fn shader_module(device: &wgpu::Device, label: &str, source: wgpu::ShaderSource<'_>) -> wgpu::ShaderModule {
    let start = Instant::now();
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source });
    tracing::debug!(target: COMPILE_LOG, "着色器 {label}：{:.1} ms", start.elapsed().as_secs_f64() * 1000.0);
    module
}

type Slot = Arc<OnceLock<wgpu::RenderPipeline>>;

/// 由 Gpu 持有。换设备时一定创建新的表，不能沿用旧设备的句柄。
#[derive(Default)]
pub(crate) struct Modules {
    quad: OnceLock<wgpu::ShaderModule>,
    blur: OnceLock<wgpu::ShaderModule>,
    warmup: OnceLock<()>,
    variants: Mutex<HashMap<Key, Slot>>,
}

impl Modules {
    fn slot(&self, key: Key) -> Slot {
        let mut slots = self.variants.lock().unwrap_or_else(PoisonError::into_inner);
        slots.entry(key).or_default().clone()
    }

    fn ready(&self, key: &Key) -> bool {
        self.variants.lock().unwrap_or_else(PoisonError::into_inner).get(key).is_some_and(|slot| slot.get().is_some())
    }

    fn quad(&self, device: &wgpu::Device) -> &wgpu::ShaderModule {
        self.quad.get_or_init(|| shader_module(device, "quad", wgpu::ShaderSource::Wgsl(QUAD_SHADER.into())))
    }
}

impl crate::Gpu {
    /// 在创建窗口表面和挂载视图期间预热主着色器。每台设备最多启动一次，失败时由首次绘制补齐。
    pub fn prepare_ui(&self) {
        self.modules.warmup.get_or_init(|| {
            if self.modules.quad.get().is_some() { return; }
            let modules = self.modules.clone();
            let device = self.device.clone();
            if let Err(error) = std::thread::Builder::new().name("aureole-shader".into()).spawn(move || {
                modules.quad(&device);
            }) {
                tracing::warn!("无法预热主着色器：{error}");
            }
        });
    }
}

/// 建管线要的东西：着色器模块、管线布局、设备的磁盘缓存。克隆只加引用计数，后台线程拿一份
#[derive(Clone)]
pub(crate) struct Sources {
    pub modules: Arc<Modules>,
    /// `fs_main` 和自定义着色器的管线布局
    pub quad_layout: wgpu::PipelineLayout,
    /// `fs_composite` 的管线布局：第 1 组绑定是内容和遮罩，第 3 组是后面的内容
    pub composite_layout: wgpu::PipelineLayout,
    pub blur_layout: wgpu::PipelineLayout,
    /// 设备的管线缓存（后端支持、设了目录时），见 `disk_cache.rs`
    pub disk: Option<Arc<DiskCache>>,
}

impl Sources {
    fn pipeline(&self, device: &wgpu::Device, key: Key) -> wgpu::RenderPipeline {
        // 编译不持有全表的锁。初始化期间若发生 panic，OnceLock 允许恢复线程重试。
        self.modules.slot(key).get_or_init(|| {
            self.create(device, key)
        }).clone()
    }

    /// 编译一条管线
    fn create(&self, device: &wgpu::Device, (entry, format, features): Key) -> wgpu::RenderPipeline {
        let cache = self.cache();
        match entry {
            Entry::Quad => create(device, &self.quad_layout, self.modules.quad(device), "fs_main", format, features, cache),
            Entry::Composite => create(device, &self.composite_layout, self.modules.quad(device), "fs_composite", format, features, cache),
            Entry::Blur => create_blur(device, &self.blur_layout, self.modules.blur.get_or_init(|| blur_module(device)), format, cache),
        }
    }

    fn cache(&self) -> Option<&wgpu::PipelineCache> {
        self.disk.as_ref().map(|disk| &disk.cache)
    }

    /// 编了新管线以后：缓存变大了就存盘
    fn save(&self) {
        if let Some(disk) = &self.disk {
            disk.save();
        }
    }
}

/// 编译过的自定义着色器；编译失败的记为 `None`，不再重试
struct Custom {
    module: Option<wgpu::ShaderModule>,
    pipelines: HashMap<(wgpu::TextureFormat, ShaderFeatures), Option<wgpu::RenderPipeline>>,
}

/// 渲染器的全部管线变体
pub(crate) struct Pipelines {
    sources: Sources,
    built: HashMap<Key, wgpu::RenderPipeline>,
    /// 按源码的散列
    custom: HashMap<u64, Custom>,
    // 后台任务只持弱引用，关闭所属窗口后不再启动新的编译。
    owner: Arc<()>,
    background: Option<std::thread::JoinHandle<()>>,
    first_submit: Option<std::sync::mpsc::SyncSender<()>>,
}

impl Pipelines {
    pub fn new(sources: Sources) -> Self {
        Self {
            sources, built: HashMap::new(), custom: HashMap::new(),
            owner: Arc::new(()), background: None, first_submit: None,
        }
    }

    pub fn get(&mut self, device: &wgpu::Device, entry: Entry, format: wgpu::TextureFormat, features: ShaderFeatures) -> &wgpu::RenderPipeline {
        let key = (entry, format, features);
        self.built.entry(key).or_insert_with(|| self.sources.pipeline(device, key))
    }

    /// 首帧只抢先编译基础图元。驱动可能串行编译，其他变体留到提交后，首帧真用到时仍可按需创建。
    pub fn precompile(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        let primary = (Entry::Quad, format, ShaderFeatures::NONE);
        if self.background.is_some() || (self.sources.modules.ready(&primary)
            && common(format).iter().all(|key| self.sources.modules.ready(key))) { return; }
        let sources = self.sources.clone();
        let owner = Arc::downgrade(&self.owner);
        let device = device.clone();
        let (submit, submitted) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::Builder::new().name("pipelines".into()).spawn(move || {
            let start = Instant::now();
            sources.pipeline(&device, primary);
            let primary_time = start.elapsed();
            // 窗口在第一帧之前关闭时，发送端随渲染器销毁，线程直接退出。
            if submitted.recv().is_err() { return; }
            let start = Instant::now();
            for key in common(format) {
                if owner.strong_count() == 0 { break; }
                sources.pipeline(&device, key);
            }
            tracing::debug!(target: COMPILE_LOG, "预编译基础图元 {:.1} ms，常用变体 {:.1} ms",
                primary_time.as_secs_f64() * 1000.0, start.elapsed().as_secs_f64() * 1000.0);
            sources.save();
        });
        match worker {
            Ok(handle) => {
                self.first_submit = Some(submit);
                self.background = Some(handle);
            }
            Err(error) => tracing::warn!("开不了预编译管线的线程：{error}"),
        }
    }

    pub fn submitted(&mut self) {
        if let Some(submit) = self.first_submit.take() {
            let _ = submit.try_send(());
        }
    }

    /// 自定义着色器（WGSL 源码）在 `format` 的目标上带 `features` 的管线，第一次用到时编译；
    /// 编译失败返回 `None`（记一条错误，不画，不再重试）
    pub fn custom(&mut self, device: &wgpu::Device, source: &str, format: wgpu::TextureFormat, features: ShaderFeatures) -> Option<wgpu::RenderPipeline> {
        let mut hasher = DefaultHasher::new();
        source.hash(&mut hasher);
        let custom = self.custom.entry(hasher.finish()).or_insert_with(|| Custom { module: compile_custom(device, source), pipelines: HashMap::new() });
        let module = custom.module.as_ref()?;
        let (layout, cache) = (&self.sources.quad_layout, self.sources.cache());
        custom
            .pipelines
            .entry((format, features))
            .or_insert_with(|| {
                let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
                let pipeline = create(device, layout, module, "fs_custom", format, features, cache);
                match crate::wait::block_on(scope.pop()) {
                    Some(error) => {
                        tracing::error!("自定义着色器创建管线失败：\n{error}");
                        None
                    }
                    None => Some(pipeline),
                }
            })
            .clone()
    }

}

impl Drop for Pipelines {
    fn drop(&mut self) {
        self.sources.save();
    }
}

fn compile_custom(device: &wgpu::Device, source: &str) -> Option<wgpu::ShaderModule> {
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let module = shader_module(device, "custom shader", wgpu::ShaderSource::Wgsl(format!("{QUAD_SHADER}\n{CUSTOM_SHADER}\n{source}").into()));
    match crate::wait::block_on(scope.pop()) {
        Some(error) => {
            tracing::error!("自定义着色器编译失败：\n{error}");
            None
        }
        None => Some(module),
    }
}

/// 模糊的着色器模块
pub(crate) fn blur_module(device: &wgpu::Device) -> wgpu::ShaderModule {
    shader_module(device, "blur", wgpu::ShaderSource::Wgsl(BLUR_SHADER.into()))
}

/// `features` 决定着色器里按透视算裁剪的那一段（`PROJECTIVE_CLIPS`）、把扩展范围的颜色放进目标的那一段
/// （`EXTENDED_COLORS`）、单独的投影 / 内阴影 / 渐变边框（`RICH_SHAPES`）、画布里的图片（`SPRITES`）要不要编译进来
fn create(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    fragment: &str,
    format: wgpu::TextureFormat,
    features: ShaderFeatures,
    cache: Option<&wgpu::PipelineCache>,
) -> wgpu::RenderPipeline {
    let flag = |feature: ShaderFeatures| if features.contains(feature) { 1.0 } else { 0.0 };
    // 部分 DX12 混合单元先把源透明度舍入到目标的 8 位精度。对普通色域
    // 图元统一几何覆盖率，避免同一文字在两种表面上出现深浅不同的边缘。
    let unorm_coverage = cfg!(windows) && !features.contains(ShaderFeatures::EXTENDED_COLORS) && {
        let info = device.adapter_info();
        info.backend == wgpu::Backend::Dx12 && info.vendor == 0x10de
    };
    let constants = [
        ("UNORM_COVERAGE", if unorm_coverage { 1.0 } else { 0.0 }),
        ("PROJECTIVE_CLIPS", flag(ShaderFeatures::PROJECTIVE_CLIPS)),
        ("EXTENDED_COLORS", flag(ShaderFeatures::EXTENDED_COLORS)),
        ("RICH_SHAPES", flag(ShaderFeatures::RICH_SHAPES)),
        ("SPRITES", flag(ShaderFeatures::SPRITES)),
    ];
    let start = Instant::now();
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(fragment),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<Quad>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &QUAD_ATTRIBUTES,
            })],
        },
        primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fragment),
            compilation_options: wgpu::PipelineCompilationOptions { constants: &constants, ..Default::default() },
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache,
    });
    tracing::debug!(target: COMPILE_LOG, "管线 {fragment}（{format:?}，特性 {features:?}）：{:.1} ms", start.elapsed().as_secs_f64() * 1000.0);
    pipeline
}

/// 模糊的一遍：全屏三角形，不混合
fn create_blur(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
    cache: Option<&wgpu::PipelineCache>,
) -> wgpu::RenderPipeline {
    let start = Instant::now();
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("blur"),
        layout: Some(layout),
        vertex: wgpu::VertexState { module, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
        }),
        multiview_mask: None,
        cache,
    });
    tracing::debug!(target: COMPILE_LOG, "管线 blur（{format:?}）：{:.1} ms", start.elapsed().as_secs_f64() * 1000.0);
    pipeline
}
