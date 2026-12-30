//! 把场景的节点和独立实例批次排成这一帧的绘制批次。

use std::collections::{BTreeMap, HashSet};

use aureole::gpu::wgpu;

use super::*;
use crate::camera::Camera3D;
use crate::math::{BoundingSphere, Frustum};
use crate::renderer::NodeMorphCache;
use crate::renderer::hierarchy::Support;
use crate::renderer::taa::{MotionHistory, write_prev_instance_bytes};
use crate::scene::{INSTANCE_BATCH_ID_BIT, InstanceTransforms, InstancesId};

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_batches(
    gpu: &mut GpuState,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    frame: &FrameData,
    camera: &Camera3D,
    frustum: &Frustum,
    use_lods: bool,
    hierarchy: Option<&Support>,
    mut motion: Option<&mut MotionHistory>,
    skip_nodes: Option<&HashSet<NodeId>>,
    skip_batches: Option<&HashSet<InstancesId>>,
    glass_layers: usize,
) -> FrameBatches {
    let mut b = BatchBuilder::new(frame, camera, frustum, motion.is_some(), glass_layers);
    for node in &frame.nodes {
        if !skip_nodes.is_some_and(|s| s.contains(&node.id)) {
            b.add_node(gpu, device, queue, node, use_lods, motion.as_deref_mut());
        }
    }
    // 独立实例批次（CPU 路径：支持按每实例距离挑 LOD、视锥剔除、投影、剖切与拾取编码）
    for batch in &frame.instance_batches {
        if skip_batches.is_some_and(|s| s.contains(&batch.id)) {
            continue;
        }
        let Some(look) = Look::of(gpu, frame, batch.mat) else { continue };
        let previous = motion.as_deref_mut().and_then(|mh| mh.record_batch(batch.id, &batch.transforms));
        // 若有 LOD，按实例归类到各自命中的网格；无 LOD 时直接走主网格快路径
        if use_lods && !batch.lods.is_empty() {
            b.add_lod_batch(gpu, batch, &look, previous);
        } else {
            b.add_batch(gpu, #[cfg(feature = "animation")] device, batch, &look, previous, hierarchy);
        }
    }
    b.finish(gpu)
}

/// 材质决定的画法
struct Look {
    transmission: f32,
    alpha_mode: AlphaMode,
    shader: Option<ShaderId>,
    /// 自定义着色器会挪顶点，静态的包围盒不可信
    moves_vertices: bool,
    mode: DrawMode,
}

impl Look {
    fn of(gpu: &GpuState, frame: &FrameData, mat: MaterialId) -> Option<Self> {
        let m = &gpu.materials.get(&mat)?.cached;
        Some(Self {
            transmission: m.transmission,
            alpha_mode: m.alpha_mode,
            shader: m.shader,
            moves_vertices: gpu.pbr.has_vertex_shader(m.shader),
            mode: draw_mode(frame.shading, m.transmission, m.alpha_mode, m.double_sided),
        })
    }

    /// 半透明和很透的玻璃不投影
    fn casts_shadow(&self) -> bool {
        !matches!(self.alpha_mode, AlphaMode::Blend) && self.transmission < 0.85
    }
}

/// 蒙皮矩阵从第几个开始（加一，零表示没有蒙皮）
#[derive(Clone, Copy, Default)]
struct SkinOffsets {
    current: u32,
    previous: u32,
}

/// 一个节点这一帧怎么画
struct NodeDraw<'a> {
    node: &'a FrameNode,
    look: Look,
    mesh: MeshId,
    bounds: Aabb,
    skinned: bool,
    skin: SkinOffsets,
    has_morph: bool,
    /// 顶点不会跑出静态包围盒
    tight_aabb: bool,
    cull: bool,
}

/// 留在画面里的实例
#[derive(Default)]
struct Visible {
    first: u32,
    count: u32,
    /// 各实例包围球中心的和
    center_sum: Vec3,
    /// 只有一个实例时，剔除顺带算出来的包围盒
    single_aabb: Option<Aabb>,
}

struct BatchBuilder<'a> {
    frame: &'a FrameData,
    camera: &'a Camera3D,
    frustum: &'a Frustum,
    forward: Vec3,
    glass_layers: usize,
    glass_depths: Vec<f32>,
    any_shadows: bool,
    track_motion: bool,
    out: FrameBatches,
    instances: u32,
    skin_matrices: u32,
    prev_skin_matrices: u32,
    live_morphs: HashSet<NodeId>,
}

impl<'a> BatchBuilder<'a> {
    fn new(frame: &'a FrameData, camera: &'a Camera3D, frustum: &'a Frustum, track_motion: bool, glass_layers: usize) -> Self {
        let est_nodes = frame.nodes.len();
        let any_shadows = any_shadow_casting_light(frame);
        Self {
            frame,
            camera,
            frustum,
            forward: (camera.target - camera.position).normalize_or_zero(),
            glass_layers,
            glass_depths: Vec::new(),
            any_shadows,
            track_motion,
            out: FrameBatches {
                opaque: Vec::with_capacity(est_nodes),
                shadow: if any_shadows { Vec::with_capacity(est_nodes) } else { Vec::new() },
                instance_bytes: Vec::with_capacity((est_nodes * 96).max(4096)),
                prev_instance_bytes: if track_motion { Vec::with_capacity((est_nodes * 80).max(4096)) } else { Vec::new() },
                ..FrameBatches::default()
            },
            instances: 0,
            skin_matrices: 0,
            prev_skin_matrices: 0,
            live_morphs: HashSet::new(),
        }
    }

    fn record_glass(&mut self, mode: &DrawMode, sphere: BoundingSphere) {
        if self.glass_layers > 1 && mode.transmission {
            self.glass_depths.push((sphere.center - self.camera.position).dot(self.forward) - sphere.radius);
        }
    }

    fn push_draw(&mut self, mode: &DrawMode, batch: DrawBatch) {
        if mode.transmission {
            self.out.transmission.push(batch);
        } else if mode.blend {
            self.out.blend.push(batch);
        } else {
            self.out.opaque.push(batch);
        }
    }

    fn add_node(
        &mut self,
        gpu: &mut GpuState,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        node: &FrameNode,
        use_lods: bool,
        mut motion: Option<&mut MotionHistory>,
    ) {
        // 路径追踪固定使用主网格（LOD 0）；其上叠加选中轮廓和像素拾取时与之一致，不切到低模 LOD
        let mesh = if use_lods {
            pick_lod(gpu, node, self.camera.position)
        } else {
            node.mesh.or_else(|| node.lods.first().map(|l| l.mesh))
        };
        let Some(mesh) = mesh else { return };
        let Some(gm) = gpu.meshes.get(&mesh) else { return };
        if gm.index_count == 0 {
            return;
        }
        let (bounds, has_mesh_skin) = (gm.bounds, gm.skin_buf.is_some());
        let Some(look) = Look::of(gpu, self.frame, node.mat) else { return };

        let has_morph = self.update_morph(gpu, device, queue, node, mesh);
        let skinned = has_mesh_skin && !node.skin_palette.is_empty();
        let skin = if skinned { self.write_skin(node, motion.as_deref_mut()) } else { SkinOffsets::default() };
        // 蒙皮、变形或自定义顶点着色器的顶点可能跑出静态包围盒：只用放宽的包围球剔除
        let tight_aabb = !skinned && !has_morph && !look.moves_vertices;
        // 变形可能把整个对象从视锥外带入画面，不能在动态边界更新前用静态球丢弃它。
        let cull = node.frustum_cull && (tight_aabb || !self.frame.hierarchies.contains_key(&mesh));
        let draw = NodeDraw { node, look, mesh, bounds, skinned, skin, has_morph, tight_aabb, cull };

        let visible =
            if node.instances.is_empty() { self.write_single(&draw, motion) } else { self.write_node_instances(&draw, motion) };
        if visible.count > 0 {
            let center = if node.instances.is_empty() { visible.center_sum } else { visible.center_sum / visible.count as f32 };
            self.out.has_outline |= node.outline_tag != 0;
            self.push_draw(
                &draw.look.mode,
                DrawBatch {
                    frustum_cull: node.frustum_cull,
                    node: node.id,
                    mesh,
                    mat: node.mat,
                    shader: draw.look.shader,
                    double_sided: draw.look.mode.double_sided,
                    skinned,
                    has_morph,
                    clippable: node.clippable,
                    outline_tag: node.outline_tag,
                    sort_dist_sq: (center - self.camera.position).length_squared(),
                    first_instance: visible.first,
                    instance_count: visible.count,
                },
            );
        } else {
            self.out.culled += 1;
        }
        if self.any_shadows && node.cast_shadows && draw.look.casts_shadow() {
            self.add_node_shadow(&draw, &visible);
        }
    }

    /// 变形：权重或网格变了才重新混合顶点（只对主网格；切到别的 LOD 档时不变形）
    fn update_morph(&mut self, gpu: &mut GpuState, device: &wgpu::Device, queue: &wgpu::Queue, node: &FrameNode, mesh: MeshId) -> bool {
        let (Some((weights, data)), Some(gm)) = (&node.morph, gpu.meshes.get(&mesh)) else { return false };
        if node.mesh != Some(mesh) {
            return false;
        }
        self.live_morphs.insert(node.id);
        let cache = gpu.node_morphs.entry(node.id).or_insert_with(|| NodeMorphCache::new(device, mesh, gm, data));
        if cache.mesh_id != mesh || cache.mesh_version != gm.version || cache.retired {
            *cache = NodeMorphCache::new(device, mesh, gm, data);
        }
        self.out.morph_upload_bytes += cache.update(device, queue, gm, data, weights, self.track_motion);
        true
    }

    /// 蒙皮矩阵接在这一帧的蒙皮缓冲后面，实例里记下从第几个开始
    fn write_skin(&mut self, node: &FrameNode, motion: Option<&mut MotionHistory>) -> SkinOffsets {
        let current = self.skin_matrices + 1;
        for m in &node.skin_palette {
            m.write_bytes(&mut self.out.skin_bytes);
        }
        self.skin_matrices += node.skin_palette.len() as u32;
        let Some(mh) = motion else { return SkinOffsets { current, previous: 0 } };
        let previous = self.prev_skin_matrices + 1;
        let prev_pal = mh.prev_skin(node.id, &node.skin_palette);
        for m in prev_pal {
            m.write_bytes(&mut self.out.prev_skin_bytes);
        }
        self.prev_skin_matrices += prev_pal.len() as u32;
        mh.record_skin(node.id, &node.skin_palette);
        SkinOffsets { current, previous }
    }

    /// 没有实例表的节点：自己就是唯一的实例
    fn write_single(&mut self, draw: &NodeDraw<'_>, motion: Option<&mut MotionHistory>) -> Visible {
        let &NodeDraw { node, bounds, skin, tight_aabb, cull, .. } = draw;
        let mut visible = Visible { first: self.instances, ..Visible::default() };
        let mut ws = bounds.bounding_sphere().transform(node.world);
        if !tight_aabb {
            ws.radius = (ws.radius * 2.5).max(2.0);
        }
        let mut shown = !cull || self.frustum.intersects_sphere(ws);
        if shown && tight_aabb {
            let aabb = bounds.transform(node.world);
            visible.single_aabb = Some(aabb);
            shown = !cull || self.frustum.intersects_aabb(aabb);
        }
        if shown {
            write_instance_bytes(
                &mut self.out.instance_bytes,
                node.world,
                [1.0; 4],
                0,
                skin.current,
                node.id.0,
                0,
                node.clippable,
                node.outline_tag,
            );
        }
        if let Some(mh) = motion {
            if shown {
                let prev_m = mh.prev_model(node.id, 0, node.world);
                write_prev_instance_bytes(&mut self.out.prev_instance_bytes, prev_m, skin.previous);
            }
            mh.record_instance(node.id, 0, node.world);
        }
        if shown {
            visible.count = 1;
            self.instances += 1;
            self.record_glass(&draw.look.mode, ws);
            visible.center_sum = ws.center;
        }
        visible
    }

    /// 带实例表的节点：逐个剔除
    fn write_node_instances(&mut self, draw: &NodeDraw<'_>, mut motion: Option<&mut MotionHistory>) -> Visible {
        let &NodeDraw { node, bounds, skin, tight_aabb, cull, .. } = draw;
        let sphere = bounds.bounding_sphere();
        let mut visible = Visible { first: self.instances, ..Visible::default() };
        for (inst_idx, inst) in node.instances.iter().enumerate() {
            let number = inst_idx as u32 + 1;
            let m = node.world * inst.transform.to_mat4();
            let ws = sphere.transform(m);
            let shown = !cull
                || (self.frustum.intersects_sphere(ws) && (!tight_aabb || self.frustum.intersects_aabb(bounds.transform(m))));
            if shown {
                write_instance_bytes(
                    &mut self.out.instance_bytes,
                    m,
                    inst.color,
                    inst.tile,
                    skin.current,
                    node.id.0,
                    number,
                    node.clippable,
                    node.outline_tag,
                );
            }
            if let Some(mh) = motion.as_deref_mut() {
                if shown {
                    let prev_m = mh.prev_model(node.id, number, m);
                    write_prev_instance_bytes(&mut self.out.prev_instance_bytes, prev_m, skin.previous);
                }
                mh.record_instance(node.id, number, m);
            }
            if shown {
                visible.count += 1;
                self.instances += 1;
                self.record_glass(&draw.look.mode, ws);
                visible.center_sum += ws.center;
            }
        }
        visible
    }

    /// 投影批次：视野外的物体也要投影，被剔掉的实例另写一份
    fn add_node_shadow(&mut self, draw: &NodeDraw<'_>, visible: &Visible) {
        let &NodeDraw { node, bounds, skin, tight_aabb, .. } = draw;
        let world_aabb = if !tight_aabb {
            None
        } else if node.instances.is_empty() {
            Some(visible.single_aabb.unwrap_or_else(|| bounds.transform(node.world)))
        } else {
            let mut combined = Aabb::EMPTY;
            for inst in node.instances.iter() {
                combined = combined.union(bounds.transform(node.world * inst.transform.to_mat4()));
            }
            (!combined.is_empty()).then_some(combined)
        };
        let total = node.instances.len().max(1) as u32;
        let (first_instance, instance_count) = if visible.count == total {
            (visible.first, visible.count)
        } else {
            let start = self.instances;
            let mut write = |m: Mat4, color: [f32; 4], tile: u16, number: u32| {
                write_instance_bytes(
                    &mut self.out.instance_bytes,
                    m,
                    color,
                    tile,
                    skin.current,
                    node.id.0,
                    number,
                    node.clippable,
                    node.outline_tag,
                );
                if self.track_motion {
                    write_prev_instance_bytes(&mut self.out.prev_instance_bytes, m, 0);
                }
            };
            if node.instances.is_empty() {
                write(node.world, [1.0; 4], 0, 0);
            } else {
                for (inst_idx, inst) in node.instances.iter().enumerate() {
                    write(node.world * inst.transform.to_mat4(), inst.color, inst.tile, inst_idx as u32 + 1);
                }
            }
            self.instances += total;
            (start, total)
        };
        self.out.shadow.push(ShadowBatch {
            node: node.id,
            mesh: draw.mesh,
            mat: node.mat,
            shader: draw.look.shader,
            skinned: draw.skinned,
            has_morph: draw.has_morph,
            world_aabb,
            first_instance,
            instance_count,
        });
    }

    /// 写独立批次的一个实例
    fn write_batch_instance(&mut self, batch: &FrameInstanceBatch, inst_idx: u32, model: Mat4, prev_model: impl FnOnce() -> Mat4, skin: SkinOffsets) {
        write_instance_bytes(
            &mut self.out.instance_bytes,
            model,
            [1.0; 4],
            0,
            skin.current,
            encoded_id(batch),
            inst_idx + 1,
            batch.clippable,
            0,
        );
        if self.track_motion {
            write_prev_instance_bytes(&mut self.out.prev_instance_bytes, prev_model(), skin.previous);
        }
    }

    /// 独立批次在一个网格上的绘制（`center` 是可见实例的平均中心）
    fn batch_draw(&self, batch: &FrameInstanceBatch, look: &Look, mesh: MeshId, skinned: bool, center: Vec3, first: u32, count: u32) -> DrawBatch {
        DrawBatch {
            frustum_cull: batch.frustum_cull,
            node: NodeId(encoded_id(batch)),
            mesh,
            mat: batch.mat,
            shader: look.shader,
            double_sided: look.mode.double_sided,
            skinned,
            has_morph: false,
            clippable: batch.clippable,
            outline_tag: 0,
            sort_dist_sq: (center - self.camera.position).length_squared(),
            first_instance: first,
            instance_count: count,
        }
    }

    /// 带 LOD 的独立批次：每个实例按距离归到命中的网格，再一个网格一批
    fn add_lod_batch(&mut self, gpu: &GpuState, batch: &FrameInstanceBatch, look: &Look, previous: Option<&InstanceTransforms>) {
        let has_cv = look.moves_vertices;
        let filter = (batch.frustum_cull && !has_cv).then_some(self.frustum);
        let mut by_mesh: BTreeMap<MeshId, Vec<(u32, Mat4, BoundingSphere)>> = BTreeMap::new();
        let base_center = gpu.meshes.get(&batch.mesh).map_or(Vec3::ZERO, |m| m.bounds.center());
        let bounds = std::iter::once(batch.mesh).chain(batch.lods.iter().map(|l| l.mesh))
            .filter_map(|mesh| gpu.meshes.get(&mesh)).fold(Aabb::EMPTY, |a, m| a.union(m.bounds));
        if bounds.is_empty() {
            return;
        }
        let mut skipped = batch.transforms.len();
        for (inst_idx, tf) in batch.transforms.candidates(bounds.bounding_sphere(), filter) {
            skipped -= 1;
            let m = tf.to_mat4();
            let dist = (m.transform_point3(base_center) - self.camera.position).length();
            let lod_mesh = pick_batch_lod(gpu, batch, dist);
            let Some(gm) = gpu.meshes.get(&lod_mesh) else { continue };
            if gm.index_count == 0 {
                continue;
            }
            let ws = gm.bounds.bounding_sphere().transform(m);
            let visible = !batch.frustum_cull
                || has_cv
                || (self.frustum.intersects_sphere(ws) && self.frustum.intersects_aabb(gm.bounds.transform(m)));
            if visible {
                by_mesh.entry(lod_mesh).or_default().push((inst_idx as u32, m, ws));
            } else {
                self.out.culled += 1;
            }
        }
        self.out.culled += skipped as u32;
        for (mesh, items) in by_mesh {
            let first = self.instances;
            let mut center_sum = Vec3::ZERO;
            for &(inst_idx, m, sphere) in &items {
                self.write_batch_instance(batch, inst_idx, m, || prev_model(previous, inst_idx as usize, m), SkinOffsets::default());
                self.record_glass(&look.mode, sphere);
                center_sum += sphere.center;
                self.instances += 1;
            }
            let count = items.len() as u32;
            let draw = self.batch_draw(batch, look, mesh, false, center_sum / count as f32, first, count);
            self.push_draw(&look.mode, draw);
        }
        // 投影使用主网格（或最低级阴影网格）保证全量投影不缺角
        if self.any_shadows && batch.cast_shadows && look.casts_shadow()
            && let Some(gm) = gpu.meshes.get(&batch.mesh)
            && gm.index_count > 0
        {
            let none = Visible { first: self.instances, ..Visible::default() };
            self.add_batch_shadow(batch, look, gm.bounds, false, !has_cv, &none, |_, _| 0);
        }
    }

    /// 独立批次的投影：全部实例都要画，画面里不全时另写一份
    fn add_batch_shadow(
        &mut self,
        batch: &FrameInstanceBatch,
        look: &Look,
        bounds: Aabb,
        skinned: bool,
        bounded: bool,
        visible: &Visible,
        palette_index: impl Fn(usize, bool) -> u32,
    ) {
        let total = batch.transforms.len() as u32;
        let mut combined = Aabb::EMPTY;
        for tf in batch.transforms.iter() {
            combined = combined.union(bounds.transform(tf.to_mat4()));
        }
        let (first_instance, instance_count) = if visible.count == total {
            (visible.first, visible.count)
        } else {
            let start = self.instances;
            for (inst_idx, tf) in batch.transforms.iter().enumerate() {
                let m = tf.to_mat4();
                let skin = SkinOffsets { current: palette_index(inst_idx, false), previous: palette_index(inst_idx, true) };
                self.write_batch_instance(batch, inst_idx as u32, m, || m, skin);
            }
            self.instances += total;
            (start, total)
        };
        self.out.shadow.push(ShadowBatch {
            node: NodeId(encoded_id(batch)),
            mesh: batch.mesh,
            mat: batch.mat,
            shader: look.shader,
            skinned,
            has_morph: false,
            world_aabb: (bounded && !combined.is_empty()).then_some(combined),
            first_instance,
            instance_count,
        });
    }

    /// 只有主网格的独立批次：量大的留在显存里整批画，其余逐个剔除
    fn add_batch(
        &mut self,
        gpu: &GpuState,
        #[cfg(feature = "animation")] device: &wgpu::Device,
        batch: &FrameInstanceBatch,
        look: &Look,
        previous: Option<&InstanceTransforms>,
        hierarchy: Option<&Support>,
    ) {
        let Some(gm) = gpu.meshes.get(&batch.mesh) else { return };
        if gm.index_count == 0 {
            return;
        }
        #[cfg(feature = "animation")]
        let palette = if gm.skin_buf.is_some() { self.out.animate(batch, device) } else { Default::default() };
        #[cfg(feature = "animation")]
        let (skinned, palette_index, animated_bounds) =
            (palette.active(), |i, previous| palette.index(i, previous), batch.animation.as_ref().and_then(|a| a.bounds));
        #[cfg(not(feature = "animation"))]
        let (skinned, palette_index, animated_bounds) = (false, |_: usize, _: bool| 0u32, None);
        let has_cv = look.moves_vertices || (skinned && animated_bounds.is_none());
        let filter = (batch.frustum_cull && !has_cv).then_some(self.frustum);
        let local_bounds = animated_bounds.unwrap_or(gm.bounds);
        let local_sphere = local_bounds.bounding_sphere();
        let shadows = self.any_shadows && batch.cast_shadows && look.casts_shadow();

        let keep_slots = !look.moves_vertices && hierarchy.is_some_and(|support| {
            self.frame.hierarchies.get(&batch.mesh).is_some_and(|(_, tree)| {
                support.keeps_slots(tree, batch.transforms.len(), gm.index_count, skinned)
            })
        });
        if (keep_slots || batch.transforms.len() >= crate::renderer::resident::MIN_SLOTS) && !look.mode.blend && !look.mode.transmission
            && let Some(bounds) = (if keep_slots {
                // 视锥和形变均在 GPU 判定。排序只需近似中心，不遍历变换表。
                batch.transforms.get(0).map(|tf| local_bounds.transform(tf.to_mat4()))
            } else {
                batch.transforms.visible_bounds(local_sphere, filter)
            })
        {
            let draw = self.batch_draw(batch, look, batch.mesh, skinned, bounds.center(), 0, batch.transforms.len() as u32);
            self.out.add_resident(
                batch, previous, draw, shadows, (!has_cv && !keep_slots).then_some(bounds),
                #[cfg(feature = "animation")]
                palette,
            );
            return;
        }

        let mut visible = Visible { first: self.instances, ..Visible::default() };
        let mut skipped = batch.transforms.len();
        for (inst_idx, tf) in batch.transforms.candidates(local_sphere, filter) {
            skipped -= 1;
            let m = tf.to_mat4();
            let ws = local_sphere.transform(m);
            let shown = !batch.frustum_cull
                || has_cv
                || (self.frustum.intersects_sphere(ws) && self.frustum.intersects_aabb(local_bounds.transform(m)));
            if shown {
                let skin = SkinOffsets { current: palette_index(inst_idx, false), previous: palette_index(inst_idx, true) };
                self.write_batch_instance(batch, inst_idx as u32, m, || prev_model(previous, inst_idx, m), skin);
                visible.count += 1;
                self.instances += 1;
                self.record_glass(&look.mode, ws);
                visible.center_sum += ws.center;
            } else {
                self.out.culled += 1;
            }
        }
        self.out.culled += skipped as u32;
        if visible.count > 0 {
            let center = visible.center_sum / visible.count as f32;
            let draw = self.batch_draw(batch, look, batch.mesh, skinned, center, visible.first, visible.count);
            self.push_draw(&look.mode, draw);
        }
        if shadows {
            self.add_batch_shadow(batch, look, local_bounds, skinned, !has_cv, &visible, palette_index);
        }
    }

    fn finish(self, gpu: &mut GpuState) -> FrameBatches {
        let Self { mut out, instances, live_morphs, track_motion, glass_depths, glass_layers, .. } = self;
        out.place_resident(instances);
        gpu.node_morphs.retain(|id, cache| {
            if live_morphs.contains(id) {
                return true;
            }
            // 解除表情的第一帧仍要使用上帧的变形位置来生成运动矢量。
            let keep = track_motion && !cache.retired;
            cache.retired = true;
            keep
        });
        // 透射玻璃与半透明批次由远及近
        crate::renderer::refraction::partition(&mut out, &glass_depths, glass_layers);
        out.blend.sort_by(|a, b| b.sort_dist_sq.total_cmp(&a.sort_dist_sq));
        out
    }
}

/// 独立批次借节点编号的空间，最高位标明是批次
fn encoded_id(batch: &FrameInstanceBatch) -> u32 {
    batch.id.0 | INSTANCE_BATCH_ID_BIT
}

fn prev_model(previous: Option<&InstanceTransforms>, index: usize, current: Mat4) -> Mat4 {
    previous.and_then(|p| p.get(index)).map_or(current, |t| t.to_mat4())
}
