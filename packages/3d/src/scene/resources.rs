//! 场景资源记录与增删改方法（网格、纹理、材质、自定义着色器、线段集、点集与骨骼蒙皮）。
//! 由 `scene/mod.rs` 拆出，保持主文件聚焦核心同步与查询。

use std::sync::Arc;
use crate::virtual_mesh::Hierarchy;

use aureole::gpu::UiTextureTarget;

use crate::scene::Change;
#[cfg(feature = "editing")]
use crate::editing::{EditSource, EditMeshBvh};
use crate::geometry::{MeshData, Vertex3D, compute_bounds};
#[cfg(feature = "editing")]
use crate::history::SceneOp;
use crate::lines::{LineSet, PointSet};
use crate::math::Aabb;
use crate::pbr::{Material3D, TextureData};
use crate::picking::MeshBvh;
use crate::shader::ShaderError;
use crate::streaming::{MeshFileSource, mesh_cpu_bytes};

use super::Scene3D;
use super::types::{LinesId, MaterialId, MeshId, PointsId, ShaderId, Skin3D, SkinId, TextureId, VertexRangeWrite};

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
    /// 缓存的可编辑半边网格与转换法线模式（保留多边形拓扑；外部替换或改写顶点时作废）
    #[cfg(feature = "editing")]
    pub(crate) edit_mesh: Option<EditSource>,
    #[cfg(feature = "editing")]
    pub(crate) evaluation: u64,
    #[cfg(feature = "editing")]
    pub(crate) deformation: crate::editing::deform::Deformation,
    /// 缓存的可编辑网格按面层次包围盒树（网格版本变动时清空，锁外按需懒构建）
    #[cfg(feature = "editing")]
    pub(crate) edit_bvh: Option<Arc<EditMeshBvh>>,
    /// 可重新加载的外部文件数据源（代码构建的网格为 `None`，显存预算下不降级）
    pub(crate) source: Option<MeshFileSource>,
    pub(crate) virtual_mesh: Option<crate::VirtualMesh>,
    pub(crate) hierarchy: Option<Arc<Hierarchy>>,
    /// 完整驻留时（CPU + GPU）的大致字节数估算，用于流式预算评估
    pub(crate) full_bytes_est: u64,
    /// 当前是否处于降级/未加载占位状态（顶点与索引已释放，仅保留包围盒）
    pub(crate) degraded: bool,
}

#[cfg(feature = "editing")]
#[derive(Clone)]
pub(crate) struct MeshStream {
    source: Option<MeshFileSource>,
    virtual_mesh: Option<crate::VirtualMesh>,
    hierarchy: Option<Arc<Hierarchy>>,
    degraded: bool,
    bytes: u64,
}

impl MeshRecord {
    #[cfg(feature = "editing")]
    pub(crate) fn stream(&self) -> Option<MeshStream> {
        (self.source.is_some() || self.virtual_mesh.is_some() || self.hierarchy.is_some()).then(|| MeshStream {
            source: self.source.clone(), virtual_mesh: self.virtual_mesh.clone(), hierarchy: self.hierarchy.clone(),
            degraded: self.degraded, bytes: self.full_bytes_est,
        })
    }

    #[cfg(feature = "editing")]
    pub(crate) fn restore_stream(&mut self, stream: Option<&MeshStream>) {
        self.source = stream.and_then(|s| s.source.clone());
        self.virtual_mesh = stream.and_then(|s| s.virtual_mesh.clone());
        self.hierarchy = stream.and_then(|s| s.hierarchy.clone());
        self.degraded = stream.is_some_and(|s| s.degraded);
        self.full_bytes_est = stream.map_or_else(|| mesh_cpu_bytes(&self.data).saturating_mul(2), |s| s.bytes);
    }

    // 修改后文件已无法还原当前内容，不允许预算回收覆盖用户的编辑。
    pub(crate) fn detach_stream(&mut self) {
        self.hierarchy = None;
        self.detach_paging();
    }

    fn detach_paging(&mut self) {
        self.source = None;
        self.virtual_mesh = None;
        self.degraded = false;
    }

    // 正向编辑与撤销、重做共用。分页根网格有自己的顶点编号，不能向它发送原始编号的局部写入。
    pub(crate) fn patch_vertices(&mut self, first: usize, updated: &[Vertex3D]) {
        let end = first + updated.len();
        let mut pages = self.virtual_mesh.take().filter(|v| v.in_memory());
        self.detach_paging();
        let data = Arc::make_mut(&mut self.data);
        data.vertices[first..end].copy_from_slice(updated);
        data.bounds = compute_bounds(&data.vertices);
        self.bvh = None;
        self.vertex_seq += 1;
        if let Some(asset) = &mut pages {
            asset.patch(self.data.clone(), first..end);
            self.virtual_mesh = pages;
            self.partial_writes.clear();
        } else {
            let mut bytes = Vec::with_capacity(updated.len() * Vertex3D::STRIDE as usize);
            for v in updated {
                v.write_bytes(&mut bytes);
            }
            self.push_write(first, false, bytes);
        }
    }

    pub(crate) fn from_parts(
        data: Arc<MeshData>,
        version: u64,
        #[cfg(feature = "editing")] edit_mesh: Option<EditSource>,
    ) -> Self {
        let cpu = mesh_cpu_bytes(&data);
        Self {
            data,
            version,
            write_seq: 0,
            vertex_seq: 0,
            partial_writes: Vec::new(),
            bvh: None,
            #[cfg(feature = "editing")]
            edit_mesh,
            #[cfg(feature = "editing")]
            edit_bvh: None,
            #[cfg(feature = "editing")]
            evaluation: 0,
            #[cfg(feature = "editing")]
            deformation: Default::default(),
            source: None,
            virtual_mesh: None,
            hierarchy: None,
            full_bytes_est: cpu.saturating_mul(2),
            degraded: false,
        }
    }

    pub(crate) fn raster_data(&self) -> &Arc<MeshData> {
        self.virtual_mesh.as_ref().map_or(&self.data,crate::VirtualMesh::root)
    }

    /// 包围盒层次结构按哪份几何建的：网格版本和改过顶点位置的局部写入次数（只改自定义数据不算）
    pub(crate) fn geometry_key(&self) -> (u64, u64) {
        (self.version, self.vertex_seq)
    }

    /// 记下一次局部写入（渲染按序号补写到 GPU 上；只留最近 64 次，落下更多时渲染整体重写）
    pub(crate) fn push_write(&mut self, first_vertex: usize, custom: bool, bytes: Vec<u8>) {
        self.write_seq += 1;
        self.partial_writes
            .push(VertexRangeWrite { seq: self.write_seq, first_vertex: first_vertex as u32, custom, bytes: bytes.into() });
        if self.partial_writes.len() > 64 {
            let excess = self.partial_writes.len() - 64;
            self.partial_writes.drain(0..excess);
        }
    }
}

/// 线段集、点集的记录：数据是共享的，版本变了渲染才重传
#[derive(Clone)]
pub(crate) struct ShapeRecord<T> {
    pub(crate) data: Arc<T>,
    pub(crate) version: u64,
}

#[derive(Clone)]
pub(crate) enum TextureSource {
    Static(TextureData),
    Ui(UiTextureTarget),
}

#[derive(Clone)]
pub(crate) struct TextureRecord {
    pub(crate) source: TextureSource,
    pub(crate) version: u64,
    /// 原始最高级分辨率与当前降级级数（`0` 为完整细节，`> 0` 表示已丢掉最高 `mip_drop` 级多级纹理）
    pub(crate) full_width: u32,
    pub(crate) full_height: u32,
    pub(crate) mip_drop: u32,
    pub(crate) full_compressed_bytes: Option<u64>,
}

impl TextureRecord {
    pub(crate) fn from_source(source: TextureSource, version: u64) -> Self {
        let (full_width, full_height, full_compressed_bytes) = match &source {
            TextureSource::Static(d) => (d.width, d.height, d.compressed.as_ref().map(|c| c.byte_len())),
            TextureSource::Ui(_) => (1, 1, None),
        };
        Self { source, version, full_width, full_height, mip_drop: 0, full_compressed_bytes }
    }
}

#[derive(Clone)]
pub(crate) struct MaterialRecord {
    pub(crate) mat: Material3D,
    pub(crate) version: u64,
}

/// 自定义着色器：源码（登记时校验过）和显卡上编译失败的原因
#[derive(Clone)]
pub(crate) struct ShaderRecord {
    pub(crate) source: Arc<str>,
    pub(crate) version: u64,
    pub(crate) gpu_error: Option<String>,
}

impl Scene3D {
    /// 登记一份网格数据并返回 [`MeshId`]
    pub fn add_mesh(&self, data: MeshData) -> MeshId {
        self.register_mesh(data, None, false)
    }

    /// 登记一个带外部文件/流式重载源的占位网格（初始不占顶点与显存，仅保留包围盒，靠近或可见时后台按需加载）
    pub fn add_streamed_mesh(
        &self,
        bounds: Aabb,
        loader: impl Fn() -> Result<MeshData, String> + Send + Sync + 'static,
    ) -> MeshId {
        let mut empty = MeshData::new(Vec::new(), Vec::new());
        empty.bounds = bounds;
        self.register_mesh(empty, Some(MeshFileSource::from_loader(loader)), true)
    }

    /// 登记一份已解析网格并附加可重载数据源（供文件导入模块使用，使显存预算紧张时可降级并后台恢复）
    #[allow(dead_code)]
    pub(crate) fn add_mesh_with_source(&self, data: MeshData, source: MeshFileSource) -> MeshId {
        self.register_mesh(data, Some(source), false)
    }

    /// 注册分页虚拟网格，节点与实例仍使用普通 MeshId。内存构建保留原网格用于
    /// CPU 查询与路径追踪，从归档打开的资产只以常驻根页作查询代理。
    pub fn add_virtual_mesh(&self, mesh: crate::VirtualMesh) -> MeshId {
        self.register_geometry(mesh.query_mesh(), None, false, Some(mesh), None)
    }

    /// 注册常驻分层网格。局部顶点修改保持拓扑，整网格替换会解除层次绑定。
    pub fn add_resident_mesh(&self, mesh: crate::ResidentMesh) -> MeshId {
        self.register_geometry(mesh.source, None, false, None, Some(mesh.hierarchy))
    }

    fn register_mesh(&self, data: MeshData, source: Option<MeshFileSource>, degraded: bool) -> MeshId {
        self.register_geometry(Arc::new(data), source, degraded, None, None)
    }

    fn register_geometry(
        &self, data: Arc<MeshData>, source: Option<MeshFileSource>, degraded: bool,
        asset: Option<crate::VirtualMesh>, hierarchy: Option<Arc<Hierarchy>>,
    ) -> MeshId {
        self.edit(|s| {
            let id = MeshId(s.alloc_id());
            let mut rec = MeshRecord::from_parts(
                data,
                s.next_version(),
                #[cfg(feature = "editing")]
                None,
            );
            rec.virtual_mesh = asset;
            rec.hierarchy = hierarchy;
            rec.source = source;
            rec.degraded = degraded;
            if degraded {
                rec.full_bytes_est = 64 * 1024;
            }
            #[cfg(feature = "editing")]
            if s.history.is_some() {
                s.push_history("添加网格", SceneOp::AddMesh {
                    id, data: rec.data.clone(), edit_mesh: None, stream: rec.stream(),
                });
            }
            s.meshes.insert(id, rec);
            s.touch(Change::Geometry);
            id
        })
    }

    /// 查询网格当前是否已加载驻留（未因流式预算卸载或尚在加载中）
    pub fn mesh_is_loaded(&self, id: MeshId) -> bool {
        self.lock().meshes.get(&id).is_some_and(|r| !r.degraded && !r.data.indices.is_empty())
    }

    /// 查询贴图当前的有效分辨率 `[width, height]`（显存预算降级时可能低于原始尺寸，恢复后回到原始尺寸）
    pub fn texture_current_size(&self, id: TextureId) -> Option<[u32; 2]> {
        self.lock().textures.get(&id).and_then(|r| match &r.source {
            TextureSource::Static(d) => Some([d.width, d.height]),
            TextureSource::Ui(_) => None,
        })
    }

    /// 整体替换网格数据并触发 GPU 缓冲重建（同时作废该网格的可编辑拓扑缓存）
    pub fn replace_mesh(&self, id: MeshId, data: MeshData) {
        self.edit(|s| {
            let v = s.next_version();
            if let Some(rec) = s.meshes.get_mut(&id) {
                #[cfg(feature = "editing")]
                let before_stream = rec.stream();
                rec.detach_stream();
                rec.full_bytes_est = mesh_cpu_bytes(&data).saturating_mul(2);
                let after = Arc::new(data);
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before_data = Arc::clone(&rec.data);
                    rec.deformation = Default::default();
                    let before_edit = rec.edit_mesh.take();
                    rec.data = Arc::clone(&after);
                    rec.version = v;
                    rec.partial_writes.clear();
                    rec.bvh = None;
                    rec.edit_bvh = None;
                    s.push_history(
                        "替换网格",
                        SceneOp::ReplaceMesh {
                            id,
                            before_stream,
                            before_data: Some(before_data),
                            before_edit,
                            after_data: Some(after),
                            after_edit: None,
                            bake: false,
                        },
                    );
                    s.touch(Change::Geometry);
                    return;
                }
                rec.data = after;
                rec.version = v;
                rec.partial_writes.clear();
                rec.bvh = None;
                #[cfg(feature = "editing")]
                {
                    rec.deformation = Default::default();
                    rec.edit_mesh = None;
                    rec.edit_bvh = None;
                }
                s.touch(Change::Geometry);
            }
        });
    }

    /// 移除网格（GPU 上的缓冲随后释放）；还挂着它的节点不再画出来
    pub fn remove_mesh(&self, id: MeshId) {
        self.edit(|s| {
            if let Some(rec) = s.meshes.remove(&id) {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    s.push_history("移除网格", SceneOp::RemoveMesh { id, stream: rec.stream(), data: rec.data, edit_mesh: rec.edit_mesh });
                }
                let _ = rec;
                s.touch(Change::Geometry);
            }
        });
    }

    /// 更新固定拓扑网格的一段顶点，同时作废可编辑拓扑缓存。
    /// 普通与 GPU 常驻网格只写变化的区间。内存分页网格更新相关页和祖先。
    /// 磁盘代理仅持有根页，直接编辑会解除分页。精确编辑请先用 [`crate::VirtualMesh::into_resident`]。
    pub fn update_mesh_vertices(&self, id: MeshId, first_vertex: usize, updated: &[Vertex3D]) {
        if updated.is_empty() {
            return;
        }
        self.edit(|s| {
            #[cfg(feature = "editing")]
            let has_hist = s.history.is_some();
            let Some(rec) = s.meshes.get_mut(&id) else { return };
            let end = first_vertex.saturating_add(updated.len());
            if end > rec.data.vertices.len() {
                return;
            }
            #[cfg(feature = "editing")]
            let hist = if has_hist {
                rec.deformation = Default::default();
                rec.edit_bvh = None;
                Some((rec.data.vertices[first_vertex..end].to_vec(), rec.edit_mesh.take()))
            } else {
                rec.deformation = Default::default();
                rec.edit_mesh = None;
                rec.edit_bvh = None;
                None
            };
            if rec.virtual_mesh.is_some() {
                rec.version = s.next_res_version;
                s.next_res_version += 1;
            }
            rec.patch_vertices(first_vertex, updated);
            #[cfg(feature = "editing")]
            if let Some((before, before_edit)) = hist {
                s.push_history(
                    "更新网格顶点",
                    SceneOp::UpdateMeshVertices { id, first_vertex, before, after: updated.to_vec(), before_edit },
                );
            }
            s.touch(Change::Geometry);
        });
    }

    /// 高频局部更新一段自定义顶点数据（[`MeshData::custom`]，比如每帧的仿真结果；只把这一段写进 GPU 上的缓冲）。
    /// 网格要先带着自定义数据登记（[`MeshData::with_custom`]）；超出顶点数时整段不写
    pub fn update_mesh_custom(&self, id: MeshId, first_vertex: usize, updated: &[[f32; 4]]) {
        if updated.is_empty() {
            return;
        }
        self.edit(|s| {
            #[cfg(feature = "editing")]
            let has_hist = s.history.is_some();
            let Some(rec) = s.meshes.get_mut(&id) else { return };
            let end = first_vertex.saturating_add(updated.len());
            if rec.data.custom.is_empty() || end > rec.data.vertices.len() {
                return;
            }
            #[cfg(feature = "editing")]
            let hist = if has_hist {
                let before_len = rec.data.custom.len();
                let before: Vec<[f32; 4]> = (first_vertex..end).map(|i| rec.data.custom.get(i).copied().unwrap_or([0.0; 4])).collect();
                Some((before_len, before))
            } else {
                None
            };
            rec.detach_paging();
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
            #[cfg(feature = "editing")]
            if let Some((before_len, before)) = hist {
                s.push_history(
                    "更新自定义顶点数据",
                    SceneOp::UpdateMeshCustom { id, first_vertex, before_len, before, after: updated.to_vec() },
                );
            }
            s.touch(Change::Geometry);
        });
    }

    /// 登记一张 2D 纹理并返回 [`TextureId`]（像素是共享的，不复制）
    pub fn add_texture(&self, data: TextureData) -> TextureId {
        self.edit(|s| {
            let id = TextureId(s.alloc_id());
            let v = s.next_version();
            let source = TextureSource::Static(data);
            #[cfg(feature = "editing")]
            if s.history.is_some() {
                s.push_history("添加纹理", SceneOp::AddTexture { id, source: source.clone() });
            }
            s.textures.insert(id, TextureRecord::from_source(source, v));
            s.touch(Change::Materials);
            id
        })
    }

    /// 登记一张由 Aureole 2D 界面驱动的 GPU 纹理并返回 [`TextureId`]：
    /// 绑到 [`Material3D::with_base_color_texture`] / [`Material3D::with_emissive_texture`] 就能贴在任意 3D 表面上，
    /// 配合 [`crate::Viewport3D::ui_surface`] 可以直接在 3D 表面上悬停、点击、拖滑块和滚动。
    pub fn add_ui_texture(&self, target: UiTextureTarget) -> TextureId {
        self.edit(|s| {
            let id = TextureId(s.alloc_id());
            let v = s.next_version();
            let source = TextureSource::Ui(target);
            #[cfg(feature = "editing")]
            if s.history.is_some() {
                s.push_history("添加界面纹理", SceneOp::AddTexture { id, source: source.clone() });
            }
            s.textures.insert(id, TextureRecord::from_source(source, v));
            s.touch(Change::Materials);
            id
        })
    }

    /// 移除纹理（GPU 上的纹理随后释放）；还用着它的材质退回默认白图
    pub fn remove_texture(&self, id: TextureId) {
        self.edit(|s| {
            if let Some(rec) = s.textures.remove(&id) {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    s.push_history("移除纹理", SceneOp::RemoveTexture { id, source: rec.source });
                }
                let _ = rec;
                s.touch(Change::Materials);
            }
        });
    }

    /// 登记一种物理材质并返回 [`MaterialId`]
    pub fn add_material3d(&self, mat: Material3D) -> MaterialId {
        self.edit(|s| {
            let id = MaterialId(s.alloc_id());
            let v = s.next_version();
            #[cfg(feature = "editing")]
            if s.history.is_some() {
                s.push_history("添加材质", SceneOp::AddMaterial { id, mat: mat.clone() });
            }
            s.materials.insert(id, MaterialRecord { mat, version: v });
            s.touch(Change::Materials);
            id
        })
    }

    /// 原地修改既有材质参数（仅在实际变更时递增版本号）
    pub fn update_material3d(&self, id: MaterialId, f: impl FnOnce(&mut Material3D)) {
        self.edit(|s| {
            let v = s.next_version();
            if let Some(rec) = s.materials.get_mut(&id) {
                let before = rec.mat.clone();
                f(&mut rec.mat);
                if rec.mat != before {
                    rec.version = v;
                    #[cfg(feature = "editing")]
                    if s.history.is_some() {
                        let after = rec.mat.clone();
                        s.push_history("修改材质", SceneOp::UpdateMaterial { id, before, after });
                    }
                    s.touch(Change::Materials);
                }
            }
        });
    }

    /// 移除材质；还用着它的节点改用场景默认材质。默认材质移除不了
    pub fn remove_material3d(&self, id: MaterialId) {
        self.edit(|s| {
            if id != s.default_mat
                && let Some(rec) = s.materials.remove(&id)
            {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    s.push_history("移除材质", SceneOp::RemoveMaterial { id, mat: rec.mat });
                }
                let _ = rec;
                s.touch(Change::Materials);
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
            let v = s.next_version();
            let arc: Arc<str> = source.into();
            #[cfg(feature = "editing")]
            if s.history.is_some() {
                s.push_history("添加着色器", SceneOp::AddShader { id, source: Arc::clone(&arc) });
            }
            s.shaders.insert(id, ShaderRecord { source: arc, version: v, gpu_error: None });
            s.touch(Change::Materials);
            id
        }))
    }

    /// 换掉自定义着色器的代码（边改边看）：校验不过时返回错误，原来的照常用
    pub fn replace_shader(&self, id: ShaderId, source: impl Into<String>) -> Result<(), ShaderError> {
        let source: String = source.into();
        crate::shader::validate(&source)?;
        self.edit(|s| {
            let v = s.next_version();
            if let Some(rec) = s.shaders.get_mut(&id)
                && *rec.source != *source
            {
                let after: Arc<str> = source.into();
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = Arc::clone(&rec.source);
                    rec.source = Arc::clone(&after);
                    rec.version = v;
                    rec.gpu_error = None;
                    s.push_history("替换着色器", SceneOp::ReplaceShader { id, before, after });
                    s.touch(Change::Materials);
                    return;
                }
                rec.source = after;
                rec.version = v;
                rec.gpu_error = None;
                s.touch(Change::Materials);
            }
        });
        Ok(())
    }

    /// 移除自定义着色器；用着它的材质改回标准着色
    pub fn remove_shader(&self, id: ShaderId) {
        self.edit(|s| {
            if let Some(rec) = s.shaders.remove(&id) {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    s.push_history("移除着色器", SceneOp::RemoveShader { id, source: rec.source });
                }
                let _ = rec;
                s.touch(Change::Materials);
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

    /// 登记一组线段并返回 [`LinesId`]（下标越界的线段去掉）
    pub fn add_lines(&self, lines: LineSet) -> LinesId {
        self.edit(|s| {
            let id = LinesId(s.alloc_id());
            let v = s.next_version();
            let arc = Arc::new(lines.sanitized());
            #[cfg(feature = "editing")]
            if s.history.is_some() {
                s.push_history("添加线段", SceneOp::AddLines { id, data: Arc::clone(&arc) });
            }
            s.lines.insert(id, ShapeRecord { data: arc, version: v });
            s.touch(Change::Geometry);
            id
        })
    }

    /// 整体替换线段（GPU 上的缓冲随后重传）
    pub fn replace_lines(&self, id: LinesId, lines: LineSet) {
        self.edit(|s| {
            let v = s.next_version();
            if let Some(rec) = s.lines.get_mut(&id) {
                let after = Arc::new(lines.sanitized());
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = Arc::clone(&rec.data);
                    rec.data = Arc::clone(&after);
                    rec.version = v;
                    s.push_history("替换线段", SceneOp::ReplaceLines { id, before, after });
                    s.touch(Change::Geometry);
                    return;
                }
                rec.data = after;
                rec.version = v;
                s.touch(Change::Geometry);
            }
        });
    }

    /// 移除线段集；还挂着它的线节点不再画
    pub fn remove_lines(&self, id: LinesId) {
        self.edit(|s| {
            if let Some(rec) = s.lines.remove(&id) {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    s.push_history("移除线段", SceneOp::RemoveLines { id, data: rec.data });
                }
                let _ = rec;
                s.touch(Change::Geometry);
            }
        });
    }

    /// 登记一组点并返回 [`PointsId`]
    pub fn add_points(&self, points: PointSet) -> PointsId {
        self.edit(|s| {
            let id = PointsId(s.alloc_id());
            let v = s.next_version();
            let arc = Arc::new(points.sanitized());
            #[cfg(feature = "editing")]
            if s.history.is_some() {
                s.push_history("添加点集", SceneOp::AddPoints { id, data: Arc::clone(&arc) });
            }
            s.points.insert(id, ShapeRecord { data: arc, version: v });
            s.touch(Change::Geometry);
            id
        })
    }

    /// 整体替换点集
    pub fn replace_points(&self, id: PointsId, points: PointSet) {
        self.edit(|s| {
            let v = s.next_version();
            if let Some(rec) = s.points.get_mut(&id) {
                let after = Arc::new(points.sanitized());
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = Arc::clone(&rec.data);
                    rec.data = Arc::clone(&after);
                    rec.version = v;
                    s.push_history("替换点集", SceneOp::ReplacePoints { id, before, after });
                    s.touch(Change::Geometry);
                    return;
                }
                rec.data = after;
                rec.version = v;
                s.touch(Change::Geometry);
            }
        });
    }

    /// 移除点集；还挂着它的点节点不再画
    pub fn remove_points(&self, id: PointsId) {
        self.edit(|s| {
            if let Some(rec) = s.points.remove(&id) {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    s.push_history("移除点集", SceneOp::RemovePoints { id, data: rec.data });
                }
                let _ = rec;
                s.touch(Change::Geometry);
            }
        });
    }

    /// 登记一套骨骼蒙皮绑定并返回 [`SkinId`]
    pub fn add_skin(&self, skin: Skin3D) -> SkinId {
        self.edit(|s| {
            let id = SkinId(s.alloc_id());
            #[cfg(feature = "editing")]
            if s.history.is_some() {
                s.push_history("添加蒙皮", SceneOp::AddSkin { id, skin: skin.clone() });
            }
            s.skins.insert(id, skin);
            s.touch(Change::Geometry);
            id
        })
    }
}
