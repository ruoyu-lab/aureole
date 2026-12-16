//! 控制网格、细分参数与求值结果。场景只发布完整版本，求值不占用场景锁。
//! 修改器归网格资源所有，共享同一资源的节点一起更新。

use std::sync::Arc;
use std::ops::Range;

use crate::{MeshData, MeshId, Scene3D, Vec3};
use super::preview::PreviewPlan;
use super::{EditError, EditMesh, ElementSelection, FaceId, NormalMode, SubdivideMode};

/// 非破坏性细分。级数为零时保留控制网格；应用修改器使用视口级数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subdivision {
    /// 交互视口中的细分次数
    pub viewport: u32,
    /// 导出或离线求值时的细分次数
    pub output: u32,
    /// 曲面平滑或线性拆分
    pub mode: SubdivideMode,
}

impl Subdivision {
    /// 预览和输出使用相同级数，默认平滑细分
    pub const fn new(levels: u32) -> Self {
        Self { viewport: levels, output: levels, mode: SubdivideMode::CatmullClark }
    }

    /// 单独指定导出精度
    pub const fn with_output(mut self, levels: u32) -> Self {
        self.output = levels;
        self
    }

    /// 设置细分方式
    pub const fn with_mode(mut self, mode: SubdivideMode) -> Self {
        self.mode = mode;
        self
    }
}

/// 每个控制面的子面在逐级细分中始终连续。只存每段的结束下标，保留稀疏编号与世代号。
#[derive(Debug)]
pub(crate) struct FaceMap(Vec<(FaceId, usize)>);

impl FaceMap {
    pub(crate) fn triangles(&self, face: FaceId) -> Range<usize> {
        let Ok(i) = self.0.binary_search_by_key(&face, |p| p.0) else { return 0..0 };
        let start = if i == 0 { 0 } else { self.0[i - 1].1 };
        start..self.0[i].1
    }

    pub(crate) fn owner(&self, triangle: u32) -> Option<FaceId> {
        let i = self.0.partition_point(|&(_, end)| end <= triangle as usize);
        self.0.get(i).map(|&(face, _)| face)
    }

    pub(crate) fn entries(&self) -> impl Iterator<Item = (FaceId, Range<usize>)> + '_ {
        self.0.iter().scan(0, |start, &(id, end)| {
            let range = *start..end;
            *start = end;
            Some((id, range))
        })
    }

    pub(crate) fn triangle(data: &MeshData, index: usize) -> [Vec3; 3] {
        [0, 1, 2].map(|k| Vec3::from(data.vertices[data.indices[3 * index + k] as usize].position))
    }
}

#[derive(Clone)]
pub(crate) struct EditSource {
    pub(crate) mesh: Arc<EditMesh>,
    pub(crate) normals: NormalMode,
    pub(crate) subdivision: Option<Subdivision>,
    pub(crate) faces: Option<Arc<FaceMap>>,
    pub(crate) layout: Option<Arc<FaceMap>>,
    pub(crate) displayed: u32,
    plan: Option<Arc<PreviewPlan>>,
}

impl EditSource {
    pub(crate) fn new(mesh: Arc<EditMesh>, normals: NormalMode) -> Self {
        Self { mesh, normals, subdivision: None, faces: None, layout: None, displayed: 0, plan: None }
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        self.mesh.estimated_bytes() + self.faces.as_ref().or(self.layout.as_ref()).map_or(0, |map| std::mem::size_of_val(map.0.as_slice()))
    }

    pub(crate) fn same_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.mesh, &other.mesh) && self.normals == other.normals && self.subdivision == other.subdivision
    }

    pub(crate) fn for_history(mut self) -> Self {
        self.plan = None;
        self
    }

    pub(crate) fn bake(mut self, cancelled: impl Fn() -> bool) -> Result<(Self, Arc<MeshData>), EditError> {
        let settings = self.subdivision.take().ok_or(EditError::InvalidParameter("网格没有细分修改器"))?;
        if settings.viewport > 0 {
            self.mesh = Arc::new(self.mesh.refined(settings.viewport, settings.mode, &cancelled)?);
        }
        self.evaluate(cancelled)
    }

    pub(crate) fn evaluate(mut self, cancelled: impl Fn() -> bool) -> Result<(Self, Arc<MeshData>), EditError> {
        self.plan = None;
        self.displayed = self.subdivision.map_or(0, |s| s.viewport);
        let surface = match self.subdivision {
            Some(settings) if settings.viewport > 0 => Some(self.mesh.refined(settings.viewport, settings.mode, &cancelled)?),
            _ => None,
        };
        if cancelled() {
            return Err(EditError::Superseded);
        }
        self.convert_surface(surface)
    }

    /// 控制拓扑变化与历史重放先给出可交互的曲面。输出设置保持不变，导出仍严格检查上限。
    pub(crate) fn interactive(mut self) -> Result<(Self, Arc<MeshData>), EditError> {
        const SYNC_FACES: usize = 8192;
        let Some(mut settings) = self.subdivision.filter(|s| s.viewport > 0) else {
            return self.evaluate(|| false);
        };
        if self.mesh.face_count() == 0 {
            return Err(EditError::EmptySelection);
        }
        let corners = self.mesh.half_edges.iter().filter(|(_, _, h)| h.face.is_some()).count();
        settings.viewport = affordable_levels(corners, settings.viewport, super::ops_subdivide::MAX_SUBDIVIDE_FACES);
        let preview = affordable_levels(corners, settings.viewport, SYNC_FACES);
        if preview == 0 && settings.viewport != 0 && !self.mesh.is_manifold() {
            return Err(EditError::NonManifold("细分要求输入为流形网格".into()));
        }
        self.subdivision = Some(Subdivision { viewport: preview, ..settings });
        let (mut source, data) = self.evaluate(|| false)?;
        source.subdivision = Some(settings);
        Ok((source, data))
    }

    pub(crate) fn needs_refinement(&self) -> bool {
        self.subdivision.is_some_and(|s| self.displayed < s.viewport)
    }

    pub(super) fn preview(mut self, budget: usize) -> Result<(Self, Arc<MeshData>), EditError> {
        let Some(settings) = self.subdivision else { return self.evaluate(|| false) };
        let corners = self.mesh.half_edges.iter().filter(|(_, _, h)| h.face.is_some()).count();
        let count = affordable_levels(corners, settings.viewport, budget);
        if count == 0 || self.displayed != count {
            self.plan = None;
        }
        self.displayed = count;
        if count == 0 {
            return self.convert_surface(None);
        }
        if self.plan.is_none() {
            self.plan = Some(Arc::new(PreviewPlan::build(&self.mesh, count, settings.mode)?));
        }
        let surface = self.plan.as_ref().unwrap().evaluate(&self.mesh);
        self.convert_surface(Some(surface))
    }

    fn convert_surface(mut self, surface: Option<EditMesh>) -> Result<(Self, Arc<MeshData>), EditError> {
        self.faces = None;
        self.layout = None;
        let Some(surface) = surface else {
            let mut ends = Vec::with_capacity(self.mesh.face_count());
            let data = self.mesh.convert(self.normals, Some(&mut ends), None);
            self.layout = Some(Arc::new(FaceMap(self.mesh.face_ids().into_iter().zip(ends).collect())));
            return Ok((self, Arc::new(data)));
        };
        let mut ends = Vec::with_capacity(surface.face_count());
        let data = surface.convert(self.normals, Some(&mut ends), None);
        let children_per_corner = 4usize.pow(self.displayed - 1);
        let mut ranges = Vec::with_capacity(self.mesh.face_count());
        let mut end = 0;
        for face in self.mesh.face_ids() {
            end += self.mesh.face_half_edges(face)?.len() * children_per_corner;
            ranges.push((face, ends[end - 1]));
        }
        debug_assert_eq!(end, ends.len());
        self.faces = Some(Arc::new(FaceMap(ranges)));
        Ok((self, Arc::new(data)))
    }

    pub(crate) fn output(&self, preview: &Arc<MeshData>) -> Result<Arc<MeshData>, EditError> {
        let Some(settings) = self.subdivision.filter(|s| s.output != self.displayed) else {
            return Ok(Arc::clone(preview));
        };
        let mut source = self.clone();
        source.subdivision = Some(Subdivision { viewport: settings.output, ..settings });
        Ok(source.evaluate(|| false)?.1)
    }
}

// 第一级按控制面角数展开，此后每个四边形恰好变为四个子面。
fn affordable_levels(mut faces: usize, requested: u32, budget: usize) -> u32 {
    let mut count = 0;
    while count < requested && faces > 0 && faces <= budget {
        count += 1;
        let Some(next) = faces.checked_mul(4) else { break };
        faces = next;
    }
    count
}

type Request = (EditSource, (u64, u64), u64);

/// 后台任务在场景锁外准备查询索引，一次提交整套数据。
pub(crate) struct EvaluatedMesh {
    pub(crate) source: EditSource,
    pub(crate) data: Arc<MeshData>,
    pub(crate) bvh: Option<Arc<crate::picking::MeshBvh>>,
    pub(crate) edit_bvh: Option<Arc<super::EditMeshBvh>>,
}

impl EvaluatedMesh {
    pub(crate) fn new(source: EditSource, data: Arc<MeshData>) -> Self {
        Self { source, data, bvh: None, edit_bvh: None }
    }

    fn prepare(mut self, background: bool, cancelled: impl Fn() -> bool) -> Result<Self, EditError> {
        if cancelled() {
            return Err(EditError::Superseded);
        }
        if background {
            self.bvh = Some(Arc::new(crate::picking::MeshBvh::build(&self.data)));
            if cancelled() {
                return Err(EditError::Superseded);
            }
            if let Some(map) = self.source.faces.as_ref().or(self.source.layout.as_ref()) {
                self.edit_bvh = Some(Arc::new(super::EditMeshBvh::from_surface(map, &self.data)));
            }
        }
        Ok(self)
    }
}

pub(crate) enum EditAction<'a> {
    // 后台补精度会更新显示几何，但控制输入仍相同时不应拒绝刚完成的编辑。
    Control(&'static str, Option<&'a EditSource>),
    Edit(&'static str),
    Refine,
    Bake,
}

impl Scene3D {
    /// 返回当前生效的细分设置
    pub fn subdivision(&self, id: MeshId) -> Option<Subdivision> {
        self.lock().meshes.get(&id)?.edit_mesh.as_ref()?.subdivision
    }

    /// 设置非破坏性细分，传入 `None` 移除。保留控制网格编号与选区
    pub fn set_subdivision(&self, id: MeshId, settings: Option<Subdivision>) -> Result<(), EditError> {
        let (source, key, ticket) = self.request_subdivision(id, settings)?;
        self.evaluate_subdivision(id, source, key, ticket, false)
    }

    /// 后台计算并原子发布。连续请求只接受最后一次，期间网格被编辑、替换、删除或撤销会放弃旧结果
    pub fn set_subdivision_async(&self, id: MeshId, settings: Option<Subdivision>) -> aureole::Task<Result<(), EditError>> {
        let request = self.request_subdivision(id, settings);
        let scene = self.clone();
        aureole::spawn_blocking(move || {
            let (source, key, ticket) = request?;
            scene.evaluate_subdivision(id, source, key, ticket, true)
        })
    }

    /// 废弃该网格所有尚未发布的求值结果，后台任务返回 [`EditError::Superseded`]
    pub fn cancel_subdivision(&self, id: MeshId) {
        if let Some(rec) = self.lock().meshes.get_mut(&id) {
            rec.evaluation = 0;
        }
    }

    fn finish_request(&self, id: MeshId, ticket: u64) {
        if let Some(rec) = self.lock().meshes.get_mut(&id)
            && rec.evaluation == ticket
        {
            rec.evaluation = 0;
        }
    }

    fn request_subdivision(&self, id: MeshId, settings: Option<Subdivision>) -> Result<Request, EditError> {
        let mut s = self.lock();
        let ticket = s.next_version();
        let rec = s.meshes.get_mut(&id).ok_or(EditError::MissingMesh)?;
        let mut source = rec.edit_mesh.clone().ok_or(EditError::MissingMesh)?;
        rec.evaluation = ticket;
        source.subdivision = settings;
        Ok((source, rec.geometry_key(), ticket))
    }

    fn evaluate_subdivision(&self, id: MeshId, source: EditSource, key: (u64, u64), ticket: u64, background: bool) -> Result<(), EditError> {
        let cancelled = || self.lock().meshes.get(&id).is_none_or(|rec| rec.evaluation != ticket || rec.geometry_key() != key);
        if cancelled() {
            return Err(EditError::Superseded);
        }
        let same = self.subdivision(id) == source.subdivision;
        if same && source.displayed == source.subdivision.map_or(0, |s| s.viewport) {
            self.finish_request(id, ticket);
            return Ok(());
        }
        let (source, data) = source.evaluate(cancelled).inspect_err(|_| self.finish_request(id, ticket))?;
        let action = if same { EditAction::Refine } else { EditAction::Edit("调整细分") };
        let result = EvaluatedMesh::new(source, data).prepare(background, cancelled)?;
        self.batch(|| self.publish_edit(id, key, Some(ticket), result, action))
    }

    /// 按输出级数生成独立渲染网格，适用于离屏出图、碰撞烘焙与自定义导出
    pub fn output_mesh(&self, id: MeshId) -> Result<Arc<MeshData>, EditError> {
        let (source, data) = {
            let s = self.lock();
            let rec = s.meshes.get(&id).ok_or(EditError::MissingMesh)?;
            (rec.edit_mesh.clone(), Arc::clone(&rec.data))
        };
        if let Some(source) = source { source.output(&data) } else { Ok(data) }
    }

    /// 当前显示级数。拖动、拓扑编辑和历史重放后的后台求精期间可能低于设定的视口级数。
    pub fn displayed_subdivision(&self, id: MeshId) -> Option<u32> {
        let s = self.lock();
        let source = s.meshes.get(&id)?.edit_mesh.as_ref()?;
        source.subdivision.map(|_| source.displayed)
    }

    /// 完成预算内预览，按最新控制点后台恢复设定的视口级数，不产生额外历史。
    pub fn refine_subdivision(&self, id: MeshId) -> Option<aureole::Task<Result<(), EditError>>> {
        let (source, key, ticket) = {
            let mut s = self.lock();
            let ticket = s.next_version();
            let rec = s.meshes.get_mut(&id)?;
            let src = rec.edit_mesh.as_ref()?;
            if !src.needs_refinement() || rec.evaluation != 0 {
                return None;
            }
            rec.evaluation = ticket;
            (src.clone(), rec.geometry_key(), ticket)
        };
        let scene = self.clone();
        Some(aureole::spawn_blocking(move || scene.evaluate_subdivision(id, source, key, ticket, true)))
    }

    /// 把设定的视口细分写入控制网格，清空所有共享节点的旧选区。整次操作可一步撤销。
    pub fn apply_subdivision(&self, id: MeshId) -> Result<(), EditError> {
        let (source, key, ticket) = self.request_bake(id)?;
        self.bake_subdivision(id, source, key, ticket, false)
    }

    /// 后台应用，完成前仍可继续操作。期间的编辑使旧请求失效。
    pub fn apply_subdivision_async(&self, id: MeshId) -> aureole::Task<Result<(), EditError>> {
        let request = self.request_bake(id);
        let scene = self.clone();
        aureole::spawn_blocking(move || {
            let (source, key, ticket) = request?;
            scene.bake_subdivision(id, source, key, ticket, true)
        })
    }

    fn request_bake(&self, id: MeshId) -> Result<Request, EditError> {
        let mut s = self.lock();
        let ticket = s.next_version();
        let rec = s.meshes.get_mut(&id).ok_or(EditError::MissingMesh)?;
        let source = rec.edit_mesh.clone().ok_or(EditError::MissingMesh)?;
        source.subdivision.ok_or(EditError::InvalidParameter("网格没有细分修改器"))?;
        rec.evaluation = ticket;
        Ok((source, rec.geometry_key(), ticket))
    }

    fn bake_subdivision(&self, id: MeshId, source: EditSource, key: (u64, u64), ticket: u64, background: bool) -> Result<(), EditError> {
        if source.subdivision.is_some_and(|s| s.viewport == 0) {
            let mut source = source;
            source.subdivision = None;
            return self.evaluate_subdivision(id, source, key, ticket, background);
        }
        let cancelled = || self.lock().meshes.get(&id).is_none_or(|rec| rec.evaluation != ticket || rec.geometry_key() != key);
        let (source, data) = source.bake(cancelled).inspect_err(|_| self.finish_request(id, ticket))?;
        let result = EvaluatedMesh::new(source, data).prepare(background, cancelled)?;
        self.transaction("应用细分", |scene| {
            scene.publish_edit(id, key, Some(ticket), result, EditAction::Bake)?;
            let targets: Vec<_> = scene.lock().nodes.iter().filter_map(|(&n, node)| (node.mesh == Some(id)).then_some(n)).collect();
            for node in targets {
                scene.set_element_selection(node, ElementSelection::new());
            }
            Ok(())
        })
    }
}

#[cfg(any(feature = "formats", feature = "gltf"))]
type OutputMeshes = std::collections::BTreeMap<MeshId, Arc<MeshData>>;

#[cfg(any(feature = "formats", feature = "gltf"))]
impl Scene3D {
    /// 只求值要导出的资源，共享节点复用一份。放锁期间场景若发生变化，拒绝拼接两个版本。
    pub(crate) fn export_surfaces<'a>(
        &'a self,
        state: std::sync::MutexGuard<'a, crate::scene::SceneInner>,
        nodes: &std::collections::BTreeSet<crate::NodeId>,
    ) -> Result<(std::sync::MutexGuard<'a, crate::scene::SceneInner>, OutputMeshes), String> {
        let revision = state.revision;
        let mut pending = std::collections::BTreeMap::new();
        for node in nodes {
            if let Some(id) = state.nodes.get(node).and_then(|n| n.mesh)
                && let Some(rec) = state.meshes.get(&id)
                && let Some(src) = &rec.edit_mesh
                && src.subdivision.is_some_and(|s| s.output != src.displayed)
            {
                pending.entry(id).or_insert_with(|| (src.clone(), rec.data.clone()));
            }
        }
        let mut outputs = OutputMeshes::new();
        if pending.is_empty() {
            return Ok((state, outputs));
        }
        drop(state);
        for (id, (source, data)) in pending {
            outputs.insert(id, source.output(&data).map_err(|e| e.to_string())?);
        }
        let state = self.lock();
        if state.revision != revision {
            return Err("导出过程中场景发生改变，请重新导出".into());
        }
        Ok((state, outputs))
    }
}
