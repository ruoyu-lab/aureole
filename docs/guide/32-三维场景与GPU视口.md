# 32. 三维场景与 GPU 视口

三维和直接用 GPU 分成两层：

1. **GPU 视口（`aureole::gpu`，门面的可选特性 `gpu`）**：自己的 `wgpu` 渲染、计算通道编进渲染线程这一帧的同一个 `CommandEncoder`，画出来的结果不经过中间复制，像别的元素一样受圆角裁剪、阴影、透明度、浮层、停靠拆分管。默认不开，不用的应用不多编译、不多占内存。
2. **三维场景包（`aureole-3d`，`packages/3d`）**：不依赖第三方库，只用 `aureole::gpu` 的公开接口。带基于物理的材质（Cook-Torrance）、玻璃折射、环境光（IBL）、3 级级联阴影（CSM）、3D Clustered Forward 多光源引擎（最多 256 盏动态点光与聚光）与按需局部光软阴影图集（聚光透视阴影 + 点光 6 面 360° 全向阴影）、解析指数距离/高度大气雾与太阳散射、球+AABB 紧密视锥剔除与多级距离 LOD、泛光、环境光遮蔽（SSAO）、glTF 2.0 / GLB 资产与骨骼变形动画、BVH 射线和按像素 ID 的拾取、框选、3D 变换操控器（Gizmo）、轨道/自由飞行双模相机、GPU 实例化三维粒子与 3D 世界坐标锚定 2D UI 浮层。它是给以后的三维应用（CAD、建模和动画编辑器这一类）打的地基：画线和点、地理尺度的大坐标、自定义材质着色器和每个顶点的自定义数据、不开视口出图、三维里的界面面板能打字、标注的遮挡和避让、放进停靠布局里拖动不卡，这些编辑器要的东西都在；动画、粒子、模型加载、变换手柄、碰撞漫游、屏幕空间反射是可选模块（见[可选模块](#可选模块)）。

```toml
[dependencies]
aureole = { version = "=0.0.1-beta.9", features = ["gpu"] }
aureole-3d = "=0.0.1-beta.9" # 使用官方完整 3D 引擎包时加上
```

仓库里的综合例子是 **四季浮空小岛**（14.5 万个体素、4 级 Vertex AO、折射的池塘和瀑布、春夏秋冬与晴日/夕照/星夜切换、Gizmo 拖拽变换、框选拾取、世界锚定 2D 地标、双视口联动与万级 GPU 粒子压测），可以运行起来对照源码看：

```bash
cd packages && cargo run --release -p aureole-3d --example floating_island
```

## 能力全景速查

导入 `use aureole_3d::prelude::*;` 即可获取全部常用三维类型与构建器（与 `aureole::prelude::*`、`aureole_kit::prelude::*` 无命名冲突）：

| 领域 | 核心类型 / 入口 | 关键能力 |
|---|---|---|
| 声明式视口 | `viewport_3d(scene, camera)` / `Viewport3D` | 带阻尼的轨道相机和自由飞行、`.sync` 响应式联动、`.overlay`、`.anchor` / `.anchor_node`（`.anchor_occlusion` 遮挡、`.anchor_declutter` 避让）、`.ui_surface`（界面面板，能打字和用输入法）、`.tool`、`.on_frame`、`.render_mode`、`.select_on_click`、`.gizmo`、`.particles`、`.animation`、`.stats` |
| 场景图与几何 | `Scene3D`、`MeshData`、`Vertex3D`、`InstanceData`、`Transform3D`、`LodLevel` | 父子层级变换、批量更新变换 `set_transforms`、内置几何体（立方体/长方体/球/环面/圆柱/平面/蒙皮柱）、动态网格局部顶点热更新 `update_mesh_vertices`、每个顶点的自定义数据 `MeshData::with_custom` / `update_mesh_custom`、GPU 实例化合批、球+AABB 紧密视锥剔除（`set_frustum_cull`）与多级距离 LOD（`set_node_lods`） |
| 材质与贴图 | `Material3D`、`TextureData`、`AlphaMode`、`ShadingMode` | 金属度/粗糙度 PBR、清漆层 `clearcoat`、物理透射折射 `glass`（IOR / 厚度 / 体积吸收）、HDR 自发光、基础色/金属粗糙度/法线/AO 贴图槽、5 种建模着色模式 |
| 自定义着色器 | `Scene3D::add_shader`、`ShaderError`、`Material3D::with_shader` / `with_param` / `with_shader_texture` | 用 WGSL 写 `vertex(input, v)` 改物体空间顶点位置和法线（光栅、阴影、拾取、TAA 运动矢量与路径追踪一致），或写 `surface(input, s)` 在打光之前改表面，登记时当场校验并报出行列，`replace_shader` 边改边看 |
| 线和点 | `LineSet`、`PointSet`、`LineStyle`、`PointStyle`、`DepthMode` | 线宽、点径按屏幕像素，虚线，被挡住或总在最上面，`LineSet::from_mesh_edges` 取网格轮廓，按像素容差拾取 |
| 剖切与轮廓 | `ClipPlane`、`ClipBox`、`SelectionStyle`、`OccludedOutline` | 最多 6 个剖切面与 1 个世界空间剖切盒、实心剖面盖、节点可关闭剖切；选中（连子树）与悬停屏幕空间抗锯齿轮廓、被遮挡时照画/变淡/隐藏 |
| 可编辑网格与撤销 | `EditMesh`、`VertId` / `EdgeId` / `FaceId`、`NormalMode`、`HistoryOptions`、`Scene3D::edit_mesh` / `transaction` / `undo` / `redo` | 带世代号的多边形半边网格（挤出、内插、倒角/圆角、环切、Catmull–Clark 与线性细分、合并、溶解、删除、桥接、法线统一朝外与拓扑查询）；按需启用的零开销场景撤销/重做、事务合并、连续拖动合并与多边形网格缓存 |
| 路径追踪（试验性） | `RenderMode`、`PathTraceOptions`、`Denoiser`、`AtrousDenoiser` | 逐视口或离屏切换渐进蒙特卡洛路径追踪，硬件光线查询优先并自动退回软件求交，内置 5 轮边缘感知降噪并支持替换自定义降噪器 |
| 大场景 | `InstancesId`、`Scene3D::add_instances` / `set_memory_budget` / `set_upload_budget` / `add_streamed_mesh`、`MemoryStats3D`、`TextureData::from_ktx2` | 单对象十万级实例批次（支持拾取/剖切/LOD/路径追踪）、GPU 视锥与两遍层级深度遮挡剔除及多重间接绘制、LRU 显存预算降级与跨帧上传限流、KTX2 预压缩纹理与 BC1–7 CPU 解码退路 |
| 大坐标 | `DVec3`、`Scene3D::set_origin` / `set_node_anchor` / `set_auto_origin` / `to_local` / `to_world` | 场景原点和双精度锚点：地球半径那么远照样分得清厘米，挪原点画面不跳 |
| 离屏出图 | `OffscreenRenderer3D`、`aureole::gpu::OffscreenSurface`、`offscreen_gpu` | 不开视口出缩略图、高分辨率图、转台和序列帧，和视口画得一样 |
| 环境、光照与后期 | `Environment3D`、`EnvironmentBackdrop`、`FogOptions`、`HdrImage`、`DirectionalLight`、`PointLight`、`SpotLight`、`GroundGrid` | 摄影棚柔光箱 / 物理晴空 / 三段渐变 / 纯色 / 透明背景、纯 Rust `.hdr` 预滤波 IBL、3 级 CSM 软阴影、Clustered Forward 256 盏多光源、聚光/全向点光软阴影图集、指数距离/高度大气雾与太阳散射、阴影接收地板、5 级物理 Bloom、半分辨率保边 SSAO、AgX / ACES 色调映射 |
| 资产与动画 | `GltfAsset`、`GltfExport`、`GltfExportOptions`、`load_gltf_async`、`AnimationPlayer`、`AnimationClip`、`Skin3D`、`MorphTarget` | 后台异步加载 `.glb`/`.gltf`、glTF 2.0 导出（`.glb` 与 `.gltf` + `.bin` + 内嵌 PNG 贴图、PBR 扩展、可选相机/灯光/动画）、GPU 骨骼蒙皮与变形目标、`Step`/`Linear`/`CubicSpline` 插值与 `crossfade_to` 混合 |
| 模型格式读写 | `Scene3D::import`、`import_bytes`、`import_async`、`export`、`ModelFormat`、`ObjAsset`、`MtlLibrary`、`StlImportOptions`、`PlyFormat` | 零依赖读写 glTF/GLB、OBJ+MTL（含 PBR 扩展键）、STL（文本/二进制自动识别与顶点合并）、PLY（文本/大端/小端二进制，含顶点色），内置防坏文件边界检查 |
| 相机与漫游 | `OrbitCamera`、`Camera3D`、`CameraMode`、`ViewPreset` | 轨道（左键旋转、右键/中键/`Shift`+左键平移、滚轮/捏合缩放、触控板双指滑动转视角、双击聚焦）与自由飞行（`CameraMode::Fly`，`WASD`+`Q`/`E` + 可选硬件指针锁定）、`set_orbit` 立即摆到某个视角、透视/正交切换、6 向与等轴预设、`with_collision(&scene, 半径)` 防穿墙 |
| 拾取与操控 | `MeshBvh`、`GpuPickQueue`、`PickHit`、`PickItem`、`SceneQuery`、`GizmoState`、`GizmoMode` | 懒缓存 BVH 同步精确三角形射线拾取、查询快照上的 `pick_line` / `pick_point` / `point_at_uv`、Ctrl/Cmd+拖拽矩形框选、按需 GPU `Rg32Uint` 整数 ID 缓冲精确回读、顶层 3D 平移/旋转/缩放手柄（带轴高亮与步进吸附） |
| 粒子与遥测 | `ParticleSystem3D`、`ParticleOptions`、`EmitterShape`、`RenderStatsHandle`、`RenderStats3D` | 5 套生态预设（樱花/流萤/红枫/飞雪/瀑布水雾）与自定义发射器、单次 Draw Call 万级实例压测、实时 FPS/帧耗时/Draw Call/三角形/剔除节点/活跃光源与局部阴影数统计、内部渲染分辨率 `render_resolution` |
| 底层扩展 | `aureole::gpu::gpu_surface`、`GpuRequirements`、`PresentMode`、`GpuSurfaceHandle`、`GpuFrameContext`、`CustomPassHook`、`PassTimerHelper`、`FrameDriver`、`ViewportTool` | 定制 GPU 特性与限额、配置低延迟/立即呈现与不限帧率出帧，在同一个 `CommandEncoder` 里接自己的 `wgpu` 管线，在 6 个 `CustomPassStage` 阶段挂载自定义通道并共享 GPU 通道计时 |

## 可选模块

动画、粒子、模型加载、变换手柄、碰撞漫游、屏幕空间反射都建在公开的扩展口上（每帧推进的 `FrameDriver`、视口的自定义通道和交互工具 `ViewportTool`、查询快照 `SceneQuery`），各是一个特性，默认全开。只要核心（场景、相机、材质、灯光、阴影、拾取、视口、线和点、自定义着色器、离屏出图）时关掉默认特性再按需打开，少编译不少，管线和渲染目标也都是第一次用到时才建：

```toml
[dependencies]
aureole-3d = { version = "=0.0.1-beta.9", default-features = false, features = ["gltf"] } # gltf 会带上 animation
```

| 特性 | 内容 |
|---|---|
| `animation` | 关键帧、骨骼、变形动画的播放器（骨骼蒙皮和变形目标的显示在核心里） |
| `collision` | 球体、胶囊体碰撞，贴墙滑动，漫游角色控制器，相机防穿墙（`SceneCollision`） |
| `formats` | OBJ/MTL、STL、PLY 的导入导出，以及 `Scene3D::import` / `import_bytes` / `import_async` / `export` 统一入口 |
| `editing` | 可编辑半边多边形网格（`EditMesh` 建模操作与拓扑查询）与场景撤销/重做历史（`HistoryOptions`、`transaction`、`edit_mesh`） |
| `gizmo` | 移动、旋转、缩放手柄 |
| `gltf` | glTF 2.0 / GLB 导入与导出（带动画） |
| `particles` | 实例化的粒子系统 |
| `raytracing` | 试验性路径追踪（硬件光线查询优先，自动软件求交退路，内置边缘感知降噪与自定义降噪器接口） |
| `reflections` | 屏幕空间反射 |
| `simulation` | 固定步时钟、显示插值和独立播放场景 |

## 快速上手

创建 `Scene3D` 注册网格、材质与节点，配置 `OrbitCamera` 后交给 `viewport_3d(scene, camera)` 即可。通过 `.sync(move |s| ...)` 读取任意 `Signal` 或派生值（见[第 3 章](03-状态.md)），状态变更时会在当帧原子同步到三维场景并触发重绘；所有操作停稳后帧时钟自动休眠，零空闲功耗：

```rust
/// 快速搭起交互式 PBR 三维视口并用信号实时联动材质与旋转
fn quick_3d_preview() -> Element {
    let scene = Scene3D::new();
    let mesh = scene.add_mesh(MeshData::torus(0.75, 0.28, 48, 24));
    let mat = scene.add_material3d(Material3D::clearcoat_paint(Color::hex(0x2563eb), 0.35, 0.22));
    let node = scene.add_mesh_node("主雕塑", mesh, mat, Transform3D::from_xyz(0.0, 0.85, 0.0));

    let camera = OrbitCamera::new()
        .with_orbit(Vec3::new(0.0, 0.75, 0.0), 0.65, 0.38, 4.2)
        .with_distance_limits(1.2, 24.0)
        .with_damping(14.0);

    let roughness = signal(0.22_f32);
    let angle = signal(0.0_f32);

    let vp = viewport_3d(scene, camera)
        .sync(move |s| {
            let r = roughness.get();
            let a = angle.get();
            s.update_material3d(mat, |m| m.roughness = r);
            s.set_transform(node, Transform3D::from_xyz(0.0, 0.85, 0.0).with_euler_yxz(a, 0.0, 0.0));
        })
        .overlay(hud_pill(text("左键旋转 · 右键平移 · 滚轮缩放")).position(px(12.0), px(12.0)))
        .size(480, 320);

    column()
        .gap(8)
        .child(vp)
        .child(slider(roughness).range(0.04, 1.0))
        .child(slider(angle).range(0.0, std::f32::consts::TAU))
}
```

## 场景图、物理材质与环境光照

### 场景图与网格更新

`Scene3D` 是可廉价克隆的跨线程句柄（`Clone + Send + Sync`），内部维护网格、贴图、材质、骨骼与层级节点：

- **层级与实例化**：`add_group_node` 创建空分组，`set_parent(child, Some(parent))` 组合局部变换；同一个网格节点调用 `set_node_instances(node, vec![InstanceData::new(tf).with_color(rgba), ...])` 即可一次 Draw Call 批量绘制成百上千份带独立颜色乘子的实例。
- **动态网格热更新**：对需要频繁形变的建模网格或程序化地形，构建时标记 `MeshData::new(verts, indices).with_dynamic(true)`，后续通过 `scene.update_mesh_vertices(mesh_id, first_vertex, &slice)` 仅把变动顶点区间局部直写到 GPU 缓冲，无需整块重建；整体换网则用 `scene.replace_mesh(mesh_id, new_mesh)`。
- **体素与逐顶点着色**：`Vertex3D::color`（线性 RGBA）会自动与材质 `base_color` 相乘，便于将逐顶点环境光遮蔽（Vertex AO）或地形色阶直接烘焙进网格。

### 物理材质与贴图

`Material3D` 提供 5 个常用构造预设，并支持链式微调与运行期原地更新（`scene.update_material3d(id, |m| ...)`）：

- `Material3D::standard(color)`：默认绝缘体材质（塑料/石材/木材/墙面）；
- `Material3D::metal(color, roughness)`：纯金属材质（`metallic = 1.0`）；
- `Material3D::clearcoat_paint(color, metallic, roughness)`：双层高光清漆（车漆、釉面陶瓷）；
- `Material3D::glass(tint, roughness, ior)`：屏幕空间物理折射玻璃/水体（水折射率 `1.333`、光学玻璃 `1.5`、钻石 `2.417`，可调 `thickness` 与 `attenuation_color`）；
- `Material3D::emissive(color, intensity)`：HDR 自发光（`intensity > 1.0` 超过 `bloom.threshold` 时自动触发 5 级物理柔光）。

贴图经 `TextureData::from_encoded(bytes, srgb)`（直接复用框架内置 PNG / JPEG / WebP 解码器）或 `TextureData::new(w, h, rgba, srgb)` 上传为 `TextureId`，可分别绑定到基础色（`srgb = true`）、金属度-粗糙度（G 粗糙度 / B 金属度，`srgb = false`）、切线空间法线（`srgb = false`）与环境光遮蔽（R 通道，`srgb = false`）四个槽位。

- **不打光**：`Material3D::unlit(颜色)` 原样显示颜色和贴图，不受光照和阴影影响，适合平面的精灵、图块和标记。环境的色调映射照样会改颜色，要和原图一模一样时设成 `ToneMapping::None`。
- **像素画贴图**：`.with_pixelated(true)` 放大时像素保持硬边，缩小时照常过滤。读 glTF 时按文件里的采样方式自动设上，导出时也写回去。
- **图集**：`.with_tile_grid(列数, 行数)` 把贴图平分成格子，每个实例用 `InstanceData::with_tile(第几格)` 选一格（从左上角起逐行数），几千个不同图块、不同动作帧的实例还是一次绘制。光栅、光追反射、路径追踪看到的都是同一格。纯平面的地图、精灵用[画布的图片](15-图片与矢量图标.md#画布大量图形和图表)更简单；要和三维物体互相遮挡、或者立在三维地形上时用这个。

```rust
/// 像素画精灵：一张 8 列 4 行的图，每个实例用其中一格，一次绘制
fn sprite_crowd(sheet: TextureData) -> (Scene3D, NodeId) {
    let scene = Scene3D::new();
    scene.set_environment(|env| env.tone_mapping = ToneMapping::None); // 颜色和原图一样
    let sprite = Material3D::unlit(Color::WHITE)
        .with_base_color_texture(scene.add_texture(sheet))
        .with_tile_grid(8, 4)
        .with_pixelated(true)
        .with_alpha_mode(AlphaMode::Mask(0.5));
    let quad = scene.add_mesh(MeshData::quad_xy(1.0, 1.0));
    let crowd = scene.add_mesh_node("小人", quad, scene.add_material3d(sprite), Transform3D::IDENTITY);
    scene.set_node_instances(
        crowd,
        (0..200u16).map(|i| InstanceData::new(Transform3D::from_xyz(f32::from(i % 20), f32::from(i / 20), 0.0)).with_tile(i % 32)).collect(),
    );
    (scene, crowd)
}
```

### 环境背景、灯光、地板与着色模式

- **背景与 IBL**：`EnvironmentBackdrop` 支持 `Studio`（内置柔光箱）、`Sky`（物理晴空）、`Gradient { zenith, horizon, ground }`（自定义三段大气渐变并同步生成环境漫反射与镜面反射）、`Solid(Color)` 以及 **`Transparent`**（完全透明透出下层 2D 卡片或窗口材质）。设置 `env.hdr = Some(HdrImage::from_radiance_bytes(bytes)?)` 可加载自定义 `.hdr` 环境光。
- **阴影与参考地板**：主方向光 `DirectionalLight` 内置 3 级纹理像素对齐级联软阴影（CSM），辅以点光 `PointLight` 与聚光 `SpotLight`。`GroundGrid` 默认开启无限抗锯齿参考网格与阴影接收地板（`shadow_catcher = true`），即便场景中没有实体地面也能投射自然接触阴影。
- **专业建模着色模式**：`scene.set_shading_mode(mode)` 支持 `ShadingMode::Pbr`、`MatCap`（曲面曲率快速判别）、`WireframeOverlay`（实心 + 抗锯齿布线叠加）、`Normals`（法线朝向检查）与 `XRay`（菲涅尔透视看穿内部结构）。

```rust
/// 物理材质（金属/清漆/玻璃折射/自发光）、渐变天空与后期配置
fn build_pbr_gallery() -> (Scene3D, NodeId) {
    let scene = Scene3D::new();
    scene.set_environment(|env| {
        env.backdrop = EnvironmentBackdrop::Gradient {
            zenith: Color::hex(0x2468d6),
            horizon: Color::hex(0xd6eeff),
            ground: Color::hex(0x88b8e6),
        };
        env.ibl_intensity = 1.1;
        env.tone_mapping = ToneMapping::AgX;
        env.bloom.enabled = true;
        env.bloom.threshold = 1.4;
        env.bloom.intensity = 0.25;
        env.ssao.enabled = true;
        env.ssao.intensity = 1.0;
    });
    scene.set_directional_light(Some(DirectionalLight::new(
        Vec3::new(-0.6, -1.0, -0.5),
        Color::hex(0xfff6e8),
        3.4,
    )));
    scene.set_grid(|g| {
        g.visible = true;
        g.shadow_catcher = true;
    });

    let sphere = scene.add_mesh(MeshData::sphere(0.6, 36, 20));
    let checker_tex = scene.add_texture(TextureData::checker(64, 8, Color::hex(0xf8fafc), Color::hex(0x334155)));

    let gold = scene.add_material3d(Material3D::metal(Color::hex(0xf4c44e), 0.18));
    let glass = scene.add_material3d(Material3D::glass(Color::hex(0x52d8f8), 0.05, 1.333));
    let neon = scene.add_material3d(Material3D::emissive(Color::hex(0xffa438), 3.6));
    let tiled = scene.add_material3d(Material3D::standard(Color::WHITE).with_base_color_texture(checker_tex));

    let hero = scene.add_mesh_node("鎏金球", sphere, gold, Transform3D::from_xyz(-1.5, 0.6, 0.0));
    scene.add_mesh_node("折射玻璃球", sphere, glass, Transform3D::from_xyz(0.0, 0.6, 0.0));
    scene.add_mesh_node("HDR 自发光球", sphere, neon, Transform3D::from_xyz(1.5, 0.6, 0.0));
    scene.add_mesh_node("贴图球", sphere, tiled, Transform3D::from_xyz(0.0, 0.6, -1.6));

    // GPU 实例化：同网格一次提交绘制多份实例
    let cube = scene.add_mesh(MeshData::cube(0.28));
    let batch = scene.add_mesh_node("装饰方阵", cube, gold, Transform3D::IDENTITY);
    scene.set_node_instances(
        batch,
        (0..6)
            .map(|i| InstanceData::new(Transform3D::from_xyz(-1.25 + i as f32 * 0.5, 0.14, 1.4)))
            .collect(),
    );

    (scene, hero)
}
```

## 多光源分簇、局部光软阴影、大气雾与 LOD 裁剪

面向大场景与复杂布光，`aureole-3d` 内置四项与现代实时渲染管线对齐的基础能力，全部开箱即用且不增加空闲成本：

- **3D Clustered Forward 多光源（最多 256 盏）**：渲染器每帧将视锥体划分为 `16 × 9 × 24 = 3,456` 个三维空间簇（透视对数切片 / 正交线性切片），把 `set_point_lights` 与 `set_spot_lights` 注册的动态光源（合计上限 256 盏）按包围球归入对应簇中；片元着色只遍历自身所在簇的光源列表，避免大场景灯光过多拖慢帧率。
- **懒分配局部光软阴影图集（聚光灯 + 360° 全向点光源）**：`SpotLight::with_shadows(true)` 与 `PointLight::with_shadows(true)` 默认关闭（未开启时局部阴影图集为 **0 MB 显存**）。首次有局部光源开启阴影时，按需创建 `512 × 512 × 12` 深度纹理数组与 9-tap PCF 硬件比较滤波：
  - 每盏聚光灯占用 **1 个槽位**（最多同时 12 盏阴影聚光灯），并做 6 平面阴影视锥剔除；
  - 每盏全向点光源占用 **6 个槽位**（立方体 6 面 360° 软阴影，带 4 纹素无缝跨面边距，最多同时 2 盏阴影点光或与聚光灯任意混排，超出 12 槽时优先保证距相机最近的光源）；
  - 骨骼蒙皮与 GPU 实例化网格自动参与局部阴影投射。
- **解析距离 / 高度大气雾与太阳散射**：在 `Environment3D::fog` 中使用 `FogOptions::distance(color, density, start)` 或 `FogOptions::height(color, density, start, height_base, height_falloff)` 开启，并可链式 `.with_max_opacity(...)` 与 `.with_inscattering(sun_color, intensity)`。底层沿视线做闭式高度积分，使山谷低处起雾而高耸塔顶/山巅穿透雾层，同时天空地平线与无限参考网格同步融入雾色。
- **球 + AABB 紧密视锥剔除与多级距离 LOD**：
  - 所有节点默认先做包围球快速初筛、再对静态网格做世界空间 AABB 正顶点精确剔除，跳过镜头外的全部 Draw Call（可在 `RenderStats3D::culled_nodes` 查看实时剔除数）；对需要常驻不剔除的特殊节点可调用 `scene.set_frustum_cull(node, false)`。
  - 调用 `scene.set_node_lods(node, vec![LodLevel::new(dist, mesh_id), ...])` 注册多级细节网格后，主通道、阴影通道与 GPU 拾取会自动按节点到相机的距离选用最高满足 `dist >= min_distance` 的网格。

```rust
/// 3D Clustered Forward 多光源、聚光/点光局部软阴影、指数高度大气雾与多级距离 LOD
fn clustered_scene_with_fog_and_lod() -> Element {
    let scene = Scene3D::new();
    scene.set_environment(|env| {
        env.backdrop = EnvironmentBackdrop::Sky;
        env.fog = FogOptions::height(Color::hex(0xc8dcf0), 0.045, 2.0, 0.0, 0.28)
            .with_max_opacity(0.92)
            .with_inscattering(Color::hex(0xffd28a), 0.55);
    });

    // 为同一模型注册近/中/远三级网格，渲染器按相机距离自动切换 LOD
    let hi_mesh = scene.add_mesh(MeshData::sphere(0.9, 32, 20));
    let med_mesh = scene.add_mesh(MeshData::sphere(0.9, 14, 10));
    let low_mesh = scene.add_mesh(MeshData::cube(1.4));
    let mat = scene.add_material3d(Material3D::standard(Color::hex(0xdbe4f0)).with_roughness(0.55));
    let tower = scene.add_mesh_node("灯塔雕塑", hi_mesh, mat, Transform3D::from_xyz(0.0, 0.9, 0.0));
    scene.set_node_lods(tower, vec![LodLevel::new(14.0, med_mesh), LodLevel::new(32.0, low_mesh)]);
    // 对超大或常驻背景体可关闭视锥剔除（普通物体保持默认 true 即可）
    scene.set_frustum_cull(tower, true);

    // 1 盏开启 6 面 360° 全向软阴影的点光源 + 16 盏动态氛围点光源（上限 256 盏）
    let mut points = vec![
        PointLight::new(Vec3::new(0.0, 2.2, 2.0), Color::hex(0xffe0a0), 16.0, 12.0).with_shadows(true),
    ];
    for i in 0..16 {
        let a = i as f32 * std::f32::consts::TAU / 16.0;
        points.push(PointLight::new(Vec3::new(a.cos() * 4.5, 1.0, a.sin() * 4.5), Color::hex(0x60a5fa), 5.0, 4.5));
    }
    scene.set_point_lights(points);

    // 1 盏开启透视软阴影的舞台聚光灯（每盏聚光灯仅占局部阴影图集 1 槽）
    scene.set_spot_lights(vec![
        SpotLight::new(
            Vec3::new(-4.0, 5.0, 3.0),
            Vec3::new(4.0, -5.0, -3.0),
            Color::hex(0xfff4de),
            24.0,
            18.0,
            0.30,
            0.52,
        )
        .with_shadows(true),
    ]);

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.9, 0.0), 0.55, 0.35, 7.5);
    let stats = RenderStatsHandle::new();
    viewport_3d(scene, camera)
        .auto_theme(false)
        .stats(stats)
        .size(480, 320)
        .into_element()
}
```

## 镜面反射（SSR）、物理景深（DOF）、色彩分级与 2D 界面嵌入 3D 表面

`aureole-3d` 进一步打通了材质过滤、后处理画质与 2D/3D 零拷贝深度融合：

- **自动全链 Mipmap、16× 各向异性与 Specular AA**：任意上传到 `Scene3D::add_texture` 的贴图在 GPU 上一级级生成完整 Mipmap 链（sRGB 贴图在线性空间里平均）并启用 `16×` 各向异性采样；PBR 片元着色器同时基于世界法线屏幕导数（`dpdx`/`dpdy`）执行几何曲率 Specular AA，消除远距细网格与掠射角地砖的摩尔纹与高光闪烁。
- **自发光纹理槽与 UV 变换**：`Material3D` 支持 `emissive_texture` 独立发光贴图槽与 `uv_scale` / `uv_offset` / `uv_rotation` 材质级 UV 变换（同步兼容 glTF 2.0 `emissiveTexture` 与 `KHR_texture_transform` 扩展）。
- **懒分配物理粗糙度感知 SSR（`SsrOptions`）**：默认关闭时零显存、零渲染开销；设置 `env.ssr = SsrOptions::enabled()` 后按需分配反射 G-Buffer 与反射目标（1600px 以内 1:1 原生分辨率、超高分屏自动按比例封顶保高刷），沿屏幕空间超密步进执行最高 256 步确定性追踪，结合全 MSAA 最前景深度解析、连续曲面亚像素精化与厚度平滑羽化杜绝边缘拉丝与分层伪影，镜面级极低粗糙度保留锐利倒影、中等粗糙度按粗糙度渐进柔化，并自动跳过超过 `max_roughness` 的哑光表面。
- **线性 HDR 散景景深（`DofOptions`）与色彩分级（`ColorGradingOptions`）**：内置于色调映射通道（关闭零开销），支持全 MSAA 前景深度解析防渗色 24-tap 黄金角旋转圆盘虚化，以及饱和度、对比度、冷暖色温与镜头暗角调节。
- **零拷贝 2D 界面嵌入 3D 表面 + 射线 UV 交互穿透**：
  - 用 `UiTexture::new([w, h], scale, clear, view)` 将任意完整的响应式 Aureole 2D 视图挂载为同 GPU 离屏界面纹理，经 `scene.add_ui_texture(ui.target())` 贴到平面（`MeshData::quad_xy`）、曲面大屏（`MeshData::curved_screen`）或任意带 UV 的三维网格上（渲染线程直绘采样，零 CPU 像素回读）；
  - 在 `viewport_3d` 上链式调用 `.ui_surface(screen_node, ui)` 后，鼠标悬停、左键点击、滑块拖拽与滚轮滚动命中该 3D 表面时，会自动按 BVH 精确三角形插值 UV 反向透传给内部 2D 视图，同步切换手型光标且不误触发相机旋转或缩放。完整空间控制台可运行 `cd packages && cargo run --release -p aureole-3d --example cyber_deck`；
  - 键盘也通：点到哪块面板，哪块得到键盘焦点，里面的输入框能打字、能用输入法（候选框跟着插入点投到屏幕上的位置），见下面的[三维里的界面面板与标注](#三维里的界面面板与标注)。

```rust
/// 懒分配 SSR 镜面反射、HDR 散景景深、色彩分级，以及将真实可交互 2D UI 零拷贝嵌入 3D 曲面屏
fn embedded_ui_and_cinematic_post() -> Element {
    let scene = Scene3D::new();
    scene.set_environment(|env| {
        env.backdrop = EnvironmentBackdrop::Solid(Color::hex(0x0b1222));
        env.dark_backdrop = true;
        // 懒分配半分辨率 SSR：关闭时零显存开销，开启后光泽地板自动映出 3D 屏幕倒影
        env.ssr = SsrOptions::enabled().with_intensity(0.95).with_max_roughness(0.45);
        // 线性 HDR 24-tap 散景景深与电影调色/暗角
        env.dof = DofOptions::new(4.5, 1.1).with_max_blur(8.0);
        env.color_grading = ColorGradingOptions::default()
            .with_saturation(1.06)
            .with_contrast(1.05)
            .with_vignette(0.28);
    });

    // 光泽地板使用平铺贴图（上传时自动生成全链 Mipmap 并启用 16× 各向异性过滤）
    let tile_tex = scene.add_texture(TextureData::checker(64, 4, Color::hex(0x1e293b), Color::hex(0x0f172a)));
    let floor_mat = scene.add_material3d(
        Material3D::standard(Color::WHITE)
            .with_base_color_texture(tile_tex)
            .with_uv_scale([6.0, 6.0])
            .with_roughness(0.08),
    );
    let floor = scene.add_mesh(MeshData::plane(12.0, 12.0, 2));
    scene.add_mesh_node("光泽地板", floor, floor_mat, Transform3D::IDENTITY);

    // 挂载任意响应式 Aureole 2D 视图为同 GPU 零拷贝界面纹理
    let active = signal(false);
    let ui_tex = UiTexture::new(
        [360.0, 220.0],
        2.0,
        Color::hex(0x0f172a),
        column()
            .full_size(true)
            .padding(16)
            .align(Align::Center)
            .justify(Justify::Center)
            .child(
                row()
                    .padding_x(20)
                    .padding_y(12)
                    .radius(12)
                    .cursor(Cursor::Pointer)
                    .background(move || if active.get() { Color::hex(0x10b981) } else { Color::hex(0x2563eb) })
                    .on_click(move || active.update(|v| *v = !*v))
                    .child(text(move || if active.get() { "已启动" } else { "点击 3D 屏幕按钮" }).color(Color::WHITE)),
            ),
    );

    let screen_tex = scene.add_ui_texture(ui_tex.target());
    let screen_mat = scene.add_material3d(
        Material3D::standard(Color::WHITE)
            .with_roughness(0.4)
            .with_base_color_texture(screen_tex)
            .with_emissive([0.95, 0.95, 0.95])
            .with_emissive_texture(screen_tex),
    );
    let screen_mesh = scene.add_mesh(MeshData::curved_screen(2.8, 1.72, 0.42, 24));
    let screen_node = scene.add_mesh_node("交互曲面屏", screen_mesh, screen_mat, Transform3D::from_xyz(0.0, 1.3, 0.0));

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 1.15, 0.0), 0.15, 0.15, 4.5);
    viewport_3d(scene, camera)
        .auto_theme(false)
        // 绑定 3D 节点后，悬停、点击、拖拽与滚轮会自动按精确三角形 UV 透传给内部 2D 界面
        .ui_surface(screen_node, ui_tex)
        .size(480, 320)
        .into_element()
}
```

## BVH 防穿墙滑动碰撞与漫游控制

无需引入第三方物理引擎，碰撞模块（`collision` 特性）直接复用已懒构建缓存的网格 BVH 提供 $O(\log N)$ 三角级空间碰撞与漫游能力。它是一个扩展 trait `SceneCollision`，在查询快照 `SceneQuery` 上算（不锁着场景），`Scene3D` 上也能直接调：

- **单节点碰撞开关**：所有可见节点默认 `collidable = true`；对无需阻挡漫游的装饰性薄片、天空罩或光幕可调用 `scene.set_collidable(node, false)` 跳过碰撞。
- **精确求交与防穿墙滑动**：`intersect_sphere` / `intersect_capsule` 返回最深接触点与推离法线（支持父子层级、非均匀缩放与 GPU 实例化批次）；`move_and_slide_sphere` / `move_and_slide_capsule` 自动按半径子步防薄墙穿透，并在墙面与拐角处沿切线平滑滑行，返回含 `grounded` / `hit_wall` / `hit_ceiling` 的 `SlideResult`。连续几次查询时先取一份 `scene.query()` 再在它上面调，只取一次快照。
- **自由飞行一键防穿墙与角色控制器**：
  - 给 `OrbitCamera` 链式配置 `.with_collision(&scene, 0.5)` 后，在 `CameraMode::Fly` 飞行模式下相机每次推进（`advance`）都贴墙滑行、不穿模；它用的是相机的眼点约束（`set_eye_constraint`），自己的约束（限制在房间里、贴着地形）也能这么接；
  - 若需要第一/第三人称建筑漫游或轻量游戏控制，可直接使用无头 `CharacterController3D`，内置重力、跳跃、可行走坡度判定与矮台阶自动迈步（`step_height`）。

```rust
/// BVH 零依赖球/胶囊体滑动碰撞、角色台阶自动迈步与自由飞行防穿墙漫游
fn walkthrough_collision_demo() {
    let scene = Scene3D::new();
    let cube = scene.add_mesh(MeshData::cube(1.0));
    let mat = scene.add_material3d(Material3D::default());
    scene.add_mesh_node(
        "地面",
        cube,
        mat,
        Transform3D::from_translation(Vec3::new(0.0, -0.5, 0.0)).with_scale(Vec3::new(20.0, 1.0, 20.0)),
    );
    scene.add_mesh_node(
        "墙体",
        cube,
        mat,
        Transform3D::from_translation(Vec3::new(0.0, 1.5, -3.0)).with_scale(Vec3::new(10.0, 3.0, 0.4)),
    );
    // 装饰性薄片可关闭碰撞，不阻挡漫游
    let decor = scene.add_mesh_node("光幕", cube, mat, Transform3D::from_xyz(1.5, 1.0, 0.0));
    scene.set_collidable(decor, false);

    // 方式一：自由飞行相机防穿墙，飞近墙面贴着滑过去
    let camera = OrbitCamera::new()
        .with_orbit(Vec3::new(0.0, 1.5, -2.0), 0.0, 0.0, 3.0)
        .with_collision(&scene, 0.5);
    camera.set_mode(CameraMode::Fly);
    camera.set_fly_input(1.0, 0.4, 0.0, false);
    camera.advance(1.0 / 60.0);

    // 方式二：无头胶囊体角色控制器（含重力、跳跃、坡度与台阶自动迈步）
    let mut character = CharacterController3D::new(Vec3::new(0.0, 0.05, 1.0))
        .with_capsule(0.35, 1.75)
        .with_step_height(0.35);
    let slide = character.step(&scene, Vec3::new(0.0, 0.0, -3.5), 0.0, 1.0 / 60.0);
    let _eye = character.eye_position();
    let _ = slide.grounded;
}
```

## glTF 2.0 / GLB 资产导入与骨骼变形动画

`aureole-3d` 自带 glTF 2.0 / GLB 解析（纯 Rust，不依赖别的库）：

- **后台加载**：在主线程的异步任务里调 `load_gltf_async(path).await`（里面用 `aureole::spawn_blocking` 在后台线程解码网格、贴图、骨骼、动画，不卡主线程和渲染，异步任务机制见[第 16 章](16-异步任务与数据资源.md)）；同步解析可用 `GltfAsset::from_file`、`GltfAsset::from_glb_bytes` 或 `GltfAsset::from_gltf_bytes`。失败时返回 `GltfError`：`Io`（读文件失败，带路径）或 `Invalid`（内容不对）。坏文件、恶意文件只会返回错误，不会让程序崩掉或吃光内存（写错的个数按实际数据读，JSON 最多嵌套 128 层，下标越界、偏移溢出都报错）。
- **一键实例化**：调用 `let inst = asset.instantiate(&scene);` 自动注册全部贴图、材质、网格、层级节点、`Skin3D` 蒙皮与 `MorphTarget` 变形目标，并返回绑定好真实 `NodeId` 的 `inst.player: AnimationPlayer`。
- **播放与混合**：把 `AnimationPlayer` 经 `.driver(player)` 挂进 `viewport_3d`，播放期间自动按显示器刷新率推进，暂停后自动休眠；支持 `play(idx)`、`crossfade_to(idx, duration)` 平滑交叉过渡、`set_speed`、`set_looping` 与 `seek`。若需手写程序化循环动画（如风车旋转、浮岛悬浮），也可以直接构造 `AnimationClip` 与 `AnimationTrack` 交给 `AnimationPlayer::new(vec![clip])`。

```rust
/// 后台异步加载 glTF/GLB 资产、挂载动画播放器并支持片段平滑交叉切换
fn gltf_viewer(path: PathBuf) -> Element {
    let scene = Scene3D::new();
    let camera = OrbitCamera::new().with_orbit(Vec3::ZERO, 0.6, 0.35, 5.0);
    let player = AnimationPlayer::new(Vec::new());
    let status = signal("正在后台加载模型…".to_owned());

    let scene_bg = scene.clone();
    let cam_bg = camera.clone();
    let player_bg = player.clone();
    aureole::spawn_local(async move {
        match load_gltf_async(&path).await {
            Ok(asset) => {
                let inst = asset.instantiate(&scene_bg);
                cam_bg.focus_bounds(scene_bg.world_bounds());
                // 若资产包含多个动作剪辑，可用 crossfade_to 在两段骨骼/变形动画间平滑过渡
                if inst.player.clip_count() > 1 {
                    inst.player.crossfade_to(1, 0.35);
                }
                status.set(format!("已载入 {} 个节点、{} 段动画", inst.nodes.len(), inst.player.clip_count()));
                let _ = player_bg;
            }
            Err(err) => status.set(format!("加载失败：{err}")),
        }
    });

    viewport_3d(scene, camera)
        .driver(player)
        .overlay(hud_pill(text(move || status.get())).position(px(12.0), px(12.0)))
        .size(480, 320)
        .into_element()
}
```

## 导入和导出

开启默认的 `formats` 与 `gltf` 特性后，`Scene3D` 内置零第三方依赖的多格式三维资产读写能力，全部解析器对坏文件（超大声明个数、越界下标、截断、非数字、超长单行）均只返回错误，不崩溃也不按恶意声明值预分配大块内存：

- **统一入口**：
  - `scene.import(path)` / `scene.import_bytes(bytes, format)`：按文件扩展名或字节特征自动识别 `.glb`、`.gltf`、`.obj`、`.stl`、`.ply`，解析并挂入场景后返回新建的根节点；
  - `scene.import_async(path, callback)`：在后台阻塞线程池读取并解析文件，完成后自动回到主线程实例化并执行回调（回调内可安全读写界面信号）；
  - `scene.export(path, node)`：按目标扩展名自动写出对应格式；传 `None` 导出整个场景，传 `Some(node)` 只导出该节点子树。
- **glTF 2.0 导出（`gltf` 特性）**：`scene.export_gltf(&options)` / `scene.export_gltf_subtree(root, &options)` 返回 `GltfExport`，支持 `.to_glb()` / `.write_glb(path)` 单文件二进制或 `.write_gltf(path)`（拆分 `.gltf` + `.bin` + PNG 贴图）。自动按场景原点与双精度锚点换算世界坐标，导出完整 PBR 材质扩展（清漆、透射、折射率、体积厚度与衰减、自发光强度、无光照、UV 变换）、内嵌 PNG 贴图、骨骼蒙皮、Morph Targets，以及可选相机、灯光（`KHR_lights_punctual`）与动画剪辑；自定义顶点数据不导出。
- **OBJ + MTL**：导入支持 `v`/`vt`/`vn`/`f`（三角形与多边形三角化、负索引与全部 `v/vt/vn` 写法）、`o`/`g`、`usemtl`、`mtllib`，按每个对象/组创建节点并按材质拆分子网格；MTL 支持 `Kd`、`Ks`/`Ns`（换算粗糙度）、`d`/`Tr`、`Ke`、`Ni`、`map_Kd`、`map_Bump`/`norm`，以及 PBR 扩展键 `Pr`、`Pm`、`map_Pr`、`map_Pm`。导出同步写出 `.obj`、`.mtl` 与静态 PNG 贴图。
- **STL**：自动区分文本与二进制（包括 80 字节头以 `solid` 开头的二进制文件，按 `84 + 50 × 三角形数` 准确判定）；通过 `StlImportOptions` 控制是否按位置合并顶点及输出面法线或平滑法线；导出支持 `StlFormat::{Binary, Ascii}`。
- **PLY**：导入支持文本、二进制小端与二进制大端，解析位置、法线、`s`/`t` 或 `u`/`v` 贴图坐标、0–255 或 0–1 顶点颜色以及多边形面列表，未知属性与未知元素自动跳过；导出支持 `PlyFormat::{BinaryLittleEndian, Ascii}`（带顶点颜色）。

```rust
/// 统一导入/导出多种三维格式（glTF/GLB、OBJ+MTL、STL、PLY），支持内存往返与后台异步导入
fn import_and_export_models(out_dir: &std::path::Path) -> Result<NodeId, FormatError> {
    let scene = Scene3D::new();
    let mesh = scene.add_mesh(MeshData::torus(0.6, 0.22, 24, 14));
    let mat = scene.add_material3d(Material3D::clearcoat_paint(Color::hex(0x3b82f6), 0.3, 0.2));
    let part = scene.add_mesh_node("主零件", mesh, mat, Transform3D::from_xyz(0.0, 0.6, 0.0));

    // 按扩展名统一导出：支持 .glb / .gltf / .obj / .stl / .ply（传 Some(part) 仅导出子树）
    let glb_path = out_dir.join("part.glb");
    scene.export(&glb_path, Some(part))?;
    scene.export(out_dir.join("part.obj"), Some(part))?;
    scene.export(out_dir.join("part.stl"), Some(part))?;
    scene.export(out_dir.join("part.ply"), Some(part))?;

    // 需要附带相机、灯光（KHR_lights_punctual）或骨骼动画时，直接走 export_gltf
    let gltf_export = scene
        .export_gltf(&GltfExportOptions::new().with_lights(true))
        .map_err(FormatError::Invalid)?;
    let glb_bytes = gltf_export.to_glb();

    // 同步导入文件，或从内存字节流按格式/自动识别导入
    let imported = Scene3D::new();
    let _from_mem = imported.import_bytes(&glb_bytes, ModelFormat::Glb)?;
    let root = imported.import(&glb_path)?;

    // 界面里不想卡主线程时，用 import_async 在后台线程池解析并自动回到主线程回调
    let status = signal(String::new());
    let _task = imported.import_async(&glb_path, move |res| match res {
        Ok(node) => status.set(format!("已导入节点 {node:?}")),
        Err(err) => status.set(format!("导入失败：{err}")),
    });

    Ok(root)
}
```

## 相机控制：轨道与自由飞行双模式

`OrbitCamera` 是线程安全的无头相机控制器，同时承载**轨道检视**与**第一人称自由飞行**两种模式：

- **轨道模式（`CameraMode::Orbit`，默认）**：
  - 左键拖：带阻尼地绕着转；
  - 右键 / 中键 / `Shift`+左键拖拽：屏幕平面平移；
  - 鼠标滚轮或触控板双指捏合：按当前距焦比例指数平滑缩放；
  - 触控板双指滑动：转视角，按住 `Shift` 平移，按住 `Command`/`Ctrl` 缩放（松手后的惯性不跟）；想让双指滑动默认平移或照旧缩放，在视口上调 `.trackpad_scroll(TrackpadScroll::Pan)` 或 `TrackpadScroll::Zoom`；
  - 双击视口空白或物体：平滑聚焦回整体或目标包围盒；
  - 用 `set_preset` 切换到 `ViewPreset` 的 `Perspective`、`Front`、`Right`、`Top` 或 `Isometric` 视角，用 `set_orthographic(bool)` 切换投影，用 `focus_bounds(scene.world_bounds())` 聚焦场景。
- **自由飞行模式（`CameraMode::Fly`）**：
  - 调用 `camera.set_mode(CameraMode::Fly)` 切换，设置 `camera.set_fly_speed(8.0)` 调节移动速度；
  - 视口内置 `W/A/S/D`（或方向键）前后左右移动、`E`/`Space` 上升、`Q` 下降、`Shift` 加速，鼠标拖拽环视四周；
  - 开启 `.pointer_lock_on_fly(true)` 后，点击视口会自动向宿主窗口申请硬件指针锁定（底层复用 `WindowHandle::set_cursor_locked(true)` 与 `WindowHandle::on_raw_mouse_delta` 获取无边界原始相对鼠标位移），按 `Esc` 或窗口失焦时自动释放指针。

使用 `.continuous(false)` 时，按钮、菜单或后台线程可直接修改 `OrbitCamera` 的克隆。所有使用同一相机的视口都会自动重画，无需调用 `request_redraw()`。`set_orbit` 立即定位，`set_preset` 和 `focus_bounds` 在过渡期间连续出帧。自由飞行时，松开按键后将 `set_fly_input` 的三个方向分量归零，阻尼停稳且没有其他动画时视口恢复空闲。

### 同步多个视口

对几个视口传入同一个 `OrbitCamera`、`AnimationPlayer` 或 `ParticleSystem3D` 的克隆，控制器按宿主的绝对时间推进。同一时间戳只推进一次，较早的时间戳不会倒退。第一次挂载只校时，所有视口卸载再挂载时重新校时。开始运动时忽略超过 100 毫秒的静置积压。离屏序列和手动 `advance` 使用调用者给定的时间，不参与实时视口合并。

暂停时 `player.seek(seconds)` 也会显示新姿态。空播放器、零倍速和播到末尾的非循环剪辑不会持续出帧。恢复播放、启用粒子、提交 GPU 拾取、修改元素手柄或测量结果会唤醒相关视口。每个需要独立拾取的视口使用自己的 `GpuPickQueue`，查询只由第一个消费队列的视口处理。

## 拾取、框选、3D 变换操控器与 3D 锚定 2D 浮层

- **CPU BVH 精确单击拾取**：调用 `.on_pick(move |hit: Option<PickHit>| ...)` 后，单击视口会以懒缓存的 `MeshBvh` 对命中包围盒的网格做 $O(\log N)$ 三角形精确求交，返回命中的 `node`、可选 `instance` 下标、世界交点 `position`、法线 `normal` 与三角形索引 `triangle`。
- **矩形框选多选**：注册 `.on_box_select(move |items: Vec<PickItem>| ...)` 后，默认按住 `Ctrl`/`Cmd`+左键拖拽（或设 `.box_select_mode(true)` 直接左键拖拽）即可实时画出半透明选框，松手返回框内全部可见节点与实例。
- **按需 GPU 整数 ID 缓冲拾取**：对于包含复杂骨骼蒙皮形变或高密实例化遮挡的像素级查询，将 `GpuPickQueue::new()` 绑定到 `.pick_queue(queue)`，需要时调用 `queue.request_pixel(pos, cb)` 或 `queue.request_box(min, max, cb)`。渲染器仅在队列非空的那一帧画一次离屏 `Rg32Uint` 整数 ID 图并排上回读，回读不阻塞渲染，结果一般在之后一两帧交给回调（悬停高亮这类每次移动都拾取的用法也不会掉帧）；平时不多占显存、不多花时间。
- **顶层 3D 变换操控器（Gizmo）**：绑定 `.gizmo(gizmo)` 后，选中节点会自动在顶层（不被场景遮挡）绘制红/绿/蓝三轴与三平面手柄，支持 `GizmoMode::{Translate, Rotate, Scale}`、悬停高亮、射线拖拽实时写回场景节点，以及 `gizmo.set_snap(translate, rotate_deg, scale)` 吸附步长。外部调用 `gizmo.select`、`set_mode` 或 `set_visible` 改变状态后，挂载该手柄的视口会自动重画。
- **3D 世界坐标锚定 2D UI**：通过 `.anchor(|| world_pos, view)` 或 `.anchor_node(node_id, offset, view)` 可以把任意原生 Aureole 2D 组件（标签胶囊、指标卡片、交互按钮、气泡菜单）绑定到三维空间坐标上。相机移动或节点运动时通过 GPU 合成层平移实时贴合目标点，目标转到相机背面时自动隐去，完全保持 2D 文本与矢量图标的视网膜级锐利度。被物体挡住时变淡或藏起来、互相压住时让开见[三维里的界面面板与标注](#三维里的界面面板与标注)。

```rust
/// 精确拾取、拉框多选、3D 变换操控器（Gizmo）与 3D 世界坐标锚定 2D 浮标
fn interactive_workbench_viewport() -> Element {
    let scene = Scene3D::new();
    let mesh = scene.add_mesh(MeshData::box_mesh(1.0, 1.0, 1.0));
    let mat = scene.add_material3d(Material3D::standard(Color::hex(0x3b82f6)));
    let box_node = scene.add_mesh_node("核心部件", mesh, mat, Transform3D::from_xyz(0.0, 0.5, 0.0));

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.5, 0.0), 0.7, 0.4, 4.8);
    let gizmo = GizmoState::new();
    gizmo.select(Some(box_node));
    gizmo.set_mode(GizmoMode::Translate);
    gizmo.set_snap(Some(0.25), Some(15.0), Some(0.1));

    let pick_queue = GpuPickQueue::new();
    let info = signal("点击选中 · Ctrl+拖拽框选 · 拖动彩轴变换".to_owned());

    let scene_pick = scene.clone();
    let gizmo_box = gizmo.clone();
    viewport_3d(scene, camera)
        .gizmo(gizmo)
        .pick_queue(pick_queue)
        .on_pick(move |hit| match hit {
            Some(h) => {
                let name = scene_pick.node_name(h.node).unwrap_or_default();
                info.set(format!("命中 {name}（三角面 #{}）", h.triangle));
            }
            None => info.set("点击空白处取消选中".to_owned()),
        })
        .on_box_select(move |items| {
            if let Some(first) = items.first() {
                gizmo_box.select(Some(first.node));
            }
            info.set(format!("框选命中 {} 项", items.len()));
        })
        // 任意原生 2D 组件直接锚定在 3D 节点上方，随 Gizmo 拖动与相机移动实时跟随
        .anchor_node(box_node, Vec3::new(0.0, 0.85, 0.0), hud_pill(text("核心部件")))
        .overlay(hud_pill(text(move || info.get())).inset_left(px(12.0)).inset_bottom(px(12.0)))
        .size(480, 320)
        .into_element()
}
```

## GPU 实例化粒子、多视口共享与性能遥测

- **引擎级三维粒子系统（`ParticleSystem3D`）**：基于单次 GPU 实例化提交驱动数千至上万粒子，内置 `ParticleOptions::{sakura_petals, fireflies, autumn_leaves, snowflakes, waterfall_mist}` 五套生态预设，也支持自定义重力、风场、旋涡、湍流、生命周期尺寸/HDR 颜色曲线与 `EmitterShape::{Point, Box, Sphere, Ring, Cone}` 发射器形状。
- **多视口共享场景**：多个 `viewport_3d` 直接传入同一个 `scene.clone()` 即可共享场景图状态，网格、贴图在同一块 GPU 上只传一份、只占一份显存（`scene.gpu_usage()` 查看视口数、网格贴图个数和大约字节数；视口都关了自动放掉）（例如主透视视口 + 右侧正交俯视/三视图，或放进[第 29 章](29-工作台停靠布局.md)的 `aureole-dock` 任意拆分停靠）。在一个视口中拖动 Gizmo 或修改信号，其他视口同帧联动刷新。
- **定位慢帧** 用 `stats.snapshot().cpu` 查看渲染器准备、资源更新、批次准备和命令编码四段 CPU 毫秒数，`total_ms()` 返回四段之和。它不含宿主提交、等待 GPU 或屏幕呈现。结合 `pass_timings` 和独立的端到端计时判断瓶颈。没有安装统计句柄时不读取这些计时点。
- **实时性能遥测**：将 `RenderStatsHandle::new()` 绑定到 `.stats(handle)`，即可通过 `handle.snapshot()` 读取 `RenderStats3D`（`fps`、`frame_ms`、`draw_calls`、`triangles`、`instances`、`visible_nodes`、`culled_nodes`、`active_lights`、`local_shadow_casters`、`resolution`），配合异步定时轮询展示在角落 HUD 中。

```rust
/// GPU 实例化三维粒子、双视口共享同一场景与实时性能遥测
fn particles_and_split_view() -> Element {
    let scene = Scene3D::new();
    let cube = scene.add_mesh(MeshData::cube(1.0));
    let p_mat = scene.add_material3d(Material3D::emissive(Color::hex(0xffb4d2), 1.2));
    let p_node = scene.add_mesh_node("樱瓣粒子", cube, p_mat, Transform3D::IDENTITY);
    scene.set_cast_shadows(p_node, false);

    let particles = ParticleSystem3D::new();
    let cfg = ParticleOptions::sakura_petals(Vec3::new(0.0, 4.0, 0.0), Vec3::new(5.0, 2.0, 5.0), 800);
    particles.add_emitter(p_node, cfg, &scene);

    let cam_persp = OrbitCamera::new().with_orbit(Vec3::ZERO, 0.6, 0.35, 9.0);
    let cam_ortho = OrbitCamera::new().with_orbit(Vec3::ZERO, 0.0, 1.48, 12.0);
    cam_ortho.set_orthographic(true);

    let stats = RenderStatsHandle::new();

    row()
        .gap(8)
        .size(680, 300)
        .child(
            viewport_3d(scene.clone(), cam_persp)
                .driver(particles)
                .stats(stats)
                .continuous(true)
                .grow(1),
        )
        .child(
            viewport_3d(scene, cam_ortho)
                .continuous(true)
                .width(240),
        )
}
```

## 直接用 `gpu_surface` 和自定义渲染通道

要接自己的 WGSL 着色器、计算管线、体渲染、点云或者自己的引擎，有两种做法：

1. **直接构建在 `aureole::gpu::gpu_surface` 之上**（无需依赖 `aureole-3d`）：
   - 渲染闭包接收 `&mut GpuFrameContext<'_>`，包含共用的 `adapter`、`device`、`queue`、渲染线程当帧的 `encoder`、`target` / `target_view`、物理像素尺寸 `size`、`scale_factor`、宿主时间 `time`（`Duration`）、表面帧间隔 `dt`（浮点秒），以及 `resized` / `device_changed` 重建标志（用于按需重建深度缓冲、MSAA 纹理或管线）；
   - 通常直接向 `cx.encoder` 编码。若要单独提交跨视口的贴图生成或提前回读的命令，使用 `cx.submit(encoder.finish())`。直接向原始队列提交会绕过 Windows 软件设备的并发保护。
   - 主线程通过 `.prepare(move || ...)` 追踪 `Signal` / `Memo`，变化时自动标脏并在当帧重绘；后台线程也可随时通过 `GpuSurfaceHandle::request_redraw()` 唤醒重绘；
   - `SurfaceFormat::Srgb8`（默认）输出 `Rgba8UnormSrgb`，`SurfaceFormat::Hdr16` 输出 `Rgba16Float` 线性广色域/HDR（两者均按**预乘 Alpha**合成）。
2. **向 `aureole-3d` 管线注入 `CustomPassHook`**：
   - 调用 `scene.add_custom_pass(hook)` 或 `viewport.pass(hook)` 在不放弃内置 PBR/阴影/相机/拾取的前提下插入自定义 `wgpu` 通道，支持 `AfterDepthPrepass`、`AfterOpaque`、`AfterTransparent`、`AfterGeometry`、`BeforeTonemap`、`AfterTonemap` 六个阶段，并可直接读取 `hdr_view`、`depth_view`、`depth_sample_view`、`normal_view`、`motion_view` 与共享的 `timer` 计时帮手（详见[引擎怎么接](#引擎怎么接)）。
3. **按应用定制 GPU 能力与高帧率出帧（试验性）**：
   - 启动应用时可通过 `App::gpu_requirements(GpuRequirements)` 指定需要的 `optional_features`、`required_features`、`limits` 以及 `allow_experimental`（见下文[GPU 能力定制](#gpu-能力定制)）；渲染回调里用 `cx.granted_features()` / `cx.granted_limits()`、其他地方用 `aureole::gpu::granted_features()` / `granted_limits()` 查询最终拿到的设备能力。
   - 当窗口开启 `PresentMode::Immediate`（见[第 18 章](18-多窗口菜单栏托盘.md#呈现方式与帧队列深度试验性)）时，在连续出帧的 `gpu_surface` 上调用 `.uncapped(true)`（或运行期用 `GpuSurfaceHandle::set_uncapped(true)`，`viewport_3d` 同样提供 `.uncapped(true)`），渲染线程会以非阻塞轮询方式持续出帧，突破显示器刷新率上限。

```rust
/// 核心层自定义 GPU 能力、呈现方式与不限帧率 GPU 表面
fn configure_gpu_and_present() {
    let reqs = GpuRequirements::new()
        .optional_features(wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TEXTURE_COMPRESSION_BC)
        .limits(wgpu::Limits { max_bind_groups: 8, ..wgpu::Limits::default() });

    let _builder = App::new(|| {
        // 无帧上下文的代码也能查询当前设备最终拿到的特性
        let has_ts = granted_features().is_some_and(|f| f.contains(wgpu::Features::TIMESTAMP_QUERY));
        let surface = gpu_surface(|cx: &mut GpuFrameContext<'_>| {
            let _feats = cx.granted_features();
            let _pass = cx.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("uncapped_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: cx.target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        })
        .continuous(true)
        // 在 Immediate 窗口下连续出帧时突破显示器刷新率上限
        .uncapped(true)
        .size(320, 200);
        column().gap(6).child(text(format!("时间戳查询：{has_ts}"))).child(surface)
    })
    .gpu_requirements(reqs)
    .present_mode(PresentMode::Immediate)
    .max_frame_latency(1);
}
```

```rust
/// 直接用 `aureole::gpu::gpu_surface`：在同一个 CommandEncoder 里编码自己的 wgpu 通道
fn custom_wgpu_viewport() -> Element {
    let tint = signal([0.12_f32, 0.36, 0.72]);
    let shared_tint = Arc::new(Mutex::new([0.12_f32, 0.36, 0.72]));
    let shared_for_render = Arc::clone(&shared_tint);
    let handle = GpuSurfaceHandle::new();

    gpu_surface(move |cx: &mut GpuFrameContext<'_>| {
        let [r, g, b] = *shared_for_render.lock().unwrap();
        let _pass = cx.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("custom_clear_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: cx.target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r: r.into(), g: g.into(), b: b.into(), a: 1.0 }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    })
    .format(SurfaceFormat::Srgb8)
    .handle(handle)
    .prepare(move || {
        // 闭包在主线程响应式作用域中运行：读取任意 Signal 变化时自动触发单帧重绘
        *shared_tint.lock().unwrap() = tint.get();
    })
    .size(320, 200)
    .radius(12)
    .clip(true)
    .into_element()
}

/// 向 `aureole-3d` 管线注入自定义渲染通道钩子（线性 HDR 阶段或色调映射后叠加阶段）
struct OverlayPass;

impl CustomPassHook for OverlayPass {
    fn stage(&self) -> CustomPassStage {
        CustomPassStage::AfterTonemap
    }

    fn encode(&mut self, cx: &mut CustomPassContext<'_>) {
        let _ = (cx.device, cx.queue, &mut *cx.encoder, cx.color_view, cx.view_proj);
    }
}
```

## 线和点

编辑器里的轮廓线、坐标轴、尺寸线、测量点、点云都不是三角网格。线段集 `LineSet`、点集 `PointSet` 像网格一样登记（`add_lines` / `add_points`，`replace_*`、`remove_*`），用线节点、点节点摆进场景（`add_line_node` / `add_point_node`，有父子层级、跟着节点变换）：

- **按屏幕像素**：`LineStyle::new(宽, 颜色)` 的线宽、`PointStyle::new(直径, 颜色)` 的点径是逻辑像素，远近一样粗；`dashed(实, 虚)` 是虚线；点默认是圆的。
- **遮挡**：默认被物体挡住（`DepthMode::Test`，带一点深度偏移，贴在面上的线不闪），`.on_top()` 总在最上面；穿过相机的线先截到相机前面再画，不会翻过来横穿屏幕。
- **轮廓**：`LineSet::from_mesh_edges(&mesh, 30.0, 颜色)` 取网格的开口边和折角超过 30° 的棱，光滑曲面上的三角形边不算。
- **拾取**：查询快照上的 `pick_line(相机, 视口尺寸, 屏幕位置, 容差像素)`、`pick_point(...)` 按屏幕像素的容差找最近的，线上的落点透视下也对。
- 管线第一次画到线或点时才建，不用的应用不多花。

```rust
/// 线和点：网格的轮廓线、虚线的辅助线、总在最上面的测量点；线宽、点径按屏幕像素算
fn wireframe_annotations() -> Element {
    let scene = Scene3D::new();
    let part = MeshData::box_mesh(1.6, 0.6, 1.0);
    // 轮廓：开口边和折角超过 30° 的棱（光滑曲面上的三角形边不算）
    let outline = scene.add_lines(LineSet::from_mesh_edges(&part, 30.0, [0.1, 0.1, 0.12, 1.0]));
    let mat = scene.add_material3d(Material3D::standard(Color::hex(0xd8dde6)));
    let body = scene.add_mesh_node("零件", scene.add_mesh(part), mat, Transform3D::from_xyz(0.0, 0.3, 0.0));
    let edges = scene.add_line_node("轮廓", outline, LineStyle::new(1.5, [1.0; 4]), Transform3D::IDENTITY);
    scene.set_parent(edges, Some(body));

    // 虚线的中心线，被零件挡住的部分看不到
    let axis = scene.add_lines(LineSet::new().with_segment(Vec3::new(-1.5, 0.3, 0.0), Vec3::new(1.5, 0.3, 0.0), [0.9, 0.3, 0.2, 1.0]));
    scene.add_line_node("中心线", axis, LineStyle::new(1.0, [1.0; 4]).dashed(6.0, 4.0), Transform3D::IDENTITY);

    // 测量点：圆点，总在最上面
    let points = scene.add_points(PointSet::from_positions(vec![Vec3::new(-0.8, 0.6, 0.5), Vec3::new(0.8, 0.6, 0.5)]));
    scene.add_point_node("测量点", points, PointStyle::new(8.0, [0.2, 0.5, 1.0, 1.0]).on_top(), Transform3D::IDENTITY);

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.3, 0.0), 0.6, 0.45, 4.0);
    let query_scene = scene.clone();
    let hint = signal(String::from("点线或点试试"));
    viewport_3d(scene, camera.clone())
        .on_pick(move |_| {
            // 线和点按屏幕像素的容差拾取（网格的拾取走 PickHit）
            let size = [480.0, 320.0];
            let view = query_scene.query();
            let cam = camera.snapshot();
            let at = cam.world_to_screen(Vec3::new(0.0, 0.3, 0.0), size).unwrap_or_default();
            if let Some(hit) = view.pick_line(&cam, size, at, 6.0) {
                hint.set(format!("线段 #{}，离指针 {:.1} 像素", hit.segment, hit.distance_px));
            }
        })
        .overlay(hud_pill(text(move || hint.get())).inset_left(px(12.0)).inset_bottom(px(12.0)))
        .size(480, 320)
        .into_element()
}
```

## 大坐标：场景原点和双精度锚点

单精度浮点在离原点几千公里的地方只能分辨半米，地理信息、厂区、城市模型直接用世界坐标会抖、会挤在一起。做法是把场景的原点放在关心的地方附近：

- `scene.set_origin(DVec3)`：场景原点（双精度世界坐标），场景里单精度的坐标都相对它；挪原点时相机跟着挪，画面不跳，参考网格的格线和坐标轴按世界对齐。
- `scene.set_node_anchor(node, DVec3)`：根节点用双精度的世界坐标摆，挪原点时按它精确重算；`node_world_position_f64` 取双精度位置。
- `scene.set_auto_origin(Some(距离))`：相机目标离原点超过这么远时把原点挪过去（漫游、飞行很远的场景）。
- `to_local` / `to_world` 在双精度世界坐标和场景坐标之间换算。

```rust
/// 大坐标：地理、厂区这种几千公里的坐标，单精度在那么远只能分辨半米。
/// 场景原点设在关心的地方附近，模型用双精度的锚点摆；相机走远时原点自动跟过去
fn georeferenced_site() -> Scene3D {
    let scene = Scene3D::new();
    let site = DVec3::new(-2_178_000.25, 4_388_500.5, 4_070_100.75);
    scene.set_origin(site);
    let mat = scene.add_material3d(Material3D::default());
    let mesh = scene.add_mesh(MeshData::cube(1.0));
    for (i, offset) in [DVec3::new(0.0, 0.0, 0.0), DVec3::new(0.12, 0.0, 0.0)].into_iter().enumerate() {
        let pole = scene.add_mesh_node(format!("桩 {i}"), mesh, mat, Transform3D::IDENTITY);
        // 双精度世界坐标：挪原点时按它精确重算，两根相隔 12 厘米的桩分得清
        scene.set_node_anchor(pole, site + offset);
    }
    // 相机目标离原点超过 5 公里时把原点挪过去（画面不跳）
    scene.set_auto_origin(Some(5_000.0));
    // 单精度坐标和双精度世界坐标互相换算
    let local = scene.to_local(site + DVec3::new(10.0, 0.0, 0.0));
    let _world = scene.to_world(local);
    scene
}
```

## 自定义材质着色器和顶点数据

内置的材质覆盖不了的样子（仿真结果的云图、斑马纹曲面检查、程序纹理、卡通着色、剖切），用 WGSL 写一个 `surface` 函数：引擎在打光之前调它，改完的表面照常打光、投影、加雾、色调映射。

```wgsl
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    out.base_color = vec4<f32>(input.custom.xyz, 1.0);
    return out;
}
```

- **能读的**（`input`）：`world_position`（相对场景原点）、`normal`（几何法线）、`view_direction`、`uv`（套过材质的 UV 变换）、`color`（顶点色乘实例色）、`custom`（网格每个顶点的自定义数据，插值过，没有时是 0）、`params`（材质的四组参数）、`time`、`front_facing`；还能自己采样两张贴图 `shader_tex0`、`shader_tex1`（`shader_sampler`）。
- **能改的**（`s`）：`base_color`（a 是不透明度）、`normal`、`metallic`、`roughness`、`emissive`、`occlusion`、`unlit`（不打光，直接输出颜色），也可以 `discard` 掉这一点（剖切）。
- **登记**：`scene.add_shader(源码)` 当场用编译器校验，写错了返回 `ShaderError`（自己代码里的第几行第几列、原因）；`replace_shader` 边改边看，写错的不生效，原来的照常用；`remove_shader` 以后用它的材质改回标准着色。材质用 `with_shader`、`with_param(第几组, [f32; 4])`、`with_shader_texture(第几张, 贴图)` 套上，改参数不用重建着色器。
- **每个顶点的数据**：`MeshData::with_custom(Vec<[f32; 4]>)`（应力、温度、选区权重……），`update_mesh_custom` 只把变了的一段写进 GPU，适合每帧的仿真结果。
- 着色器只改样子、不改形状：投影、拾取、线框和屏幕空间反射仍按网格和材质参数算。显卡上万一编译不过（登记时校验过的极少），`shader_error` 给出原因，用它的材质按标准着色画，不让整帧失效。

```rust
/// 自定义材质着色器：按每个顶点的仿真结果（应力）上色，超过阈值的地方闪一闪；打光、阴影照旧
fn stress_map() -> Result<Element, ShaderError> {
    let scene = Scene3D::new();
    let shader = scene.add_shader(
        "
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    let t = clamp(input.custom.x, 0.0, 1.0);
    // 色带两端放在参数里：params[0] 是低值的颜色，params[1] 是高值的颜色，params[2].x 是阈值
    out.base_color = vec4<f32>(mix(input.params[0].rgb, input.params[1].rgb, t), 1.0);
    out.roughness = 0.6;
    if (t > input.params[2].x) {
        out.emissive = input.params[1].rgb * (0.5 + 0.5 * sin(input.time * 6.0));
    }
    return out;
}
",
    )?;
    // 每个顶点一个应力值（这里拿高度当示例），放在自定义顶点数据的 x 里
    let beam = MeshData::box_mesh(3.0, 0.4, 0.4);
    let stress = beam.vertices.iter().map(|v| [(v.position[0] + 1.5) / 3.0, 0.0, 0.0, 0.0]).collect();
    let mesh = scene.add_mesh(beam.with_custom(stress));
    let mat = scene.add_material3d(
        Material3D::standard(Color::WHITE)
            .with_shader(shader)
            .with_param(0, [0.1, 0.3, 0.9, 1.0])
            .with_param(1, [0.95, 0.2, 0.1, 1.0])
            .with_param(2, [0.85, 0.0, 0.0, 0.0]),
    );
    scene.add_mesh_node("梁", mesh, mat, Transform3D::from_xyz(0.0, 0.5, 0.0));
    // 新一步的仿真结果：只把这一段写进 GPU
    scene.update_mesh_custom(mesh, 0, &[[0.9, 0.0, 0.0, 0.0]; 4]);

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.5, 0.0), 0.5, 0.35, 5.0);
    Ok(viewport_3d(scene, camera).continuous(true).size(480, 320).into_element())
}
```

## 离屏出图

缩略图、高分辨率导出、转台和序列帧、命令行或服务端批量出图不用开视口：`OffscreenRenderer3D::new(场景, 相机)` 和视口用的是同一个渲染器，画出来一样（视口上的界面浮标、标注是界面元素，不在图里）。

- `render([宽, 高], 时间)` 返回 `RgbaImage`（sRGB、直通 alpha，透明背景的地方 alpha 是 0），能直接放进 `image(...)`、存成文件；时间按两张之间的差推进动画和粒子，序列帧按固定间隔给，一步再长也照走。
- `.scale_factor(2.0)`：出 2 倍大的图时线宽、点径一起放大，看起来和屏幕上一样粗。
- GPU 资源跨张留着，连续出很多张不重建；开着窗口时用的是窗口那块 GPU（`aureole::gpu::offscreen_gpu`），已经传上去的网格贴图直接复用，没有窗口时另建一个。会等 GPU 画完再返回，大图放到别的线程上画。
- 要配动画、粒子、自己的通道时用 `OffscreenRenderer3D::from_renderer(Renderer3D::new(..).with_driver(..))`。门面里的 `aureole::gpu::OffscreenSurface` 能离屏画任何 `GpuSurfaceRenderer`，不只三维。

```rust
/// 不开视口出图：缩略图、高分辨率导出、转台。和视口同一个渲染器，画出来一样
fn export_turntable(scene: Scene3D) -> Result<Vec<RgbaImage>, String> {
    let camera = OrbitCamera::new().with_orbit(Vec3::ZERO, 0.0, 0.35, 6.0);
    // 出 2 倍大的图时线宽、点径一起放大
    let mut offscreen = OffscreenRenderer3D::new(scene, camera.clone()).scale_factor(2.0);
    let mut frames = Vec::new();
    for i in 0..4 {
        camera.set_orbit(Vec3::ZERO, i as f32 * std::f32::consts::FRAC_PI_2, 0.35, 6.0);
        // 第二个参数是时间（秒）：动画、粒子按两张之间的差推进
        frames.push(offscreen.render([640, 480], i as f32 / 30.0)?);
    }
    Ok(frames)
}
```

## 三维里的界面面板与标注

- **面板能打字**：`.ui_surface(节点, UiTexture)` 贴上的界面，点到哪块，哪块得到键盘焦点，视口收到的按键先给它；里面的输入框有焦点时视口替它接系统的输入法，候选框放在插入点经表面投到屏幕上的位置。面板里没人处理的 `Esc`、点到面板以外、视口失去焦点时交出焦点；面板没处理的键照常给相机和工具（点了面板上的按钮以后 `WASD` 照样飞，在输入框里打 `w` 是字）。
- **标注被挡住**：`.anchor_occlusion(AnchorOcclusion::Dim)` 变淡（还能点）、`Hide` 藏起来，默认 `Show` 照常显示。从相机朝点打射线判断，贴在表面上的点不算被自己挡住；场景里的东西挪了、相机没动也会重新判断。
- **标注互相让开**：`.anchor_declutter(true)` 时没被挡住的、离相机近的留着，别的原地淡出；按标注容器的大小算（容器左上角在点上）。显示着的要被压住一截才让开、藏起来的要空出一截才回来，相机慢慢转时不会来回闪。
- `SceneQuery::point_at_uv(节点, UV)` 是拾取的反过来：表面上某个 UV 的世界坐标（面板里的一点在三维里的位置）。

```rust
/// 三维里的界面面板能打字（包括输入法），标注被挡住时变淡、互相压住时让开
fn annotated_workspace() -> Element {
    let scene = Scene3D::new();
    let note = signal(String::new());
    let panel = UiTexture::new(
        [320.0, 120.0],
        2.0,
        Color::hex(0x0f172a),
        column().full_size(true).padding(16).gap(8).child(text("批注").color(Color::WHITE)).child(text_field(note).width(auto())),
    );
    let tex = scene.add_ui_texture(panel.target());
    let mat = scene.add_material3d(Material3D::standard(Color::WHITE).with_base_color_texture(tex).with_emissive_texture(tex));
    let screen = scene.add_mesh_node("批注板", scene.add_mesh(MeshData::quad_xy(2.4, 0.9)), mat, Transform3D::from_xyz(0.0, 1.4, 0.0));

    let part = scene.add_mesh_node("零件", scene.add_mesh(MeshData::cube(1.0)), scene.add_material3d(Material3D::default()), Transform3D::IDENTITY);
    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.6, 0.0), 0.4, 0.3, 5.0);
    viewport_3d(scene, camera)
        // 点到面板就能往里面的输入框打字；Esc 或点到别处把键盘还给视口（相机、工具）
        .ui_surface(screen, panel)
        .anchor_occlusion(AnchorOcclusion::Dim)
        .anchor_declutter(true)
        .anchor_node(part, Vec3::new(0.5, 0.5, 0.5), hud_pill(text("顶角")))
        .anchor_node(part, Vec3::new(-0.5, -0.5, -0.5), hud_pill(text("背面的角（被挡住时变淡）")))
        .size(480, 320)
        .into_element()
}
```

## 放进停靠布局

视口就是一个普通元素，直接放进 `aureole-dock` 的面板里（见[第 28 章](28-用官方库搭应用.md)）：

- 面板在组之间挪、拆分、浮动、停回时视口不重建（停靠布局的保活槽位），相机、渲染器、GPU 资源都接着用。
- 拖分隔条、拖窗口边连续改尺寸时，渲染目标（4 倍抗锯齿的 HDR、深度、后处理一整套）不每帧重建：上次重建以后不到 0.15 秒又变了时沿用现有的，投影按新的宽高比、画的时候拉到新尺寸（这几帧略糊、不变形），停下来以后按准确尺寸重建再补画一帧。`RenderStats3D::render_resolution` 是内部按多大画的。
- 面板弹出成独立窗口、停回主窗口时旧视口先走、新视口后到：最后一个视口走了以后场景的网格贴图在 GPU 上再留 1 秒，这期间来的视口接着用，不整份重传；没人再来就在后台放掉。

## 扩展口：每帧推进、交互工具、自定义通道

应用可以用 `ViewportWake::new()` 创建通知源，给每个相关视口加上 `.wake_on(&source)`。工作线程发布数据并释放业务锁后，调用 `source.request_redraw()` 申请重画，或用 `source.request_frames()` 启动连续帧。每帧是否继续由推进器返回值和渲染器活动决定。视口卸载自动解除订阅。自定义 `FrameDriver`、`ViewportTool` 和视口级 `CustomPassHook` 也可实现 `wake_source()` 返回通知源引用。

直接实现 `FrameDriver` 时，`advance` 接收 `&Scene3D`、`&OrbitCamera` 和 `FrameTime`。共享推进器把 `FrameClock` 和业务状态放在同一把锁里，调用 `clock.step(time, &source)`。返回 `Some(dt)` 时用该步长更新，返回 `None` 时复用已发布的结果。两种情况下都应返回实际活动状态。暂停后恢复时调用 `clock.restart()`，避免把长时间静置算进第一步。

- **每帧推进**（`FrameDriver`，闭包 `|scene, camera, dt, elapsed| -> bool` 就是一个）：`viewport.on_frame(..)` / `.driver(..)` 在渲染线程上每帧调用，返回 `true` 期间视口连续出帧（自转、仿真回放、自己的动画系统）。`.active_while(|| ..)` 在主线程准备视口时检查条件。后台修改普通共享变量时需要显式发送唤醒通知。
- **交互工具**（`ViewportTool`）：`viewport.tool(..)` 加一个只属于这个视口的工具，指针事件先问工具（悬停 `hover` 返回 `Hover::Over(光标)`、`press` 返回 `true` 接手这次拖动、`drag` / `release` / `cancel`、单击 `click`、`escape`、双击聚焦的范围 `focus_bounds`），再问界面面板，最后是框选和相机。变换手柄就是这么接的。`ToolContext` 带着场景、相机快照、指针的射线和位置、修饰键。
- **自定义通道**：`scene.add_custom_pass(..)` 登记在场景上（所有视口都画），`viewport.pass(..)` 只属于这个视口（画在场景的之后）。
- **查询快照**：`scene.query()` 按场景版本缓存，拾取、框选、碰撞、`point_at_uv` 都在上面算，不锁着场景。

```rust
/// 扩展口：每帧推进的东西（自转）、只属于这个视口的交互工具（按住 Alt 点一下在点到的地方打标记）
fn extended_viewport() -> Element {
    let scene = Scene3D::new();
    let mesh = scene.add_mesh(MeshData::torus(0.8, 0.25, 48, 24));
    let mat = scene.add_material3d(Material3D::metal(Color::hex(0xc0c4cc), 0.3));
    let ring = scene.add_mesh_node("环", mesh, mat, Transform3D::IDENTITY);

    /// 按住 Alt 单击：在点到的表面上放一个标记点
    struct MarkerTool {
        points: PointsId,
    }
    impl ViewportTool for MarkerTool {
        fn press(&self, cx: &ToolContext<'_>) -> bool {
            if !cx.modifiers.contains(Modifiers::ALT) {
                return false;
            }
            if let Some(hit) = cx.scene.pick_ray(cx.ray) {
                cx.scene.replace_points(self.points, PointSet::from_positions(vec![hit.point]));
                cx.request_redraw();
            }
            true
        }
    }
    let points = scene.add_points(PointSet::new());
    scene.add_point_node("标记", points, PointStyle::new(9.0, [1.0, 0.4, 0.1, 1.0]).on_top(), Transform3D::IDENTITY);

    let camera = OrbitCamera::new().with_orbit(Vec3::ZERO, 0.4, 0.5, 4.0);
    viewport_3d(scene, camera)
        // 在渲染线程上每帧推进；返回 true 期间视口连续出帧
        .on_frame(move |scene: &Scene3D, _camera: &OrbitCamera, _dt: f32, elapsed: f32| {
            scene.set_transform(ring, Transform3D::IDENTITY.with_euler_yxz(elapsed * 0.6, 0.0, 0.0));
            true
        })
        .tool(MarkerTool { points })
        .size(480, 320)
        .into_element()
}
```

## 抗锯齿

光栅视口与离屏渲染器支持三种抗锯齿方式，通过公开枚举 `Antialiasing` 配置：

- **`Antialiasing::Msaa(u32)`（默认 `Msaa(4)`）**：硬件多重采样，对几何边缘直接抗锯齿，单帧即清晰，适合大多数交互编辑与静帧预览。
- **`Antialiasing::Taa`**：时间抗锯齿。开启后主通道会额外输出屏幕空间运动矢量（自动追踪上一帧相机视图投影、各实例变换、骨骼蒙皮矩阵与网格变形顶点；新物体、线/点与参考地面按静止写入），每帧在投影矩阵上施加 16 样本循环的 Halton(2, 3) 亚像素抖动，在色调映射之前按运动矢量重投影历史缓冲并做 YCoCg 邻域夹取与深度去遮挡拒绝。相比多重采样，它还能显著平滑细杆、远处贴图与镜面高光的闪烁；相机和场景静止时视口自动继续累积约 16 帧收敛后再停帧省电，线框、轮廓、变换手柄与二维标注则叠画在解析之后以保持锐利不糊。
- **`Antialiasing::None`**：关闭抗锯齿，单采样直出，显存占用最低。
- **运行中切换与零开销**：在 `viewport_3d(..).antialiasing(...)` 上可传入静态值或响应式闭包，运行中切换时渲染器按需重建目标与管线并在切换或缩放时自动清空时间历史；`Renderer3D::set_antialiasing` 与 `OffscreenRenderer3D::antialiasing` 同样支持。未选择 `Taa` 时不创建运动矢量与历史缓冲，开销与原先完全一致。

```rust
/// 抗锯齿模式：多重采样、时间抗锯齿与关闭，支持运行中通过信号实时切换
fn antialiasing_viewport() -> Element {
    let scene = Scene3D::new();
    let torus = scene.add_mesh(MeshData::torus(0.85, 0.24, 48, 24));
    let mat = scene.add_material3d(Material3D::metal(Color::hex(0xe2e8f0), 0.18));
    scene.add_mesh_node("金属环", torus, mat, Transform3D::from_xyz(0.0, 0.9, 0.0));

    let mode = signal(Antialiasing::Taa);
    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.9, 0.0), 0.45, 0.3, 4.2);

    // 传入响应式闭包即可在运行中随时切换 Msaa(4) / Taa / None，渲染目标按需重建；
    // 开启 Taa 时静止画面自动累积约 16 帧收敛后停帧，线框、轮廓与手柄叠画在解析之后保持锐利
    let view = viewport_3d(scene.clone(), camera.clone())
        .antialiasing(move || mode.get())
        .size(480, 320);

    // 离屏出图同样支持指定抗锯齿模式
    let _offscreen = OffscreenRenderer3D::new(scene, camera).antialiasing(Antialiasing::Taa);

    column()
        .gap(8)
        .child(view)
        .child(
            row()
                .gap(6)
                .child(button("MSAA 4×").on_click(move || mode.set(Antialiasing::Msaa(4))))
                .child(button("时间抗锯齿").on_click(move || mode.set(Antialiasing::Taa)))
                .child(button("关闭").on_click(move || mode.set(Antialiasing::None))),
        )
}
```

## 混合光追

当显卡支持硬件光线查询时，光栅视口可以按需启用三项硬件混合光追效果，保留光栅的实时帧率同时补齐软阴影、真实环境光遮蔽与屏幕外反射。三项开关集中放在 `Environment3D::ray_traced`（`RayTracedEffects`，默认全关，未开时零显存、零额外通道）：

- **光追软阴影（`shadows`）**：按方向光角直径（`sun_angular_diameter`）与点光/聚光球半径（`local_light_radius`）每像素发射 1 条阴影光线，经时间重投影累积与边缘感知空间双边降噪，替代光栅级联阴影图与局部光阴影图集，呈现近处锐利、远处渐柔的物理半影。
- **光追环境光遮蔽（`ambient_occlusion`）**：每像素沿半球发射 2 条短光线（采样半径 `ao_radius`、压暗强度 `ao_intensity` 可调），经时间累积与空间降噪后作用于环境光，替代屏幕空间环境光遮蔽，角落与背面遮挡不再受屏幕边界裁切影响。
- **光追反射（`reflections`）**：按表面粗糙度在 GGX 微表面波瓣内发射 1 条反射光线，命中点做直接光与环境光简化着色（不再递归），可映出位于屏幕外甚至相机背后的物体；超过 `reflection_max_roughness` 的粗糙表面平滑退回环境贴图，替代屏幕空间反射。
- **复用加速结构与自动回退**：混合光追直接复用路径追踪的几何池与硬件加速结构（即便未切入路径追踪模式也会按需构建，场景静止时不重建）。当设备不支持硬件光线查询或未开启 `raytracing` 特性时，渲染器自动无缝退回常规级联阴影、屏幕空间环境光遮蔽与屏幕空间反射且不报错，同时在 `RenderStats3D::ray_traced_fallback`（以及 `ray_traced_shadows` / `ray_traced_ao` / `ray_traced_reflections`）中标明当前生效状态。

```rust
/// 混合光追：在光栅视口中按需开启软阴影、短光线环境光遮蔽与镜面光追反射，硬件不支持时自动退回光栅方案
fn hybrid_ray_traced_viewport() -> Element {
    let scene = Scene3D::new();
    scene.set_directional_light(Some(DirectionalLight::new(
        Vec3::new(-0.6, -1.0, -0.4).normalize_or_zero(),
        Color::hex(0xfff5e6),
        3.2,
    )));
    scene.set_environment(|env| {
        env.backdrop = EnvironmentBackdrop::Studio;
        env.ray_traced = RayTracedEffects::default()
            .with_shadows(true)
            .with_sun_angular_diameter(2.5_f32.to_radians())
            .with_ambient_occlusion(true)
            .with_ao_radius(1.2)
            .with_reflections(true)
            .with_reflection_max_roughness(0.5);
    });

    let floor = scene.add_mesh(MeshData::plane(10.0, 10.0, 1));
    let sphere = scene.add_mesh(MeshData::sphere(0.65, 36, 20));
    let mirror = scene.add_material3d(Material3D::metal(Color::hex(0xdce3ec), 0.08));
    let paint = scene.add_material3d(Material3D::standard(Color::hex(0x38bdf8)).with_roughness(0.3));
    scene.add_mesh_node("光泽地板", floor, mirror, Transform3D::IDENTITY);
    scene.add_mesh_node("展示球", sphere, paint, Transform3D::from_xyz(0.0, 0.65, 0.0));

    let stats = RenderStatsHandle::new();
    let snap = stats.snapshot();
    // 可通过统计确认各项混合光追是否跑在硬件光线查询上，或是否已自动退回常规光栅阴影/SSAO/SSR
    let _ = (snap.ray_traced_shadows, snap.ray_traced_ao, snap.ray_traced_reflections, snap.ray_traced_fallback);

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.6, 0.0), 0.45, 0.35, 4.6);
    viewport_3d(scene, camera)
        .antialiasing(Antialiasing::Taa)
        .stats(stats)
        .size(480, 320)
        .into_element()
}
```

## 透明

半透明材质（`AlphaMode::Blend`）可按视口选择 `TransparencyMode`。选择时先看物体是否相互穿插，再看是否需要精确的前后关系。

- **`TransparencyMode::Sorted`（默认）**：按物体中心到相机距离从远到近排序绘制，零额外目标开销，适合互不穿插的常规半透明物体。
- **`TransparencyMode::WeightedBlended`**：次序无关的加权混合。所有 `AlphaMode::Blend` 物体绘制到两张临时累积目标（按视图深度单调递减加权的颜色和、以及透射率乘积）中，再通过一次全屏合成通道叠回主 HDR 画面——结果与半透明批次的提交次序无关，互相穿插的半透明平面也能保持稳定对称。
- **`TransparencyMode::PerPixel { layers: 4 }`** 适合交叉薄片、剖切检视和半透明装配体。用 `.transparency_mode(TransparencyMode::PerPixel { layers: 4 })` 开启。每个采样点独立保存 1 到 8 个片元，按真实深度排序。超过上限的采样点改用包含全部片元的加权混合。不支持片元存储写入或所需多重采样能力时使用加权混合。通过 `RenderStats3D::transparency_layers` 查看实际容量。每个采样点需要 4 字节计数和每层 12 字节记录。高分辨率下分条重用存储，增加层数或开启多重采样会增加成本。
- **作用范围与零空闲开销**：不透明物体与开启 `transmission` 的折射玻璃继续走原有主通道与折射通道，不受该开关影响；关闭（`Sorted`）或场景里没有 `AlphaMode::Blend` 批次时不分配累积目标也不执行合成。

```rust
/// 次序无关的透明（加权混合）：解决互相穿插半透明曲面的排序闪烁，不透明与透射玻璃不受影响
fn weighted_blended_transparency_viewport() -> Element {
    let scene = Scene3D::new();
    let plane = scene.add_mesh(MeshData::plane(2.8, 1.8, 1));

    let mut red = Material3D::standard(Color::rgba(240, 56, 56, 0.55));
    red.double_sided = true;
    red.alpha_mode = AlphaMode::Blend;
    let red_mat = scene.add_material3d(red);

    let mut blue = Material3D::standard(Color::rgba(46, 133, 250, 0.55));
    blue.double_sided = true;
    blue.alpha_mode = AlphaMode::Blend;
    let blue_mat = scene.add_material3d(blue);

    // 两个在原点十字穿插的大半透明板：常规按批排序会顾此失彼，加权混合与提交次序无关
    scene.add_mesh_node(
        "红板",
        plane,
        red_mat,
        Transform3D::from_xyz(0.0, 0.9, 0.0).with_euler_yxz(35_f32.to_radians(), std::f32::consts::FRAC_PI_2, 0.0),
    );
    scene.add_mesh_node(
        "蓝板",
        plane,
        blue_mat,
        Transform3D::from_xyz(0.0, 0.9, 0.0).with_euler_yxz(-35_f32.to_radians(), std::f32::consts::FRAC_PI_2, 0.0),
    );

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.9, 0.0), 0.0, 0.2, 4.6);
    let _offscreen = OffscreenRenderer3D::new(scene.clone(), camera.clone())
        .transparency_mode(TransparencyMode::WeightedBlended);

    viewport_3d(scene, camera)
        .transparency_mode(TransparencyMode::WeightedBlended)
        .size(480, 320)
        .into_element()
}
```

## 路径追踪（试验性）

`aureole-3d` 提供默认开启的可选模块 `raytracing`，用于**试验性**渐进式蒙特卡洛路径追踪。同一份 `Scene3D`、物理材质、灯光、骨骼/变形动画、环境贴图与剖切/轮廓设置在光栅和路径追踪之间直接复用——同一个场景可以一个视口开实时光栅编辑，另一个视口开路径追踪观察软阴影、全局漫反射互反射与玻璃折射。

- **切换渲染方式**：在视口上调用 `.render_mode(...)` 传入静态 `RenderMode::Raster` / `RenderMode::PathTraced(PathTraceOptions)`，或传响应式闭包 `move || ...` 随时切换。
- **核心选项（`PathTraceOptions`）**：
  - `target_samples`（默认 `1024`）：每像素目标累积样本数，攒够以后自动停帧省电；
  - `max_bounces`（默认 `8`）：最大光线弹射次数；
  - `samples_per_frame`（默认 `0`）：`0` 表示按帧时间自适应，也可固定为 `1..=16`；
  - `clamp_indirect`（默认 `10.0`）：间接光单样本亮度上限，压制高亮萤火虫噪点，`0.0` 表示不限制；
  - `preview_scale`（默认 `0.5`）：相机移动期间按该比例降分辨率跑单帧预览并放大显示，停稳后按全分辨率重新累积；设为 `1.0` 关闭移动降分辨率；
  - `denoise`（默认 `true`）：开关显示前的边缘感知降噪（视口与离屏最终出图均生效）；
  - `denoise_threshold`（默认 `0.015`）：按每像素均值的相对标准误差控制降噪强度的下阈值；误差低于该值的已收敛区域几乎不动，仍噪的区域无论累计样本数多少都继续降噪，并经小范围空间平滑避免块状接缝；
  - `noise_threshold`（默认 `0.0` 关闭）：自适应采样噪声阈值；设为正数（例如 `0.015` 或 `0.02`）后，每隔 16 个样本按 8×8 像素块统计相对标准误差，低于阈值的块直接跳过后续采样，直到全部块收敛或到达 `target_samples` 上限；可在 `RenderStats3D::path_trace_converged_ratio` 与 `path_trace_avg_samples` 中查看已收敛块比例和全图平均样本数；
  - `aperture` / `focus_distance`（默认均为 `None`）：薄透镜物理景深覆盖；未显式覆盖且场景开启 `Environment3D::dof` 时，路径追踪自动把光栅景深参数换算为等效物理透镜半径并保持焦平面一致；设为 `Some(0.0)` 可单独关闭路径追踪景深；
  - `shutter`（默认 `0.0` 关闭）：运动模糊快门时间（秒）；开启后每个样本在快门区间内随机采样时刻，对节点变换与相机姿态在上一帧和本帧之间连续插值（离屏出图可先调用 `OffscreenRenderer3D::record_motion_frame(t0)` 记录上一帧基准，再挪动节点或相机后渲染）。
- **体积、次表面与自动采样优化**：
  - **材质体积（`VolumeOptions`）**：通过 `Material3D::with_volume(VolumeOptions { density, scattering_color, anisotropy })` 为网格内部指定均匀介质；光线进入后按消光密度做自由程采样、按 Henyey–Greenstein 相函数散射并按 `1 - scattering_color` 吸收，对点光与聚光联合使用等角采样与自由程多重重要性采样，阴影光线穿过介质时按透射率衰减；未开启 `transmission` 时网格表面作为无反射的纯体积边界（如烟雾/云团）。
  - **全局雾（`FogOptions`）**：开启 `Environment3D::fog` 后，路径追踪把雾参数作为均匀大气介质做单次散射，对点光与聚光沿光线做等角采样并与自由程采样做多重重要性采样（聚光灯与方向光可投出清晰的体积光束与遮挡暗影通道）。
  - **随机游走次表面散射（`SubsurfaceOptions`）**：通过 `Material3D::with_subsurface(SubsurfaceOptions { color, radius })` 按各通道平均自由程 `color * radius`（米）在网格内部做随机游走，每次出射时立即对场景光源做下一事件估计并按漫反射继续追踪，适合玉石、蜡、大理石等半透明材质。
  - **大量光源、发光网格与贴图细节层级**：局部光源超过 4 盏时自动构建按功率与距离划分的光源包围盒树做重要性采样；所有 `emissive` 非零的网格三角形自动进入按“面积 × 亮度”加权的直接采样列表并与 BSDF 采样做多重重要性采样；材质贴图按光锥（ray cone）估算覆盖范围自动选择多级纹理层级，抑制远处高频贴图闪烁。以上重开销分支均按特性位按需拼接进着色器或经统一参数门控，未开启时开销为零。
- **硬件光线查询与自动软件退路**：显卡和驱动支持硬件光线查询时优先走硬件加速结构；不支持时自动在后台线程构建包围盒树并无缝切换为软件求交，构建期间先显示光栅画面，不卡住渲染线程或界面。景深、运动模糊、体积、次表面、大量光源、发光网格采样与贴图细节层级在硬件与软件两条路径上均保持一致。各平台的情况：
  - macOS（Metal）、Linux 和 Windows 上的 Vulkan：显卡支持就走硬件；
  - Windows 的 DX12（默认后端）：硬件光线查询要 DXC 着色器编译器（系统自带的老编译器 FXC 编不出光线查询，编路径追踪着色器也慢得多：RTX 4090 上同一组路径追踪测试，DXC 10 秒，FXC 86 秒）。开了 `raytracing` 特性（也就是门面的 `gpu-ray-tracing`）的 Windows x64 程序会静态链接 DXC，开箱即用；第一次编译时从 GitHub 下载预编译的静态库（校验过哈希），exe 大十几 MB，要 MSVC 工具链。exe 旁边放了 `dxcompiler.dll` 时优先用它，环境变量 `WGPU_DX12_COMPILER`（`fxc` / `dxc` / `staticdxc`）可以强制指定。Windows ARM64 没有静态版，要自己带 `dxcompiler.dll`，否则只能软件求交。设 `WGPU_BACKEND=vulkan` 改用 Vulkan 后端也能走硬件；
  - 在 CPU 上跑的软件渲染设备（Linux 的 lavapipe、Windows 的 WARP）：框架不给它们开可选的光线查询，一律软件求交（Mesa 25.2 的 lavapipe 执行光线查询会段错误）。
- **按噪点降噪与自己的降噪器**：默认使用内置的 5 轮边缘感知小波降噪 `AtrousDenoiser`，结合首次命中的世界法线、线性深度、反照率以及每像素亮度一阶/二阶矩算出的相对标准误差决定混合强度（同时覆盖有散射噪点的全局雾背景像素），且只影响显示输出、不改写渐进累积缓冲——已经收敛的漫反射表面几乎不动，收敛慢的体积、次表面与多光源区域在高样本下也能保持干净。如果需要接入外部降噪库，实现 `Denoiser` trait（在 `denoise(&mut self, cx: &mut DenoiseContext<'_>)` 中读取 `color_view` / `normal_view` / `depth_view` / `albedo_view` 并将结果写入 `output_view`），再经 `PathTraceOptions::denoiser(...)` 挂上去即可。
- **离屏出图**：`OffscreenRenderer3D::new(scene, camera).render_mode(RenderMode::PathTraced(opts))` 默认累积到 `target_samples` 后返回 `RgbaImage`；开启 `noise_threshold` 后会在全部 8×8 像素块达到噪声阈值（或触及 `target_samples` 上限）时自动停下并应用降噪后读回，适合静帧渲染与批量出图。
- **试验性说明**：路径追踪接口与视觉细节仍在持续迭代中；自定义着色器的 `surface(input, s)` 片元阶段目前只在光栅通道生效（路径追踪按材质基础物理参数着色），而自定义顶点阶段 `vertex(input, v)` 在光栅与路径追踪两条路径下均生效。

```rust
/// 试验性路径追踪：视口按信号在光栅与路径追踪之间切换、景深/运动模糊/体积/次表面材质与离屏出图
struct PassThroughDenoiser;

impl Denoiser for PassThroughDenoiser {
    fn denoise(&mut self, cx: &mut DenoiseContext<'_>) {
        // 自定义降噪器可以从 color_view / normal_view / depth_view / albedo_view 读取本帧数据，
        // 处理后写入 output_view；这里仅示意接口签名
        let _ = (cx.device, cx.queue, &mut *cx.encoder, cx.color_view, cx.normal_view, cx.depth_view, cx.albedo_view, cx.output_view, cx.size, cx.samples);
    }
}

fn path_traced_viewport() -> Element {
    let scene = Scene3D::new();
    let sphere = scene.add_mesh(MeshData::sphere(0.8, 36, 20));
    let cube = scene.add_mesh(MeshData::cube(1.2));

    // 玉石次表面材质（按各通道平均自由程在网格内部随机游走后出射）
    let jade = scene.add_material3d(
        Material3D::standard(Color::hex(0x44c376))
            .with_roughness(0.18)
            .with_subsurface(SubsurfaceOptions::linear([0.28, 0.95, 0.45], 0.35)),
    );
    // 均匀烟雾体积材质（网格内部按密度做自由程采样与相函数散射）
    let smoke = scene.add_material3d(
        Material3D::standard(Color::WHITE).with_volume(VolumeOptions::new(1.2, Color::rgb(225, 232, 240), 0.35)),
    );
    scene.add_mesh_node("玉球", sphere, jade, Transform3D::from_xyz(-1.1, 0.8, 0.0));
    scene.add_mesh_node("烟雾体", cube, smoke, Transform3D::from_xyz(1.1, 0.8, 0.0));

    // 开启场景景深与大气雾时，路径追踪会自动沿用同一套焦平面与雾密度参数
    scene.set_environment(|env| {
        env.dof = DofOptions::new(4.2, 1.2).with_max_blur(10.0);
        env.fog = FogOptions::distance(Color::rgb(200, 218, 240), 0.04, 1.0);
    });

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.8, 0.0), 0.6, 0.35, 4.2);
    let use_pt = signal(true);
    let opts = PathTraceOptions::new()
        .target_samples(256)
        .max_bounces(8)
        .preview_scale(0.5)
        .denoise(true)
        .denoise_threshold(0.015)
        .noise_threshold(0.02);

    let stats = RenderStatsHandle::new();
    let _snap = stats.snapshot();
    let _ = (_snap.path_trace_converged_ratio, _snap.path_trace_avg_samples);

    viewport_3d(scene, camera)
        .stats(stats)
        .render_mode(move || if use_pt.get() { RenderMode::PathTraced(opts.clone()) } else { RenderMode::Raster })
        .size(480, 320)
        .into_element()
}

fn export_path_traced_still(scene: Scene3D, moving_node: NodeId) -> Result<RgbaImage, String> {
    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.8, 0.0), 0.6, 0.35, 4.0);
    // 需要替换内置小波降噪时可用 `.denoiser(PassThroughDenoiser)` 挂载自定义实现
    let _custom = PathTraceOptions::new().denoiser(PassThroughDenoiser);
    // 可直接覆盖物理薄透镜半径、对焦距离、运动模糊快门时间（秒），并按噪声阈值自适应停采样
    let opts = PathTraceOptions::new()
        .target_samples(1024)
        .max_bounces(6)
        .focus_distance(4.0)
        .aperture(0.08)
        .shutter(1.0 / 24.0)
        .noise_threshold(0.015)
        .denoise(true);
    let mut offscreen = OffscreenRenderer3D::new(scene.clone(), camera).render_mode(RenderMode::PathTraced(opts));
    // 先记录起始姿态，再移动节点后渲染，即在快门区间内对两帧变换连续插值
    offscreen.record_motion_frame(0.0);
    scene.set_transform(moving_node, Transform3D::from_xyz(0.8, 0.8, 0.0));
    offscreen.render([320, 240], 1.0 / 24.0)
}
```

## 剖切面

装配体、建筑楼层或地质体经常需要切开看内部结构。`Scene3D` 支持同时设置剖切平面与剖切盒，且全部按相对场景原点的坐标计算（和大坐标的 `set_origin` 保持一致）：

- **剖切平面（`ClipPlane`）**：由法线 `normal`、平面常数 `distance`（平面方程 $n \cdot p = d$，保留 $n \cdot p < d$ 的一侧）和可选的剖面盖色 `cap: Option<Color>` 组成。通过 `scene.set_clip_planes(&[...])` 一次性设置，最多 6 个（超出时截断并输出日志警告），传空切片关闭。
- **剖切盒（`ClipBox`）**：世界空间的轴对齐盒子（`ClipBox::from_min_max(min, max)` 或 `ClipBox::new(center, half_extents)`），也可以带任意刚体/缩放变换（`.with_transform(tf)`），保留盒子里面的部分；传 `scene.set_clip_box(None)` 关闭，也支持 `.with_cap(color)`。
- **节点豁免**：默认所有节点都参与剖切；参考地面、标尺、辅助标记等可以调用 `scene.set_clippable(node, false)` 跳过剖切。
- **全管线一致**：光栅下的 PBR 网格、线框、线和点、阴影（被剖掉的部分不再投影）、拾取（CPU 射线与 GPU 整数 ID 拾取都会穿透被剖掉的部分，拾到后面的物体或空白），以及路径追踪求交都会同步遵守同一组剖切条件。
- **剖面盖与闭合网格**：给平面设置 `.with_cap(color)` 后，光栅端通过模板缓冲把剖口填成实心并写入深度，路径追踪端也会在主光线穿过剖口时补上漫反射盖面。需要注意，**剖面盖只对闭合网格有意义**；单层薄片、缺口网格或非流形表面开启封盖可能出现意外填充，这类网格建议不设盖色，或对其节点调用 `set_clippable(node, false)`。

```rust
/// 剖切面与剖切盒：实心封盖，以及用 `set_clippable(node, false)` 让辅助物体不参与剖切
fn clipped_cross_section() -> Element {
    let scene = Scene3D::new();
    let sphere = scene.add_mesh(MeshData::sphere(1.0, 36, 24));
    let shell_mat = scene.add_material3d(Material3D::clearcoat_paint(Color::hex(0x3b82f6), 0.6, 0.16));
    scene.add_mesh_node("主球", sphere, shell_mat, Transform3D::from_xyz(0.0, 1.0, 0.0));

    // 参考标志不参与剖切
    let marker = scene.add_mesh(MeshData::cylinder(0.12, 1.8, 20));
    let marker_mat = scene.add_material3d(Material3D::standard(Color::hex(0x34d399)));
    let marker_node = scene.add_mesh_node("参考柱", marker, marker_mat, Transform3D::from_xyz(1.3, 0.9, 0.0));
    scene.set_clippable(marker_node, false);

    // 保留 x < 0.1 的一侧，剖口填实心珊瑚红盖（封盖只对闭合网格有意义）
    scene.set_clip_planes(&[ClipPlane::new(Vec3::X, 0.1).with_cap(Color::hex(0xf25f4c))]);
    // 也可以用剖切盒只保留盒子里的区域，传 None 取消
    scene.set_clip_box(Some(ClipBox::from_min_max(Vec3::new(-2.0, -0.5, -2.0), Vec3::new(2.0, 2.5, 2.0))));

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.9, 0.0), 0.6, 0.35, 4.8);
    viewport_3d(scene, camera).size(480, 320).into_element()
}
```

## 选中与悬停轮廓

编辑器里的选中反馈和高亮提示直接做进了渲染管线：

- **场景状态与样式**：通过 `scene.set_selection(&[node, ...])` / `scene.selection()` 管理选中集合，`scene.set_hover(Option<NodeId>)` 管理悬停节点，`scene.set_selection_style(SelectionStyle)` 调整样式：
  - `color` / `hover_color`：选中与悬停轮廓颜色（同时选中又悬停时优先按选中画）；
  - `width`：屏幕逻辑像素宽度（默认 `2.0`，自动乘显示缩放换算成物理像素）；
  - `occluded`：被其他物体挡住部分的画法——`OccludedOutline::Draw`（照原样画）、`Faded`（变淡，默认）或 `Hidden`（被挡住的部分不画）。
- **子树一起描边**：选中父节点时，它下面所有可见子节点会作为同一组一起合成外轮廓，不会在父子贴合处多出杂乱内边。
- **清晰度、零空闲开销与路径追踪**：轮廓用单采样遮罩在屏幕空间找边并做 1 像素抗锯齿，在色调映射之后、3D 变换手柄之前叠上去，多重采样下边缘不糊；路径追踪模式下会复用路径追踪写出的首次命中深度，同样能正确区分遮挡。**当选中列表为空且没有悬停节点时，轮廓通道整体跳过、不分配额外目标**。
- **视口快捷交互**：在 `viewport_3d` 上打开 `.select_on_click(true)` 后，单击物体自动设为选中、点空白处清空选中，鼠标指针划过物体时自动更新悬停（只在鼠标指针下触发悬停，触摸不触发悬停）；原有的 `.on_pick` 回调保持不变、照常触发。

```rust
/// 选中与悬停轮廓：子树一起描边、被挡住部分变淡，以及点击自动选中的快捷开关
fn selection_and_hover_outline() -> Element {
    let scene = Scene3D::new();
    let cube = scene.add_mesh(MeshData::cube(1.0));
    let cap = scene.add_mesh(MeshData::sphere(0.35, 24, 16));
    let mat = scene.add_material3d(Material3D::standard(Color::hex(0x64748b)));

    let root = scene.add_mesh_node("主部件", cube, mat, Transform3D::from_xyz(-0.6, 0.5, 0.0));
    let child = scene.add_mesh_node("顶盖", cap, mat, Transform3D::from_xyz(0.0, 0.72, 0.0));
    scene.set_parent(child, Some(root));
    let other = scene.add_mesh_node("相邻部件", cube, mat, Transform3D::from_xyz(1.2, 0.5, 0.2));

    // 选中父节点时子树一起描边；样式可调颜色、逻辑像素宽度和被遮挡时的表现
    scene.set_selection(&[root]);
    scene.set_hover(Some(other));
    scene.set_selection_style(
        SelectionStyle::new()
            .with_color(Color::hex(0xff9f1c))
            .with_hover_color(Color::hex(0x38bdf8))
            .with_width(2.5)
            .with_occluded(OccludedOutline::Faded),
    );

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.2, 0.5, 0.0), 0.4, 0.32, 4.8);
    // `.select_on_click(true)` 点中设选中、点空清空、鼠标经过设悬停；原来的 `.on_pick` 照常触发
    viewport_3d(scene, camera)
        .select_on_click(true)
        .size(480, 320)
        .into_element()
}
```

## 可编辑网格

`MeshData` 面向 GPU 绘制，顶点会因为法线折痕或 UV 接缝被拆开，且只存三角形。需要多边形建模或交互式修改拓扑时，使用可选特性 `editing`（默认开启）里的 `EditMesh`：

- **半边拓扑与稳定编号**：顶点存位置与可选顶点色，面支持任意三边及以上多边形与开放边界，每个面角（半边）独立保存贴图坐标（操作生成新面时自动插值保持 UV），面附带材质槽号（`mat_slot`）。`VertId`、`HalfEdgeId`、`EdgeId`、`FaceId` 都带世代号，元素删除后旧编号自动失效，不会静默指到新元素。
- **与渲染网格互转**：
  - `EditMesh::from_mesh(&MeshData)`（或指定容差的 `from_mesh_with_tolerance`）按位置焊接重复顶点，同时保留每个面角各自的贴图坐标；
  - `EditMesh::to_mesh(NormalMode)` 将多边形面三角化（凸面扇形、凹面耳切）并按指定模式生成法线：`NormalMode::Flat`（面法线）、`NormalMode::Smooth`（按面角加权平滑）或 `NormalMode::ByAngle(弧度)` / `NormalMode::by_angle_deg(角度)`（按夹角阈值自动分平滑组）。
- **内置常用建模操作**（失败时返回 `Err(EditError)` 并保证网格保持原样，不留半截拓扑）：
  - 挤出与内插：`extrude_faces` / `extrude_faces_normal`、`extrude_edges`、`extrude_vertices`、`inset_faces`（整体或逐面内插）；
  - 倒角、环切与细分：`bevel_edges`（1 段为平倒角，多段为圆角）、`loop_cut`（在边所在边环上切 `n` 刀）、`subdivide`（支持 `SubdivideMode::CatmullClark` 与 `SubdivideMode::Linear`）；
  - 整理与修复：`merge_by_distance`、`dissolve_edges`、`dissolve_vertices`、`delete(DeleteMode::Vertices / Edges / Faces)`、`flip_normals`、`bridge_edge_loops`、`triangulate`、`recalc_normals_outside`。
- **拓扑查询**：`edge_loop`（边环）、`edge_ring`（边圈）、顶点相邻元素（`vertex_neighbors`、`vertex_edges`、`vertex_faces`、`vertex_half_edges`）、流形与闭合检查（`is_manifold`、`is_closed`）以及欧拉示性数（`euler_characteristic`）。

```rust
/// 可编辑半边网格：从四边形立方体出发，依次内插、挤出、圆角倒棱与曲面细分，再按角度分组生成渲染网格
fn editable_mesh_modeling() -> Result<Element, EditError> {
    let mut mesh = EditMesh::cube(1.2);
    // 选出朝上的顶面：内插留出底座边框，再向上挤出凸台
    let top = mesh
        .face_ids()
        .into_iter()
        .find(|&f| mesh.face_normal(f).is_ok_and(|n| n.y > 0.9))
        .expect("立方体存在顶面");
    let inset = mesh.inset_faces(&[top], 0.18, false)?;
    let ext = mesh.extrude_faces(&inset.inner_faces, Vec3::new(0.0, 0.55, 0.0))?;

    // 对新顶面四周的棱边做 2 段圆角倒角，再做一级细分并检查拓扑不变量
    let top_face = ext.faces[0];
    let top_edges: Vec<EdgeId> = mesh
        .face_half_edges(top_face)?
        .into_iter()
        .filter_map(|h| mesh.half_edge_edge(h))
        .collect();
    mesh.bevel_edges(&top_edges, 0.06, 2)?;
    mesh.subdivide(1, SubdivideMode::CatmullClark)?;
    assert!(mesh.is_manifold());
    assert_eq!(mesh.euler_characteristic(), 2);

    // 直接以 EditMesh 登记到场景，保留四边形拓扑缓存并按 35° 平滑组分法线
    let scene = Scene3D::new();
    let mesh_id = scene.add_edit_mesh(mesh, NormalMode::by_angle_deg(35.0));
    let mat = scene.add_material3d(Material3D::standard(Color::hex(0x60a5fa)).with_roughness(0.32));
    scene.add_mesh_node("建模构件", mesh_id, mat, Transform3D::from_xyz(0.0, 0.6, 0.0));

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.7, 0.0), 0.65, 0.42, 4.2);
    Ok(viewport_3d(scene, camera).size(480, 320).into_element())
}
```

## 用控制网格编辑细分曲面

先用 `add_edit_mesh` 登记多边形网格。一个立方体不论预览到几级，工具都能继续操作最初的 8 个点、12 条边、6 个面。点和边命中控制笼，面拾取、表面吸附和选中面积使用当前显示的三角形，再通过来源表找到原面。共享同一 `MeshId` 的节点一起更新，各自保留选区。

下面的左窗编辑三级曲面，右窗最多显示二级。两个相机可以独立转动。右窗不显示选区、控制笼、测量等辅助层。使用 `preview.query()` 或 `preview.pick_element(...)` 查询右窗，所有内容修改都写到原场景。派生视图按需同步，原场景更新会覆盖本地改动。两个窗口需要完全相同的画面时，可以直接传入同一场景的两个克隆。

```rust
/// 一个控制网格同时驱动建模窗口、低一级的独立预览和高精度导出
fn subdivision_views() -> Result<Element, EditError> {
    let scene = Scene3D::new();
    scene.set_grid(|grid| grid.y = -1.0);
    let id = scene.add_edit_mesh(EditMesh::cube(2.0), NormalMode::Smooth);
    let mat = scene.add_material3d(Material3D::standard(Color::hex(0x4278bf)).with_roughness(0.32));
    let node = scene.add_mesh_node("曲面", id, mat, Transform3D::IDENTITY);
    scene.set_subdivision(id, Some(Subdivision::new(3).with_output(5)))?;
    scene.enable_history(HistoryOptions::default());

    let tool = ElementSelectTool::new(scene.clone());
    tool.set_target(Some(node));
    tool.set_mode(ElementMode::Vertex);
    let preview = scene.surface_view(2);
    let camera = || OrbitCamera::new().with_orbit(Vec3::ZERO, 0.55, 0.35, 4.9);
    Ok(row()
        .size(640, 320)
        .child(viewport_3d(scene, camera()).element_select_tool(tool).size(320, 320))
        .child(viewport_3d(preview, camera()).size(320, 320)))
}
```

| 操作 | 接口与行为 |
| --- | --- |
| 改级数 | `set_subdivision(id, Some(settings))` 同步求值。大模型使用 `set_subdivision_async`，结果通过 `.await` 或 `.then(...)` 接收。传 `None` 去掉修改器 |
| 改坐标 | `move_vertices(id, &[(v, p)])` 使用网格局部坐标。普通网格在三角化、接缝与平滑分组稳定时只重算相邻区域。重复编号取最后一个位置，任一无效输入使整批失败 |
| 连续拖动 | 内置元素手柄用 2048 个子面作为交互预算。自定义工具在按下时调用 `begin_merge`，移动时调用 `preview_vertices(id, &updates, max_faces)`，松开时调用 `end_merge()` 和 `refine_subdivision(id)`。启用历史后用 `cancel_merge()` 放弃本次改动。未启用历史时由工具保存并恢复原坐标 |
| 挤出、撤销和重做 | 高细分先在 8192 个子面内发布首个预览，后台补齐并构建查询索引。控制网格立即生效，补算不写历史 |
| 读取精度 | `subdivision(id)` 返回已生效的设置，`displayed_subdivision(id)` 返回实际显示级数。预算装不下第一级时暂时显示控制网格 |
| 输出 | `output_mesh(id)?` 返回可交给运行时的共享渲染网格。glTF、OBJ、STL 和 PLY 导出使用 `output` 级数，独立于正在拖动的预览。场景在锁外求值期间发生变化时，导出会返回错误 |
| 写回拓扑 | `apply_subdivision_async(id)` 或 `apply_subdivision(id)?` 写入设定的视口级数，清除共享节点失效的选区。启用历史可一步恢复原网格和选区。直接调用 `EditMesh::subdivide` 也会改变拓扑 |

例如，六个四边形的立方体在九级有 1,572,864 个子面。把一个面挤出后变为十个四边形，九级需要 2,621,440 个子面。编辑会自动把视口目标降至八级，保留原先的输出要求。撤销恢复原设置。导出超限会返回错误，需显式调整 `with_output`。显式请求不可用的细分级数仍然会报错。

悬空控制笼保留原线色，按明暗加对比描边。`EditCageStyle::new().with_contrast_outline(false)` 关闭描边。默认所有密度都显示，只有 `with_density_fade(true)` 会按像素间距淡出。

后台任务只发布最新请求匹配的几何版本。调用 `cancel_subdivision(id)` 废弃待发布结果。旧任务返回 `EditError::Superseded`。分级计算在各级之间检查取消状态，正在执行的一轮可能仍会跑完。细分要求流形拓扑，允许开放边界，单次最多生成 200 万个子面。输出级数在实际输出时检查。

`edit_mesh` 的闭包和外层调用都返回 `Result`，可直接用 `?` 传递错误。闭包失败时不发布临时修改。控制网格使用稳定编号，调用 `replace_mesh` 或 `update_mesh_vertices` 直接改写渲染数据会使原来的控制网格及修改器失效。

## 撤销

同样在 `editing` 特性下，`Scene3D` 内置按需启用的撤销/重做历史记录：

- **默认关闭、零开销**：未调用 `scene.enable_history(HistoryOptions { max_bytes, max_steps })` 时，所有场景改动接口只做一次空分支检查，不分配历史栈也不拷贝前后快照；调用 `disable_history()` 可随时关闭并立即释放全部历史内存。
- **自动记录与事务合并**：开启后，节点增删、父子层级、变换、可见性、材质/贴图/着色器/线点/蒙皮/灯光/环境/剖切/选中等场景改动都会自动记录逆操作。放进 `scene.transaction("名称", |s| { ... })` 里的多步改动会合成单步（嵌套事务并入最外层名称），同时借助批量闸门确保渲染线程看不到改到一半的状态；事务外的单次改动各自成步。
- **连续拖动合并**：`scene.begin_merge("名称")` / `scene.end_merge()` 用于跨帧连续编辑——期间每帧照常立即刷新视口，结束时合并成一步（期间若回到初始值则净改动为零、不记步）。当同时启用 `gizmo` 与 `editing` 时，`GizmoState` 的平移/旋转/缩放拖动会自动使用这套合并，整次拖拽只占一步撤销。
- **撤销、重做与内存上限**：`undo()` / `redo()` 成功后会递增场景版本号并沿现有通知路径触发视口重画；撤销后再做新改动会自动清空重做栈。`can_undo()`、`can_redo()`、`history_names()`、`redo_names()`、`undo_name()`、`redo_name()` 供界面工具栏与菜单显示，超过 `max_bytes`（默认 64 MiB）或 `max_steps` 时自动淘汰最早步骤，`clear_history()` 清空栈但保持启用。
- **可编辑网格缓存集成**：通过 `scene.add_edit_mesh(edit, normal_mode)` 或 `scene.edit_mesh(mesh_id, |m| ...)` 编辑网格时，场景会在对应的网格记录上缓存 `EditMesh`（不因每次转 `MeshData` 而丢掉多边形面），改动完成后自动重生成 `MeshData` 并记入历史；对超过 256 KiB 的大网格历史只存 `EditMesh` 快照，撤销/重做时在场景锁外按需重建 `MeshData`。外部直接调用 `replace_mesh` 或 `update_mesh_vertices` 会自动作废该缓存（且撤销后可连同原多边形缓存一起恢复）。

```rust
/// 场景撤销与重做：开启内存上限历史栈、事务合成单步、编辑缓存网格以及连续拖动合并
fn scene_history_workbench() -> Element {
    let scene = Scene3D::new();
    // 启用撤销/重做（未开启时所有改动接口零拷贝开销），超出 32 MiB 自动淘汰最早步骤
    scene.enable_history(HistoryOptions::new().with_max_bytes(32 * 1024 * 1024));

    let mesh_id = scene.add_edit_mesh(EditMesh::cube(1.0), NormalMode::Flat);
    let mat = scene.add_material3d(Material3D::standard(Color::hex(0x34d399)));
    let node = scene.add_mesh_node("工件", mesh_id, mat, Transform3D::from_xyz(0.0, 0.5, 0.0));

    // 多步改动放进 transaction 合成单步，嵌套事务自动并入最外层名称
    scene.transaction("挤出并挪位", |s| {
        let _ = s.edit_mesh(mesh_id, |m| {
            let top = m.face_ids().into_iter().find(|&f| m.face_normal(f).is_ok_and(|n| n.y > 0.9));
            if let Some(f) = top {
                m.extrude_faces(&[f], Vec3::new(0.0, 0.6, 0.0))?;
            }
            Ok(())
        });
        s.set_transform(node, Transform3D::from_xyz(0.8, 0.5, 0.0));
    });

    // 连续多帧更新（如自定义拖动；内置 GizmoState 拖动已自动使用此接口）合成单步
    scene.begin_merge("平滑移动");
    for step in 1..=5 {
        scene.set_transform(node, Transform3D::from_xyz(0.8 + step as f32 * 0.1, 0.5, 0.0));
    }
    scene.end_merge();

    let label = signal(scene.undo_name().map_or_else(|| "无历史".into(), |n| format!("可撤销：{n}")));
    let scene_undo = scene.clone();
    let scene_redo = scene.clone();
    let label_u = label;
    let label_r = label;

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.5, 0.6, 0.0), 0.55, 0.38, 4.5);
    let toolbar = row()
        .gap(6)
        .child(hud_pill(text(move || label.get())))
        .child(button("撤销").on_click(move || {
            if scene_undo.undo() {
                label_u.set(scene_undo.undo_name().map_or_else(|| "已回到起点".into(), |n| format!("可撤销：{n}")));
            }
        }))
        .child(button("重做").on_click(move || {
            if scene_redo.redo() {
                label_r.set(scene_redo.undo_name().map_or_else(|| "无历史".into(), |n| format!("可撤销：{n}")));
            }
        }));

    viewport_3d(scene, camera)
        .overlay(toolbar.position(px(12.0), px(12.0)))
        .size(480, 320)
        .into_element()
}
```

## 元素选择和编辑工具

开启 `editing` 特性（默认开启）后，可在可编辑网格上进行点、边、面级别的选择、编辑笼子叠加显示与交互变换，非编辑模式下零绘制开销：

- **模式与选区**：`ElementMode::{Object, Vertex, Edge, Face}` 区分对象与子元素模式；`ElementSelection` 保存节点选中的顶点、边与面编号集合，通过 `Scene3D::element_selection(node)` / `Scene3D::set_element_selection(node, sel)` 读写并自动进入撤销历史。
- **加速拾取与框选**：`Scene3D::pick_element(node, ray, mode, tolerance_px, camera, viewport_size)` 按屏幕像素容差拾取最近顶点或边，并借助按面缓存的 `EditMeshBvh` 加速多边形面射线求交（网格版本变化时自动重建）。`Scene3D::pick_elements_box` 支持 `BoxSelectFilter::VisibleOnly`（基于深度遮挡只选可见元素）与 `BoxSelectFilter::XRay`（穿透框选）两种模式。
- **密度与穿透** 默认完整显示控制笼。开启 `EditCageStyle::new().with_density_fade(true)` 后，远处密集的点线按像素间距淡出，已选和鼠标候选项保留高亮。`with_xray(true)` 独立控制穿透显示。可从 `scene.memory_stats()` 的 `last_frame_overlay_bytes` 和 `last_frame_overlay_writes` 查看编辑叠加层的几何上传字节数及局部写入次数。
- **编辑笼子**：调用 `Scene3D::set_edit_mode(Some(node), mode)` 进入点/边/面模式后，仅该节点会复用线/点与半透明面通道自动叠加绘制未选边、未选点、高亮选中边/点与半透明选中面；网格或选区变化自动刷新，样式可通过 `EditCageStyle` 与 `Scene3D::set_edit_cage_style` 调整；退回 `ElementMode::Object` 或 `None` 即释放笼子缓冲，出图与非编辑模式逐像素一致。
- **内置交互工具 `ElementSelectTool`**：实现 `ViewportTool`，通过 `viewport_3d(...).element_select_tool(tool)` 挂载即可获得点选（`Shift` 加选、`Ctrl`/`Command` 减选）、框选（按 `B` 切换一次性框选或 `set_box_select_active`）、快捷键（`1`/`2`/`3` 切点/边/面、`A` 全选、`Alt+A` 全不选），并在选中元素几何中心挂载平移/旋转/缩放手柄，整个拖动实时改写 `EditMesh` 顶点并合并为单步撤销历史。
- **建模工作台参考样例**：仓库内的 `packages/3d/examples/modeling.rs` 展示了如何组合 `EditMesh`、`ElementSelectTool`、`Snapper`、`MeasureTool` 与 `aureole-kit` 工具栏搭建最小建模视口，可通过 `cd packages && cargo run --release -p aureole-3d --example modeling` 直接运行体验。

```rust
/// 元素选择、编辑笼子与 ElementSelectTool（点/边/面拾取、框选与选中元素中心手柄）
fn element_selection_workbench() -> Element {
    let scene = Scene3D::new();
    scene.enable_history(HistoryOptions::default());

    let mesh_id = scene.add_edit_mesh(EditMesh::cube(1.4), NormalMode::Flat);
    let mat = scene.add_material3d(Material3D::standard(Color::hex(0x94a3b8)).with_roughness(0.42));
    let node = scene.add_mesh_node("可编辑块", mesh_id, mat, Transform3D::from_xyz(0.0, 0.7, 0.0));

    // 自定义编辑笼子高亮样式（未进入编辑模式时零开销）
    scene.set_edit_cage_style(EditCageStyle::new().with_highlight_color(Color::hex(0xf97316)));

    // 挂载元素选择工具：支持点选（Shift 加选 / Ctrl 或 Cmd 减选）、框选、1/2/3 切模式、A/Alt+A 全选/清空
    let select_tool = ElementSelectTool::new(scene.clone());
    select_tool.set_target(Some(node));
    select_tool.set_mode(ElementMode::Face);

    // 选中顶面，手柄自动落在顶面中心，整次拖动合并为一步撤销
    if let Some(em) = scene.edit_mesh_snapshot(mesh_id)
        && let Some(top) = em.face_ids().into_iter().find(|&f| em.face_normal(f).is_ok_and(|n| n.y > 0.9))
    {
        let mut sel = ElementSelection::new();
        sel.select_face(top);
        scene.set_element_selection(node, sel);
    }

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.7, 0.0), 0.58, 0.42, 4.4);
    viewport_3d(scene, camera)
        .element_select_tool(select_tool)
        .size(480, 320)
        .into_element()
}
```

## 吸附和测量

建模拖动、放置和尺寸核验共用公开的吸附查询器 `Snapper` 与测量工具 `MeasureTool`：

- **多目标优先级吸附（`Snapper`）**：通过 `SnapTargets` 位标志按需组合 `GRID`（场景参考网格，步长可覆盖）、`VERTEX`（顶点）、`EDGE_MIDPOINT`（边中点）、`EDGE`（边最近点）与 `FACE`（贴面并返回世界法线）；`SnapOptions` 控制屏幕像素搜索半径、旋转角度步进、缩放步进与排除节点。`Snapper::snap_point` 基于只读 `SceneQuery` 与加速结构在锁外完成查询，同一视域内优先返回可见目标，且遵循 **点 > 边中点 > 边 > 面 > 参考网格** 优先级。
- **手柄与编辑工具联动**：`GizmoState::set_snapper` 与 `ElementSelectTool::set_snapper` 接入后，拖动移动自动按 `Snapper` 吸附并在吸附点以纯线/点绘制不同形状标记（点为方块、边为三角、中点为菱形、面为贴面圆加法线短线、网格为十字），旋转与缩放按设定步进吸附；拖动时按住 `Ctrl`/`Command` 可临时反转吸附开关。
- **测量工具（`MeasureTool`）**：支持两点距离（总长与 X/Y/Z 三轴分量）、三点夹角（含夹角圆弧）以及选中面的世界空间面积和（`measure_selected_faces`）。单位通过 `MeasureOptions` 在 `Millimeter` / `Centimeter` / `Meter` / `Inch` 间切换并可设小数位；通过 `viewport_3d(...).measure_tool(measure)` 挂载后，三维辅助线与二维跟随文字标签通过原生 `anchor` 机制自动联动并遵循 `anchor_occlusion` 遮挡规则，随时可调用 `MeasureTool::results()` 读取全部测量数据。

```rust
/// 三维吸附与测量工具：手柄绑定 Snapper、MeasureTool 测距测角并用二维标注跟随三维点
fn snap_and_measure_viewport() -> Element {
    let scene = Scene3D::new();
    let mesh_id = scene.add_edit_mesh(EditMesh::cube(1.6), NormalMode::Flat);
    let mat = scene.add_material3d(Material3D::standard(Color::hex(0x60a5fa)).with_roughness(0.38));
    let node = scene.add_mesh_node("测量方块", mesh_id, mat, Transform3D::from_xyz(0.0, 0.8, 0.0));

    // 构造全目标吸附器：点 > 边中点 > 边 > 面 > 参考网格，旋转 15° 步进、缩放 0.1 步进
    let snapper = Snapper::new(
        SnapOptions::new()
            .with_targets(SnapTargets::ALL)
            .with_radius_px(14.0)
            .with_angle_step_deg(Some(15.0))
            .with_scale_step(Some(0.1)),
    );
    let gizmo = GizmoState::new();
    gizmo.select(Some(node));
    gizmo.set_snapper(Some(snapper.clone()));

    // 测量工具：两点距离（含三轴分量）与三点夹角，支持毫米/厘米/米/英寸与小数位设置
    let measure = MeasureTool::new();
    measure.set_snapper(snapper);
    measure.set_options(MeasureOptions::new().with_unit(MeasureUnit::Centimeter).with_decimals(1));
    measure.add_distance(Vec3::new(-0.8, 0.0, 0.8), Vec3::new(0.8, 1.6, 0.8));
    measure.add_angle(Vec3::new(-0.8, 1.6, 0.8), Vec3::new(0.8, 1.6, 0.8), Vec3::new(0.8, 1.6, -0.8));
    let count = measure.results().len();
    assert_eq!(count, 2);

    let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.8, 0.0), 0.55, 0.42, 5.0);
    viewport_3d(scene, camera)
        .anchor_occlusion(AnchorOcclusion::Dim)
        .measure_tool(measure)
        .gizmo(gizmo)
        .size(480, 320)
        .into_element()
}
```

## 游戏与实时仿真

开启 `simulation` 后，用 `Simulation3D::new` 从当前场景建立独立的播放场景。几何、纹理和实例页可共享，播放期间的变换、加载结果和选区归副本。原场景的历史与选区保持原样。模型改动后需要重新创建播放场景才能采用新内容。

```rust
/// 同一份运动状态供两个相机使用，求解器保留双精度相位。
fn mini_game_loop_sketch() -> Element {
    let scene = Scene3D::new();
    let mesh = scene.add_mesh(MeshData::cube(0.45));
    let mat = scene.add_material3d(Material3D::standard(Color::hex(0xf59e0b)));
    let node = scene.add_mesh_node("方块", mesh, mat, Transform3D::from_xyz(0.0, 0.5, 0.0));

    let mut phase = 0.0_f64;
    let sim = Simulation3D::new(&scene, SimulationOptions::new(60), move |step, poses| {
        phase += step.delta_seconds * 2.5;
        let x = (phase.sin() * 0.8) as f32;
        poses.set_node(node, Transform3D::from_xyz(x, 0.5, 0.0));
    });

    let view = |yaw| {
        let camera = OrbitCamera::new().with_orbit(Vec3::new(0.0, 0.5, 0.0), yaw, 0.45, 4.0);
        sim.viewport(camera).size(240, 320)
    };
    row().child(view(0.0)).child(view(1.2)).into_element()
}
```

### 选择时间来源

- **同一窗口的多个相机** 共用 `sim.viewport(camera)` 或 `sim.renderer(camera)`。首帧只校时，重复或更早的宿主时间不会推进。每个相机的跟随和界面表现放在各自的 `on_frame` 里。共用的碰撞、运动和计分在固定步回调里执行一次。
- **外部时钟、多个独立窗口或后台求解** 让应用统一调用 `sim.advance_to(Duration)`。用 `viewport_3d(sim.scene().clone(), camera)` 绘制已经发布的姿态，避免混用时间基准。自动视口的求解回调运行在渲染线程，请避免阻塞或重入同一时间线。
- **逐帧检查和导出** 用 `sim.pause()` 停在完整解，`sim.step()` 精确推进一步并保持暂停，`sim.play()` 重新校时。要求确定性重放时，按 `step.tick` 读取已记录输入，求解器自己保管速度、位置和随机数状态。显示场景可能经过插值，不要将它读回作为下一步的输入。

默认每秒 60 步，每次最多执行 8 步。`SimulationOptions::new(120).max_steps(4).interpolate(false)` 改用 120 Hz、最多追 4 步并直接显示最新解。超过上限的整步时间在返回值 `dropped_steps` 中报告，步号始终连续。默认插值会引入一个固定步的延迟，平移和缩放线性插值，旋转取四元数球面插值。

### 后台仿真与外部系统

渲染与仿真使用独立时钟时，用 `SimulationThread::spawn(&source, SimulationOptions::new(120), 60, solve)?` 每秒求解 120 步，目标每秒发布 60 次。保留返回的句柄，调用 `worker.viewport(camera)` 创建只读视口。句柄释放时结束线程，显式 `join()` 可以检查线程错误。播放场景的 `batch` 内允许暂停、继续和单步。控制方法会等待正在运行的求解回调结束，回调不能重入同一时间线，也不要等待调用控制方法的线程。

外部实体系统可持有物理世界、音频队列和脚本状态。独立分区实现 `SimulationSystem` 或传入闭包，写入各自的 `PoseBatch`。用 `set_range` 写连续实例，瞬移用 `snap_instance`。把分区交给 `ParallelSolver::new(systems, 4)?`，在固定步回调中调用 `solver.solve(step, out)`。同一步的重复写入按注册顺序取最后一次。需要相互约束的物体应放在同一分区或由外部求解器先处理依赖。自带线程池的引擎可以直接把结果用 `PoseBatch::drain_into` 交给固定步回调。

按键保持状态和一次性输入可放进 `SimulationInput::new(state)`。输入事件用 `update` 写入，求解时用 `sample` 取快照并清除已消费的边沿。多分区共享输入时先采样一次，再按步号分发。需要精确回放时仍应记录每一步的输入。小游戏示例使用 `PresentMode::LowLatency` 和 `max_frame_latency(1)`，实际呈现延迟取决于驱动和显示器。

### 测量输入到呈现的延迟

用 `aureole::performance::InputLatency::new()` 创建探针，在 `App` 或每个 `Window` 上单独设置 `.input_latency(probe.clone())`。用 `probe.take()` 取走最近最多 512 帧记录。窗口事件从进入框架派发开始计时。想追踪手柄、网络或回放指令时可选 `InputLatency::manual()`，在处理指令时调用 `mark_input()`。标记本身不会触发绘制。

相机或准星只需要最新姿态时，可用 `InputLatency::late()`，连同姿态保存输入产生时的 `Instant`，在视口 `on_frame` 取出数据时调用 `sampled(at)`。这样可以消费等待交换链期间到达的更新。需要按步处理的按键边沿仍交给求解器。渲染线程采样只计实际消费的输入，已被新姿态覆盖的指令不会单独计时。

`input_to_present` 到呈现调用返回为止。有同一单调时钟的显示反馈时，可调用 `input_to_display(displayed)`。测量触发器到屏幕发光还需要外部设备。可在 `packages/3d` 运行窗口示例，分别换用 `--late`、`--vsync`、`--hdr`、`--replay` 或 `--interactive` 对照。最后一种需要在窗口中实际操作。

```sh
cargo run --release --example input_latency -- --late
```

### 视口画质与自定义通道

默认 `QualityPolicy::Fixed(QualityTier::High)` 保留场景配置。实时视口可设置 `.quality(QualityPolicy::Auto { target_fps: 60 })`，离屏渲染器使用 `Renderer3D::with_quality`。有时间戳时根据新回读的 GPU 通道耗时调整，没有则按设备与分辨率选档。通过 `RenderStatsHandle::snapshot().quality_tier` 查看结果。不同视口互不影响。

用 `.pass(render_pass(CustomPassStage::AfterOpaque, move |cx| { /* 编码自定义通道 */ }))` 添加渲染或计算。色调映射前使用线性半浮点目标，映射后检查 `cx.color_format`。高动态范围视口可以用 `.hdr_output(8.0)` 指定峰值为 SDR 白的八倍，窗口合成器负责显示映射。对照测试和复现方法见运行时与画质验证。

同一窗口可同时放置 HDR 视频和多个三维视口。每个表面单独声明内容峰值，窗口根据当前显示器余量做一次映射。自定义 GPU 表面使用 `GpuSurfaceOptions::new().hdr_output(peak)` 声明线性半浮点输出，颜色按透明度预乘。

多层玻璃默认按实例前缘分层。相交的玻璃可以按每个采样点单独决定先后顺序。

```rust
let viewport = viewport_3d(scene, camera)
    .async_pipelines(true)
    .refraction_mode(RefractionMode::PerPixel)
    .refraction_layers(4);
```

离屏渲染器可用 `Renderer3D::with_refraction_mode` 和 `with_refraction_layers`。默认请求四层，最高八层。逐像素模式多一次深度捕获，再按层拷贝背景和绘制。只保留最近的不同深度，画质档位、采样数和存储上限会限制层数。支持不足两层时改用按实例分层。用 `RenderStatsHandle::snapshot()` 的 `per_pixel_refraction` 和 `refraction_layers` 核对实际路径。需要真实厚度、出屏折射或闭合介质相互穿插时，使用路径追踪和法线朝外的闭合网格。

离屏导出调用 `OffscreenRenderer3D::render_hdr`。返回的 `HdrImage` 是线性扩展 sRGB、直通透明度，应用曝光和调色并跳过显示映射。写出时转为预乘透明度的半浮点 EXR，使用 D65 白点和 sRGB 原色。高光可超过 1，实际能显示的亮度由 `window.display_color()` 报告的余量决定。

```rust
fn export_exr(offscreen: &mut OffscreenRenderer3D, path: &std::path::Path) -> Result<(), String> {
    let image = offscreen.render_hdr([1920, 1080], 0.0)?;
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    image.write_exr(file).map_err(|e| e.to_string())
}
```

### 动态物体与资源

节点使用局部变换。世界位置先用双精度减去 `step.origin`，再通过 `as_vec3()` 得到根节点或独立实例的位置。批次下标在运动期间保持稳定，用 `poses.set_instance(batch, index, pose)` 只改动活动槽位。瞬移、重生或复用下标时用 `snap_node`、`snap_instance`。同一步多次写同一目标取末次值。每次发布只保留最近两步，目标失效计入 `missing_targets`。

`scene.add_streamed_mesh(bounds, loader)` 注册后台加载器。失败后等待 `scene.retry_failed_loads()`，可从 `memory_stats()` 查看待处理数、解码线程数和失败数。手动替换资源后，旧请求会失效。每帧网格和贴图的上传量由 `set_upload_budget` 控制。网格按剩余预算分片打包，完整上传后才切换。可通过 `memory_stats()` 的 `last_frame_uploaded_bytes` 和 `pending_upload_bytes` 区分本帧传输量和积压。

同一场景、设备和宿主时间戳共用一次上传额度。通过 `set_upload_job_budget(512)` 限制每帧新开始的网格和贴图任务数量，默认 512。续传不重复计数。字节与数量额度分别设为 0 可独立取消限制。大批量导入后若要完整出图，继续渲染到 `has_pending_streaming()` 为假，并检查虚拟几何的 `pending_pages`。实时顶点编辑、整张压缩纹理和单行超过预算的纹理可能超出字节额度。

同一设备上的视口共享只读层次与上传进度，独立保留可见索引、形变状态和运动历史。相同视图可以复用流式资源可见性查询。驻留调度合并已挂载视口最近的需求，距离取最小值。没有可降级资源时跳过实例扫描。用 `memory_stats()` 的 `visibility_scans`、`visibility_reuses`、`last_frame_upload_jobs` 和 `gpu_usage()` 的 `mesh_blocks`、`topology_bytes` 检查。小型普通网格可合并进共享缓冲，块中最后一个网格释放后整块回收。独立编号、局部编辑和拾取保持有效。

视口调用 `.async_pipelines(true)` 或渲染器调用 `.with_async_pipelines(true)` 后，首次绘制与主要配置切换会在后台准备当前场景需要的内置管线。准备时保留已有画面，首次出图前表面透明，仿真继续推进。用 `pipelines_pending` 和 `pipeline_preparations` 查看进度和已接收次数。

离屏出图时在事件循环中调用 `offscreen.prepare_async([1920, 1080], SurfaceFormat::Hdr16)?`，返回 `false` 时先处理其他工作，下次再轮询。返回 `true` 后调用 `render_hdr`。普通八位输出用 `SurfaceFormat::Srgb8`。首次获取设备可能同步执行，可以通过 `on_gpu` 传入已有设备。应用自定义通道和预热之后才出现的新效果仍需考虑首次使用开销。

普通节点切换已有材质只更新 `SceneVersions::bindings`，不影响场景层级和空间索引。即将切换外观时，可在创建视口或渲染器时调用 `.prewarm_materials([mat_a, mat_b])`。带蒙皮的请求使用 `MaterialWarmup { mat, skinned: true }`。主光栅材质变体在共享后台线程编译，每个视口最多一个任务在途。预热请求应在切换外观前发出。过早使用仍在编译的变体时会等待该变体完成。采样数、着色器、透明或运动矢量输出变化后，渲染器可用 `queue_materials` 再次排队。`pending_warmup()` 包含在途任务。结果在下一帧收取，离屏预热要继续出帧，避免单独循环检查计数。

摆波实验 演示如何接入独立的双精度求解器并用两台相机同时观察。 方块收集 展示固定步碰撞、键盘输入、稳定实例槽位、相机跟随和二维界面叠加。详见时间与性能约定。

```bash
cd packages
cargo run --release -p aureole-3d --example pendulum
cargo run --release -p aureole-3d --example mini_game
```

## 同一场景的独立视图与增量更新

`scene.clone()` 延续同一个视图，`scene.view(options)` 创建独立的显示设置。两者都共享场景图、历史、查询索引和同一设备的网格与贴图。可以直接把视图交给 `viewport_3d`、`Renderer3D` 或离屏渲染器。每个视口仍有自己的相机、渲染目标、实例缓冲和剔除结果。

```rust
/// 同一装配体的轴测与剖切视图，使用独立相机。
fn assembly_views() -> Result<Element, InstanceError> {
    let scene = Scene3D::new();
    let mesh = scene.add_mesh(MeshData::cube(0.8));
    let mat = scene.add_material3d(Material3D::standard(Color::hex(0x44899d)));
    let parts = scene.add_instances("模块", mesh, mat, &[Transform3D::IDENTITY; 3]);
    let at = |x| Transform3D::from_xyz(x, 0.0, 0.0);
    scene.update_instances(parts, &[(0, at(-1.0)), (2, at(1.0))])?;

    let section = scene.view(ViewOptions3D {
        clipping: Some(ViewClipping {
            planes: vec![ClipPlane::new(Vec3::Z, 0.0).with_cap(Color::hex(0xf2ae60))],
            clip_box: None,
        }),
        ..ViewOptions3D::clean()
    });
    let tip = ScenePoint::Local { item: PickItem::for_instances(parts, 1), position: Vec3::Y * 0.5 };
    let camera = |yaw| OrbitCamera::new().with_orbit(Vec3::ZERO, yaw, 0.48, 5.0);
    Ok(row()
        .child(viewport_3d(scene, camera(0.6)).anchor_point(tip, text("中间件")).size(320, 240))
        .child(viewport_3d(section, camera(0.1)).size(320, 240))
        .into_element())
}
```

用 `let mut options = section.view_options();` 取出当前设置，改好后调用 `section.set_view_options(options)`。只会唤醒使用该视图的视口。全局设置如 `set_clip_planes` 仍写入共享场景，显示设置不进入撤销历史。

| 需求 | 用法 |
| --- | --- |
| 继承或忽略全局剖切 | `clipping: None` 跟随场景，`Some(ViewClipping::default())` 显示完整模型。剖视图的拾取、框选和吸附使用视图自身的剖切条件 |
| 隐藏编辑辅助显示 | `ViewOptions3D::clean()` 关闭对象轮廓、编辑笼和临时线点。可分别设置 `show_selection`、`show_overlays`。挂载的二维 UI 由应用控制 |
| 独立预览精度 | 使用 `surface_view(level)` 取得独立几何缓存，再按需调用 `view(options)` 设定显示方式 |
| 单项、连续、稀疏修改 | `set_instance(id, index, value)?`、`set_instance_range(id, start, &values)?`、`update_instances(id, &[(index, value)])?`。返回是否改动。下标越界时整次拒绝，重复下标以最后一个为准 |
| 整批替换 | `set_instances(id, values)` 一次替换独立批次，长度不变时复用绘制分组。节点附带的有色局部实例使用 `set_node_instances(node, values)` |
| 保留旧数据 | `instances_transforms(id)` 返回分页快照，支持下标、`iter()`、`chunks()`。需要独立连续存储时调用 `to_vec()` |
| 监控上传 | `renderer.instance_upload_stats()` 给出最近一次 GPU 剔除同步的源实例字节数、队列写入次数、是否散写、累计重建次数。源字节数不含槽位索引和可见标记 |
| 接入业务缓存 | 保存 `scene.versions()`，下次按字段比较版本。几何、层级、普通变换、独立批次、材质、选区、编辑辅助、环境、网格参考线、着色和剖切各自记录最近一次变化的版本。多个读者可以独立比较。视图局部选项由 `view_options()` 读取 |

### 空间查询和测量

保留 `let query = scene.query();` 可在任意线程重复读取同一帧。首次空间检索按需建树，后续移动只更新受影响的包围盒。跨线程查询会等待 `scene.batch` 提交完成，写入者自己可在批量内读取中间状态。不要在批量回调里等待其他查询线程。

- `query.query_aabb(bounds, |item, world_bounds| { ... })` 枚举可见网格的包围盒候选。与碰撞查询一样，它保留剖切掉的实体。框选按投影包围盒粗选，精确点选用 `pick_ray`。
- `query.bind_point(hit.item(), hit.point)` 把命中位置存为局部点。`query.absolute_point(p)` 固定双精度绝对坐标。调用新快照的 `resolve_point(point)` 还原当前位置，目标隐藏或不存在时返回 `None`。也可以直接把点交给 `viewport.anchor_point(point, content)`。
- 启用 `editing` 后，交互测距和量角会跟随目标的父级、平移、旋转及缩放。代码中用 `tool.bind_distance(&scene, a, b)`、`tool.bind_angle(&scene, a, vertex, b)` 登记。挂载工具时视口自动刷新，无视口时用 `tool.results_in(&scene)` 重新求值。`add_distance` 和 `add_angle` 用于直接记录数值。
- 实例的身份是批次加槽位。整体重排、删除后复用槽位时，应用应同步重绑。局部点跟随刚体与缩放，网格变形或改变拓扑时需要重新确定表面位置。

## 大场景

面向十万级重复构件、千万三角形建筑群以及超显存规模资产，`aureole-3d` 提供独立实例批次、GPU 驱动剔除、显存与上传预算控制，以及 KTX2 预压缩纹理四项配套能力：

- **独立实例批次（`InstancesId`）**：通过 `Scene3D::add_instances(名字, mesh, mat, &[Transform3D]) -> InstancesId` 创建，用 `set_instances(id, &[Transform3D])` 整批替换、`set_instance(id, 下标, Transform3D)` 单项增量改写、`remove_instances(id)` 移除。整个批次在场景里只是一个对象，不会生成成千上万个节点；同样支持可见性（`set_instances_visible`）、投影（`set_instances_cast_shadows`）、细节层级（`set_instances_lods`）、剖切（`set_instances_clippable`）、射线/框选/GPU 像素拾取（命中结果 `PickHit::instances` 与 `PickHit::instance_index` 携带批次编号与实例下标），在路径追踪模式下也会自动展开进顶层加速结构。
- **GPU 驱动视锥与两遍遮挡剔除**：所有静态实例与实例批次的变换、包围球、网格和材质分组索引驻留在 GPU 持久化实例缓冲中，场景无变化时零字节上传，单节点或单实例变换修改仅按槽位增量写入。计算着色器先执行视锥剔除，再利用反向深度（Reversed-Z）最小值层级深度金字塔执行两遍遮挡剔除（第一遍先画上一帧可见物体并重建新深度金字塔，第二遍重测上一帧不可见物体，避免相机快速转动时新露出的物体晚一帧闪烁）。输出按 `(网格, 材质, 管线)` 分组的间接绘制参数，优先通过多重间接绘制提交，设备不支持时依次自动退回逐个间接绘制与 CPU 剔除路径；阴影通道也复用同一套 GPU 视锥剔除。`RenderStats3D` 中的 `gpu_drawn_instances`、`gpu_drawn_triangles` 与 `gpu_occlusion_culled` 实时报告剔除后的实际绘制量。
- **GPU 分页调度** 间接绘制的源表达到 32768 槽后自动启用。相邻的 128 槽为一页，先在 GPU 筛掉整页不可见的实例，再间接调度剩余页的逐槽剔除。主相机和各个阴影视锥分开筛选。按空间邻近顺序组织槽位更容易整页跳过。用 `gpu_culling` 和 `gpu_skipped_pages` 查看是否生效。页内跳过的槽位已包含在 `gpu_frustum_culled`，不要重复累加。开启时间抗锯齿等需要逐实例历史的模式时，仍走 CPU 分页路径。
- **显存预算、按需降级与流式上传**：
  - `Scene3D::set_memory_budget(Some(字节))` 管控场景中网格与贴图的显存加 CPU 侧缓存总量。超限时按“不可见优先、最久未看见（LRU）优先、距离更远优先”的顺序自动降级：从文件导入的高细节网格释放顶点缓冲并退回低级 LOD，磁盘贴图逐级丢弃最高级多级纹理（保留低分辨率缩略级别）；再次进入视野时，在后台线程按记录的文件路径与字节偏移（含 `.glb` 二进制块切片）重新解码恢复。代码直接构建的资源没有外部文件源，保留 CPU 副本且永不降级。
  - `Scene3D::add_streamed_mesh(bounds, loader)` 用于按距离流式加载：物体处于远处低级 LOD 区间时不加载高模，相机靠近后再由后台线程加载。
  - `Scene3D::set_upload_budget(每帧字节)` 限制每帧写入 GPU 队列的字节数（默认 `DEFAULT_UPLOAD_BUDGET_BYTES` = 8 MB/帧），大网格和普通大贴图自动跨帧分片上传，减少集中创建资源时的卡顿；调用 `Scene3D::memory_stats()` 可随时读取 `MemoryStats3D`（显存、CPU 缓存、本帧上传字节、待上传队列与降级计数）。
- **KTX2 预压缩纹理与 CPU 退路**：`TextureData::from_ktx2` / `from_ktx2_file` 支持解析 KTX2 容器中预先压缩的 BC1–7、ASTC 与 ETC2/EAC 多级纹理（不支持超压缩转码；glTF 遇到 `KHR_texture_basisu` 扩展时会给出明确提示并在存在普通图片 `source` 时自动退回）。启动应用时传入 `App::gpu_requirements(aureole_3d::recommended_gpu_requirements())`（或手动将 `TEXTURE_COMPRESSION_BC` / `ASTC` / `ETC2` 加入 `GpuRequirements::optional_features`），硬件支持时将直接零解码上传压缩块到显存；设备未开启对应特性时，BC1–5 与 BC7 会自动在 CPU 解码为 RGBA8、BC6H 解码为浮点纹理（`Rgba16Float`）作为透明退路。

```rust
/// 大场景：独立实例批次、GPU 驱动剔除、显存与上传预算、按距离流式 LOD 与 KTX2 预压缩纹理
fn large_scene_overview_viewport() -> Element {
    let scene = Scene3D::new();
    // 1. 显存+CPU 缓存预算与每帧 GPU 上传上限（超限时按 LRU 降级磁盘资源并跨帧分片上传）
    scene.set_memory_budget(Some(128 * 1024 * 1024));
    scene.set_upload_budget(4 * 1024 * 1024);

    // 2. KTX2 预压缩纹理：支持设备特性时直传 GPU，否则 BC1–7 自动在 CPU 退回解码
    let bc1_block = [0x00u8, 0xF8, 0x1F, 0x00, 0x00, 0x55, 0xAA, 0xFF];
    let ktx_bytes = aureole_3d::ktx2::pack_ktx2(4, 4, aureole_3d::ktx2::CompressedFormat::Bc1RgbaUnormSrgb, &[&bc1_block]);
    let tex_id = scene.add_texture(TextureData::from_ktx2(&ktx_bytes).expect("KTX2 头有效"));

    // 3. 按距离流式加载高细节网格（远处只画常驻低模，拉近后再后台按需加载高模）
    let low_mesh = scene.add_mesh(MeshData::cube(0.8));
    let high_bounds = MeshData::sphere(0.48, 8, 6).bounds;
    let high_mesh = scene.add_streamed_mesh(high_bounds, || Ok(MeshData::sphere(0.48, 24, 16)));
    let mat = scene.add_material3d(Material3D::standard(Color::WHITE).with_base_color_texture(tex_id).with_roughness(0.45));

    // 4. 独立实例批次：单个场景对象管理大量同网格同材质实例（支持拾取、剖切、LOD 与 GPU 剔除）
    let mut transforms = Vec::with_capacity(100);
    for z in -5..5 {
        for x in -5..5 {
            transforms.push(Transform3D::from_xyz(x as f32 * 1.4, 0.5, z as f32 * 1.4));
        }
    }
    let batch_id = scene.add_instances("建筑阵列", high_mesh, mat, &transforms);
    scene.set_instances_lods(batch_id, vec![LodLevel::new(18.0, low_mesh)]);
    // 增量修改单个实例的变换（GPU 实例缓冲仅更新改动槽位）
    scene.set_instance(batch_id, 0, Transform3D::from_xyz(-7.0, 1.2, -7.0)).unwrap();

    let mem = scene.memory_stats();
    assert!(mem.budget_bytes == Some(128 * 1024 * 1024));

    let stats = RenderStatsHandle::new();
    let camera = OrbitCamera::new().with_orbit(Vec3::ZERO, 0.6, 0.45, 16.0);
    // 离屏与视口共用同一套 GPU 视锥 + 两遍层级深度遮挡剔除管线
    let _offscreen = OffscreenRenderer3D::new(scene.clone(), camera.clone())
        .gpu_culling(true)
        .occlusion_culling(true);

    viewport_3d(scene, camera)
        .stats(stats)
        .size(480, 320)
        .into_element()
}
```

### 网格簇与分层几何

固定拓扑的三角网格可以离线构建一次。默认每个网格簇（Meshlet）至多 64 个顶点和 124 个三角形，叶页至多 1024 个三角形。保留顶点属性、绕序和分区边界，父页为保护边界可能大于这个值。资产有两种用法，可以在同一个场景中混用。

| 需求 | 选择 | 主视口 | CPU 查询与光追 |
| --- | --- | --- | --- |
| 角色、仿真、反复编辑、大网格独立实例 | `ResidentMesh::build` | GPU 逐实例选层、逐簇剔除，支持蒙皮与变形目标 | 完整原件 |
| 编辑器保留 CPU 原件、显存按页分配 | `VirtualMesh::build` | CPU 选页，GPU 可剔除跨越视锥的簇 | 完整原件 |
| 资源大于可用内存 | `VirtualMesh::open` | GPU 返回可见分支的细节需求，后台按预算读页 | 根页代理 |
| 归档转全精度出图或编辑 | `VirtualMesh::open(path)?.into_resident()?` | 恢复全部层级并启用 GPU 调度 | 完整叶面 |

常驻方案仍返回普通的 `MeshId`。导入和构建都是同步操作，大资产建议放到工作线程。

```rust
/// 常驻网格：GPU 逐实例选层
fn register(scene: &Scene3D, data: MeshData) -> Result<MeshId, String> {
    let mesh = ResidentMesh::build(data, MeshletOptions::default())?;
    Ok(scene.add_resident_mesh(mesh))
}

/// 离线分簇，写成可以按页读取的文件
fn bake(mesh: MeshData, path: &std::path::Path) -> Result<(), String> {
    let asset = VirtualMesh::build(mesh, MeshletOptions::default())?;
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    asset.write_to(file)
}

/// 打开文件：先读目录和根页，细节页由视口按预算加载
fn load(scene: &Scene3D, mat: MaterialId, path: &std::path::Path) -> Result<NodeId, String> {
    let mesh = scene.add_virtual_mesh(VirtualMesh::open(path)?);
    Ok(scene.add_mesh_node("地形", mesh, mat, Transform3D::IDENTITY))
}
```

**常驻网格。** 不透明主通道直接读取顶点、实例和蒙皮矩阵。GPU 从根页并行向下遍历，遇到视锥外的分支或投影误差达标的页就停止展开，在显存中生成调度参数、可见索引与间接绘制命令。单页模型由每个线程处理一个实例。大实例表与可见页队列可跨多行工作组。应用无需等待可见性读回。阴影、拾取、轮廓、透明和自定义顶点变形仍用完整索引。层次未传完、关闭 GPU 剔除、设备能力或预算不足时也使用完整索引。少量实例可直接使用固定索引区间。大批次或预算紧张时，GPU 在相邻的 64 个实例之间共享可见索引区，预留一份完整索引。某个实例放不下时单独绘制完整几何，避免截断、空洞和相邻帧回退对象跳动。超出设备绑定或工作组上限的大批次可以按空间拆开。大量重复小物体建议继续用普通实例批次。

**动态修改。** `scene.update_mesh_vertices(id, first, vertices)` 保留固定拓扑。常驻网格复用索引和参考位置，通过源顶点与叶页之间的反向索引找出受影响的页。GPU 清除这些页和祖先的旧位移，保留未改动的兄弟子树，再向上更新保守边界和误差。离散写入会合并重叠区间，光追只同步需要的部分。密集改动、补写记录缺失时会触发完整重拟合。刚性运动宜更新实例变换，大幅形变会保守地细化更多区域。内存分页网格按源顶点号同步所有接缝副本，重算相关页及祖先，未改动的页继续复用。分页模式只接受标准顶点。用 `replace_mesh` 替换拓扑会解除层次绑定，需对新拓扑重新构建。

**分块变形。** 沿用 `set_morph_weights`、`set_node_skin` 和 `set_instances_animation`。首次激活变形目标时，渲染器按每 64 个顶点一块记录位置或法线偏移。之后只混合权重变化所覆盖的块和源网格改动。为控制零散上传的次数，超过 32 段或覆盖超过一半顶点时合并为整次写入。TAA 轮换写入目标时还要补齐其缺少的上一轮改动，初次分配第二份缓冲时完整写入。

只改权重时，`scene.versions().morphs` 更新，场景结构版本保持不变。视口按节点同步新权重。变形开关影响普通网格的间接绘制资格时重新分组。落后超过记录容量的视口重新读取当前变形状态。局部更新先用位图去重叶页，每个叶页内只计算一次相同顶点的位移。目标混合复用不超过 256 KiB 的字节暂存块。

常驻网格只为实际使用的关节保存矩阵。GPU 合并变化的关节与源网格改动，按实例生成受影响的叶页队列，用间接调度更新边界。静止姿态无需重新扫描顶点。首次计算、无可用历史或大范围改动仍可能处理全部叶页。每个实例使用的每个关节需要 68 字节历史与标记，计入 `hierarchy_bytes`。预算不足时可直接重算姿态，或绘制完整网格。

**文件。** `open` 和 `from_reader` 只同步读取目录和根页，支持 `Read + Seek + Send`。用 `pages()` 检查目录，用 `read_page` 同步读取指定页。直接修改磁盘代理会解除分页，只修改根页。精确编辑应先转换为常驻网格。转换后按首次出现顺序重新编号，保留接缝属性和叶面绕序。新归档 `AURMESH2` 记录跨层源顶点号，旧文件需要从原件重新烘焙。

**磁盘调度。** 视口为磁盘资产保留内部节点的轻量目录，按绘制提交 GPU 查询。每个页号对应一个请求位，读回字节数为 `4 × ceil(目录总页数 / 32)`。CPU 只给需要排队的分支计算优先级，后台在剩余上传、驻留预算内加载两个子页。相机连续移动时，每份绘制最多保留一个在途查询，下一次查询使用最新相机。首帧或结果未到时继续显示已知截面或根页，两个子页都就绪后再切换。相机、反馈结果、使用者和预算均稳定时可复用已完成的分页计划。每帧每个视口最多接纳 32 个未缓存的磁盘细节页，其余分支留到后续帧。已有页面仍能继续绘制。预算很小、设备缺少计算能力、读回失败或调用 `set_gpu_culling(false)` 时由 CPU 规划。内存分页沿用当帧同步选择，满足交互编辑的时序要求。

**重复绘制。** 完整入镜的未变形常驻网格可复用上一次的可见索引与间接绘制命令。GPU 在分级时记录最小视深余量，视口根据相机和包围盒估计整个对象的最大视深变化。只有同一批命令的反馈已完成、参数匹配且余量足够时才跳过调度。不等待 GPU 读回。视锥边缘、独立批次、网格或姿态变化、切换投影或误差阈值都会重新判断。

**光追共享。** 开启 `raytracing` 时，单个同版本且无需独立变形段的原始网格可直接绑定光栅顶点和索引。多网格或需要变形段时合并进连续几何池，布局稳定时只同步变化区间。版本不同或光栅只持有代理时允许从 CPU 原件补传。可用 `snapshot().ray_geometry` 的 `aliased_bytes`、`copied_bytes`、`uploaded_bytes` 和 `generation` 区分直接绑定、设备内复制、主机上传及缓冲替换。光追精度不会随光栅相机的细节级别变化。

```rust
let budget = GeometryBudget {
    pixel_error: 1.5,
    resident_bytes: 128 << 20,
    upload_bytes: 2 << 20,
};
let view = viewport_3d(scene, camera).geometry_budget(budget).async_pipelines(true);
```

- 相机按透视深度或正交高度估算简化产生的像素偏差。CPU 按优先级合并多份绘制对同一页的请求并执行预算约束。对跨越视锥边界的单节点不透明页，支持计算着色器和间接提交的设备可以在 GPU 上逐簇判断可见性。完全落入视锥的页直接整页提交。独立实例批次共用一个细节选择，世界范围很大的实例群可按空间分批。
- `pixel_error` 默认 2，越小越精细。它是估计值，材质、位移和极薄特征仍要对照原件检查。设为 0 时在预算内请求叶页。只有同级两页都可绘制才替换父页。`resident_bytes` 限制视口内几何页池、反馈缓冲、常驻层次和工作缓冲的总和，默认 256 MiB。设为零时分页模式只画根页，常驻模式直接绘制完整网格。根页与场景中的其他网格共用资源。场景总预算还要容纳 CPU 缓存和其他视口。默认每帧细节传输上限 4 MiB，设为零只服从场景剩余上传额度。
- 离屏使用 `Renderer3D::with_geometry_budget`，运行中用 `set_geometry_budget`。从 `RenderStatsHandle::snapshot().geometry` 读取待处理页、预留字节、实际上传、容量受限次数、网格簇与逐出数。离屏高精度输出需要继续出帧直到 `scene.has_pending_streaming()` 为假并且 `pending_pages` 为零。再检查 `failed_pages` 和 `budget_limited`。可通过 `renderer.geometry_errors()` 查找损坏的页号和原因，修复数据源后调用 `retry_geometry_pages()`。

- `geometry.resident_bytes` 计入页池空闲区和反馈资源，常驻工作量单列为 `hierarchy_bytes`。`feedback_dispatches`、`feedback_requests`、`feedback_readback_bytes` 和 `feedback_failures` 分别表示发起查询数、有效细化请求数、本帧读回字节和读回失败的绘制数。`deferred_pairs` 是本帧推迟的子页对数，`reused_plan` 表示直接复用了分页计划。用 `pool_blocks`、`pool_allocations`、`pool_reuses`、`pool_free_bytes` 和 `pool_copy_bytes` 区分物理块、当帧新分配、空闲区复用、预留空闲及池内搬迁。
- 常驻模式观察 `geometry.scheduled_instances` 和 `full_detail_instances` 确认启用与回退数量。用 `reused_instances` 查看复用的命令数，`visited_nodes` 查看最近一次遍历访问的节点数。`morph_upload_bytes`、`incremental_pages` 和 `refit_clusters` 分别记录本帧表情上传字节、最近的局部重拟合页数和重拟合总簇数。`pooled_instances`、`pooled_index_savings` 和 `pool_fallback_instances` 分别表示共用索引区的实例数、节省的临时索引字节和 GPU 选用完整索引的实例数。交互视口中的 `scheduled_pages`、`scheduled_clusters`、`scheduled_triangles` 来自最近完成的异步统计，离屏等待完成后可读取本帧结果。

### GPU 批量骨骼动画

打开 `animation` 特性。使用已有蒙皮节点与 `AnimationPlayer::clips()`，或用 `GpuJoint` 列表和 `GpuAnimation::new` 直接接入外部骨架。每个关节的下标与顶点蒙皮中的关节号一致。每个角色可以用独立的剪辑、偏移、速率、循环模式和第二剪辑混合权重。

```rust
/// 一批角色共用骨架和剪辑，各有各的播放相位，第二个角色混入四分之一的另一段剪辑
fn spawn_crowd(
    scene: &Scene3D,
    skinned_node: NodeId,
    look: (MeshId, MaterialId),
    clips: &[AnimationClip],
    transforms: &[Transform3D],
) -> Result<InstancesId, String> {
    let animation = GpuAnimation::from_scene(scene, skinned_node, clips)?.with_actors(&[
        GpuActor::default(),
        GpuActor {
            primary: GpuPlayback { offset: 0.35, speed: 0.9, ..Default::default() },
            blend: Some((GpuPlayback { clip: 1, ..Default::default() }, 0.25)),
        },
    ])?;
    let group = scene.add_instances("角色", look.0, look.1, transforms);
    scene.set_instances_animation(group, Some(animation))?;
    Ok(group)
}
```

示例需要至少两段剪辑。两组姿态按实例槽号循环复用。每个实例独立播放时提供与实例数相同的状态。默认使用渲染时钟，固定步回放或时间轴可把 `animation.clone().at(Some(seconds))` 提交给同一批次，暂停时复用已有姿态。只在播放参数变化时重建角色表。用 `set_instances_animation(group, None)` 解绑。

计算着色器采样平移、旋转和缩放，支持阶跃、线性与三次样条，按父子顺序合成骨骼矩阵，并保留上一帧供时间抗锯齿使用。默认避免使用绑定姿势剔除运动中的角色。可用 `with_bounds` 指定覆盖全部剪辑的局部包围盒。批次需使用同一蒙皮拓扑，另设距离 LOD 会解除动画绑定。形态权重和依赖 CPU 骨骼姿态的查询、光追、物理与脚本继续使用 `AnimationPlayer` 或应用自己的求解器。

`evaluated_joints` 记录本帧实际计算的关节矩阵数，`animation_upload_bytes` 仅计动画数据，`resident_upload_bytes` 单独记录常驻实例变化。超出设备存储绑定或调度容量的批次按静止姿态绘制，计入 `rejected_animations`。可减少各不相同的姿态数量，复用相近的播放相位。

潮汐花园 同时使用分层网格和 2400 份相位不同的骨架动画。在 `packages/3d` 执行 `cargo run --release --example tidal_garden`。设置 `AUREOLE_REFERENCE_DIR` 可离屏导出两个时刻的画面。

### 大场景参考基准

以下数字在 Apple Silicon（macOS，发布构建 `--release`，1920×1080 离屏渲染，含每帧 GPU 完帧同步与阴影通道）下由 `packages/3d/tests/large_scene_bench.rs` 实测得到：

| 基准场景 | 规模与配置 | 绘制量 / 内存表现 | 平均帧耗时 / 帧率 |
|---|---|---|---|
| 十万实例阵列（`bench_100k_instances_1080p`） | 100,000 实例（4 个 `InstancesId` 批次）、1920×1080、开启 GPU 视锥 + 两遍遮挡剔除与方向光阴影 | GPU 实际绘制 24,179 实例（遮挡剔除 19,039 实例）、290,148 三角形 | **2.83 ms/帧（353.5 FPS）** |
| 百万实例全可见（1920×1080） | 正交相机平移，100 万立方体共 1200 万三角形。逐帧检查开关 Hi-Z 的整页数，时间抗锯齿下分别移动一个和分散的一千个实例，计时外校验覆盖 | `cd packages/3d && cargo test --release --locked --test dense_scene -- --ignored --nocapture --test-threads=1` |
| 千万三角形城市街区 — 仅视锥剔除（`bench_10m_triangles_city_occlusion`） | 11,796,672 总三角形（576 栋 20,480 面建筑 + 16 栋前排遮挡楼）、关闭遮挡剔除 | 绘制 494 实例、**9,994,312 三角形** | 7.24 ms/帧（138.1 FPS） |
| 千万三角形城市街区 — 两遍 Hi-Z 遮挡剔除 | 同上场景、开启两遍层级深度遮挡剔除 | 绘制 191 实例（遮挡剔除 303 栋）、**3,788,872 三角形**（缩减 **62.1%**） | **5.72 ms/帧（174.7 FPS）** |
| 流式预算内存曲线（`bench_streaming_memory_curve`） | 12 组磁盘 512×512 PNG + 高模（满载约 33.7 MB），预算 `8.00 MB`，上传上限 `2.00 MB/帧`，相机绕行 360°（36 帧） | 平均总占用 **6.82 MB**、峰值 **7.95 MB ≤ 8.00 MB**、单帧峰值上传 **1,444.1 KB ≤ 2,048.0 KB** | 全程零超限，可见物体按需恢复高细节 |

可在本地通过以下命令复现三项基准：

```bash
cd packages && cargo test --release -p aureole-3d --test large_scene_bench -- --ignored --nocapture --test-threads=1
```

## 引擎怎么接

如果要在 Aureole 之上接自己的游戏循环、渲染管线扩展或大型三维工具，框架和 `aureole-3d` 留好了完整的低层口子（以下新接口在 1.0 之前均属试验性，桌面默认行为不变）：

### GPU 能力定制

默认情况下 Aureole 只向显卡请求内置界面和媒体播放所需的基础特性（包含 10 位视频平面纹理所需的 `TEXTURE_FORMAT_16BIT_NORM`），不拖累普通桌面应用的启动与兼容性。需要更多 GPU 能力时，在启动应用前调用 `App::gpu_requirements(GpuRequirements)`：

- **`optional_features`**：与框架默认可选特性取并集，再和当前显卡适配器能力取交集；显卡不支持的特性会自动跳过，照常建设备。
- **`required_features`**：必须满足的特性；适配器不支持时会在建设备阶段返回明确错误，列出显卡名称与缺失的特性名。
- **`limits`**：需要更高限额（如更大的缓冲区、贴图尺寸或绑定组数量）时传入 `Some(wgpu::Limits)`，逐项取“应用要求与适配器上限的较小值”。
- **`allow_experimental`**：硬件光线查询等试验性特性仅在显式设为 `true` 时才允许请求；门面特性 `gpu-ray-tracing` 保留为“默认并入光线查询、贴图绑定数组与 `allow_experimental = true`”的预设。
- **`aureole_3d::recommended_gpu_requirements()`**：三维包提供的便捷预设，一次性把 `TEXTURE_COMPRESSION_BC` / `ASTC` / `ETC2`（开启 KTX2 压缩纹理直传）、多重间接绘制相关特性（`INDIRECT_FIRST_INSTANCE`、`MULTI_DRAW_INDIRECT_COUNT`）与 `TIMESTAMP_QUERY`（开启各通道 GPU 计时）加入可选特性；开启 `raytracing` 特性时一并并入光线查询和贴图绑定数组。
- **查询实际授予的能力**：帧回调中读 `cx.granted_features()` / `cx.granted_limits()`（或 `cx.device.features()`），没有帧上下文的地方调用 `aureole::gpu::granted_features()` / `granted_limits()`；离屏测试与导出工具可用 `aureole::gpu::offscreen_gpu_with_requirements(&reqs)`。

### 呈现方式与高帧率出帧

- `Window::present_mode(PresentMode)` 与 `App::present_mode(PresentMode)` 支持 `Vsync`（默认，垂直同步）、`LowLatency`（优先 `Mailbox`，不支持退回 `Fifo`）与 `Immediate`（优先 `Immediate`，不支持依次退回 `Mailbox`、`Fifo`）。
- `Window::max_frame_latency(1..=3)` 与 `App::max_frame_latency(1..=3)` 控制交换链排队帧数（默认 `2`，设为 `1` 进一步压低输入延迟）。
- 在 `PresentMode::Immediate` 窗口中，若连续出帧的 `gpu_surface` 或 `viewport_3d` 同时开启 `.uncapped(true)`，渲染线程在不阻塞主线程、不破坏窗口缩放同步的前提下以非阻塞轮询持续驱动出帧，可超过显示器刷新率上限。

### GPU 通道计时

- 安装统计句柄且设备启用 `wgpu::Features::TIMESTAMP_QUERY` 时，`pass_timings` 记录各通道的 GPU 毫秒数。除主通道和后处理外，常驻几何还记录姿态检测、层次选择（含重拟合）和可见索引生成。多批同名通道会合并。每帧查询数有上限，不保证所有批次都能采样。
- `frame_id` 标记当前帧，`pass_frame_id` 是异步通道时间真正所属的帧。两者可能不同，连续读取也可能拿到同一份 GPU 结果。按渲染器和帧号匹配 CPU 与 GPU 记录，不要假设固定延迟。缺少时间戳时帧号与跨度为 `None`。多通道可能重叠，`gpu_span_ms` 从最早有效起点量到最晚有效终点，包括中间空隙。自动画质也使用这一跨度。
- `RenderStatsHandle::new().gpu_timing_interval(8)` 每 8 帧采样一次，默认每帧采样。传 0 可保留 CPU 与几何统计并关闭 GPU 计时。自动画质需要持续反馈，会覆盖这个间隔。
- 用 `off.render_frame_profiled(size, time)?` 获取离屏编码、提交与等待三个 `Duration`。等待包含 GPU 执行、排队、映射回调和线程调度，不能与 GPU 时间再相加。常规 `render_frame_only` 保持原来的同步语义。
- 自定义通道在 `CustomPassContext::timer`（`PassTimerHelper`）上调用 `cx.timer.render_pass_writes("通道名")` 或 `cx.timer.compute_pass_writes("通道名")`，即可把自己的通道耗时并入同一份 `pass_timings`。

### 自定义通道阶段与渲染目标视图

`CustomPassStage` 覆盖完整前向/后处理生命周期，按以下顺序执行：

1. **`AfterDepthPrepass`**：深度预通道之后、主不透明几何之前。开启硬件混合光追时位于 G-Buffer 深度/法线预通道之后；纯前向模式没有独立深度预通道时，渲染器会先清空 HDR 颜色、反向深度（以及 TAA 运动矢量）再在此位置（即不透明几何之前）执行，确保自定义通道可安全读写。
2. **`AfterOpaque`**：不透明几何、天空盒与剖面盖之后，透射玻璃与半透明几何之前（适合屏幕空间贴花、不透明后自定义光效）。
3. **`AfterTransparent`**：透射玻璃与半透明几何之后、时间抗锯齿解析之前。
4. **`AfterGeometry`**：几何与时间抗锯齿解析之后、SSAO / SSR / Bloom 等后处理之前。未开启时间抗锯齿时，紧接 `AfterTransparent` 执行。
5. **`BeforeTonemap`**：后处理完成之后、色调映射之前（HDR 线性空间最后注入点）。
6. **`AfterTonemap`**：色调映射写入视口之后（适合抗锯齿屏幕空间叠加与调试界面）。

`CustomPassContext` 向所有阶段提供 `hdr_view`（线性 `Rgba16Float`）、`depth_view`（1× 采样且在色调映射前可作深度附件）、`depth_sample_view`（只读深度采样视图）、`normal_view`（仅在硬件混合光追 G-Buffer 运行时提供世界空间法线/粗糙度 `Rgba16Float`，纯前向渲染下为 `None`）、`motion_view`（仅在 `Antialiasing::Taa` 启用时提供屏幕空间运动矢量 `Rg16Float`）以及 `timer`。

### 自定义顶点阶段 `vertex(input, v)`

通过 `Scene3D::add_shader` 注册的 WGSL 着色器除了 `fn surface(input: SurfaceInput, s: Surface) -> Surface`，还可以定义（或只定义）自定义顶点阶段：

- 签名：`fn vertex(input: VertexInput, v: Vertex) -> Vertex`。`VertexInput` 提供物体空间 `position` / `normal`、`uv`、`color`、自定义顶点属性 `custom: vec4<f32>`、材质参数 `params: array<vec4<f32>, 4>`、当前时间 `time: f32` 与实例编号 `instance_index: u32`；返回改写后的物体空间 `Vertex { position, normal }`。
- `add_shader` 在登记时同时用 naga 校验光栅与计算变形变体，语法、类型或误用片元专属资源（如在 `vertex` 里采样贴图）都会当场报错并指向用户代码的精确行列。
- 光栅主通道、方向光/局部光阴影通道、GPU 整数 ID 拾取通道、TAA 运动矢量（自动用上一帧 `time` 计算上一帧物体空间位置）以及路径追踪（每帧由计算着色器跑同一段 `vertex` 代码写入几何池并更新底层/顶层加速结构）全部共用同一段 `vertex` 代码，保证波浪、风吹植被等程序化顶点动画在画面、阴影、拾取和路径追踪下轮廓一致。

### 多线程修改场景

`Scene3D` 是可廉价克隆的线程安全句柄（`Clone + Send + Sync`），游戏逻辑或物理仿真线程可以独立于主线程与渲染线程每帧调用 `scene.set_transforms(...)`、`scene.set_instances(...)` 或 `scene.batch(...)`。渲染器每帧只在锁内极短时间拷贝当前快照，并通过批量闸门避免看到改到一半的中间态，并发修改与渲染不死锁、不丢更新。

```rust
/// 引擎接入示例：三维推荐 GPU 能力、多阶段自定义通道 + 共享 GPU 计时与自定义 vertex(input, v) 顶点变形
struct TimedPostEffectPass;

impl CustomPassHook for TimedPostEffectPass {
    fn stage(&self) -> CustomPassStage {
        CustomPassStage::BeforeTonemap
    }

    fn encode(&mut self, cx: &mut CustomPassContext<'_>) {
        // 复用渲染器同一套 GPU 时间戳查询，耗时直接并入 RenderStats3D::pass_timings
        let ts = cx.timer.render_pass_writes("自定义后处理");
        let _ = (cx.depth_sample_view, cx.normal_view, cx.motion_view);
        let _pass = cx.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("engine.custom_before_tonemap"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: cx.hdr_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: ts,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
}

fn engine_integration_viewport() -> Result<Element, ShaderError> {
    // 推荐的三维 GPU 能力预设：含压缩纹理（直传 KTX2）、间接绘制与时间戳查询
    let _reqs = recommended_gpu_requirements();

    let scene = Scene3D::new();
    // 自定义顶点阶段 vertex(input, v)：光栅主通道、阴影、拾取、TAA 运动矢量与路径追踪全路径共用同一段代码
    let wave_shader = scene.add_shader(
        r#"
fn vertex(input: VertexInput, v: Vertex) -> Vertex {
    var out = v;
    let phase = input.position.x * 2.0 + input.time * 2.5;
    out.position.y += sin(phase) * input.params[0].x;
    out.normal = normalize(vec3<f32>(-cos(phase) * 2.0 * input.params[0].x, 1.0, 0.0));
    return out;
}
"#,
    )?;
    let plane = scene.add_mesh(MeshData::plane(4.0, 4.0, 24));
    let mat = scene.add_material3d(
        Material3D::standard(Color::hex(0x38bdf8))
            .with_shader(wave_shader)
            .with_param(0, [0.25, 0.0, 0.0, 0.0]),
    );
    scene.add_mesh_node("波浪水面", plane, mat, Transform3D::IDENTITY);
    scene.add_custom_pass(TimedPostEffectPass);

    let stats = RenderStatsHandle::new();
    let snap = stats.snapshot();
    for (pass_name, ms) in &snap.pass_timings {
        let _ = (pass_name, ms);
    }

    let camera = OrbitCamera::new().with_orbit(Vec3::ZERO, 0.5, 0.35, 6.0);
    Ok(viewport_3d(scene, camera)
        .antialiasing(Antialiasing::Taa)
        .stats(stats)
        .continuous(true)
        .size(480, 320)
        .into_element())
}
```

### 规模基准汇总

仓库内提供五组可本地复现的 `--release` 规模基准。

| 基准项 | 测什么 | 复现命令 |
|---|---|---|
| 实时仿真与按需加载 | 60 Hz 固定步、1 万实例中 100 个运动、突发加载和预热后的材质切换，记录各阶段分位数与最慢帧 | `cd packages && cargo test --release -p aureole-3d --test runtime_bench runtime_1080p -- --ignored --nocapture --test-threads=1` |
| 5000 节点每帧批量改变换 + 捕获与分批 | `Scene3D::set_transforms` + `FrameData::capture` + `build_batches`（目标 `< 2 ms/帧`） | `cd packages && cargo test --release -p aureole-3d --lib bench_5000_nodes_transform_capture_and_batch -- --ignored --nocapture` |
| 十万实例阵列（1920×1080） | 4 个 `InstancesId` 批次共 100,000 实例，GPU 视锥 + 两遍 Hi-Z 遮挡剔除（参考实测 `2.83 ms/帧` / `353.5 FPS`） | `cd packages && cargo test --release -p aureole-3d --test large_scene_bench bench_100k_instances_1080p -- --ignored --nocapture` |
| 千万三角形高遮挡城市街区（1920×1080） | 1,180 万三角形，对比仅视锥与两遍 Hi-Z 遮挡剔除（参考实测三角形缩减 `62.1%`，`5.72 ms/帧` / `174.7 FPS`） | `cd packages && cargo test --release -p aureole-3d --test large_scene_bench bench_10m_triangles_city_occlusion -- --ignored --nocapture` |
| 流式预算内存曲线 | 33.7 MB 磁盘资产在 `8 MB` 预算与 `2 MB/帧` 上传上限下绕行 360°（参考实测峰值 `7.95 MB ≤ 8 MB`，零超限） | `cd packages && cargo test --release -p aureole-3d --test large_scene_bench bench_streaming_memory_curve -- --ignored --nocapture` |

## 三层定制与 2D/3D 透明悬浮融合

`aureole-3d` 与其他官方包一致，完整遵循三层定制体系（详见[第 28 章](28-用官方库搭应用.md)）：

1. **第 1 层（全局换肤）**：通过 `Theme::part` 统一调整 `aureole_3d::parts::VIEWPORT`（视口圆角、边框、内边距）与 `parts::HUD_PILL`（悬浮信息胶囊底色、边线与字号）。
2. **第 2 层（实例局部定制）**：直接在 `viewport_3d(...)` 链式组合 `.overlay(...)`、`.anchor(...)`、`.format(...)`、`.auto_theme(false)`、`.interactive(false)` 与任意 `ElementMethods`（尺寸、圆角、阴影、布局弹性）。
3. **第 3 层（完全无头组合）**：`Scene3D`、`OrbitCamera`、`GizmoState`、`ParticleSystem3D`、`AnimationPlayer` 与 `Renderer3D` 全部无头独立，可以直接拿 `Renderer3D` 放进自己的 `gpu_surface(...)` 自定义全部指针/键盘手势与 UI 壳层。

将环境设为 `EnvironmentBackdrop::Transparent` 并关闭 `GroundGrid` 后，3D 视口可以直接以透明背景悬浮在任意 2D 卡片、列表或标题栏之上，非常适合设备状态微缩模型、实时材质预览球或精致的空状态立体徽章：

```rust
/// 第 1 层全局外观定制（`parts::VIEWPORT` / `parts::HUD_PILL`）与透明背景悬浮嵌入
fn transparent_floating_badge() -> (Theme, Element) {
    let theme = Theme::new()
        .part(&parts::VIEWPORT, |s| s.radius(16).border(1, Color::hex(0xdbeafe)))
        .part(&parts::HUD_PILL, |s| s.radius(8).padding_x(8));

    let scene = Scene3D::new();
    scene.set_environment(|env| env.backdrop = EnvironmentBackdrop::Transparent);
    scene.set_grid(|g| {
        g.visible = false;
        g.shadow_catcher = false;
    });
    let mesh = scene.add_mesh(MeshData::sphere(0.75, 32, 18));
    let mat = scene.add_material3d(Material3D::metal(Color::hex(0x60a5fa), 0.16));
    scene.add_mesh_node("徽章球", mesh, mat, Transform3D::IDENTITY);

    let camera = OrbitCamera::new().with_orbit(Vec3::ZERO, 0.5, 0.25, 2.8);
    let view = viewport_3d(scene, camera)
        .auto_theme(false)
        .size(160, 160)
        .into_element();

    (theme, view)
}
```

## 常见踩坑与最佳实践

- **自定义天空/透明背景被主题覆盖**：`viewport_3d` 默认 `.auto_theme(true)`，会在浅深色切换时自动同步 `Environment3D::dark_backdrop`（便于 `Studio` 棚拍背景跟随系统外观）。若使用自定义 `Gradient`、`Solid` 或 `Transparent` 背景并希望完全由业务掌控色彩，建议显式加上 `.auto_theme(false)`。
- **画面静止时省电与唤醒**：`viewport_3d` 默认只在交互滑行、动画/粒子播放、`.sync` 依赖信号变化或场景被修改时出帧。直接改 `Scene3D`（不经过 `.sync`、在后台线程改都行）时视口自己会要一帧；直接改 `OrbitCamera`、或自己用 `gpu_surface` 画时，照旧调用 `handle.request_redraw()`。
- **几处修改一起生效**：移动一组零件、换一套材质这类要么全改要么不改的操作放进 `scene.batch(|| { ... })`：做完之前渲染拿不到这个场景，不会画出改了一半的样子，结束后视口只重画一次。
- **隐藏分组会连子节点一起隐藏**：`set_visible(group, false)` 后，下面的节点既不画也拾取不到（`scene.is_node_visible(id)` 查实际可见性）。
- **资源用完记得移除**：`remove_mesh`、`remove_texture`、`remove_material3d` 会放掉 GPU 上对应的缓冲和贴图，编辑器里反复导入、替换模型时不会一直涨内存。
- **物理玻璃与 Bloom 协调**：`Material3D::emissive` 的线性强度高于 `env.bloom.threshold`（默认 `1.65`）才会自然泛光；在浅色晴空背景下避免把 `bloom.threshold` 压得过低（如 `< 1.0`），否则高亮漫反射面会泛白起雾。
- **合理规划局部光阴影槽位**：局部光阴影图集总共 12 层（聚光灯 1 层、360° 点光源 6 层），且仅在至少 1 盏局部光开启 `.with_shadows(true)` 时才分配显存；装饰性小灯（如路灯阵列、氛围霓虹）保持默认 `cast_shadows: false`，仅对主舞台聚光或核心室内灯源开启局部阴影即可兼顾清晰度与高帧率。
- **自定义 `gpu_surface` 必须输出预乘 Alpha**：框架合成通道按预乘 Alpha 采样外部表面；不透明画面确保输出 `alpha = 1.0`，透明悬浮画面应先将 RGB 乘以 `alpha` 再写入 `target_view`。
- **自定义着色器分工**：`surface(input, s)` 只在光栅片元阶段改表面外观，不改顶点位置；需要改物体空间顶点位置与法线（波浪、摇曳等）时在同一个着色器里写 `vertex(input, v)`，它会在光栅主通道、阴影、GPU 拾取、TAA 运动矢量与路径追踪中同步生效。大范围静态几何修改仍优先用 `update_mesh_vertices` 或变形目标。自己写的辅助函数建议加前缀，和引擎内置名称重名时登记会报错。
- **离屏出图会等 GPU**：`OffscreenRenderer3D::render` 读回像素才返回，主线程上出大图会卡界面，放到别的线程上（开着窗口时它照样用窗口那块 GPU）。
- **远离原点的场景用锚点**：几百公里以外直接写单精度坐标会抖、会挤在一起，用 `set_origin` 加 `set_node_anchor`，见[大坐标](#大坐标场景原点和双精度锚点)。
- **无头离屏截图回归测试**：`gpu_surface` 与 `viewport_3d` 原生支持 `aureole::testing::Harness`（见[第 20 章](20-测试.md)），可在无窗口环境下调用 `Harness::new(w, h, view).screenshot()` 直接产出真实 GPU 渲染帧做像素级回归验证。
