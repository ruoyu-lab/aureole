//! 无头响应式 3D 场景图（第 3 层核心状态）：
//! 统一管理网格/材质/贴图资源、父子层级变换、GPU 实例化批次、动态网格局部更新队列、
//! 灯光/环境配置、自定义渲染通道扩展钩子（[`CustomPassHook`]）与精确射线拾取（[`PickHit`]）。
//!
//! 按职责拆分为：
//! - `mod.rs`：核心场景状态、批量修改闸门、全局设置（原点/剖切/选中/灯光/环境）与查询入口；
//! - `resources.rs`：网格、纹理、材质、自定义着色器、线点集与蒙皮的登记和更新；
//! - `nodes.rs`：场景节点增删、父子层级、变换与节点属性设置；
//! - `types.rs`：公开句柄/节点/剖切/轮廓类型；
//! - `query.rs`：只读查询快照与层级矩阵缓存；
//! - `tests.rs`：单元测试。

mod instances;
mod nodes;
mod point;
pub use point::ScenePoint;
mod query;
mod query_index;
mod spatial;
#[cfg(any(feature = "editing", feature = "simulation"))]
mod snapshot;
mod resources;
#[cfg(feature = "editing")]
pub(crate) use resources::MeshStream;
#[cfg(feature = "editing")]
mod surface_view;
mod types;
mod versions;
mod view;
mod streaming_ops;
pub(crate) mod visibility;
pub use view::{ViewClipping, ViewOptions3D};
pub use versions::SceneVersions;
pub(crate) use versions::Change;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use aureole::gpu::GpuSurfaceHandle;

use crate::camera::Camera3D;
use crate::extend::CustomPassHook;
#[cfg(feature = "editing")]
use crate::editing::{EditCageStyle, ElementMode, ElementSelection};
#[cfg(feature = "editing")]
use crate::history::{HistoryState, SceneOp};
use crate::light::{DirectionalLight, Environment3D, GroundGrid, PointLight, SpotLight};
#[cfg(feature = "editing")]
use crate::lines::{LineStyle, PointStyle};
use crate::lines::{LineSet, PointSet};
use crate::math::{Aabb, DVec3, Mat4, Ray, Vec3};
use crate::pbr::{Material3D, ShadingMode};
use crate::picking::{MeshBvh, PickItem};
use crate::renderer::SharedGpu;
use crate::streaming::{
    CompletedStreamLoad, LoadJob, MIN_DEGRADED_TEX_SIDE, MemoryStats3D, StreamingState, downsample_texture_levels, estimate_texture_total_bytes,
    mesh_cpu_bytes,
};

mod transforms;
pub use transforms::InstanceTransforms;
pub use instances::InstanceError;
pub(crate) use instances::InstanceBatchRecord;
pub use query::{LineHit, PointHit, QueryInstanceBatch, QueryMesh, QueryNode, SceneQuery};
pub(crate) use query::{WorldCache, compute_skin_palette_inner};
use query::{PendingQueryMesh, QueryShape};
pub(crate) use resources::{MaterialRecord, MeshRecord, ShaderRecord, ShapeRecord, TextureRecord, TextureSource};
pub use types::{
    ClipBox, ClipPlane, InstanceBatch3D, InstanceData, InstancesId, LinesId, LodLevel, MAX_CLIP_PLANES, MaterialId, MeshId, Node3D, NodeId,
    OccludedOutline, PickHit, PointsId, SelectionStyle, ShaderId, Skin3D, SkinId, TextureId,
};
pub(crate) use types::{INSTANCE_BATCH_ID_BIT, MAX_GPU_CLIP_PLANES, ResolvedClipPlane, VertexRangeWrite};

/// 自定义通道：渲染时拿一份引用到锁外面去调，编码通道时不锁着场景
pub(crate) type SharedPass = Arc<Mutex<Box<dyn CustomPassHook>>>;

pub(crate) struct SceneInner {
    pub(crate) next_id: u32,
    pub(crate) next_res_version: u64,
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
    /// 独立实例批次对象表（[`Scene3D::add_instances`]）
    pub(crate) instance_batches: BTreeMap<InstancesId, InstanceBatchRecord>,
    /// 节点变换增量修改序号与最近修改过的节点编号（供 GPU 实例缓冲增量上传）
    pub(crate) node_transform_seq: u64,
    pub(crate) dirty_bindings: std::collections::VecDeque<(u64, NodeId)>,
    pub(crate) dirty_morphs: std::collections::VecDeque<(u64, NodeId)>,
    pub(crate) dirty_node_transforms: std::collections::VecDeque<(u64, NodeId)>,
    pub(crate) children: Option<HashMap<NodeId, Vec<NodeId>>>,
    pub(crate) versions: SceneVersions,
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
    /// 场景剖切平面列表（最多 [`MAX_CLIP_PLANES`] 个）
    pub(crate) clip_planes: Vec<ClipPlane>,
    /// 场景剖切盒（可选）
    pub(crate) clip_box: Option<ClipBox>,
    /// 当前选中的节点列表（保持设置顺序、已去重）
    pub(crate) selection: Vec<NodeId>,
    /// 当前悬停的节点（可选）
    pub(crate) hover: Option<NodeId>,
    /// 选中与悬停轮廓样式
    pub(crate) selection_style: SelectionStyle,
    /// 可选撤销/重做历史状态（关闭时为 `None`，改动路径仅做一次空分支判断）
    #[cfg(feature = "editing")]
    pub(crate) history: Option<Box<HistoryState>>,
    /// 各节点的子元素选区（点/边/面），默认空图不占内存
    #[cfg(feature = "editing")]
    pub(crate) element_selections: BTreeMap<NodeId, ElementSelection>,
    /// 当前进入子元素编辑模式的单个节点（`None` 时零绘制开销）
    #[cfg(feature = "editing")]
    pub(crate) edit_target: Option<NodeId>,
    /// 当前子元素编辑模式
    #[cfg(feature = "editing")]
    pub(crate) edit_mode: ElementMode,
    /// 编辑笼子外观样式
    #[cfg(feature = "editing")]
    pub(crate) edit_cage_style: EditCageStyle,
    #[cfg(feature = "editing")]
    pub(crate) edit_candidate: Option<crate::editing::ElementHitKind>,
    /// 瞬态辅助叠加线段（吸附标记、测量线等，不进节点表与撤销历史，空时零开销）
    #[cfg(feature = "editing")]
    pub(crate) overlay_lines: BTreeMap<u32, (u64, Arc<LineSet>, LineStyle)>,
    /// 瞬态辅助叠加点集（吸附标记点、测量端点等，不进节点表与撤销历史，空时零开销）
    #[cfg(feature = "editing")]
    pub(crate) overlay_points: BTreeMap<u32, (u64, Arc<PointSet>, PointStyle)>,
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

    pub(crate) fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub(crate) fn next_version(&mut self) -> u64 {
        let v = self.next_res_version;
        self.next_res_version += 1;
        v
    }

    #[cfg(feature = "editing")]
    #[cold]
    #[inline(never)]
    pub(crate) fn push_history(&mut self, label: &'static str, op: SceneOp) {
        if let Some(h) = self.history.as_mut() {
            h.push(label, op);
        }
    }

    /// 历史启用时移除节点并记录被重挂父级的子节点与原选区（置于冷路径，避免影响无历史循环）
    #[cfg(feature = "editing")]
    #[cold]
    #[inline(never)]
    pub(crate) fn finish_remove_node_with_history(&mut self, id: NodeId, removed: Node3D) {
        let mut reparented_children = Vec::new();
        let before_selection = self.selection.clone();
        let before_element_selection = self.element_selections.remove(&id);
        if self.edit_target == Some(id) {
            self.edit_target = None;
            self.edit_mode = ElementMode::Object;
        }
        for (&cid, node) in self.nodes.iter_mut() {
            if node.parent == Some(id) {
                node.parent = removed.parent;
                reparented_children.push(cid);
            }
        }
        self.selection.retain(|&sel| sel != id);
        if self.hover == Some(id) {
            self.hover = None;
        }
        self.push_history(
            "移除节点",
            SceneOp::RemoveNode {
                id,
                node: Box::new(removed),
                reparented_children,
                before_selection,
                before_element_selection,
            },
        );
    }
}

/// 场景之外、和渲染一起用的东西：看着这个场景的视口、批量修改的闸门、几个视口共用的 GPU 资源、查询快照
pub(crate) struct SceneShared {
    #[cfg(feature = "editing")]
    surface_view: Option<surface_view::SurfaceView>,
    /// 各视口按本地显示设置和上一次观察到的版本决定是否重画。
    watchers: Mutex<Vec<view::Watcher>>,
    /// 批量修改时拿着它：渲染取场景快照也要先拿它，所以拿不到一半改好的场景
    pub(crate) gate: Mutex<()>,
    /// 同一块 GPU 上几个视口共用的网格、贴图
    pub(crate) gpu: Mutex<SharedGpu>,
    /// 拾取、碰撞用的快照（按场景版本缓存）
    pub(crate) query: Mutex<Option<Arc<SceneQuery>>>,
    /// 流式加载、显存预算与每帧上传限流状态
    pub(crate) streaming: Arc<Mutex<StreamingState>>,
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
    pub(crate) view_state: Arc<Mutex<view::ViewState>>,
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
                next_res_version: 2,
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
                instance_batches: BTreeMap::new(),
                node_transform_seq: 0,
                dirty_node_transforms: Default::default(),
                dirty_bindings: Default::default(),
                dirty_morphs: Default::default(),
                children: None,
                versions: SceneVersions::default(),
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
                clip_planes: Vec::new(),
                clip_box: None,
                selection: Vec::new(),
                hover: None,
                selection_style: SelectionStyle::default(),
                #[cfg(feature = "editing")]
                history: None,
                #[cfg(feature = "editing")]
                element_selections: BTreeMap::new(),
                #[cfg(feature = "editing")]
                edit_target: None,
                #[cfg(feature = "editing")]
                edit_mode: ElementMode::Object,
                #[cfg(feature = "editing")]
                edit_cage_style: EditCageStyle::default(),
                #[cfg(feature = "editing")]
                edit_candidate: None,
                #[cfg(feature = "editing")]
                overlay_lines: BTreeMap::new(),
                #[cfg(feature = "editing")]
                overlay_points: BTreeMap::new(),
            })),
            view_state: Default::default(),
            shared: Arc::new(SceneShared {
                #[cfg(feature = "editing")]
                surface_view: None,
                watchers: Mutex::new(Vec::new()),
                gate: Mutex::new(()),
                gpu: Mutex::new(SharedGpu::default()),
                query: Mutex::new(None),
                streaming: Arc::new(Mutex::new(StreamingState::default())),
            }),
        }
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, SceneInner> {
        #[cfg(feature = "editing")]
        if let Some(view) = &self.shared.surface_view {
            view.refresh(self);
        }
        crate::lock(&self.inner)
    }

    pub(crate) fn key(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    /// 改场景：只锁这一下；版本变了就叫看着它的视口重画
    #[inline]
    pub(super) fn edit<R>(&self, f: impl FnOnce(&mut SceneInner) -> R) -> R {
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

    #[cfg(any(feature = "editing", feature = "simulation"))]
    pub(crate) fn edit_scene<R>(&self, f: impl FnOnce(&mut SceneInner) -> R) -> R {
        self.edit(f)
    }

    fn notify(&self) {
        let key = self.key();
        if BATCHING.with(|b| b.borrow().contains(&key)) {
            return;
        }
        let versions = crate::lock(&self.inner).versions;
        let targets: Vec<_> = crate::lock(&self.shared.watchers).iter_mut()
            .filter_map(|watcher| {
                (watcher.changed(versions) && !Self::is_rendering(watcher.token)).then(|| watcher.handle.clone())
            })
            .collect();
        for handle in targets {
            handle.request_redraw();
        }
    }

    /// 几处修改一起生效：`f` 里的修改做完之前，渲染拿不到这个场景（不会画出改了一半的样子），结束后视口只重画一次。
    /// 可以嵌套；别在 `f` 里等渲染线程。
    pub fn batch<R>(&self, f: impl FnOnce() -> R) -> R {
        let key = self.key();
        if BATCHING.with(|b| b.borrow().contains(&key)) {
            return f();
        }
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
        // 批量内可能仅改了另一个视图的局部设置，由各观察者判断是否重画。
        self.notify();
        result
    }

    /// 登记视口，相关数据变化时请求重画。返回的登记号交给 [`Self::unwatch`]
    pub(crate) fn watch(&self, handle: GpuSurfaceHandle) -> u64 {
        let token = NEXT_WATCH.fetch_add(1, Ordering::Relaxed);
        self.add_watcher(token, handle);
        token
    }

    fn add_watcher(&self, token: u64, handle: GpuSurfaceHandle) {
        #[cfg(feature = "editing")]
        if let Some(view) = &self.shared.surface_view {
            view.source.add_watcher(token, handle.clone());
        }
        crate::lock(&self.shared.streaming).visibility.register(token);
        let watcher = view::Watcher::new(self, token, handle);
        crate::lock(&self.shared.watchers).push(watcher);
    }

    pub(crate) fn unwatch(&self, token: u64) {
        #[cfg(feature = "editing")]
        if let Some(view) = &self.shared.surface_view {
            view.source.unwatch(token);
        }
        crate::lock(&self.shared.watchers).retain(|w| w.token != token);
        crate::lock(&self.shared.streaming).visibility.remove(token);
    }

    /// 登记号在所有场景中唯一。共享相机和工具在当前线程绘制期间只需唤醒其他视口。
    pub(crate) fn is_rendering(token: u64) -> bool {
        RENDERING.with(|r| r.borrow().iter().any(|&(_, current)| current == Some(token)))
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
        self.lock().revision + crate::lock(&self.view_state).revision
    }

    // ---- 大坐标：场景原点 ----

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
            #[cfg(feature = "editing")]
            let before_snap = if s.history.is_some() {
                Some((
                    s.origin,
                    s.nodes.iter().filter(|(_, n)| n.parent.is_none()).map(|(&id, n)| (id, n.transform.translation)).collect::<Vec<_>>(),
                    s.point_lights.iter().map(|l| l.position).collect::<Vec<_>>(),
                    s.spot_lights.iter().map(|l| l.position).collect::<Vec<_>>(),
                    s.clip_planes.clone(),
                    s.clip_box,
                ))
            } else {
                None
            };
            let shift = (origin - s.origin).as_vec3();
            s.origin = origin;
            for node in s.nodes.values_mut().filter(|n| n.parent.is_none()) {
                node.transform.translation = match node.anchor {
                    Some(anchor) => (anchor - origin).as_vec3(),
                    None => node.transform.translation - shift,
                };
            }
            for rec in s.instance_batches.values_mut() {
                rec.batch.transforms.shift(shift);
            }
            for light in &mut s.point_lights {
                light.position -= shift;
            }
            for light in &mut s.spot_lights {
                light.position -= shift;
            }
            for plane in &mut s.clip_planes {
                plane.distance -= plane.normal.dot(shift);
            }
            if let Some(clip_box) = &mut s.clip_box {
                clip_box.transform.translation -= shift;
            }
            #[cfg(feature = "editing")]
            if let Some((before_origin, before_nodes, before_points, before_spots, before_clips, before_box)) = before_snap {
                let after_nodes = s.nodes.iter().filter(|(_, n)| n.parent.is_none()).map(|(&id, n)| (id, n.transform.translation)).collect();
                let after_points = s.point_lights.iter().map(|l| l.position).collect();
                let after_spots = s.spot_lights.iter().map(|l| l.position).collect();
                let after_clips = s.clip_planes.clone();
                let after_box = s.clip_box;
                s.push_history(
                    "移动场景原点",
                    SceneOp::SetOrigin {
                        before_origin,
                        after_origin: origin,
                        before_nodes,
                        after_nodes,
                        before_points,
                        after_points,
                        before_spots,
                        after_spots,
                        before_clips,
                        after_clips,
                        before_box,
                        after_box,
                    },
                );
            }
            s.touch(Change::All);
        });
    }

    /// 相机目标离场景原点超过 `distance` 时自动把原点挪到相机目标（`None` 关掉，默认关）。
    /// 在很大的世界里到处看时打开，画面在哪都不抖；注意没有锚点的根节点的平移会跟着变
    pub fn set_auto_origin(&self, distance: Option<f32>) {
        self.edit(|s| {
            let distance = distance.filter(|d| d.is_finite() && *d > 0.0);
            if s.auto_origin != distance {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = s.auto_origin;
                    s.auto_origin = distance;
                    s.push_history("设置自动原点", SceneOp::SetAutoOrigin { before, after: distance });
                    s.touch(Change::Environment);
                    return;
                }
                s.auto_origin = distance;
                s.touch(Change::Environment);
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

    /// 原点和自动挪原点的距离（渲染每帧看一眼）
    pub(crate) fn origin_settings(&self) -> (DVec3, Option<f32>) {
        let s = self.lock();
        (s.origin, s.auto_origin)
    }

    // ---- 剖切与选中轮廓 ----

    /// 设置场景剖切平面列表（最多 6 个；超出部分会被截断并记录警告）。
    ///
    /// 每个平面按方程 `normal · p = distance` 保留 `normal · p < distance` 的一侧（坐标相对场景原点）。
    /// 传入空切片可关闭剖切平面。
    pub fn set_clip_planes(&self, planes: &[ClipPlane]) {
        let clamped = if planes.len() > MAX_CLIP_PLANES {
            tracing::warn!(
                "场景剖切平面数量（{}）超过上限 {}，已截断保留前 {} 个",
                planes.len(),
                MAX_CLIP_PLANES,
                MAX_CLIP_PLANES
            );
            &planes[..MAX_CLIP_PLANES]
        } else {
            planes
        };
        self.edit(|s| {
            if s.clip_planes != clamped {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = s.clip_planes.clone();
                    s.clip_planes.clear();
                    s.clip_planes.extend_from_slice(clamped);
                    let after = s.clip_planes.clone();
                    s.push_history("修改剖切面", SceneOp::SetClipPlanes { before, after });
                    s.touch(Change::Clipping);
                    return;
                }
                s.clip_planes.clear();
                s.clip_planes.extend_from_slice(clamped);
                s.touch(Change::Clipping);
            }
        });
    }

    /// 读取当前场景的剖切平面列表
    pub fn clip_planes(&self) -> Vec<ClipPlane> {
        self.lock().clip_planes.clone()
    }

    /// 设置或清除场景剖切盒（保留盒子内部，坐标相对场景原点）
    pub fn set_clip_box(&self, clip_box: Option<ClipBox>) {
        self.edit(|s| {
            if s.clip_box != clip_box {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = s.clip_box;
                    s.clip_box = clip_box;
                    s.push_history("修改剖切盒", SceneOp::SetClipBox { before, after: clip_box });
                    s.touch(Change::Clipping);
                    return;
                }
                s.clip_box = clip_box;
                s.touch(Change::Clipping);
            }
        });
    }

    /// 读取当前场景的剖切盒
    pub fn clip_box(&self) -> Option<ClipBox> {
        self.lock().clip_box
    }

    /// 设置选中的节点列表（去重并保持顺序）；选中父节点时它的整个子树会一起描边。
    /// 传入空切片清空选中
    pub fn set_selection(&self, nodes: &[NodeId]) {
        let mut dedup = Vec::with_capacity(nodes.len());
        for &id in nodes {
            if !dedup.contains(&id) {
                dedup.push(id);
            }
        }
        self.edit(|s| {
            if s.selection != dedup {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = std::mem::replace(&mut s.selection, dedup);
                    let after = s.selection.clone();
                    s.push_history("选择节点", SceneOp::SetSelection { before, after });
                    s.touch(Change::Selection);
                    return;
                }
                s.selection = dedup;
                s.touch(Change::Selection);
            }
        });
    }

    /// 读取当前选中的节点列表
    pub fn selection(&self) -> Vec<NodeId> {
        self.lock().selection.clone()
    }

    /// 设置鼠标悬停的节点（`None` 清除悬停；悬停父节点时子树一起描边，已选中节点优先用选中色）
    pub fn set_hover(&self, node: Option<NodeId>) {
        self.edit(|s| {
            if s.hover != node {
                s.hover = node;
                s.touch(Change::Selection);
            }
        });
    }

    /// 读取当前悬停的节点
    pub fn hover(&self) -> Option<NodeId> {
        self.lock().hover
    }

    /// 设置选中与悬停轮廓的外观样式
    pub fn set_selection_style(&self, style: SelectionStyle) {
        self.edit(|s| {
            if s.selection_style != style {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = s.selection_style;
                    s.selection_style = style;
                    s.push_history("修改选中样式", SceneOp::SetSelectionStyle { before, after: style });
                    s.touch(Change::Selection);
                    return;
                }
                s.selection_style = style;
                s.touch(Change::Selection);
            }
        });
    }

    /// 读取当前选中与悬停轮廓的外观样式
    pub fn selection_style(&self) -> SelectionStyle {
        self.lock().selection_style
    }

    // ---- 灯光、环境与着色 ----

    /// 修改环境光、背景与色调映射配置
    pub fn set_environment(&self, f: impl FnOnce(&mut Environment3D)) {
        self.edit(|s| {
            let before = s.environment.clone();
            f(&mut s.environment);
            let env = &s.environment;
            // 换了 HDR 图、背景或深浅：环境光要重建（以前只看有没有 HDR 图，换一张不重建）
            let rebuild_env = before.hdr != env.hdr || before.dark_backdrop != env.dark_backdrop || before.backdrop != env.backdrop;
            if rebuild_env {
                s.env_version += 1;
            }
            if before != *env {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let after = Box::new(s.environment.clone());
                    s.push_history("修改环境设置", SceneOp::SetEnvironment { before: Box::new(before), after, rebuild_env });
                }
                s.touch(Change::Environment);
            }
        });
    }

    /// 设置或关闭主方向光（太阳光 / 棚拍主灯）
    pub fn set_directional_light(&self, light: Option<DirectionalLight>) {
        self.edit(|s| {
            if s.directional_light != light {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = s.directional_light;
                    s.directional_light = light;
                    s.push_history("修改主方向光", SceneOp::SetDirectionalLight { before, after: light });
                    s.touch(Change::Environment);
                    return;
                }
                s.directional_light = light;
                s.touch(Change::Environment);
            }
        });
    }

    /// 替换点光源列表
    pub fn set_point_lights(&self, lights: Vec<PointLight>) {
        self.edit(|s| {
            if s.point_lights != lights {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = std::mem::replace(&mut s.point_lights, lights);
                    let after = s.point_lights.clone();
                    s.push_history("修改点光源", SceneOp::SetPointLights { before, after });
                    s.touch(Change::Environment);
                    return;
                }
                s.point_lights = lights;
                s.touch(Change::Environment);
            }
        });
    }

    /// 替换聚光灯列表
    pub fn set_spot_lights(&self, lights: Vec<SpotLight>) {
        self.edit(|s| {
            if s.spot_lights != lights {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = std::mem::replace(&mut s.spot_lights, lights);
                    let after = s.spot_lights.clone();
                    s.push_history("修改聚光灯", SceneOp::SetSpotLights { before, after });
                    s.touch(Change::Environment);
                    return;
                }
                s.spot_lights = lights;
                s.touch(Change::Environment);
            }
        });
    }

    /// 修改无限参考网格与接触阴影地面配置
    pub fn set_grid(&self, f: impl FnOnce(&mut GroundGrid)) {
        self.edit(|s| {
            let before = s.grid;
            f(&mut s.grid);
            if s.grid != before {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let after = s.grid;
                    s.push_history("修改参考网格", SceneOp::SetGrid { before, after });
                }
                s.touch(Change::Grid);
            }
        });
    }

    /// 读取当前地面参考网格配置
    pub fn grid(&self) -> GroundGrid {
        self.lock().grid
    }

    /// 切换视口全局着色模式（PBR / MatCap / 线框叠加 / 法线 / 透视）
    pub fn set_shading_mode(&self, mode: ShadingMode) {
        self.edit(|s| {
            if s.shading != mode {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = s.shading;
                    s.shading = mode;
                    s.push_history("切换着色模式", SceneOp::SetShadingMode { before, after: mode });
                    s.touch(Change::Shading);
                    return;
                }
                s.shading = mode;
                s.touch(Change::Shading);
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
            s.touch(Change::Environment);
        });
    }

    // ---- 空间查询与 GPU 资源占用 ----

    /// 计算节点在世界空间中的最终矩阵（累乘所有祖先变换）
    pub fn world_matrix(&self, id: NodeId) -> Option<Mat4> {
        let s = self.lock();
        WorldCache::sparse(&s.nodes).get(id).map(|(m, _)| m)
    }

    /// 计算整个场景全部可见网格的世界空间合并包围盒（适合传给 [`crate::OrbitCamera::focus_bounds`]）
    pub fn world_bounds(&self) -> Aabb {
        self.query().world_bounds()
    }

    /// 场景的查询快照（拾取、框选、碰撞、应用自己的空间查询都用它）：场景没改时直接给上一份；
    /// 改了时只锁一下抄出节点和网格的引用，包围盒层次结构在锁外面建（第一次建大网格的结构也不卡渲染）
    pub fn query(&self) -> Arc<SceneQuery> {
        self.apply_view(self.shared_query())
    }

    fn shared_query(&self) -> Arc<SceneQuery> {
        let previous = crate::lock(&self.shared.query).clone();
        let (revision, origin, versions, node_transform_seq, nodes, mut instance_batches, mut meshes, lines, points, clip_planes) = {
            // 与渲染使用同一提交边界。写入者自己在批量内仍可读取当前值。
            let gate = (!BATCHING.with(|b| b.borrow().contains(&self.key()))).then(|| crate::lock(&self.shared.gate));
            let s = self.lock();
            if let Some(view) = previous.as_ref() {
                if view.revision == s.revision {
                    return view.clone();
                }
                if let Some((mut next, mut batches)) = view.incremental(&s) {
                    drop(s);
                    drop(gate);
                    if !batches.is_empty() || next.versions.transforms != view.versions.transforms {
                        next.inherit_trees(view, &mut batches);
                    }
                    if !batches.is_empty() {
                        next.instance_batches = batches.into();
                    }
                    return self.cache_query(Arc::new(next));
                }
            }
            let mut worlds = WorldCache::new(&s.nodes);
            let mut nodes = Vec::new();
            let mut instance_batches = Vec::new();
            let mut meshes: HashMap<MeshId, PendingQueryMesh> = HashMap::new();
            let (mut lines, mut points) = (Vec::new(), Vec::new());
            for (&id, node) in &s.nodes {
                let Some((world, visible)) = worlds.get(id) else { continue };
                if !visible {
                    continue;
                }
                if let Some(rec) = node.lines.and_then(|(l, _)| s.lines.get(&l)) {
                    lines.push(QueryShape { node: id, world, data: Arc::clone(&rec.data), clippable: node.clippable });
                }
                if let Some(rec) = node.points.and_then(|(p, _)| s.points.get(&p)) {
                    points.push(QueryShape { node: id, world, data: Arc::clone(&rec.data), clippable: node.clippable });
                }
                let Some(mesh_id) = node.mesh else { continue };
                let Some(rec) = s.meshes.get(&mesh_id) else { continue };
                meshes.entry(mesh_id).or_insert_with(|| (rec.geometry_key(), Arc::clone(&rec.data), rec.bvh.clone()));
                nodes.push(QueryNode {
                    id,
                    world,
                    mesh: mesh_id,
                    instances: Arc::clone(&node.instances),
                    collidable: node.collidable,
                    clippable: node.clippable,
                });
            }
            for (&id, rec) in &s.instance_batches {
                if !rec.batch.visible || rec.batch.transforms.is_empty() {
                    continue;
                }
                let mesh_id = rec.batch.mesh;
                let Some(mesh_rec) = s.meshes.get(&mesh_id) else { continue };
                meshes
                    .entry(mesh_id)
                    .or_insert_with(|| (mesh_rec.geometry_key(), Arc::clone(&mesh_rec.data), mesh_rec.bvh.clone()));
                instance_batches.push(QueryInstanceBatch::capture(id, &rec.batch));
            }
            let clip_planes = ResolvedClipPlane::resolve(&s.clip_planes, s.clip_box);
            (s.revision, s.origin, s.versions, s.node_transform_seq, nodes, instance_batches, meshes, lines, points, clip_planes)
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
        let mut view = SceneQuery {
            revision, origin, versions, node_transform_seq, node_tree: Default::default(),
            nodes: nodes.into(), instance_batches: Default::default(), meshes: Arc::new(meshes),
            lines: lines.into(), points: points.into(), clip_planes,
        };
        if let Some(previous) = previous.filter(|prev| prev.revision < revision) {
            view.inherit_trees(&previous, &mut instance_batches);
        }
        view.instance_batches = instance_batches.into();
        self.cache_query(Arc::new(view))
    }

    fn cache_query(&self, view: Arc<SceneQuery>) -> Arc<SceneQuery> {
        let mut cache = crate::lock(&self.shared.query);
        if cache.as_ref().is_none_or(|old| old.revision < view.revision) {
            *cache = Some(view.clone());
        }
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

    /// 矩形框选拾取（在场景快照上投影包围盒筛选，立即返回视口选框内所有可见节点与实例）
    pub fn pick_box(&self, camera: &Camera3D, viewport_size: [f32; 2], rect_min: [f32; 2], rect_max: [f32; 2]) -> Vec<PickItem> {
        self.query().pick_box(camera, viewport_size, rect_min, rect_max)
    }

    /// 设置或清除指定槽位的瞬态辅助线/点（吸附标记、测量线等，不进节点树与撤销历史）
    #[cfg(feature = "editing")]
    pub(crate) fn set_overlay_shapes(&self, slot: u32, lines: Option<(LineSet, LineStyle)>, points: Option<(PointSet, PointStyle)>) {
        self.edit(|s| {
            let mut changed = false;
            match lines {
                Some((set, style)) if !set.segments.is_empty() => {
                    let sanitized = set.sanitized();
                    let same = s.overlay_lines.get(&slot).is_some_and(|(_, cur, cur_s)| **cur == sanitized && *cur_s == style);
                    if !same {
                        let v = s.next_version();
                        s.overlay_lines.insert(slot, (v, Arc::new(sanitized), style));
                        changed = true;
                    }
                }
                _ => {
                    if s.overlay_lines.remove(&slot).is_some() {
                        changed = true;
                    }
                }
            }
            match points {
                Some((set, style)) if !set.positions.is_empty() => {
                    let sanitized = set.sanitized();
                    let same = s.overlay_points.get(&slot).is_some_and(|(_, cur, cur_s)| **cur == sanitized && *cur_s == style);
                    if !same {
                        let v = s.next_version();
                        s.overlay_points.insert(slot, (v, Arc::new(sanitized), style));
                        changed = true;
                    }
                }
                _ => {
                    if s.overlay_points.remove(&slot).is_some() {
                        changed = true;
                    }
                }
            }
            if changed {
                s.touch(Change::Overlays);
            }
        });
    }

    /// 清除指定槽位的瞬态辅助线/点
    #[cfg(feature = "editing")]
    pub(crate) fn clear_overlay_shapes(&self, slot: u32) {
        self.set_overlay_shapes(slot, None, None);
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
