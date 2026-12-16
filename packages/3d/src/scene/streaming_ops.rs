//! 场景流式加载调度、显存/上传预算控制、按需降级恢复与内存占用统计。

use super::*;

impl Scene3D {
    // ---- 流式加载与显存预算 ----

    /// 设置场景中网格与贴图的显存加 CPU 侧缓存总量预算上限（字节；传 `None` 或 `0` 取消上限）。
    ///
    /// 超限时按“最近多久没被看见（LRU）”与距离优先降级带文件/流式数据源的资源：
    /// 网格释放高细节并退回低级细节层级，贴图逐级丢掉最高级多级纹理；再看见时自动后台重载恢复。
    /// 代码直接构建的网格与贴图保留 CPU 副本且不降级。
    pub fn set_memory_budget(&self, budget: impl Into<Option<u64>>) {
        let budget = budget.into().filter(|&b| b > 0);
        let mut st = crate::lock(&self.shared.streaming);
        if st.memory_budget != budget {
            st.memory_budget = budget;
            st.stats.budget_bytes = budget;
            drop(st);
            self.edit(|s| s.touch(Change::Environment));
        }
    }

    /// 读取当前设置的显存加 CPU 缓存预算上限（字节；`None` 表示不限）
    pub fn memory_budget(&self) -> Option<u64> {
        crate::lock(&self.shared.streaming).memory_budget
    }

    /// 设置每帧允许上传到 GPU 的最大字节数（默认 8 MB/帧；传 `0` 表示不限制）。
    /// 超出本帧额度的网格与贴图自动排入队列在后续帧分片上传，避免单帧卡顿。
    /// 非零额度至少为一个 4 字节写入单元。贴图至少推进一行，压缩贴图以整张为最小单位。
    pub fn set_upload_budget(&self, bytes_per_frame: u64) {
        let bytes_per_frame = if bytes_per_frame == 0 { 0 } else { bytes_per_frame.max(4) };
        let mut st = crate::lock(&self.shared.streaming);
        if st.upload_budget != bytes_per_frame {
            st.upload_budget = bytes_per_frame;
            drop(st);
            self.edit(|s| s.touch(Change::Environment));
        }
    }

    /// 每帧最多开始多少个新网格和贴图上传任务。默认 512，0 表示不限制数量。
    /// 与字节额度独立，已开始的分片可以继续上传。
    pub fn set_upload_job_budget(&self, jobs: u32) {
        let mut st = crate::lock(&self.shared.streaming);
        if st.upload_job_budget != jobs {
            st.upload_job_budget = jobs;
            drop(st);
            self.edit(|s| s.touch(Change::Environment));
        }
    }

    /// 当前新资源任务额度，0 表示不限。
    pub fn upload_job_budget(&self) -> u32 {
        crate::lock(&self.shared.streaming).upload_job_budget
    }

    /// 读取当前每帧 GPU 上传预算（字节；`0` 表示不限）
    pub fn upload_budget(&self) -> u64 {
        crate::lock(&self.shared.streaming).upload_budget
    }

    /// 读取当前场景的显存、CPU 缓存与流式加载遥测统计
    pub fn memory_stats(&self) -> MemoryStats3D {
        let mut st = crate::lock(&self.shared.streaming);
        let (gpu_bytes, detail_bytes) = {
            let mut gpu = crate::lock(&self.shared.gpu);
            (gpu.usage().bytes, gpu.detail_cpu_bytes())
        };
        let (cpu_bytes, degraded_meshes, degraded_textures) = {
            let s = self.lock();
            compute_scene_cpu_mem(&s)
        };
        st.stats.last_frame_uploaded_bytes = st.uploads.uploaded();
        st.stats.last_frame_upload_jobs = st.uploads.jobs();
        st.stats.gpu_bytes = gpu_bytes;
        let cpu_bytes = cpu_bytes.saturating_add(detail_bytes);
        st.stats.cpu_bytes = cpu_bytes;
        st.stats.total_bytes = gpu_bytes.saturating_add(cpu_bytes);
        st.stats.budget_bytes = st.memory_budget;
        st.update_stats();
        st.stats.degraded_meshes = degraded_meshes;
        st.stats.degraded_textures = degraded_textures;
        st.stats
    }

    /// 场景当前是否仍有后台流式加载或跨帧分批上传尚未完成
    pub fn has_pending_streaming(&self) -> bool {
        let st = crate::lock(&self.shared.streaming);
        st.has_work() || st.stats.pending_upload_bytes > 0
    }

    /// 允许失败的资源在下次可见时重试。返回清除的失败记录数。
    pub fn retry_failed_loads(&self) -> usize {
        let n = crate::lock(&self.shared.streaming).retry_failed();
        if n > 0 {
            self.edit(|s| s.touch(Change::Environment));
        }
        n
    }

    /// 每帧渲染前推进流式预算：
    /// 1. 合并后台线程已重载完成的资源；
    /// 2. 按相机视锥与距离标记可见资源与所需 LOD 档位（远的只请求低层级）；
    /// 3. 超出 `memory_budget` 时按 LRU 降级最久没看见的贴图（丢高 mip）与网格（退低 LOD）；
    /// 4. 为当前可见但处于降级状态的资源派发后台重载恢复高细节。
    pub(crate) fn tick_streaming(
        &self,
        camera: &Camera3D,
        frustum: &crate::math::Frustum,
        gpu_id: u64,
        view: Option<(u64, std::time::Duration)>,
    ) {
        let (budget, completed, frame_no) = {
            let mut st = crate::lock(&self.shared.streaming);
            let stamp = view.map(|(_, time)| (gpu_id, time));
            let done = if stamp.is_none() || st.frame_stamp != stamp {
                st.frame_stamp = stamp;
                st.frame_counter += 1;
                st.collect()
            } else {
                Vec::new()
            };
            (st.memory_budget, done, st.frame_counter)
        };

        // 1. 先把后台线程加载完的资源写回场景
        if !completed.is_empty() {
            self.edit(|s| {
                for item in completed {
                    match item {
                        CompletedStreamLoad::Texture { id, version, data } => {
                            if s.textures.get(&id).is_some_and(|rec| rec.version == version) {
                                let v = s.next_version();
                                let rec = s.textures.get_mut(&id).unwrap();
                                rec.full_width = data.width;
                                rec.full_height = data.height;
                                rec.mip_drop = 0;
                                rec.full_compressed_bytes = data.compressed.as_ref().map(|c| c.byte_len());
                                rec.source = TextureSource::Static(data);
                                rec.version = v;
                                s.touch(Change::Materials);
                            }
                        }
                        CompletedStreamLoad::Mesh { id, version, data } => {
                            if s.meshes.get(&id).is_some_and(|rec| rec.version == version) {
                                let v = s.next_version();
                                let cpu = mesh_cpu_bytes(&data);
                                let rec = s.meshes.get_mut(&id).unwrap();
                                rec.full_bytes_est = cpu.saturating_mul(2);
                                rec.data = Arc::new(data);
                                rec.version = v;
                                rec.partial_writes.clear();
                                rec.bvh = None;
                                rec.degraded = false;
                                s.touch(Change::Geometry);
                            }
                        }
                    }
                }
            });
        }

        let Some(demand) = self.resource_demand(camera, frustum, budget.is_some(), view.map(|(token, _)| token)) else {
            return;
        };
        let visibility::Demand {
            meshes: vis_meshes,
            textures: vis_textures,
            fallback: fallback_meshes,
        } = demand.as_ref();

        // 更新 LRU 时间戳
        let (mesh_seen_snap, tex_seen_snap) = if budget.is_some() {
            let mut st = crate::lock(&self.shared.streaming);
            for (&mid, &dist) in vis_meshes {
                st.mesh_last_seen.insert(mid, (frame_no, dist));
            }
            for (&tid, &dist) in vis_textures {
                st.tex_last_seen.insert(tid, (frame_no, dist));
            }
            (st.mesh_last_seen.clone(), st.tex_last_seen.clone())
        } else {
            Default::default()
        };

        // 3. 显存预算管控：超限时按 LRU（不可见优先 → 最久没看见优先 → 距离更远优先）逐级降级可降级资源；
        //    同时计算当前可见但处于降级状态的资源需要腾出的预算，优先把已离开视野的旧高细节资源让位。
        if let Some(limit) = budget {
            let mut gpu_guard = crate::lock(&self.shared.gpu);
            let mut s = self.lock();
            let mut gpu_bytes = gpu_guard.usage().bytes;
            let (mut cpu_bytes, _, _) = compute_scene_cpu_mem(&s);
            // 把尚未上传到 GPU 但即将在本帧 sync_resources 上传的资源体积也计入预估总占用，防止刚加载/降级后瞬间越界
            let mut expected_total = estimate_scene_total_mem(&s).max(gpu_bytes.saturating_add(cpu_bytes));

            let degrade_candidates = |only_invisible: bool,
                                      target_limit: u64,
                                      s: &mut SceneInner,
                                      gpu_guard: &mut crate::renderer::SharedGpu,
                                      cpu_bytes: &mut u64,
                                      gpu_bytes: &mut u64,
                                      expected_total: &mut u64| {
                if *expected_total <= target_limit {
                    return;
                }
                enum Candidate {
                    Tex { id: TextureId, visible: bool, last_seen: u64, dist: f32 },
                    Mesh { id: MeshId, visible: bool, last_seen: u64, dist: f32 },
                }
                let mut candidates: Vec<Candidate> = Vec::new();
                for (&tid, rec) in &s.textures {
                    if let TextureSource::Static(d) = &rec.source
                        && d.source.is_some()
                        && (d.width > MIN_DEGRADED_TEX_SIDE || d.height > MIN_DEGRADED_TEX_SIDE)
                    {
                        let visible = vis_textures.contains_key(&tid);
                        if only_invisible && visible {
                            continue;
                        }
                        let (last_seen, dist) = tex_seen_snap.get(&tid).copied().unwrap_or((0, f32::INFINITY));
                        candidates.push(Candidate::Tex { id: tid, visible, last_seen, dist });
                    }
                }
                for (&mid, rec) in &s.meshes {
                    if rec.source.is_some() && !rec.degraded && !fallback_meshes.contains(&mid) {
                        let visible = vis_meshes.contains_key(&mid);
                        if only_invisible && visible {
                            continue;
                        }
                        let (last_seen, dist) = mesh_seen_snap.get(&mid).copied().unwrap_or((0, f32::INFINITY));
                        candidates.push(Candidate::Mesh { id: mid, visible, last_seen, dist });
                    }
                }
                // 排序：不可见在先，最久未见（last_seen 最小）在先，距离更远在先
                candidates.sort_by(|a, b| {
                    let key = |c: &Candidate| match *c {
                        Candidate::Tex { visible, last_seen, dist, .. } | Candidate::Mesh { visible, last_seen, dist, .. } => {
                            (visible, last_seen, std::cmp::Reverse(dist.to_bits()))
                        }
                    };
                    key(a).cmp(&key(b))
                });

                for _round in 0..8 {
                    if *expected_total <= target_limit {
                        break;
                    }
                    let mut progressed = false;
                    for cand in &candidates {
                        if *expected_total <= target_limit {
                            break;
                        }
                        match *cand {
                            Candidate::Tex { id, .. } => {
                                let degraded_info = {
                                    let Some(rec) = s.textures.get(&id) else { continue };
                                    let TextureSource::Static(cur) = &rec.source else { continue };
                                    if cur.width <= MIN_DEGRADED_TEX_SIDE && cur.height <= MIN_DEGRADED_TEX_SIDE {
                                        continue;
                                    }
                                    let before_cpu = cur.cpu_byte_size();
                                    let degraded = downsample_texture_levels(cur, 1);
                                    let after_cpu = degraded.cpu_byte_size();
                                    if after_cpu >= before_cpu {
                                        continue;
                                    }
                                    (degraded, before_cpu, after_cpu)
                                };
                                let (degraded, before_cpu, after_cpu) = degraded_info;
                                let v = s.next_version();
                                let rec = s.textures.get_mut(&id).unwrap();
                                rec.source = TextureSource::Static(degraded);
                                rec.version = v;
                                rec.mip_drop = rec.mip_drop.saturating_add(1);
                                let freed_gpu = gpu_guard.evict_texture(gpu_id, id);
                                *cpu_bytes = cpu_bytes.saturating_sub(before_cpu.saturating_sub(after_cpu));
                                *gpu_bytes = gpu_bytes.saturating_sub(freed_gpu);
                                *expected_total = estimate_scene_total_mem(s).max(gpu_bytes.saturating_add(*cpu_bytes));
                                s.touch(Change::Materials);
                                progressed = true;
                            }
                            Candidate::Mesh { id, .. } => {
                                let mesh_info = {
                                    let Some(rec) = s.meshes.get(&id) else { continue };
                                    if rec.degraded || rec.source.is_none() {
                                        continue;
                                    }
                                    (mesh_cpu_bytes(&rec.data), rec.data.bounds)
                                };
                                let (before_cpu, bounds) = mesh_info;
                                let mut empty = crate::geometry::MeshData::new(Vec::new(), Vec::new());
                                empty.bounds = bounds;
                                let v = s.next_version();
                                let rec = s.meshes.get_mut(&id).unwrap();
                                rec.data = Arc::new(empty);
                                rec.version = v;
                                rec.partial_writes.clear();
                                rec.bvh = None;
                                rec.degraded = true;
                                let freed_gpu = gpu_guard.evict_mesh(gpu_id, id);
                                *cpu_bytes = cpu_bytes.saturating_sub(before_cpu);
                                *gpu_bytes = gpu_bytes.saturating_sub(freed_gpu);
                                *expected_total = estimate_scene_total_mem(s).max(gpu_bytes.saturating_add(*cpu_bytes));
                                s.touch(Change::Geometry);
                                progressed = true;
                            }
                        }
                    }
                    if !progressed {
                        break;
                    }
                }
            };

            // 3a. 若当前总占用超限，按 LRU 降级至预算以内
            degrade_candidates(false, limit, &mut s, &mut gpu_guard, &mut cpu_bytes, &mut gpu_bytes, &mut expected_total);

            // 3b. 若有当前可见且处于降级状态的资源等待恢复，提前把已离开视野的旧高细节资源降级腾出额度
            let mut visible_reload_need = 0u64;
            for &tid in vis_textures.keys() {
                if let Some(rec) = s.textures.get(&tid)
                    && rec.mip_drop > 0
                    && matches!(&rec.source, TextureSource::Static(d) if d.source.is_some())
                {
                    let full_est = estimate_texture_total_bytes(rec.full_width, rec.full_height, 0, rec.full_compressed_bytes);
                    let cur_est = estimate_texture_total_bytes(rec.full_width, rec.full_height, rec.mip_drop, rec.full_compressed_bytes);
                    visible_reload_need = visible_reload_need.saturating_add(full_est.saturating_sub(cur_est));
                }
            }
            for &mid in vis_meshes.keys() {
                if let Some(rec) = s.meshes.get(&mid)
                    && rec.degraded
                    && rec.source.is_some()
                {
                    visible_reload_need = visible_reload_need.saturating_add(rec.full_bytes_est);
                }
            }
            if visible_reload_need > 0 && expected_total.saturating_add(visible_reload_need) > limit {
                let target = limit.saturating_sub(visible_reload_need);
                degrade_candidates(true, target, &mut s, &mut gpu_guard, &mut cpu_bytes, &mut gpu_bytes, &mut expected_total);
            }

            drop(s);
            drop(gpu_guard);
        }

        // 4. 为当前相机可见且处于降级状态的资源按距离由近及远派发后台重载（在预算允许时恢复高细节）
        let mut projected = if budget.is_some() {
            let gpu_b = crate::lock(&self.shared.gpu).usage().bytes;
            let s = self.lock();
            let (cpu_b, _, _) = compute_scene_cpu_mem(&s);
            estimate_scene_total_mem(&s).max(gpu_b.saturating_add(cpu_b))
        } else {
            0
        };
        let mut jobs = Vec::new();
        {
            let st = crate::lock(&self.shared.streaming);
            let limit = st.available();
            if limit == 0 {
                return;
            }
            let s = self.lock();
            let mut vis_tex_sorted: Vec<(TextureId, f32)> = vis_textures.iter().map(|(&id, &d)| (id, d)).collect();
            vis_tex_sorted.sort_unstable_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            for (tid, _) in vis_tex_sorted {
                if jobs.len() == limit {
                    break;
                }
                let Some(rec) = s.textures.get(&tid) else { continue };
                if rec.mip_drop == 0 || st.texture_failed(tid, rec.version) {
                    continue;
                }
                let TextureSource::Static(cur) = &rec.source else { continue };
                let Some(src) = cur.source.as_ref() else { continue };
                let full_est = estimate_texture_total_bytes(rec.full_width, rec.full_height, 0, rec.full_compressed_bytes);
                let cur_est = estimate_texture_total_bytes(rec.full_width, rec.full_height, rec.mip_drop, rec.full_compressed_bytes);
                let delta = full_est.saturating_sub(cur_est);
                if budget.is_none_or(|b| projected.saturating_add(delta) <= b) {
                    projected = projected.saturating_add(delta);
                    if !st.texture_pending(tid) {
                        jobs.push(LoadJob::Texture(tid, rec.version, (**src).clone()));
                    }
                }
            }

            let mut vis_mesh_sorted: Vec<(MeshId, f32)> = vis_meshes.iter().map(|(&id, &d)| (id, d)).collect();
            vis_mesh_sorted.sort_unstable_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            for (mid, _) in vis_mesh_sorted {
                if jobs.len() == limit {
                    break;
                }
                let Some(rec) = s.meshes.get(&mid) else { continue };
                if !rec.degraded || st.mesh_failed(mid, rec.version) {
                    continue;
                }
                let Some(src) = rec.source.as_ref() else { continue };
                if budget.is_none_or(|b| projected.saturating_add(rec.full_bytes_est) <= b) {
                    projected = projected.saturating_add(rec.full_bytes_est);
                    if !st.mesh_pending(mid) {
                        jobs.push(LoadJob::Mesh(mid, rec.version, src.clone()));
                    }
                }
            }
        }
        StreamingState::submit(&self.shared.streaming, jobs);
    }

    /// 一个渲染器不再用 `gpu_id` 这块 GPU 上的共用资源：最后一个走了时过一会儿在后台放掉
    /// （这期间又有视口来——面板弹出成独立窗口、停回主窗口——就接着用，不重传）。
    ///
    /// 放的线程拉住场景的共用部分直到放完：GPU 资源总在它上面放掉，不会因为场景最后一个引用在线程退出时才释放
    /// （比如在界面的响应式运行时里），在线程局部存储销毁的时候去碰 GPU
    pub(crate) fn leave_gpu(&self, gpu_id: u64) {
        if !crate::lock(&self.shared.gpu).leave(gpu_id) {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let release = move || {
            std::thread::sleep(crate::renderer::RELEASE_GRACE + std::time::Duration::from_millis(50));
            crate::lock(&shared.gpu).collect();
        };
        if std::thread::Builder::new().name("aureole-3d-release".into()).spawn(release).is_err() {
            // 开不了线程：不留了，马上放
            crate::lock(&self.shared.gpu).release_idle();
        }
    }

}

/// 统计当前场景 CPU 侧网格与贴图缓存总字节数，以及处于降级状态的网格/贴图数量
pub(super) fn compute_scene_cpu_mem(s: &SceneInner) -> (u64, usize, usize) {
    let mut cpu = 0u64;
    let mut deg_meshes = 0usize;
    let mut deg_textures = 0usize;
    for rec in s.meshes.values() {
        cpu = cpu.saturating_add(mesh_cpu_bytes(&rec.data));
        if let Some(asset) = &rec.virtual_mesh {
            cpu = cpu.saturating_add(asset.extra_cpu_bytes());
        }
        if let Some(tree) = &rec.hierarchy {
            cpu = cpu.saturating_add(tree.cpu_bytes());
        }
        if rec.degraded {
            deg_meshes += 1;
        }
    }
    for rec in s.textures.values() {
        if let TextureSource::Static(d) = &rec.source {
            cpu = cpu.saturating_add(d.cpu_byte_size());
        }
        if rec.mip_drop > 0 {
            deg_textures += 1;
        }
    }
    (cpu, deg_meshes, deg_textures)
}

/// 估算场景当前所有未降级/降级后资源在 CPU + GPU 同步完成后的预期总占用字节数
pub(super) fn estimate_scene_total_mem(s: &SceneInner) -> u64 {
    let mut total = 0u64;
    for rec in s.meshes.values() {
        let cpu = mesh_cpu_bytes(&rec.data);
        total = total.saturating_add(cpu).saturating_add(mesh_cpu_bytes(rec.raster_data()));
        if let Some(asset) = &rec.virtual_mesh {
            total = total.saturating_add(asset.extra_cpu_bytes());
        }
        if let Some(tree) = &rec.hierarchy {
            total = total.saturating_add(tree.cpu_bytes());
        }
    }
    for rec in s.textures.values() {
        if let TextureSource::Static(d) = &rec.source {
            let est = estimate_texture_total_bytes(d.width, d.height, 0, d.compressed.as_ref().map(|c| c.byte_len()));
            total = total.saturating_add(est);
        }
    }
    total
}

/// 按距离挑选对应的 LOD 网格编号（满足 `dist >= min_distance` 的最高一档，否则用主网格）
pub(super) fn select_lod_for_distance(primary: Option<MeshId>, lods: &[LodLevel], dist: f32) -> Option<MeshId> {
    let mut chosen = primary;
    let mut best_min = f32::NEG_INFINITY;
    for lod in lods {
        if dist >= lod.min_distance && lod.min_distance >= best_min {
            best_min = lod.min_distance;
            chosen = Some(lod.mesh);
        }
    }
    chosen
}
