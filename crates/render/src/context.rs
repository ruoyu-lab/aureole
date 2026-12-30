//! GPU 适配器和设备：按偏好和退路选适配器，按适配器的能力要设备，设备丢失后重新创建（[`Gpu::recover`]）。
//!
//! 选适配器的先后（[`try_order`]）：主要后端（Metal、DX12、Vulkan）上偏好的那种显卡（省电：驱动窗口所在显示器的那块，
//! 不知道时集成；高性能：独立）→ 另一种 → 主要后端上的软件适配器（WARP、lavapipe）→ 次要后端（GL）上的，同样先硬件再软件（llvmpipe）。
//! 同一块显卡上平台原生的后端在前：Windows 上 DX12 先于 Vulkan（交换链走 DXGI 的翻转模型，改窗口大小只调整缓冲，
//! 能放到系统合成的对象上；Vulkan 每次改大小要重建交换链）。
//! 一个适配器打不开（能力不够、要设备失败）就试下一个。枚举出来的都不行时，
//! 再让 wgpu 按窗口的表面直接找一次（先找硬件，再 `force_fallback_adapter` 找软件）。都失败时返回 [`GpuError`]。
//!
//! GL 排在软件渲染之后：wgpu 的 GL 后端是尽力而为的，同一块显卡的 Vulkan、DX12 驱动不行时 GL 驱动多半也靠不住；
//! 确实只有 GL 驱动可用的老显卡用 `WGPU_BACKEND=gl` 只开 GL 后端。

use std::cell::Cell;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// GPU 适配器、设备和队列，所有窗口共用一份
pub struct Gpu {
    /// 选中的适配器
    pub adapter: wgpu::Adapter,
    /// 逻辑设备，用来创建缓冲、纹理和管线
    pub device: wgpu::Device,
    /// 提交命令和写缓冲的队列
    pub queue: wgpu::Queue,
    /// 选中的适配器：名字、后端、种类
    pub info: GpuInfo,
    lost: Arc<AtomicBool>,
    /// 没被错误范围接住的错误数（[`Gpu::error_count`]）
    errors: Arc<AtomicU64>,
    /// 设备丢失后用来重新创建
    instance: wgpu::Instance,
    preference: GpuPreference,
    requirements: GpuRequirements,
    display: Option<DisplayGpu>,
    /// 进程里第几个设备（重新创建时认出是哪一个丢了）
    id: u64,
    /// 0：最初的设备；之后每重新创建一次加一
    generation: u32,
    /// 建好的时刻：重新创建出来的设备用了多久才又丢失（[`STABLE_AFTER`]）
    created: Instant,
    /// 设备内共享，恢复 GPU 时换一份，不能跨设备使用。
    pub(crate) modules: Arc<crate::pipeline::Modules>,
    /// 这个设备的管线缓存（设了目录、后端支持时），见 `disk_cache.rs`
    pub(crate) disk: Option<Arc<crate::disk_cache::DiskCache>>,
    // Rust 按声明顺序析构字段。GL 队列、设备和管线释放时仍需持有，必须在接班设备之前解锁。
    #[cfg(not(target_arch = "wasm32"))]
    releasing_gl: Option<EglAccess>,
    /// 这个设备丢失后接班的（[`Gpu::recover`] 的结果）：几个调用方同时发现丢失时共用一个，
    /// 拿着更早设备的（窗口登记、打印）顺着它找到最新的
    successor: Mutex<Option<Result<Arc<Gpu>, GpuError>>>,
}

/// 选 GPU 的偏好（[`Gpu::request`]）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GpuPreference {
    /// 省电（默认）：双显卡的机器上用集成显卡，不唤醒独立显卡。界面应用用它足够快
    #[default]
    LowPower,
    /// 高性能：双显卡的机器上用独立显卡（大量 3D、很重的自定义着色器）
    HighPerformance,
    /// 只用软件渲染的适配器（Windows 的 WARP、Linux 的 llvmpipe / lavapipe）：排查驱动问题、
    /// 在没有 GPU 的机器上测试。macOS 没有软件适配器，这时 [`Gpu::request`] 返回 [`GpuError::NoAdapter`]
    Software,
}

/// 驱动窗口所在显示器的那块 GPU：PCI 的厂商号、设备号，和 `wgpu::AdapterInfo` 的 `vendor`、`device` 对得上。
/// 省电偏好下先用它（[`Gpu::request_for_display`]）：显示器接在独立显卡上时（Windows 的台式机常这样），用集成显卡画
/// 并不省电（独立显卡照样醒着在合成、在输出），每帧还要把画面跨显卡拷过去，改窗口大小时尤其跟不上
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DisplayGpu {
    /// PCI 厂商号
    pub vendor: u32,
    /// PCI 设备号
    pub device: u32,
}

/// 应用对 GPU 设备能力的要求（[`Gpu::request_with_requirements`]，桌面入口为 `App::gpu_requirements`）。
///
/// 创建逻辑设备时：
/// - 可选特性：在框架默认可选特性（含时间戳查询、管线缓存、`DEPTH32FLOAT_STENCIL8`、16 位归一化纹理格式等）
///   的基础上并入 [`Self::optional_features`]，并与适配器支持的能力取交集；在 CPU 上跑的软件适配器
///   （lavapipe、WARP 这类）不开可选的硬件光线查询（模拟出来的不比软件求交快，lavapipe 还会崩），要用就列为必须特性；
/// - 必须特性：适配器必须全部支持 [`Self::required_features`]，不支持时跳过该适配器并在 [`GpuError::Unusable`]
///   中列出缺失的特性名称；
/// - 试验性特性（例如 `EXPERIMENTAL_RAY_QUERY` 等 wgpu 试验性标志）：仅在 [`Self::allow_experimental`] 为 `true`
///   时才会请求；
/// - 限额：若设置了 [`Self::limits`]，在框架默认限额基础上逐项取更高要求，并裁剪到适配器实际支持的上限以内。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GpuRequirements {
    /// 可选的显卡特性：适配器支持才开启，不支持时静默跳过
    pub optional_features: wgpu::Features,
    /// 必须的显卡特性：适配器不支持时报错并跳过该适配器
    pub required_features: wgpu::Features,
    /// 希望提高的设备限额（与适配器实际能力取较小值）；`None` 时沿用框架默认限额
    pub limits: Option<wgpu::Limits>,
    /// 是否允许请求 wgpu 的试验性特性（如硬件光线查询）
    pub allow_experimental: bool,
}

impl GpuRequirements {
    /// 创建空的默认能力要求（与不指定任何要求时行为完全一致）
    pub fn new() -> Self {
        Self::default()
    }

    /// 硬件光线查询与贴图绑定数组的预设（适配器支持才开启，并允许试验性特性；与开启 `gpu-ray-tracing` 特性时的默认行为一致）
    pub fn ray_tracing() -> Self {
        Self {
            optional_features: RAY_TRACING_FEATURES,
            required_features: wgpu::Features::empty(),
            limits: None,
            allow_experimental: true,
        }
    }

    /// 追加可选的显卡特性（可多次链式调用取并集）
    pub fn optional_features(mut self, features: wgpu::Features) -> Self {
        self.optional_features |= features;
        self
    }

    /// 追加必须的显卡特性（可多次链式调用取并集）
    pub fn required_features(mut self, features: wgpu::Features) -> Self {
        self.required_features |= features;
        self
    }

    /// 设置希望提高的设备限额（请求时会裁剪到适配器实际支持的上限）
    pub fn limits(mut self, limits: wgpu::Limits) -> Self {
        self.limits = Some(limits);
        self
    }

    /// 是否允许请求 wgpu 的试验性特性
    pub fn allow_experimental(mut self, allow: bool) -> Self {
        self.allow_experimental = allow;
        self
    }
}

impl GpuPreference {
    /// 环境变量 `AUREOLE_GPU`：`low-power`、`high-performance`、`software`。没设或认不出时为 `None`。
    /// 应用（[`Gpu::new`]、`App`）用它覆盖代码里的偏好，方便排查
    pub fn from_env() -> Option<Self> {
        Self::parse(&std::env::var("AUREOLE_GPU").ok()?)
    }

    /// 认 `low-power`、`high-performance`、`software`（不分大小写，`-` 和 `_` 都行）
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "low-power" | "low" => Some(Self::LowPower),
            "high-performance" | "high" => Some(Self::HighPerformance),
            "software" | "fallback" => Some(Self::Software),
            _ => None,
        }
    }
}

/// 适配器的种类
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GpuKind {
    /// 集成显卡
    Integrated,
    /// 独立显卡
    Discrete,
    /// 软件渲染（在 CPU 上跑）
    Software,
    /// 虚拟机里的虚拟 GPU
    Virtual,
    /// 说不清（GL 常常不报种类）
    Other,
}

impl GpuKind {
    fn of(kind: wgpu::DeviceType) -> Self {
        match kind {
            wgpu::DeviceType::IntegratedGpu => Self::Integrated,
            wgpu::DeviceType::DiscreteGpu => Self::Discrete,
            wgpu::DeviceType::Cpu => Self::Software,
            wgpu::DeviceType::VirtualGpu => Self::Virtual,
            wgpu::DeviceType::Other => Self::Other,
        }
    }
}

impl fmt::Display for GpuKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Integrated => "集成显卡",
            Self::Discrete => "独立显卡",
            Self::Software => "软件渲染",
            Self::Virtual => "虚拟 GPU",
            Self::Other => "种类不明",
        })
    }
}

/// 一个适配器：名字、后端、种类、驱动
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct GpuInfo {
    /// 名字，比如 "Apple M4 Pro"、"Microsoft Basic Render Driver"
    pub name: String,
    /// 图形接口：Metal、DX12、Vulkan、GL
    pub backend: GpuBackend,
    /// 集成、独立、软件……
    pub kind: GpuKind,
    /// 驱动名和版本（有的后端不报，是空的）
    pub driver: String,
}

impl GpuInfo {
    fn of(info: &wgpu::AdapterInfo) -> Self {
        let driver = [info.driver.as_str(), info.driver_info.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
        Self { name: info.name.clone(), backend: GpuBackend::of(info.backend), kind: GpuKind::of(info.device_type), driver }
    }
}

impl fmt::Display for GpuInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}（{}，{}）", self.name, self.backend, self.kind)
    }
}

/// 适配器用的图形接口
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GpuBackend {
    /// macOS 的 Metal
    Metal,
    /// Windows 的 Direct3D 12
    Dx12,
    /// Vulkan
    Vulkan,
    /// OpenGL、OpenGL ES
    Gl,
    /// 别的（不出现在桌面平台上）
    Other,
}

impl GpuBackend {
    fn of(backend: wgpu::Backend) -> Self {
        match backend {
            wgpu::Backend::Metal => Self::Metal,
            wgpu::Backend::Dx12 => Self::Dx12,
            wgpu::Backend::Vulkan => Self::Vulkan,
            wgpu::Backend::Gl => Self::Gl,
            _ => Self::Other,
        }
    }
}

impl fmt::Display for GpuBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Metal => "Metal",
            Self::Dx12 => "DX12",
            Self::Vulkan => "Vulkan",
            Self::Gl => "GL",
            Self::Other => "别的图形接口",
        })
    }
}

/// 找不到能用的 GPU
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GpuError {
    /// 一个适配器都没有（没装显卡驱动；远程桌面、虚拟机里没有 GPU；要软件渲染而这个系统没有）
    NoAdapter {
        /// 要的是什么
        preference: GpuPreference,
    },
    /// 有适配器，但都用不了：每个适配器和原因
    Unusable(Vec<(GpuInfo, String)>),
    /// 重新创建出来的设备刚用上不久（不到 30 秒）又丢失了：驱动或显卡多半坏了，不再重试
    LostAgain,
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAdapter { preference: GpuPreference::Software } => {
                write!(f, "找不到软件渲染的 GPU 适配器（这个系统没有，或者图形驱动没有提供）")
            }
            Self::NoAdapter { .. } => write!(f, "找不到可用的 GPU 适配器：请确认装好了显卡驱动（远程桌面、虚拟机里可能没有 GPU）"),
            Self::Unusable(tried) => {
                write!(f, "找到 {} 个 GPU 适配器，但都用不了：", tried.len())?;
                tried.iter().try_for_each(|(info, reason)| write!(f, "\n  · {info}：{reason}"))
            }
            Self::LostAgain => write!(f, "GPU 设备又丢失了（重新创建出来的设备刚用上不久就丢失，不再重试）"),
        }
    }
}

impl std::error::Error for GpuError {}

/// 创建 wgpu 实例，后端由环境变量 `WGPU_BACKEND` 决定（默认按平台选择）
pub fn instance() -> wgpu::Instance {
    create_instance(wgpu::InstanceDescriptor::new_without_display_handle_from_env())
}

// Android 16 模拟器的 Vulkan 驱动会在 vkSetDebugUtilsObjectNameEXT 中崩溃。
// 该驱动也无法处理着色器调试信息中的 WGSL 源语言编号。关闭实例的调试元数据，保留验证和错误回调。
#[cfg(target_os = "android")]
fn android_debug_metadata(flags: &mut wgpu::InstanceFlags, backends: wgpu::Backends, ranchu: impl FnOnce() -> bool) {
    if flags.contains(wgpu::InstanceFlags::DEBUG) && backends.contains(wgpu::Backends::VULKAN) && ranchu() {
        flags.remove(wgpu::InstanceFlags::DEBUG);
    }
}

fn create_instance(mut descriptor: wgpu::InstanceDescriptor) -> wgpu::Instance {
    #[cfg(target_os = "android")]
    android_debug_metadata(&mut descriptor.flags, descriptor.backends, || {
        std::path::Path::new("/vendor/lib64/hw/vulkan.ranchu.so").is_file()
    });
    pick_dx12_compiler(&mut descriptor.backend_options.dx12);
    // Windows ARM 同时初始化多个后端会在驱动加载阶段发生访问冲突。
    // 只覆盖实例创建，后续枚举、选设备和编译都不持有这把锁。
    #[cfg(windows)]
    let _guard = {
        static INIT: parking_lot::ReentrantMutex<()> = parking_lot::const_reentrant_mutex(());
        INIT.lock()
    };
    wgpu::Instance::new(descriptor)
}

/// DX12 的着色器编译器。硬件光线查询要着色器模型 6.5，只有 DXC 编得出来；系统自带的老编译器（FXC）只到 5.1，
/// 编路径追踪这种大着色器还要慢好几倍、吃好几 GB 内存。按这个顺序找：
/// 1. 环境变量 `WGPU_DX12_COMPILER`（`fxc`、`dxc`、`staticdxc`）指定了就照办；
/// 2. exe 旁边有 `dxcompiler.dll` 就用它（应用自己带的版本优先）；
/// 3. 其余交给 wgpu：开了 `ray-tracing` 特性的 Windows x64 程序静态链接了 DXC，就用静态的；否则找 `PATH` 里的
///    `dxcompiler.dll`，再找不到才退回 FXC（Windows ARM64 没有静态版，只能靠 dll）
fn pick_dx12_compiler(dx12: &mut wgpu::Dx12BackendOptions) {
    if !cfg!(target_os = "windows") || std::env::var_os("WGPU_DX12_COMPILER").is_some() {
        return;
    }
    let beside_exe = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("dxcompiler.dll")));
    if let Some(dll) = beside_exe.filter(|p| p.is_file()) {
        dx12.shader_compiler = wgpu::Dx12Compiler::DynamicDxc { dxc_path: dll.to_string_lossy().into_owned() };
    }
}

/// 同 [`instance`]，带上窗口系统的连接（事件循环的显示句柄）：Linux 上 GL 后端（EGL）在 Wayland 上要它才能在窗口上画。
///
/// Windows 上：
/// - 没设 `WGPU_BACKEND` 时只开 DX12（有自己的软件渲染 WARP 兜底）：加载 Vulkan、GL 的驱动和枚举它们的适配器要一两百毫秒，
///   启动时白白等着。DX12 一个能用的适配器都没有时，调用方用 [`instance_with_all_backends`] 再来一次；
/// - 调试构建也不默认打开图形接口的校验层：装了"图形工具"的机器上 D3D12 的调试层会跟着打开，每次提交、
///   改交换链大小都慢很多，用框架写的应用 `cargo run` 起来就卡。要校验时设环境变量 `WGPU_VALIDATION=1`
pub fn instance_with_display(display: impl wgpu::rwh::HasDisplayHandle + fmt::Debug + Send + Sync + 'static) -> wgpu::Instance {
    window_instance(display, true)
}

/// 同 [`instance_with_display`]，开全部的后端：Windows 上只开 DX12 的实例找不到能用的适配器时的退路
pub fn instance_with_all_backends(display: impl wgpu::rwh::HasDisplayHandle + fmt::Debug + Send + Sync + 'static) -> wgpu::Instance {
    window_instance(display, false)
}

/// [`instance_with_display`] 只开了平台原生的后端（Windows 上没设 `WGPU_BACKEND` 时）：找不到能用的适配器时要换全部的后端再来
pub fn only_native_backend() -> bool {
    cfg!(target_os = "windows") && std::env::var_os("WGPU_BACKEND").is_none()
}

/// 能不能在建窗口之前就在后台把各个 GPU 适配器的 D3D12 设备建好（平台层的 `warm_up_gpu_devices`）：Windows 上
/// 只开 DX12、环境变量没要求校验或调试（`WGPU_VALIDATION`、`WGPU_DEBUG` 这些）时可以。要求了不行：D3D12 的调试层
/// 要在建第一个设备之前打开，提前建好的设备没有调试层
pub fn gpu_warmup_allowed() -> bool {
    warmup_allowed(only_native_backend(), wgpu::InstanceFlags::empty().with_env())
}

/// [`gpu_warmup_allowed`] 的判断：只开 DX12、实例不带任何标志（校验、调试都没要求）
fn warmup_allowed(native_only: bool, flags: wgpu::InstanceFlags) -> bool {
    native_only && flags.is_empty()
}

fn window_instance(display: impl wgpu::rwh::HasDisplayHandle + fmt::Debug + Send + Sync + 'static, native_only: bool) -> wgpu::Instance {
    let mut descriptor = wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(display));
    if cfg!(target_os = "windows") {
        descriptor.flags = wgpu::InstanceFlags::empty().with_env();
        if native_only && only_native_backend() {
            descriptor.backends = wgpu::Backends::DX12;
        }
    }
    create_instance(descriptor)
}

/// 支持就开启的可选功能：时间戳查询测 GPU 耗时（软件适配器、部分驱动没有，没有就不测）；
/// 管线缓存（只有 Vulkan 有）把编译好的管线存进磁盘，下次启动用（见 `disk_cache.rs`）；
/// `DEPTH32FLOAT_STENCIL8` 给三维剖面盖等需要高精度反向深度加模板缓冲的通道用；
/// 16 位归一化格式给 10 位视频的两个平面（Y 用 `R16Unorm`、CbCr 用 `Rg16Unorm`）直接当纹理采样；
/// NV12、P010 给显卡解出的视频帧（Windows 上 D3D11 的纹理经共享句柄导入）按两个平面直接采样
const OPTIONAL_FEATURES: wgpu::Features = wgpu::Features::TIMESTAMP_QUERY
    // 三维分层几何和实例剔除可直接提交各自的首槽与多绘制命令。
    .union(wgpu::Features::INDIRECT_FIRST_INSTANCE)
    .union(wgpu::Features::MULTI_DRAW_INDIRECT_COUNT)
    .union(wgpu::Features::PIPELINE_CACHE)
    .union(wgpu::Features::DEPTH32FLOAT_STENCIL8)
    .union(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM)
    .union(wgpu::Features::TEXTURE_FORMAT_NV12)
    .union(wgpu::Features::TEXTURE_FORMAT_P010);

/// CPU 和 GPU 共用内存的适配器（Metal 上的集成显卡：Apple 芯片）：GPU 读的缓冲区也能映射，显示列表、每帧的数据由 CPU
/// 直接写进去，不经暂存区和拷贝命令。独立显卡上这种缓冲区在内存里、GPU 隔着总线读，慢，不开。
/// 环境变量 `AUREOLE_DIRECT_UPLOAD=0` 关掉（对照、排查用）
fn direct_upload(info: &wgpu::AdapterInfo) -> bool {
    info.backend == wgpu::Backend::Metal && info.device_type == wgpu::DeviceType::IntegratedGpu && std::env::var("AUREOLE_DIRECT_UPLOAD").as_deref() != Ok("0")
}

impl Gpu {
    /// 进程里第几个设备：设备丢失、重新创建以后是新的编号。建在设备上的资源（外部纹理）用它认是不是这个设备的
    pub fn id(&self) -> u64 {
        self.id
    }

    /// 按 `AUREOLE_GPU`（没设时省电）选适配器；找不到能用的 GPU 时 panic。测试、工具里用，应用里用 [`Gpu::request`]
    pub fn new(instance: &wgpu::Instance, surface: Option<&wgpu::Surface<'_>>) -> Self {
        // 有意 panic：这是给测试、示例、工具的便捷入口，找不到 GPU 时它们本来也做不下去。应用走 `request` 拿到错误
        Self::request(instance, surface, GpuPreference::from_env().unwrap_or_default()).unwrap_or_else(|e| panic!("{e}"))
    }

    /// 按偏好和退路选适配器、要设备（见模块说明）。`surface` 是要画上去的窗口表面，离屏时为 `None`
    pub fn request(instance: &wgpu::Instance, surface: Option<&wgpu::Surface<'_>>, preference: GpuPreference) -> Result<Self, GpuError> {
        Self::request_for_display_with_requirements(instance, surface, preference, None, &GpuRequirements::default())
    }

    /// 同 [`Gpu::request`]，附加应用声明的 GPU 能力要求（[`GpuRequirements`]）
    pub fn request_with_requirements(
        instance: &wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
        preference: GpuPreference,
        requirements: &GpuRequirements,
    ) -> Result<Self, GpuError> {
        Self::request_for_display_with_requirements(instance, surface, preference, None, requirements)
    }

    /// 同 [`Gpu::request`]，知道窗口所在的显示器由哪块 GPU 驱动（`display`）：省电偏好下先用它
    pub fn request_for_display(
        instance: &wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
        preference: GpuPreference,
        display: Option<DisplayGpu>,
    ) -> Result<Self, GpuError> {
        Self::request_for_display_with_requirements(instance, surface, preference, display, &GpuRequirements::default())
    }

    /// 同 [`Gpu::request_for_display`]，附加应用声明的 GPU 能力要求（[`GpuRequirements`]）
    pub fn request_for_display_with_requirements(
        instance: &wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
        preference: GpuPreference,
        display: Option<DisplayGpu>,
        requirements: &GpuRequirements,
    ) -> Result<Self, GpuError> {
        Self::open(instance, surface, preference, display, requirements, 0)
    }

    fn open(
        instance: &wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
        preference: GpuPreference,
        display: Option<DisplayGpu>,
        requirements: &GpuRequirements,
        generation: u32,
    ) -> Result<Self, GpuError> {
        let start = Instant::now();
        #[cfg(not(target_arch = "wasm32"))]
        let _egl = wgpu::Instance::enabled_backend_features().contains(wgpu::Backends::GL)
            .then(|| EglAccess::enter(instance));
        let mut adapters: Vec<wgpu::Adapter> = crate::wait::block_on(instance.enumerate_adapters(wgpu::Backends::all()))
            .into_iter()
            .filter(|adapter| surface.is_none_or(|surface| adapter.is_surface_supported(surface)))
            .collect();
        tracing::debug!(target: STARTUP_LOG, "枚举 GPU 适配器（{} 个能用）：{:.1} ms", adapters.len(), start.elapsed().as_secs_f64() * 1000.0);
        let mut candidates: Vec<Candidate> = adapters.iter().map(|a| Candidate::of(&a.get_info(), display)).collect();
        let (chosen, failed) = choose(&candidates, preference, |i| open_device(&adapters[i], requirements));
        let mut tried: Vec<(GpuInfo, String)> =
            failed.into_iter().map(|(i, reason)| (GpuInfo::of(&adapters[i].get_info()), reason)).collect();
        let mut chosen = chosen.map(|(i, device)| {
            candidates.swap_remove(i);
            (adapters.swap_remove(i), device)
        });
        drop_gl_adapters(&mut adapters, &candidates);
        // 枚举出来的都不行：让 wgpu 按表面直接找（有的后端只有带着表面才找得到适配器），先硬件再软件
        if chosen.is_none() {
            let power = match preference {
                GpuPreference::HighPerformance => wgpu::PowerPreference::HighPerformance,
                _ => wgpu::PowerPreference::LowPower,
            };
            for fallback in [false, true] {
                if preference == GpuPreference::Software && !fallback {
                    continue;
                }
                let options = wgpu::RequestAdapterOptions {
                    power_preference: power,
                    force_fallback_adapter: fallback,
                    compatible_surface: surface,
                    ..Default::default()
                };
                let Ok(adapter) = crate::wait::block_on(instance.request_adapter(&options)) else { continue };
                let info = GpuInfo::of(&adapter.get_info());
                if tried.iter().any(|(t, _)| *t == info) || (preference == GpuPreference::Software && info.kind != GpuKind::Software) {
                    continue;
                }
                match open_device(&adapter, requirements) {
                    Ok(device) => {
                        chosen = Some((adapter, device));
                        break;
                    }
                    Err(reason) => tried.push((info, reason)),
                }
            }
        }
        let Some((adapter, (device, queue))) = chosen else {
            return Err(if tried.is_empty() { GpuError::NoAdapter { preference } } else { GpuError::Unusable(tried) });
        };
        let info = GpuInfo::of(&adapter.get_info());
        for (skipped, reason) in &tried {
            tracing::warn!("GPU：跳过 {skipped}：{reason}");
        }
        tracing::info!(gpu = %info, "选中的 GPU");
        let lost = Arc::new(AtomicBool::new(false));
        let (flag, name) = (lost.clone(), info.to_string());
        device.set_device_lost_callback(move |reason, message| {
            flag.store(true, Ordering::Release);
            tracing::error!("GPU 设备丢失（{name}，{reason:?}）：{message}");
        });
        let errors = Arc::new(AtomicU64::new(0));
        let (count, name) = (errors.clone(), info.to_string());
        // 没被错误范围接住的错误：wgpu 默认 panic，界面因为一个缓冲建坏了就整个退出不值得。记下来接着跑：
        // 出错的资源 wgpu 标成无效，用到它的绘制不画，下一帧照常
        device.on_uncaptured_error(Arc::new(move |error| {
            count.fetch_add(1, Ordering::Relaxed);
            log_uncaptured(&name, &error);
        }));
        let granted_limits = device.limits();
        let granted_features = device.features();
        scene::set_max_texture_size(granted_limits.max_texture_dimension_2d);
        let disk = crate::disk_cache::DiskCache::open(&adapter, &device);
        if let Ok(mut active) = ACTIVE.lock() {
            *active = Some(info.clone());
        }
        if let Ok(mut caps) = ACTIVE_CAPABILITIES.lock() {
            *caps = Some((granted_features, granted_limits));
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        // 枚举时每个适配器都建了一份设备（DX12）、一份实例（Vulkan）：没用上的放掉要几百毫秒（这台机器上 8 个适配器约 450 毫秒），
        // 不放在启动的路上，交给后台线程
        if !adapters.is_empty() {
            release_in_background(move || drop(adapters));
        }
        Ok(Self {
            adapter,
            device,
            queue,
            info,
            lost,
            errors,
            instance: instance.clone(),
            preference,
            requirements: requirements.clone(),
            display,
            id,
            generation,
            created: Instant::now(),
            #[cfg(not(target_arch = "wasm32"))]
            releasing_gl: None,
            successor: Mutex::new(None),
            modules: Arc::default(),
            disk,
        })
    }

    /// 设备丢失了（驱动重置、显卡被拔掉、休眠唤醒后驱动出错……）：之后在它上面的操作都没有效果
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// 已知设备丢失后应拒绝回读。后端可以忽略对失效设备的命令，也可能不再发送校验错误。
    pub(crate) fn check_readback(&self) -> Result<(), &'static str> {
        if !self.is_lost() {
            return Ok(());
        }
        self.errors.fetch_add(1, Ordering::Relaxed);
        tracing::error!("设备已丢失，不能回读像素");
        Err("设备已丢失，不能回读像素")
    }

    /// 这个设备上没被错误范围接住的错误数（校验错误、显存不足、驱动内部错误）和因设备丢失被拒绝的回读次数。
    /// 每个都已经用 `tracing::error!` 记下，不会 panic；测试里查它是不是 0，检查器里显示它
    pub fn error_count(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }

    /// 设备丢失后重新创建（按原来的偏好重新选适配器）。几个窗口同时发现丢失时共用同一个新设备；
    /// 拿着更早的设备来问时，顺着接班的设备找到最新的（中间的也丢失了就接着重新创建）。
    /// 重新创建出来的设备用过 30 秒以后再丢失（休眠唤醒、驱动复位或更新）照常再建；
    /// 不到这么久就又丢失时返回 [`GpuError::LostAgain`]，不再重试。
    /// 调用方要用新设备重建自己的渲染器、重新配置表面、重新上传图集和图片
    pub fn recover(&self, surface: Option<&wgpu::Surface<'_>>) -> Result<Arc<Gpu>, GpuError> {
        self.recover_at(surface, Instant::now())
    }

    /// [`Gpu::recover`]，`now` 是此刻（测试里拿它模拟设备已经用了一阵）
    fn recover_at(&self, surface: Option<&wgpu::Surface<'_>>, now: Instant) -> Result<Arc<Gpu>, GpuError> {
        let mut successor = self.successor.lock().unwrap_or_else(|e| e.into_inner());
        let result = match successor.as_ref() {
            Some(result) => result.clone(),
            None => {
                let result = if self.generation > 0 && now.saturating_duration_since(self.created) < STABLE_AFTER {
                    Err(GpuError::LostAgain)
                } else {
                    tracing::info!("GPU：重新创建设备");
                    Self::open(&self.instance, surface, self.preference, self.display, &self.requirements, self.generation + 1).map(Arc::new)
                };
                *successor = Some(result.clone());
                result
            }
        };
        drop(successor);
        match result {
            // 接班的设备后来也丢失了：接着找它的接班
            Ok(next) if next.is_lost() => next.recover_at(surface, now),
            other => other,
        }
    }

    /// 选适配器时的偏好
    pub fn preference(&self) -> GpuPreference {
        self.preference
    }

    /// 建设备时声明的能力要求
    pub fn requirements(&self) -> &GpuRequirements {
        &self.requirements
    }
}

impl Drop for Gpu {
    /// 设备不用了：管线缓存存一次盘；后台还在放的适配器、设备放完了才销毁这个设备（[`release_in_background`]）
    fn drop(&mut self) {
        if let Some(disk) = &self.disk {
            disk.save();
        }
        wait_for_background_releases();
        #[cfg(not(target_arch = "wasm32"))]
        if self.info.backend == GpuBackend::Gl {
            self.releasing_gl = Some(EglAccess::enter(&self.instance));
        }
    }
}

// EGL 的枚举锁只覆盖驱动调用，不覆盖返回后的适配器析构。不同调用者可能持有
// 同一实例的不同克隆；按实例身份互斥枚举、选设备和 GL 资源释放，不在全局锁内调用驱动。
#[cfg(not(target_arch = "wasm32"))]
static SELECTING: (Mutex<Vec<wgpu::Instance>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

#[cfg(not(target_arch = "wasm32"))]
struct EglAccess(wgpu::Instance);

#[cfg(not(target_arch = "wasm32"))]
impl EglAccess {
    fn enter(instance: &wgpu::Instance) -> Self {
        let (list, available) = &SELECTING;
        let held = list.lock().unwrap_or_else(|e| e.into_inner());
        let mut held = available.wait_while(held, |v| v.contains(instance)).unwrap_or_else(|e| e.into_inner());
        held.push(instance.clone());
        Self(instance.clone())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for EglAccess {
    fn drop(&mut self) {
        let (list, available) = &SELECTING;
        list.lock().unwrap_or_else(|e| e.into_inner()).retain(|instance| *instance != self.0);
        available.notify_all();
    }
}

// 同一实例多次枚举得到的 GL 适配器共享 EGL 上下文。wgpu-hal 在析构时会把它绑定到
// 当前线程；如果交给后台线程，就会和下一次枚举或设备恢复争用上下文（EGL_BAD_ACCESS）。
// 按倒序移除，避免交换时打乱尚未检查的索引。其他后端仍可在后台释放。
fn drop_gl_adapters<A>(adapters: &mut Vec<A>, candidates: &[Candidate]) {
    for (i, candidate) in candidates.iter().enumerate().rev() {
        if candidate.backend == wgpu::Backend::Gl {
            adapters.swap_remove(i);
        }
    }
}

/// 后台线程上还有几批 GPU 对象在放（[`release_in_background`]），放完一批时通知等着的
static RELEASING: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

thread_local! {
    /// 这是 [`release_in_background`] 开的线程
    static RELEASE_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// 在后台线程上放掉 GPU 对象（`release` 里丢掉它们）：没用上的适配器、提前建好的设备，放掉要几十到几百毫秒，不挡调用的线程。
/// [`Gpu`] 丢掉时先等这些线程放完再销毁设备：Windows 上一个线程销毁设备、另一个线程同时放掉同一块显卡的适配器时，
/// D3D12 运行时和驱动（NVIDIA）各拿着一把锁等对方，两个线程都停住、进程退不出去。
/// 开不了线程时 `release` 不调用，它拿着的对象就地丢掉
pub fn release_in_background(release: impl FnOnce() + Send + 'static) {
    *RELEASING.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    let releasing = Releasing;
    let _ = std::thread::Builder::new().name("释放适配器".into()).spawn(move || {
        let _releasing = releasing;
        RELEASE_THREAD.set(true);
        release();
    });
}

/// 一批在放的：丢掉时（放完、放的时候 panic、线程没开起来）计数减一，通知等着的
struct Releasing;

impl Drop for Releasing {
    fn drop(&mut self) {
        let (count, finished) = &RELEASING;
        *count.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        finished.notify_all();
    }
}

/// 等 [`release_in_background`] 交出的都放完；在放的线程上丢掉设备时不等（等的是自己）
fn wait_for_background_releases() {
    if RELEASE_THREAD.get() {
        return;
    }
    let (count, finished) = &RELEASING;
    let mut count = count.lock().unwrap_or_else(|e| e.into_inner());
    while *count > 0 {
        count = finished.wait(count).unwrap_or_else(|e| e.into_inner());
    }
}

/// 记一个没被错误范围接住的 GPU 错误
fn log_uncaptured(gpu: &str, error: &wgpu::Error) {
    match error {
        wgpu::Error::OutOfMemory { source } => tracing::error!("GPU 显存不足（{gpu}）：{source}"),
        wgpu::Error::Validation { description, .. } => tracing::error!("GPU 校验错误（{gpu}），出错的资源不画：{description}"),
        wgpu::Error::Internal { description, .. } => tracing::error!("GPU 内部错误（{gpu}）：{description}"),
    }
}

/// 最近一次选中的适配器（性能测量、检查器里显示）；还没有设备时为 `None`
pub fn active_adapter() -> Option<GpuInfo> {
    ACTIVE.lock().ok()?.clone()
}

/// 最近一次建好的逻辑设备实际拿到的 GPU 特性集合；尚未创建设备时为 `None`
pub fn granted_features() -> Option<wgpu::Features> {
    ACTIVE_CAPABILITIES.lock().ok()?.as_ref().map(|(features, _)| *features)
}

/// 最近一次建好的逻辑设备实际拿到的 GPU 限额；尚未创建设备时为 `None`
pub fn granted_limits() -> Option<wgpu::Limits> {
    ACTIVE_CAPABILITIES.lock().ok()?.as_ref().map(|(_, limits)| limits.clone())
}

static ACTIVE: Mutex<Option<GpuInfo>> = Mutex::new(None);
static ACTIVE_CAPABILITIES: Mutex<Option<(wgpu::Features, wgpu::Limits)>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(0);
/// 重新创建出来的设备用了这么久以后再丢失，算一次新的意外（休眠唤醒、驱动复位、驱动更新），照常再建；
/// 刚建好不到这么久就又丢失，多半是驱动或显卡本身坏了，不再重试（不然一直在重建、闪烁）
const STABLE_AFTER: Duration = Duration::from_secs(30);

/// 在一个适配器上要设备：能力按默认的与应用要求的合并，适配器达不到的项按它实际的（软件、老显卡）；
/// 达不到渲染器最低要求或缺少应用声明的必须特性时不要。要设备失败时逐级去掉可选功能再试。
/// 能力打了折扣的设备先在错误范围里建一次渲染器，建不起来（着色器、绑定超出能力）就算这个适配器不能用
fn open_device(adapter: &wgpu::Adapter, requirements: &GpuRequirements) -> Result<(wgpu::Device, wgpu::Queue), String> {
    let start = Instant::now();
    let result = request_device(adapter, requirements);
    let outcome = if result.is_ok() { "成功" } else { "失败" };
    tracing::debug!(target: STARTUP_LOG, "打开 {}（{outcome}）：{:.1} ms", GpuInfo::of(&adapter.get_info()), start.elapsed().as_secs_f64() * 1000.0);
    result
}

/// 启动时选适配器、要设备的耗时记在这个目标下（debug 级别），和运行时的启动分段计时同一个目标
const STARTUP_LOG: &str = "aureole::startup";

/// 同时活着的绑定组里最多有多少个非采样器的绑定（`max_non_sampler_bindings`）。只有 DX12 看它：wgpu 按它建着色器可见的
/// 描述符堆，建设备时一次分配。默认的 100 万个在 N 卡上每个 32 字节、约 30MB 显存（核显上是系统内存）；渲染器的绑定组
/// 一个窗口只有几个，加上每张单独纹理的大图、每张离屏纹理各一两个（数量受图片缓存、分组缓存的预算限制），远到不了这个数
const MAX_NON_SAMPLER_BINDINGS: u32 = 65_536;

/// 要设备时要的能力：默认的，适配器达不到的项按它实际的；描述符堆按 [`MAX_NON_SAMPLER_BINDINGS`] 要
fn wanted_limits(adapter: &wgpu::Limits) -> wgpu::Limits {
    let mut limits = wgpu::Limits::default().or_worse_values_from(adapter);
    limits.max_non_sampler_bindings = limits.max_non_sampler_bindings.min(MAX_NON_SAMPLER_BINDINGS);
    limits
}

/// wgpu 的分配器（Vulkan、DX12）向驱动要的整块显存多大：显卡本地的块 8–16MB，CPU 可见的块 wgpu 按一半算（4–8MB）。
///
/// 界面的每笔分配都很小，块要大了就有很多空着，块里还剩一笔分配就还不回去。`Performance` 档起步就是 128MB、64MB；
/// `MemoryUsage` 档从 8MB、4MB 起，最大长到 64MB、32MB，一千张图的页面 wgpu 向驱动要了 120MB、只用了 40MB。
/// CPU 可见的块就是任务管理器里的"共享 GPU 内存"，也算进进程的内存。最大只到 16MB、8MB 以后同一个页面要了 77MB，
/// 进程的内存少 30MB 上下；起步的块没变，启动一样快。再小（4–8MB）就不行：每帧上传多时一次写入放不进一块，
/// 每帧都要单独向驱动要，4 万张卡片同时动时编码慢到 4 倍。Metal 不看这个设置
fn memory_hints() -> wgpu::MemoryHints {
    wgpu::MemoryHints::Manual { suballocated_device_memory_block_size: 8 << 20..16 << 20 }
}

/// 路径追踪搭配硬件光线查询一起按需请求的贴图绑定数组能力（适配器支持哪些就开哪些）
const RAY_TRACING_BINDING_FEATURES: wgpu::Features = wgpu::Features::TEXTURE_BINDING_ARRAY
    .union(wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING)
    .union(wgpu::Features::PARTIALLY_BOUND_BINDING_ARRAY);

/// 光追预设包含的全部可选特性（硬件光线查询 + 贴图绑定数组）
const RAY_TRACING_FEATURES: wgpu::Features = wgpu::Features::EXPERIMENTAL_RAY_QUERY.union(RAY_TRACING_BINDING_FEATURES);

/// 合并应用声明的要求与门面特性预设（`ray-tracing` 特性将光追和绑定数组加入可选特性并允许试验性能力）
fn effective_requirements(requirements: &GpuRequirements) -> GpuRequirements {
    #[cfg(feature = "ray-tracing")]
    {
        let mut eff = requirements.clone();
        eff.optional_features |= RAY_TRACING_FEATURES;
        eff.allow_experimental = true;
        eff
    }
    #[cfg(not(feature = "ray-tracing"))]
    {
        requirements.clone()
    }
}

/// 合并应用请求的自定义限额与基础限额，裁剪到适配器实际支持的上限；
/// 若应用没有显式改写 `max_non_sampler_bindings`（保持为 `wgpu::Limits::default()` 的 100 万），保留框架的描述符堆上限
fn merge_requested_limits(base: &wgpu::Limits, adapter: &wgpu::Limits, requested: Option<&wgpu::Limits>) -> wgpu::Limits {
    let Some(req) = requested else {
        return base.clone();
    };
    let mut limits = base.clone().or_better_values_from(req).or_worse_values_from(adapter);
    let default_non_sampler = wgpu::Limits::default().max_non_sampler_bindings;
    if req.max_non_sampler_bindings == default_non_sampler {
        limits.max_non_sampler_bindings = base.max_non_sampler_bindings;
    }
    limits
}

/// 按实际启用的光追/绑定数组特性从适配器补齐对应限额（与已有自定义限额取较好值，避免 0 限额被校验拒绝）
fn apply_feature_limits(base: &wgpu::Limits, adapter: &wgpu::Limits, features: wgpu::Features) -> wgpu::Limits {
    let has_rq = features.contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY);
    let mut limits = if has_rq {
        let accel = base.clone().using_acceleration_structure_values(adapter.clone());
        base.clone().or_better_values_from(&accel).or_worse_values_from(adapter)
    } else {
        base.clone()
    };
    if features.contains(wgpu::Features::TEXTURE_BINDING_ARRAY) {
        limits.max_binding_array_elements_per_shader_stage =
            limits.max_binding_array_elements_per_shader_stage.max(adapter.max_binding_array_elements_per_shader_stage);
        limits.max_binding_array_sampler_elements_per_shader_stage =
            limits.max_binding_array_sampler_elements_per_shader_stage.max(adapter.max_binding_array_sampler_elements_per_shader_stage);
        if has_rq {
            limits.max_binding_array_acceleration_structure_elements_per_shader_stage = limits
                .max_binding_array_acceleration_structure_elements_per_shader_stage
                .max(adapter.max_binding_array_acceleration_structure_elements_per_shader_stage);
        }
    }
    limits
}

/// 在 CPU 上跑的软件适配器（lavapipe、WARP 这类）不当作可选特性开的能力：它们的“硬件”光线查询本来就是模拟的，
/// 不比着色器里的包围盒树求交快；Mesa 25.2 的 lavapipe 执行任何光线查询都会段错误（最简单的一个方块也崩）。
/// 应用把它列为必须特性时照给，由应用自己负责
const SOFTWARE_ADAPTER_SKIPPED_OPTIONAL: wgpu::Features = wgpu::Features::EXPERIMENTAL_RAY_QUERY;

/// 检查适配器是否满足应用要求的必须特性与试验性特性授权，规划按降级顺序排列的 `(features, limits, experimental)` 尝试序列。
/// `software`：适配器在 CPU 上跑，可选特性里去掉 [`SOFTWARE_ADAPTER_SKIPPED_OPTIONAL`]
fn plan_device_attempts(
    adapter_features: wgpu::Features,
    software: bool,
    adapter_limits: &wgpu::Limits,
    base_limits: &wgpu::Limits,
    default_optional: wgpu::Features,
    requirements: &GpuRequirements,
) -> Result<Vec<(wgpu::Features, wgpu::Limits, bool)>, String> {
    let eff = effective_requirements(requirements);
    let exp_mask = wgpu::Features::all_experimental_mask();
    let req = eff.required_features;
    let disallowed_req = req & exp_mask;
    if !eff.allow_experimental && !disallowed_req.is_empty() {
        return Err(format!("需要试验性 GPU 特性 {disallowed_req:?}，但未开启 allow_experimental"));
    }
    let missing = req - adapter_features;
    if !missing.is_empty() {
        return Err(format!("缺少必须的 GPU 特性：{missing:?}"));
    }

    let optional_capable = if software { adapter_features - SOFTWARE_ADAPTER_SKIPPED_OPTIONAL } else { adapter_features };
    let granted_default_opt = optional_capable & default_optional;
    let app_opt = if eff.allow_experimental { eff.optional_features } else { eff.optional_features - exp_mask };
    let granted_app_opt = optional_capable & app_opt;
    let all_opt = granted_default_opt | granted_app_opt;
    let exp_opt = all_opt & exp_mask;
    let stable_opt = all_opt - exp_mask;

    let merged_limits = merge_requested_limits(base_limits, adapter_limits, eff.limits.as_ref());
    let mut attempts: Vec<(wgpu::Features, wgpu::Limits, bool)> = Vec::new();
    let mut push = |features: wgpu::Features, limits_base: &wgpu::Limits| {
        let limits = apply_feature_limits(limits_base, adapter_limits, features);
        let experimental = features.intersects(exp_mask);
        if !attempts.iter().any(|(f, l, e)| *f == features && l == &limits && *e == experimental) {
            attempts.push((features, limits, experimental));
        }
    };

    // 1. 完整能力（必须 + 稳定可选 + 试验性可选 + 应用自定义限额）
    push(req | stable_opt | exp_opt, &merged_limits);
    // 2. 去掉试验性可选特性（仅当必须特性本身不包含试验性特性时可退回）
    if !exp_opt.is_empty() && !req.intersects(exp_mask) {
        push(req | stable_opt, &merged_limits);
    }
    // 3. 退回到框架默认可选特性 + 必须特性 + 基础限额
    push(req | granted_default_opt, base_limits);
    // 4. 退回到仅必须特性 + 基础限额
    push(req, base_limits);

    Ok(attempts)
}

fn request_device(adapter: &wgpu::Adapter, requirements: &GpuRequirements) -> Result<(wgpu::Device, wgpu::Queue), String> {
    let adapter_limits = adapter.limits();
    let base_limits = wanted_limits(&adapter_limits);
    let downlevel = adapter.get_downlevel_capabilities();
    if let Some(reason) = unmet_requirements(&base_limits, downlevel.flags) {
        return Err(reason);
    }
    let mut default_wanted = OPTIONAL_FEATURES;
    if direct_upload(&adapter.get_info()) {
        default_wanted |= wgpu::Features::MAPPABLE_PRIMARY_BUFFERS;
    }
    let software = adapter.get_info().device_type == wgpu::DeviceType::Cpu;
    let attempts = plan_device_attempts(adapter.features(), software, &adapter_limits, &base_limits, default_wanted, requirements)?;
    let mut error = String::new();
    for (features, limits, use_experimental) in attempts {
        let experimental_features = if use_experimental {
            // SAFETY: 仅在应用显式开启 `GpuRequirements::allow_experimental`（或启用 `gpu-ray-tracing` 预设）
            // 且适配器报告支持对应试验性特性时才启用；若建设备失败会按退路序列回退到非试验性配置。
            unsafe { wgpu::ExperimentalFeatures::enabled() }
        } else {
            wgpu::ExperimentalFeatures::disabled()
        };
        let descriptor = wgpu::DeviceDescriptor {
            label: Some("device"),
            required_features: features,
            required_limits: limits,
            experimental_features,
            memory_hints: memory_hints(),
            ..Default::default()
        };
        match crate::wait::block_on(adapter.request_device(&descriptor)) {
            Ok((device, queue)) => {
                let full = downlevel.flags.contains(wgpu::DownlevelFlags::compliant()) && base_limits == wanted_limits(&wgpu::Limits::default());
                if !full && let Some(reason) = probe(&device) {
                    return Err(reason);
                }
                return Ok((device, queue));
            }
            Err(e) => error = e.to_string(),
        }
    }
    Err(format!("创建设备失败：{error}"))
}

/// 在错误范围里建一次渲染器，编译窗口第一帧、分组和模糊要的管线，出错时返回原因
fn probe(device: &wgpu::Device) -> Option<String> {
    use crate::pipeline::Entry;
    use scene::ShaderFeatures;
    let start = Instant::now();
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut renderer = crate::Renderer::new(device, wgpu::TextureFormat::Bgra8UnormSrgb);
    renderer.compile(
        device,
        &[
            (Entry::Quad, wgpu::TextureFormat::Bgra8UnormSrgb, ShaderFeatures::NONE),
            (Entry::Quad, crate::encoder::OFFSCREEN, ShaderFeatures::NONE),
            (Entry::Blur, crate::encoder::OFFSCREEN, ShaderFeatures::NONE),
        ],
    );
    drop(renderer);
    let error = crate::wait::block_on(scope.pop()).map(|e| format!("渲染器建不起来：{e}"));
    tracing::debug!(target: STARTUP_LOG, "能力打了折扣的设备：试建一次渲染器 {:.1} ms", start.elapsed().as_secs_f64() * 1000.0);
    error
}

/// 渲染器对设备的最低要求（绑定组、存储缓冲、纹理大小、顶点着色器读存储缓冲）；满足时为 `None`
pub(crate) fn unmet_requirements(limits: &wgpu::Limits, flags: wgpu::DownlevelFlags) -> Option<String> {
    let checks = [
        (limits.max_bind_groups >= 4, "绑定组少于 4 个"),
        (limits.max_storage_buffers_per_shader_stage >= 3, "每个着色器阶段的存储缓冲少于 3 个"),
        (limits.max_sampled_textures_per_shader_stage >= 8, "每个着色器阶段的纹理少于 8 张"),
        (limits.max_texture_dimension_2d >= 2048, "纹理边长上限小于 2048"),
        (flags.contains(wgpu::DownlevelFlags::VERTEX_STORAGE), "顶点着色器不能读存储缓冲"),
    ];
    let unmet: Vec<&str> = checks.iter().filter(|(ok, _)| !ok).map(|(_, reason)| *reason).collect();
    (!unmet.is_empty()).then(|| format!("能力不够：{}", unmet.join("、")))
}

/// 排先后时看适配器的后端、种类，是不是平台原生的后端，驱动不驱动窗口所在的显示器
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub backend: wgpu::Backend,
    pub kind: GpuKind,
    /// 这个平台原生的图形接口（Windows 上 Vulkan 不是，DX12 是；别的平台都算是）
    pub native: bool,
    /// 驱动窗口所在的显示器；不知道是哪块时是 `None`
    pub on_display: Option<bool>,
}

impl Candidate {
    fn of(info: &wgpu::AdapterInfo, display: Option<DisplayGpu>) -> Self {
        let native = !(cfg!(target_os = "windows") && info.backend == wgpu::Backend::Vulkan);
        let on_display = display.map(|d| d.vendor == info.vendor && d.device == info.device);
        Self { backend: info.backend, kind: GpuKind::of(info.device_type), native, on_display }
    }
}

/// 试适配器的先后（`candidates` 的下标）。不考虑的（不是真正的图形后端；只要软件渲染时的硬件适配器）不在里面
pub(crate) fn try_order(candidates: &[Candidate], preference: GpuPreference) -> Vec<usize> {
    let mut order: Vec<(usize, RankKey)> =
        candidates.iter().enumerate().filter_map(|(i, c)| rank(*c, preference).map(|key| (i, key))).collect();
    order.sort_by_key(|&(i, key)| (key, i));
    order.into_iter().map(|(i, _)| i).collect()
}

/// 打不开的适配器：下标和原因，按试的先后
pub(crate) type Failures = Vec<(usize, String)>;

/// 按 [`try_order`] 的先后逐个打开（`open` 收到下标），第一个成功的胜出。返回胜出的下标和结果，以及打不开的
pub(crate) fn choose<D>(
    candidates: &[Candidate],
    preference: GpuPreference,
    mut open: impl FnMut(usize) -> Result<D, String>,
) -> (Option<(usize, D)>, Failures) {
    let mut failed = Vec::new();
    for i in try_order(candidates, preference) {
        match open(i) {
            Ok(device) => return (Some((i, device)), failed),
            Err(reason) => failed.push((i, reason)),
        }
    }
    (None, failed)
}

/// 排序键：(次要后端, 软件, 省电时不驱动窗口所在的显示器, 种类, 不是原生后端)，越小越先
type RankKey = (u8, u8, u8, u8, u8);

/// 一个候选的 [`RankKey`]；不考虑的是 `None`
fn rank(candidate: Candidate, preference: GpuPreference) -> Option<RankKey> {
    let secondary = match candidate.backend {
        wgpu::Backend::Metal | wgpu::Backend::Dx12 | wgpu::Backend::Vulkan => false,
        wgpu::Backend::Gl => true,
        _ => return None,
    };
    let software = candidate.kind == GpuKind::Software;
    if preference == GpuPreference::Software && !software {
        return None;
    }
    let kind = match (candidate.kind, preference) {
        (GpuKind::Discrete, GpuPreference::HighPerformance) | (GpuKind::Integrated, GpuPreference::LowPower) => 0,
        (GpuKind::Integrated | GpuKind::Discrete, _) => 1,
        (GpuKind::Other, _) => 2,
        (GpuKind::Virtual, _) => 3,
        (GpuKind::Software, _) => 4,
    };
    let off_display = preference == GpuPreference::LowPower && candidate.on_display == Some(false);
    Some((u8::from(secondary), u8::from(software), u8::from(off_display), kind, u8::from(!candidate.native)))
}
