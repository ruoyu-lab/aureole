//! GPU 剔除的 Hi-Z 构建、两遍计算调度、间接绘制提交、统计回读与缓冲打包实现。

use super::*;

impl GpuCuller {
    /// 确保 Hi-Z 深度金字塔尺寸匹配当前渲染目标
    fn ensure_hiz(&mut self, device: &wgpu::Device, size: [u32; 2]) {
        let size = [size[0].max(1), size[1].max(1)];
        if self.hiz.as_ref().is_some_and(|h| h.size == size) {
            return;
        }
        let mip_count = size[0].max(size[1]).ilog2() + 1;
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.hiz_pyramid"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: mip_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            view_formats: &[],
        });
        let full_view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let mip_views = (0..mip_count)
            .map(|lvl| {
                tex.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("scene3d.hiz_mip"),
                    base_mip_level: lvl,
                    mip_level_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        self.hiz = Some(HiZPyramid { size, mip_count, _tex: tex, full_view, mip_views, valid: false });
    }

    /// 从当前深度图构建保守最小深度金字塔（支持 1× 单采样和 4× MSAA 深度图，兼容任意非 2 的幂尺寸）
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode_build_hiz(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        depth_sample_view: &wgpu::TextureView,
        size: [u32; 2],
        sample_count: u32,
        timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
    ) {
        self.ensure_hiz(device, size);
        let Some(hiz) = self.hiz.as_mut() else { return };

        // 一次性写入所有 mip 级的维度参数
        let mut dims_all = vec![0u8; (HIZ_DIMS_STRIDE as usize) * (hiz.mip_count as usize)];
        let (mut sw, mut sh) = (hiz.size[0], hiz.size[1]);
        for lvl in 0..hiz.mip_count as usize {
            let (dw, dh) = if lvl == 0 { (sw, sh) } else { ((sw >> 1).max(1), (sh >> 1).max(1)) };
            let base = lvl * HIZ_DIMS_STRIDE as usize;
            let vals = [sw, sh, dw, dh];
            for (k, v) in vals.iter().enumerate() {
                dims_all[base + k * 4..base + (k + 1) * 4].copy_from_slice(&v.to_ne_bytes());
            }
            if lvl > 0 {
                sw = dw;
                sh = dh;
            }
        }
        queue.write_buffer(&self.hiz_dims_buf, 0, &dims_all);

        // 1. Mip 0：从深度缓冲读取（4× MSAA 取 4 个子采样最小值）
        let is_msaa = sample_count > 1;
        let bg0 = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.hiz_mip0_bg"),
            layout: if is_msaa { &self.hiz_mip0_4x_bgl } else { &self.hiz_mip0_1x_bgl },
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(depth_sample_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&hiz.mip_views[0]) },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.hiz_dims_buf,
                        offset: 0,
                        size: wgpu::BufferSize::new(16),
                    }),
                },
            ],
        });
        {
            let ts = timer.compute_pass_writes("GPU 剔除");
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("scene3d.hiz_mip0_pass"),
                timestamp_writes: ts,
            });
            pass.set_pipeline(if is_msaa { &self.hiz_mip0_4x_pipe } else { &self.hiz_mip0_1x_pipe });
            pass.set_bind_group(0, &bg0, &[0]);
            pass.dispatch_workgroups(hiz.size[0].div_ceil(8), hiz.size[1].div_ceil(8), 1);
        }

        // 2. 逐级保守下采样至 1×1
        let (mut cur_w, mut cur_h) = (hiz.size[0], hiz.size[1]);
        for lvl in 1..hiz.mip_count as usize {
            let next_w = (cur_w >> 1).max(1);
            let next_h = (cur_h >> 1).max(1);
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene3d.hiz_down_bg"),
                layout: &self.hiz_down_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&hiz.mip_views[lvl - 1]) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&hiz.mip_views[lvl]) },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &self.hiz_dims_buf,
                            offset: 0,
                            size: wgpu::BufferSize::new(16),
                        }),
                    },
                ],
            });
            let ts = timer.compute_pass_writes("GPU 剔除");
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("scene3d.hiz_down_pass"),
                timestamp_writes: ts,
            });
            pass.set_pipeline(&self.hiz_down_pipe);
            pass.set_bind_group(0, &bg, &[(lvl as u32) * (HIZ_DIMS_STRIDE as u32)]);
            pass.dispatch_workgroups(next_w.div_ceil(8), next_h.div_ceil(8), 1);
            cur_w = next_w;
            cur_h = next_h;
        }
        hiz.valid = true;
    }

    fn build_cull_bg(&self, device: &wgpu::Device, uniform_buf: &wgpu::Buffer, is_shadow: bool) -> wgpu::BindGroup {
        let hiz_view = self.hiz.as_ref().map_or(&self.dummy_hiz_view, |h| &h.full_view);
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(if is_shadow { "scene3d.cull_shadow_bg" } else { "scene3d.cull_main_bg" }),
            layout: &self.cull_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: uniform_buf,
                        offset: 0,
                        size: wgpu::BufferSize::new(CULL_UNIFORM_SIZE),
                    }),
                },
                wgpu::BindGroupEntry { binding: 1, resource: self.src_instances_buf.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: if is_shadow {
                        self.shadow_group_meta_buf.as_entire_binding()
                    } else {
                        self.main_group_meta_buf.as_entire_binding()
                    },
                },
                wgpu::BindGroupEntry { binding: 3, resource: self.visibility_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: self.drawn_p1_buf.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: if is_shadow {
                        self.shadow_indirect_buf.as_entire_binding()
                    } else {
                        self.main_indirect_buf.as_entire_binding()
                    },
                },
                wgpu::BindGroupEntry { binding: 6, resource: self.compacted_instances_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: self.stats_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(hiz_view) },
                wgpu::BindGroupEntry { binding: 9, resource: self.page_list() },
            ],
        })
    }

    /// 写入主通道剔除参数并调度 Pass 1（清零统计与间接参数 → 视锥 + 可选上一帧 Hi-Z 粗筛）
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode_main_pass1_cull(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        camera: Camera3D,
        view: Mat4,
        proj: Mat4,
        frustum: &Frustum,
        size: [u32; 2],
        occlusion_enabled: bool,
        timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
    ) -> bool {
        if self.src_count == 0 || self.main_groups.is_empty() {
            return false;
        }
        self.ensure_hiz(device, size);
        let hiz_valid = occlusion_enabled && self.hiz.as_ref().is_some_and(|h| h.valid);
        let (hiz_w, hiz_h, mip_count) = self.hiz.as_ref().map_or((1, 1, 1), |h| (h.size[0], h.size[1], h.mip_count));

        // 槽 0：Pass 1 参数；槽 1：Pass 2 参数（始终启用本帧最新 Hi-Z）
        let mut both = vec![0u8; 512 * 2];
        let p1 = pack_cull_uniform(
            frustum,
            view,
            proj,
            camera,
            self.src_count,
            self.main_groups.len() as u32,
            hiz_w,
            hiz_h,
            mip_count,
            occlusion_enabled,
            hiz_valid,
        );
        let p2 = pack_cull_uniform(
            frustum,
            view,
            proj,
            camera,
            self.src_count,
            self.main_groups.len() as u32,
            hiz_w,
            hiz_h,
            mip_count,
            occlusion_enabled,
            true,
        );
        both[..p1.len()].copy_from_slice(&p1);
        both[512..512 + p2.len()].copy_from_slice(&p2);
        queue.write_buffer(&self.cull_uniform_buf, 0, &both);

        // 清零本帧统计计数
        encoder.clear_buffer(&self.stats_buf, 0, Some(STATS_BUF_SIZE));
        if let Some(pages) = &self.pages {
            pages.schedule(device, encoder, &self.cull_uniform_buf, 0, &self.stats_buf);
        }

        let bg = self.build_cull_bg(device, &self.cull_uniform_buf, false);
        let ts = timer.compute_pass_writes("GPU 剔除");
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("scene3d.gpu_cull_pass1"),
            timestamp_writes: ts,
        });
        pass.set_bind_group(0, &bg, &[0]);
        pass.set_pipeline(&self.reset_pipe);
        pass.dispatch_workgroups((self.main_groups.len() as u32).div_ceil(64), 1, 1);
        pass.set_pipeline(&self.cull_p1_pipe);
        self.dispatch_instances(&mut pass);
        true
    }

    /// 调度主通道 Pass 2（重置间接计数 → 用本帧新深度金字塔复核所有 Pass 1 未画出的实例）
    pub(crate) fn encode_main_pass2_cull(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
    ) {
        if self.src_count == 0 || self.main_groups.is_empty() {
            return;
        }
        let bg = self.build_cull_bg(device, &self.cull_uniform_buf, false);
        let ts = timer.compute_pass_writes("GPU 剔除");
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("scene3d.gpu_cull_pass2"),
            timestamp_writes: ts,
        });
        pass.set_bind_group(0, &bg, &[512]);
        pass.set_pipeline(&self.reset_pipe);
        pass.dispatch_workgroups((self.main_groups.len() as u32).div_ceil(64), 1, 1);
        pass.set_pipeline(&self.cull_p2_pipe);
        self.dispatch_instances(&mut pass);
    }

    /// 提前打包并上传本帧全部阴影视锥（3 级 CSM + 局部光阴影层）的剔除参数
    pub(crate) fn upload_shadow_frustums(&self, queue: &wgpu::Queue, frustums: &[Frustum]) {
        if frustums.is_empty() || self.shadow_groups.is_empty() {
            return;
        }
        let n = frustums.len().min(MAX_SHADOW_FRUSTUMS);
        let mut buf = vec![0u8; 512 * n];
        let dummy_cam = Camera3D::default();
        for (i, fr) in frustums.iter().take(n).enumerate() {
            let bytes = pack_cull_uniform(
                fr,
                Mat4::IDENTITY,
                Mat4::IDENTITY,
                dummy_cam,
                self.src_count,
                self.shadow_groups.len() as u32,
                1,
                1,
                1,
                false,
                false,
            );
            buf[i * 512..i * 512 + bytes.len()].copy_from_slice(&bytes);
        }
        queue.write_buffer(&self.shadow_cull_uniform_buf, 0, &buf);
    }

    /// 针对第 `slot_idx` 个光源视锥调度阴影 GPU 视锥剔除
    pub(crate) fn encode_shadow_cull(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        slot_idx: usize,
        timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
    ) -> bool {
        if self.src_count == 0 || self.shadow_groups.is_empty() || slot_idx >= MAX_SHADOW_FRUSTUMS {
            return false;
        }
        let bg = self.build_cull_bg(device, &self.shadow_cull_uniform_buf, true);
        let dyn_off = (slot_idx as u32) * 512;
        if let Some(pages) = &self.pages {
            pages.schedule(device, encoder, &self.shadow_cull_uniform_buf, u64::from(dyn_off), &self.stats_buf);
        }
        let ts = timer.compute_pass_writes("GPU 剔除");
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("scene3d.gpu_cull_shadow"),
            timestamp_writes: ts,
        });
        pass.set_bind_group(0, &bg, &[dyn_off]);
        pass.set_pipeline(&self.reset_pipe);
        pass.dispatch_workgroups((self.shadow_groups.len() as u32).div_ceil(64), 1, 1);
        pass.set_pipeline(&self.cull_shadow_pipe);
        self.dispatch_instances(&mut pass);
        true
    }

    /// 预热本帧 GPU 剔除所需的所有 PBR 管线变体
    pub(crate) fn prepare_pipelines(&self, gpu: &mut GpuState, device: &wgpu::Device) -> Vec<(ShaderId, u64, String)> {
        let mut errs = Vec::new();
        for g in &self.main_groups {
            let dummy = DrawBatch {
                frustum_cull: false,
                node: NodeId(0),
                mesh: g.mesh,
                mat: g.mat,
                shader: g.shader,
                double_sided: g.double_sided,
                skinned: false,
                has_morph: false,
                clippable: true,
                outline_tag: 0,
                sort_dist_sq: 0.0,
                first_instance: 0,
                instance_count: 1,
            };
            let key = pbr_key(gpu, &dummy, false, false, PbrOutputMode::Standard);
            if key.shader.is_some()
                && let Some(gm) = gpu.meshes.get(&g.mesh)
                && gm.custom_buf.is_none()
            {
                let needed = u64::from(gm.vertex_count.max(1)) * crate::geometry::CUSTOM_STRIDE;
                if gpu.zero_custom.as_ref().is_none_or(|b| b.size() < needed) {
                    gpu.zero_custom = Some(device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("scene3d.zero_custom"),
                        size: needed.next_power_of_two().max(64),
                        usage: wgpu::BufferUsages::VERTEX,
                        mapped_at_creation: false,
                    }));
                }
            }
            if let Some(err) = gpu.pbr.ensure(device, key) {
                errs.push(err);
            }
        }
        errs
    }

    /// 在主 HDR 渲染通道内按（网格、材质、管线）分组提交间接绘制（支持多重间接绘制与逐个退路）
    pub(crate) fn draw_main_pass<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, gpu: &'a GpuState) {
        if self.main_groups.is_empty() {
            return;
        }
        if self.has_first_instance {
            pass.set_vertex_buffer(1, self.compacted_instances_buf.slice(..));
        }
        for (gi, g) in self.main_groups.iter().enumerate() {
            let (Some(gm), Some(gmat)) = (gpu.meshes.get(&g.mesh), gpu.materials.get(&g.mat)) else {
                continue;
            };
            let dummy = DrawBatch {
                frustum_cull: false,
                node: NodeId(0),
                mesh: g.mesh,
                mat: g.mat,
                shader: g.shader,
                double_sided: g.double_sided,
                skinned: false,
                has_morph: false,
                clippable: true,
                outline_tag: 0,
                sort_dist_sq: 0.0,
                first_instance: 0,
                instance_count: 1,
            };
            let key = pbr_key(gpu, &dummy, false, false, PbrOutputMode::Standard);
            let Some(pipeline) = gpu.pbr.get(key) else { continue };
            pass.set_pipeline(pipeline);
            pass.set_bind_group(1, &gmat.bind_group, &[]);
            pass.set_vertex_buffer(0, gm.vertices(&gm.vertex_buf));
            if !self.has_first_instance {
                let start_bytes = u64::from(g.output_base) * COMPACTED_INSTANCE_STRIDE;
                let end_bytes = start_bytes + u64::from(g.max_instances.max(1)) * COMPACTED_INSTANCE_STRIDE;
                pass.set_vertex_buffer(1, self.compacted_instances_buf.slice(start_bytes..end_bytes));
            }
            if key.shader.is_some() {
                let Some(custom) = gm.custom_buf.as_ref().or(gpu.zero_custom.as_ref()) else { continue };
                pass.set_vertex_buffer(3, custom.slice(..));
            }
            pass.set_index_buffer(gm.indices(), wgpu::IndexFormat::Uint32);
            let ind_off = (gi as u64) * INDIRECT_ARGS_STRIDE;
            match self.strategy {
                IndirectDrawStrategy::MultiDrawIndirect => {
                    pass.multi_draw_indexed_indirect(&self.main_indirect_buf, ind_off, 1);
                }
                IndirectDrawStrategy::SingleDrawIndirect => {
                    pass.draw_indexed_indirect(&self.main_indirect_buf, ind_off);
                }
            }
        }
    }

    /// 在阴影深度通道内提交经过 GPU 视锥剔除的间接绘制
    pub(crate) fn draw_shadow_pass<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, gpu: &'a GpuState, clip_active: bool) {
        if self.shadow_groups.is_empty() {
            return;
        }
        pass.set_pipeline(gpu.shadow.pipeline(false, clip_active));
        if self.has_first_instance {
            pass.set_vertex_buffer(1, self.compacted_instances_buf.slice(..));
        }
        for (gi, g) in self.shadow_groups.iter().enumerate() {
            let Some(gm) = gpu.meshes.get(&g.mesh) else { continue };
            pass.set_vertex_buffer(0, gm.vertices(&gm.vertex_buf));
            if !self.has_first_instance {
                let start_bytes = u64::from(g.output_base) * COMPACTED_INSTANCE_STRIDE;
                let end_bytes = start_bytes + u64::from(g.max_instances.max(1)) * COMPACTED_INSTANCE_STRIDE;
                pass.set_vertex_buffer(1, self.compacted_instances_buf.slice(start_bytes..end_bytes));
            }
            pass.set_index_buffer(gm.indices(), wgpu::IndexFormat::Uint32);
            let ind_off = (gi as u64) * INDIRECT_ARGS_STRIDE;
            match self.strategy {
                IndirectDrawStrategy::MultiDrawIndirect => {
                    pass.multi_draw_indexed_indirect(&self.shadow_indirect_buf, ind_off, 1);
                }
                IndirectDrawStrategy::SingleDrawIndirect => {
                    pass.draw_indexed_indirect(&self.shadow_indirect_buf, ind_off);
                }
            }
        }
    }

    /// 帧末把统计计数缓冲拷贝到空闲的读回槽（在 `queue.submit` 之后调用 `kick_stats_map` 异步映射）
    pub(crate) fn encode_copy_stats(&mut self, encoder: &mut wgpu::CommandEncoder) -> Option<usize> {
        let slot_idx = self.next_rb;
        if self.readbacks[slot_idx].state.load(Ordering::Acquire) == RB_IDLE {
            encoder.copy_buffer_to_buffer(&self.stats_buf, 0, &self.readbacks[slot_idx].buf, 0, STATS_BUF_SIZE);
            self.next_rb = (slot_idx + 1) % self.readbacks.len();
            Some(slot_idx)
        } else {
            None
        }
    }

    /// 发起异步读回映射，并收取已经完成的统计快照（`blocking = true` 用于离屏精确读回当帧统计）
    pub(crate) fn poll_stats(&mut self, device: &wgpu::Device, copied_slot: Option<usize>, blocking: bool) -> GpuCullStats {
        if let Some(idx) = copied_slot {
            let slot = &self.readbacks[idx];
            slot.state.store(RB_PENDING, Ordering::Release);
            let st = Arc::clone(&slot.state);
            slot.buf.slice(..).map_async(wgpu::MapMode::Read, move |res| {
                st.store(if res.is_ok() { RB_READY } else { RB_FAILED }, Ordering::Release);
            });
        }
        if blocking {
            let _ = device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None });
        } else {
            let _ = device.poll(wgpu::PollType::Poll);
        }
        for slot in &self.readbacks {
            let st = slot.state.load(Ordering::Acquire);
            if st == RB_READY {
                if let Ok(view) = slot.buf.slice(..).get_mapped_range()
                    && view.len() >= STATS_BUF_SIZE as usize
                {
                    let read_u = |i: usize| u32::from_ne_bytes([view[i * 4], view[i * 4 + 1], view[i * 4 + 2], view[i * 4 + 3]]);
                    self.last_stats = GpuCullStats {
                        drawn_instances: read_u(0),
                        drawn_triangles: read_u(1),
                        frustum_culled: read_u(2),
                        occlusion_culled: read_u(3),
                        skipped_pages: read_u(6),
                        dense_pages: read_u(7),
                    };
                    self.has_readback = true;
                }
                slot.buf.unmap();
                slot.state.store(RB_IDLE, Ordering::Release);
            } else if st == RB_FAILED {
                slot.state.store(RB_IDLE, Ordering::Release);
            }
        }
        self.last_stats
    }
}

/// 将主网格与按 `min_distance` 升序排列的 `lods` 拆分为互不重叠的 `[min, max)` 距离档位
pub(super) fn resolve_lod_ranges(primary: Option<MeshId>, lods: &[LodLevel], gpu: &GpuState) -> Vec<(MeshId, f32, f32)> {
    let valid_mesh = |id: MeshId| gpu.meshes.get(&id).is_some_and(|gm| gm.index_count > 0);
    if lods.is_empty() {
        return primary.filter(|&m| valid_mesh(m)).map_or_else(Vec::new, |m| vec![(m, 0.0, 1e30)]);
    }
    let mut sorted: Vec<LodLevel> = lods.iter().copied().filter(|l| valid_mesh(l.mesh)).collect();
    sorted.sort_by(|a, b| a.min_distance.total_cmp(&b.min_distance));
    let mut out = Vec::with_capacity(sorted.len() + 1);
    if let Some(base) = primary.filter(|&m| valid_mesh(m)) {
        let first_cut = sorted.first().map_or(1e30, |l| l.min_distance);
        if first_cut > 0.0 {
            out.push((base, 0.0, first_cut));
        }
    } else if let Some(first) = sorted.first() {
        // 主网格（LOD 0）尚未加载或已因显存预算降级：第一档已驻留低级 LOD 无缝兜底覆盖近距 `[0, next)`
        let max_d = sorted.get(1).map_or(1e30, |next| next.min_distance);
        out.push((first.mesh, 0.0, max_d));
        for i in 1..sorted.len() {
            let min_d = sorted[i].min_distance;
            let max_d = sorted.get(i + 1).map_or(1e30, |next| next.min_distance);
            if max_d > min_d {
                out.push((sorted[i].mesh, min_d, max_d));
            }
        }
        return out;
    }
    for i in 0..sorted.len() {
        let min_d = sorted[i].min_distance;
        let max_d = sorted.get(i + 1).map_or(1e30, |next| next.min_distance);
        if max_d > min_d {
            out.push((sorted[i].mesh, min_d, max_d));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pack_src_instance(
    model: Mat4,
    color: [f32; 4],
    tile: u16,
    node_or_batch_id: u32,
    inst_idx_plus_one: u32,
    clippable: bool,
    frustum_cull: bool,
    cast_shadows: bool,
    outline_tag: u16,
    world_sphere: BoundingSphere,
    main_group: u32,
    shadow_group: u32,
    lod_min: f32,
    lod_max: f32,
) -> [u8; 128] {
    let mut buf = [0u8; 128];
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
    // flags: bit0=clippable, bit1=frustum_cull, bit2=cast_shadows, bits3..15=贴图块编号, bits16..31=outline_tag
    let flags = u32::from(clippable)
        | (u32::from(frustum_cull) << 1)
        | (u32::from(cast_shadows) << 2)
        | crate::renderer::tile_bits(tile)
        | (u32::from(outline_tag) << 16);
    for u in [0u32, node_or_batch_id, inst_idx_plus_one, flags] {
        buf[off..off + 4].copy_from_slice(&u.to_ne_bytes());
        off += 4;
    }
    for f in [world_sphere.center.x, world_sphere.center.y, world_sphere.center.z, world_sphere.radius] {
        buf[off..off + 4].copy_from_slice(&f.to_ne_bytes());
        off += 4;
    }
    for u in [main_group, shadow_group, lod_min.to_bits(), lod_max.to_bits()] {
        buf[off..off + 4].copy_from_slice(&u.to_ne_bytes());
        off += 4;
    }
    buf
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pack_cull_uniform(
    frustum: &Frustum,
    view: Mat4,
    proj: Mat4,
    camera: Camera3D,
    instance_count: u32,
    group_count: u32,
    hiz_w: u32,
    hiz_h: u32,
    mip_count: u32,
    occlusion_enabled: bool,
    hiz_valid: bool,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(CULL_UNIFORM_SIZE as usize);
    let (planes, plane_count) = frustum.raw_planes();
    for p in planes {
        for f in [p.x, p.y, p.z, p.w] {
            out.extend_from_slice(&f.to_ne_bytes());
        }
    }
    view.write_bytes(&mut out);
    proj.write_bytes(&mut out);
    let (cam_near, is_ortho) = match camera.projection {
        Projection3D::Perspective { near, .. } => (near.max(1e-4), 0u32),
        Projection3D::Orthographic { near, .. } => (near.abs().max(1e-4), 1u32),
    };
    let cam_pos: Vec3 = camera.position;
    for f in [cam_pos.x, cam_pos.y, cam_pos.z, cam_near] {
        out.extend_from_slice(&f.to_ne_bytes());
    }
    for u in [instance_count, group_count, plane_count as u32, is_ortho] {
        out.extend_from_slice(&u.to_ne_bytes());
    }
    let flags = u32::from(occlusion_enabled) | (u32::from(hiz_valid) << 1);
    for u in [hiz_w, hiz_h, mip_count, flags] {
        out.extend_from_slice(&u.to_ne_bytes());
    }
    out.resize(CULL_UNIFORM_SIZE as usize, 0);
    out
}

/// 将 `u32` 切片安全转为原生字节向量（零 unsafe）
pub(super) fn u32_slice_to_bytes(slice: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(slice.len() * 4);
    for &u in slice {
        out.extend_from_slice(&u.to_ne_bytes());
    }
    out
}
