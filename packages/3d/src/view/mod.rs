//! 声明式三维视口（[`viewport_3d`] / [`Viewport3D`]），照官方包的三层定制：
//! - 第 1 层：[`crate::parts::VIEWPORT`]、[`crate::parts::HUD_PILL`] 跟着主题的圆角和配色；
//! - 第 2 层：覆盖层（`.overlay`）、贴在 3D 位置上的 2D 标注（`.anchor`）、贴在表面上能操作的 2D 界面（`.ui_surface`）、
//!   响应式同步（`.sync`）、拾取（`.on_pick`）、框选（`.on_box_select`）、交互工具（`.tool`）、每帧推进（`.driver`）、
//!   自己的通道（`.pass`）、统计（`.stats`）；
//! - 第 3 层：[`Scene3D`]、[`OrbitCamera`]、[`Renderer3D`] 不带界面，几个视口可以共用一个场景，也可以完全自己做交互。
//!
//! 文件分工：`input.rs` 指针键盘滚轮、`tool.rs` 交互工具、`surfaces.rs` 表面上的 2D 界面、`anchors.rs` 标注、
//! `fly_keys.rs` 飞行按键。

mod anchors;
mod fly_keys;
mod input;
mod surfaces;
mod tool;
mod wake;
pub use wake::ViewportWake;

use std::rc::Rc;
use std::sync::{Arc, Mutex};

use aureole::gpu::{GpuSurfaceHandle, GpuSurfaceOptions, SurfaceFormat, UiTexture, gpu_surface};
use aureole::prelude::*;
use aureole::Prop;

use crate::camera::{CameraMode, OrbitCamera};
use crate::extend::{CustomPassHook, FrameDriver};
use crate::math::Vec3;
use crate::parts;
use crate::picking::{GpuPickQueue, PickItem};
use crate::renderer::{Antialiasing, QualityPolicy, RenderStatsHandle, Renderer3D, TransparencyMode};
use crate::scene::{NodeId, PickHit, Scene3D};
use anchors::{AnchorBehavior, AnchorEntry, Anchors};
use input::{BoxSelectHandler, PickHandler, ViewportInput};
use surfaces::{SurfaceKeyboard, Surfaces};
pub use anchors::AnchorOcclusion;
pub use tool::{Hover, ToolContext, ViewportTool};

/// 触控板双指滑动（以及妙控鼠标表面滑动）在视口里做什么；鼠标滚轮总是缩放，双指捏合总是缩放
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TrackpadScroll {
    /// 转视角（默认）；按住 `Shift` 平移，按住 `Command`/`Ctrl` 缩放
    #[default]
    Orbit,
    /// 平移；按住 `Shift` 转视角，按住 `Command`/`Ctrl` 缩放
    Pan,
    /// 和鼠标滚轮一样上下滑动缩放
    Zoom,
}

type SyncHook = Box<dyn FnMut(&Scene3D)>;

/// 声明式三维视口构建器，由 [`viewport_3d`] 创建。
pub struct Viewport3D {
    scene: Scene3D,
    camera: OrbitCamera,
    redraw_sources: Vec<ViewportWake>,
    #[cfg(feature = "simulation")]
    pub(crate) simulation: Option<crate::Simulation3D>,
    warmup: Vec<crate::MaterialWarmup>,
    geometry_budget: crate::GeometryBudget,
    async_pipelines: bool,
    drivers: Vec<Box<dyn FrameDriver>>,
    passes: Vec<Box<dyn CustomPassHook>>,
    tools: Vec<Rc<dyn ViewportTool>>,
    activity: Vec<Box<dyn Fn() -> bool>>,
    pick_queue: Option<GpuPickQueue>,
    stats: Option<RenderStatsHandle>,
    output: GpuSurfaceOptions,
    continuous: Prop<bool>,
    uncapped: Prop<bool>,
    box_select_mode: Prop<bool>,
    antialiasing: Prop<Antialiasing>,
    quality: QualityPolicy,
    refraction_layers: u8,
    refraction_mode: crate::renderer::RefractionMode,
    transparency_mode: Prop<TransparencyMode>,
    #[cfg(feature = "raytracing")]
    render_mode: Prop<crate::raytrace::RenderMode>,
    pointer_lock_on_fly: bool,
    trackpad_scroll: TrackpadScroll,
    handle: Option<GpuSurfaceHandle>,
    sync: Option<SyncHook>,
    on_pick: Option<PickHandler>,
    on_box_select: Option<BoxSelectHandler>,
    select_on_click: bool,
    interactive: bool,
    auto_theme: bool,
    ui_surfaces: Vec<(NodeId, UiTexture)>,
    anchors: Vec<AnchorEntry>,
    anchor_behavior: AnchorBehavior,
    overlays: Vec<Element>,
    #[cfg(feature = "editing")]
    measure_syncs: Vec<(crate::editing::MeasureTool, Signal<u64>)>,
    mods: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

/// 创建一个开箱即用的交互式三维视口。
///
/// 默认自带：
/// - 带阻尼的轨道旋转（左键拖动）、平移（右键 / 中键 / `Shift`+左键）、滚轮和触控板捏合缩放、双击聚焦；
/// - 自由飞行（[`CameraMode::Fly`]）：拖动环视，`WASD` / `Q` / `E` 移动，可选锁住指针（`Esc` 放开）；
/// - 交互工具（`.tool(...)`，比如变换手柄）优先拿到指针，不干扰相机操作；
/// - 框选（`.on_box_select(...)`，`Ctrl` / `Cmd`+左键拖动或 `.box_select_mode(true)`）、贴在 3D 位置上的 2D 标注（`.anchor(...)`）；
/// - 相机滑行、动画、粒子播放期间按显示器刷新率出帧，都停下后不再出帧。
pub fn viewport_3d(scene: Scene3D, camera: OrbitCamera) -> Viewport3D {
    Viewport3D {
        scene,
        redraw_sources: vec![camera.viewports.clone()],
        camera,
        #[cfg(feature = "simulation")]
        simulation: None,
        warmup: Vec::new(),
        geometry_budget: crate::GeometryBudget::default(),
        async_pipelines: false,
        drivers: Vec::new(),
        passes: Vec::new(),
        tools: Vec::new(),
        activity: Vec::new(),
        pick_queue: None,
        stats: None,
        output: GpuSurfaceOptions::new(),
        continuous: Prop::Static(false),
        uncapped: Prop::Static(false),
        box_select_mode: Prop::Static(false),
        antialiasing: Prop::Static(Antialiasing::default()),
        quality: QualityPolicy::default(),
        refraction_layers: crate::renderer::refraction::DEFAULT_LAYERS,
        refraction_mode: crate::renderer::RefractionMode::default(),
        transparency_mode: Prop::Static(TransparencyMode::default()),
        #[cfg(feature = "raytracing")]
        render_mode: Prop::Static(crate::raytrace::RenderMode::Raster),
        pointer_lock_on_fly: false,
        trackpad_scroll: TrackpadScroll::Orbit,
        handle: None,
        sync: None,
        on_pick: None,
        on_box_select: None,
        select_on_click: false,
        interactive: true,
        auto_theme: true,
        ui_surfaces: Vec::new(),
        anchors: Vec::new(),
        anchor_behavior: AnchorBehavior::default(),
        overlays: Vec::new(),
        #[cfg(feature = "editing")]
        measure_syncs: Vec::new(),
        mods: Vec::new(),
    }
}

impl Viewport3D {
    /// 设置虚拟几何的投影误差、上传量和驻留上限。
    pub fn geometry_budget(mut self,budget:crate::GeometryBudget)->Self {
        self.geometry_budget=budget;
        self
    }

    /// 后台准备当前配置的整套管线，准备期间保留已有画面，初次启动时表面透明。
    pub fn async_pipelines(mut self, enabled: bool) -> Self {
        self.async_pipelines = enabled;
        self
    }

    /// 提前编译即将切换的材质管线，传材质编号或 [`crate::MaterialWarmup`]。后台编译，每个视口最多一项在途。
    pub fn prewarm_materials(mut self, requests: impl IntoIterator<Item = impl Into<crate::MaterialWarmup>>) -> Self {
        self.warmup.extend(requests.into_iter().map(Into::into));
        self
    }

    /// 设置底层输出纹理格式（[`SurfaceFormat::Srgb8`] 或 [`SurfaceFormat::Hdr16`]）
    pub fn format(mut self, format: SurfaceFormat) -> Self {
        self.output = GpuSurfaceOptions::new().format(format);
        self
    }

    /// 在线性半浮点表面保留高光，交给窗口合成阶段做显示映射。
    /// 峰值为 SDR 白的倍数。场景曝光和分级照常生效，场景色调映射由合成器接管。
    pub fn hdr_output(mut self, peak: f32) -> Self {
        self.output = self.output.hdr_output(peak);
        self
    }

    /// 控制是否持续按刷新率出帧（支持静态 `bool` 或响应式闭包 `move || playing.get()`）。
    /// 关闭时，外部修改相机、手柄、场景或 [`Self::sync`] 依赖的信号也会唤醒视口。
    /// 阻尼滑行、动画等需要推进的任务结束后恢复按需出帧。
    pub fn continuous(mut self, continuous: impl IntoProp<bool>) -> Self {
        self.continuous = continuous.into_prop();
        self
    }

    /// 连续出帧时是否取消帧率上限（默认 `false`）；需窗口采用 `PresentMode::Immediate` 且硬件支持才生效
    pub fn uncapped(mut self, uncapped: impl IntoProp<bool>) -> Self {
        self.uncapped = uncapped.into_prop();
        self
    }

    /// 加一个每帧在渲染线程上推进的东西（见 [`FrameDriver`]）：返回 `true` 期间视口连续出帧
    pub fn driver(mut self, driver: impl FrameDriver) -> Self {
        if let Some(source) = driver.wake_source() {
            self.redraw_sources.push(source.clone());
        }
        self.drivers.push(Box::new(driver));
        self
    }

    /// 每帧在渲染线程上跑的闭包 `(scene, camera, dt, elapsed) -> 还在动`：适合自转、流光这类不用布局的动效。
    /// 返回 `true` 期间视口连续出帧，都返回 `false` 后不再出帧
    pub fn on_frame(self, f: impl FnMut(&Scene3D, &OrbitCamera, f32, f32) -> bool + Send + 'static) -> Self {
        self.driver(f)
    }

    /// 加一个只属于这个视口的自定义通道（叠加的辅助线、手柄……，画在场景登记的通道之后）
    pub fn pass(mut self, pass: impl CustomPassHook) -> Self {
        if let Some(source) = pass.wake_source() {
            self.redraw_sources.push(source.clone());
        }
        self.passes.push(Box::new(pass));
        self
    }

    /// 加一个交互工具（见 [`ViewportTool`]）：指针事件按加的顺序先问工具，没有工具要时才交给相机
    pub fn tool(mut self, tool: impl ViewportTool) -> Self {
        if let Some(source) = tool.wake_source() {
            self.redraw_sources.push(source.clone());
        }
        self.tools.push(Rc::new(tool));
        self
    }

    /// 外部数据源发生变化时唤醒本视口，可重复调用以绑定多个来源。
    pub fn wake_on(mut self, source: &ViewportWake) -> Self {
        self.redraw_sources.push(source.clone());
        self
    }

    /// 在主线程上判断“还在动”：视口准备一帧时有一个返回 `true` 就连续出帧。
    /// 配合 [`Self::driver`] 用：推进器在渲染线程上停下以后，主线程上重新开始（比如点了“播放”）时视口能醒过来
    pub fn active_while(mut self, probe: impl Fn() -> bool + 'static) -> Self {
        self.activity.push(Box::new(probe));
        self
    }

    /// 绑定按需 GPU 整数 ID 缓冲拾取队列（平时零开销，发起查询时当帧精确回读）
    pub fn pick_queue(mut self, queue: GpuPickQueue) -> Self {
        self.pick_queue = Some(queue);
        self
    }

    /// 绑定实时渲染性能遥测句柄（供 HUD 读取 FPS、Draw Call 与三角形统计）
    pub fn stats(mut self, stats: RenderStatsHandle) -> Self {
        self.stats = Some(stats);
        self
    }

    /// 控制是否进入左键直接拉框选择模式（未开启时按住 `Ctrl`/`Cmd`+左键拖拽即可触发框选）
    pub fn box_select_mode(mut self, enabled: impl IntoProp<bool>) -> Self {
        self.box_select_mode = enabled.into_prop();
        self
    }

    /// 为本视口设置固定画质上限或按 GPU 帧预算自动调整。
    pub fn quality(mut self, policy: QualityPolicy) -> Self {
        self.quality = policy;
        self
    }

    /// 设置屏幕空间玻璃的折射层数上限，默认 4 层。只给可见的不同深度分配通道。
    pub fn refraction_layers(mut self, layers: u8) -> Self {
        self.refraction_layers = layers;
        self
    }

    /// 相交玻璃可选逐像素分层，默认按实例前缘分层。
    pub fn refraction_mode(mut self, mode: crate::renderer::RefractionMode) -> Self {
        self.refraction_mode = mode;
        self
    }

    /// 设置光栅视口的抗锯齿方式（支持静态 [`Antialiasing`] 或响应式闭包 `move || aa.get()`，运行中切换时自动重建目标）
    pub fn antialiasing(mut self, aa: impl IntoProp<Antialiasing>) -> Self {
        self.antialiasing = aa.into_prop();
        self
    }

    /// 设置半透明物体的混合模式（支持静态 [`TransparencyMode`] 或响应式闭包 `move || mode.get()`）
    pub fn transparency_mode(mut self, mode: impl IntoProp<TransparencyMode>) -> Self {
        self.transparency_mode = mode.into_prop();
        self
    }

    /// 设置视口的渲染方式
    #[cfg(feature = "raytracing")]
    pub fn render_mode(mut self, mode: impl IntoProp<crate::raytrace::RenderMode>) -> Self {
        self.render_mode = mode.into_prop();
        self
    }

    /// 触控板双指滑动做什么（默认 [`TrackpadScroll::Orbit`] 转视角，按住 `Shift` 平移、`Command`/`Ctrl` 缩放；
    /// 双指捏合总是缩放，鼠标滚轮总是缩放）
    pub fn trackpad_scroll(mut self, mode: TrackpadScroll) -> Self {
        self.trackpad_scroll = mode;
        self
    }

    /// 在 [`CameraMode::Fly`] 自由飞行模式下点击视口时是否自动请求系统硬件指针锁定（按 `Esc` 或失焦自动释放，默认 `false`）
    pub fn pointer_lock_on_fly(mut self, enabled: bool) -> Self {
        self.pointer_lock_on_fly = enabled;
        self
    }

    /// 绑定外部 [`GpuSurfaceHandle`] 以便从按钮或后台线程手动请求重绘或查询视口尺寸
    pub fn handle(mut self, handle: GpuSurfaceHandle) -> Self {
        self.handle = Some(handle);
        self
    }

    /// 注册主线程响应式同步闭包：闭包内读取的任意 `Signal` / `Memo` 变化时都会自动重新执行并触发 3D 视口重绘
    pub fn sync(mut self, f: impl FnMut(&Scene3D) + 'static) -> Self {
        self.sync = Some(Box::new(f));
        self
    }

    /// 注册单击精确射线拾取回调（内置屏幕坐标反投影 + BVH 加速 + 三角形精确求交）
    pub fn on_pick(mut self, f: impl Fn(Option<PickHit>) + 'static) -> Self {
        self.on_pick = Some(Box::new(f));
        self
    }

    /// 便捷开关：点中物体时自动设为场景选中（[`Scene3D::set_selection`]）、点空处清空；
    /// 鼠标指针悬停移动时自动更新场景悬停（[`Scene3D::set_hover`]，触摸屏不触发悬停）。
    /// 不影响已注册的 [`Self::on_pick`] 回调
    pub fn select_on_click(mut self, enabled: bool) -> Self {
        self.select_on_click = enabled;
        self
    }

    /// 注册矩形拉框多选回调（拖拽实时显示半透明选框，松手返回框内全部可见节点与实例）
    pub fn on_box_select(mut self, f: impl Fn(Vec<PickItem>) + 'static) -> Self {
        self.on_box_select = Some(Box::new(f));
        self
    }

    /// 开关内置轨道/飞行/缩放/双击聚焦手势（默认 `true`）
    pub fn interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }

    /// 是否自动跟随 `aureole::appearance()` 同步环境 `dark_backdrop`（默认 `true`）
    pub fn auto_theme(mut self, auto_theme: bool) -> Self {
        self.auto_theme = auto_theme;
        self
    }

    /// 将一个原生 2D Aureole UI 卡片/标签锚定到三维世界坐标：
    /// 相机移动或缩放时自动通过 GPU 合成层平移实时贴合目标点，目标位于相机背面时自动隐去，静置零开销。
    pub fn anchor(mut self, world_pos: impl Fn() -> Vec3 + 'static, content: impl View) -> Self {
        self.anchors.push(AnchorEntry {
            world_pos: Box::new(move || Some(world_pos())),
            content: content.into_element(),
        });
        self
    }

    /// 将一个原生 2D UI 卡片/标签按条件锚定到三维世界坐标：
    /// 回调返回 `None`（例如目标转到球体背面或对应数据系列被隐藏）时自动移出视口并隐去，不残留不可见命中区遮挡三维交互。
    pub fn anchor_opt(mut self, world_pos: impl Fn() -> Option<Vec3> + 'static, content: impl View) -> Self {
        self.anchors.push(AnchorEntry {
            world_pos: Box::new(world_pos),
            content: content.into_element(),
        });
        self
    }

    /// 把标注固定在绝对世界坐标、网格局部点或指定实例上。附着物不可见时隐藏。
    pub fn anchor_point(self, point: crate::ScenePoint, content: impl View) -> Self {
        let scene = self.scene.clone();
        self.anchor_opt(move || scene.query().resolve_point(point), content)
    }

    /// 将一个原生 2D UI 卡片/标签动态锚定到指定场景节点的世界原点 + 偏移量（随节点动画或 Gizmo 拖拽自动跟随）
    pub fn anchor_node(mut self, node: NodeId, offset: Vec3, content: impl View) -> Self {
        let scene = self.scene.clone();
        self.anchors.push(AnchorEntry {
            world_pos: Box::new(move || scene.node_world_position(node).map(|p| p + offset)),
            content: content.into_element(),
        });
        self
    }

    /// 标注（`.anchor(...)` 这几种）的点被场景里的物体挡住时怎么显示：照常（默认）、变淡、藏起来。
    /// 从相机朝点打射线判断，点贴在物体表面上时不算被它自己挡住
    pub fn anchor_occlusion(mut self, occlusion: AnchorOcclusion) -> Self {
        self.anchor_behavior.occlusion = occlusion;
        self
    }

    /// 标注互相压住时让开：没被挡住的、离相机近的留着，别的原地淡出（默认不避让）。
    /// 按标注容器的大小算（容器左上角在点上）；显示着的要被压住一截才让开，相机慢慢转时不会来回闪
    pub fn anchor_declutter(mut self, declutter: bool) -> Self {
        self.anchor_behavior.declutter = declutter;
        self
    }

    /// 绑定一个可交互 2D 界面纹理到指定 3D 节点表面：
    /// - 自动随视口同步 2D 界面帧到 GPU 纹理（零 CPU 像素拷贝）；
    /// - 鼠标悬停、点击、滑块拖拽与滚轮滚动命中该 3D 表面时，
    ///   按精确三角形 UV 自动反向透传给内部 2D 界面，不误触发相机旋转或缩放，并实时同步悬停光标形状。
    pub fn ui_surface(mut self, node: NodeId, ui: UiTexture) -> Self {
        self.ui_surfaces.push((node, ui));
        self
    }

    /// 在 3D 渲染表面之上叠加一个 2D UI 浮层（如角落视角胶囊、坐标提示或浮动工具条）
    pub fn overlay(mut self, child: impl View) -> Self {
        self.overlays.push(child.into_element());
        self
    }

    /// 挂载三维测量工具（[`crate::MeasureTool`]）：自动注册交互工具、同步测量辅助线与圆弧，
    /// 并通过原生 `.anchor_opt(...)` 把测量文字标签锚定到三维点上（遵循 `anchor_occlusion` 与 `anchor_declutter`）。
    #[cfg(feature = "editing")]
    pub fn measure_tool(mut self, tool: crate::editing::MeasureTool) -> Self {
        tool.sync_visuals(&self.scene);
        let rev = signal(tool.revision());
        self = self.tool(tool.clone());
        for i in 0..crate::editing::MAX_MEASURE_ANCHORS {
            let t_pos = tool.clone();
            let t_lbl = tool.clone();
            let badge = crate::editing::measure_anchor_badge(move || {
                let _ = rev.get();
                t_lbl.label_for(i)
            });
            self = self.anchor_opt(
                move || {
                    let _ = rev.get();
                    t_pos.anchor_for(i)
                },
                badge,
            );
        }
        // 实时采点预览标签
        let t_p_pos = tool.clone();
        let t_p_lbl = tool.clone();
        let preview_badge = crate::editing::measure_anchor_badge(move || {
            let _ = rev.get();
            t_p_lbl.preview_anchor().map_or_else(String::new, |(_, s)| s)
        });
        self = self.anchor_opt(
            move || {
                let _ = rev.get();
                t_p_pos.preview_anchor().map(|(p, _)| p)
            },
            preview_badge,
        );
        self.measure_syncs.push((tool, rev));
        self
    }

    /// 消费构建器生成底层 [`Element`]
    pub fn build(mut self) -> Element {
        if let Some(queue) = &self.pick_queue {
            self.redraw_sources.push(queue.wake.clone());
        }
        let handle = self.handle.unwrap_or_default();
        let anchors = Anchors::new(self.anchors, &self.camera, self.scene.clone(), self.anchor_behavior);

        // 等所有构建器方法执行完再登记，.handle() 放在 .gizmo() 前后都使用最终句柄。
        let subscription = wake::Subscription::new(self.scene.clone(), handle.clone(), self.redraw_sources);
        let mut renderer = Renderer3D::new(self.scene.clone(), self.camera.clone()).with_damping_handle(handle.clone(), subscription.token);
        #[cfg(feature = "simulation")]
        {
            renderer.simulation = self.simulation;
        }
        renderer.queue_materials(self.warmup);
        let shared_antialiasing = Arc::new(Mutex::new(Antialiasing::default()));
        let shared_transparency = Arc::new(Mutex::new(TransparencyMode::default()));
        renderer = renderer
            .with_quality(self.quality)
            .with_async_pipelines(self.async_pipelines)
            .with_geometry_budget(self.geometry_budget)
            .with_refraction_layers(self.refraction_layers)
            .with_refraction_mode(self.refraction_mode)
            .with_shared_antialiasing(Arc::clone(&shared_antialiasing))
            .with_shared_transparency_mode(Arc::clone(&shared_transparency));
        #[cfg(feature = "raytracing")]
        let shared_render_mode = Arc::new(Mutex::new(crate::raytrace::RenderMode::Raster));
        #[cfg(feature = "raytracing")]
        {
            renderer = renderer.with_shared_render_mode(Arc::clone(&shared_render_mode));
        }
        for driver in self.drivers {
            renderer = renderer.with_boxed_driver(driver);
        }
        for pass in self.passes {
            renderer = renderer.with_boxed_pass(pass);
        }
        if let Some(queue) = &self.pick_queue {
            renderer = renderer.with_pick_queue(queue.clone());
        }
        if let Some(stats) = &self.stats {
            renderer = renderer.with_stats(stats.clone());
        }
        let renderer = anchors.install(renderer, &self.camera);

        let surfaces = Rc::new(Surfaces::new(self.ui_surfaces));
        let has_surfaces = !surfaces.is_empty();
        let wants_pointer = self.interactive
            || self.on_pick.is_some()
            || self.on_box_select.is_some()
            || self.select_on_click
            || !self.tools.is_empty()
            || has_surfaces;
        let input = Rc::new(ViewportInput::new(
            self.scene.clone(),
            self.camera.clone(),
            handle.clone(),
            self.tools,
            Rc::clone(&surfaces),
            self.on_pick,
            self.on_box_select,
            self.box_select_mode,
            self.select_on_click,
            self.interactive,
            self.pointer_lock_on_fly,
            self.trackpad_scroll,
        ));

        // 每次准备一帧（第一次有尺寸、尺寸变了、闭包里读到的信号变了）时在主线程上跑
        let projector = anchors.projector();
        let prepare = {
            let camera = self.camera.clone();
            let (auto_theme, mut user_sync, activity) = (self.auto_theme, self.sync, self.activity);
            let antialiasing_prop = self.antialiasing;
            let transparency_prop = self.transparency_mode;
            #[cfg(feature = "raytracing")]
            let render_mode_prop = self.render_mode;
            #[cfg(feature = "editing")]
            let measure_syncs = self.measure_syncs;
            let surfaces = Rc::clone(&surfaces);
            move || {
                let (scene, handle) = (&subscription.scene, &subscription.handle);
                {
                    let aa = match &antialiasing_prop {
                        Prop::Static(v) => *v,
                        Prop::Dynamic(f) => f(),
                    };
                    let mut slot = crate::lock(&shared_antialiasing);
                    if *slot != aa {
                        *slot = aa;
                        drop(slot);
                        handle.request_redraw();
                    }
                }
                {
                    let tm = match &transparency_prop {
                        Prop::Static(v) => *v,
                        Prop::Dynamic(f) => f(),
                    };
                    let mut slot = crate::lock(&shared_transparency);
                    if *slot != tm {
                        *slot = tm;
                        drop(slot);
                        handle.request_redraw();
                    }
                }
                #[cfg(feature = "raytracing")]
                {
                    let mode = match &render_mode_prop {
                        Prop::Static(v) => v.clone(),
                        Prop::Dynamic(f) => f(),
                    };
                    let mut slot = crate::lock(&shared_render_mode);
                    if *slot != mode {
                        *slot = mode;
                        drop(slot);
                        handle.request_redraw();
                    }
                }
                if auto_theme {
                    let dark = aureole::appearance() == Appearance::Dark;
                    scene.set_environment(|env| env.dark_backdrop = dark);
                }
                if let Some(f) = user_sync.as_mut() {
                    f(scene);
                }
                if surfaces.sync() {
                    handle.request_redraw();
                }
                #[cfg(feature = "editing")]
                {
                    let mut measure_changed = false;
                    for (tool, rev) in &measure_syncs {
                        tool.refresh_bindings(scene);
                        let cur = tool.revision();
                        if cur != rev.get_untracked() {
                            rev.set(cur);
                            tool.sync_visuals(scene);
                            measure_changed = true;
                        }
                    }
                    if measure_changed {
                        projector.bump(&camera, handle);
                        handle.request_redraw();
                    }
                }
                projector.prepare(&camera, handle);
                if camera.is_settling() || activity.iter().any(|probe| probe()) {
                    handle.set_continuous(true);
                }
            }
        };
        let mut surface = gpu_surface(renderer)
            .config(self.output)
            .continuous(self.continuous)
            .uncapped(self.uncapped)
            .handle(handle.clone())
            .prepare(prepare)
            .full_size(true);

        // 锁住指针飞行时用原始鼠标位移环视（不受屏幕边缘限制）
        if self.interactive
            && self.pointer_lock_on_fly
            && let Some(win) = current_window()
        {
            let input = Rc::clone(&input);
            win.on_raw_mouse_delta(move |[dx, dy]| {
                if win.is_cursor_locked() && input.camera.mode() == CameraMode::Fly {
                    input.camera.fly_look(-(dx as f32) * 0.0032, (dy as f32) * 0.0032);
                }
            });
        }

        if has_surfaces {
            // 贴在表面上的界面里的输入框有焦点时，视口替它接输入法；视口失去焦点时界面也失去
            let keyboard = SurfaceKeyboard { surfaces: Rc::clone(&surfaces), scene: self.scene.clone(), camera: self.camera.clone(), handle: handle.clone() };
            let blur = Rc::clone(&input);
            surface = surface.text_input(keyboard).on_focus(move |focused: bool| {
                if !focused {
                    blur.blur_surfaces();
                }
            });
        }
        if wants_pointer {
            let cursor = input.cursor;
            let (down, moved, up, cancel, leave, key_down, key_up) =
                (Rc::clone(&input), Rc::clone(&input), Rc::clone(&input), Rc::clone(&input), Rc::clone(&input), Rc::clone(&input), Rc::clone(&input));
            surface = surface
                .focusable(true)
                .cursor(move || cursor.get())
                .on_pointer_down(move |e: &PointerEvent| down.pointer_down(e))
                .on_pointer_move(move |e: &PointerEvent| moved.pointer_move(e))
                .on_pointer_up(move |e: &PointerEvent| up.pointer_up(e))
                .on_pointer_cancel(move |_: &PointerEvent| cancel.pointer_cancel())
                .on_pointer_leave(move |_: &PointerEvent| leave.pointer_leave())
                .on_key_down(move |e: &KeyEvent| key_down.key_down(e))
                .on_key_up(move |e: &KeyEvent| key_up.key_up(e));
        }

        let mut container = rect().style(&parts::VIEWPORT.style()).child(surface);
        // 滚轮和捏合挂在外层容器上：停在表面上的 2D 界面上时滚界面，否则缩放相机；都不让事件漏到外层页面
        if self.interactive || has_surfaces {
            let wheel = Rc::clone(&input);
            container = container.on_wheel(move |e: &WheelEvent| wheel.wheel(e));
        }
        if self.interactive {
            let pinch = Rc::clone(&input);
            container = container.on_pinch(move |e: &PinchEvent| pinch.pinch(e));
        }
        for layer in anchors.into_layers() {
            container = container.child(layer);
        }
        // 框选的选框：只在拖动时显示，不拦指针
        let marquee = input.marquee;
        container = container.child(
            rect()
                .position(px(0.0), px(0.0))
                .translation_x(move || marquee.get().map_or(-10000.0, |r| r[0]))
                .translation_y(move || marquee.get().map_or(-10000.0, |r| r[1]))
                .width(move || px(marquee.get().map_or(0.0, |r| r[2])))
                .height(move || px(marquee.get().map_or(0.0, |r| r[3])))
                .opacity(move || if marquee.get().is_some() { 1.0 } else { 0.0 })
                .hit_test(HitTest::None)
                .radius(4)
                .background(Color::rgba(59, 130, 246, 0.16))
                .border(1.5, Color::rgba(96, 165, 250, 0.92)),
        );
        for overlay in self.overlays {
            container = container.child(overlay);
        }
        let mut el = container.into_element();
        for m in self.mods {
            el = m(el);
        }
        el
    }
}

impl View for Viewport3D {
    fn into_element(self) -> Element {
        self.build()
    }
}

impl ElementMethods for Viewport3D {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.mods.push(Box::new(f));
        self
    }
}

/// 构造一个贴合当前主题风格的视口角落悬浮胶囊（应用 [`parts::HUD_PILL`]）
pub fn hud_pill(content: impl View) -> Element {
    row().style(&parts::HUD_PILL.style()).child(content).into_element()
}
