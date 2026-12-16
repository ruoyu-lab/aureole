//! 半边网格核心数据结构：带世代号的稳定句柄、槽位容器、低层增删原语、边界重连与拓扑不变量校验。

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasherDefault;

use crate::math::{Aabb, Vec3};

use super::EditError;

/// 网格内部表用的快速哈希：键都是小整数编号，用不着防碰撞攻击；默认哈希在十几万条边上能占掉细分一半的时间
#[derive(Clone, Copy, Default)]
pub(crate) struct FastHasher(u64);

impl FastHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl std::hash::Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.add(u64::from_le_bytes(word));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
}

/// 用 [`FastHasher`] 的哈希表
pub(crate) type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

/// 按半边槽位下标打记号的“走过没有”集合：每轮换一个记号值，不用清空，也不用哈希
pub(crate) struct HalfEdgeMarks {
    stamp: Vec<u32>,
    round: u32,
    count: usize,
}

impl HalfEdgeMarks {
    pub(crate) fn new(mesh: &EditMesh) -> Self {
        Self { stamp: vec![0; mesh.half_edges.slots.len()], round: 0, count: 0 }
    }

    /// 开始新的一轮：之前记下的全部作废
    pub(crate) fn begin(&mut self) {
        self.round = self.round.wrapping_add(1);
        if self.round == 0 {
            self.stamp.fill(0);
            self.round = 1;
        }
        self.count = 0;
    }

    /// 记下一条半边；这一轮已经记过（或编号越界）时返回 `false`
    #[inline]
    pub(crate) fn insert(&mut self, h: HalfEdgeId) -> bool {
        match self.stamp.get_mut(h.index as usize) {
            Some(s) if *s != self.round => {
                *s = self.round;
                self.count += 1;
                true
            }
            _ => false,
        }
    }

    #[inline]
    pub(crate) fn contains(&self, h: HalfEdgeId) -> bool {
        self.stamp.get(h.index as usize).is_some_and(|&s| s == self.round)
    }

    /// 这一轮记下了几条
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.count
    }
}

macro_rules! define_id {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name {
            pub(crate) index: u32,
            pub(crate) epoch: u32,
        }

        impl $name {
            /// 内部槽位下标（仅在同一次网格状态内有意义）
            #[inline]
            pub const fn index(self) -> u32 {
                self.index
            }

            /// 槽位世代号（元素被删除后旧编号的世代号自动失效，防止悬空引用）
            #[inline]
            pub const fn generation(self) -> u32 {
                self.epoch
            }

            #[inline]
            pub(crate) const fn from_raw(index: u32, epoch: u32) -> Self {
                Self { index, epoch }
            }
        }
    };
}

define_id!(VertId, "可编辑网格的顶点稳定编号（带世代号，删除后旧编号自动失效）");
define_id!(HalfEdgeId, "可编辑网格的半边稳定编号（带世代号，删除后旧编号自动失效）");
define_id!(EdgeId, "可编辑网格的无向边稳定编号（带世代号，对应一对互为对边的半边）");
define_id!(FaceId, "可编辑网格的多边形面稳定编号（带世代号，删除后旧编号自动失效）");

/// 带世代号的槽位
#[derive(Clone, Debug)]
pub(crate) struct Slot<T> {
    pub(crate) epoch: u32,
    pub(crate) value: Option<T>,
}

/// 带世代号的紧凑存储：删除后递增世代号，旧编号永不命中新元素
#[derive(Clone, Debug)]
pub(crate) struct Arena<T> {
    pub(crate) slots: Vec<Slot<T>>,
    pub(crate) free: Vec<u32>,
    pub(crate) len: usize,
}

impl<T> Default for Arena<T> {
    fn default() -> Self {
        Self { slots: Vec::new(), free: Vec::new(), len: 0 }
    }
}

impl<T> Arena<T> {
    pub(crate) fn insert(&mut self, value: T) -> (u32, u32) {
        self.len += 1;
        if let Some(idx) = self.free.pop() {
            let slot = &mut self.slots[idx as usize];
            slot.value = Some(value);
            (idx, slot.epoch)
        } else {
            let idx = self.slots.len() as u32;
            let epoch = 1;
            self.slots.push(Slot { epoch, value: Some(value) });
            (idx, epoch)
        }
    }

    #[inline]
    pub(crate) fn get(&self, idx: u32, epoch: u32) -> Option<&T> {
        let slot = self.slots.get(idx as usize)?;
        if slot.epoch == epoch { slot.value.as_ref() } else { None }
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, idx: u32, epoch: u32) -> Option<&mut T> {
        let slot = self.slots.get_mut(idx as usize)?;
        if slot.epoch == epoch { slot.value.as_mut() } else { None }
    }

    pub(crate) fn remove(&mut self, idx: u32, epoch: u32) -> Option<T> {
        let slot = self.slots.get_mut(idx as usize)?;
        if slot.epoch != epoch {
            return None;
        }
        let val = slot.value.take()?;
        self.len -= 1;
        // 递增世代号；到达 u32::MAX 时不再复用该槽位，保证旧编号永不复活
        if let Some(next_epoch) = slot.epoch.checked_add(1) {
            slot.epoch = next_epoch;
            self.free.push(idx);
        }
        Some(val)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (u32, u32, &T)> {
        self.slots.iter().enumerate().filter_map(|(i, s)| s.value.as_ref().map(|v| (i as u32, s.epoch, v)))
    }
}

/// 顶点内部记录
#[derive(Clone, Debug)]
pub(crate) struct VertRec {
    pub(crate) pos: Vec3,
    pub(crate) color: Option<[f32; 4]>,
    /// 从该顶点出发的一条代表半边（孤立顶点为 `None`）
    pub(crate) half_edge: Option<HalfEdgeId>,
}

/// 半边内部记录
#[derive(Clone, Debug)]
pub(crate) struct HalfEdgeRec {
    pub(crate) origin: VertId,
    pub(crate) twin: HalfEdgeId,
    pub(crate) next: HalfEdgeId,
    pub(crate) prev: HalfEdgeId,
    pub(crate) edge: EdgeId,
    pub(crate) face: Option<FaceId>,
    /// 该面角（loop）在 `origin` 处的贴图坐标
    pub(crate) uv: [f32; 2],
}

/// 无向边内部记录
#[derive(Clone, Debug)]
pub(crate) struct EdgeRec {
    pub(crate) half_edge: HalfEdgeId,
}

/// 面内部记录
#[derive(Clone, Debug)]
pub(crate) struct FaceRec {
    pub(crate) half_edge: HalfEdgeId,
    pub(crate) mat_slot: u32,
}

/// 规范化的无向顶点对键（用于 O(1) 查找边）
#[inline]
pub(crate) fn edge_key(a: VertId, b: VertId) -> (u32, u32) {
    if a.index <= b.index { (a.index, b.index) } else { (b.index, a.index) }
}

/// 可编辑半边网格：支持多边形面（3 个及以上顶点）、开放边界与面角贴图坐标。
///
/// 拓扑不变量在每次公开操作结束后恒成立：
/// - 每条半边的对边的对边是自身，且不等于自身；
/// - `next` 与 `prev` 互逆并构成封闭环，且 `he.next.origin == he.twin.origin`；
/// - 每个面的半边环至少包含 3 个互不相同的顶点，且环上每条半边的 `face` 都指向该面；
/// - 所有编号均带世代号，删除后不存在悬空引用。
#[derive(Clone, Debug, Default)]
pub struct EditMesh {
    pub(crate) verts: Arena<VertRec>,
    pub(crate) half_edges: Arena<HalfEdgeRec>,
    pub(crate) edges: Arena<EdgeRec>,
    pub(crate) faces: Arena<FaceRec>,
    /// 无向顶点槽位对 → 存活的边（保证两点间最多一条简单边）
    pub(crate) edge_map: FastMap<(u32, u32), EdgeId>,
    /// 非流形捏点或附带线边的顶点上的额外伞形代表半边（流形网格为空，零开销）
    pub(crate) extra_umbrellas: FastMap<VertId, Vec<HalfEdgeId>>,
    /// 内部变更计数器（用于 `Scene3D::edit_mesh` 快速判断是否发生修改）
    pub(crate) revision: u64,
    pub(super) spatial: super::spatial::SpatialIndex,
}

impl EditMesh {
    /// 创建一个空的可编辑网格
    pub fn new() -> Self {
        Self::default()
    }

    /// 预留容量：要加多少顶点、边、面（半边按边数的两倍），一次分配好，免得边加边扩容、哈希表反复重排
    pub(crate) fn reserve(&mut self, verts: usize, edges: usize, faces: usize) {
        self.verts.slots.reserve(verts);
        self.edges.slots.reserve(edges);
        self.half_edges.slots.reserve(edges * 2);
        self.faces.slots.reserve(faces);
        self.edge_map.reserve(edges);
    }

    /// 当前内部修改版本号（每次实际拓扑或几何修改递增）
    #[inline]
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    #[inline]
    pub(crate) fn bump_revision(&mut self) {
        self.spatial = Default::default();
        self.revision = self.revision.wrapping_add(1);
    }

    /// 估算该可编辑网格占用的内存字节数（供历史记录内存上限统计）
    pub fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.verts.slots.capacity() * std::mem::size_of::<Slot<VertRec>>()
            + self.verts.free.capacity() * std::mem::size_of::<u32>()
            + self.half_edges.slots.capacity() * std::mem::size_of::<Slot<HalfEdgeRec>>()
            + self.half_edges.free.capacity() * std::mem::size_of::<u32>()
            + self.edges.slots.capacity() * std::mem::size_of::<Slot<EdgeRec>>()
            + self.edges.free.capacity() * std::mem::size_of::<u32>()
            + self.faces.slots.capacity() * std::mem::size_of::<Slot<FaceRec>>()
            + self.faces.free.capacity() * std::mem::size_of::<u32>()
            + self.edge_map.capacity() * (std::mem::size_of::<(u32, u32)>() + std::mem::size_of::<EdgeId>() + 8)
            + self.extra_umbrellas.values().map(|v| v.capacity() * std::mem::size_of::<HalfEdgeId>() + 32).sum::<usize>()
    }

    // ---- 元素数量与存活检查 ----

    /// 存活顶点数
    #[inline]
    pub fn vertex_count(&self) -> usize {
        self.verts.len
    }

    /// 存活半边数（恒为 `2 * edge_count()`）
    #[inline]
    pub fn half_edge_count(&self) -> usize {
        self.half_edges.len
    }

    /// 存活边数
    #[inline]
    pub fn edge_count(&self) -> usize {
        self.edges.len
    }

    /// 存活面数
    #[inline]
    pub fn face_count(&self) -> usize {
        self.faces.len
    }

    /// 顶点编号是否仍然存活
    #[inline]
    pub fn contains_vertex(&self, v: VertId) -> bool {
        self.verts.get(v.index, v.epoch).is_some()
    }

    /// 半边编号是否仍然存活
    #[inline]
    pub fn contains_half_edge(&self, h: HalfEdgeId) -> bool {
        self.half_edges.get(h.index, h.epoch).is_some()
    }

    /// 边编号是否仍然存活
    #[inline]
    pub fn contains_edge(&self, e: EdgeId) -> bool {
        self.edges.get(e.index, e.epoch).is_some()
    }

    /// 面编号是否仍然存活
    #[inline]
    pub fn contains_face(&self, f: FaceId) -> bool {
        self.faces.get(f.index, f.epoch).is_some()
    }

    /// 返回所有存活顶点编号（按内部槽位升序）
    pub fn vertex_ids(&self) -> Vec<VertId> {
        self.verts.iter().map(|(i, g, _)| VertId::from_raw(i, g)).collect()
    }

    /// 返回所有存活半边编号（按内部槽位升序）
    pub fn half_edge_ids(&self) -> Vec<HalfEdgeId> {
        self.half_edges.iter().map(|(i, g, _)| HalfEdgeId::from_raw(i, g)).collect()
    }

    /// 返回所有存活边编号（按内部槽位升序）
    pub fn edge_ids(&self) -> Vec<EdgeId> {
        self.edges.iter().map(|(i, g, _)| EdgeId::from_raw(i, g)).collect()
    }

    /// 返回所有存活面编号（按内部槽位升序）
    pub fn face_ids(&self) -> Vec<FaceId> {
        self.faces.iter().map(|(i, g, _)| FaceId::from_raw(i, g)).collect()
    }

    // ---- 内部访问辅助 ----

    #[inline]
    pub(crate) fn vert(&self, v: VertId) -> Result<&VertRec, EditError> {
        self.verts.get(v.index, v.epoch).ok_or(EditError::InvalidVertex(v))
    }

    #[inline]
    pub(crate) fn vert_mut(&mut self, v: VertId) -> Result<&mut VertRec, EditError> {
        self.verts.get_mut(v.index, v.epoch).ok_or(EditError::InvalidVertex(v))
    }

    #[inline]
    pub(crate) fn he(&self, h: HalfEdgeId) -> Result<&HalfEdgeRec, EditError> {
        self.half_edges.get(h.index, h.epoch).ok_or(EditError::InvalidHalfEdge(h))
    }

    #[inline]
    pub(crate) fn he_mut(&mut self, h: HalfEdgeId) -> Result<&mut HalfEdgeRec, EditError> {
        self.half_edges.get_mut(h.index, h.epoch).ok_or(EditError::InvalidHalfEdge(h))
    }

    #[inline]
    pub(crate) fn edge_rec(&self, e: EdgeId) -> Result<&EdgeRec, EditError> {
        self.edges.get(e.index, e.epoch).ok_or(EditError::InvalidEdge(e))
    }

    #[inline]
    pub(crate) fn face_rec(&self, f: FaceId) -> Result<&FaceRec, EditError> {
        self.faces.get(f.index, f.epoch).ok_or(EditError::InvalidFace(f))
    }

    #[inline]
    pub(crate) fn face_rec_mut(&mut self, f: FaceId) -> Result<&mut FaceRec, EditError> {
        self.faces.get_mut(f.index, f.epoch).ok_or(EditError::InvalidFace(f))
    }

    /// 半边的终点顶点（即 `twin.origin`）
    #[inline]
    pub(crate) fn he_dest(&self, h: HalfEdgeId) -> Result<VertId, EditError> {
        let twin = self.he(h)?.twin;
        Ok(self.he(twin)?.origin)
    }

    /// 查找连接 `u` 与 `v` 的无向边
    #[inline]
    pub fn find_edge(&self, u: VertId, v: VertId) -> Option<EdgeId> {
        if !self.contains_vertex(u) || !self.contains_vertex(v) || u == v {
            return None;
        }
        self.edge_map.get(&edge_key(u, v)).copied().filter(|&e| self.contains_edge(e))
    }

    /// 查找从 `u` 指向 `v` 的有向半边
    pub fn find_half_edge(&self, u: VertId, v: VertId) -> Option<HalfEdgeId> {
        let e = self.find_edge(u, v)?;
        let h = self.edge_rec(e).ok()?.half_edge;
        let hr = self.he(h).ok()?;
        if hr.origin == u {
            Some(h)
        } else {
            Some(hr.twin)
        }
    }

    // ---- 公开属性读写 ----

    /// 读取顶点位置
    pub fn vertex_position(&self, v: VertId) -> Option<Vec3> {
        self.verts.get(v.index, v.epoch).map(|r| r.pos)
    }

    /// 设置顶点位置（要求各分量为有限数）
    pub fn set_vertex_position(&mut self, v: VertId, pos: Vec3) -> Result<(), EditError> {
        if !is_finite_vec3(pos) {
            return Err(EditError::InvalidParameter("顶点坐标包含非有限数"));
        }
        let rec = self.vert_mut(v)?;
        rec.pos = pos;
        self.bump_revision();
        Ok(())
    }

    /// 读取顶点可选线性颜色
    pub fn vertex_color(&self, v: VertId) -> Option<Option<[f32; 4]>> {
        self.verts.get(v.index, v.epoch).map(|r| r.color)
    }

    /// 设置顶点可选线性颜色
    pub fn set_vertex_color(&mut self, v: VertId, color: Option<[f32; 4]>) -> Result<(), EditError> {
        if let Some(c) = color
            && !c.iter().all(|x| x.is_finite())
        {
            return Err(EditError::InvalidParameter("顶点颜色包含非有限数"));
        }
        let rec = self.vert_mut(v)?;
        rec.color = color;
        self.bump_revision();
        Ok(())
    }

    /// 批量平移一组顶点
    pub fn translate_vertices(&mut self, verts: &[VertId], delta: Vec3) -> Result<(), EditError> {
        if !is_finite_vec3(delta) {
            return Err(EditError::InvalidParameter("平移向量包含非有限数"));
        }
        let unique = dedup_verts(self, verts)?;
        for v in unique {
            self.vert_mut(v)?.pos += delta;
        }
        self.bump_revision();
        Ok(())
    }

    /// 读取面的材质槽编号
    pub fn face_mat_slot(&self, f: FaceId) -> Option<u32> {
        self.faces.get(f.index, f.epoch).map(|r| r.mat_slot)
    }

    /// 设置面的材质槽编号
    pub fn set_face_mat_slot(&mut self, f: FaceId, mat_slot: u32) -> Result<(), EditError> {
        self.face_rec_mut(f)?.mat_slot = mat_slot;
        self.bump_revision();
        Ok(())
    }

    /// 读取半边起点处的面角贴图坐标
    pub fn half_edge_uv(&self, h: HalfEdgeId) -> Option<[f32; 2]> {
        self.half_edges.get(h.index, h.epoch).map(|r| r.uv)
    }

    /// 设置半边起点处的面角贴图坐标
    pub fn set_half_edge_uv(&mut self, h: HalfEdgeId, uv: [f32; 2]) -> Result<(), EditError> {
        if !uv[0].is_finite() || !uv[1].is_finite() {
            return Err(EditError::InvalidParameter("贴图坐标包含非有限数"));
        }
        self.he_mut(h)?.uv = uv;
        self.bump_revision();
        Ok(())
    }

    /// 读取半边的基本连接信息：`(起点, 对边, 下一条, 所在面)`
    pub fn half_edge_info(&self, h: HalfEdgeId) -> Option<(VertId, HalfEdgeId, HalfEdgeId, Option<FaceId>)> {
        self.half_edges.get(h.index, h.epoch).map(|r| (r.origin, r.twin, r.next, r.face))
    }

    /// 读取半边所属的无向边
    pub fn half_edge_edge(&self, h: HalfEdgeId) -> Option<EdgeId> {
        self.half_edges.get(h.index, h.epoch).map(|r| r.edge)
    }

    /// 读取面的代表半边
    pub fn face_half_edge(&self, f: FaceId) -> Option<HalfEdgeId> {
        self.faces.get(f.index, f.epoch).map(|r| r.half_edge)
    }

    /// 计算网格所有存活顶点的轴对齐包围盒
    pub fn bounds(&self) -> Aabb {
        let mut aabb = Aabb::EMPTY;
        for (_, _, v) in self.verts.iter() {
            aabb.include(v.pos);
        }
        aabb
    }

    // ---- 底层构建与删除原语 ----

    /// 添加一个新顶点（无颜色）
    pub fn add_vertex(&mut self, pos: Vec3) -> VertId {
        let pos = if is_finite_vec3(pos) { pos } else { Vec3::ZERO };
        let (idx, epoch) = self.verts.insert(VertRec { pos, color: None, half_edge: None });
        self.bump_revision();
        VertId::from_raw(idx, epoch)
    }

    /// 添加一个带可选线性颜色的新顶点
    pub fn add_vertex_colored(&mut self, pos: Vec3, color: Option<[f32; 4]>) -> VertId {
        let pos = if is_finite_vec3(pos) { pos } else { Vec3::ZERO };
        let color = color.filter(|c| c.iter().all(|x| x.is_finite()));
        let (idx, epoch) = self.verts.insert(VertRec { pos, color, half_edge: None });
        self.bump_revision();
        VertId::from_raw(idx, epoch)
    }

    /// 确保无向边 `(u, v)` 存在并返回从 `u` 指向 `v` 的半边（仅内部构造使用，调用方须在批处理后调 `relink_boundaries`）
    pub(crate) fn ensure_half_edge(&mut self, u: VertId, v: VertId) -> Result<HalfEdgeId, EditError> {
        if u == v {
            return Err(EditError::DegenerateFace);
        }
        self.vert(u)?;
        self.vert(v)?;
        if let Some(h) = self.find_half_edge(u, v) {
            return Ok(h);
        }
        let dummy_he = HalfEdgeId::from_raw(0, 0);
        let dummy_e = EdgeId::from_raw(0, 0);
        let (h0_idx, h0_gen) = self.half_edges.insert(HalfEdgeRec {
            origin: u,
            twin: dummy_he,
            next: dummy_he,
            prev: dummy_he,
            edge: dummy_e,
            face: None,
            uv: [0.0, 0.0],
        });
        let h0 = HalfEdgeId::from_raw(h0_idx, h0_gen);
        let (h1_idx, h1_gen) = self.half_edges.insert(HalfEdgeRec {
            origin: v,
            twin: h0,
            next: h0,
            prev: h0,
            edge: dummy_e,
            face: None,
            uv: [0.0, 0.0],
        });
        let h1 = HalfEdgeId::from_raw(h1_idx, h1_gen);
        let (e_idx, e_gen) = self.edges.insert(EdgeRec { half_edge: h0 });
        let e = EdgeId::from_raw(e_idx, e_gen);

        if let Some(r0) = self.half_edges.get_mut(h0.index, h0.epoch) {
            r0.twin = h1;
            r0.next = h1;
            r0.prev = h1;
            r0.edge = e;
        }
        if let Some(r1) = self.half_edges.get_mut(h1.index, h1.epoch) {
            r1.edge = e;
        }
        self.edge_map.insert(edge_key(u, v), e);
        Ok(h0)
    }

    /// 添加一条游离边（两侧都无面）；若两点间已存在边则直接返回已有边
    pub fn add_wire_edge(&mut self, u: VertId, v: VertId) -> Result<EdgeId, EditError> {
        if u == v {
            return Err(EditError::InvalidParameter("边的两个端点不能相同"));
        }
        self.vert(u)?;
        self.vert(v)?;
        if let Some(e) = self.find_edge(u, v) {
            return Ok(e);
        }
        let h = self.ensure_half_edge(u, v)?;
        let e = self.he(h)?.edge;
        self.relink_boundaries();
        self.bump_revision();
        Ok(e)
    }

    /// 内部无重连加面（用于批量构面后再统一 `relink_boundaries`）
    pub(crate) fn add_face_raw(&mut self, corners: &[(VertId, [f32; 2])], mat_slot: u32) -> Result<FaceId, EditError> {
        let k = corners.len();
        if k < 3 {
            return Err(EditError::DegenerateFace);
        }
        // 校验顶点全部有效且无重复
        for i in 0..k {
            self.vert(corners[i].0)?;
            for j in (i + 1)..k {
                if corners[i].0 == corners[j].0 {
                    return Err(EditError::DegenerateFace);
                }
            }
        }
        // 预先检查所有有向边是否空闲（保证失败时不残留半创建的边）
        for i in 0..k {
            let u = corners[i].0;
            let v = corners[(i + 1) % k].0;
            if let Some(h) = self.find_half_edge(u, v)
                && self.he(h)?.face.is_some()
            {
                return Err(EditError::NonManifold("有向边已被另一个面占用，无法构成流形面".into()));
            }
        }
        // 分配/获取所有半边
        let mut hes = Vec::with_capacity(k);
        for i in 0..k {
            let u = corners[i].0;
            let v = corners[(i + 1) % k].0;
            hes.push(self.ensure_half_edge(u, v)?);
        }
        let (f_idx, f_gen) = self.faces.insert(FaceRec { half_edge: hes[0], mat_slot });
        let f = FaceId::from_raw(f_idx, f_gen);
        for i in 0..k {
            let h = hes[i];
            let next = hes[(i + 1) % k];
            let prev = hes[(i + k - 1) % k];
            let uv = corners[i].1;
            let rec = self.he_mut(h)?;
            rec.face = Some(f);
            rec.next = next;
            rec.prev = prev;
            rec.uv = [if uv[0].is_finite() { uv[0] } else { 0.0 }, if uv[1].is_finite() { uv[1] } else { 0.0 }];
        }
        Ok(f)
    }

    /// 按逆时针顶点及对应面角 UV 列表添加一个多边形面（3 个及以上顶点）。
    ///
    /// 若任一有向边已被其他面占用或顶点存在重复，返回 `Err` 且网格保持原样。
    pub fn add_face(&mut self, corners: &[(VertId, [f32; 2])], mat_slot: u32) -> Result<FaceId, EditError> {
        let f = self.add_face_raw(corners, mat_slot)?;
        self.relink_boundaries();
        self.bump_revision();
        Ok(f)
    }

    /// 内部移除一个面：将其半边的 `face` 置空，但不主动删除边（由调用方决定是否清理悬空边并调用 `relink_boundaries`）
    pub(crate) fn remove_face_raw(&mut self, f: FaceId) -> Result<Vec<EdgeId>, EditError> {
        let start = self.face_rec(f)?.half_edge;
        let mut hes = Vec::new();
        let mut cur = start;
        loop {
            hes.push(cur);
            cur = self.he(cur)?.next;
            if cur == start {
                break;
            }
        }
        let mut edges = Vec::with_capacity(hes.len());
        for h in hes {
            let rec = self.he_mut(h)?;
            rec.face = None;
            edges.push(rec.edge);
        }
        self.faces.remove(f.index, f.epoch);
        Ok(edges)
    }

    /// 内部移除一条无面边（要求两条半边的 `face` 均为 `None`）
    pub(crate) fn remove_free_edge_raw(&mut self, e: EdgeId) -> bool {
        let Ok(er) = self.edge_rec(e) else { return false };
        let h0 = er.half_edge;
        let Ok(r0) = self.he(h0) else { return false };
        let h1 = r0.twin;
        let Ok(r1) = self.he(h1) else { return false };
        if r0.face.is_some() || r1.face.is_some() {
            return false;
        }
        let key = edge_key(r0.origin, r1.origin);
        self.edge_map.remove(&key);
        self.edges.remove(e.index, e.epoch);
        self.half_edges.remove(h0.index, h0.epoch);
        self.half_edges.remove(h1.index, h1.epoch);
        true
    }

    /// 内部移除一个已无任何关联半边的孤立顶点
    pub(crate) fn remove_isolated_vert_raw(&mut self, v: VertId) {
        self.extra_umbrellas.remove(&v);
        self.verts.remove(v.index, v.epoch);
    }

    /// 重建所有边界半边（`face == None`）的 `next`/`prev` 闭合环、所有顶点的代表半边，
    /// 以及非流形捏点/线边顶点的额外伞形表。
    ///
    /// 数学保证：对任意顶点的每一条入边界半边 `h_in`，沿扇区逆行 `cur = cur.prev.twin`
    /// 直到 `cur.face.is_none()` 是 `in_b -> out_b` 的双射，因而所有边界环必闭合且无冲突。
    pub(crate) fn relink_boundaries(&mut self) {
        // 1. 为每条 face == None 的半边计算其 next
        let free_hes: Vec<HalfEdgeId> = self
            .half_edges
            .iter()
            .filter_map(|(i, g, r)| r.face.is_none().then_some(HalfEdgeId::from_raw(i, g)))
            .collect();

        let mut links: Vec<(HalfEdgeId, HalfEdgeId)> = Vec::with_capacity(free_hes.len());
        let max_steps = self.half_edges.len.max(1);
        for &h_in in &free_hes {
            // h_in 指向顶点 v = h_in.twin.origin
            let Some(twin) = self.half_edges.get(h_in.index, h_in.epoch).map(|r| r.twin) else {
                continue;
            };
            let mut cur = twin;
            let mut steps = 0;
            while let Some(r) = self.half_edges.get(cur.index, cur.epoch) {
                if r.face.is_none() {
                    break;
                }
                let prev = r.prev;
                let Some(prev_twin) = self.half_edges.get(prev.index, prev.epoch).map(|pr| pr.twin) else {
                    break;
                };
                cur = prev_twin;
                steps += 1;
                if steps > max_steps {
                    break;
                }
            }
            links.push((h_in, cur));
        }
        for (h_in, h_out) in links {
            if let Some(r) = self.half_edges.get_mut(h_in.index, h_in.epoch) {
                r.next = h_out;
            }
            if let Some(r) = self.half_edges.get_mut(h_out.index, h_out.epoch) {
                r.prev = h_in;
            }
        }

        // 2. 重建每个顶点的 representative half_edge 与多伞形表
        for slot in &mut self.verts.slots {
            if let Some(v) = slot.value.as_mut() {
                v.half_edge = None;
            }
        }
        self.extra_umbrellas.clear();

        // 每个顶点的出发半边按顶点槽位排好（计数排序，不用哈希表）
        let nv = self.verts.slots.len();
        let mut start = vec![0usize; nv + 1];
        for (_, _, r) in self.half_edges.iter() {
            if let Some(c) = start.get_mut(r.origin.index as usize + 1) {
                *c += 1;
            }
        }
        for i in 0..nv {
            start[i + 1] += start[i];
        }
        let mut fill = start.clone();
        let mut order = vec![HalfEdgeId::from_raw(0, 0); start[nv]];
        for (i, g, r) in self.half_edges.iter() {
            if let Some(at) = fill.get_mut(r.origin.index as usize) {
                order[*at] = HalfEdgeId::from_raw(i, g);
                *at += 1;
            }
        }

        let mut visited = HalfEdgeMarks::new(self);
        for vi in 0..nv {
            let hes = &order[start[vi]..start[vi + 1]];
            if hes.is_empty() {
                continue;
            }
            let v = VertId::from_raw(vi as u32, self.verts.slots[vi].epoch);
            // 优先选边界半边作为代表半边（常规半边约定）
            let primary = hes
                .iter()
                .copied()
                .find(|&h| self.half_edges.get(h.index, h.epoch).is_some_and(|r| r.face.is_none()))
                .unwrap_or(hes[0]);
            if let Some(vr) = self.verts.get_mut(v.index, v.epoch) {
                vr.half_edge = Some(primary);
            }
            // 检查是否所有出发半边都在 primary 所在的单伞形里
            visited.begin();
            self.mark_umbrella(primary, &mut visited);
            if visited.len() < hes.len() {
                let mut extras = Vec::new();
                for &h in hes {
                    if !visited.contains(h) {
                        extras.push(h);
                        self.mark_umbrella(h, &mut visited);
                    }
                }
                if !extras.is_empty() {
                    self.extra_umbrellas.insert(v, extras);
                }
            }
        }
    }

    pub(crate) fn mark_umbrella(&self, start: HalfEdgeId, visited: &mut HalfEdgeMarks) {
        let mut cur = start;
        let limit = self.half_edges.len.max(1);
        for _ in 0..limit {
            if !visited.insert(cur) {
                break;
            }
            let Some(r) = self.half_edges.get(cur.index, cur.epoch) else { break };
            let Some(pr) = self.half_edges.get(r.prev.index, r.prev.epoch) else { break };
            cur = pr.twin;
            if cur == start {
                break;
            }
        }
    }
}

#[inline]
pub(crate) fn is_finite_vec3(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

pub(crate) fn dedup_verts(mesh: &EditMesh, verts: &[VertId]) -> Result<Vec<VertId>, EditError> {
    if verts.is_empty() {
        return Err(EditError::EmptySelection);
    }
    let mut seen = HashSet::with_capacity(verts.len());
    let mut out = Vec::with_capacity(verts.len());
    for &v in verts {
        mesh.vert(v)?;
        if seen.insert(v) {
            out.push(v);
        }
    }
    Ok(out)
}

pub(crate) fn dedup_edges(mesh: &EditMesh, edges: &[EdgeId]) -> Result<Vec<EdgeId>, EditError> {
    if edges.is_empty() {
        return Err(EditError::EmptySelection);
    }
    let mut seen = HashSet::with_capacity(edges.len());
    let mut out = Vec::with_capacity(edges.len());
    for &e in edges {
        mesh.edge_rec(e)?;
        if seen.insert(e) {
            out.push(e);
        }
    }
    Ok(out)
}

pub(crate) fn dedup_faces(mesh: &EditMesh, faces: &[FaceId]) -> Result<Vec<FaceId>, EditError> {
    if faces.is_empty() {
        return Err(EditError::EmptySelection);
    }
    let mut seen = HashSet::with_capacity(faces.len());
    let mut out = Vec::with_capacity(faces.len());
    for &f in faces {
        mesh.face_rec(f)?;
        if seen.insert(f) {
            out.push(f);
        }
    }
    Ok(out)
}
