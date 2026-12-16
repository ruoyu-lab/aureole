//! 完整入镜的静态网格允许直接复用 GPU 生成的索引流。GPU 同时归约距离最近
//! 一次分级阈值的深度余量。只有已完成的同一代命令才可复用，不等待映射结果。
use super::*;
use crate::{Aabb, Mat4, ShaderId};

#[derive(PartialEq)]
struct Draw {
    key: Key,
    version: u64,
    world: Mat4,
    shader: Option<ShaderId>,
}

pub(super) struct View {
    draws: Vec<Draw>,
    camera: Camera3D,
    bounds: Aabb,
    height: u32,
    error: f32,
}

impl View {
    pub fn collect(
        frame: &FrameData,
        batches: &FrameBatches,
        meshes: &HashMap<MeshId, super::super::GpuMesh>,
        camera: &Camera3D,
        frustum: &Frustum,
        height: u32,
        error: f32,
    ) -> Option<Self> {
        let mut draws = Vec::new();
        let mut bounds = Aabb::EMPTY;
        for b in &batches.opaque {
            let Some((version, tree)) = frame.hierarchies.get(&b.mesh) else {
                continue;
            };
            if b.instance_count != 1 || b.has_morph || b.skinned {
                return None;
            }
            let mesh = meshes.get(&b.mesh)?;
            if mesh.version != *version || mesh.write_seq != 0 {
                return None;
            }
            // 临时实例槽中记录的是最终变换（含局部实例、父对象、浮动原点）。
            // 常驻批次不在这段数据中，仍交给 GPU 独立剔除。
            let base = b.first_instance as usize * super::super::INSTANCE_STRIDE as usize;
            let bytes = batches.instance_bytes.get(base..base + 64)?.as_chunks::<4>().0;
            let world = Mat4::from_cols(std::array::from_fn(|i| {
                std::array::from_fn(|j| f32::from_ne_bytes(bytes[4 * i + j]))
            }));
            let world_bounds = tree.bounds.transform(world);
            if !frustum.contains_aabb(world_bounds) {
                return None;
            }
            bounds = bounds.union(world_bounds);
            draws.push(Draw {
                key: (b.node, b.mesh, b.first_instance),
                version: *version,
                world,
                shader: b.shader,
            });
        }
        if draws.is_empty() {
            return None;
        }
        Some(Self {
            draws,
            camera: *camera,
            bounds,
            height,
            error,
        })
    }

    fn within(&self, next: &View, margin: f32) -> bool {
        if self.draws != next.draws
            || self.camera.projection != next.camera.projection
            || self.height != next.height
            || self.error != next.error
        {
            return false;
        }
        if self.camera == next.camera || self.error == 0. || matches!(self.camera.projection, Projection3D::Orthographic { .. }) {
            return true;
        }
        let center = self.bounds.center();
        let extent = self.bounds.half_extents();
        let direction = |c: &Camera3D| (c.target - c.position).normalize_or_zero();
        let a = direction(&self.camera);
        let b = direction(&next.camera);
        let delta = b - a;
        // 同一包围盒中任一点的视深变化都不会超过中心变化加上投影半径。
        let z0 = (center - self.camera.position).dot(a);
        let z1 = (center - next.camera.position).dot(b);
        let spread = extent.x * delta.x.abs() + extent.y * delta.y.abs() + extent.z * delta.z.abs();
        let roundoff = 32.
            * f32::EPSILON
            * (1. + center.length() + extent.length() + self.camera.position.length() + next.camera.position.length());
        (z0 - z1).abs() + spread + roundoff < margin
    }
}

pub(super) struct Cut {
    view: View,
    serial: u64,
    bytes: u64,
    topology: u64,
    triangles: u64,
}

impl Cut {
    pub fn record(view: View, serial: u64, stats: &GeometryStats, triangles: u64) -> Option<Self> {
        if view.draws.len() != stats.scheduled_instances as usize {
            return None;
        }
        Some(Self {
            view,
            serial,
            bytes: stats.hierarchy_bytes,
            topology: stats.topology_bytes,
            triangles,
        })
    }

    pub fn reuse(
        &self,
        next: &View,
        telemetry: &telemetry::Telemetry,
        stats: &mut GeometryStats,
        available: u64,
        scene_free: u64,
    ) -> Option<u64> {
        if self.bytes > available
            || self.bytes - self.topology > scene_free
            || !self.view.within(next, telemetry.margin(self.serial)?)
        {
            return None;
        }
        stats.hierarchy_bytes = self.bytes;
        stats.topology_bytes = self.topology;
        stats.scheduled_instances = self.view.draws.len() as u32;
        stats.reused_instances = stats.scheduled_instances;
        stats.full_detail_instances -= stats.scheduled_instances;
        telemetry.apply(stats);
        Some(self.triangles)
    }
}
