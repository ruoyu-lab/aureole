//! 将层次截面映射成普通绘制批次，共用材质、阴影、拾取和运动历史。
mod arena;
mod cache;
mod cull;
mod feedback;
mod plan;

use super::{
    FrameData, GpuMesh, GpuState, Renderer3D,
    batches::{DrawBatch, FrameBatches},
};
use crate::{
    Camera3D, Frustum, GeometryBudget, GeometryStats, Mat4, MeshId, MeshletPage, NodeId, Scene3D, ShadingMode, VirtualMesh,
};
use aureole::gpu::{GpuFrameContext, wgpu};
use cache::Cache;
use plan::{Placement, Plan};
use std::{
    collections::HashMap,
    sync::{Arc, atomic::Ordering},
};

type Draw = (NodeId, MeshId);

#[derive(Default)]
pub(super) struct Geometry {
    pub stats: GeometryStats,
    usage: Option<Arc<super::resources::DetailUsage>>,
    pub extra_instances: u64,
    pub extra_draws: u32,
    cache: Cache,
    feedback: feedback::Feedback,
    snapshot: Option<plan::Snapshot>,
    dispatch: cull::Dispatch,
    aliases: Vec<MeshId>,
}

impl Geometry {
    pub fn retire(&mut self, meshes: &mut HashMap<MeshId, GpuMesh>) {
        for id in self.aliases.drain(..) {
            meshes.remove(&id);
        }
        self.stats = GeometryStats::default();
        self.extra_instances = 0;
        self.extra_draws = 0;
    }

    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, batch: &DrawBatch) -> bool {
        self.stats.gpu_meshlets != 0 && self.dispatch.draw(pass, batch)
    }
}

impl Renderer3D {
    /// 为该视口设置投影误差与几何页驻留上限。
    pub fn with_geometry_budget(mut self, budget: GeometryBudget) -> Self {
        self.set_geometry_budget(budget);
        self
    }

    /// 修改视口的几何细节预算，下一帧生效。
    pub fn set_geometry_budget(&mut self, mut budget: GeometryBudget) {
        if !budget.pixel_error.is_finite() {
            budget.pixel_error = GeometryBudget::default().pixel_error;
        }
        budget.pixel_error = budget.pixel_error.max(0.);
        budget.upload_bytes = if budget.upload_bytes == 0 {
            u64::MAX
        } else {
            budget.upload_bytes.max(4)
        };
        self.geometry_budget = budget;
    }

    /// 返回页读取失败的资产、页号与原因。失败区域继续使用已就绪的祖先。
    pub fn geometry_errors(&self) -> Vec<(MeshId, u32, String)> {
        self.gpu.as_ref().map_or_else(Vec::new, |g| g.geometry.cache.errors())
    }

    /// 数据源恢复后重新请求读取失败的页。
    pub fn retry_geometry_pages(&mut self) {
        if let Some(gpu) = &mut self.gpu {
            gpu.geometry.cache.retry();
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare(
    gpu: &mut GpuState,
    frame: &FrameData,
    batches: &mut FrameBatches,
    scene: &Scene3D,
    cx: &mut GpuFrameContext<'_>,
    camera: &Camera3D,
    height: u32,
    frustum: &Frustum,
    budget: GeometryBudget,
    uploads: &crate::streaming::uploads::FrameUploads,
    enabled: bool,
    staging: bool,
) {
    if frame.virtual_meshes.is_empty() {
        if !gpu.geometry.cache.empty() {
            gpu.geometry = Geometry::default();
        }
        return;
    }
    let mut stats = GeometryStats::default();
    let usage = gpu
        .geometry
        .usage
        .get_or_insert_with(|| crate::lock(&scene.shared.gpu).track_details())
        .clone();
    let available = scene.memory_budget().map_or(u64::MAX, |limit| {
        let others = scene.memory_stats().total_bytes.saturating_sub(usage.total());
        limit.saturating_sub(others)
    });
    let mut plan = Plan::collect(frame, gpu, camera, height, frustum, (budget, available));
    let grant = uploads.claim(budget.upload_bytes);
    let upload = grant.bytes;
    let state = &mut gpu.geometry;
    let masks = state.feedback.update(
        cx,
        frame,
        &mut plan,
        camera,
        frustum,
        height,
        budget.pixel_error,
        upload,
        enabled,
        &mut stats,
    );
    let plan = plan.resolve(
        frame,
        camera,
        height,
        frustum,
        budget.pixel_error,
        masks,
        &state.cache,
        &mut state.snapshot,
        &mut stats,
    );
    let decoded = state
        .cache
        .update(cx, &frame.virtual_meshes, plan, upload - stats.uploaded_bytes, &mut stats);
    stats.resident_bytes += stats.feedback_bytes;
    usage.cpu.store(decoded, Ordering::Relaxed);
    usage.gpu.store(stats.resident_bytes, Ordering::Relaxed);
    grant.finish(stats.uploaded_bytes);
    state.dispatch.begin(cx, frustum, enabled);
    let mut aliases = HashMap::new();
    let mut cuts = HashMap::new();
    let mut cull = HashMap::new();
    let mut pages = Vec::new();
    let mut next = 0xfffe_ffff;
    for (&draw, &placement) in &plan.placements {
        let asset = &frame.virtual_meshes[&draw.1];
        pages.clear();
        plan.select(asset, draw, &state.cache, 0, &mut pages);
        let mut cut = Vec::with_capacity(pages.len());
        for &index in &pages {
            let key = (draw.1, index);
            let id = if index == 0 {
                draw.1
            } else {
                *aliases.entry(key).or_insert_with(|| {
                    // 仅在当前帧使用，下一次同步共享网格前即释放。避开场景和编辑器编号。
                    while gpu.meshes.contains_key(&MeshId(next)) {
                        next -= 1;
                    }
                    let id = MeshId(next);
                    next -= 1;
                    let mesh = state.cache.mesh(key, cx, frame.shading == ShadingMode::WireframeOverlay);
                    gpu.meshes.insert(id, mesh);
                    state.aliases.push(id);
                    id
                })
            };
            stats.selected_pages += 1;
            stats.meshlets += asset.pages()[index as usize].meshlets;
            cut.push(id);
            if let Placement::Single { world, cull: true } = placement
                && !frustum.contains_aabb(asset.pages()[index as usize].bounds.transform(world))
            {
                cull.insert((draw.0, id), (world, key));
            }
        }
        cuts.insert(draw, cut);
    }
    // 页拆分会增加提交批次，不增加逻辑实例和可见节点。
    for batch in batches.opaque.iter().chain(&batches.transmission).chain(&batches.blend) {
        if let Some(ids) = cuts.get(&(batch.node, batch.mesh)) {
            let extra = ids.len().saturating_sub(1) as u32;
            state.extra_draws += extra;
            state.extra_instances += u64::from(extra) * u64::from(batch.instance_count);
        }
    }
    let lengths = expand(&mut batches.opaque, &cuts);
    for resident in &mut batches.resident {
        resident.draw = lengths[resident.draw];
    }
    expand(&mut batches.blend, &cuts);
    let ends = expand(&mut batches.transmission, &cuts);
    for e in &mut batches.transmission_ends {
        *e = ends[*e];
    }
    let shadow = std::mem::take(&mut batches.shadow);
    for batch in shadow {
        if let Some(ids) = cuts.get(&(batch.node, batch.mesh)) {
            for &mesh in ids {
                batches.shadow.push(super::batches::ShadowBatch { mesh, ..batch });
            }
        } else {
            batches.shadow.push(batch);
        }
    }
    for b in &batches.opaque {
        if let Some(&(world, key)) = cull.get(&(b.node, b.mesh)) {
            if key.1 == 0 {
                state
                    .dispatch
                    .push(world, &frame.virtual_meshes[&key.0].read_page(0).unwrap(), b);
            } else {
                state.dispatch.push(world, state.cache.ready(key).unwrap(), b);
            }
        }
    }
    stats.gpu_meshlets = state.dispatch.encode(cx, staging);
    state.stats = stats;
}

fn expand(batches: &mut Vec<DrawBatch>, cuts: &HashMap<Draw, Vec<MeshId>>) -> Vec<usize> {
    let mut offsets = Vec::with_capacity(batches.len() + 1);
    let source = std::mem::take(batches);
    for batch in source {
        offsets.push(batches.len());
        if let Some(ids) = cuts.get(&(batch.node, batch.mesh)) {
            for &mesh in ids {
                batches.push(DrawBatch { mesh, ..batch });
            }
        } else {
            batches.push(batch);
        }
    }
    offsets.push(batches.len());
    offsets
}
