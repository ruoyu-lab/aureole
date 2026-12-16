//! 路径追踪与混合光追共享的几何池、动画变形通道、硬件加速结构（BLAS/TLAS）与材质贴图数据。
//!
//! - 视口仅开启混合光追（未开路径追踪）时也会按需创建，场景静止不重建；
//! - 在光栅混合光追与硬件路径追踪之间切换时直接复用同一份几何池与加速结构，避免重复上传与重建 BLAS/TLAS。

use std::collections::HashMap;
use std::num::NonZeroU32;

use aureole::gpu::wgpu;

use crate::math::Mat4;
use crate::raytrace::accel::AccelState;
use crate::raytrace::deform::DeformPass;
use crate::raytrace::geometry_pool::GeometryPool;
use crate::raytrace::scene_data::{PtSceneData, SceneDataSync};
use crate::renderer::frame::FrameData;
use crate::renderer::{GpuMaterial, GpuTexture};
use crate::scene::{MaterialId, NodeId, TextureId};

/// 路径追踪与混合光追共用的几何池与加速结构状态
pub(crate) struct SharedRtAccel {
    hardware_rt: bool,
    pub(crate) supports_binding_array: bool,
    pub(crate) tex_array_count: u32,
    pub(crate) tex_bgl: wgpu::BindGroupLayout,
    pub(crate) pool: GeometryPool,
    pub(crate) deform: DeformPass,
    pub(crate) hw_accel: Option<AccelState>,
    pub(crate) scene_data: PtSceneData,
}

impl SharedRtAccel {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue, hardware_rt: bool) -> Self {
        let supports_binding_array = device.features().contains(wgpu::Features::TEXTURE_BINDING_ARRAY);
        let tex_array_count = if supports_binding_array {
            device.limits().max_binding_array_elements_per_shader_stage.clamp(1, 256)
        } else {
            1
        };
        let tex_bgl = create_rt_tex_bgl(device, tex_array_count, supports_binding_array);
        let pool = GeometryPool::new(device, queue, hardware_rt);
        let deform = DeformPass::new(device, queue);
        let hw_accel = hardware_rt.then(|| AccelState::new(device, queue));
        let scene_data = PtSceneData::new(device, queue);
        Self {
            hardware_rt,
            supports_binding_array,
            tex_array_count,
            tex_bgl,
            pool,
            deform,
            hw_accel,
            scene_data,
        }
    }

    pub(crate) fn is_hardware(&self) -> bool {
        self.hardware_rt
    }

    /// 同步几何池、材质缓冲与贴图绑定数组；返回 `(pool_rebuilt, data_sync, tex_bgl_rebuilt)`
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_pool_and_data(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        gpu_meshes: &HashMap<crate::MeshId, crate::renderer::GpuMesh>,
        frame: &FrameData,
        gpu_materials: &HashMap<MaterialId, GpuMaterial>,
        gpu_textures: &HashMap<TextureId, GpuTexture>,
        default_white_view: &wgpu::TextureView,
        ui_textures_changed: bool,
    ) -> (bool, SceneDataSync, bool) {
        let pool_rebuilt = self.pool.sync(device, queue, encoder, gpu_meshes, frame, gpu_materials);
        let mut tex_bgl_rebuilt = false;
        let mut data_sync = self.scene_data.sync(
            device,
            queue,
            frame.revision,
            &frame.environment,
            frame.env_version,
            gpu_materials,
            gpu_textures,
            default_white_view,
            ui_textures_changed,
            &self.tex_bgl,
            self.tex_array_count,
            self.supports_binding_array,
        );
        if self.supports_binding_array {
            let max_arr = device.limits().max_binding_array_elements_per_shader_stage.max(1);
            if data_sync.needed_textures > self.tex_array_count && self.tex_array_count < max_arr {
                self.tex_array_count = data_sync.needed_textures.next_power_of_two().min(max_arr);
                self.tex_bgl = create_rt_tex_bgl(device, self.tex_array_count, true);
                tex_bgl_rebuilt = true;
                self.scene_data.invalidate_tex_bind_group();
                data_sync = self.scene_data.sync(
                    device,
                    queue,
                    frame.revision,
                    &frame.environment,
                    frame.env_version,
                    gpu_materials,
                    gpu_textures,
                    default_white_view,
                    true,
                    &self.tex_bgl,
                    self.tex_array_count,
                    true,
                );
            }
        }
        (pool_rebuilt, data_sync, tex_bgl_rebuilt)
    }

    /// 同步动画变形并按需构建/更新硬件 BLAS 与 TLAS（场景不动时零构建）；返回 `(hw_rebind, hw_instances_rebuilt)`
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_hardware_accel(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &FrameData,
        gpu_materials: &HashMap<MaterialId, GpuMaterial>,
        time: f32,
        shutter_active: bool,
        motion_gen: u64,
        prev_transforms: &HashMap<(NodeId, u32), Mat4>,
    ) -> (bool, bool) {
        let deform_ran = self.deform.encode(device, queue, encoder, &self.pool, frame, gpu_materials, time);
        if let Some(hw) = self.hw_accel.as_mut() {
            hw.sync_and_build(
                device,
                queue,
                encoder,
                &self.pool,
                frame,
                gpu_materials,
                &self.scene_data.mat_indices,
                deform_ran,
                shutter_active,
                motion_gen,
                prev_transforms,
            )
        } else {
            (false, false)
        }
    }
}

/// 构造路径追踪与混合光追共用的材质贴图绑定组布局（支持绑定数组与无数组回退）
pub(crate) fn create_rt_tex_bgl(device: &wgpu::Device, count: u32, supports_binding_array: bool) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene3d.rt_tex_bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: supports_binding_array.then(|| NonZeroU32::new(count.max(1)).expect("非零贴图数组长度")),
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}
