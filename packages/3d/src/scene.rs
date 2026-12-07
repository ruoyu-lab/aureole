//! 无头响应式 3D 场景图（第 3 层核心状态）：
//! 统一管理网格/材质/贴图资源、父子层级变换、GPU 实例化批次、动态网格局部更新队列、
//! 灯光/环境配置、自定义渲染通道扩展钩子（[`CustomPassHook`]）与精确射线拾取（[`PickHit`]）。

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use aureole::gpu::{GpuSurfaceHandle, UiTextureTarget};

use crate::camera::Camera3D;
use crate::extend::CustomPassHook;
use crate::geometry::{MeshData, Vertex3D, compute_bounds};
use crate::light::{DirectionalLight, Environment3D, GroundGrid, PointLight, SpotLight};
use crate::lines::{LineSet, LineStyle, PointSet, PointStyle};
use crate::math::{Aabb, DVec3, Mat4, Ray, Transform3D, Vec2, Vec3};
use crate::pbr::{Material3D, ShadingMode, TextureData};
use crate::shader::ShaderError;
use crate::picking::{MeshBvh, PickItem, pick_box_cpu};
use crate::renderer::SharedGpu;

/// 网格资源编号
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MeshId(pub u32);

/// 材质资源编号
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MaterialId(pub u32);

/// 2D 纹理资源编号
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextureId(pub u32);

/// 场景节点编号
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u32);

/// 骨骼蒙皮定义编号
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SkinId(pub u32);

/// 线段集编号（[`Scene3D::add_lines`]）
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LinesId(pub u32);

/// 点集编号（[`Scene3D::add_points`]）
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PointsId(pub u32);

/// 自定义着色器编号（[`Scene3D::add_shader`]）
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShaderId(pub u32);

/// 骨骼蒙皮绑定定义：将网格节点关联到一组骨骼节点与逆绑定矩阵（遵循 glTF 2.0 蒙皮规范）
#[derive(Clone, Debug)]
pub struct Skin3D {
    /// 按骨骼索引排列的骨架场景节点列表
    pub joints: Vec<NodeId>,
    /// 每根骨骼对应的逆绑定矩阵（`Inverse Bind Matrix`，长度不足时自动补单位阵）
    pub inverse_bind_matrices: Vec<Mat4>,
}

/// GPU 实例化绘制中的单个实例属性（世界变换 + 实例乘色）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InstanceData {
    /// 实例局部/世界变换
    pub transform: Transform3D,
    /// 实例线性乘色（与材质基础色相乘，默认全白）
    pub color: [f32; 4],
}

impl InstanceData {
    /// 按变换构造纯白实例
    pub fn new(transform: Transform3D) -> Self {
        Self { transform, color: [1.0, 1.0, 1.0, 1.0] }
    }

    /// 链式设置实例线性颜色
    pub fn with_color(mut self, color: [f32; 4]) -> Self {
        self.color = color;
        self
    }
}

/// 动态网格的局部顶点更新切片（仅上传变动区间，120Hz 建模/变形零重建）
#[derive(Clone, Debug)]
pub(crate) struct VertexRangeWrite {
    pub(crate) seq: u64,
    pub(crate) first_vertex: u32,
    /// 写的是自定义顶点数据（`false` 是顶点本身）
    pub(crate) custom: bool,
    pub(crate) bytes: Arc<[u8]>,
}

/// 节点多级距离细节层次（LOD）配置：相机距离达到或超过 `min_distance` 时自动切换至对应简化网格
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LodLevel {
    /// 触发该简化档位的最小相机距离（世界单位）
    pub min_distance: f32,
    /// 该距离档位使用的网格句柄
    pub mesh: MeshId,
}

impl LodLevel {
    /// 构造一个距离细节档位
    pub fn new(min_distance: f32, mesh: MeshId) -> Self {
        Self { min_distance: min_distance.max(0.0), mesh }
    }
}

/// 场景节点（可挂网格+材质，也可作为纯空分组节点承载子节点层级变换）
#[derive(Clone, Debug)]
pub struct Node3D {
    /// 节点可读名称（便于场景树/检查器展示）
    pub name: String,
    /// 可选父节点
    pub parent: Option<NodeId>,
    /// 相对父节点的局部变换
    pub transform: Transform3D,
    /// 可选几何网格（LOD 0 主网格）
    pub mesh: Option<MeshId>,
    /// 可选多级距离细节层次（按 `min_distance` 升序排列）
    pub lods: Vec<LodLevel>,
    /// 可选物理材质（为空时使用场景默认材质）
    pub mat: Option<MaterialId>,
    /// 是否可见
    pub visible: bool,
    /// 是否投射阴影
    pub cast_shadows: bool,
    /// 是否参与主视锥自动剔除（默认 `true`）
    pub frustum_cull: bool,
    /// 是否参与球体/胶囊体 BVH 防穿墙碰撞检测（默认 `true`；透明装饰、天空罩或粒子代理可设为 `false`）
    pub collidable: bool,
    /// 可选 GPU 实例化列表（非空时一次绘制调用画出全部实例）。共享的：每帧交给渲染时不复制
    pub instances: Arc<[InstanceData]>,
    /// 可选骨骼蒙皮绑定（关联骨骼树后由 GPU 顶点着色器全速实时蒙皮并同步投射阴影）
    pub skin: Option<SkinId>,
    /// 可选 Morph Targets 变形目标混合权重数组
    pub morph_weights: Vec<f32>,
    /// 线节点画的线段集和样式（[`Scene3D::add_line_node`]）
    pub lines: Option<(LinesId, LineStyle)>,
    /// 点节点画的点集和样式（[`Scene3D::add_point_node`]）
    pub points: Option<(PointsId, PointStyle)>,
    /// 大坐标锚点（双精度世界坐标，只对根节点有用）：节点的平移由它减去场景原点得出，挪原点时按它精确重算
    pub anchor: Option<DVec3>,
}

/// 射线拾取命中结果
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PickHit {
    /// 命中的节点编号
    pub node: NodeId,
    /// 若为实例化节点，命中实例下标
    pub instance: Option<usize>,
    /// 射线起点到命中点的距离
    pub distance: f32,
    /// 世界空间命中点
    pub point: Vec3,
    /// 世界空间命中面法线
    pub normal: Vec3,
    /// 命中点处的重心插值表面纹理 UV 坐标（可用于 3D 表面 2D UI 交互穿透、3D 绘制与贴花）
    pub uv: Vec2,
    /// 命中的三角形序号
    pub triangle: u32,
}

pub(crate) struct MeshRecord {
    /// 共享的：渲染、拾取拿去用时只多一个引用，不复制顶点
    pub(crate) data: Arc<MeshData>,
    pub(crate) version: u64,
    pub(crate) write_seq: u64,
    /// 改过顶点位置的局部写入次数（[`Scene3D::update_mesh_vertices`]）：锁外面建好的包围盒层次结构按它判断旧不旧
    pub(crate) vertex_seq: u64,
    pub(crate) partial_writes: Vec<VertexRangeWrite>,
    /// 拾取、碰撞第一次用到时在锁外面建好再放回来
    pub(crate) bvh: Option<Arc<MeshBvh>>,
}

impl MeshRecord {
    /// 包围盒层次结构按哪份几何建的：网格版本和改过顶点位置的局部写入次数（只改自定义数据不算）
    pub(crate) fn geometry_key(&self) -> (u64, u64) {
        (self.version, self.vertex_seq)
    }

    /// 记下一次局部写入（渲染按序号补写到 GPU 上；只留最近 64 次，落下更多时渲染整体重写）
    fn push_write(&mut self, first_vertex: usize, custom: bool, bytes: Vec<u8>) {
        self.write_seq += 1;
        self.partial_writes.push(VertexRangeWrite { seq: self.write_seq, first_vertex: first_vertex as u32, custom, bytes: bytes.into() });
        if self.partial_writes.len() > 64 {
            let excess = self.partial_writes.len() - 64;
            self.partial_writes.drain(0..excess);
        }
    }
}

/// 线段集、点集的记录：数据是共享的，版本变了渲染才重传
pub(crate) struct ShapeRecord<T> {
    pub(crate) data: Arc<T>,
    pub(crate) version: u64,
}

impl<T> ShapeRecord<T> {
    fn new(data: T) -> Self {
        Self { data: Arc::new(data), version: 1 }
    }

    fn replace(&mut self, data: T) {
        self.data = Arc::new(data);
        self.version += 1;
    }
}

pub(crate) enum TextureSource {
    Static(TextureData),
    Ui(UiTextureTarget),
}

pub(crate) struct TextureRecord {
    pub(crate) source: TextureSource,
    pub(crate) version: u64,
}

pub(crate) struct MaterialRecord {
    pub(crate) mat: Material3D,
    pub(crate) version: u64,
}

/// 自定义着色器：源码（登记时校验过）和显卡上编译失败的原因
pub(crate) struct ShaderRecord {
    pub(crate) source: Arc<str>,
    pub(crate) version: u64,
    pub(crate) gpu_error: Option<String>,
}

/// 自定义通道：渲染时拿一份引用到锁外面去调，编码通道时不锁着场景
pub(crate) type SharedPass = Arc<Mutex<Box<dyn CustomPassHook>>>;

pub(crate) struct SceneInner {
    pub(crate) next_id: u32,
    pub(crate) revision: u64,
    pub(crate) env_version: u64,
    pub(crate) meshes: BTreeMap<MeshId, MeshRecord>,
    pub(crate) materials: BTreeMap<MaterialId, MaterialRecord>,
    pub(crate) shaders: BTreeMap<ShaderId, ShaderRecord>,
    pub(crate) textures: BTreeMap<TextureId, TextureRecord>,
    pub(crate) skins: BTreeMap<SkinId, Skin3D>,
    pub(crate) lines: BTreeMap<LinesId, ShapeRecord<LineSet>>,
    pub(crate) points: BTreeMap<PointsId, ShapeRecord<PointSet>>,
    pub(crate) nodes: BTreeMap<NodeId, Node3D>,
    pub(crate) default_mat: MaterialId,
    pub(crate) environment: Environment3D,
    pub(crate) directional_light: Option<DirectionalLight>,
    pub(crate) point_lights: Vec<PointLight>,
    pub(crate) spot_lights: Vec<SpotLight>,
    pub(crate) grid: GroundGrid,
    pub(crate) shading: ShadingMode,
    pub(crate) custom_passes: Vec<SharedPass>,
    /// 场景原点（双精度世界坐标）：单精度的坐标都是相对它的
    pub(crate) origin: DVec3,
    /// 相机目标离原点超过这么远时把原点挪过去（`None` 不自动挪）
    pub(crate) auto_origin: Option<f32>,
}

impl SceneInner {
    /// 锁外面建好的包围盒层次结构放回网格：建的时候用的那份几何（`key`，见 [`MeshRecord::geometry_key`]）这期间没变、
    /// 还没有别人放过才放。返回放没放
    pub(crate) fn store_bvh(&mut self, id: MeshId, key: (u64, u64), bvh: Arc<MeshBvh>) -> bool {
        match self.meshes.get_mut(&id) {
            Some(rec) if rec.geometry_key() == key && rec.bvh.is_none() => {
                rec.bvh = Some(bvh);
                true
            }
            _ => false,
        }
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn touch(&mut self) {
        self.revision += 1;
    }
}

/// 场景之外、和渲染一起用的东西：看着这个场景的视口、批量修改的闸门、几个视口共用的 GPU 资源、查询快照
pub(crate) struct SceneShared {
    /// 看着这个场景的视口：场景一改就叫它们重画（`(登记号, 句柄)`）
    watchers: Mutex<Vec<(u64, GpuSurfaceHandle)>>,
    /// 批量修改时拿着它：渲染取场景快照也要先拿它，所以拿不到一半改好的场景
    pub(crate) gate: Mutex<()>,
    /// 同一块 GPU 上几个视口共用的网格、贴图
    pub(crate) gpu: Mutex<SharedGpu>,
    /// 拾取、碰撞用的快照（按场景版本缓存）
    query: Mutex<Option<Arc<SceneQuery>>>,
}

static NEXT_WATCH: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// 这个线程上正在批量修改的场景（按地址）：批量里的每次修改不单独叫视口重画，结束时叫一次
    static BATCHING: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    /// 这个线程正在画某个场景（按地址）的哪个视口（登记号；离屏出图没有）：渲染线程上推进动画时改场景，
    /// 不用再叫这个视口自己（它自己连续出帧），同一个场景的别的视口照常叫
    static RENDERING: RefCell<Vec<(usize, Option<u64>)>> = const { RefCell::new(Vec::new()) };
}

/// 无头可共享 3D 场景句柄（`Clone + Send + Sync`）：
/// 同一份 `Scene3D` 可以同时挂进几个 [`crate::viewport_3d`]，网格、贴图在同一块 GPU 上只传一份。
///
/// 改场景的方法都会叫挂着它的视口重画；几处修改要一起生效（不让某一帧画出改了一半的样子）时放进 [`Scene3D::batch`]。
#[derive(Clone)]
pub struct Scene3D {
    pub(crate) inner: Arc<Mutex<SceneInner>>,
    pub(crate) shared: Arc<SceneShared>,
}

impl std::fmt::Debug for Scene3D {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = self.lock();
        f.debug_struct("Scene3D")
            .field("nodes", &s.nodes.len())
            .field("meshes", &s.meshes.len())
            .field("materials", &s.materials.len())
            .field("revision", &s.revision)
            .finish()
    }
}

impl Default for Scene3D {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene3D {
    /// 创建一个带有默认工作棚环境、主方向光与无限参考网格的空场景
    pub fn new() -> Self {
        let default_mat = MaterialId(1);
        let mut materials = BTreeMap::new();
        materials.insert(default_mat, MaterialRecord { mat: Material3D::default(), version: 1 });
        Self {
            inner: Arc::new(Mutex::new(SceneInner {
                next_id: 2,
                revision: 1,
                env_version: 1,
                meshes: BTreeMap::new(),
                materials,
                shaders: BTreeMap::new(),
                textures: BTreeMap::new(),
                skins: BTreeMap::new(),
                lines: BTreeMap::new(),
                points: BTreeMap::new(),
                nodes: BTreeMap::new(),
                default_mat,
                environment: Environment3D::default(),
                directional_light: Some(DirectionalLight::default()),
                point_lights: Vec::new(),
                spot_lights: Vec::new(),
                grid: GroundGrid::default(),
                shading: ShadingMode::Pbr,
                custom_passes: Vec::new(),
                origin: DVec3::ZERO,
                auto_origin: None,
            })),
            shared: Arc::new(SceneShared {
                watchers: Mutex::new(Vec::new()),
                gate: Mutex::new(()),
                gpu: Mutex::new(SharedGpu::default()),
                query: Mutex::new(None),
            }),
        }
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, SceneInner> {
        crate::lock(&self.inner)
    }

    fn key(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    /// 改场景：只锁这一下；版本变了就叫看着它的视口重画
    fn edit<R>(&self, f: impl FnOnce(&mut SceneInner) -> R) -> R {
        let (result, changed) = {
            let mut s = self.lock();
            let before = s.revision;
            let result = f(&mut s);
            (result, s.revision != before)
        };
        if changed {
            self.notify();
        }
        result
    }

    fn notify(&self) {
        let key = self.key();
        if BATCHING.with(|b| b.borrow().contains(&key)) {
            return;
        }
        // 正在画这个场景的视口自己不用叫
        let drawing: Vec<u64> = RENDERING.with(|r| r.borrow().iter().filter(|(k, _)| *k == key).filter_map(|(_, token)| *token).collect());
        for (token, handle) in crate::lock(&self.shared.watchers).iter() {
            if !drawing.contains(token) {
                handle.request_redraw();
            }
        }
    }

    /// 几处修改一起生效：`f` 里的修改做完之前，渲染拿不到这个场景（不会画出改了一半的样子），结束后视口只重画一次。
    /// 可以嵌套；别在 `f` 里等渲染线程。
    pub fn batch<R>(&self, f: impl FnOnce() -> R) -> R {
        let key = self.key();
        if BATCHING.with(|b| b.borrow().contains(&key)) {
            return f();
        }
        let before = self.revision();
        let result = {
            let _gate = crate::lock(&self.shared.gate);
            BATCHING.with(|b| b.borrow_mut().push(key));
            // `f` 里出错展开时也要把自己从批量里拿掉
            struct Pop(usize);
            impl Drop for Pop {
                fn drop(&mut self) {
                    BATCHING.with(|b| b.borrow_mut().retain(|&k| k != self.0));
                }
            }
            let _pop = Pop(key);
            f()
        };
        if self.revision() != before {
            self.notify();
        }
        result
    }

    /// 登记一个看着这个场景的视口：场景一改就叫它重画。返回的登记号交给 [`Self::unwatch`]
    pub(crate) fn watch(&self, handle: GpuSurfaceHandle) -> u64 {
        let token = NEXT_WATCH.fetch_add(1, Ordering::Relaxed);
        crate::lock(&self.shared.watchers).push((token, handle));
        token
    }

    pub(crate) fn unwatch(&self, token: u64) {
        crate::lock(&self.shared.watchers).retain(|(t, _)| *t != token);
    }

    /// 渲染线程正在画这个场景的 `watch` 号视口（离屏出图是 `None`）：期间推进动画对场景的修改不再叫这个视口自己
    /// （它自己连续出帧），同一个场景的别的视口照常叫醒
    pub(crate) fn rendering_scope(&self, watch: Option<u64>) -> impl Drop {
        struct Scope((usize, Option<u64>));
        impl Drop for Scope {
            fn drop(&mut self) {
                RENDERING.with(|r| {
                    let mut r = r.borrow_mut();
                    if let Some(i) = r.iter().rposition(|e| *e == self.0) {
                        r.remove(i);
                    }
                });
            }
        }
        let entry = (self.key(), watch);
        RENDERING.with(|r| r.borrow_mut().push(entry));
        Scope(entry)
    }

    /// 当前场景状态版本号（任意资源、节点、灯光或着色模式变更都会递增）
    pub fn revision(&self) -> u64 {
        self.lock().revision
    }

    /// 登记一份网格数据并返回 [`MeshId`]
    pub fn add_mesh(&self, data: MeshData) -> MeshId {
        self.edit(|s| {
            let id = MeshId(s.alloc_id());
            s.meshes.insert(id, MeshRecord { data: Arc::new(data), version: 1, write_seq: 0, vertex_seq: 0, partial_writes: Vec::new(), bvh: None });
            s.touch();
            id
        })
    }

    /// 整体替换网格数据并触发 GPU 缓冲重建
    pub fn replace_mesh(&self, id: MeshId, data: MeshData) {
        self.edit(|s| {
            if let Some(rec) = s.meshes.get_mut(&id) {
                rec.data = Arc::new(data);
                rec.version += 1;
                rec.partial_writes.clear();
                rec.bvh = None;
                s.touch();
            }
        });
    }

    /// 移除网格（GPU 上的缓冲随后释放）；还挂着它的节点不再画出来
    pub fn remove_mesh(&self, id: MeshId) {
        self.edit(|s| {
            if s.meshes.remove(&id).is_some() {
                s.touch();
            }
        });
    }

    /// 高频局部更新动态网格的一段顶点（只把这一段写进 GPU 上的缓冲，不重建）
    pub fn update_mesh_vertices(&self, id: MeshId, first_vertex: usize, updated: &[Vertex3D]) {
        if updated.is_empty() {
            return;
        }
        self.edit(|s| {
            let Some(rec) = s.meshes.get_mut(&id) else { return };
            let end = first_vertex.saturating_add(updated.len());
            if end > rec.data.vertices.len() {
                return;
            }
            // 渲染、拾取手里还有这份数据时才复制一份，平时原地改
            let data = Arc::make_mut(&mut rec.data);
            data.vertices[first_vertex..end].copy_from_slice(updated);
            data.bounds = compute_bounds(&data.vertices);
            rec.bvh = None;
            rec.vertex_seq += 1;
            let mut bytes = Vec::with_capacity(updated.len() * Vertex3D::STRIDE as usize);
            for v in updated {
                v.write_bytes(&mut bytes);
            }
            rec.push_write(first_vertex, false, bytes);
            s.touch();
        });
    }

    /// 高频局部更新一段自定义顶点数据（[`MeshData::custom`]，比如每帧的仿真结果；只把这一段写进 GPU 上的缓冲）。
    /// 网格要先带着自定义数据登记（[`MeshData::with_custom`]）；超出顶点数时整段不写
    pub fn update_mesh_custom(&self, id: MeshId, first_vertex: usize, updated: &[[f32; 4]]) {
        if updated.is_empty() {
            return;
        }
        self.edit(|s| {
            let Some(rec) = s.meshes.get_mut(&id) else { return };
            let end = first_vertex.saturating_add(updated.len());
            if rec.data.custom.is_empty() || end > rec.data.vertices.len() {
                return;
            }
            let data = Arc::make_mut(&mut rec.data);
            if data.custom.len() < end {
                data.custom.resize(end, [0.0; 4]);
            }
            data.custom[first_vertex..end].copy_from_slice(updated);
            let mut bytes = Vec::with_capacity(updated.len() * 16);
            for f in updated.iter().flatten() {
                bytes.extend_from_slice(&f.to_ne_bytes());
            }
            rec.push_write(first_vertex, true, bytes);
            s.touch();
        });
    }

    /// 登记一张 2D 纹理并返回 [`TextureId`]（像素是共享的，不复制）
    pub fn add_texture(&self, data: TextureData) -> TextureId {
        self.edit(|s| {
            let id = TextureId(s.alloc_id());
            s.textures.insert(id, TextureRecord { source: TextureSource::Static(data), version: 1 });
            s.touch();
            id
        })
    }

    /// 登记一张由 Aureole 2D 界面驱动的 GPU 纹理并返回 [`TextureId`]：
    /// 绑到 [`Material3D::with_base_color_texture`] / [`Material3D::with_emissive_texture`] 就能贴在任意 3D 表面上，
    /// 配合 [`crate::Viewport3D::ui_surface`] 可以直接在 3D 表面上悬停、点击、拖滑块和滚动。
    pub fn add_ui_texture(&self, target: UiTextureTarget) -> TextureId {
        self.edit(|s| {
            let id = TextureId(s.alloc_id());
            s.textures.insert(id, TextureRecord { source: TextureSource::Ui(target), version: 1 });
            s.touch();
            id
        })
    }

    /// 移除纹理（GPU 上的纹理随后释放）；还用着它的材质退回默认白图
    pub fn remove_texture(&self, id: TextureId) {
        self.edit(|s| {
            if s.textures.remove(&id).is_some() {
                s.touch();
            }
        });
    }

    /// 登记一种物理材质并返回 [`MaterialId`]
    pub fn add_material3d(&self, mat: Material3D) -> MaterialId {
        self.edit(|s| {
            let id = MaterialId(s.alloc_id());
            s.materials.insert(id, MaterialRecord { mat, version: 1 });
            s.touch();
            id
        })
    }

    /// 原地修改既有材质参数（仅在实际变更时递增版本号）
    pub fn update_material3d(&self, id: MaterialId, f: impl FnOnce(&mut Material3D)) {
        self.edit(|s| {
            if let Some(rec) = s.materials.get_mut(&id) {
                let before = rec.mat.clone();
                f(&mut rec.mat);
                if rec.mat != before {
                    rec.version += 1;
                    s.touch();
                }
            }
        });
    }

    /// 移除材质；还用着它的节点改用场景默认材质。默认材质移除不了
    pub fn remove_material3d(&self, id: MaterialId) {
        self.edit(|s| {
            if id != s.default_mat && s.materials.remove(&id).is_some() {
                s.touch();
            }
        });
    }

    /// 登记一个自定义着色器（WGSL 写的 `surface` 函数，写法见 [`crate::shader`]），材质用 [`Material3D::with_shader`] 套上。
    /// 当场校验（不用等到画的时候），写错了返回出错的行和原因
    pub fn add_shader(&self, source: impl Into<String>) -> Result<ShaderId, ShaderError> {
        let source: String = source.into();
        crate::shader::validate(&source)?;
        Ok(self.edit(|s| {
            let id = ShaderId(s.alloc_id());
            s.shaders.insert(id, ShaderRecord { source: source.into(), version: 1, gpu_error: None });
            s.touch();
            id
        }))
    }

    /// 换掉自定义着色器的代码（边改边看）：校验不过时返回错误，原来的照常用
    pub fn replace_shader(&self, id: ShaderId, source: impl Into<String>) -> Result<(), ShaderError> {
        let source: String = source.into();
        crate::shader::validate(&source)?;
        self.edit(|s| {
            if let Some(rec) = s.shaders.get_mut(&id)
                && *rec.source != *source
            {
                rec.source = source.into();
                rec.version += 1;
                rec.gpu_error = None;
                s.touch();
            }
        });
        Ok(())
    }

    /// 移除自定义着色器；用着它的材质改回标准着色
    pub fn remove_shader(&self, id: ShaderId) {
        self.edit(|s| {
            if s.shaders.remove(&id).is_some() {
                s.touch();
            }
        });
    }

    /// 自定义着色器在显卡上编译失败的原因。登记时校验过的着色器极少这样（某些显卡后端翻译不了时）；
    /// 失败期间用它的材质按标准着色画
    pub fn shader_error(&self, id: ShaderId) -> Option<String> {
        self.lock().shaders.get(&id).and_then(|rec| rec.gpu_error.clone())
    }

    /// 渲染记下某个版本的着色器在显卡上编译失败（不算改场景，不叫重画）
    pub(crate) fn record_shader_error(&self, id: ShaderId, version: u64, message: String) {
        if let Some(rec) = self.lock().shaders.get_mut(&id)
            && rec.version == version
        {
            rec.gpu_error = Some(message);
        }
    }

    fn insert_node(&self, name: String, mesh: Option<MeshId>, mat: Option<MaterialId>, transform: Transform3D) -> NodeId {
        self.edit(|s| {
            let id = NodeId(s.alloc_id());
            s.nodes.insert(
                id,
                Node3D {
                    name,
                    parent: None,
                    transform,
                    mesh,
                    lods: Vec::new(),
                    mat,
                    visible: true,
                    cast_shadows: mesh.is_some(),
                    frustum_cull: true,
                    collidable: true,
                    instances: Arc::from([]),
                    skin: None,
                    morph_weights: Vec::new(),
                    lines: None,
                    points: None,
                    anchor: None,
                },
            );
            s.touch();
            id
        })
    }

    /// 登记一组线段并返回 [`LinesId`]（下标越界的线段去掉）
    pub fn add_lines(&self, lines: LineSet) -> LinesId {
        self.edit(|s| {
            let id = LinesId(s.alloc_id());
            s.lines.insert(id, ShapeRecord::new(lines.sanitized()));
            s.touch();
            id
        })
    }

    /// 整体替换线段（GPU 上的缓冲随后重传）
    pub fn replace_lines(&self, id: LinesId, lines: LineSet) {
        self.edit(|s| {
            if let Some(rec) = s.lines.get_mut(&id) {
                rec.replace(lines.sanitized());
                s.touch();
            }
        });
    }

    /// 移除线段集；还挂着它的线节点不再画
    pub fn remove_lines(&self, id: LinesId) {
        self.edit(|s| {
            if s.lines.remove(&id).is_some() {
                s.touch();
            }
        });
    }

    /// 登记一组点并返回 [`PointsId`]
    pub fn add_points(&self, points: PointSet) -> PointsId {
        self.edit(|s| {
            let id = PointsId(s.alloc_id());
            s.points.insert(id, ShapeRecord::new(points.sanitized()));
            s.touch();
            id
        })
    }

    /// 整体替换点集
    pub fn replace_points(&self, id: PointsId, points: PointSet) {
        self.edit(|s| {
            if let Some(rec) = s.points.get_mut(&id) {
                rec.replace(points.sanitized());
                s.touch();
            }
        });
    }

    /// 移除点集；还挂着它的点节点不再画
    pub fn remove_points(&self, id: PointsId) {
        self.edit(|s| {
            if s.points.remove(&id).is_some() {
                s.touch();
            }
        });
    }

    /// 添加一个画线的节点（线宽按屏幕像素，离多远都一样粗）
    pub fn add_line_node(&self, name: impl Into<String>, lines: LinesId, style: LineStyle, transform: Transform3D) -> NodeId {
        let id = self.insert_node(name.into(), None, None, transform);
        self.set_node_field(id, Some((lines, style)), |n| &mut n.lines);
        id
    }

    /// 添加一个画点的节点（点的大小按屏幕像素）
    pub fn add_point_node(&self, name: impl Into<String>, points: PointsId, style: PointStyle, transform: Transform3D) -> NodeId {
        let id = self.insert_node(name.into(), None, None, transform);
        self.set_node_field(id, Some((points, style)), |n| &mut n.points);
        id
    }

    /// 改线节点的样式
    pub fn set_line_style(&self, id: NodeId, style: LineStyle) {
        self.edit(|s| {
            if let Some((_, current)) = s.nodes.get_mut(&id).and_then(|n| n.lines.as_mut())
                && *current != style
            {
                *current = style;
                s.touch();
            }
        });
    }

    /// 改点节点的样式
    pub fn set_point_style(&self, id: NodeId, style: PointStyle) {
        self.edit(|s| {
            if let Some((_, current)) = s.nodes.get_mut(&id).and_then(|n| n.points.as_mut())
                && *current != style
            {
                *current = style;
                s.touch();
            }
        });
    }

    /// 添加一个带网格和材质的渲染节点
    pub fn add_mesh_node(&self, name: impl Into<String>, mesh: MeshId, mat: MaterialId, transform: Transform3D) -> NodeId {
        self.insert_node(name.into(), Some(mesh), Some(mat), transform)
    }

    /// 添加一个纯分组空节点（用于承载子节点层级变换）
    pub fn add_group_node(&self, name: impl Into<String>, transform: Transform3D) -> NodeId {
        self.insert_node(name.into(), None, None, transform)
    }

    /// 登记一套骨骼蒙皮绑定并返回 [`SkinId`]
    pub fn add_skin(&self, skin: Skin3D) -> SkinId {
        self.edit(|s| {
            let id = SkinId(s.alloc_id());
            s.skins.insert(id, skin);
            s.touch();
            id
        })
    }

    /// 改一个节点的一项：值变了才算修改
    fn set_node_field<T: PartialEq>(&self, id: NodeId, value: T, field: impl FnOnce(&mut Node3D) -> &mut T) {
        self.edit(|s| {
            if let Some(node) = s.nodes.get_mut(&id) {
                let slot = field(node);
                if *slot != value {
                    *slot = value;
                    s.touch();
                }
            }
        });
    }

    /// 为节点绑定或解除骨骼蒙皮
    pub fn set_node_skin(&self, id: NodeId, skin: Option<SkinId>) {
        self.set_node_field(id, skin, |n| &mut n.skin);
    }

    /// 更新节点的变形目标权重（渲染时按权重混合顶点并上传 GPU）
    pub fn set_morph_weights(&self, id: NodeId, weights: Vec<f32>) {
        self.set_node_field(id, weights, |n| &mut n.morph_weights);
    }

    /// 读取节点的当前局部变换
    pub fn node_transform(&self, id: NodeId) -> Option<Transform3D> {
        self.lock().nodes.get(&id).map(|n| n.transform)
    }

    /// 读取节点的当前 Morph Targets 权重
    pub fn node_morph_weights(&self, id: NodeId) -> Option<Vec<f32>> {
        self.lock().nodes.get(&id).map(|n| n.morph_weights.clone())
    }

    /// 读取节点名称
    pub fn node_name(&self, id: NodeId) -> Option<String> {
        self.lock().nodes.get(&id).map(|n| n.name.clone())
    }

    /// 读取节点的父级编号
    pub fn node_parent(&self, id: NodeId) -> Option<NodeId> {
        self.lock().nodes.get(&id).and_then(|n| n.parent)
    }

    /// 节点自己和所有祖先都可见时才算看得见（隐藏一个分组，下面的节点一起隐藏）
    pub fn is_node_visible(&self, id: NodeId) -> bool {
        let s = self.lock();
        let mut cur = Some(id);
        let mut depth = 0;
        while let Some(cid) = cur {
            let Some(node) = s.nodes.get(&cid) else { return false };
            if !node.visible {
                return false;
            }
            cur = node.parent;
            depth += 1;
            if depth > MAX_DEPTH {
                break;
            }
        }
        true
    }

    /// 读取节点在世界空间中的原点位置
    pub fn node_world_position(&self, id: NodeId) -> Option<Vec3> {
        let world = self.world_matrix(id)?;
        Some(world.transform_point3(Vec3::ZERO))
    }

    /// 切换节点所绑定的物理材质编号
    pub fn set_node_material3d(&self, id: NodeId, mat: Option<MaterialId>) {
        self.set_node_field(id, mat, |n| &mut n.mat);
    }

    /// 计算蒙皮网格节点在当前骨架姿态下的蒙皮矩阵调色板（`inv(mesh_world) * joint_world[i] * inverse_bind[i]`）
    pub fn compute_skin_palette(&self, mesh_node: NodeId, skin_id: SkinId) -> Vec<Mat4> {
        let s = self.lock();
        let mut worlds = WorldCache::new(&s.nodes);
        compute_skin_palette_inner(&mut worlds, &s.skins, mesh_node, skin_id)
    }

    /// 设置节点的父级（自动防止循环挂载）
    pub fn set_parent(&self, child: NodeId, parent: Option<NodeId>) {
        self.edit(|s| {
            if let Some(mut p) = parent {
                let mut depth = 0;
                while p != child {
                    match s.nodes.get(&p).and_then(|n| n.parent) {
                        Some(up) => p = up,
                        None => break,
                    }
                    depth += 1;
                    if depth > MAX_DEPTH {
                        return;
                    }
                }
                if p == child {
                    return;
                }
            }
            if let Some(node) = s.nodes.get_mut(&child)
                && node.parent != parent
            {
                node.parent = parent;
                // 锚点只对根节点有用：挂到别的节点下面以后平移就是相对父节点的
                if parent.is_some() {
                    node.anchor = None;
                }
                s.touch();
            }
        });
    }

    /// 更新节点局部变换（有锚点的根节点，锚点跟着新的平移走）
    pub fn set_transform(&self, id: NodeId, transform: Transform3D) {
        self.edit(|s| {
            let origin = s.origin;
            if let Some(node) = s.nodes.get_mut(&id)
                && node.transform != transform
            {
                node.transform = transform;
                if node.anchor.is_some() && node.parent.is_none() {
                    node.anchor = Some(origin + DVec3::from(transform.translation));
                }
                s.touch();
            }
        });
    }

    // ---- 大坐标：场景原点和锚点 ----

    /// 场景原点（双精度世界坐标）。场景里所有单精度的坐标（节点平移、相机、灯光、拾取结果）都是相对它的
    pub fn origin(&self) -> DVec3 {
        self.lock().origin
    }

    /// 把场景原点挪到 `origin`（比如工程的基点、相机附近）：离原点越近单精度越准，大坐标的模型靠近原点看就不抖。
    ///
    /// 有锚点的根节点按锚点精确重算平移；没锚点的根节点平移减去挪动量；点光、聚光的位置也减去挪动量。
    /// 看着这个场景的视口里的相机会自动跟着挪，画面不跳
    pub fn set_origin(&self, origin: DVec3) {
        self.edit(|s| {
            if s.origin == origin {
                return;
            }
            let shift = (origin - s.origin).as_vec3();
            s.origin = origin;
            for node in s.nodes.values_mut().filter(|n| n.parent.is_none()) {
                node.transform.translation = match node.anchor {
                    Some(anchor) => (anchor - origin).as_vec3(),
                    None => node.transform.translation - shift,
                };
            }
            for light in &mut s.point_lights {
                light.position -= shift;
            }
            for light in &mut s.spot_lights {
                light.position -= shift;
            }
            s.touch();
        });
    }

    /// 相机目标离场景原点超过 `distance` 时自动把原点挪到相机目标（`None` 关掉，默认关）。
    /// 在很大的世界里到处看时打开，画面在哪都不抖；注意没有锚点的根节点的平移会跟着变
    pub fn set_auto_origin(&self, distance: Option<f32>) {
        self.edit(|s| {
            let distance = distance.filter(|d| d.is_finite() && *d > 0.0);
            if s.auto_origin != distance {
                s.auto_origin = distance;
                s.touch();
            }
        });
    }

    /// 双精度世界坐标换成场景原点附近的单精度坐标
    pub fn to_local(&self, world: DVec3) -> Vec3 {
        (world - self.origin()).as_vec3()
    }

    /// 单精度坐标换回双精度世界坐标
    pub fn to_world(&self, local: Vec3) -> DVec3 {
        self.origin() + DVec3::from(local)
    }

    /// 用双精度世界坐标摆一个根节点：平移由锚点减去场景原点得出，挪原点时精确重算
    pub fn set_node_anchor(&self, id: NodeId, anchor: DVec3) {
        self.edit(|s| {
            let origin = s.origin;
            if let Some(node) = s.nodes.get_mut(&id) {
                node.anchor = Some(anchor);
                if node.parent.is_none() {
                    node.transform.translation = (anchor - origin).as_vec3();
                }
                s.touch();
            }
        });
    }

    /// 节点的锚点（没设过是 `None`）
    pub fn node_anchor(&self, id: NodeId) -> Option<DVec3> {
        self.lock().nodes.get(&id).and_then(|n| n.anchor)
    }

    /// 节点原点的双精度世界坐标（有锚点的根节点直接给锚点，不经过单精度）
    pub fn node_world_position_f64(&self, id: NodeId) -> Option<DVec3> {
        {
            let s = self.lock();
            let node = s.nodes.get(&id)?;
            if let (Some(anchor), None) = (node.anchor, node.parent) {
                return Some(anchor);
            }
        }
        let local = self.node_world_position(id)?;
        Some(self.origin() + DVec3::from(local))
    }

    /// 原点和自动挪原点的距离（渲染每帧看一眼）
    pub(crate) fn origin_settings(&self) -> (DVec3, Option<f32>) {
        let s = self.lock();
        (s.origin, s.auto_origin)
    }

    /// 切换节点可见性（隐藏分组时下面的节点一起隐藏）
    pub fn set_visible(&self, id: NodeId, visible: bool) {
        self.set_node_field(id, visible, |n| &mut n.visible);
    }

    /// 切换节点是否投射阴影
    pub fn set_cast_shadows(&self, id: NodeId, cast: bool) {
        self.set_node_field(id, cast, |n| &mut n.cast_shadows);
    }

    /// 配置节点的多级距离 LOD（渲染时按节点到相机的距离选用满足 `dist >= min_distance` 的最高一档）
    ///
    /// 传入空列表即可清除 LOD 并回退至主网格；列表会自动按 `min_distance` 升序排序。
    pub fn set_node_lods(&self, id: NodeId, mut lods: Vec<LodLevel>) {
        lods.sort_by(|a, b| a.min_distance.total_cmp(&b.min_distance));
        self.set_node_field(id, lods, |n| &mut n.lods);
    }

    /// 设置节点是否参与视锥体剔除（默认 `true`；超大天空罩、特殊变形体可设为 `false`）
    pub fn set_frustum_cull(&self, id: NodeId, enabled: bool) {
        self.set_node_field(id, enabled, |n| &mut n.frustum_cull);
    }

    /// 设置节点是否参与球体 / 胶囊体碰撞（默认 `true`；装饰性薄片或不挡漫游的节点可设为 `false`）
    pub fn set_collidable(&self, id: NodeId, collidable: bool) {
        self.set_node_field(id, collidable, |n| &mut n.collidable);
    }

    /// 设置节点的 GPU 实例化批次（非空时一次绘制调用画出全部实例）
    pub fn set_instances(&self, id: NodeId, instances: Vec<InstanceData>) {
        let instances: Arc<[InstanceData]> = instances.into();
        self.edit(|s| {
            if let Some(node) = s.nodes.get_mut(&id) {
                node.instances = instances;
                s.touch();
            }
        });
    }

    /// 移除节点；它的子节点挂到它原来的父节点上（世界位置可能跟着变）
    pub fn remove_node(&self, id: NodeId) {
        self.edit(|s| {
            if let Some(removed) = s.nodes.remove(&id) {
                for node in s.nodes.values_mut() {
                    if node.parent == Some(id) {
                        node.parent = removed.parent;
                    }
                }
                s.touch();
            }
        });
    }

    /// 修改环境光、背景与色调映射配置
    pub fn set_environment(&self, f: impl FnOnce(&mut Environment3D)) {
        self.edit(|s| {
            let before = s.environment.clone();
            f(&mut s.environment);
            let env = &s.environment;
            // 换了 HDR 图、背景或深浅：环境光要重建（以前只看有没有 HDR 图，换一张不重建）
            if before.hdr != env.hdr || before.dark_backdrop != env.dark_backdrop || before.backdrop != env.backdrop {
                s.env_version += 1;
            }
            if before != *env {
                s.touch();
            }
        });
    }

    /// 设置或关闭主方向光（太阳光 / 棚拍主灯）
    pub fn set_directional_light(&self, light: Option<DirectionalLight>) {
        self.edit(|s| {
            if s.directional_light != light {
                s.directional_light = light;
                s.touch();
            }
        });
    }

    /// 替换点光源列表
    pub fn set_point_lights(&self, lights: Vec<PointLight>) {
        self.edit(|s| {
            if s.point_lights != lights {
                s.point_lights = lights;
                s.touch();
            }
        });
    }

    /// 替换聚光灯列表
    pub fn set_spot_lights(&self, lights: Vec<SpotLight>) {
        self.edit(|s| {
            if s.spot_lights != lights {
                s.spot_lights = lights;
                s.touch();
            }
        });
    }

    /// 修改无限参考网格与接触阴影地面配置
    pub fn set_grid(&self, f: impl FnOnce(&mut GroundGrid)) {
        self.edit(|s| {
            let before = s.grid;
            f(&mut s.grid);
            if s.grid != before {
                s.touch();
            }
        });
    }

    /// 切换视口全局着色模式（PBR / MatCap / 线框叠加 / 法线 / 透视）
    pub fn set_shading_mode(&self, mode: ShadingMode) {
        self.edit(|s| {
            if s.shading != mode {
                s.shading = mode;
                s.touch();
            }
        });
    }

    /// 读取当前着色模式
    pub fn shading_mode(&self) -> ShadingMode {
        self.lock().shading
    }

    /// 注册自定义渲染通道（在几何通道后或色调映射后插入自己写的 `wgpu` 通道；编码时不锁着场景）
    pub fn add_custom_pass(&self, hook: impl CustomPassHook) {
        self.edit(|s| {
            s.custom_passes.push(Arc::new(Mutex::new(Box::new(hook))));
            s.touch();
        });
    }

    /// 计算节点在世界空间中的最终矩阵（累乘所有祖先变换）
    pub fn world_matrix(&self, id: NodeId) -> Option<Mat4> {
        let s = self.lock();
        WorldCache::new(&s.nodes).get(id).map(|(m, _)| m)
    }

    /// 计算整个场景全部可见网格的世界空间合并包围盒（适合传给 [`crate::OrbitCamera::focus_bounds`]）
    pub fn world_bounds(&self) -> Aabb {
        self.query().world_bounds()
    }

    /// 场景的查询快照（拾取、框选、碰撞、应用自己的空间查询都用它）：场景没改时直接给上一份；
    /// 改了时只锁一下抄出节点和网格的引用，包围盒层次结构在锁外面建（第一次建大网格的结构也不卡渲染）
    pub fn query(&self) -> Arc<SceneQuery> {
        let revision = self.revision();
        if let Some(view) = crate::lock(&self.shared.query).as_ref()
            && view.revision == revision
        {
            return Arc::clone(view);
        }
        // 1. 锁一下：抄出看得见的网格节点、线节点、点节点，它们的世界矩阵和数据引用
        let (revision, nodes, mut meshes, lines, points) = {
            let s = self.lock();
            let mut worlds = WorldCache::new(&s.nodes);
            let mut nodes = Vec::new();
            let mut meshes: HashMap<MeshId, PendingQueryMesh> = HashMap::new();
            let (mut lines, mut points) = (Vec::new(), Vec::new());
            for (&id, node) in &s.nodes {
                let Some((world, visible)) = worlds.get(id) else { continue };
                if !visible {
                    continue;
                }
                if let Some(rec) = node.lines.and_then(|(l, _)| s.lines.get(&l)) {
                    lines.push(QueryShape { node: id, world, data: Arc::clone(&rec.data) });
                }
                if let Some(rec) = node.points.and_then(|(p, _)| s.points.get(&p)) {
                    points.push(QueryShape { node: id, world, data: Arc::clone(&rec.data) });
                }
                let Some(mesh_id) = node.mesh else { continue };
                let Some(rec) = s.meshes.get(&mesh_id) else { continue };
                meshes.entry(mesh_id).or_insert_with(|| (rec.geometry_key(), Arc::clone(&rec.data), rec.bvh.clone()));
                nodes.push(QueryNode { id, world, mesh: mesh_id, instances: Arc::clone(&node.instances), collidable: node.collidable });
            }
            (s.revision, nodes, meshes, lines, points)
        };
        // 2. 锁外面建还没有的包围盒层次结构
        let mut built = Vec::new();
        for (&id, (key, data, bvh)) in &mut meshes {
            if bvh.is_none() {
                let fresh = Arc::new(MeshBvh::build(data));
                *bvh = Some(Arc::clone(&fresh));
                built.push((id, *key, fresh));
            }
        }
        // 3. 建好的放回场景（这期间网格没被换掉、顶点没被改过才放）
        if !built.is_empty() {
            let mut s = self.lock();
            for (id, key, bvh) in built {
                s.store_bvh(id, key, bvh);
            }
        }
        let meshes = meshes
            .into_iter()
            .filter_map(|(id, (_, data, bvh))| bvh.map(|bvh| (id, QueryMesh { data, bvh })))
            .collect();
        let view = Arc::new(SceneQuery { revision, nodes, meshes, lines, points });
        *crate::lock(&self.shared.query) = Some(Arc::clone(&view));
        view
    }

    /// 射线精确拾取（包围盒粗筛 + 网格的包围盒层次结构 + 三角形精确求交，支持父子层级与实例化）。
    /// 在查询快照上算，不锁着场景
    pub fn pick_ray(&self, ray: Ray) -> Option<PickHit> {
        self.query().pick_ray(ray)
    }

    /// 这个场景在 GPU 上占的资源：几个视口、多少网格和贴图、大约多少字节（几个视口共用的只算一份）
    pub fn gpu_usage(&self) -> crate::renderer::GpuUsage3D {
        crate::lock(&self.shared.gpu).usage()
    }

    /// 一个渲染器不再用 `gpu_id` 这块 GPU 上的共用资源：最后一个走了时过一会儿在后台放掉
    /// （这期间又有视口来——面板弹出成独立窗口、停回主窗口——就接着用，不重传）。
    ///
    /// 放的线程拉住场景的共用部分直到放完：GPU 资源总在它上面放掉，不会因为场景最后一个引用在线程退出时才释放
    /// （比如在界面的响应式运行时里），在线程局部存储销毁的时候去碰 GPU
    pub(crate) fn leave_gpu(&self, gpu_id: u64) {
        if !crate::lock(&self.shared.gpu).leave(gpu_id) {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let release = move || {
            std::thread::sleep(crate::renderer::RELEASE_GRACE + std::time::Duration::from_millis(50));
            crate::lock(&shared.gpu).collect();
        };
        if std::thread::Builder::new().name("aureole-3d-release".into()).spawn(release).is_err() {
            // 开不了线程：不留了，马上放
            crate::lock(&self.shared.gpu).release_idle();
        }
    }

    /// 矩形框选拾取（在场景快照上投影包围盒筛选，立即返回视口选框内所有可见节点与实例）
    pub fn pick_box(&self, camera: &Camera3D, viewport_size: [f32; 2], rect_min: [f32; 2], rect_max: [f32; 2]) -> Vec<PickItem> {
        self.query().pick_box(camera, viewport_size, rect_min, rect_max)
    }

    /// 查询网格当前缓存的包围盒层次结构的节点数（没建时建一次，供诊断与性能测试）
    pub fn mesh_bvh_node_count(&self, id: MeshId) -> usize {
        let (key, data, bvh) = {
            let s = self.lock();
            let Some(rec) = s.meshes.get(&id) else { return 0 };
            (rec.geometry_key(), Arc::clone(&rec.data), rec.bvh.clone())
        };
        if let Some(bvh) = bvh {
            return bvh.node_count();
        }
        let bvh = Arc::new(MeshBvh::build(&data));
        let count = bvh.node_count();
        self.lock().store_bvh(id, key, bvh);
        count
    }
}

/// 取快照时抄出来的网格：（几何的版本 [`MeshRecord::geometry_key`], 数据, 已经建好的包围盒层次结构）
type PendingQueryMesh = ((u64, u64), Arc<MeshData>, Option<Arc<MeshBvh>>);

/// 场景的查询快照（[`Scene3D::query`]）：某一个版本里看得见的网格节点（带世界矩阵）和它们用到的网格（带包围盒层次结构）。
///
/// 拾取、框选、碰撞都在它上面算，算的时候不锁着场景；场景没改时 [`Scene3D::query`] 直接给同一份。
/// 应用自己的空间查询（吸附、测量、碰撞）也可以拿它来做：节点和网格都是只读的引用，不复制数据。
pub struct SceneQuery {
    revision: u64,
    nodes: Vec<QueryNode>,
    meshes: HashMap<MeshId, QueryMesh>,
    lines: Vec<QueryShape<LineSet>>,
    points: Vec<QueryShape<PointSet>>,
}

/// 查询快照里的一个线节点或点节点
struct QueryShape<T> {
    node: NodeId,
    world: Mat4,
    data: Arc<T>,
}

/// 拾取到的线：哪个节点的第几段、线上离指针最近的点
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineHit {
    /// 线节点
    pub node: NodeId,
    /// 第几条线段（[`LineSet::segments`] 的下标）
    pub segment: usize,
    /// 线段上离指针射线最近的点（世界坐标）
    pub point: Vec3,
    /// 这个点离指针多少屏幕逻辑像素
    pub distance_px: f32,
}

/// 拾取到的点：哪个节点的第几个点
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointHit {
    /// 点节点
    pub node: NodeId,
    /// 第几个点（[`PointSet::positions`] 的下标）
    pub index: usize,
    /// 点的世界坐标
    pub point: Vec3,
    /// 离指针多少屏幕逻辑像素
    pub distance_px: f32,
}

/// 查询快照里的一个网格节点
pub struct QueryNode {
    id: NodeId,
    world: Mat4,
    mesh: MeshId,
    instances: Arc<[InstanceData]>,
    collidable: bool,
}

impl QueryNode {
    /// 节点编号
    pub fn id(&self) -> NodeId {
        self.id
    }

    /// 世界矩阵（父链已经乘好）
    pub fn world(&self) -> Mat4 {
        self.world
    }

    /// 用的网格
    pub fn mesh(&self) -> MeshId {
        self.mesh
    }

    /// 实例（空的是没有实例化：整个节点就是一份）；每个实例的矩阵是 `world * 实例变换`
    pub fn instances(&self) -> &[InstanceData] {
        &self.instances
    }

    /// 参不参与碰撞（[`Scene3D::set_collidable`]）
    pub fn is_collidable(&self) -> bool {
        self.collidable
    }
}

/// 查询快照里的一个网格：顶点数据和它的包围盒层次结构
pub struct QueryMesh {
    data: Arc<MeshData>,
    bvh: Arc<MeshBvh>,
}

impl QueryMesh {
    /// 网格数据（局部坐标）
    pub fn data(&self) -> &MeshData {
        &self.data
    }

    /// 包围盒层次结构（局部坐标）
    pub fn bvh(&self) -> &MeshBvh {
        &self.bvh
    }
}

impl SceneQuery {
    /// 这份快照对应的场景版本
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// 看得见的网格节点（隐藏的、挂在隐藏分组下的不在里面）
    pub fn nodes(&self) -> &[QueryNode] {
        &self.nodes
    }

    /// 节点用到的网格
    pub fn mesh(&self, id: MeshId) -> Option<&QueryMesh> {
        self.meshes.get(&id)
    }

    /// 节点表面上某个 UV 处的世界坐标（[`PickHit::uv`] 反过来）：贴在表面上的界面里的一点在三维里的位置，
    /// 纹理上标的点放回场景。UV 落在几个三角形上时取第一个；节点看不见、没有网格、是实例化的、UV 不在表面上时是 `None`
    pub fn point_at_uv(&self, node: NodeId, uv: Vec2) -> Option<Vec3> {
        let i = self.nodes.binary_search_by_key(&node, |n| n.id).ok()?;
        let node = &self.nodes[i];
        if !node.instances.is_empty() {
            return None;
        }
        let data = &self.meshes.get(&node.mesh)?.data;
        let vertex = |i: u32| data.vertices.get(i as usize);
        for tri in data.indices.as_chunks::<3>().0 {
            let (Some(a), Some(b), Some(c)) = (vertex(tri[0]), vertex(tri[1]), vertex(tri[2])) else { continue };
            let (ta, tb, tc) = (Vec2::from(a.uv), Vec2::from(b.uv), Vec2::from(c.uv));
            let (e0, e1, p) = (tb - ta, tc - ta, uv - ta);
            let det = e0.x * e1.y - e1.x * e0.y;
            if det.abs() < 1e-12 {
                continue;
            }
            // uv = ta + s·e0 + t·e1：s、t 和 1 − s − t 都不小于零时在这个三角形里
            let s = (p.x * e1.y - e1.x * p.y) / det;
            let t = (e0.x * p.y - p.x * e0.y) / det;
            const EDGE: f32 = -1e-5;
            if s >= EDGE && t >= EDGE && 1.0 - s - t >= EDGE {
                let local = Vec3::from(a.position) * (1.0 - s - t) + Vec3::from(b.position) * s + Vec3::from(c.position) * t;
                return Some(node.world.transform_point3(local));
            }
        }
        None
    }

    /// 所有看得见的网格的世界空间合并包围盒
    pub fn world_bounds(&self) -> Aabb {
        let mut total = Aabb::EMPTY;
        for node in &self.nodes {
            let Some(mesh) = self.meshes.get(&node.mesh) else { continue };
            if node.instances.is_empty() {
                total = total.union(mesh.data.bounds.transform(node.world));
            } else {
                for inst in node.instances.iter() {
                    total = total.union(mesh.data.bounds.transform(node.world * inst.transform.to_mat4()));
                }
            }
        }
        total
    }

    /// 射线精确拾取：最近的三角形（包围盒粗筛，再在网格的包围盒层次结构里找三角形）
    pub fn pick_ray(&self, ray: Ray) -> Option<PickHit> {
        let mut best: Option<PickHit> = None;
        for node in &self.nodes {
            let Some(mesh) = self.meshes.get(&node.mesh) else { continue };
            let mut test_instance = |m: Mat4, inst_idx: Option<usize>| {
                let world_aabb = mesh.data.bounds.transform(m);
                let Some(aabb_t) = ray.intersect_aabb(world_aabb) else { return };
                if best.is_some_and(|b| aabb_t >= b.distance) {
                    return;
                }
                let Some(inv) = m.inverse() else { return };
                let local_origin = inv.transform_point3(ray.origin);
                let local_dir = inv.transform_vector3(ray.direction);
                let dir_len = local_dir.length();
                if dir_len <= 1e-8 {
                    return;
                }
                let local_ray = Ray { origin: local_origin, direction: local_dir / dir_len };
                let max_local_t = best.map_or(f32::INFINITY, |b| b.distance * dir_len);
                if let Some(hit) = mesh.bvh.intersect(&mesh.data, local_ray, max_local_t) {
                    let world_point = m.transform_point3(local_ray.at(hit.t));
                    let world_dist = (world_point - ray.origin).length();
                    if best.is_none_or(|b| world_dist < b.distance) {
                        let world_n = m.normal_matrix_mat4().transform_vector3(hit.normal).normalize_or_zero();
                        best = Some(PickHit {
                            node: node.id,
                            instance: inst_idx,
                            distance: world_dist,
                            point: world_point,
                            normal: world_n,
                            uv: hit.uv,
                            triangle: hit.triangle,
                        });
                    }
                }
            };
            if node.instances.is_empty() {
                test_instance(node.world, None);
            } else {
                for (i, inst) in node.instances.iter().enumerate() {
                    test_instance(node.world * inst.transform.to_mat4(), Some(i));
                }
            }
        }
        best
    }

    /// 拾取线：指针（视口里的逻辑坐标）周围 `tolerance_px` 像素内最近的线段；一样近时取离相机近的。
    /// 不管有没有被物体挡住（吸附到被挡住的边也常用）；只要看得见的，配合 [`Self::pick_ray`] 比一下距离
    pub fn pick_line(&self, camera: &Camera3D, viewport_size: [f32; 2], pointer: Vec2, tolerance_px: f32) -> Option<LineHit> {
        let ray = camera.screen_to_ray(pointer, viewport_size);
        let mut best: Option<(LineHit, f32)> = None;
        for shape in &self.lines {
            let set = &*shape.data;
            for (i, seg) in set.segments.iter().enumerate() {
                let a = shape.world.transform_point3(set.positions[seg[0] as usize]);
                let b = shape.world.transform_point3(set.positions[seg[1] as usize]);
                let point = closest_point_on_segment_to_ray(ray, a, b);
                let Some(screen) = camera.world_to_screen(point, viewport_size) else { continue };
                let distance_px = (screen - pointer).length();
                if distance_px > tolerance_px {
                    continue;
                }
                let depth = (point - camera.position).length();
                let closer = best.is_none_or(|(b, d)| distance_px < b.distance_px - 0.5 || (distance_px <= b.distance_px + 0.5 && depth < d));
                if closer {
                    best = Some((LineHit { node: shape.node, segment: i, point, distance_px }, depth));
                }
            }
        }
        best.map(|(hit, _)| hit)
    }

    /// 拾取点：指针周围 `tolerance_px` 像素内最近的点；一样近时取离相机近的。不管有没有被物体挡住
    pub fn pick_point(&self, camera: &Camera3D, viewport_size: [f32; 2], pointer: Vec2, tolerance_px: f32) -> Option<PointHit> {
        let mut best: Option<(PointHit, f32)> = None;
        for shape in &self.points {
            for (i, &p) in shape.data.positions.iter().enumerate() {
                let point = shape.world.transform_point3(p);
                let Some(screen) = camera.world_to_screen(point, viewport_size) else { continue };
                let distance_px = (screen - pointer).length();
                if distance_px > tolerance_px {
                    continue;
                }
                let depth = (point - camera.position).length();
                let closer = best.is_none_or(|(b, d)| distance_px < b.distance_px - 0.5 || (distance_px <= b.distance_px + 0.5 && depth < d));
                if closer {
                    best = Some((PointHit { node: shape.node, index: i, point, distance_px }, depth));
                }
            }
        }
        best.map(|(hit, _)| hit)
    }

    /// 矩形框选：投影包围盒，返回和选框相交的节点与实例
    pub fn pick_box(&self, camera: &Camera3D, viewport_size: [f32; 2], rect_min: [f32; 2], rect_max: [f32; 2]) -> Vec<PickItem> {
        pick_box_cpu(self, camera, viewport_size, rect_min, rect_max)
    }
}

/// 线段 `[a, b]` 上离射线最近的点（两条直线的公垂线落在线段上的那一端；平行时取离射线起点近的端点）
fn closest_point_on_segment_to_ray(ray: Ray, a: Vec3, b: Vec3) -> Vec3 {
    let d = b - a;
    let r = ray.direction;
    let w = a - ray.origin;
    let (dd, dr, rr) = (d.dot(d), d.dot(r), r.dot(r));
    let denom = dd * rr - dr * dr;
    if dd <= 1e-12 {
        return a;
    }
    let t = if denom.abs() <= 1e-9 * dd * rr {
        // 平行：端点里离射线近的
        if (a - ray.origin).cross(r).length_squared() <= (b - ray.origin).cross(r).length_squared() { 0.0 } else { 1.0 }
    } else {
        ((dr * r.dot(w) - rr * d.dot(w)) / denom).clamp(0.0, 1.0)
    };
    a + d * t
}

/// 父子层级最多这么深：再深当成断开（`set_parent` 已经不让挂成环，这里再兜一层底，防止循环卡死）。
/// 装配体嵌套几十层很常见，上限留得很宽
const MAX_DEPTH: usize = 1024;

/// 一次算好的世界矩阵和实际可见性（自己和祖先都可见）：每个节点只沿父链算一次
pub(crate) struct WorldCache<'a> {
    nodes: &'a BTreeMap<NodeId, Node3D>,
    memo: HashMap<NodeId, (Mat4, bool)>,
}

impl<'a> WorldCache<'a> {
    pub(crate) fn new(nodes: &'a BTreeMap<NodeId, Node3D>) -> Self {
        Self { nodes, memo: HashMap::with_capacity(nodes.len()) }
    }

    /// 节点的世界矩阵和实际可见性；节点不存在时为 `None`
    pub(crate) fn get(&mut self, id: NodeId) -> Option<(Mat4, bool)> {
        if let Some(&hit) = self.memo.get(&id) {
            return Some(hit);
        }
        // 往上找到第一个算过的祖先（或根），再从上往下算回来
        let mut chain = Vec::new();
        let mut cur = Some(id);
        let mut base = (Mat4::IDENTITY, true);
        while let Some(cid) = cur {
            if let Some(&known) = self.memo.get(&cid) {
                base = known;
                break;
            }
            let node = self.nodes.get(&cid)?;
            chain.push(cid);
            cur = node.parent;
            if chain.len() > MAX_DEPTH {
                break;
            }
        }
        let mut acc = base;
        for cid in chain.into_iter().rev() {
            let node = &self.nodes[&cid];
            acc = (acc.0 * node.transform.to_mat4(), acc.1 && node.visible);
            self.memo.insert(cid, acc);
        }
        Some(acc)
    }
}

pub(crate) fn compute_skin_palette_inner(
    worlds: &mut WorldCache<'_>,
    skins: &BTreeMap<SkinId, Skin3D>,
    mesh_node: NodeId,
    skin_id: SkinId,
) -> Vec<Mat4> {
    let Some(skin) = skins.get(&skin_id) else {
        return Vec::new();
    };
    let inv_mesh = worlds.get(mesh_node).and_then(|(m, _)| m.inverse()).unwrap_or(Mat4::IDENTITY);
    skin.joints
        .iter()
        .enumerate()
        .map(|(i, &joint_id)| {
            let joint_world = worlds.get(joint_id).map_or(Mat4::IDENTITY, |(m, _)| m);
            let ibm = skin.inverse_bind_matrices.get(i).copied().unwrap_or(Mat4::IDENTITY);
            inv_mesh * joint_world * ibm
        })
        .collect()
}
