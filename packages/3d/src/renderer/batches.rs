//! 这一帧画什么：按相机挑 LOD、视锥剔除、混合变形顶点、排好蒙皮矩阵，分成不透明、透射、半透明和投影几批。
//! 全在锁外面做（数据来自 [`FrameData`]）。

use std::collections::HashSet;

use aureole::gpu::wgpu;

use crate::camera::Camera3D;
use crate::math::{Aabb, Frustum, Mat4, Vec3};
use crate::pbr::{AlphaMode, ShadingMode};
use crate::renderer::frame::{FrameData, FrameInstanceBatch, FrameNode};
use crate::renderer::taa::{MotionHistory, write_prev_instance_bytes};
use crate::renderer::{GpuState, NodeMorphCache};
use crate::scene::{INSTANCE_BATCH_ID_BIT, InstancesId, MaterialId, MeshId, NodeId, ShaderId};

pub(super) struct DrawMode {
    pub(super) transmission: bool,
    pub(super) blend: bool,
    pub(super) double_sided: bool,
}

// 节点、独立实例与预热必须使用相同的通道及剔除规则。
pub(super) fn draw_mode(shading: ShadingMode, transmission: f32, alpha: AlphaMode, double_sided: bool) -> DrawMode {
    let xray = shading == ShadingMode::XRay;
    let transmission = matches!(shading, ShadingMode::Pbr | ShadingMode::WireframeOverlay) && transmission > 0.001;
    DrawMode {
        transmission,
        blend: xray || (!transmission && matches!(alpha, AlphaMode::Blend)),
        double_sided: double_sided || xray,
    }
}

pub(crate) struct DrawBatch {
    pub(crate) frustum_cull: bool,
    pub(crate) node: NodeId,
    pub(crate) mesh: MeshId,
    pub(crate) mat: MaterialId,
    /// 材质套的自定义着色器（能不能用画的时候再看）
    pub(crate) shader: Option<ShaderId>,
    pub(crate) double_sided: bool,
    pub(crate) skinned: bool,
    pub(crate) has_morph: bool,
    pub(crate) clippable: bool,
    pub(crate) outline_tag: u16,
    pub(crate) sort_dist_sq: f32,
    pub(crate) first_instance: u32,
    pub(crate) instance_count: u32,
}

pub(crate) struct ShadowBatch {
    pub(crate) node: NodeId,
    pub(crate) mesh: MeshId,
    pub(crate) mat: MaterialId,
    pub(crate) shader: Option<ShaderId>,
    pub(crate) skinned: bool,
    pub(crate) has_morph: bool,
    pub(crate) world_aabb: Option<Aabb>,
    pub(crate) first_instance: u32,
    pub(crate) instance_count: u32,
}

#[derive(Default)]
pub(crate) struct FrameBatches {
    #[cfg(feature="animation")]
    pub(super) animations:Vec<super::animation::Job>,
    pub(super) gpu_skin_bytes:u64,
    pub(super) morph_upload_bytes: u64,
    pub(super) rejected_animations:u32,
    pub(crate) opaque: Vec<DrawBatch>,
    pub(super) resident: Vec<super::resident::Batch>,
    pub(crate) transmission: Vec<DrawBatch>,
    pub(crate) transmission_ends: Vec<usize>,
    pub(crate) blend: Vec<DrawBatch>,
    pub(crate) shadow: Vec<ShadowBatch>,
    pub(crate) instance_bytes: Vec<u8>,
    pub(crate) skin_bytes: Vec<u8>,
    /// 仅在开启 TAA 运动矢量时填充，否则为空（零分配）
    pub(crate) prev_instance_bytes: Vec<u8>,
    pub(crate) prev_skin_bytes: Vec<u8>,
    pub(crate) culled: u32,
    pub(crate) has_outline: bool,
}

/// 场景里有没有要投影的光：没有时不排投影批次
pub(crate) fn any_shadow_casting_light(frame: &FrameData) -> bool {
    frame.directional_light.is_some_and(|l| l.cast_shadows && l.intensity > 1e-4)
        || frame.spot_lights.iter().any(|l| l.cast_shadows && l.intensity > 1e-4 && l.range > 1e-3)
        || frame.point_lights.iter().any(|l| l.cast_shadows && l.intensity > 1e-4 && l.range > 1e-3)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_batches(
    gpu: &mut GpuState,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    frame: &FrameData,
    camera: &Camera3D,
    frustum: &Frustum,
    use_lods: bool,
    hierarchy: Option<&super::hierarchy::Support>,
    mut motion: Option<&mut MotionHistory>,
    skip_nodes: Option<&HashSet<NodeId>>,
    skip_batches: Option<&HashSet<InstancesId>>,
    glass_layers: usize,
) -> FrameBatches {
    let mut glass_depths = Vec::new();
    let forward = (camera.target - camera.position).normalize_or_zero();
    let mut record_glass = |mode: &DrawMode, sphere: crate::math::BoundingSphere| {
        if glass_layers > 1 && mode.transmission {
            glass_depths.push((sphere.center - camera.position).dot(forward) - sphere.radius);
        }
    };
    let est_nodes = frame.nodes.len();
    let any_shadows = any_shadow_casting_light(frame);
    let track_motion = motion.is_some();
    let mut out = FrameBatches {
        opaque: Vec::with_capacity(est_nodes),
        shadow: if any_shadows { Vec::with_capacity(est_nodes) } else { Vec::new() },
        instance_bytes: Vec::with_capacity((est_nodes * 96).max(4096)),
        prev_instance_bytes: if track_motion { Vec::with_capacity((est_nodes * 80).max(4096)) } else { Vec::new() },
        ..FrameBatches::default()
    };
    let mut instance_count_total = 0u32;
    let mut skin_matrix_count = 0u32;
    let mut prev_skin_matrix_count = 0u32;
    let mut live_morphs = std::collections::HashSet::new();

    for node in &frame.nodes {
        if skip_nodes.is_some_and(|s| s.contains(&node.id)) {
            continue;
        }
        // 路径追踪固定使用主网格（LOD 0）；其上叠加选中轮廓和像素拾取时与之一致，不切到低模 LOD
        let mesh_id = if use_lods {
            pick_lod(gpu, node, camera.position)
        } else {
            node.mesh.or_else(|| node.lods.first().map(|l| l.mesh))
        };
        let Some(mesh_id) = mesh_id else { continue };
        let Some(gm) = gpu.meshes.get(&mesh_id) else { continue };
        if gm.index_count == 0 {
            continue;
        }
        let (local_bounds, mesh_version, has_mesh_skin) = (gm.bounds, gm.version, gm.skin_buf.is_some());
        let Some((transmission, alpha_mode, double_sided, shader)) =
            gpu.materials.get(&node.mat).map(|m| (m.cached.transmission, m.cached.alpha_mode, m.cached.double_sided, m.cached.shader))
        else {
            continue;
        };

        // 变形：权重或网格变了才重新混合顶点（只对主网格；切到别的 LOD 档时不变形）
        let has_active_morph = match &node.morph {
            Some((weights, data)) if node.mesh == Some(mesh_id) => {
                live_morphs.insert(node.id);
                let cache = gpu.node_morphs.entry(node.id).or_insert_with(|| NodeMorphCache::new(device, mesh_id, gm, data));
                if cache.mesh_id != mesh_id || cache.mesh_version != mesh_version || cache.retired {
                    *cache = NodeMorphCache::new(device, mesh_id, gm, data);
                }
                out.morph_upload_bytes += cache.update(device, queue, gm, data, weights, track_motion);
                true
            }
            _ => false,
        };

        // 蒙皮矩阵接在这一帧的蒙皮缓冲后面，实例里记下从第几个开始（加一，零表示没有蒙皮）
        let (skinned, skin_offset_plus_one, prev_skin_offset_plus_one) = if has_mesh_skin && !node.skin_palette.is_empty() {
            let offset = skin_matrix_count;
            for m in &node.skin_palette {
                m.write_bytes(&mut out.skin_bytes);
            }
            skin_matrix_count += node.skin_palette.len() as u32;
            let prev_off = if let Some(mh) = motion.as_deref_mut() {
                let p_off = prev_skin_matrix_count;
                let prev_pal = mh.prev_skin(node.id, &node.skin_palette);
                for m in prev_pal {
                    m.write_bytes(&mut out.prev_skin_bytes);
                }
                prev_skin_matrix_count += prev_pal.len() as u32;
                mh.record_skin(node.id, &node.skin_palette);
                p_off + 1
            } else {
                0
            };
            (true, offset + 1, prev_off)
        } else {
            (false, 0, 0)
        };

        let mode = draw_mode(frame.shading, transmission, alpha_mode, double_sided);
        let local_sphere = local_bounds.bounding_sphere();
        let has_custom_vertex = gpu.pbr.has_vertex_shader(shader);
        // 蒙皮、变形或自定义顶点着色器的顶点可能跑出静态包围盒：只用放宽的包围球剔除
        let tight_aabb = !skinned && !has_active_morph && !has_custom_vertex;
        // 变形可能把整个对象从视锥外带入画面，不能在动态边界更新前用静态球丢弃它。
        let cull = node.frustum_cull && (tight_aabb || !frame.hierarchies.contains_key(&mesh_id));
        let first_vis = instance_count_total;
        let mut vis_count = 0u32;
        let mut accum_center = Vec3::ZERO;
        let mut single_world_aabb: Option<Aabb> = None;

        if node.instances.is_empty() {
            let mut ws = local_sphere.transform(node.world);
            if !tight_aabb {
                ws.radius = (ws.radius * 2.5).max(2.0);
            }
            let visible = if !cull {
                if tight_aabb {
                    single_world_aabb = Some(local_bounds.transform(node.world));
                }
                true
            } else if frustum.intersects_sphere(ws) {
                if tight_aabb {
                    let wa = local_bounds.transform(node.world);
                    single_world_aabb = Some(wa);
                    frustum.intersects_aabb(wa)
                } else {
                    true
                }
            } else {
                false
            };
            if visible {
                write_instance_bytes(
                    &mut out.instance_bytes,
                    node.world,
                    [1.0; 4],
                    0,
                    skin_offset_plus_one,
                    node.id.0,
                    0,
                    node.clippable,
                    node.outline_tag,
                );
                if let Some(mh) = motion.as_deref_mut() {
                    let prev_m = mh.prev_model(node.id, 0, node.world);
                    write_prev_instance_bytes(&mut out.prev_instance_bytes, prev_m, prev_skin_offset_plus_one);
                    mh.record_instance(node.id, 0, node.world);
                }
                vis_count = 1;
                instance_count_total += 1;
                record_glass(&mode, ws);
                accum_center = ws.center;
            } else {
                if let Some(mh) = motion.as_deref_mut() {
                    mh.record_instance(node.id, 0, node.world);
                }
                out.culled += 1;
            }
        } else {
            for (inst_idx, inst) in node.instances.iter().enumerate() {
                let m = node.world * inst.transform.to_mat4();
                let ws = local_sphere.transform(m);
                let visible = !cull
                    || (frustum.intersects_sphere(ws) && (!tight_aabb || frustum.intersects_aabb(local_bounds.transform(m))));
                if visible {
                    write_instance_bytes(
                        &mut out.instance_bytes,
                        m,
                        inst.color,
                        inst.tile,
                        skin_offset_plus_one,
                        node.id.0,
                        inst_idx as u32 + 1,
                        node.clippable,
                        node.outline_tag,
                    );
                    if let Some(mh) = motion.as_deref_mut() {
                        let prev_m = mh.prev_model(node.id, inst_idx as u32 + 1, m);
                        write_prev_instance_bytes(&mut out.prev_instance_bytes, prev_m, prev_skin_offset_plus_one);
                        mh.record_instance(node.id, inst_idx as u32 + 1, m);
                    }
                    vis_count += 1;
                    instance_count_total += 1;
                    record_glass(&mode, ws);
                    accum_center += ws.center;
                } else if let Some(mh) = motion.as_deref_mut() {
                    mh.record_instance(node.id, inst_idx as u32 + 1, m);
                }
            }
            if vis_count > 0 {
                accum_center = accum_center / vis_count as f32;
            } else {
                out.culled += 1;
            }
        }

        if vis_count > 0 {
            if node.outline_tag != 0 {
                out.has_outline = true;
            }
            let batch = DrawBatch {
                frustum_cull: node.frustum_cull,
                node: node.id,
                mesh: mesh_id,
                mat: node.mat,
                shader,
                double_sided: mode.double_sided,
                skinned,
                has_morph: has_active_morph,
                clippable: node.clippable,
                outline_tag: node.outline_tag,
                sort_dist_sq: (accum_center - camera.position).length_squared(),
                first_instance: first_vis,
                instance_count: vis_count,
            };
            if mode.transmission {
                out.transmission.push(batch);
            } else if mode.blend {
                out.blend.push(batch);
            } else {
                out.opaque.push(batch);
            }
        }

        // 投影批次：视野外的物体也要投影，被剔掉的实例另写一份
        if any_shadows && node.cast_shadows && !matches!(alpha_mode, AlphaMode::Blend) && transmission < 0.85 {
            let world_aabb = if !tight_aabb {
                None
            } else if node.instances.is_empty() {
                Some(single_world_aabb.unwrap_or_else(|| local_bounds.transform(node.world)))
            } else {
                let mut combined = Aabb::EMPTY;
                for inst in node.instances.iter() {
                    combined = combined.union(local_bounds.transform(node.world * inst.transform.to_mat4()));
                }
                (!combined.is_empty()).then_some(combined)
            };
            let total = node.instances.len().max(1) as u32;
            let (first_instance, instance_count) = if vis_count == total {
                (first_vis, vis_count)
            } else {
                let start = instance_count_total;
                if node.instances.is_empty() {
                    write_instance_bytes(
                        &mut out.instance_bytes,
                        node.world,
                        [1.0; 4],
                        0,
                        skin_offset_plus_one,
                        node.id.0,
                        0,
                        node.clippable,
                        node.outline_tag,
                    );
                    if track_motion {
                        write_prev_instance_bytes(&mut out.prev_instance_bytes, node.world, 0);
                    }
                } else {
                    for (inst_idx, inst) in node.instances.iter().enumerate() {
                        let m = node.world * inst.transform.to_mat4();
                        write_instance_bytes(
                            &mut out.instance_bytes,
                            m,
                            inst.color,
                            inst.tile,
                            skin_offset_plus_one,
                            node.id.0,
                            inst_idx as u32 + 1,
                            node.clippable,
                            node.outline_tag,
                        );
                        if track_motion {
                            write_prev_instance_bytes(&mut out.prev_instance_bytes, m, 0);
                        }
                    }
                }
                instance_count_total += total;
                (start, total)
            };
            out.shadow.push(ShadowBatch {
                node: node.id,
                mesh: mesh_id,
                mat: node.mat,
                shader,
                skinned,
                has_morph: has_active_morph,
                world_aabb,
                first_instance,
                instance_count,
            });
        }
    }

    // 独立实例批次（CPU 路径：支持按每实例距离挑 LOD、视锥剔除、投影、剖切与拾取编码）
    for batch in &frame.instance_batches {
        if skip_batches.is_some_and(|s| s.contains(&batch.id)) {
            continue;
        }
        let Some((transmission, alpha_mode, double_sided, shader)) =
            gpu.materials.get(&batch.mat).map(|m| (m.cached.transmission, m.cached.alpha_mode, m.cached.double_sided, m.cached.shader))
        else {
            continue;
        };
        let encoded_id = batch.id.0 | INSTANCE_BATCH_ID_BIT;
        let synth_node = NodeId(encoded_id);
        let previous = motion.as_deref_mut().and_then(|mh| mh.record_batch(batch.id, &batch.transforms));
        let prev_model = |index: usize, current: Mat4| previous.and_then(|p| p.get(index)).map_or(current, |t| t.to_mat4());
        let has_cv = gpu.pbr.has_vertex_shader(shader);
        let filter = (batch.frustum_cull && !has_cv).then_some(frustum);
        let mode = draw_mode(frame.shading, transmission, alpha_mode, double_sided);

        // 若有 LOD，按实例归类到各自命中的网格；无 LOD 时直接走主网格快路径
        if use_lods && !batch.lods.is_empty() {
            let mut by_mesh: std::collections::BTreeMap<MeshId, Vec<(u32, Mat4, crate::math::BoundingSphere)>> = std::collections::BTreeMap::new();
            let base_center = gpu.meshes.get(&batch.mesh).map_or(Vec3::ZERO, |m| m.bounds.center());
            let bounds = std::iter::once(batch.mesh).chain(batch.lods.iter().map(|l| l.mesh))
                .filter_map(|mesh| gpu.meshes.get(&mesh)).fold(Aabb::EMPTY, |a, m| a.union(m.bounds));
            if bounds.is_empty() {
                continue;
            }
            let mut skipped = batch.transforms.len();
            for (inst_idx, tf) in batch.transforms.candidates(bounds.bounding_sphere(), filter) {
                skipped -= 1;
                let m = tf.to_mat4();
                let dist = (m.transform_point3(base_center) - camera.position).length();
                let lod_mesh = pick_batch_lod(gpu, batch, dist);
                let Some(gm) = gpu.meshes.get(&lod_mesh) else { continue };
                if gm.index_count == 0 {
                    continue;
                }
                let ws = gm.bounds.bounding_sphere().transform(m);
                let visible = !batch.frustum_cull || has_cv || (frustum.intersects_sphere(ws) && frustum.intersects_aabb(gm.bounds.transform(m)));
                if visible {
                    by_mesh.entry(lod_mesh).or_default().push((inst_idx as u32, m, ws));
                } else {
                    out.culled += 1;
                }
            }
            out.culled += skipped as u32;
            for (mesh_id, items) in by_mesh {
                let first_vis = instance_count_total;
                let mut accum_center = Vec3::ZERO;
                for (inst_idx, m, sphere) in &items {
                    write_instance_bytes(
                        &mut out.instance_bytes,
                        *m,
                        [1.0; 4],
                        0,
                        0,
                        encoded_id,
                        *inst_idx + 1,
                        batch.clippable,
                        0,
                    );
                    if track_motion {
                        let prev_m = prev_model(*inst_idx as usize, *m);
                        write_prev_instance_bytes(&mut out.prev_instance_bytes, prev_m, 0);
                    }
                    record_glass(&mode, *sphere);
                    accum_center += sphere.center;
                    instance_count_total += 1;
                }
                let vis_count = items.len() as u32;
                let draw_batch = DrawBatch {
                    frustum_cull: batch.frustum_cull,
                    node: synth_node,
                    mesh: mesh_id,
                    mat: batch.mat,
                    shader,
                    double_sided: mode.double_sided,
                    skinned: false,
                    has_morph: false,
                    clippable: batch.clippable,
                    outline_tag: 0,
                    sort_dist_sq: ((accum_center / vis_count as f32) - camera.position).length_squared(),
                    first_instance: first_vis,
                    instance_count: vis_count,
                };
                if mode.transmission {
                    out.transmission.push(draw_batch);
                } else if mode.blend {
                    out.blend.push(draw_batch);
                } else {
                    out.opaque.push(draw_batch);
                }
            }
            // 投影使用主网格（或最低级阴影网格）保证全量投影不缺角
            if any_shadows && batch.cast_shadows && !matches!(alpha_mode, AlphaMode::Blend) && transmission < 0.85
                && let Some(gm) = gpu.meshes.get(&batch.mesh)
                && gm.index_count > 0
            {
                let start = instance_count_total;
                let mut combined = Aabb::EMPTY;
                for (inst_idx, tf) in batch.transforms.iter().enumerate() {
                    let m = tf.to_mat4();
                    combined = combined.union(gm.bounds.transform(m));
                    write_instance_bytes(&mut out.instance_bytes, m, [1.0; 4], 0, 0, encoded_id, inst_idx as u32 + 1, batch.clippable, 0);
                    if track_motion {
                        write_prev_instance_bytes(&mut out.prev_instance_bytes, m, 0);
                    }
                }
                let total = batch.transforms.len() as u32;
                instance_count_total += total;
                out.shadow.push(ShadowBatch {
                    node: synth_node,
                    mesh: batch.mesh,
                    mat: batch.mat,
                    shader,
                    skinned: false,
                    has_morph: false,
                    world_aabb: (!has_cv && !combined.is_empty()).then_some(combined),
                    first_instance: start,
                    instance_count: total,
                });
            }
        } else {
            let Some(gm) = gpu.meshes.get(&batch.mesh) else { continue };
            if gm.index_count == 0 {
                continue;
            }
            #[cfg(feature="animation")]
            let palette=if gm.skin_buf.is_some() {out.animate(batch,device)}else{Default::default()};
            #[cfg(feature="animation")]
            let (skinned,palette_index,animated_bounds)=(palette.active(),|i,previous|palette.index(i,previous),batch.animation.as_ref().and_then(|a|a.bounds));
            #[cfg(not(feature="animation"))]
            let (skinned,palette_index,animated_bounds)=(false,|_:usize,_:bool|0u32,None);
            let has_cv=has_cv || (skinned && animated_bounds.is_none());
            let filter=if has_cv {None} else {filter};
            let local_bounds = animated_bounds.unwrap_or(gm.bounds);
            let local_sphere = local_bounds.bounding_sphere();
            let keep_slots = !gpu.pbr.has_vertex_shader(shader) && hierarchy.is_some_and(|support| {
                frame.hierarchies.get(&batch.mesh).is_some_and(|(_, tree)| {
                    support.keeps_slots(tree, batch.transforms.len(), gm.index_count, skinned)
                })
            });
            if (keep_slots || batch.transforms.len() >= super::resident::MIN_SLOTS) && !mode.blend && !mode.transmission
                && let Some(bounds) = (if keep_slots {
                    // 视锥和形变均在 GPU 判定。排序只需近似中心，不遍历变换表。
                    batch.transforms.get(0).map(|tf| local_bounds.transform(tf.to_mat4()))
                } else {
                    batch.transforms.visible_bounds(local_sphere, filter)
                })
            {
                let draw = DrawBatch {
                    frustum_cull: batch.frustum_cull,
                    node: synth_node, mesh: batch.mesh, mat: batch.mat, shader, double_sided: mode.double_sided,
                    skinned, has_morph: false, clippable: batch.clippable, outline_tag: 0,
                    sort_dist_sq: (bounds.center() - camera.position).length_squared(),
                    first_instance: 0, instance_count: batch.transforms.len() as u32,
                };
                let shadows = any_shadows && batch.cast_shadows && !matches!(alpha_mode, AlphaMode::Blend) && transmission < 0.85;
                out.add_resident(
                    batch, previous, draw, shadows, (!has_cv && !keep_slots).then_some(bounds),
                    #[cfg(feature = "animation")]
                    palette,
                );
                continue;
            }
            let first_vis = instance_count_total;
            let mut vis_count = 0u32;
            let mut accum_center = Vec3::ZERO;
            let mut skipped = batch.transforms.len();
            for (inst_idx, tf) in batch.transforms.candidates(local_sphere, filter) {
                skipped -= 1;
                let m = tf.to_mat4();
                let ws = local_sphere.transform(m);
                let visible = !batch.frustum_cull || has_cv || (frustum.intersects_sphere(ws) && frustum.intersects_aabb(local_bounds.transform(m)));
                if visible {
                    write_instance_bytes(
                        &mut out.instance_bytes,
                        m,
                        [1.0; 4],
                        0,
                        palette_index(inst_idx,false),
                        encoded_id,
                        inst_idx as u32 + 1,
                        batch.clippable,
                        0,
                    );
                    if track_motion {
                        let prev_m = prev_model(inst_idx, m);
                        write_prev_instance_bytes(&mut out.prev_instance_bytes, prev_m, palette_index(inst_idx,true));
                    }
                    vis_count += 1;
                    instance_count_total += 1;
                    record_glass(&mode, ws);
                    accum_center += ws.center;
                } else {
                    out.culled += 1;
                }
            }
            out.culled += skipped as u32;
            if vis_count > 0 {
                let draw_batch = DrawBatch {
                    frustum_cull: batch.frustum_cull,
                    node: synth_node,
                    mesh: batch.mesh,
                    mat: batch.mat,
                    shader,
                    double_sided: mode.double_sided,
                    skinned,
                    has_morph: false,
                    clippable: batch.clippable,
                    outline_tag: 0,
                    sort_dist_sq: ((accum_center / vis_count as f32) - camera.position).length_squared(),
                    first_instance: first_vis,
                    instance_count: vis_count,
                };
                if mode.transmission {
                    out.transmission.push(draw_batch);
                } else if mode.blend {
                    out.blend.push(draw_batch);
                } else {
                    out.opaque.push(draw_batch);
                }
            }
            if any_shadows && batch.cast_shadows && !matches!(alpha_mode, AlphaMode::Blend) && transmission < 0.85 {
                let total = batch.transforms.len() as u32;
                let mut combined = Aabb::EMPTY;
                for tf in batch.transforms.iter() {
                    combined = combined.union(local_bounds.transform(tf.to_mat4()));
                }
                let (first_instance, instance_count) = if vis_count == total {
                    (first_vis, vis_count)
                } else {
                    let start = instance_count_total;
                    for (inst_idx, tf) in batch.transforms.iter().enumerate() {
                        let m = tf.to_mat4();
                        write_instance_bytes(&mut out.instance_bytes, m, [1.0; 4], 0, palette_index(inst_idx,false), encoded_id, inst_idx as u32 + 1, batch.clippable, 0);
                        if track_motion {
                            write_prev_instance_bytes(&mut out.prev_instance_bytes, m, palette_index(inst_idx,true));
                        }
                    }
                    instance_count_total += total;
                    (start, total)
                };
                out.shadow.push(ShadowBatch {
                    node: synth_node,
                    mesh: batch.mesh,
                    mat: batch.mat,
                    shader,
                    skinned,
                    has_morph: false,
                    world_aabb: (!has_cv && !combined.is_empty()).then_some(combined),
                    first_instance,
                    instance_count,
                });
            }
        }
    }

    out.place_resident(instance_count_total);
    gpu.node_morphs.retain(|id, cache| {
        if live_morphs.contains(id) {return true;}
        // 解除表情的第一帧仍要使用上帧的变形位置来生成运动矢量。
        let keep = track_motion && !cache.retired;
        cache.retired = true;
        keep
    });
    // 透射玻璃与半透明批次由远及近
    super::refraction::partition(&mut out, &glass_depths, glass_layers);
    out.blend.sort_by(|a, b| b.sort_dist_sq.total_cmp(&a.sort_dist_sq));
    out
}

/// 按相机距离挑网格：满足 `距离 >= min_distance` 的最高一档，没有就用主网格；
/// 若选中档位因流式加载尚未驻留 GPU，自动回退到已驻留的最近一档细节层级，避免画面空缺
fn pick_lod(gpu: &GpuState, node: &FrameNode, eye: Vec3) -> Option<MeshId> {
    let ready = |id: MeshId| gpu.meshes.get(&id).is_some_and(|m| m.index_count > 0);
    if node.lods.is_empty() {
        return node.mesh;
    }
    let center = node
        .mesh
        .and_then(|id| gpu.meshes.get(&id))
        .or_else(|| node.lods.iter().find_map(|l| gpu.meshes.get(&l.mesh)))
        .map_or(Vec3::ZERO, |m| m.bounds.center());
    let dist = if node.instances.is_empty() {
        (node.world.transform_point3(center) - eye).length()
    } else {
        node.instances
            .iter()
            .map(|inst| ((node.world * inst.transform.to_mat4()).transform_point3(center) - eye).length_squared())
            .fold(f32::INFINITY, f32::min)
            .sqrt()
    };
    let mut chosen = node.mesh;
    let mut best_min = f32::NEG_INFINITY;
    for lod in &node.lods {
        if dist >= lod.min_distance && lod.min_distance >= best_min {
            best_min = lod.min_distance;
            chosen = Some(lod.mesh);
        }
    }
    if chosen.is_some_and(ready) {
        return chosen;
    }
    // 目标高细节档位尚未加载或已降级：退回到任意已驻留的低级 LOD
    node.lods
        .iter()
        .map(|l| l.mesh)
        .find(|&id| ready(id))
        .or_else(|| node.mesh.filter(|&id| ready(id)))
        .or(chosen)
}

fn pick_batch_lod(gpu: &GpuState, batch: &FrameInstanceBatch, dist: f32) -> MeshId {
    let ready = |id: MeshId| gpu.meshes.get(&id).is_some_and(|m| m.index_count > 0);
    let mut chosen = batch.mesh;
    let mut best_min = f32::NEG_INFINITY;
    for lod in &batch.lods {
        if dist >= lod.min_distance && lod.min_distance >= best_min {
            best_min = lod.min_distance;
            chosen = lod.mesh;
        }
    }
    if ready(chosen) {
        return chosen;
    }
    batch.lods.iter().map(|l| l.mesh).find(|&id| ready(id)).unwrap_or(chosen)
}

/// 实例标记里的贴图块编号（[`crate::InstanceData::tile`]）：第 3 到 15 位
pub(crate) fn tile_bits(tile: u16) -> u32 {
    u32::from(tile.min(crate::InstanceData::MAX_TILE)) << 3
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_instance_bytes(
    out: &mut Vec<u8>,
    model: Mat4,
    color: [f32; 4],
    tile: u16,
    skin_offset_plus_one: u32,
    node_id: u32,
    inst_idx_plus_one: u32,
    clippable: bool,
    outline_tag: u16,
) {
    let mut buf = [0u8; 96];
    let mut off = 0usize;
    for col in model.cols {
        for f in col {
            buf[off..off + 4].copy_from_slice(&f.to_ne_bytes());
            off += 4;
        }
    }
    for f in color {
        buf[off..off + 4].copy_from_slice(&f.to_ne_bytes());
        off += 4;
    }
    let flags = u32::from(clippable) | tile_bits(tile) | (u32::from(outline_tag) << 16);
    for u in [skin_offset_plus_one, node_id, inst_idx_plus_one, flags] {
        buf[off..off + 4].copy_from_slice(&u.to_ne_bytes());
        off += 4;
    }
    out.extend_from_slice(&buf);
}
