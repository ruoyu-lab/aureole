//! 路径追踪主积分循环与分支 WGSL 片段（相机主光线、景深、体介质步进、表面着色与累积写出）。

pub(super) const MAIN_HEADER_WGSL: &str = r#"
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = pt.frame_info.x;
    let height = pt.frame_info.y;
    if (gid.x >= width || gid.y >= height) {
        return;
    }
    let px = vec2<u32>(gid.x, gid.y);
    let prev_samples = pt.frame_info.z;
    let spp = pt.frame_info.w;
    let max_bounces = pt.config.x;

    var accum0 = vec4<f32>(0.0);
    var accum1 = vec4<f32>(0.0);
    var accum2 = vec4<f32>(0.0);
    var accum3 = vec4<f32>(0.0);
    if (prev_samples > 0u) {
        accum0 = textureLoad(accum_in, vec2<i32>(px), 0, 0);
        accum1 = textureLoad(accum_in, vec2<i32>(px), 1, 0);
        accum2 = textureLoad(accum_in, vec2<i32>(px), 2, 0);
        accum3 = textureLoad(accum_in, vec2<i32>(px), 3, 0);
        // 自适应采样：8×8 块已收敛时整块跳过光线追踪，直接拷贝累积层到乒乓输出
        if (pt.emissive_params.z > 0.0) {
            let tile_coord = vec2<i32>(i32(px.x >> 3u), i32(px.y >> 3u));
            if (textureLoad(tile_state_tex, tile_coord, 0).r != 0u) {
                textureStore(accum_out, px, 0u, accum0);
                textureStore(accum_out, px, 1u, accum1);
                textureStore(accum_out, px, 2u, accum2);
                textureStore(accum_out, px, 3u, accum3);
                return;
            }
        }
    }
    var m2_luma = accum1.x;
    var mean_luma = accum1.y;
    var pixel_samples = accum1.z;
    var sum_luma2 = accum1.w;

    for (var s = 0u; s < spp; s = s + 1u) {
        let sample_idx = prev_samples + s;
        var rng = pcg_hash(px.x ^ pcg_hash(px.y ^ pcg_hash(sample_idx + 1u)));

        let has_dof = pt.lens_params.x > 0.0 && pt.camera_pos.w <= 0.5;
        let has_shutter = pt.lens_params.w > 0.0;
        // 静态针孔第 0 样本用像素中心保证叠加层深度精准；开启景深或运动模糊时所有样本均随机采样避免残影
        var jitter = vec2<f32>(0.5, 0.5);
        if (sample_idx > 0u || has_dof || has_shutter) {
            jitter = vec2<f32>(rand_f32(&rng), rand_f32(&rng));
        }
        let uv_screen = (vec2<f32>(f32(px.x), f32(px.y)) + jitter) / vec2<f32>(f32(width), f32(height));
        let ndc = vec2<f32>(uv_screen.x * 2.0 - 1.0, 1.0 - uv_screen.y * 2.0);
"#;

pub(super) const MAIN_PRIMARY_RAY_STATIC_WGSL: &str = r#"
        let ray_time = 1.0;
        let cam_pos = pt.camera_pos.xyz;
        let cam_right = pt.cam_right_fov.xyz;
        let cam_up = pt.cam_up_aspect.xyz;
        let cam_fwd = pt.camera_forward.xyz;
        let p_near_h = pt.inv_view_proj * vec4<f32>(ndc, 1.0, 1.0);
        let p_far_h = pt.inv_view_proj * vec4<f32>(ndc, 0.5, 1.0);
        let p_near = p_near_h.xyz / p_near_h.w;
        let p_far = p_far_h.xyz / p_far_h.w;
        var ray_origin = p_near;
        var ray_dir = normalize(p_far - p_near);
"#;

pub(super) const MAIN_PRIMARY_RAY_MOTION_WGSL: &str = r#"
        let ray_time = 1.0 - rand_f32(&rng) * pt.lens_params.w;
        var cam_pos = pt.camera_pos.xyz;
        var cam_right = pt.cam_right_fov.xyz;
        var cam_up = pt.cam_up_aspect.xyz;
        var cam_fwd = pt.camera_forward.xyz;
        var ray_origin = vec3<f32>(0.0);
        var ray_dir = vec3<f32>(0.0, 0.0, -1.0);
        if ((pt.light_accel_info.w & 1u) != 0u) {
            cam_pos = mix(pt.prev_cam_pos.xyz, pt.camera_pos.xyz, ray_time);
            let cam_q = quat_slerp(pt.prev_cam_quat, pt.curr_cam_quat, ray_time);
            cam_right = quat_rot(cam_q, vec3<f32>(1.0, 0.0, 0.0));
            cam_up = quat_rot(cam_q, vec3<f32>(0.0, 1.0, 0.0));
            cam_fwd = quat_rot(cam_q, vec3<f32>(0.0, 0.0, -1.0));
            let cam_scale = mix(pt.prev_cam_pos.w, pt.cam_right_fov.w, ray_time);
            let aspect = pt.cam_up_aspect.w;
            if (pt.camera_pos.w > 0.5) {
                ray_dir = normalize(cam_fwd);
                ray_origin = cam_pos + cam_right * (ndc.x * aspect * cam_scale) + cam_up * (ndc.y * cam_scale) + ray_dir * pt.camera_forward.w;
            } else {
                let local_d = normalize(vec3<f32>(ndc.x * aspect * cam_scale, ndc.y * cam_scale, -1.0));
                ray_dir = normalize(cam_right * local_d.x + cam_up * local_d.y - cam_fwd * local_d.z);
                let near_t = pt.camera_forward.w / max(-local_d.z, 1e-4);
                ray_origin = cam_pos + ray_dir * near_t;
            }
        } else {
            let p_near_h = pt.inv_view_proj * vec4<f32>(ndc, 1.0, 1.0);
            let p_far_h = pt.inv_view_proj * vec4<f32>(ndc, 0.5, 1.0);
            let p_near = p_near_h.xyz / p_near_h.w;
            let p_far = p_far_h.xyz / p_far_h.w;
            ray_origin = p_near;
            ray_dir = normalize(p_far - p_near);
        }
"#;

pub(super) const MAIN_DOF_AND_CONE_WGSL: &str = r#"
        // 薄透镜景深：在焦平面 z_view = focus_distance 处交汇，按透镜半径在圆盘上均匀采样起点
        if (has_dof) {
            let focus_dist = pt.lens_params.y;
            let cos_fwd = max(dot(ray_dir, cam_fwd), 1e-4);
            let p_focus = cam_pos + ray_dir * (focus_dist / cos_fwd);
            let disk = sample_concentric_disk(rand_f32(&rng), rand_f32(&rng)) * pt.lens_params.x;
            let lens_pos = cam_pos + cam_right * disk.x + cam_up * disk.y;
            let new_dir = normalize(p_focus - lens_pos);
            let new_near_t = pt.camera_forward.w / max(dot(new_dir, cam_fwd), 1e-4);
            ray_origin = lens_pos + new_dir * new_near_t;
            ray_dir = new_dir;
        }

        // 光锥（Ray Cone）：跟踪每条光线的横向覆盖宽度与张角，用于贴图多级纹理层级选择
        let is_ortho_cam = pt.camera_pos.w > 0.5;
        var cone_width = select(pt.camera_forward.w * pt.lens_params.z, pt.lens_params.z, is_ortho_cam);
        var cone_spread = select(pt.lens_params.z, 0.0, is_ortho_cam);
"#;

pub(super) const MAIN_LOOP_BEGIN_WGSL: &str = r#"
        var throughput = vec3<f32>(1.0);
        var radiance = vec3<f32>(0.0);
        var sample_alpha = 1.0;
        var sample_albedo = vec3<f32>(1.0);
        var sample_depth = 0.0;
        var sample_normal = vec3<f32>(0.0);
        var sample_hit = 0.0;
        var last_bounce_delta = true;
        var last_bsdf_pdf = 0.0;
        var recorded_primary = false;
        var in_volume = false;
        var vol_density = 0.0;
        var vol_albedo = vec3<f32>(0.0);
        var vol_g = 0.0;
        var vol_inst_idx = 0xFFFFFFFFu;
        // 只存实例编号。32 次表面反弹可完整穿过 16 个嵌套的闭合物体。
        var medium_ids: array<u32, 16>;
        var medium_count = 0u;
        var fog_evaluated = false;
        var bounce = 0u;

        // 限制总迭代步数（含穿透纯体积边界的额外步数），杜绝死循环
        for (var iter = 0u; iter < 64u; iter = iter + 1u) {
            let hit = trace_closest(ray_origin, ray_dir, 0.0, 1e6, ray_time, &rng);
"#;

pub(super) const MAIN_VOLUME_STEP_WGSL: &str = r#"
            // A. 处于材质内部均匀介质中：对点/聚光做等角 + 自由程 MIS，并按自由程采样处理其他光源与多次散射
            if (in_volume && vol_density > 1e-6) {
                let max_seg = select(1e5, hit.t, hit.hit);
                let free_s = -log(max(1.0 - rand_f32(&rng), 1e-7)) / vol_density;
                let scattered = free_s < max_seg;
                let use_eq_mis = pt.config.y > 0u && pt.config.y <= 4u && (pt.light_accel_info.w & 16u) == 0u;
                if (use_eq_mis) {
                    let local_mis = eval_volume_local_lights_mis(
                        ray_origin, ray_dir, max_seg, vol_density, scattered, free_s, 1.0, 1.0, 1.0,
                        vol_g, vol_albedo, true, vol_density, vol_inst_idx, bounce, ray_time, &rng,
                    );
                    radiance += throughput * local_mis;
                }
                if (scattered) {
                    let p_scat = ray_origin + ray_dir * free_s;
                    if (!recorded_primary) {
                        recorded_primary = true;
                        sample_albedo = max(vol_albedo, vec3<f32>(0.05));
                        let persp_d = max(dot(p_scat - cam_pos, cam_fwd), 1e-5);
                        sample_depth = select(persp_d, max(free_s, 1e-5), is_ortho_cam);
                        sample_normal = -ray_dir;
                        sample_hit = 1.0;
                    }
                    // 自由程采样 PDF 与透射率精确抵消，仅乘单次散射反照率（吸收按 1 - vol_albedo）
                    throughput *= vol_albedo;
                    let vol_dir = eval_volume_direct_lighting(
                        p_scat, ray_dir, vol_g, vec3<f32>(1.0), true, vol_density, vol_inst_idx, false, !use_eq_mis, bounce, ray_time, &rng,
                    );
                    radiance += throughput * vol_dir;

                    if (bounce >= max_bounces) {
                        break;
                    }
                    let next_d = sample_hg(ray_dir, vol_g, rand_f32(&rng), rand_f32(&rng));
                    last_bsdf_pdf = eval_hg(dot(ray_dir, next_d), vol_g);
                    last_bounce_delta = false;
                    cone_width += cone_spread * free_s;
                    cone_spread += 0.25;
                    ray_origin = p_scat;
                    ray_dir = next_d;
                    bounce = bounce + 1u;
                    if (bounce >= 3u) {
                        let p_surv = clamp(max(throughput.x, max(throughput.y, throughput.z)), 0.05, 0.95);
                        if (rand_f32(&rng) > p_surv) {
                            break;
                        }
                        throughput /= p_surv;
                    }
                    continue;
                }
            }

            // B. 全局大气雾（单次散射近似）：仅对首条主光线沿有效雾程做截断指数 + 点/聚光等角 MIS 采样并衰减后方表面/天空
            if (!fog_evaluated && bounce == 0u && !in_volume && pt.backdrop_fog0.y > 1e-6) {
                fog_evaluated = true;
                let sigma_f = pt.backdrop_fog0.y;
                let fog_start = pt.backdrop_fog0.z;
                let max_fog_dist = clamp(5.0 / sigma_f, 25.0, 120.0);
                let seg_end = select(max_fog_dist, hit.t, hit.hit);
                let eff_len = max(seg_end - fog_start, 0.0);
                if (eff_len > 1e-4) {
                    let tr_raw = exp(-sigma_f * eff_len);
                    let one_minus_tr = max(1.0 - tr_raw, 1e-7);
                    let scatter_w = min(1.0 - tr_raw, clamp(pt.fog_sun.w, 0.0, 1.0));
                    if (scatter_w > 1e-5) {
                        let u_f = rand_f32(&rng);
                        let s_f = -log(max(1.0 - u_f * (1.0 - tr_raw), 1e-7)) / sigma_f;
                        let seg_o = ray_origin + ray_dir * fog_start;
                        let p_fog = seg_o + ray_dir * s_f;
                        let fog_g = clamp(0.65 * pt.extra.x / (pt.extra.x + 0.35), 0.0, 0.78);
                        let fog_albedo = clamp(pt.fog_color.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
                        let use_eq_mis = pt.config.y > 0u && pt.config.y <= 4u && (pt.light_accel_info.w & 16u) == 0u;
                        if (use_eq_mis) {
                            let inv_norm = 1.0 / one_minus_tr;
                            let opacity_scale = scatter_w * inv_norm;
                            let fog_local = eval_volume_local_lights_mis(
                                seg_o, ray_dir, eff_len, sigma_f, true, s_f, inv_norm, scatter_w, opacity_scale,
                                fog_g, fog_albedo, false, 0.0, 0xFFFFFFFFu, 0u, ray_time, &rng,
                            );
                            radiance += throughput * fog_local;
                        }
                        let fog_in = eval_volume_direct_lighting(
                            p_fog, ray_dir, fog_g, fog_albedo, false, 0.0, 0xFFFFFFFFu, true, !use_eq_mis, 0u, ray_time, &rng,
                        );
                        radiance += throughput * scatter_w * fog_in;
                        throughput *= (1.0 - scatter_w);
                    }
                }
            }
"#;

pub(super) const MAIN_MISS_WGSL: &str = r#"
            if (!hit.hit) {
                if (bounce == 0u && !recorded_primary) {
                    let bg = eval_backdrop(ray_dir, ndc);
                    radiance += throughput * bg.rgb;
                    sample_alpha = select(max(bg.a, 1.0 - throughput.x), bg.a, bg.a > 0.5);
                    sample_albedo = vec3<f32>(1.0);
                    sample_depth = 0.0;
                    sample_normal = vec3<f32>(0.0);
                    sample_hit = 0.0;
                } else if (pt.env_params.y > 1e-4) {
                    let env_rad = sample_env_radiance(ray_dir);
                    var mis = 1.0;
                    if (!last_bounce_delta && pt.env_params.w > 0.5) {
                        let env_pdf = eval_env_pdf(ray_dir);
                        mis = power_heuristic(last_bsdf_pdf, env_pdf);
                    }
                    radiance += throughput * clamp_bounce(env_rad * mis, bounce, pt.env_params.x);
                }
                break;
            }
"#;

pub(super) const MAIN_SURFACE_SETUP_WGSL: &str = r#"
            let inst = instances[hit.instance_idx];
            let mat = materials[inst.geom_info.z];

            let base_idx = inst.geom_info.y + hit.primitive_idx * 3u;
            let v0 = vertices[inst.geom_info.x + indices[base_idx + 0u]];
            let v1 = vertices[inst.geom_info.x + indices[base_idx + 1u]];
            let v2 = vertices[inst.geom_info.x + indices[base_idx + 2u]];
            let b = hit.barycentrics;
            let w0 = 1.0 - b.x - b.y;

            var hit_t = hit.t;
            var hit_pos = ray_origin + ray_dir * hit_t;
            cone_width += cone_spread * hit_t;

            let p0_w = inst_o2w_point(inst, v0.position, ray_time);
            let p1_w = inst_o2w_point(inst, v1.position, ray_time);
            let p2_w = inst_o2w_point(inst, v2.position, ray_time);
            let geom_cross = cross(p1_w - p0_w, p2_w - p0_w);
            let geom_len2 = dot(geom_cross, geom_cross);
            var geom_n = select(-ray_dir, geom_cross * inverseSqrt(geom_len2), geom_len2 > 1e-12);

            let local_n = pool_normal(v0) * w0 + pool_normal(v1) * b.x + pool_normal(v2) * b.y;
            let wn_raw = inst_normal_dir(inst, local_n, ray_time);
            let wn_len2 = dot(wn_raw, wn_raw);
            var shading_n = select(geom_n, wn_raw * inverseSqrt(wn_len2), wn_len2 > 1e-12);
            if (dot(geom_n, shading_n) < 0.0) {
                geom_n = -geom_n;
            }

            var entering = dot(geom_n, -ray_dir) >= 0.0;
            var ff_geom_n = select(-geom_n, geom_n, entering);
            var n = select(-shading_n, shading_n, entering);
            let eps = max(1e-4, hit_t * 1e-4);
"#;

pub(super) const MAIN_PURE_VOLUME_BOUNDARY_WGSL: &str = r#"
            // 纯体积边界（有内部体积密度但未开启玻璃透射）：无表面反射/折射，直接进入或退出均匀介质，不消耗表面弹射次数
            if (mat.volume.w > 1e-6 && mat.extra.w <= 0.001) {
                if (entering) {
                    in_volume = true;
                    vol_density = mat.volume.w;
                    vol_albedo = clamp(mat.volume.xyz, vec3<f32>(0.0), vec3<f32>(1.0));
                    vol_g = clamp(mat.attenuation.w, -0.99, 0.99);
                    vol_inst_idx = hit.instance_idx;
                } else {
                    in_volume = false;
                    vol_density = 0.0;
                    vol_inst_idx = 0xFFFFFFFFu;
                }
                ray_origin = hit_pos - ff_geom_n * eps;
                continue;
            }
"#;

pub(super) const MAIN_SURFACE_SHADE_AND_TRANS_WGSL: &str = r#"
            // 剖面盖（路径追踪）：主光线首次命中被剖掉物体的背面（从内部穿出）时，改到最近穿过的带盖剖切平面上按漫反射着色
            var hit_clip_cap = false;
            var cap_albedo = vec3<f32>(0.0);
            if (bounce == 0u && !entering && (inst.bvh_info.z & 1u) != 0u && pt.bvh_info.y > 0u) {
                let clip_count = pt.bvh_info.y;
                var best_cap_t = -1.0;
                var best_cap_n = vec3<f32>(0.0, 1.0, 0.0);
                var best_cap_c = vec3<f32>(0.0);
                for (var ci = 0u; ci < clip_count; ci = ci + 1u) {
                    let cap_c = pt.clip_caps[ci];
                    if (cap_c.w < 0.5) {
                        continue;
                    }
                    let pl = pt.clip_planes[ci];
                    let denom = dot(pl.xyz, ray_dir);
                    if (denom >= -1e-6) {
                        continue;
                    }
                    let tp = (pl.w - dot(pl.xyz, ray_origin)) / denom;
                    if (tp <= 0.0 || tp >= hit_t || tp <= best_cap_t) {
                        continue;
                    }
                    let pp = ray_origin + ray_dir * tp;
                    var inside_others = true;
                    for (var cj = 0u; cj < clip_count; cj = cj + 1u) {
                        if (cj != ci) {
                            let oj = pt.clip_planes[cj];
                            if (dot(oj.xyz, pp) > oj.w + 1e-4) {
                                inside_others = false;
                                break;
                            }
                        }
                    }
                    if (inside_others) {
                        best_cap_t = tp;
                        best_cap_n = pl.xyz;
                        best_cap_c = cap_c.rgb;
                    }
                }
                if (best_cap_t > 0.0) {
                    hit_clip_cap = true;
                    hit_t = best_cap_t;
                    hit_pos = ray_origin + ray_dir * hit_t;
                    geom_n = best_cap_n;
                    ff_geom_n = best_cap_n;
                    n = best_cap_n;
                    entering = true;
                    cap_albedo = best_cap_c;
                }
            }

            let uv0_raw = v0.uv;
            let uv1_raw = v1.uv;
            let uv2_raw = v2.uv;
            let uv_raw = uv0_raw * w0 + uv1_raw * b.x + uv2_raw * b.y;
            let uv = surface_uv(uv_raw, mat, inst);
            let vcol = v0.color * w0 + v1.color * b.x + v2.color * b.y;

            // 光锥贴图细节层级基础项（仅当前材质绑定了贴图时计算，无贴图零开销）
            let has_any_tex = !hit_clip_cap && (mat.tex0.x >= 0 || mat.tex0.y >= 0 || mat.tex0.z >= 0 || mat.tex1.x >= 0);
            var tex_lod_base = -100.0;
            if (has_any_tex && (pt.light_accel_info.w & 8u) == 0u) {
                let uv0_t = transform_uv(uv0_raw, mat.uv_xform, mat.trans.z, mat.trans.w);
                let uv1_t = transform_uv(uv1_raw, mat.uv_xform, mat.trans.z, mat.trans.w);
                let uv2_t = transform_uv(uv2_raw, mat.uv_xform, mat.trans.z, mat.trans.w);
                // 分了格子时这一块只占整张贴图的一小份
                let grid = vec2<f32>(f32(mat.tex1.w >> 12u), f32(mat.tex1.w & 0xfff));
                let duv1 = (uv1_t - uv0_t) / grid;
                let duv2 = (uv2_t - uv0_t) / grid;
                let t_area = abs(duv1.x * duv2.y - duv2.x * duv1.y);
                let p_area = sqrt(max(geom_len2, 0.0));
                if (t_area > 1e-12 && p_area > 1e-12 && cone_width > 1e-12) {
                    let cos_inc = max(abs(dot(ray_dir, geom_n)), 0.1);
                    tex_lod_base = 0.5 * log2(t_area / p_area) + log2(cone_width / cos_inc);
                }
            }

            // 法线贴图（剖面盖保持平面法线）
            if (!hit_clip_cap && mat.tex0.z >= 0) {
                let local_t = pool_tangent(v0).xyz * w0 + pool_tangent(v1).xyz * b.x + pool_tangent(v2).xyz * b.y;
                let hand = pool_tangent(v0).w;
                let wt_raw = inst_o2w_dir(inst, local_t, ray_time);
                let ortho_t = wt_raw - n * dot(wt_raw, n);
                let ot_len2 = dot(ortho_t, ortho_t);
                if (ot_len2 > 1e-10) {
                    let t_vec = ortho_t * inverseSqrt(ot_len2);
                    let b_vec = cross(n, t_vec) * hand;
                    let tex_nrm = sample_mat_tex_lod(mat.tex0.z, uv, tex_lod_base).xyz;
                    var map_n = tex_nrm * 2.0 - vec3<f32>(1.0);
                    map_n = vec3<f32>(map_n.xy * mat.extra.y, map_n.z);
                    let mapped = normalize(t_vec * map_n.x + b_vec * map_n.y + n * map_n.z);
                    if (dot(mapped, ff_geom_n) > 0.01) {
                        n = mapped;
                    }
                }
            }

            // 首次命中记录线性深度与世界法线辅助图（跨样本累积平滑，消除景深/运动模糊/烟雾区域的辅助图随机雪花）
            if (bounce == 0u && !recorded_primary) {
                let persp_d = max(dot(hit_pos - cam_pos, cam_fwd), 1e-5);
                sample_depth = select(persp_d, max(hit_t, 1e-5), is_ortho_cam);
                sample_normal = n;
                sample_hit = 1.0;
            }

            let v = -ray_dir;

            // 材质贴图采样（应用光锥多级纹理层级）
            var tex_base = vec4<f32>(1.0);
            if (!hit_clip_cap && mat.tex0.x >= 0) {
                tex_base = sample_mat_tex_lod(mat.tex0.x, uv, tex_lod_base);
            }
            var tex_mr = vec4<f32>(1.0);
            if (!hit_clip_cap && mat.tex0.y >= 0) {
                tex_mr = sample_mat_tex_lod(mat.tex0.y, uv, tex_lod_base);
            }
            var tex_emissive = vec3<f32>(1.0);
            if (!hit_clip_cap && mat.tex1.x >= 0) {
                tex_emissive = sample_mat_tex_lod(mat.tex1.x, uv, tex_lod_base).rgb;
            }

            let base_rgba = mat.base_color * inst.inst_color * vcol * tex_base;
            let albedo = select(max(base_rgba.rgb, vec3<f32>(0.0)), cap_albedo, hit_clip_cap);
            let metallic = select(clamp(mat.pbr.x * tex_mr.b, 0.0, 1.0), 0.0, hit_clip_cap);
            let roughness = select(clamp(mat.pbr.y * tex_mr.g, 0.04, 1.0), 0.9, hit_clip_cap);
            let alpha = roughness * roughness;
            let reflectance = select(mat.pbr.z, 0.0, hit_clip_cap);
            let clearcoat = select(clamp(mat.pbr.w, 0.0, 1.0), 0.0, hit_clip_cap);
            let cc_rough = clamp(mat.extra.x, 0.04, 1.0);
            let cc_alpha = cc_rough * cc_rough;
            let transmission = select(clamp(mat.extra.w, 0.0, 1.0), 0.0, hit_clip_cap);
            let ior = max(mat.trans.x, 1.0);
            let thickness = max(mat.trans.y, 0.01);
            var outside_ior = 1.0;
            var parent = 0xFFFFFFFFu;
            if (HAS_GLASS && medium_count > 0u) {
                let top = medium_ids[medium_count - 1u];
                let current = materials[instances[top].geom_info.z];
                // 每段路程只按当前介质吸收，包括抵达内层前以及内部反射后的路程。
                if (!in_volume) {
                    throughput *= medium_transmittance(current.attenuation.rgb, hit.t, current.trans.y);
                }
                if (entering) {
                    parent = top;
                } else if (transmission > 0.001) {
                    // 交叠物体可能先离开下层，移除该项而保持当前介质不变。
                    if (top != hit.instance_idx) {
                        var index = 0u;
                        while (index < medium_count && medium_ids[index] != hit.instance_idx) {
                            index += 1u;
                        }
                        if (index < medium_count) {
                            for (var k = index; k + 1u < medium_count; k += 1u) {
                                medium_ids[k] = medium_ids[k + 1u];
                            }
                            medium_count -= 1u;
                            ray_origin = hit_pos - ff_geom_n * eps;
                            continue;
                        }
                        parent = top;
                    } else if (medium_count > 1u) {
                        parent = medium_ids[medium_count - 2u];
                    }
                }
                if (parent != 0xFFFFFFFFu) {
                    outside_ior = max(materials[instances[parent].geom_info.z].trans.x, 1.0);
                }
            }
            let unlit = !hit_clip_cap && ((mat.tex1.z & 2) != 0);

            // 从透射介质内部射出：无内部体积时应用 Beer-Lambert 衰减；有体积时已由自由程采样处理
            if (!entering && transmission > 0.001) {
                if (bounce == 0u && !recorded_primary) {
                    sample_albedo = vec3<f32>(1.0);
                    recorded_primary = true;
                }
                // 相机本身位于介质内部时，首次命中可能就是背面。
                if (!in_volume && medium_count == 0u) {
                    throughput *= medium_transmittance(mat.attenuation.rgb, hit.t, thickness);
                }

                if (bounce >= max_bounces) {
                    break;
                }
                let onb = build_onb(n);
                let v_local = vec3<f32>(dot(v, onb[0]), dot(v, onb[1]), max(dot(v, onb[2]), 1e-4));
                let h_local = sample_ggx_vndf(v_local, alpha, rand_f32(&rng), rand_f32(&rng));
                let h = normalize(onb * h_local);
                let v_dot_h = max(dot(v, h), 1e-4);
                let n_dot_v = max(dot(n, v), 1e-4);
                let f_diel = fresnel_dielectric(v_dot_h, ior, outside_ior);
                let refr = refract(-v, h, ior / outside_ior);
                let is_tir = dot(refr, refr) < 0.5;
                if (is_tir || rand_f32(&rng) < f_diel) {
                    let refl = normalize(reflect(-v, h));
                    if (dot(refl, ff_geom_n) <= 0.0) {
                        break;
                    }
                    let n_dot_l = max(dot(n, refl), 1e-4);
                    throughput *= ggx_g2_over_g1(n_dot_v, n_dot_l, alpha);
                    ray_origin = hit_pos + ff_geom_n * eps;
                    ray_dir = refl;
                } else {
                    let next_d = normalize(refr);
                    if (dot(next_d, -ff_geom_n) <= 0.0) {
                        break;
                    }
                    let n_dot_l = max(dot(-n, next_d), 1e-4);
                    throughput *= ggx_g2_over_g1(n_dot_v, n_dot_l, alpha);
                    ray_origin = hit_pos - ff_geom_n * eps;
                    ray_dir = next_d;
                    if (HAS_GLASS && medium_count > 0u && medium_ids[medium_count - 1u] == hit.instance_idx) {
                        medium_count -= 1u;
                    }
                    vol_density = 0.0;
                    vol_inst_idx = parent;
                    if (parent != 0xFFFFFFFFu) {
                        let outer = materials[instances[parent].geom_info.z];
                        vol_density = outer.volume.w;
                        vol_albedo = clamp(outer.volume.xyz, vec3<f32>(0.0), vec3<f32>(1.0));
                        vol_g = clamp(outer.attenuation.w, -0.99, 0.99);
                    }
                    in_volume = vol_density > 1e-6;
                }
                cone_spread += roughness * roughness * 0.5;
                last_bounce_delta = true;
                bounce = bounce + 1u;
                if (bounce >= 3u) {
                    let p_surv = clamp(max(throughput.x, max(throughput.y, throughput.z)), 0.05, 0.95);
                    if (rand_f32(&rng) > p_surv) {
                        break;
                    }
                    throughput /= p_surv;
                }
                continue;
            }

            // 自发光（与发光三角形 NEE 做多重重要性采样）及无光照材质
            let raw_emit = select(mat.emissive_cutoff.xyz * tex_emissive, vec3<f32>(0.0), hit_clip_cap);
            let mat_em_luma = rgb_luma(mat.emissive_cutoff.xyz);
            var emit_mis = 1.0;
            if (bounce > 0u && !last_bounce_delta && !hit_clip_cap && mat_em_luma > 1e-5
                && pt.light_accel_info.z > 0u && (pt.light_accel_info.w & 4u) == 0u)
            {
                let cos_l = abs(dot(geom_n, -ray_dir));
                let p_omega_light = (mat_em_luma * pt.emissive_params.y) * (hit_t * hit_t) / max(cos_l, 1e-6);
                emit_mis = power_heuristic(last_bsdf_pdf, p_omega_light);
            }
            var total_emit = raw_emit * emit_mis;
            if (unlit) {
                if (bounce == 0u && !recorded_primary) {
                    sample_albedo = albedo;
                    recorded_primary = true;
                }
                total_emit += albedo;
            }
            radiance += throughput * clamp_bounce(total_emit, bounce, pt.env_params.x);
            if (unlit) {
                break;
            }

            let n_dot_v = max(dot(n, v), 1e-4);
            let dielectric_f0 = dielectric_reflection(ior / outside_ior, reflectance, transmission);
            let f0 = mix(dielectric_f0, albedo, metallic);

            let lut = textureSampleLevel(brdf_lut, brdf_sampler, vec2<f32>(n_dot_v, roughness), 0.0).rg;
            let e_ggx = max(lut.x + lut.y, 0.05);
            let ms_comp = vec3<f32>(1.0) + f0 * (1.0 / e_ggx - 1.0);
            let r_spec = clamp((f0 * lut.x + vec3<f32>(lut.y)) * ms_comp, vec3<f32>(0.0), vec3<f32>(1.0));
            let kd = (vec3<f32>(1.0) - r_spec) * (1.0 - metallic) * (1.0 - transmission);
            let kt = (vec3<f32>(1.0) - r_spec) * (1.0 - metallic) * transmission;

            var r_cc = 0.0;
            if (clearcoat > 0.001) {
                let cc_lut = textureSampleLevel(brdf_lut, brdf_sampler, vec2<f32>(n_dot_v, cc_rough), 0.0).rg;
                r_cc = clamp((0.04 * cc_lut.x + cc_lut.y) * clearcoat, 0.0, 0.95);
            }
            let base_atten = 1.0 - r_cc;

            if (bounce == 0u && !recorded_primary) {
                let eff_refl = base_atten * (kd * albedo + r_spec) + vec3<f32>(r_cc);
                let metal_or_diel = mix(eff_refl, f0, metallic);
                sample_albedo = mix(metal_or_diel, vec3<f32>(1.0), transmission);
                recorded_primary = true;
            }

            let w_cc = r_cc;
            let w_spec = base_atten * max(r_spec.x, max(r_spec.y, r_spec.z));
            let w_diff = base_atten * max(kd.x * albedo.x, max(kd.y * albedo.y, kd.z * albedo.z));
            let w_trans = base_atten * max(kt.x * albedo.x, max(kt.y * albedo.y, kt.z * albedo.z));
            let w_sum = w_cc + w_spec + w_diff + w_trans;
            if (w_sum <= 1e-6) {
                break;
            }
            let p_cc = w_cc / w_sum;
            let p_spec = w_spec / w_sum;
            let p_diff = w_diff / w_sum;
            let p_trans = w_trans / w_sum;

            var bsdf: BsdfParams;
            bsdf.albedo = albedo;
            bsdf.f0 = f0;
            bsdf.ms_comp = ms_comp;
            bsdf.kd = kd;
            bsdf.alpha = alpha;
            bsdf.clearcoat = clearcoat;
            bsdf.cc_alpha = cc_alpha;
            bsdf.base_atten = base_atten;
            bsdf.p_cc = p_cc;
            bsdf.p_spec = p_spec;
            bsdf.p_diff = p_diff;
"#;

pub(super) const MAIN_BSDF_AND_NEE_STD_WGSL: &str = concat!(r#"
            let shadow_origin = hit_pos + ff_geom_n * eps;
            radiance += throughput * eval_surface_direct_lighting(
                hit_pos, shadow_origin, n, ff_geom_n, v, eps, bsdf, bounce, ray_time, &rng,
            );

            if (bounce >= max_bounces) {
                break;
            }

            // --- BSDF 采样生成下一段光线 ---
            let onb = build_onb(n);
            let v_local = vec3<f32>(dot(v, onb[0]), dot(v, onb[1]), max(dot(v, onb[2]), 1e-4));
            let choice = rand_f32(&rng);
            let u1 = rand_f32(&rng);
            let u2 = rand_f32(&rng);

"#, include_str!("../transmit.wgsl"), r#"            } else {
                var next_d = vec3<f32>(0.0);
                var picked_rough = 1.0;
                if (choice < p_trans + p_cc) {
                    let h_local = sample_ggx_vndf(v_local, cc_alpha, u1, u2);
                    let h = normalize(onb * h_local);
                    next_d = normalize(reflect(-v, h));
                    picked_rough = cc_rough;
                } else if (choice < p_trans + p_cc + p_spec) {
                    let h_local = sample_ggx_vndf(v_local, alpha, u1, u2);
                    let h = normalize(onb * h_local);
                    next_d = normalize(reflect(-v, h));
                    picked_rough = roughness;
                } else {
                    let l_local = sample_cosine_hemisphere(u1, u2);
                    next_d = normalize(onb * l_local);
                    picked_rough = 1.0;
                }

                let n_dot_l = dot(n, next_d);
                if (n_dot_l <= 0.0 || dot(ff_geom_n, next_d) <= 0.0) {
                    break;
                }
                let pdf = eval_bsdf_reflect_pdf(n, v, next_d, bsdf);
                if (pdf <= 1e-6) {
                    break;
                }
                let f = eval_bsdf_reflect(n, v, next_d, bsdf);
                throughput *= f * (n_dot_l / pdf);
                ray_origin = hit_pos + ff_geom_n * eps;
                ray_dir = next_d;
                cone_spread += picked_rough * picked_rough * 0.5;
                last_bounce_delta = false;
                last_bsdf_pdf = pdf;
            }
"#);

pub(super) const MAIN_BSDF_AND_NEE_SSS_WGSL: &str = concat!(r#"
            let has_sss = !hit_clip_cap && entering && mat.subsurface.w > 1e-5 && (1.0 - metallic) > 1e-4 && transmission <= 0.001 && p_diff > 1e-5;
            var nee_bsdf = bsdf;
            if (has_sss) {
                // 漫反射能量改走内部随机游走，在出射点做直接光照估计，避免入射点重复计算
                nee_bsdf.kd = vec3<f32>(0.0);
                nee_bsdf.p_diff = 0.0;
            }
            let shadow_origin = hit_pos + ff_geom_n * eps;
            radiance += throughput * eval_surface_direct_lighting(
                hit_pos, shadow_origin, n, ff_geom_n, v, eps, nee_bsdf, bounce, ray_time, &rng,
            );

            if (bounce >= max_bounces) {
                break;
            }

            // --- BSDF 采样生成下一段光线（或进入次表面随机游走） ---
            let onb = build_onb(n);
            let v_local = vec3<f32>(dot(v, onb[0]), dot(v, onb[1]), max(dot(v, onb[2]), 1e-4));
            let choice = rand_f32(&rng);
            let u1 = rand_f32(&rng);
            let u2 = rand_f32(&rng);

"#, include_str!("../transmit.wgsl"), r#"            } else if (has_sss && choice >= p_trans + p_cc + p_spec) {
                let sss_res = run_subsurface_walk(
                    hit.instance_idx, hit_pos, ff_geom_n, albedo, mat.subsurface.xyz, mat.subsurface.w, eps, ray_time, &rng,
                );
                if (!sss_res.exited) {
                    break;
                }
                throughput *= (base_atten * kd * sss_res.weight) / max(p_diff, 1e-6);

                // 在出射点以单位反照率漫反射着色（反照率已体现在内部随机游走的单次散射反照率中）
                var exit_bsdf: BsdfParams;
                exit_bsdf.albedo = vec3<f32>(1.0);
                exit_bsdf.f0 = vec3<f32>(0.0);
                exit_bsdf.ms_comp = vec3<f32>(1.0);
                exit_bsdf.kd = vec3<f32>(1.0);
                exit_bsdf.alpha = 1.0;
                exit_bsdf.clearcoat = 0.0;
                exit_bsdf.cc_alpha = 1.0;
                exit_bsdf.base_atten = 1.0;
                exit_bsdf.p_cc = 0.0;
                exit_bsdf.p_spec = 0.0;
                exit_bsdf.p_diff = 1.0;

                let exit_eps = max(1e-4, length(sss_res.exit_pos - hit_pos) * 1e-4);
                let exit_shadow_origin = sss_res.exit_pos + sss_res.exit_geom_n * exit_eps;
                radiance += throughput * eval_surface_direct_lighting(
                    sss_res.exit_pos, exit_shadow_origin, sss_res.exit_n, sss_res.exit_geom_n, sss_res.exit_n, exit_eps, exit_bsdf, bounce, ray_time, &rng,
                );

                let exit_onb = build_onb(sss_res.exit_n);
                let next_d = normalize(exit_onb * sample_cosine_hemisphere(rand_f32(&rng), rand_f32(&rng)));
                let n_dot_l = dot(sss_res.exit_n, next_d);
                if (n_dot_l <= 0.0 || dot(sss_res.exit_geom_n, next_d) <= 0.0) {
                    break;
                }
                ray_origin = exit_shadow_origin;
                ray_dir = next_d;
                cone_spread += 0.5;
                last_bounce_delta = false;
                last_bsdf_pdf = n_dot_l * INV_PI;
            } else {
                var next_d = vec3<f32>(0.0);
                var picked_rough = 1.0;
                if (choice < p_trans + p_cc) {
                    let h_local = sample_ggx_vndf(v_local, cc_alpha, u1, u2);
                    let h = normalize(onb * h_local);
                    next_d = normalize(reflect(-v, h));
                    picked_rough = cc_rough;
                } else if (choice < p_trans + p_cc + p_spec) {
                    let h_local = sample_ggx_vndf(v_local, alpha, u1, u2);
                    let h = normalize(onb * h_local);
                    next_d = normalize(reflect(-v, h));
                    picked_rough = roughness;
                } else {
                    let l_local = sample_cosine_hemisphere(u1, u2);
                    next_d = normalize(onb * l_local);
                    picked_rough = 1.0;
                }

                let n_dot_l = dot(n, next_d);
                if (n_dot_l <= 0.0 || dot(ff_geom_n, next_d) <= 0.0) {
                    break;
                }
                let eval_p = nee_bsdf;
                let pdf = eval_bsdf_reflect_pdf(n, v, next_d, eval_p);
                if (pdf <= 1e-6) {
                    break;
                }
                let f = eval_bsdf_reflect(n, v, next_d, eval_p);
                throughput *= f * (n_dot_l / pdf);
                ray_origin = hit_pos + ff_geom_n * eps;
                ray_dir = next_d;
                cone_spread += picked_rough * picked_rough * 0.5;
                last_bounce_delta = false;
                last_bsdf_pdf = pdf;
            }
"#);

pub(super) const MAIN_LOOP_END_WGSL: &str = r#"
            bounce = bounce + 1u;
            if (bounce >= 3u) {
                let p_surv = clamp(max(throughput.x, max(throughput.y, throughput.z)), 0.05, 0.95);
                if (rand_f32(&rng) > p_surv) {
                    break;
                }
                throughput /= p_surv;
            }
        }

        let finite_rad = select(vec3<f32>(0.0), max(radiance, vec3<f32>(0.0)), all(radiance == radiance) && all(radiance < vec3<f32>(1e20)));
        let premul_rgb = finite_rad * sample_alpha;
        let sample_luma = dot(premul_rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
        pixel_samples += 1.0;
        let delta_l = sample_luma - mean_luma;
        mean_luma += delta_l / pixel_samples;
        m2_luma += delta_l * (sample_luma - mean_luma);
        sum_luma2 += sample_luma * sample_luma;

        accum0 += vec4<f32>(premul_rgb, sample_alpha);
        accum2 += vec4<f32>(sample_albedo, sample_depth);
        accum3 += vec4<f32>(sample_normal, sample_hit);
    }

    let safe_n = max(pixel_samples, 1.0);
    let inv_total = 1.0 / safe_n;
    accum1 = vec4<f32>(m2_luma, mean_luma, pixel_samples, sum_luma2);
    textureStore(accum_out, px, 0u, accum0);
    textureStore(accum_out, px, 1u, accum1);
    textureStore(accum_out, px, 2u, accum2);
    textureStore(accum_out, px, 3u, accum3);
    textureStore(out_rgba16, px, 0u, accum0 * inv_total);
    textureStore(out_rgba16, px, 2u, vec4<f32>(accum2.xyz * inv_total, 1.0));

    let hit_cnt = accum3.w;
    if (hit_cnt > 0.5) {
        let n_len2 = dot(accum3.xyz, accum3.xyz);
        let avg_n = select(vec3<f32>(0.0, 1.0, 0.0), accum3.xyz * inverseSqrt(n_len2), n_len2 > 1e-10);
        textureStore(out_rgba16, px, 1u, vec4<f32>(avg_n, hit_cnt * inv_total));
        textureStore(depth_out, px, vec4<f32>(accum2.w / hit_cnt, 0.0, 0.0, 0.0));
    } else {
        textureStore(out_rgba16, px, 1u, vec4<f32>(0.0));
        textureStore(depth_out, px, vec4<f32>(0.0));
    }
}
"#;
