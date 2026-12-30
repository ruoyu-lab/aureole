//! 常驻几何的 GPU 层次调度。每个资产共享一份层次，每批绘制独立拥有输出和动态边界。
//! 场景只需上传变化的顶点或姿态。首帧层次还未上传完时仍可直接提交原始索引。
mod cut;
mod pipeline;
mod telemetry;

use super::{
    FrameData, GpuState,
    batches::{DrawBatch, FrameBatches},
};
use crate::{Camera3D, Frustum, GeometryBudget, GeometryStats, MeshId, NodeId, Projection3D, Scene3D, virtual_mesh::Hierarchy};
use aureole::gpu::{GpuFrameContext, wgpu};
use pipeline::{Input, Pipelines, Size, Task};
use std::{
    collections::HashMap,
    sync::{Arc, atomic::Ordering},
};

type Key = (NodeId, MeshId, u32);

struct Upload {
    topology: Arc<super::resources::topology::Topology>,
    active: bool,
    ready: bool,
}

#[derive(Default)]
pub(super) struct Scheduler {
    pipelines: Option<Pipelines>,
    assets: HashMap<MeshId, Upload>,
    tasks: HashMap<Key, Task>,
    usage: Option<Arc<super::resources::DetailUsage>>,
    multi: bool,
    telemetry: telemetry::Telemetry,
    cut: Option<cut::Cut>,
    pub source_triangles: u64,
}

impl Scheduler {
    // 仅保留仍被引用且在预算内的层次。光追使用原始索引，切换模式不会触发重新烘焙。
    pub fn suspend(&mut self, frame: &FrameData, budget: GeometryBudget, scene: &Scene3D) {
        self.source_triangles = 0;
        let Some(usage) = &self.usage else {
            return;
        };
        self.tasks.clear();
        self.cut = None;
        let mut available = budget.resident_bytes;
        if let Some(limit) = scene.memory_budget() {
            available = available.min(limit.saturating_sub(scene.memory_stats().total_bytes.saturating_sub(usage.total())));
        }
        self.assets.retain(|id, asset| {
            if !frame
                .hierarchies
                .get(id)
                .is_some_and(|(_, tree)| Arc::ptr_eq(&asset.topology.tree, tree))
                || asset.topology.data.size() > available
            {
                return false;
            }
            available -= asset.topology.data.size();
            true
        });
        usage.gpu.store(0, Ordering::Relaxed);
    }

    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, batch: &DrawBatch) -> bool {
        let Some(task) = self.tasks.get(&(batch.node, batch.mesh, batch.first_instance)) else {
            return false;
        };
        if !task.active {
            return false;
        }
        pass.set_index_buffer(task.indices.slice(..), wgpu::IndexFormat::Uint32);
        if self.multi && batch.instance_count > 1 {
            pass.multi_draw_indexed_indirect(&task.commands, 0, batch.instance_count);
        } else {
            for i in 0..batch.instance_count {
                pass.draw_indexed_indirect(&task.commands, u64::from(i) * 20);
            }
        }
        true
    }

    pub fn read_stats(&self, stats: &mut GeometryStats) -> Result<(), String> {
        if stats.scheduled_instances > 0 && stats.reused_instances == 0 {
            self.telemetry.finish(stats)?;
        }
        Ok(())
    }
}

pub(super) fn params(camera: &Camera3D, frustum: &Frustum, height: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(160);
    let mut push = |words: [f32; 4]| bytes.extend_from_slice(words.map(f32::to_ne_bytes).as_flattened());
    for plane in frustum.raw_planes().0 {
        push(plane.to_array());
    }
    let half = height as f32 * 0.5;
    let (near, scale) = match camera.projection {
        Projection3D::Orthographic { half_height, .. } => (0., half / half_height.max(1e-8)),
        Projection3D::Perspective { near, fov_y } => (near.max(1e-8), half / (0.5 * fov_y).tan()),
    };
    push(camera.position.extend(near).to_array());
    push((camera.target - camera.position).normalize_or_zero().extend(scale).to_array());
    bytes
}

/// 在构造批次前统一判定能力。完整的实例槽能放入工作缓冲时，保留槽号供 GPU 逐个剔除。
pub(super) struct Support {
    first: bool,
    size_limit: u64,
    groups: u64,
    budget: u64,
}

impl Support {
    pub fn detect(cx: &GpuFrameContext<'_>, budget: GeometryBudget) -> Option<Self> {
        let limits = cx.device.limits();
        let flags = cx.adapter.get_downlevel_capabilities().flags;
        (flags.contains(wgpu::DownlevelFlags::INDIRECT_EXECUTION | wgpu::DownlevelFlags::COMPUTE_SHADERS)
            && limits.max_storage_buffers_per_shader_stage >= 7
            && limits.max_compute_workgroup_size_x >= 64
            && limits.max_compute_invocations_per_workgroup >= 64)
            .then(|| Self {
                first: cx.device.features().contains(wgpu::Features::INDIRECT_FIRST_INSTANCE),
                size_limit: limits.max_storage_buffer_binding_size.min(limits.max_buffer_size),
                groups: u64::from(limits.max_compute_workgroups_per_dimension),
                budget: budget.resident_bytes,
            })
    }

    /// 缓冲紧张或重复大网格很多时，给整批实例保留一份共用的完整索引，
    /// 其余空间按 64 个相邻槽组成的组共享。超额实例可在 GPU 上直接切到完整索引。
    fn layout(&self, tree: &Hierarchy, slots: u32, indices: u32, available: u64, skinned: bool) -> Option<Size> {
        let n = u64::from(slots);
        let full = u64::from(indices);
        if slots == 0
            || indices == 0
            || (!self.first && slots > 1)
            || tree.bytes.len() as u64 > self.size_limit
            || n.div_ceil(64) > self.groups
            || n * u64::from(tree.nodes) > self.groups * self.groups
            || n * u64::from(tree.nodes) * 8 + 8 > self.size_limit
            || n * 20 > self.size_limit
        {
            return None;
        }
        let mut size = Size {
            slots,
            nodes: tree.nodes,
            indices,
            shared: 0,
            joints: if skinned { tree.joints } else { 0 },
        };
        if size.motion_bytes() > self.size_limit || size.fixed_bytes() + full * 4 > available {
            // 显存不足时仍可逐帧更新完整姿态，不需要关节历史。
            size.joints = 0;
        }
        let index_limit = available.checked_sub(size.fixed_bytes())?.min(self.size_limit) / 4;
        let fits = n * full <= index_limit;
        // 小批次保留固定偏移，省去一次分配调度。
        if fits && (slots < 8 || tree.root_indices >= indices / 2) {
            return Some(size);
        }
        if n < 2 {
            return None;
        }
        let max = index_limit.saturating_sub(full) / n;
        let target = (full / 4).max(2 * u64::from(tree.root_indices));
        let shared = target.min(max) / 3 * 3;
        if shared >= u64::from(tree.root_indices) && full + n * shared < n * full {
            size.shared = shared as u32;
            Some(size)
        } else {
            fits.then_some(size)
        }
    }

    pub fn keeps_slots(&self, tree: &Hierarchy, slots: usize, indices: u32, skinned: bool) -> bool {
        self.first
            && self
                .layout(
                    tree,
                    slots as u32,
                    indices,
                    self.budget.saturating_sub(tree.bytes.len() as u64),
                    skinned,
                )
                .is_some()
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn encode(
    gpu: &mut GpuState,
    frame: &FrameData,
    batches: &FrameBatches,
    scene: &Scene3D,
    cx: &mut GpuFrameContext<'_>,
    camera: &Camera3D,
    frustum: &Frustum,
    height: u32,
    budget: GeometryBudget,
    uploads: &crate::streaming::uploads::FrameUploads,
    support: Option<&Support>,
    timer: &mut super::gpu_timer::FramePassRecorder<'_>,
    capture: bool,
    staging: bool,
) {
    let s = &mut gpu.hierarchy;
    let stats = &mut gpu.geometry.stats;
    stats.morph_upload_bytes = batches.morph_upload_bytes;
    s.source_triangles = 0;
    if frame.hierarchies.is_empty() {
        if s.usage.is_some() {
            *s = Scheduler::default();
        }
        return;
    }
    let device = cx.device;
    stats.full_detail_instances = batches
        .opaque
        .iter()
        .chain(&batches.transmission)
        .chain(&batches.blend)
        .filter(|b| frame.hierarchies.contains_key(&b.mesh))
        .map(|b| b.instance_count)
        .sum();
    let Some(support) = support else {
        *s = Scheduler::default();
        return;
    };
    let pipelines = s.pipelines.get_or_insert_with(|| Pipelines::new(device));
    if staging {
        return;
    }
    s.multi = device.features().contains(wgpu::Features::MULTI_DRAW_INDIRECT_COUNT);
    let size_limit = support.size_limit;
    let usage = s.usage.get_or_insert_with(|| crate::lock(&scene.shared.gpu).track_details());
    let mut available = budget.resident_bytes.saturating_sub(stats.resident_bytes);
    // 视口的逻辑预算包含它所用的完整拓扑。场景只为新分配的拓扑扣一次显存。
    let mut scene_free = u64::MAX;
    if let Some(limit) = scene.memory_budget() {
        let others = scene.memory_stats().total_bytes.saturating_sub(usage.total());
        if others > limit {
            available = 0;
        }
        scene_free = limit.saturating_sub(others);
    }
    let view = cut::View::collect(frame, batches, &gpu.meshes, camera, frustum, height, budget.pixel_error);
    if let Some(next) = &view
        && let Some(cut) = &s.cut
        && let Some(triangles) = cut.reuse(next, &s.telemetry, stats, available, scene_free)
    {
        s.source_triangles = triangles;
        return;
    }
    s.cut = None;
    let capture = capture || view.is_some();
    let grant = uploads.claim(budget.upload_bytes.saturating_sub(stats.uploaded_bytes));
    let mut upload = grant.bytes;
    let mut bytes = params(camera, frustum, height);
    for task in s.tasks.values_mut() {
        task.active = false;
    }
    for asset in s.assets.values_mut() {
        asset.active = false;
    }
    if capture {
        cx.encoder.clear_buffer(&pipelines.totals, 0, None);
    }
    for b in &batches.opaque {
        let Some((version, tree)) = frame.hierarchies.get(&b.mesh) else {
            continue;
        };
        let Some(mesh) = gpu.meshes.get(&b.mesh) else { continue };
        if *version != mesh.version {
            continue;
        }
        if (!support.first && b.first_instance != 0)
            || gpu.pbr.has_vertex_shader(b.shader)
            || gpu.instance_buf.size() > size_limit
            || mesh.vertex_buf.size() > size_limit
            || gpu.skin_buf.size() > size_limit
            || mesh.skin_buf.as_ref().is_some_and(|v| v.size() > size_limit)
        {
            continue;
        }
        if s.assets.get(&b.mesh).is_some_and(|a| !Arc::ptr_eq(&a.topology.tree, tree)) {
            s.assets.remove(&b.mesh);
        }
        let meta = tree.bytes.len() as u64;
        let storage = if s.assets.get(&b.mesh).is_some_and(|asset| asset.active) {
            0
        } else {
            meta
        };
        let view_free = available.saturating_sub(storage);
        let Some(mut size) = support.layout(tree, b.instance_count, mesh.index_count, view_free.min(scene_free), b.skinned) else {
            continue;
        };
        if let std::collections::hash_map::Entry::Vacant(slot) = s.assets.entry(b.mesh) {
            // 先给拓扑与最小工作区验算容量，避免预算不足时每帧创建再丢弃大缓冲。
            let fit = support.layout(
                tree,
                b.instance_count,
                mesh.index_count,
                view_free.min(scene_free.saturating_sub(meta)),
                b.skinned,
            );
            let new_capacity = if fit.is_some() { scene_free } else { 0 };
            let Some((topology, charged)) = crate::lock(&scene.shared.gpu).topology(cx, tree, new_capacity) else {
                continue;
            };
            if charged != 0 {
                size = fit.unwrap();
                scene_free -= charged;
            }
            slot.insert(Upload { topology, active: false, ready: false });
        }
        let capacity = u64::from(size.slots);
        let asset = s.assets.get_mut(&b.mesh).unwrap();
        available -= storage;
        stats.hierarchy_bytes += storage;
        stats.topology_bytes += storage;
        asset.active = true;
        if !asset.ready {
            let (written, ready) = asset.topology.upload(cx.queue, upload);
            stats.hierarchy_upload_bytes += written;
            upload -= written;
            if !ready {
                stats.pending_pages += 1;
                continue;
            }
            asset.ready = true;
        }
        let key = (b.node, b.mesh, b.first_instance);
        if s.tasks.get(&key).is_some_and(|task| task.size != size) {
            s.tasks.remove(&key);
        }
        let task = s.tasks.entry(key).or_insert_with(|| Task::new(device, size));
        let flags = (u32::from(size.nodes == 1) << 5)
            | (u32::from(size.joints != 0) << 4)
            | u32::from(b.frustum_cull)
            | (u32::from(b.skinned) << 1)
            | (u32::from(capture) << 2)
            | (u32::from(view.is_some()) << 3);
        bytes.truncate(128);
        bytes.extend_from_slice(
            [b.first_instance, b.instance_count, size.indices, flags]
                .map(u32::to_ne_bytes)
                .as_flattened(),
        );
        bytes.extend_from_slice([budget.pixel_error, 0., 0., 0.].map(f32::to_ne_bytes).as_flattened());
        let morph = gpu.node_morphs.get(&b.node).filter(|_| b.has_morph);
        let vertices = morph.map_or(&mesh.vertex_buf, |m| &m.vertex_buf);
        let work = task.run(
            cx,
            timer,
            pipelines,
            Input {
                tree: &asset.topology.data,
                source_indices: &mesh.index_buf,
                vertices,
                skin: mesh.skin_buf.as_ref().unwrap_or(vertices),
                instances: &gpu.instance_buf,
                bones: &gpu.skin_buf,
                params: &mut bytes,
                version: (mesh.version, mesh.write_seq),
                morph: morph.map(|m| m.revision),
                skinned: b.skinned,
                hierarchy: tree,
                patch: match morph {
                    Some(m) => Some((m.revision.wrapping_sub(1), &m.changed)),
                    None => mesh
                        .vertex_patch
                        .as_ref()
                        .map(|patch| (patch.previous, patch.ranges.as_ref())),
                },
            },
        );
        if size.shared != 0 {
            stats.pooled_instances += size.slots;
            stats.pooled_index_savings += capacity * u64::from(size.indices) * 4 - size.index_bytes();
        }
        stats.refit_clusters += work.clusters;
        stats.incremental_pages += work.incremental;
        stats.hierarchy_bytes += size.bytes();
        available -= size.bytes();
        scene_free -= size.bytes();
        stats.full_detail_instances -= b.instance_count;
        stats.scheduled_instances += b.instance_count;
        s.source_triangles += u64::from(mesh.index_count / 3) * capacity;
    }
    s.tasks.retain(|_, job| job.active);
    s.assets.retain(|_, asset| asset.active);
    usage
        .gpu
        .store(stats.hierarchy_bytes - stats.topology_bytes, Ordering::Relaxed);
    grant.finish(stats.hierarchy_upload_bytes);
    if capture && stats.scheduled_instances > 0 {
        let cpu = (stats.refit_clusters, stats.incremental_pages);
        s.telemetry.apply(stats);
        if let Some(serial) = s.telemetry.capture(device, cx.encoder, &pipelines.totals, cpu)
            && let Some(view) = view
        {
            s.cut = cut::Cut::record(view, serial, stats, s.source_triangles);
        }
    }
}
