//! 帧前准备阶段：推进动画、仿真、相机与大坐标原点，检查管线就绪、画质档位及 GPU 设备切换初始化。

use super::*;

pub(super) struct PreparedFrame {
    pub(super) seconds: f32,
    pub(super) scale: f32,
    pub(super) any_driver_active: bool,
    pub(super) cam_rev: u64,
    pub(super) camera: Camera3D,
    pub(super) pt_target: u32,
    #[cfg(feature = "raytracing")]
    pub(super) hw_ray_query_ok: bool,
    #[cfg(feature = "raytracing")]
    pub(super) pt_options: Option<crate::raytrace::PathTraceOptions>,
    #[cfg(feature = "raytracing")]
    pub(super) want_hw: bool,
    pub(super) want_pt: bool,
    pub(super) want_cpu_meshes: bool,
    pub(super) adaptive: bool,
    pub(super) tier: QualityTier,
    pub(super) glass_layers: usize,
    pub(super) aa: Antialiasing,
    pub(super) aa_changed: bool,
    pub(super) transparency_mode: TransparencyMode,
    pub(super) target_format: wgpu::TextureFormat,
    pub(super) pre_frustum: Frustum,
    pub(super) initial_changes: Option<frame::FrameChanges>,
}

impl Renderer3D {
    pub(super) fn prepare_frame(&mut self, cx: &mut GpuFrameContext<'_>, staging: bool) -> Option<PreparedFrame> {
        // 1. 推进动画、粒子、相机；都停稳后放掉连续出帧（离屏同一时间戳的后续样本累积轮次跳过推进）
        let seconds = cx.time.as_secs_f32();
        let step_dt = cx.dt.clamp(0.0, self.max_step);
        #[cfg(feature = "raytracing")]
        let skip_step = self.offscreen_accumulating;
        #[cfg(not(feature = "raytracing"))]
        let skip_step = false;
        let mut any_driver_active = false;
        if !staging && !skip_step {
            #[cfg(feature = "simulation")]
            if let Some(sim) = &self.simulation {
                any_driver_active = sim.advance_to(cx.time).playing;
            }
            let time = crate::FrameTime {
                elapsed: cx.time,
                delta_seconds: step_dt,
                live: self.watch.is_some(),
            };
            for driver in &mut self.drivers {
                any_driver_active |= driver.advance(&self.scene, &self.camera, time);
            }
            self.camera.advance_frame(time);
        }
        // 大坐标：开了自动挪原点、相机走远了时把场景原点挪过去；相机跟着场景原点（画面不跳）
        // （先认下当前的原点：新挂上的相机的坐标本来就相对它）
        if !staging {
            let (origin, auto_origin) = self.scene.origin_settings();
            self.camera.follow_origin(origin);
            let target = self.camera.snapshot().target;
            if auto_origin.is_some_and(|limit| target.length() > limit) {
                let moved = origin + DVec3::from(target);
                self.scene.set_origin(moved);
                self.camera.follow_origin(moved);
            }
        }
        let cam_rev = self.camera.revision();
        let camera = self.camera.snapshot();
        let scale = if cx.scale_factor.is_finite() && cx.scale_factor > 0.0 { cx.scale_factor } else { 1.0 };
        let logical_size = [cx.size[0] as f32 / scale, cx.size[1] as f32 / scale];
        if let Some(hook) = self.on_camera_frame.as_mut() {
            // 场景改了也算（标注跟着的节点挪了、挡住标注的物体动了），相机没动也要重新摆标注
            let scene_rev = self.scene.revision();
            if cam_rev != self.last_cam_rev
                || scene_rev != self.last_scene_rev
                || any_driver_active
                || (logical_size[0] - self.last_logical_size[0]).abs() > 0.25
                || (logical_size[1] - self.last_logical_size[1]).abs() > 0.25
            {
                self.last_cam_rev = cam_rev;
                self.last_scene_rev = scene_rev;
                self.last_logical_size = logical_size;
                hook(camera, logical_size, seconds);
            }
        }

        // 等待期间仍推进交互和模拟，屏幕上保留上一张完整画面。
        if self.wait_for_pipelines(cx) { return None; }

        // 检查是否本帧请求路径追踪（支持硬件光线查询与软件 BVH 退路）
        #[cfg(feature = "raytracing")]
        let mut pt_target = 0u32;
        #[cfg(not(feature = "raytracing"))]
        let pt_target = 0u32;
        #[cfg(feature = "raytracing")]
        let hw_ray_query_ok = !self.force_software_tracing
            && cx.supports_ray_query()
            && cx.device.features().contains(wgpu::Features::TEXTURE_BINDING_ARRAY);
        #[cfg(not(feature = "raytracing"))]
        let hw_ray_query_ok = false;
        #[cfg(feature = "raytracing")]
        let (pt_options, want_hw) = {
            if cx.device_changed {
                self.warned_no_ray_query = false;
            }
            match crate::lock(&self.render_mode).clone() {
                crate::raytrace::RenderMode::Raster => (None, false),
                crate::raytrace::RenderMode::PathTraced(opts) => {
                    pt_target = opts.target_samples.max(1);
                    if !hw_ray_query_ok && !self.force_software_tracing && !self.warned_no_ray_query {
                        self.warned_no_ray_query = true;
                        tracing::info!("当前 GPU 设备不支持硬件光线查询，路径追踪将使用软件包围盒树求交");
                    }
                    (Some(opts), hw_ray_query_ok)
                }
            }
        };
        #[cfg(feature = "raytracing")]
        let want_pt = pt_options.is_some();
        #[cfg(not(feature = "raytracing"))]
        let want_pt = false;
        let want_cpu_meshes = want_pt || (hw_ray_query_ok && self.frame.environment.ray_traced.has_enabled_effects());

        let new_device = self.gpu.as_ref().is_none_or(|g| g.gpu_id != cx.gpu_id);
        let adaptive = !want_pt && self.quality.adaptive();
        let previous_tier = self.quality.tier;
        let gpu_ms = self.pass_timer.as_mut().and_then(gpu_timer::PassGpuTimer::take_gpu_ms);
        self.quality.update(|| cx.adapter.get_info().device_type, new_device, cx.size, gpu_ms.filter(|_| adaptive));
        let tier = self.quality.tier;
        let glass_layers = refraction::budget(self.refraction_layers, tier);
        let aa = tier.antialiasing(*crate::lock(&self.antialiasing));
        let transparency_mode = *crate::lock(&self.transparency_mode);
        let aa_changed = aa != self.last_aa;
        if aa_changed || previous_tier != tier {
            self.last_aa = aa;
            self.motion_history.clear();
        }

        // 2. GPU 对象：第一次或设备换了时重建，场景重新整份取一次（资源要重新传到新设备上）
        let target_format = cx.format;
        let pre_aspect = (cx.size[0].max(1) as f32) / (cx.size[1].max(1) as f32);
        let pre_frustum = Frustum::from_view_proj_reverse_z(camera.view_projection(pre_aspect));
        let mut initial_changes = None;
        if new_device {
            crate::lock(&self.scene.shared.gpu).join(cx.gpu_id);
            if let Some(old) = &self.gpu {
                self.scene.leave_gpu(old.gpu_id);
            }
            self.frame = FrameData::default();
            self.motion_history.clear();
            self.gpu_culler = None;
            self.gpu_culler_probed = false;
            self.pending_cull_rb_slot = None;
            self.pass_timer = None;
            self.pass_timer_probed = false;
            if !staging {
                self.scene
                    .tick_streaming(&camera, &pre_frustum, cx.gpu_id, self.watch.map(|token| (token, cx.time)));
            }
            initial_changes = Some(self.frame.capture(&self.scene, |_| true, want_cpu_meshes));
            self.gpu = Some(init_gpu_state(cx, target_format, &self.frame.environment, self.frame.env_version, aa));
        }

        Some(PreparedFrame {
            seconds,
            scale,
            any_driver_active,
            cam_rev,
            camera,
            pt_target,
            #[cfg(feature = "raytracing")]
            hw_ray_query_ok,
            #[cfg(feature = "raytracing")]
            pt_options,
            #[cfg(feature = "raytracing")]
            want_hw,
            want_pt,
            want_cpu_meshes,
            adaptive,
            tier,
            glass_layers,
            aa,
            aa_changed,
            transparency_mode,
            target_format,
            pre_frustum,
            initial_changes,
        })
    }
}
