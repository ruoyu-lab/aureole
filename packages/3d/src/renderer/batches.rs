//! 这一帧画什么：按相机挑 LOD、视锥剔除、混合变形顶点、排好蒙皮矩阵，分成不透明、透射、半透明和投影几批。
//! 全在锁外面做（数据来自 [`FrameData`]）。

mod builder;
pub(crate) use builder::build_batches;

use crate::math::{Aabb, Mat4, Vec3};
use crate::pbr::{AlphaMode, ShadingMode};
use crate::renderer::frame::{FrameData, FrameInstanceBatch, FrameNode};
use crate::renderer::GpuState;
use crate::scene::{MaterialId, MeshId, NodeId, ShaderId};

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
