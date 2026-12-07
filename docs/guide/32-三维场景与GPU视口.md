# 32. 三维场景与 GPU 视口

三维和直接用 GPU 分成两层：

1. **GPU 视口（`aureole::gpu`，门面的可选特性 `gpu`）**：自己的 `wgpu` 渲染、计算通道编进渲染线程这一帧的同一个 `CommandEncoder`，画出来的结果不经过中间复制，像别的元素一样受圆角裁剪、阴影、透明度、浮层、停靠拆分管。默认不开，不用的应用不多编译、不多占内存。
2. **三维场景包（`aureole-3d`，`packages/3d`）**：不依赖第三方库，只用 `aureole::gpu` 的公开接口。带基于物理的材质（Cook-Torrance）、玻璃折射、环境光（IBL）、3 级级联阴影（CSM）、3D Clustered Forward 多光源引擎（最多 256 盏动态点光与聚光）与按需局部光软阴影图集（聚光透视阴影 + 点光 6 面 360° 全向阴影）、解析指数距离/高度大气雾与太阳散射、球+AABB 紧密视锥剔除与多级距离 LOD、泛光、环境光遮蔽（SSAO）、glTF 2.0 / GLB 资产与骨骼变形动画、BVH 射线和按像素 ID 的拾取、框选、3D 变换操控器（Gizmo）、轨道/自由飞行双模相机、GPU 实例化三维粒子与 3D 世界坐标锚定 2D UI 浮层。它是给以后的三维应用（CAD、建模和动画编辑器这一类）打的地基：画线和点、地理尺度的大坐标、自定义材质着色器和每个顶点的自定义数据、不开视口出图、三维里的界面面板能打字、标注的遮挡和避让、放进停靠布局里拖动不卡，这些编辑器要的东西都在；动画、粒子、模型加载、变换手柄、碰撞漫游、屏幕空间反射是可选模块（见[可选模块](#可选模块)）。

```toml
[dependencies]
aureole = { version = "0.0.1-beta.5", features = ["gpu"] }
aureole-3d = "0.0.1-beta.5" # 使用官方完整 3D 引擎包时加上
```

仓库里的综合例子是 **四季浮空小岛**（14.5 万个体素、4 级 Vertex AO、折射的池塘和瀑布、春夏秋冬与晴日/夕照/星夜切换、Gizmo 拖拽变换、框选拾取、世界锚定 2D 地标、双视口联动与万级 GPU 粒子压测），可以运行起来对照源码看：

```bash
cd packages && cargo run --release -p aureole-3d --example floating_island
```

## 能力全景速查

导入 `use aureole_3d::prelude::*;` 即可获取全部常用三维类型与构建器（与 `aureole::prelude::*`、`aureole_kit::prelude::*` 无命名冲突）：

| 领域 | 核心类型 / 入口 | 关键能力 |
|---|---|---|
| 声明式视口 | `viewport_3d(scene, camera)` / `Viewport3D` | 带阻尼的轨道相机和自由飞行、`.sync` 响应式联动、`.overlay`、`.anchor` / `.anchor_node`（`.anchor_occlusion` 遮挡、`.anchor_declutter` 避让）、`.ui_surface`（界面面板，能打字和用输入法）、`.tool`、`.on_frame`、`.gizmo`、`.particles`、`.animation`、`.stats` |
| 场景图与几何 | `Scene3D`、`MeshData`、`Vertex3D`、`InstanceData`、`Transform3D`、`LodLevel` | 父子层级变换、内置几何体（立方体/长方体/球/环面/圆柱/平面/蒙皮柱）、动态网格局部顶点热更新 `update_mesh_vertices`、每个顶点的自定义数据 `MeshData::with_custom` / `update_mesh_custom`、GPU 实例化合批、球+AABB 紧密视锥剔除（`set_frustum_cull`）与多级距离 LOD（`set_node_lods`） |
| 材质与贴图 | `Material3D`、`TextureData`、`AlphaMode`、`ShadingMode` | 金属度/粗糙度 PBR、清漆层 `clearcoat`、物理透射折射 `glass`（IOR / 厚度 / 体积吸收）、HDR 自发光、基础色/金属粗糙度/法线/AO 贴图槽、5 种建模着色模式 |
| 自定义着色器 | `Scene3D::add_shader`、`ShaderError`、`Material3D::with_shader` / `with_param` / `with_shader_texture` | 用 WGSL 写一个 `surface` 函数在打光之前改表面（或不打光、裁掉一部分），登记时当场校验、报出自己代码里的行列，`replace_shader` 边改边看 |
| 线和点 | `LineSet`、`PointSet`、`LineStyle`、`PointStyle`、`DepthMode` | 线宽、点径按屏幕像素，虚线，被挡住或总在最上面，`LineSet::from_mesh_edges` 取网格轮廓，按像素容差拾取 |
| 大坐标 | `DVec3`、`Scene3D::set_origin` / `set_node_anchor` / `set_auto_origin` / `to_local` / `to_world` | 场景原点和双精度锚点：地球半径那么远照样分得清厘米，挪原点画面不跳 |
| 离屏出图 | `OffscreenRenderer3D`、`aureole::gpu::OffscreenSurface`、`offscreen_gpu` | 不开视口出缩略图、高分辨率图、转台和序列帧，和视口画得一样 |
| 环境、光照与后期 | `Environment3D`、`EnvironmentBackdrop`、`FogOptions`、`HdrImage`、`DirectionalLight`、`PointLight`、`SpotLight`、`GroundGrid` | 摄影棚柔光箱 / 物理晴空 / 三段渐变 / 纯色 / 透明背景、纯 Rust `.hdr` 预滤波 IBL、3 级 CSM 软阴影、Clustered Forward 256 盏多光源、聚光/全向点光软阴影图集、指数距离/高度大气雾与太阳散射、阴影接收地板、5 级物理 Bloom、半分辨率保边 SSAO、AgX / ACES 色调映射 |
| 资产与动画 | `GltfAsset`、`GltfInstance`、`load_gltf_async`、`AnimationPlayer`、`AnimationClip`、`Skin3D`、`MorphTarget` | 后台异步加载 `.glb`/`.gltf`、GPU 骨骼蒙皮（主通道/阴影/线框同步变形）、变形目标权重热更新、`Step`/`Linear`/`CubicSpline` 插值与 `crossfade_to` 平滑混合 |
| 相机与漫游 | `OrbitCamera`、`Camera3D`、`CameraMode`、`ViewPreset` | 轨道（左键旋转、右键/中键/`Shift`+左键平移、滚轮/捏合缩放、双击聚焦）与自由飞行（`CameraMode::Fly`，`WASD`+`Q`/`E` + 可选硬件指针锁定）、`set_orbit` 立即摆到某个视角、透视/正交切换、6 向与等轴预设、`with_collision(&scene, 半径)` 防穿墙 |
| 拾取与操控 | `MeshBvh`、`GpuPickQueue`、`PickHit`、`PickItem`、`SceneQuery`、`GizmoState`、`GizmoMode` | 懒缓存 BVH 同步精确三角形射线拾取、查询快照上的 `pick_line` / `pick_point` / `point_at_uv`、Ctrl/Cmd+拖拽矩形框选、按需 GPU `Rg32Uint` 整数 ID 缓冲精确回读、顶层 3D 平移/旋转/缩放手柄（带轴高亮与步进吸附） |
| 粒子与遥测 | `ParticleSystem3D`、`ParticleOptions`、`EmitterShape`、`RenderStatsHandle`、`RenderStats3D` | 5 套生态预设（樱花/流萤/红枫/飞雪/瀑布水雾）与自定义发射器、单次 Draw Call 万级实例压测、实时 FPS/帧耗时/Draw Call/三角形/剔除节点/活跃光源与局部阴影数统计、内部渲染分辨率 `render_resolution` |
| 底层扩展 | `aureole::gpu::gpu_surface`、`GpuSurfaceHandle`、`GpuFrameContext`、`CustomPassHook`、`FrameDriver`、`ViewportTool` | 在同一个 `CommandEncoder` 里接自己的 `wgpu` 管线，通过 `CustomPassStage::{AfterGeometry, AfterTonemap}` 挂载自定义通道，每帧推进自己的东西，写只属于一个视口的交互工具 |

## 可选模块

动画、粒子、模型加载、变换手柄、碰撞漫游、屏幕空间反射都建在公开的扩展口上（每帧推进的 `FrameDriver`、视口的自定义通道和交互工具 `ViewportTool`、查询快照 `SceneQuery`），各是一个特性，默认全开。只要核心（场景、相机、材质、灯光、阴影、拾取、视口、线和点、自定义着色器、离屏出图）时关掉默认特性再按需打开，少编译不少，管线和渲染目标也都是第一次用到时才建：

```toml
[dependencies]
aureole-3d = { version = "0.0.1-beta.5", default-features = false, features = ["gltf"] } # gltf 会带上 animation
```

| 特性 | 内容 |
|---|---|
| `animation` | 关键帧、骨骼、变形动画的播放器（骨骼蒙皮和变形目标的显示在核心里） |
| `collision` | 球体、胶囊体碰撞，贴墙滑动，漫游角色控制器，相机防穿墙（`SceneCollision`） |
| `gizmo` | 移动、旋转、缩放手柄 |
| `gltf` | glTF 2.0 / GLB 加载（带动画） |
| `particles` | 实例化的粒子系统 |
| `reflections` | 屏幕空间反射 |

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

- **层级与实例化**：`add_group_node` 创建空分组，`set_parent(child, Some(parent))` 组合局部变换；同一个网格节点调用 `set_instances(node, vec![InstanceData::new(tf).with_color(rgba), ...])` 即可一次 Draw Call 批量绘制成百上千份带独立颜色乘子的实例。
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
    scene.set_instances(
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
- **播放与混合**：把 `AnimationPlayer` 经 `.animation(player)` 挂进 `viewport_3d`，播放期间自动按显示器刷新率推进，暂停后自动休眠；支持 `play(idx)`、`crossfade_to(idx, duration)` 平滑交叉过渡、`set_speed`、`set_looping` 与 `seek`。若需手写程序化循环动画（如风车旋转、浮岛悬浮），也可以直接构造 `AnimationClip` 与 `AnimationTrack` 交给 `AnimationPlayer::new(vec![clip])`。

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
        .animation(player)
        .overlay(hud_pill(text(move || status.get())).position(px(12.0), px(12.0)))
        .size(480, 320)
        .into_element()
}
```

## 相机控制：轨道与自由飞行双模式

`OrbitCamera` 是线程安全的无头相机控制器，同时承载**轨道检视**与**第一人称自由飞行**两种模式：

- **轨道模式（`CameraMode::Orbit`，默认）**：
  - 左键拖：带阻尼地绕着转；
  - 右键 / 中键 / `Shift`+左键拖拽：屏幕平面平移；
  - 滚轮或触控板双指捏合：按当前距焦比例指数平滑缩放；
  - 双击视口空白或物体：平滑聚焦回整体或目标包围盒；
  - 代码控制：`set_preset(ViewPreset::{Perspective, Front, Back, Left, Right, Top, Bottom, Isometric})`、`set_orthographic(bool)` 与 `focus_bounds(scene.world_bounds())`。
- **自由飞行模式（`CameraMode::Fly`）**：
  - 调用 `camera.set_mode(CameraMode::Fly)` 切换，设置 `camera.set_fly_speed(8.0)` 调节移动速度；
  - 视口内置 `W/A/S/D`（或方向键）前后左右移动、`E`/`Space` 上升、`Q` 下降、`Shift` 加速，鼠标拖拽环视四周；
  - 开启 `.pointer_lock_on_fly(true)` 后，点击视口会自动向宿主窗口申请硬件指针锁定（底层复用 `WindowHandle::set_cursor_locked(true)` 与 `WindowHandle::on_raw_mouse_delta` 获取无边界原始相对鼠标位移），按 `Esc` 或窗口失焦时自动释放指针。

## 拾取、框选、3D 变换操控器与 3D 锚定 2D 浮层

- **CPU BVH 精确单击拾取**：调用 `.on_pick(move |hit: Option<PickHit>| ...)` 后，单击视口会以懒缓存的 `MeshBvh` 对命中包围盒的网格做 $O(\log N)$ 三角形精确求交，返回命中的 `node`、可选 `instance` 下标、世界交点 `position`、法线 `normal` 与三角形索引 `triangle`。
- **矩形框选多选**：注册 `.on_box_select(move |items: Vec<PickItem>| ...)` 后，默认按住 `Ctrl`/`Cmd`+左键拖拽（或设 `.box_select_mode(true)` 直接左键拖拽）即可实时画出半透明选框，松手返回框内全部可见节点与实例。
- **按需 GPU 整数 ID 缓冲拾取**：对于包含复杂骨骼蒙皮形变或高密实例化遮挡的像素级查询，将 `GpuPickQueue::new()` 绑定到 `.pick_queue(queue)`，需要时调用 `queue.request_pixel(pos, cb)` 或 `queue.request_box(min, max, cb)`。渲染器仅在队列非空的那一帧画一次离屏 `Rg32Uint` 整数 ID 图并排上回读，回读不阻塞渲染，结果一般在之后一两帧交给回调（悬停高亮这类每次移动都拾取的用法也不会掉帧）；平时不多占显存、不多花时间。
- **顶层 3D 变换操控器（Gizmo）**：绑定 `.gizmo(gizmo)` 后，选中节点会自动在顶层（不被场景遮挡）绘制红/绿/蓝三轴与三平面手柄，支持 `GizmoMode::{Translate, Rotate, Scale}`、悬停高亮、射线拖拽实时写回场景节点，以及 `gizmo.set_snap(translate, rotate_deg, scale)` 吸附步长。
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
                .particles(particles)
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
   - 渲染闭包接收 `&mut GpuFrameContext<'_>`，包含共用的 `adapter`、`device`、`queue`、渲染线程当帧的 `encoder`、`target` / `target_view`、物理像素尺寸 `size`、`scale_factor`、`time`、`dt`，以及 `resized` / `device_changed` 重建标志（用于按需重建深度缓冲、MSAA 纹理或管线）；
   - 主线程通过 `.prepare(move || ...)` 追踪 `Signal` / `Memo`，变化时自动标脏并在当帧重绘；后台线程也可随时通过 `GpuSurfaceHandle::request_redraw()` 唤醒重绘；
   - `SurfaceFormat::Srgb8`（默认）输出 `Rgba8UnormSrgb`，`SurfaceFormat::Hdr16` 输出 `Rgba16Float` 线性广色域/HDR（两者均按**预乘 Alpha**合成）。
2. **向 `aureole-3d` 管线注入 `CustomPassHook`**：
   - 调用 `scene.add_custom_pass(hook)` 在不放弃内置 PBR/阴影/相机/拾取的前提下插入自定义 `wgpu` 通道：
   - `CustomPassStage::AfterGeometry`：运行在主几何与阴影之后、色调映射之前，直接读写线性 HDR 目标并可采样/测试 Reversed-Z `Depth32Float` 深度缓冲（适合体积光、激光线、剖切面或自定义特效）；
   - `CustomPassStage::AfterTonemap`：运行在色调映射写入视口之后（适合抗锯齿屏幕空间叠加与调试视图）。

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

可选模块用的口子应用也能用：

- **每帧推进**（`FrameDriver`，闭包 `|scene, camera, dt, elapsed| -> bool` 就是一个）：`viewport.on_frame(..)` / `.driver(..)` 在渲染线程上每帧调用，返回 `true` 期间视口连续出帧（自转、仿真回放、自己的动画系统）。`.active_while(|| ..)` 让主线程上的条件也能让视口连续出帧。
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
- **自定义着色器只改样子**：`surface` 改不了顶点位置；投影、拾取、线框按网格本身算。要变形用网格的局部顶点更新（`update_mesh_vertices`）或变形目标。自己写的辅助函数加个前缀，和引擎的函数重名时登记会报错。
- **离屏出图会等 GPU**：`OffscreenRenderer3D::render` 读回像素才返回，主线程上出大图会卡界面，放到别的线程上（开着窗口时它照样用窗口那块 GPU）。
- **远离原点的场景用锚点**：几百公里以外直接写单精度坐标会抖、会挤在一起，用 `set_origin` 加 `set_node_anchor`，见[大坐标](#大坐标场景原点和双精度锚点)。
- **无头离屏截图回归测试**：`gpu_surface` 与 `viewport_3d` 原生支持 `aureole::testing::Harness`（见[第 20 章](20-测试.md)），可在无窗口环境下调用 `Harness::new(w, h, view).screenshot()` 直接产出真实 GPU 渲染帧做像素级回归验证。
