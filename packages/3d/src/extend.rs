//! 扩展口：应用和可选模块不改渲染器就能加进来的东西。
//!
//! - [`FrameDriver`]：每帧在渲染线程上推进一次（动画、粒子、自转……），返回 `true` 期间视口连续出帧；
//! - [`CustomPassHook`]：在几何通道之后或色调映射之后插入自己写的 `wgpu` 通道（剖切、点云、叠加的辅助线……）。
//!
//! 官方的动画、粒子、变换手柄也是用这两个口子接进来的，和应用自己写的没有区别。

use aureole::gpu::wgpu;

use crate::camera::{Camera3D, OrbitCamera};
use crate::math::Mat4;
use crate::scene::Scene3D;

/// 每帧在渲染线程上推进一次的东西
pub trait FrameDriver: Send + 'static {
    /// 可选的外部通知源。挂到视口时自动登记，卸载时解除。
    fn wake_source(&self) -> Option<&crate::ViewportWake> {
        None
    }

    /// 按帧时间推进。多个视口共用状态时可用 [`crate::FrameClock`] 去重。返回 `true` 表示还在动，视口继续连续出帧；
    /// 所有推进器都返回 `false`、相机也停稳以后视口不再出帧
    fn advance(&mut self, scene: &Scene3D, camera: &OrbitCamera, time: crate::FrameTime) -> bool;
}

/// 闭包 `|scene, camera, dt, elapsed| -> bool` 就是一个推进器
impl<F> FrameDriver for F
where
    F: FnMut(&Scene3D, &OrbitCamera, f32, f32) -> bool + Send + 'static,
{
    fn advance(&mut self, scene: &Scene3D, camera: &OrbitCamera, time: crate::FrameTime) -> bool {
        self(scene, camera, time.delta_seconds, time.elapsed.as_secs_f32())
    }
}

/// 自定义通道插在哪
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CustomPassStage {
    /// 深度预通道之后；若当前帧没有单独的深度预通道（常规前向光栅），则执行在不透明几何通道之前
    AfterDepthPrepass,
    /// 不透明几何通道之后、透射与半透明通道之前（线性 HDR，反向深度已含全部不透明物体）
    AfterOpaque,
    /// 透射与半透明几何通道之后、时间抗锯齿（TAA）解析与后处理之前（线性 HDR，反向深度）
    AfterTransparent,
    /// 全部几何（含时间抗锯齿解析）画完之后、后处理（SSAO / SSR / Bloom）之前（线性 HDR，反向深度；
    /// 未开启时间抗锯齿时与 [`Self::AfterTransparent`] 处于同一位置，保留以兼容既有扩展）
    AfterGeometry,
    /// 后处理（SSAO / SSR / Bloom）完成之后、色调映射之前（线性 HDR）
    BeforeTonemap,
    /// 色调映射与选中轮廓之后、直接画在视口的输出上（适合屏幕空间叠加与变换手柄）
    AfterTonemap,
}

/// 自定义通道的 GPU 时间戳计时帮手（通过 [`CustomPassContext::timer`] 获取）。
///
/// 当设备启用了 `TIMESTAMP_QUERY` 时，可为自定义渲染通道或计算通道分配一对开始/结束时间戳，
/// 异步读回后的 GPU 毫秒数会自动按名称汇总进 [`crate::RenderStats3D::pass_timings`]；
/// 未启用时间戳查询时所有方法均返回 `None`，零开销。
pub struct PassTimerHelper<'a> {
    query_set: Option<&'a wgpu::QuerySet>,
    base_index: u32,
    names: Option<&'a mut Vec<String>>,
    pass_count: Option<&'a mut u32>,
    max_passes: u32,
}

impl<'a> PassTimerHelper<'a> {
    pub(crate) fn disabled() -> Self {
        Self { query_set: None, base_index: 0, names: None, pass_count: None, max_passes: 0 }
    }

    pub(crate) fn from_parts(
        query_set: &'a wgpu::QuerySet,
        base_index: u32,
        names: &'a mut Vec<String>,
        pass_count: &'a mut u32,
        max_passes: u32,
    ) -> Self {
        Self { query_set: Some(query_set), base_index, names: Some(names), pass_count: Some(pass_count), max_passes }
    }

    /// 当前帧是否启用了 GPU 时间戳计时
    pub fn is_enabled(&self) -> bool {
        self.query_set.is_some()
    }

    /// 分配一对 `(query_set, begin_index, end_index)` 时间戳槽位（可供任意 `wgpu` 通道或自定义查询使用）
    pub fn allocate_pair(&mut self, name: impl Into<String>) -> Option<(&'a wgpu::QuerySet, u32, u32)> {
        let query_set = self.query_set?;
        let names = self.names.as_deref_mut()?;
        let count = self.pass_count.as_deref_mut()?;
        if *count >= self.max_passes {
            return None;
        }
        let begin = self.base_index + *count * 2;
        let end = begin + 1;
        *count += 1;
        names.push(name.into());
        Some((query_set, begin, end))
    }

    /// 为一个渲染通道分配开始/结束时间戳写入参数，直接传给 `wgpu::RenderPassDescriptor::timestamp_writes`
    pub fn render_pass_writes(&mut self, name: impl Into<String>) -> Option<wgpu::RenderPassTimestampWrites<'a>> {
        let (query_set, begin, end) = self.allocate_pair(name)?;
        Some(wgpu::RenderPassTimestampWrites {
            query_set,
            beginning_of_pass_write_index: Some(begin),
            end_of_pass_write_index: Some(end),
        })
    }

    /// 为一个计算通道分配开始/结束时间戳写入参数，直接传给 `wgpu::ComputePassDescriptor::timestamp_writes`
    pub fn compute_pass_writes(&mut self, name: impl Into<String>) -> Option<wgpu::ComputePassTimestampWrites<'a>> {
        let (query_set, begin, end) = self.allocate_pair(name)?;
        Some(wgpu::ComputePassTimestampWrites {
            query_set,
            beginning_of_pass_write_index: Some(begin),
            end_of_pass_write_index: Some(end),
        })
    }
}

/// 传给 [`CustomPassHook::encode`] 的这一帧
#[non_exhaustive]
pub struct CustomPassContext<'a> {
    /// 视口看着的场景
    pub scene: &'a Scene3D,
    /// GPU 设备
    pub device: &'a wgpu::Device,
    /// 命令队列
    pub queue: &'a wgpu::Queue,
    /// 这一帧的命令编码器（和界面同一次提交）
    pub encoder: &'a mut wgpu::CommandEncoder,
    /// 当前阶段推荐画到的目标（`AfterTonemap` 是视口的输出，其余阶段是线性 HDR）
    pub color_view: &'a wgpu::TextureView,
    /// `color_view` 的格式
    pub color_format: wgpu::TextureFormat,
    /// 解析后的线性 HDR 颜色视图（`Rgba16Float`，全阶段可读）
    pub hdr_view: &'a wgpu::TextureView,
    /// 反向深度的深度模板全视图（`Depth32FloatStencil8` 或回退 `Depth24PlusStencil8`；色调映射之前且单采样时可用作深度附件）
    pub depth_view: Option<&'a wgpu::TextureView>,
    /// 反向深度的仅深度只读视图（`TextureAspect::DepthOnly`；单采样时可直接作为 `texture_depth_2d` 采样，多重采样时为多重采样深度）
    pub depth_sample_view: &'a wgpu::TextureView,
    /// 世界空间法线视图（`Rgba16Float`，`xyz` 为世界空间着色法线、`w` 为粗糙度）：
    /// 仅在本帧运行了混合光追 G-Buffer 预通道时提供；常规纯前向光栅不额外建法线缓冲，为 `None`
    pub normal_view: Option<&'a wgpu::TextureView>,
    /// 屏幕空间运动矢量视图（`Rg16Float`，单位为 UV 差值）：仅在开启 `Antialiasing::Taa` 时提供
    pub motion_view: Option<&'a wgpu::TextureView>,
    /// 当前帧 GPU 通道时间戳计时帮手（未开启 `TIMESTAMP_QUERY` 时零开销返回 `None`）
    pub timer: PassTimerHelper<'a>,
    /// 目标的物理像素尺寸
    pub size: [u32; 2],
    /// 这一帧的相机
    pub camera: Camera3D,
    /// 这一帧的 `projection * view`
    pub view_proj: Mat4,
    /// 视口出帧以来的累计秒数
    pub time: f32,
}

/// 自己写的渲染或计算通道
pub trait CustomPassHook: Send + 'static {
    /// 可选的外部通知源。挂到视口时自动登记，卸载时解除。
    fn wake_source(&self) -> Option<&crate::ViewportWake> {
        None
    }

    /// 插在哪
    fn stage(&self) -> CustomPassStage;
    /// 往 `cx.encoder` 里编码通道
    fn encode(&mut self, cx: &mut CustomPassContext<'_>);
}

struct ClosurePass<F> {
    stage: CustomPassStage,
    encode: F,
}

/// 用捕获状态的闭包注册渲染或计算通道。相同阶段按注册顺序执行。
pub fn render_pass<F>(stage: CustomPassStage, encode: F) -> impl CustomPassHook
where
    F: FnMut(&mut CustomPassContext<'_>) + Send + 'static,
{
    ClosurePass { stage, encode }
}

impl<F> CustomPassHook for ClosurePass<F>
where
    F: FnMut(&mut CustomPassContext<'_>) + Send + 'static,
{
    fn stage(&self) -> CustomPassStage {
        self.stage
    }

    fn encode(&mut self, cx: &mut CustomPassContext<'_>) {
        (self.encode)(cx);
    }
}
