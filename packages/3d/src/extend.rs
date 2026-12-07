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
    /// 推进 `dt` 秒（`elapsed` 是视口出帧以来的累计秒数）。返回 `true` 表示还在动，视口继续连续出帧；
    /// 所有推进器都返回 `false`、相机也停稳以后视口不再出帧
    fn advance(&mut self, scene: &Scene3D, camera: &OrbitCamera, dt: f32, elapsed: f32) -> bool;
}

/// 闭包 `|scene, camera, dt, elapsed| -> bool` 就是一个推进器
impl<F> FrameDriver for F
where
    F: FnMut(&Scene3D, &OrbitCamera, f32, f32) -> bool + Send + 'static,
{
    fn advance(&mut self, scene: &Scene3D, camera: &OrbitCamera, dt: f32, elapsed: f32) -> bool {
        self(scene, camera, dt, elapsed)
    }
}

/// 自定义通道插在哪
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CustomPassStage {
    /// 几何和阴影画完以后、色调映射之前（线性 HDR，反向深度）
    AfterGeometry,
    /// 色调映射以后、直接画在视口的输出上（适合屏幕空间叠加）
    AfterTonemap,
}

/// 传给 [`CustomPassHook::encode`] 的这一帧
pub struct CustomPassContext<'a> {
    /// 视口看着的场景
    pub scene: &'a Scene3D,
    /// GPU 设备
    pub device: &'a wgpu::Device,
    /// 命令队列
    pub queue: &'a wgpu::Queue,
    /// 这一帧的命令编码器（和界面同一次提交）
    pub encoder: &'a mut wgpu::CommandEncoder,
    /// 要画到的目标（`AfterGeometry` 是线性 HDR，`AfterTonemap` 是视口的输出）
    pub color_view: &'a wgpu::TextureView,
    /// 目标的格式
    pub color_format: wgpu::TextureFormat,
    /// 反向深度的 `Depth32Float` 视图（`AfterGeometry` 且没开多重采样时有）
    pub depth_view: Option<&'a wgpu::TextureView>,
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
    /// 插在哪
    fn stage(&self) -> CustomPassStage;
    /// 往 `cx.encoder` 里编码通道
    fn encode(&mut self, cx: &mut CustomPassContext<'_>);
}
