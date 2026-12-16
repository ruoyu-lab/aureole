//! 共享几何和纹理，隔离编辑状态、渲染通道与后台任务。

use super::{MeshRecord, SceneInner};
#[cfg(feature = "editing")]
use super::ElementMode;
#[cfg(feature = "simulation")]
use super::{BATCHING, Scene3D};

#[cfg(feature = "simulation")]
impl Scene3D {
    pub(crate) fn playback_copy(&self) -> Self {
        let out = Self::new();
        {
            let _gate = (!BATCHING.with(|b| b.borrow().contains(&self.key()))).then(|| crate::lock(&self.shared.gate));
            *crate::lock(&out.inner) = self.lock().clean_snapshot();
        }
        out.set_memory_budget(self.memory_budget());
        out.set_upload_budget(self.upload_budget());
        out.set_upload_job_budget(self.upload_job_budget());
        out.view(self.view_options())
    }

    pub(crate) fn wake_views(&self) {
        let handles: Vec<_> = crate::lock(&self.shared.watchers).iter().map(|w| w.handle.clone()).collect();
        for handle in handles {
            handle.request_redraw();
        }
    }
}

impl SceneInner {
    pub(super) fn clean_snapshot(&self) -> Self {
        let meshes = self.meshes.iter().map(|(&id, rec)| {
            let mut mesh = MeshRecord::from_parts(rec.data.clone(), rec.version, #[cfg(feature = "editing")] rec.edit_mesh.clone());
            mesh.virtual_mesh.clone_from(&rec.virtual_mesh);
            mesh.hierarchy.clone_from(&rec.hierarchy);
            mesh.source = rec.source.clone();
            mesh.full_bytes_est = rec.full_bytes_est;
            mesh.degraded = rec.degraded;
            mesh.write_seq = rec.write_seq;
            mesh.vertex_seq = rec.vertex_seq;
            mesh.partial_writes = rec.partial_writes.clone();
            mesh.bvh = rec.bvh.clone();
            (id, mesh)
        }).collect();
        Self {
            next_id: self.next_id,
            next_res_version: self.next_res_version,
            revision: self.revision,
            env_version: self.env_version,
            meshes,
            materials: self.materials.clone(),
            shaders: self.shaders.clone(),
            textures: self.textures.clone(),
            skins: self.skins.clone(),
            lines: self.lines.clone(),
            points: self.points.clone(),
            nodes: self.nodes.clone(),
            instance_batches: self.instance_batches.clone(),
            node_transform_seq: self.node_transform_seq,
            dirty_node_transforms: self.dirty_node_transforms.clone(),
            dirty_bindings: self.dirty_bindings.clone(),
            dirty_morphs: self.dirty_morphs.clone(),
            children: None,
            versions: self.versions,
            default_mat: self.default_mat,
            environment: self.environment.clone(),
            directional_light: self.directional_light,
            point_lights: self.point_lights.clone(),
            spot_lights: self.spot_lights.clone(),
            grid: self.grid,
            shading: self.shading,
            custom_passes: Vec::new(),
            origin: self.origin,
            auto_origin: self.auto_origin,
            clip_planes: self.clip_planes.clone(),
            clip_box: self.clip_box,
            selection: Vec::new(),
            hover: None,
            selection_style: self.selection_style,
            #[cfg(feature = "editing")]
            history: None,
            #[cfg(feature = "editing")]
            element_selections: Default::default(),
            #[cfg(feature = "editing")]
            edit_target: None,
            #[cfg(feature = "editing")]
            edit_mode: ElementMode::Object,
            #[cfg(feature = "editing")]
            edit_cage_style: self.edit_cage_style,
            #[cfg(feature = "editing")]
            edit_candidate: None,
            #[cfg(feature = "editing")]
            overlay_lines: Default::default(),
            #[cfg(feature = "editing")]
            overlay_points: Default::default(),
        }
    }
}
