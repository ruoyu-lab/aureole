//! 元素选择（点/边/面模式、选区集合、按面加速树、精确拾取、框选）与编辑笼子几何生成。
//!
//! - [`EditMeshBvh`] 为大网格按多边形面建包围盒树，由场景懒缓存并在网格变更后自动重建；
//! - 拾取与框选均在场景锁外执行，只短暂取回 `Arc` 引用；
//! - 编辑笼子仅在单个节点处于编辑模式（`Vertex` / `Edge` / `Face`）时生成与绘制，非编辑模式零开销。

use std::collections::BTreeSet;
use std::sync::Arc;

use aureole::Color;

use crate::scene::Change;
use crate::camera::{Camera3D, Projection3D};
use crate::geometry::MeshData;
use crate::math::{Aabb, Mat4, Ray, Vec2, Vec3};
use crate::picking::ray_triangle;
use crate::scene::{MeshId, NodeId, Scene3D};

use super::convert::{newell_normal, triangulate_polygon_3d};
use super::mesh::{EdgeId, EditMesh, FaceId, VertId};

/// 网格交互编辑模式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ElementMode {
    /// 对象模式（整节点操作，不显示编辑笼子）
    #[default]
    Object,
    /// 顶点编辑模式
    Vertex,
    /// 边编辑模式
    Edge,
    /// 面编辑模式
    Face,
}

impl ElementMode {
    /// 是否处于子元素编辑模式（点、边或面）
    #[inline]
    pub const fn is_edit_mode(self) -> bool {
        !matches!(self, Self::Object)
    }
}

/// 单个节点上的子元素选中集合（顶点、边、面编号，按有序集合存储）
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ElementSelection {
    /// 选中的顶点集合
    pub vertices: BTreeSet<VertId>,
    /// 选中的无向边集合
    pub edges: BTreeSet<EdgeId>,
    /// 选中的多边形面集合
    pub faces: BTreeSet<FaceId>,
}

impl ElementSelection {
    /// 空选区
    pub fn new() -> Self {
        Self::default()
    }

    /// 选区是否完全为空
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.vertices.is_empty() && self.edges.is_empty() && self.faces.is_empty()
    }

    /// 当前选中的元素总数（点 + 边 + 面）
    #[inline]
    pub fn len(&self) -> usize {
        self.vertices.len() + self.edges.len() + self.faces.len()
    }

    /// 清空全部选中的点、边和面
    pub fn clear(&mut self) {
        self.vertices.clear();
        self.edges.clear();
        self.faces.clear();
    }

    /// 按模式查询对应类别已选中的元素数量
    pub fn count_for_mode(&self, mode: ElementMode) -> usize {
        match mode {
            ElementMode::Object => 0,
            ElementMode::Vertex => self.vertices.len(),
            ElementMode::Edge => self.edges.len(),
            ElementMode::Face => self.faces.len(),
        }
    }

    /// 选中单个顶点
    pub fn select_vertex(&mut self, v: VertId) -> bool {
        self.vertices.insert(v)
    }

    /// 取消选中单个顶点
    pub fn deselect_vertex(&mut self, v: VertId) -> bool {
        self.vertices.remove(&v)
    }

    /// 选中单条边
    pub fn select_edge(&mut self, e: EdgeId) -> bool {
        self.edges.insert(e)
    }

    /// 取消选中单条边
    pub fn deselect_edge(&mut self, e: EdgeId) -> bool {
        self.edges.remove(&e)
    }

    /// 选中单个面
    pub fn select_face(&mut self, f: FaceId) -> bool {
        self.faces.insert(f)
    }

    /// 取消选中单个面
    pub fn deselect_face(&mut self, f: FaceId) -> bool {
        self.faces.remove(&f)
    }

    /// 并入另一份选区
    pub fn union_with(&mut self, other: &Self) {
        self.vertices.extend(other.vertices.iter().copied());
        self.edges.extend(other.edges.iter().copied());
        self.faces.extend(other.faces.iter().copied());
    }

    /// 从当前选区减去另一份选区
    pub fn subtract(&mut self, other: &Self) {
        for v in &other.vertices {
            self.vertices.remove(v);
        }
        for e in &other.edges {
            self.edges.remove(e);
        }
        for f in &other.faces {
            self.faces.remove(f);
        }
    }

    /// 全选网格在指定模式下的全部存活元素
    pub fn select_all(&mut self, mesh: &EditMesh, mode: ElementMode) {
        match mode {
            ElementMode::Object => {}
            ElementMode::Vertex => {
                self.vertices.clear();
                self.vertices.extend(mesh.vertex_ids());
            }
            ElementMode::Edge => {
                self.edges.clear();
                self.edges.extend(mesh.edge_ids());
            }
            ElementMode::Face => {
                self.faces.clear();
                self.faces.extend(mesh.face_ids());
            }
        }
    }

    /// 清理已被删除或失效的编号
    pub fn prune_invalid(&mut self, mesh: &EditMesh) {
        self.vertices.retain(|&v| mesh.contains_vertex(v));
        self.edges.retain(|&e| mesh.contains_edge(e));
        self.faces.retain(|&f| mesh.contains_face(f));
    }

    /// 收集当前选区所涉及的全部存活顶点（含直接选中的顶点、选中边的端点与选中面的所有顶点，去重有序）
    pub fn affected_vertices(&self, mesh: &EditMesh) -> Vec<VertId> {
        let mut set = BTreeSet::new();
        for &v in &self.vertices {
            if mesh.contains_vertex(v) {
                set.insert(v);
            }
        }
        for &e in &self.edges {
            if let Ok([a, b]) = mesh.edge_vertices(e) {
                set.insert(a);
                set.insert(b);
            }
        }
        for &f in &self.faces {
            if let Ok(vs) = mesh.face_vertices(f) {
                for v in vs {
                    set.insert(v);
                }
            }
        }
        set.into_iter().collect()
    }

    /// 计算选区涉及顶点在局部空间的几何中心；无有效选中元素时返回 `None`
    pub fn local_center(&self, mesh: &EditMesh) -> Option<Vec3> {
        let verts = self.affected_vertices(mesh);
        if verts.is_empty() {
            return None;
        }
        let mut sum = Vec3::ZERO;
        let mut count = 0usize;
        for v in verts {
            if let Some(p) = mesh.vertex_position(v) {
                sum += p;
                count += 1;
            }
        }
        (count > 0).then(|| sum / count as f32)
    }

    /// 估算内存占用（供历史记录上限统计）
    pub(crate) fn estimated_bytes(&self) -> usize {
        (self.vertices.len() + self.edges.len() + self.faces.len()) * 24
    }
}

/// 命中的具体元素种类与编号
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ElementHitKind {
    /// 命中顶点
    Vertex(VertId),
    /// 命中无向边
    Edge(EdgeId),
    /// 命中多边形面
    Face(FaceId),
}

/// 元素拾取命中结果（世界坐标）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ElementHit {
    /// 命中的元素种类与编号
    pub kind: ElementHitKind,
    /// 世界空间命中点
    pub point: Vec3,
    /// 世界空间法线（面为面法线，点/边为邻面平均法线，无邻面为零向量）
    pub normal: Vec3,
    /// 射线起点到命中点的世界距离
    pub distance: f32,
    /// 命中点到指针的屏幕逻辑像素距离（面命中为 `0.0`）
    pub screen_distance_px: f32,
}

/// 框选可见性过滤方式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BoxSelectFilter {
    /// 只选可见元素（用深度遮挡判断，背面或被自身挡住的不选）
    #[default]
    VisibleOnly,
    /// 穿透框选（框内全部元素均选中，不管是否被遮挡）
    XRay,
}

/// 编辑笼子外观样式：未选中边/点、选中边/点以及选中面的颜色、尺寸与透视选项
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditCageStyle {
    /// 未选中边颜色（线性 RGBA）
    pub edge_color: [f32; 4],
    /// 未选中边线宽（屏幕逻辑像素）
    pub edge_width: f32,
    /// 选中边颜色（线性 RGBA）
    pub selected_edge_color: [f32; 4],
    /// 选中边线宽（屏幕逻辑像素）
    pub selected_edge_width: f32,
    /// 未选中顶点颜色（线性 RGBA）
    pub vertex_color: [f32; 4],
    /// 未选中顶点直径（屏幕逻辑像素）
    pub vertex_size: f32,
    /// 选中顶点颜色（线性 RGBA）
    pub selected_vertex_color: [f32; 4],
    /// 选中顶点直径（屏幕逻辑像素）
    pub selected_vertex_size: f32,
    /// 选中面半透明填充色（线性 RGBA）
    pub selected_face_color: [f32; 4],
    /// 是否穿透显示被模型自身遮挡的边和点（默认 `false`）
    pub xray: bool,
    /// 为真时淡出过密的未选点和边，关闭后距离不影响可见性
    pub density_fade: bool,
    /// 细分曲面的控制笼使用明暗对比描边，在模型和背景上都可见。
    pub contrast_outline: bool,
}

impl Default for EditCageStyle {
    fn default() -> Self {
        let mut edge = Color::hex(0x1f2937).to_linear();
        edge[3] = 0.68;
        let mut sel = Color::hex(0xf97316).to_linear();
        sel[3] = 1.0;
        let mut vert = Color::hex(0x0f172a).to_linear();
        vert[3] = 0.92;
        let mut face = Color::hex(0xf97316).to_linear();
        face[3] = 0.42;
        Self {
            edge_color: edge,
            edge_width: 1.25,
            selected_edge_color: sel,
            selected_edge_width: 2.8,
            vertex_color: vert,
            vertex_size: 4.5,
            selected_vertex_color: sel,
            selected_vertex_size: 7.5,
            selected_face_color: face,
            xray: false,
            density_fade: false,
            contrast_outline: true,
        }
    }
}

impl EditCageStyle {
    /// 关闭描边可保留纯色控制线。
    pub fn with_contrast_outline(mut self, enabled: bool) -> Self {
        self.contrast_outline = enabled;
        self
    }

    /// 选择是否按屏幕密度简化笼子。完整显示为默认值
    pub fn with_density_fade(mut self, enabled: bool) -> Self {
        self.density_fade = enabled;
        self
    }

    /// 默认编辑笼子样式
    pub fn new() -> Self {
        Self::default()
    }

    /// 链式设置高亮选中色（同步更新选中边、选中点与半透明选中面色调）
    pub fn with_highlight_color(mut self, color: Color) -> Self {
        let lin = color.to_linear();
        self.selected_edge_color = [lin[0], lin[1], lin[2], 1.0];
        self.selected_vertex_color = [lin[0], lin[1], lin[2], 1.0];
        self.selected_face_color = [lin[0], lin[1], lin[2], self.selected_face_color[3]];
        self
    }

    /// 链式设置未选中边颜色与线宽
    pub fn with_edge(mut self, color: [f32; 4], width: f32) -> Self {
        self.edge_color = color;
        self.edge_width = width.max(0.5);
        self
    }

    /// 链式设置未选中顶点颜色与直径
    pub fn with_vertex(mut self, color: [f32; 4], size: f32) -> Self {
        self.vertex_color = color;
        self.vertex_size = size.max(1.0);
        self
    }

    /// 链式设置选中面填充色（线性 RGBA）
    pub fn with_selected_face_color(mut self, color: [f32; 4]) -> Self {
        self.selected_face_color = color;
        self
    }

    /// 链式开关穿透显示
    pub fn with_xray(mut self, xray: bool) -> Self {
        self.xray = xray;
        self
    }
}

// ---- 按面构建的 EditMesh 包围盒加速树（EditMeshBvh） ----

#[derive(Clone, Debug)]
struct FaceBvhEntry {
    face: FaceId,
    bounds: Aabb,
    centroid: Vec3,
    normal: Vec3,
    tri_start: u32,
    tri_count: u32,
}

#[derive(Clone, Debug)]
struct FaceBvhNode {
    bounds: Aabb,
    first: u32,
    count: u32,
}

/// 面向 [`EditMesh`] 的按多边形面层次包围盒树：
/// 在场景锁外懒构建并按网格版本缓存，用于大网格的快速面射线拾取、框选遮挡判定与面吸附。
#[derive(Clone, Debug)]
pub struct EditMeshBvh {
    nodes: Vec<FaceBvhNode>,
    face_order: Vec<u32>,
    faces: Vec<FaceBvhEntry>,
    /// 所有多边形面三角化后的局部三角形顶点序列 `[v0, v1, v2]`
    tris: Vec<[Vec3; 3]>,
}

impl EditMeshBvh {
    /// 为可编辑网格按存活多边形面构建层次包围盒树
    pub fn build(mesh: &EditMesh) -> Self {
        let face_ids = mesh.face_ids();
        if face_ids.is_empty() {
            return Self { nodes: Vec::new(), face_order: Vec::new(), faces: Vec::new(), tris: Vec::new() };
        }

        let mut faces = Vec::with_capacity(face_ids.len());
        let mut tris = Vec::with_capacity(face_ids.len() * 2);
        let mut face_order = Vec::with_capacity(face_ids.len());

        for f in face_ids {
            let Ok(vs) = mesh.face_vertices(f) else { continue };
            if vs.len() < 3 {
                continue;
            }
            let mut pts = Vec::with_capacity(vs.len());
            let mut bounds = Aabb::EMPTY;
            let mut sum = Vec3::ZERO;
            for v in vs {
                if let Some(p) = mesh.vertex_position(v) {
                    bounds.include(p);
                    sum += p;
                    pts.push(p);
                }
            }
            if pts.len() < 3 {
                continue;
            }
            let n = newell_normal(&pts).normalize_or_zero();
            let normal = if n.length_squared() > 0.5 { n } else { Vec3::Y };
            let local_tris = triangulate_polygon_3d(&pts, normal);
            if local_tris.is_empty() {
                continue;
            }
            let tri_start = tris.len() as u32;
            for t in &local_tris {
                tris.push([pts[t[0]], pts[t[1]], pts[t[2]]]);
            }
            let idx = faces.len() as u32;
            faces.push(FaceBvhEntry {
                face: f,
                bounds,
                centroid: sum / pts.len() as f32,
                normal,
                tri_start,
                tri_count: local_tris.len() as u32,
            });
            face_order.push(idx);
        }

        Self::from_entries(faces, tris, face_order)
    }

    pub(crate) fn from_surface(map: &super::FaceMap, data: &MeshData) -> Self {
        let mut faces = Vec::with_capacity(data.indices.len() / 3);
        let mut tris = Vec::with_capacity(faces.capacity());
        for (face, range) in map.entries() {
            for index in range {
                let points = super::FaceMap::triangle(data, index);
                let mut bounds = Aabb::EMPTY;
                for p in points {
                    bounds.include(p);
                }
                faces.push(FaceBvhEntry {
                    face, bounds, centroid: bounds.center(), normal: Vec3::ZERO,
                    tri_start: tris.len() as u32, tri_count: 1,
                });
                tris.push(points);
            }
        }
        let order = (0..faces.len() as u32).collect();
        Self::from_entries(faces, tris, order)
    }

    // 场景中的已转换网格每个条目对应一个渲染三角形，索引与来源表严格一致。
    pub(crate) fn refit(&mut self, data: &MeshData, changed: &[usize], map: &mut crate::picking::Refit) {
        if changed.is_empty() {
            return;
        }
        for &t in changed {
            let tri = super::FaceMap::triangle(data, t);
            self.tris[t] = tri;
            let mut bounds = Aabb::EMPTY;
            for p in tri {
                bounds.include(p);
            }
            self.faces[t].bounds = bounds;
            self.faces[t].centroid = bounds.center();
        }
        let dirty = map.dirty(self.nodes.iter().map(|n| (n.first, n.count)), &self.face_order, changed);
        for i in dirty.into_iter().rev() {
            let node = &self.nodes[i];
            let first = node.first as usize;
            self.nodes[i].bounds = if node.count == 0 {
                self.nodes[first].bounds.union(self.nodes[first + 1].bounds)
            } else {
                self.face_order[first..first + node.count as usize].iter()
                    .fold(Aabb::EMPTY, |b, &j| b.union(self.faces[j as usize].bounds))
            };
        }
    }

    fn from_entries(faces: Vec<FaceBvhEntry>, tris: Vec<[Vec3; 3]>, mut face_order: Vec<u32>) -> Self {
        if faces.is_empty() {
            return Self { nodes: Vec::new(), face_order: Vec::new(), faces: Vec::new(), tris: Vec::new() };
        }

        let mut nodes = Vec::with_capacity(faces.len().min(65536) * 2);
        nodes.push(FaceBvhNode { bounds: Aabb::EMPTY, first: 0, count: face_order.len() as u32 });
        let total = face_order.len();
        subdivide_faces(&mut nodes, &mut face_order, &faces, 0, 0, total, 0);

        Self { nodes, face_order, faces, tris }
    }

    /// 树节点总数（供性能验证）
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// 局部空间中对射线执行前到后有序遍历，返回距离小于 `max_t` 的最近命中面 `(FaceId, 射线参数 t, 局部面法线)`
    pub fn intersect_face(&self, ray: Ray, max_t: f32) -> Option<(FaceId, f32, Vec3)> {
        if self.nodes.is_empty() {
            return None;
        }
        let root_t = ray.intersect_aabb(self.nodes[0].bounds)?;
        if root_t >= max_t {
            return None;
        }

        let mut best_t = max_t;
        let mut best: Option<(FaceId, f32, Vec3)> = None;
        let mut stack = [0u32; 64];
        let mut sp = 0usize;
        stack[sp] = 0;
        sp += 1;

        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if node.count > 0 {
                let start = node.first as usize;
                let end = start + node.count as usize;
                for &fi in &self.face_order[start..end] {
                    let entry = &self.faces[fi as usize];
                    if ray.intersect_aabb(entry.bounds).is_none_or(|t| t >= best_t) {
                        continue;
                    }
                    let t_start = entry.tri_start as usize;
                    let t_end = t_start + entry.tri_count as usize;
                    for tri in &self.tris[t_start..t_end] {
                        if let Some((t, _, _, tri_n)) = ray_triangle(ray, tri[0], tri[1], tri[2])
                            && t < best_t
                        {
                            best_t = t;
                            // 优先采用多边形自身朝向法线（避免双面射线翻转丢失真实朝向，但保证面向或一致）
                            let n = if entry.normal.length_squared() > 0.5 { entry.normal } else { tri_n };
                            best = Some((entry.face, t, n));
                        }
                    }
                }
            } else {
                let left = node.first;
                let right = left + 1;
                let tl = ray.intersect_aabb(self.nodes[left as usize].bounds).filter(|&t| t < best_t);
                let tr = ray.intersect_aabb(self.nodes[right as usize].bounds).filter(|&t| t < best_t);
                match (tl, tr) {
                    (Some(a), Some(b)) => {
                        if a <= b {
                            if sp + 2 <= stack.len() {
                                stack[sp] = right;
                                stack[sp + 1] = left;
                                sp += 2;
                            }
                        } else if sp + 2 <= stack.len() {
                            stack[sp] = left;
                            stack[sp + 1] = right;
                            sp += 2;
                        }
                    }
                    (Some(_), None) => {
                        if sp < stack.len() {
                            stack[sp] = left;
                            sp += 1;
                        }
                    }
                    (None, Some(_)) => {
                        if sp < stack.len() {
                            stack[sp] = right;
                            sp += 1;
                        }
                    }
                    (None, None) => {}
                }
            }
        }
        best
    }

    /// 找出包围盒与 `query` 相交的候选面编号
    pub fn query_aabb(&self, query: Aabb, mut f: impl FnMut(FaceId)) {
        self.query_bounds(|b| b.intersects(query), |entry| f(entry.face));
    }

    fn query_bounds(&self, intersects: impl Fn(Aabb) -> bool, mut f: impl FnMut(&FaceBvhEntry)) {
        if self.nodes.is_empty() || !intersects(self.nodes[0].bounds) {
            return;
        }
        let mut stack = [0u32; 64];
        let mut sp = 0usize;
        stack[sp] = 0;
        sp += 1;

        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if node.count > 0 {
                let start = node.first as usize;
                let end = start + node.count as usize;
                for &fi in &self.face_order[start..end] {
                    let entry = &self.faces[fi as usize];
                    if intersects(entry.bounds) {
                        f(entry);
                    }
                }
            } else {
                let left = node.first;
                let right = left + 1;
                if intersects(self.nodes[right as usize].bounds) && sp < stack.len() {
                    stack[sp] = right;
                    sp += 1;
                }
                if intersects(self.nodes[left as usize].bounds) && sp < stack.len() {
                    stack[sp] = left;
                    sp += 1;
                }
            }
        }
    }

    /// 判断局部空间中的目标点 `local_target` 沿 `local_ray_origin -> local_target` 是否被网格自身更近的面遮挡；
    /// 离目标点 `margin`（局部单位）以内的面不算，免得点、边所在的邻面把自己挡住
    pub(crate) fn is_point_occluded(&self, local_ray_origin: Vec3, local_target: Vec3, margin: f32) -> bool {
        let delta = local_target - local_ray_origin;
        let dist = delta.length();
        if !dist.is_finite() || dist <= 1e-5 {
            return false;
        }
        let ray = Ray { origin: local_ray_origin, direction: delta / dist };
        let max_t = (dist - margin.max(dist * 1e-4)).max(0.0);
        if max_t <= 1e-5 {
            return false;
        }
        self.intersect_face(ray, max_t).is_some()
    }
}

fn subdivide_faces(
    nodes: &mut Vec<FaceBvhNode>,
    face_order: &mut [u32],
    faces: &[FaceBvhEntry],
    node_idx: usize,
    start: usize,
    count: usize,
    depth: u32,
) {
    let mut bounds = Aabb::EMPTY;
    let mut centroid_bounds = Aabb::EMPTY;
    for &fi in &face_order[start..start + count] {
        let entry = &faces[fi as usize];
        bounds = bounds.union(entry.bounds);
        centroid_bounds.include(entry.centroid);
    }
    nodes[node_idx].bounds = bounds;

    if count <= 6 || depth >= 28 {
        nodes[node_idx].first = start as u32;
        nodes[node_idx].count = count as u32;
        return;
    }

    let extent = centroid_bounds.max - centroid_bounds.min;
    let axis = if extent.x >= extent.y && extent.x >= extent.z {
        0
    } else if extent.y >= extent.z {
        1
    } else {
        2
    };
    let axis_len = match axis {
        0 => extent.x,
        1 => extent.y,
        _ => extent.z,
    };
    if axis_len <= 1e-6 {
        nodes[node_idx].first = start as u32;
        nodes[node_idx].count = count as u32;
        return;
    }

    let split_pos = match axis {
        0 => centroid_bounds.center().x,
        1 => centroid_bounds.center().y,
        _ => centroid_bounds.center().z,
    };

    let slice = &mut face_order[start..start + count];
    let mut left_n = 0usize;
    let mut i = 0usize;
    while i < slice.len() {
        let c = faces[slice[i] as usize].centroid;
        let v = match axis {
            0 => c.x,
            1 => c.y,
            _ => c.z,
        };
        if v < split_pos {
            slice.swap(i, left_n);
            left_n += 1;
        }
        i += 1;
    }
    if left_n == 0 || left_n == count {
        left_n = count / 2;
    }

    let left_child = nodes.len();
    nodes.push(FaceBvhNode { bounds: Aabb::EMPTY, first: 0, count: 0 });
    nodes.push(FaceBvhNode { bounds: Aabb::EMPTY, first: 0, count: 0 });
    nodes[node_idx].first = left_child as u32;
    nodes[node_idx].count = 0;

    subdivide_faces(nodes, face_order, faces, left_child, start, left_n, depth + 1);
    subdivide_faces(nodes, face_order, faces, left_child + 1, start + left_n, count - left_n, depth + 1);
}

// ---- 屏幕几何辅助函数（供元素拾取、框选与吸附共用） ----

/// 从世界空间射线反求其对应的屏幕逻辑坐标（透视与正交均精确）
pub(crate) fn ray_to_screen(ray: Ray, camera: &Camera3D, viewport_size: [f32; 2]) -> Option<Vec2> {
    let probe_t = match camera.projection {
        Projection3D::Perspective { near, .. } => near.max(0.05) + 1.0,
        Projection3D::Orthographic { .. } => 1.0,
    };
    camera
        .world_to_screen(ray.at(probe_t), viewport_size)
        .or_else(|| camera.world_to_screen(ray.at(0.1), viewport_size))
}

/// 将世界空间线段裁剪到相机近平面前方，避免穿过近平面的边投影翻转失真
pub(crate) fn clip_segment_to_camera_near(camera: &Camera3D, a: Vec3, b: Vec3) -> Option<(Vec3, Vec3)> {
    let forward = (camera.target - camera.position).normalize_or_zero();
    if forward.length_squared() < 0.25 {
        return Some((a, b));
    }
    let near = match camera.projection {
        Projection3D::Perspective { near, .. } => near.max(1e-3),
        Projection3D::Orthographic { near, .. } => near,
    };
    let da = (a - camera.position).dot(forward) - near;
    let db = (b - camera.position).dot(forward) - near;
    if da < 0.0 && db < 0.0 {
        return None;
    }
    if da >= 0.0 && db >= 0.0 {
        return Some((a, b));
    }
    let t = da / (da - db);
    let mid = a + (b - a) * t;
    if da < 0.0 { Some((mid, b)) } else { Some((a, mid)) }
}

/// 点 `p` 到二维线段 `[a, b]` 的最近距离与参数 `t ∈ [0, 1]`
#[inline]
pub(crate) fn point_to_segment_2d(p: Vec2, a: Vec2, b: Vec2) -> (f32, f32) {
    let ab = b - a;
    let len_sq = ab.x * ab.x + ab.y * ab.y;
    if len_sq <= 1e-8 {
        return ((p - a).length(), 0.0);
    }
    let pa = p - a;
    let t = ((pa.x * ab.x + pa.y * ab.y) / len_sq).clamp(0.0, 1.0);
    let closest = a + ab * t;
    ((p - closest).length(), t)
}

/// 三维线段 `[a, b]` 上离射线最近的点及线段参数 `t ∈ [0, 1]`
pub(crate) fn closest_point_on_segment_to_ray(ray: Ray, a: Vec3, b: Vec3) -> (Vec3, f32) {
    let d = b - a;
    let r = ray.direction;
    let w = a - ray.origin;
    let (dd, dr, rr) = (d.dot(d), d.dot(r), r.dot(r));
    if dd <= 1e-12 {
        return (a, 0.0);
    }
    let denom = dd * rr - dr * dr;
    let t = if denom.abs() <= 1e-9 * dd * rr {
        if (a - ray.origin).cross(r).length_squared() <= (b - ray.origin).cross(r).length_squared() {
            0.0
        } else {
            1.0
        }
    } else {
        ((dr * r.dot(w) - rr * d.dot(w)) / denom).clamp(0.0, 1.0)
    };
    (a + d * t, t)
}

/// 二维线段 `[a, b]` 是否与轴对齐矩形 `[min_x..=max_x, min_y..=max_y]` 相交（Liang-Barsky 精确裁剪）
pub(crate) fn segment_intersects_rect_2d(a: Vec2, b: Vec2, min_x: f32, max_x: f32, min_y: f32, max_y: f32) -> bool {
    let mut t0 = 0.0_f32;
    let mut t1 = 1.0_f32;
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let tests = [(-dx, a.x - min_x), (dx, max_x - a.x), (-dy, a.y - min_y), (dy, max_y - a.y)];
    for (p, q) in tests {
        if p.abs() <= 1e-8 {
            if q < 0.0 {
                return false;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return false;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return false;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    t0 <= t1
}

/// 计算某顶点的平均面法线（局部坐标）
pub(crate) fn vertex_avg_normal(mesh: &EditMesh, v: VertId) -> Vec3 {
    let Ok(faces) = mesh.vertex_faces(v) else { return Vec3::ZERO };
    let mut sum = Vec3::ZERO;
    for f in faces {
        if let Ok(n) = mesh.face_normal(f) {
            sum += n;
        }
    }
    sum.normalize_or_zero()
}

/// 计算某条边的平均邻面法线（局部坐标）
pub(crate) fn edge_avg_normal(mesh: &EditMesh, e: EdgeId) -> Vec3 {
    let Ok(faces) = mesh.edge_faces(e) else { return Vec3::ZERO };
    let mut sum = Vec3::ZERO;
    for f in faces {
        if let Ok(n) = mesh.face_normal(f) {
            sum += n;
        }
    }
    sum.normalize_or_zero()
}

/// 框选边时沿边取的段数
const BOX_EDGE_SAMPLES: usize = 8;
/// 框选面（只选看得见的）时框的长边上打多少条射线（短边按同样间距，间距至少 3 像素）
const BOX_FACE_GRID: f32 = 64.0;

/// 屏幕线段 `a→b` 落在矩形里的参数区间（裁剪），完全在外面返回 `None`
fn clip_segment_to_rect_2d(a: Vec2, b: Vec2, min_x: f32, max_x: f32, min_y: f32, max_y: f32) -> Option<(f32, f32)> {
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    let d = b - a;
    for (p, q) in [(-d.x, a.x - min_x), (d.x, max_x - a.x), (-d.y, a.y - min_y), (d.y, max_y - a.y)] {
        if p.abs() < 1e-9 {
            if q < 0.0 {
                return None;
            }
            continue;
        }
        let r = q / p;
        if p < 0.0 {
            t0 = t0.max(r);
        } else {
            t1 = t1.min(r);
        }
        if t0 > t1 {
            return None;
        }
    }
    Some((t0, t1))
}

/// 点是否在屏幕多边形里（奇偶规则）
fn point_in_polygon_2d(p: Vec2, poly: &[Vec2]) -> bool {
    let mut inside = false;
    let n = poly.len();
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + n - 1) % n]);
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            inside = !inside;
        }
    }
    inside
}

/// 计算世界点 `world_pt` 是否被节点自身网格遮挡
fn is_world_point_occluded_by_self(
    camera: &Camera3D,
    viewport_size: [f32; 2],
    screen_pt: Vec2,
    world_pt: Vec3,
    inv_world: Mat4,
    bvh: &EditMeshBvh,
) -> bool {
    let ray = camera.screen_to_ray(screen_pt, viewport_size);
    let local_origin = inv_world.transform_point3(ray.origin);
    let local_target = inv_world.transform_point3(world_pt);
    // 余量按屏幕两像素算（不按离相机距离的百分比：那样离远了薄的部分挡不住背后的点）
    let world_dist = (world_pt - ray.origin).length().max(1e-6);
    let margin_world = 2.0 * super::snap::world_units_per_pixel(world_pt, camera, viewport_size);
    bvh.is_point_occluded(local_origin, local_target, margin_world * (local_target - local_origin).length() / world_dist)
}

// ---- Scene3D 公开元素选择、编辑模式、拾取与框选接口 ----

impl Scene3D {
    /// 查询节点当前选中的子元素集合（点/边/面）
    pub fn element_selection(&self, node: NodeId) -> ElementSelection {
        self.lock().element_selections.get(&node).cloned().unwrap_or_default()
    }

    /// 设置节点的子元素选中集合（开启历史记录时记入撤销栈，且在节点处于编辑模式时自动更新编辑笼子）
    pub fn set_element_selection(&self, node: NodeId, selection: ElementSelection) {
        self.edit_scene(|s| {
            if !s.nodes.contains_key(&node) {
                return;
            }
            let current = s.element_selections.get(&node).cloned().unwrap_or_default();
            if current == selection {
                return;
            }
            if selection.is_empty() {
                s.element_selections.remove(&node);
            } else {
                s.element_selections.insert(node, selection.clone());
            }
            if s.history.is_some() {
                s.push_history(
                    "选择元素",
                    crate::history::SceneOp::SetElementSelection { node, before: current, after: selection },
                );
            }
            s.touch(Change::Overlays);
        });
    }

    /// 设置当前处于子元素编辑模式的节点与编辑模式：
    /// 传入 `(Some(node), ElementMode::Vertex | Edge | Face)` 时仅该节点绘制编辑笼子；
    /// 传入 `(None, _)` 或 `ElementMode::Object` 时退出编辑模式并释放编辑笼子资源（零开销）。
    pub fn set_edit_mode(&self, node: Option<NodeId>, mode: ElementMode) {
        let target = if mode.is_edit_mode() { node } else { None };
        let resolved_mode = if target.is_some() { mode } else { ElementMode::Object };
        self.edit_scene(|s| {
            let valid_target = target.filter(|id| s.nodes.contains_key(id));
            let final_mode = if valid_target.is_some() { resolved_mode } else { ElementMode::Object };
            if s.edit_target != valid_target || s.edit_mode != final_mode {
                s.edit_candidate = None;
                s.edit_target = valid_target;
                s.edit_mode = final_mode;
                s.touch(Change::Overlays);
            }
        });
    }

    /// 节点上被模型挡住的点、边此刻是否看得见：X 光着色，或编辑笼子开了穿透显示且这个节点正在编辑。
    /// 看不见的点、边不给点选和吸附
    pub(crate) fn hidden_elements_visible(&self, node: NodeId) -> bool {
        let s = self.lock();
        let view = crate::lock(&self.view_state);
        view.options.shading.unwrap_or(s.shading) == crate::ShadingMode::XRay
            || (view.options.show_overlays && s.edit_cage_style.xray && s.edit_target == Some(node))
    }

    /// 读取当前处于子元素编辑模式的节点与模式（未进入编辑模式时返回 `(None, ElementMode::Object)`）
    pub fn edit_mode(&self) -> (Option<NodeId>, ElementMode) {
        let s = self.lock();
        (s.edit_target, s.edit_mode)
    }

    /// 读取编辑笼子外观样式
    pub fn edit_cage_style(&self) -> EditCageStyle {
        self.lock().edit_cage_style
    }

    /// 设置编辑笼子外观样式（未进入编辑模式时不触发额外绘制开销）
    pub fn set_edit_cage_style(&self, style: EditCageStyle) {
        self.edit_scene(|s| {
            if s.edit_cage_style != style {
                s.edit_candidate = None;
                s.edit_cage_style = style;
                if s.edit_target.is_some() {
                    s.touch(Change::Overlays);
                }
            }
        });
    }

    pub(super) fn show_candidate(&self, candidate: Option<ElementHitKind>) {
        self.edit_scene(|s| {
            if s.edit_candidate != candidate {
                s.edit_candidate = candidate;
                s.touch(Change::Overlays);
            }
        });
    }

    /// 读取或锁外懒构建网格的 `(EditMesh, EditMeshBvh)` 缓存（网格变更后自动重建）
    pub(crate) fn edit_mesh_with_bvh(&self, mesh_id: MeshId) -> Option<(Arc<EditMesh>, Arc<EditMeshBvh>)> {
        let (key, cached_edit, cached_bvh, raw_data, map) = {
            let s = self.lock();
            let rec = s.meshes.get(&mesh_id)?;
            (
                rec.geometry_key(),
                rec.edit_mesh.as_ref().map(|src| Arc::clone(&src.mesh)),
                rec.edit_bvh.clone(),
                Arc::clone(&rec.data),
                rec.edit_mesh.as_ref().and_then(|src| src.faces.clone().or_else(|| src.layout.clone())),
            )
        };
        if let (Some(em), Some(bvh)) = (&cached_edit, &cached_bvh) {
            return Some((Arc::clone(em), Arc::clone(bvh)));
        }
        // 在场景锁外建 EditMesh 与按面 BVH，不阻塞渲染线程
        let edit_arc = cached_edit.unwrap_or_else(|| Arc::new(EditMesh::from_mesh(&raw_data)));
        let bvh_arc = cached_bvh.unwrap_or_else(|| Arc::new(match map {
            Some(map) => EditMeshBvh::from_surface(&map, &raw_data),
            None => EditMeshBvh::build(&edit_arc),
        }));
        {
            let mut s = self.lock();
            if let Some(rec) = s.meshes.get_mut(&mesh_id)
                && rec.geometry_key() == key
            {
                if rec.edit_mesh.is_none() {
                    rec.edit_mesh = Some(super::EditSource::new(Arc::clone(&edit_arc), super::NormalMode::default()));
                }
                if rec.edit_bvh.is_none() {
                    rec.edit_bvh = Some(Arc::clone(&bvh_arc));
                }
            }
        }
        Some((edit_arc, bvh_arc))
    }

    /// 在指定节点上拾取子元素（顶点、边或面）：
    /// - 顶点模式：按屏幕逻辑像素距离最近（容差 `tolerance_px`）；
    /// - 边模式：按屏幕上指针到投影线段的最近距离（容差 `tolerance_px`）；
    /// - 点、边被模型自身挡住时不算（X 光着色或编辑笼子穿透显示时看得见，照常能点到）；
    /// - 面模式：使用缓存的 [`EditMeshBvh`] 加速射线与多边形面精确求交。
    pub fn pick_element(
        &self,
        node: NodeId,
        ray: Ray,
        mode: ElementMode,
        tolerance_px: f32,
        camera: &Camera3D,
        viewport_size: [f32; 2],
    ) -> Option<ElementHit> {
        if !mode.is_edit_mode() || viewport_size[0] <= 1.0 || viewport_size[1] <= 1.0 {
            return None;
        }
        let mesh_id = self.lock().nodes.get(&node)?.mesh?;
        let world = self.world_matrix(node)?;
        let inv_world = world.inverse()?;
        let normal_mat = world.normal_matrix_mat4();
        let (edit_mesh, bvh) = self.edit_mesh_with_bvh(mesh_id)?;
        let see_through = self.hidden_elements_visible(node);

        match mode {
            ElementMode::Object => None,
            ElementMode::Face => {
                let local_origin = inv_world.transform_point3(ray.origin);
                let local_dir = inv_world.transform_vector3(ray.direction);
                let dir_len = local_dir.length();
                if dir_len <= 1e-8 {
                    return None;
                }
                let local_ray = Ray { origin: local_origin, direction: local_dir / dir_len };
                let (face, local_t, local_n) = bvh.intersect_face(local_ray, f32::INFINITY)?;
                let world_pt = world.transform_point3(local_ray.at(local_t));
                let world_dist = (world_pt - ray.origin).length();
                let world_n = normal_mat.transform_vector3(local_n).normalize_or_zero();
                Some(ElementHit {
                    kind: ElementHitKind::Face(face),
                    point: world_pt,
                    normal: world_n,
                    distance: world_dist,
                    screen_distance_px: 0.0,
                })
            }
            ElementMode::Vertex => {
                let pointer = ray_to_screen(ray, camera, viewport_size)?;
                let tol = tolerance_px.max(1.0);
                let mut best: Option<ElementHit> = None;
                let region = super::spatial::pointer_region(camera, viewport_size, world, pointer, tol);
                for v in edit_mesh.near_vertices(&region) {
                    let Some(local_p) = edit_mesh.vertex_position(v) else { continue };
                    let world_p = world.transform_point3(local_p);
                    let depth = (world_p - ray.origin).dot(ray.direction);
                    if depth <= 0.0 {
                        continue;
                    }
                    let Some(screen_p) = camera.world_to_screen(world_p, viewport_size) else { continue };
                    let dist_px = (screen_p - pointer).length();
                    if dist_px > tol {
                        continue;
                    }
                    let world_dist = (world_p - ray.origin).length();
                    let better = match best {
                        None => true,
                        Some(prev) => {
                            if (dist_px - prev.screen_distance_px).abs() > 1.0 {
                                dist_px < prev.screen_distance_px
                            } else {
                                world_dist < prev.distance
                            }
                        }
                    };
                    if better
                        && (see_through
                            || !is_world_point_occluded_by_self(camera, viewport_size, screen_p, world_p, inv_world, &bvh))
                    {
                        let local_n = vertex_avg_normal(&edit_mesh, v);
                        let world_n = normal_mat.transform_vector3(local_n).normalize_or_zero();
                        best = Some(ElementHit {
                            kind: ElementHitKind::Vertex(v),
                            point: world_p,
                            normal: world_n,
                            distance: world_dist,
                            screen_distance_px: dist_px,
                        });
                    }
                }
                best
            }
            ElementMode::Edge => {
                let pointer = ray_to_screen(ray, camera, viewport_size)?;
                let tol = tolerance_px.max(1.0);
                let mut best: Option<ElementHit> = None;
                let region = super::spatial::pointer_region(camera, viewport_size, world, pointer, tol);
                for e in edit_mesh.near_edges(&region) {
                    let Ok([u, v]) = edit_mesh.edge_vertices(e) else { continue };
                    let (Some(pa), Some(pb)) = (edit_mesh.vertex_position(u), edit_mesh.vertex_position(v)) else {
                        continue;
                    };
                    let wa = world.transform_point3(pa);
                    let wb = world.transform_point3(pb);
                    let Some((ca, cb)) = clip_segment_to_camera_near(camera, wa, wb) else { continue };
                    let (Some(sa), Some(sb)) = (camera.world_to_screen(ca, viewport_size), camera.world_to_screen(cb, viewport_size)) else {
                        continue;
                    };
                    let (dist_px, seg_t_2d) = point_to_segment_2d(pointer, sa, sb);
                    if dist_px > tol {
                        continue;
                    }
                    let (world_p, _) = closest_point_on_segment_to_ray(ray, wa, wb);
                    let screen_p = sa + (sb - sa) * seg_t_2d;
                    let world_dist = (world_p - ray.origin).length();
                    let better = match best {
                        None => true,
                        Some(prev) => {
                            if (dist_px - prev.screen_distance_px).abs() > 1.0 {
                                dist_px < prev.screen_distance_px
                            } else {
                                world_dist < prev.distance
                            }
                        }
                    };
                    if better
                        && (see_through
                            || !is_world_point_occluded_by_self(camera, viewport_size, screen_p, world_p, inv_world, &bvh))
                    {
                        let local_n = edge_avg_normal(&edit_mesh, e);
                        let world_n = normal_mat.transform_vector3(local_n).normalize_or_zero();
                        best = Some(ElementHit {
                            kind: ElementHitKind::Edge(e),
                            point: world_p,
                            normal: world_n,
                            distance: world_dist,
                            screen_distance_px: dist_px,
                        });
                    }
                }
                best
            }
        }
    }

    /// 在指定节点上按屏幕矩形框选子元素（支持 [`BoxSelectFilter::VisibleOnly`] 深度可见过滤与 [`BoxSelectFilter::XRay`] 穿透框选）
    #[allow(clippy::too_many_arguments)]
    pub fn pick_elements_box(
        &self,
        node: NodeId,
        mode: ElementMode,
        camera: &Camera3D,
        viewport_size: [f32; 2],
        rect_min: [f32; 2],
        rect_max: [f32; 2],
        filter: BoxSelectFilter,
    ) -> ElementSelection {
        let mut out = ElementSelection::new();
        if !mode.is_edit_mode() || viewport_size[0] <= 1.0 || viewport_size[1] <= 1.0 {
            return out;
        }
        let Some(mesh_id) = self.lock().nodes.get(&node).and_then(|n| n.mesh) else {
            return out;
        };
        let Some(world) = self.world_matrix(node) else { return out };
        let Some(inv_world) = world.inverse() else { return out };
        let Some((edit_mesh, bvh)) = self.edit_mesh_with_bvh(mesh_id) else {
            return out;
        };

        let min_x = rect_min[0].min(rect_max[0]);
        let max_x = rect_min[0].max(rect_max[0]);
        let min_y = rect_min[1].min(rect_max[1]);
        let max_y = rect_min[1].max(rect_max[1]);
        let in_rect = |p: Vec2| p.x >= min_x && p.x <= max_x && p.y >= min_y && p.y <= max_y;
        let region = super::spatial::region(camera, viewport_size, world, Vec2::new(min_x, min_y), Vec2::new(max_x, max_y));
        let check_visible = filter == BoxSelectFilter::VisibleOnly;

        match mode {
            ElementMode::Object => {}
            ElementMode::Vertex => {
                for v in edit_mesh.near_vertices(&region) {
                    let Some(lp) = edit_mesh.vertex_position(v) else { continue };
                    let wp = world.transform_point3(lp);
                    let Some(sp) = camera.world_to_screen(wp, viewport_size) else { continue };
                    if !in_rect(sp) {
                        continue;
                    }
                    if check_visible && is_world_point_occluded_by_self(camera, viewport_size, sp, wp, inv_world, &bvh) {
                        continue;
                    }
                    out.vertices.insert(v);
                }
            }
            ElementMode::Edge => {
                for e in edit_mesh.near_edges(&region) {
                    let Ok([u, v]) = edit_mesh.edge_vertices(e) else { continue };
                    let (Some(pa), Some(pb)) = (edit_mesh.vertex_position(u), edit_mesh.vertex_position(v)) else {
                        continue;
                    };
                    let wa = world.transform_point3(pa);
                    let wb = world.transform_point3(pb);
                    let Some((ca, cb)) = clip_segment_to_camera_near(camera, wa, wb) else { continue };
                    let (Some(sa), Some(sb)) = (camera.world_to_screen(ca, viewport_size), camera.world_to_screen(cb, viewport_size)) else {
                        continue;
                    };
                    if !segment_intersects_rect_2d(sa, sb, min_x, max_x, min_y, max_y) {
                        continue;
                    }
                    if check_visible {
                        // 先把边在屏幕上裁到框里那一段，再沿这段取点：框里有一处看得见就算
                        // （只看两端和中点会漏掉中间露出来的边，也会因为框外那头看得见而误选）
                        let (t0, t1) = clip_segment_to_rect_2d(sa, sb, min_x, max_x, min_y, max_y).unwrap_or((0.0, 1.0));
                        let any_vis = (0..=BOX_EDGE_SAMPLES).any(|k| {
                            let t = t0 + (t1 - t0) * (k as f32 / BOX_EDGE_SAMPLES as f32);
                            let sp = sa + (sb - sa) * t;
                            let (wp, _) = closest_point_on_segment_to_ray(camera.screen_to_ray(sp, viewport_size), ca, cb);
                            !is_world_point_occluded_by_self(camera, viewport_size, sp, wp, inv_world, &bvh)
                        });
                        if !any_vis {
                            continue;
                        }
                    }
                    out.edges.insert(e);
                }
            }
            ElementMode::Face => {
                // 只选看得见的：在框里按网格往屏幕打射线，每个采样点最前面的面就是看得见的面
                // （面露出一角、框整个画在一个大面里面也选得上）；下面逐面的判断再补上采样点之间的小面
                if check_visible {
                    let (w, h) = (max_x - min_x, max_y - min_y);
                    let step = (w.max(h) / BOX_FACE_GRID).max(3.0);
                    let (nx, ny) = ((w / step).ceil() as usize + 1, (h / step).ceil() as usize + 1);
                    for iy in 0..ny {
                        for ix in 0..nx {
                            let sp = Vec2::new((min_x + ix as f32 * step).min(max_x), (min_y + iy as f32 * step).min(max_y));
                            let ray = camera.screen_to_ray(sp, viewport_size);
                            let o = inv_world.transform_point3(ray.origin);
                            let d = inv_world.transform_vector3(ray.direction);
                            let len = d.length();
                            if len <= 1e-12 {
                                continue;
                            }
                            if let Some((f, _, _)) = bvh.intersect_face(Ray { origin: o, direction: d / len }, f32::INFINITY) {
                                out.faces.insert(f);
                            }
                        }
                    }
                }
                let mut candidates = Vec::new();
                bvh.query_bounds(|b| region.intersects_aabb(b), |entry| {
                    let start = entry.tri_start as usize;
                    for i in start..start + entry.tri_count as usize {
                        candidates.push((entry.face, i));
                    }
                });
                for (f, i) in candidates {
                    let tri = bvh.tris[i];
                    if out.faces.contains(&f) {
                        continue;
                    }
                    let wpts = tri.map(|p| world.transform_point3(p));
                    let sum = wpts[0] + wpts[1] + wpts[2];
                    let spts: Vec<_> = wpts.iter().filter_map(|&wp| camera.world_to_screen(wp, viewport_size)).collect();
                    let center_w = sum / wpts.len() as f32;
                    let center_s = camera.world_to_screen(center_w, viewport_size);
                    // 框整个落在面里面：框的角在面的屏幕多边形里
                    let rect_inside_face = spts.len() == wpts.len()
                        && [Vec2::new(min_x, min_y), Vec2::new(max_x, min_y), Vec2::new(min_x, max_y), Vec2::new(max_x, max_y)]
                            .into_iter()
                            .any(|c| point_in_polygon_2d(c, &spts));
                    let hit_rect = center_s.is_some_and(in_rect)
                        || rect_inside_face
                        || spts.iter().copied().any(in_rect)
                        || (0..wpts.len()).any(|i| {
                            let a = wpts[i];
                            let b = wpts[(i + 1) % wpts.len()];
                            let Some((ca, cb)) = clip_segment_to_camera_near(camera, a, b) else { return false };
                            let (Some(sa), Some(sb)) = (camera.world_to_screen(ca, viewport_size), camera.world_to_screen(cb, viewport_size)) else {
                                return false;
                            };
                            segment_intersects_rect_2d(sa, sb, min_x, max_x, min_y, max_y)
                        });
                    if !hit_rect {
                        continue;
                    }
                    if check_visible {
                        // 仅测试面心及向面心内缩的内部采样点，避免共享顶点把完全侧向/背面的相邻面误判为可见
                        let center_vis = center_s.is_some_and(|sp| {
                            in_rect(sp) && !is_world_point_occluded_by_self(camera, viewport_size, sp, center_w, inv_world, &bvh)
                        });
                        let interior_vis = wpts.iter().any(|&wp| {
                            let inner = center_w * 0.65 + wp * 0.35;
                            camera
                                .world_to_screen(inner, viewport_size)
                                .is_some_and(|sp| in_rect(sp) && !is_world_point_occluded_by_self(camera, viewport_size, sp, inner, inv_world, &bvh))
                        });
                        if !center_vis && !interior_vis {
                            continue;
                        }
                    }
                    out.faces.insert(f);
                }
            }
        }
        out
    }
}
