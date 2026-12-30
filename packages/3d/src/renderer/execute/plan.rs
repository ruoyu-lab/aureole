//! 一帧的取舍：用哪套矩阵、开哪些通道。编码之前一次算好，之后不再变。

use super::*;

/// 还没抖动的相机矩阵
#[derive(Clone, Copy)]
pub(super) struct BaseViews {
    pub(super) aspect: f32,
    pub(super) view: Mat4,
    pub(super) unjittered_proj: Mat4,
    pub(super) unjittered_view_proj: Mat4,
    pub(super) unjittered_inv_view_proj: Mat4,
}

impl BaseViews {
    pub(super) fn new(camera: &Camera3D, size: [u32; 2]) -> Self {
        let aspect = (size[0].max(1) as f32) / (size[1].max(1) as f32);
        let view = camera.view_matrix();
        let unjittered_proj = camera.projection_matrix(aspect);
        let unjittered_view_proj = unjittered_proj * view;
        let unjittered_inv_view_proj = unjittered_view_proj.inverse().unwrap_or(Mat4::IDENTITY);
        Self { aspect, view, unjittered_proj, unjittered_view_proj, unjittered_inv_view_proj }
    }
}

/// 这一帧的渲染目标
#[derive(Clone, Copy)]
pub(super) struct TargetPlan {
    /// 渲染分辨率
    pub(super) render_size: [u32; 2],
    pub(super) rebuilt: bool,
    /// 帧绑定组要重建
    pub(super) rebind_frame: bool,
}

/// 半透明和玻璃各分几层
struct LayerPlan {
    wboit_active: bool,
    transparency_layers: u8,
    depth_layers: usize,
    batch_layers: usize,
}

/// 这一帧的矩阵和各通道的开关
#[derive(Clone, Copy)]
pub(super) struct FramePlan {
    pub(super) render_size: [u32; 2],
    pub(super) targets_rebuilt: bool,
    pub(super) aspect: f32,
    pub(super) view: Mat4,
    /// 开了 TAA 时带抖动
    pub(super) proj: Mat4,
    pub(super) view_proj: Mat4,
    pub(super) inv_view_proj: Mat4,
    pub(super) unjittered_view_proj: Mat4,
    pub(super) prev_view_proj: Mat4,
    pub(super) prev_camera_pos: Vec3,
    pub(super) prev_time: f32,
    pub(super) taa_stationary: bool,
    pub(super) taa_history_valid: bool,
    pub(super) frustum: Frustum,
    /// 这一帧的画面由路径追踪给出
    pub(super) pt_active: bool,
    pub(super) taa_active: bool,
    pub(super) wboit_active: bool,
    pub(super) transparency_layers: u8,
    pub(super) depth_layers: usize,
    pub(super) batch_layers: usize,
    pub(super) has_pending_pick_queries: bool,
    pub(super) want_outline: bool,
    /// 混合光追走硬件光线查询
    pub(super) rt_hw_active: bool,
    /// 请求了混合光追，但退回到屏幕空间的近似
    pub(super) rt_fallback: bool,
    pub(super) use_rt_shadows: bool,
    pub(super) use_rt_ao: bool,
    pub(super) use_rt_refl: bool,
    pub(super) allow_ssao: bool,
    pub(super) allow_bloom: bool,
    pub(super) allow_ssr: bool,
    pub(super) allow_dof: bool,
    pub(super) has_clip_caps: bool,
    pub(super) clip_active: bool,
}

impl Renderer3D {
    /// 定下这一帧的矩阵（开 TAA 时带抖动）和各通道的开关
    pub(super) fn plan_frame(&mut self, cx: &GpuFrameContext<'_>, prepared: &PreparedFrame, targets: &TargetPlan, views: &BaseViews, pt_active: bool) -> Option<FramePlan> {
        let &PreparedFrame { seconds, cam_rev, camera, hw_ray_query_ok, tier, aa, aa_changed, .. } = prepared;
        let TargetPlan { render_size, rebuilt: targets_rebuilt, .. } = *targets;
        let taa_active = !pt_active && aa == Antialiasing::Taa;
        let LayerPlan { wboit_active, transparency_layers, depth_layers, batch_layers } = self.plan_layers(cx, prepared, render_size, pt_active)?;
        let BaseViews { aspect, view, unjittered_proj, unjittered_view_proj, unjittered_inv_view_proj } = *views;
        let Self { frame, pick_queue, motion_history, .. } = self;
        let (proj, view_proj, inv_view_proj, prev_view_proj, prev_camera_pos, prev_time, taa_stationary, taa_history_valid) = if taa_active {
            let (prev_vp, prev_pos, prev_t, stationary) = motion_history.begin_frame(
                camera,
                unjittered_view_proj,
                render_size,
                frame.revision,
                cam_rev,
                seconds,
                targets_rebuilt || aa_changed,
            );
            let (j_proj, _jpx) = taa::jitter_projection(unjittered_proj, render_size, motion_history.frame_index);
            let j_vp = j_proj * view;
            let j_inv = j_vp.inverse().unwrap_or(Mat4::IDENTITY);
            (j_proj, j_vp, j_inv, prev_vp, prev_pos, prev_t, stationary, motion_history.history_valid)
        } else {
            if motion_history.history_valid {
                motion_history.clear();
            }
            (
                unjittered_proj,
                unjittered_view_proj,
                unjittered_inv_view_proj,
                unjittered_view_proj,
                camera.position,
                seconds,
                false,
                false,
            )
        };
        let frustum = Frustum::from_view_proj_reverse_z(unjittered_view_proj);
        let has_pending_pick_queries = pick_queue.as_ref().is_some_and(GpuPickQueue::has_pending);
        let want_outline = frame.has_outline && frame.selection_style.width > 0.05;
        let env = &frame.environment;
        let shading = frame.shading;

        // 后处理与混合光追开关（建模用的着色方式及路径追踪模式不做光栅后处理与混合光追）
        let lit = !pt_active && matches!(shading, ShadingMode::Pbr | ShadingMode::WireframeOverlay);
        let rt_requested = lit && env.ray_traced.has_enabled_effects();
        let rt_hw_active = rt_requested && hw_ray_query_ok && tier == QualityTier::High;
        let rt_fallback = rt_requested && !rt_hw_active;
        let use_rt_shadows = rt_hw_active && env.ray_traced.shadows;
        let use_rt_ao = rt_hw_active && env.ray_traced.ambient_occlusion;
        let use_rt_refl = rt_hw_active && env.ray_traced.reflections;

        let allow_ssao = lit && tier != QualityTier::Economy && !use_rt_ao && (env.ssao.enabled || (rt_fallback && env.ray_traced.ambient_occlusion));
        let allow_bloom = lit && tier != QualityTier::Economy && env.bloom.enabled && env.bloom.intensity > 1e-4;
        let allow_ssr = cfg!(feature = "reflections")
            && tier == QualityTier::High
            && lit
            && !use_rt_refl
            && ((env.ssr.enabled && env.ssr.intensity > 1e-4) || (rt_fallback && env.ray_traced.reflections));
        let allow_dof = lit && tier == QualityTier::High && env.dof.enabled && env.dof.max_blur > 0.05;
        let has_clip_caps = !pt_active && frame.clip_planes.iter().any(|p| p.cap_linear.is_some());
        let clip_active = !frame.clip_planes.is_empty();
        Some(FramePlan {
            render_size,
            targets_rebuilt,
            aspect,
            view,
            proj,
            view_proj,
            inv_view_proj,
            unjittered_view_proj,
            prev_view_proj,
            prev_camera_pos,
            prev_time,
            taa_stationary,
            taa_history_valid,
            frustum,
            pt_active,
            taa_active,
            wboit_active,
            transparency_layers,
            depth_layers,
            batch_layers,
            has_pending_pick_queries,
            want_outline,
            rt_hw_active,
            rt_fallback,
            use_rt_shadows,
            use_rt_ao,
            use_rt_refl,
            allow_ssao,
            allow_bloom,
            allow_ssr,
            allow_dof,
            has_clip_caps,
            clip_active,
        })
    }

    /// 半透明、透射玻璃的分层：按设备能力和显存上限收紧
    fn plan_layers(&self, cx: &GpuFrameContext<'_>, prepared: &PreparedFrame, render_size: [u32; 2], pt_active: bool) -> Option<LayerPlan> {
        let &PreparedFrame { glass_layers, transparency_mode, .. } = prepared;
        let sample_count = self.gpu.as_ref()?.sample_count;
        let refraction_mode = self.refraction_mode;
        let wboit_active = !pt_active && transparency_mode != TransparencyMode::Sorted;
        let pixel_glass = !pt_active && refraction_mode == RefractionMode::PerPixel && glass_layers > 1;
        let pixel_blend = wboit_active && matches!(transparency_mode, TransparencyMode::PerPixel { .. });
        let supports_layers = (pixel_glass || pixel_blend) && {
            let flags = cx.adapter.get_downlevel_capabilities().flags;
            let limits = cx.device.limits();
            flags.contains(wgpu::DownlevelFlags::FRAGMENT_WRITABLE_STORAGE)
                && (sample_count == 1 || flags.contains(wgpu::DownlevelFlags::MULTISAMPLED_SHADING))
                && limits.max_storage_buffers_per_shader_stage >= 7
                && limits.max_bind_groups >= 4
        };
        let transparency_layers = match transparency_mode {
            TransparencyMode::PerPixel { layers } if supports_layers && pixel_blend => layers.clamp(1, 8),
            _ => 0,
        };
        let depth_layers = if pixel_glass && supports_layers {
            let limits = cx.device.limits();
            refraction::capacity(render_size, sample_count, glass_layers, limits.max_storage_buffer_binding_size.min(limits.max_buffer_size))
        } else { 0 };
        let batch_layers = if depth_layers >= 2 || pt_active { 1 } else { glass_layers };
        Some(LayerPlan { wboit_active, transparency_layers, depth_layers, batch_layers })
    }
}
