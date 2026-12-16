            if (choice < p_trans) {
                let h_local = sample_ggx_vndf(v_local, alpha, u1, u2);
                let h = normalize(onb * h_local);
                let refr = refract(-v, h, outside_ior / ior);
                let tir = dot(refr, refr) < 0.5;
                let next_d = normalize(select(refr, reflect(-v, h), tir));
                let side = select(-1.0, 1.0, tir);
                if (side * dot(next_d, ff_geom_n) <= 0.0) {
                    break;
                }
                let n_dot_l = max(side * dot(n, next_d), 1e-4);
                let g_ratio = ggx_g2_over_g1(n_dot_v, n_dot_l, alpha);
                throughput *= (base_atten * kt * select(albedo, vec3<f32>(1.0), tir) * g_ratio) / max(p_trans, 1e-6);
                ray_origin = hit_pos + side * ff_geom_n * eps;
                ray_dir = next_d;
                // 只有真正穿过界面才切换介质。全反射仍在入射侧。
                if (!tir && HAS_GLASS) {
                    if (medium_count >= 16u) {
                        break;
                    }
                    medium_ids[medium_count] = hit.instance_idx;
                    medium_count += 1u;
                    in_volume = mat.volume.w > 1e-6;
                    vol_density = mat.volume.w;
                    vol_albedo = clamp(mat.volume.xyz, vec3<f32>(0.0), vec3<f32>(1.0));
                    vol_g = clamp(mat.attenuation.w, -0.99, 0.99);
                    vol_inst_idx = hit.instance_idx;
                }
                cone_spread += roughness * roughness * 0.5;
                last_bounce_delta = true;
