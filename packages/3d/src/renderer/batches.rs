//! 这一帧画什么：按相机挑 LOD、视锥剔除、混合变形顶点、排好蒙皮矩阵，分成不透明、透射、半透明和投影几批。
//! 全在锁外面做（数据来自 [`FrameData`]）。

use aureole::gpu::wgpu;

use crate::camera::Camera3D;
use crate::math::{Aabb, Frustum, Mat4, Vec3};
use crate::pbr::{AlphaMode, ShadingMode};
use crate::renderer::frame::{FrameData, FrameNode};
use crate::renderer::{GpuState, NodeMorphCache, create_buffer_init};
use crate::scene::{MaterialId, MeshId, NodeId, ShaderId};

pub(crate) struct DrawBatch {
    pub(crate) node: NodeId,
    pub(crate) mesh: MeshId,
    pub(crate) mat: MaterialId,
    /// 材质套的自定义着色器（能不能用画的时候再看）
    pub(crate) shader: Option<ShaderId>,
    pub(crate) double_sided: bool,
    pub(crate) skinned: bool,
    pub(crate) has_morph: bool,
    pub(crate) sort_dist_sq: f32,
    pub(crate) first_instance: u32,
    pub(crate) instance_count: u32,
}

pub(crate) struct ShadowBatch {
    pub(crate) node: NodeId,
    pub(crate) mesh: MeshId,
    pub(crate) skinned: bool,
    pub(crate) has_morph: bool,
    pub(crate) world_aabb: Option<Aabb>,
    pub(crate) first_instance: u32,
    pub(crate) instance_count: u32,
}

#[derive(Default)]
pub(crate) struct FrameBatches {
    pub(crate) opaque: Vec<DrawBatch>,
    pub(crate) transmission: Vec<DrawBatch>,
    pub(crate) blend: Vec<DrawBatch>,
    pub(crate) shadow: Vec<ShadowBatch>,
    pub(crate) instance_bytes: Vec<u8>,
    pub(crate) skin_bytes: Vec<u8>,
    pub(crate) culled: u32,
}

/// 场景里有没有要投影的光：没有时不排投影批次
pub(crate) fn any_shadow_casting_light(frame: &FrameData) -> bool {
    frame.directional_light.is_some_and(|l| l.cast_shadows && l.intensity > 1e-4)
        || frame.spot_lights.iter().any(|l| l.cast_shadows && l.intensity > 1e-4 && l.range > 1e-3)
        || frame.point_lights.iter().any(|l| l.cast_shadows && l.intensity > 1e-4 && l.range > 1e-3)
}

pub(crate) fn build_batches(
    gpu: &mut GpuState,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    frame: &FrameData,
    camera: &Camera3D,
    frustum: &Frustum,
) -> FrameBatches {
    let mut out = FrameBatches { instance_bytes: Vec::with_capacity(4096), ..FrameBatches::default() };
    let any_shadows = any_shadow_casting_light(frame);
    let mut instance_count_total = 0u32;
    let mut skin_matrix_count = 0u32;
    let mut live_morphs = std::collections::HashSet::new();

    for node in &frame.nodes {
        let Some(mesh_id) = pick_lod(gpu, node, camera.position) else { continue };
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
                let recreate = gpu.node_morphs.get(&node.id).is_none_or(|c| c.mesh_id != mesh_id || c.mesh_version != mesh_version);
                if recreate {
                    let bytes = data.evaluate_morph_vertex_bytes(weights);
                    let vertex_buf =
                        create_buffer_init(device, queue, "scene3d.morph_vb", &bytes, wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST);
                    gpu.node_morphs.insert(node.id, NodeMorphCache { mesh_id, mesh_version, weights: weights.clone(), vertex_buf });
                } else if let Some(cache) = gpu.node_morphs.get_mut(&node.id)
                    && cache.weights != *weights
                {
                    queue.write_buffer(&cache.vertex_buf, 0, &data.evaluate_morph_vertex_bytes(weights));
                    cache.weights.clone_from(weights);
                }
                true
            }
            _ => false,
        };

        // 蒙皮矩阵接在这一帧的蒙皮缓冲后面，实例里记下从第几个开始（加一，零表示没有蒙皮）
        let (skinned, skin_offset_plus_one) = if has_mesh_skin && !node.skin_palette.is_empty() {
            let offset = skin_matrix_count;
            for m in &node.skin_palette {
                m.write_bytes(&mut out.skin_bytes);
            }
            skin_matrix_count += node.skin_palette.len() as u32;
            (true, offset + 1)
        } else {
            (false, 0)
        };

        let local_sphere = local_bounds.bounding_sphere();
        // 蒙皮、变形的顶点可能跑出静态包围盒：只用放宽的包围球剔除
        let tight_aabb = !skinned && !has_active_morph;
        let first_vis = instance_count_total;
        let mut vis_count = 0u32;
        let mut accum_center = Vec3::ZERO;
        let mut single_world_aabb: Option<Aabb> = None;

        if node.instances.is_empty() {
            let mut ws = local_sphere.transform(node.world);
            if !tight_aabb {
                ws.radius = (ws.radius * 2.5).max(2.0);
            }
            let visible = if !node.frustum_cull {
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
                write_instance_bytes(&mut out.instance_bytes, node.world, [1.0; 4], skin_offset_plus_one, node.id.0, 0);
                vis_count = 1;
                instance_count_total += 1;
                accum_center = ws.center;
            } else {
                out.culled += 1;
            }
        } else {
            for (inst_idx, inst) in node.instances.iter().enumerate() {
                let m = node.world * inst.transform.to_mat4();
                let ws = local_sphere.transform(m);
                let visible = !node.frustum_cull
                    || (frustum.intersects_sphere(ws) && (!tight_aabb || frustum.intersects_aabb(local_bounds.transform(m))));
                if visible {
                    write_instance_bytes(&mut out.instance_bytes, m, inst.color, skin_offset_plus_one, node.id.0, inst_idx as u32 + 1);
                    vis_count += 1;
                    instance_count_total += 1;
                    accum_center += ws.center;
                }
            }
            if vis_count > 0 {
                accum_center = accum_center / vis_count as f32;
            } else {
                out.culled += 1;
            }
        }

        if vis_count > 0 {
            let is_xray = frame.shading == ShadingMode::XRay;
            let is_transmission =
                !is_xray && matches!(frame.shading, ShadingMode::Pbr | ShadingMode::WireframeOverlay) && transmission > 0.001;
            let is_blend = is_xray || (!is_transmission && matches!(alpha_mode, AlphaMode::Blend));
            let batch = DrawBatch {
                node: node.id,
                mesh: mesh_id,
                mat: node.mat,
                shader,
                double_sided: double_sided || is_xray,
                skinned,
                has_morph: has_active_morph,
                sort_dist_sq: (accum_center - camera.position).length_squared(),
                first_instance: first_vis,
                instance_count: vis_count,
            };
            if is_transmission {
                out.transmission.push(batch);
            } else if is_blend {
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
                    write_instance_bytes(&mut out.instance_bytes, node.world, [1.0; 4], skin_offset_plus_one, node.id.0, 0);
                } else {
                    for (inst_idx, inst) in node.instances.iter().enumerate() {
                        let m = node.world * inst.transform.to_mat4();
                        write_instance_bytes(&mut out.instance_bytes, m, inst.color, skin_offset_plus_one, node.id.0, inst_idx as u32 + 1);
                    }
                }
                instance_count_total += total;
                (start, total)
            };
            out.shadow.push(ShadowBatch {
                node: node.id,
                mesh: mesh_id,
                skinned,
                has_morph: has_active_morph,
                world_aabb,
                first_instance,
                instance_count,
            });
        }
    }

    gpu.node_morphs.retain(|id, _| live_morphs.contains(id));
    // 透射玻璃与半透明批次由远及近
    out.transmission.sort_by(|a, b| b.sort_dist_sq.total_cmp(&a.sort_dist_sq));
    out.blend.sort_by(|a, b| b.sort_dist_sq.total_cmp(&a.sort_dist_sq));
    out
}

/// 按相机距离挑网格：满足 `距离 >= min_distance` 的最高一档，没有就用主网格
fn pick_lod(gpu: &GpuState, node: &FrameNode, eye: Vec3) -> Option<MeshId> {
    if node.lods.is_empty() {
        return node.mesh;
    }
    let center = node.mesh.and_then(|id| gpu.meshes.get(&id)).map_or(Vec3::ZERO, |m| m.bounds.center());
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
    chosen
}

pub(crate) fn write_instance_bytes(out: &mut Vec<u8>, model: Mat4, color: [f32; 4], skin_offset_plus_one: u32, node_id: u32, inst_idx_plus_one: u32) {
    model.write_bytes(out);
    for f in color {
        out.extend_from_slice(&f.to_ne_bytes());
    }
    for u in [skin_offset_plus_one, node_id, inst_idx_plus_one, 0u32] {
        out.extend_from_slice(&u.to_ne_bytes());
    }
}
