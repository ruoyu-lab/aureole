//! 路径追踪求交与体介质辅助 WGSL 片段（软件 BVH 遍历、硬件光线查询包装、候选命中透明裁切与体介质工具）。

pub(super) const CANDIDATE_ALPHA_WGSL: &str = r#"
// 判断世界坐标是否落入被剖掉的区域（保留 dot(n, p) < d）
fn is_point_clipped(p: vec3<f32>) -> bool {
    let count = pt.bvh_info.y;
    for (var i = 0u; i < count; i = i + 1u) {
        let pl = pt.clip_planes[i];
        if (dot(pl.xyz, p) > pl.w) {
            return true;
        }
    }
    return false;
}

// 非不透明与剖切候选交点测试（先按世界坐标跳过被剖掉的命中，再做 Mask/Blend 测试），硬件与软件共用
fn test_candidate_hit(inst_idx: u32, prim_idx: u32, bary: vec2<f32>, hit_pos: vec3<f32>, rng: ptr<function, u32>) -> bool {
    let inst = instances[inst_idx];
    if ((inst.bvh_info.z & 1u) != 0u && pt.bvh_info.y > 0u && is_point_clipped(hit_pos)) {
        return false;
    }
    let mat = materials[inst.geom_info.z];
    let alpha_mode = mat.tex1.y;
    if (alpha_mode == 0) {
        return true;
    }
    let base_idx = inst.geom_info.y + prim_idx * 3u;
    let v0 = vertices[inst.geom_info.x + indices[base_idx + 0u]];
    let v1 = vertices[inst.geom_info.x + indices[base_idx + 1u]];
    let v2 = vertices[inst.geom_info.x + indices[base_idx + 2u]];
    let w0 = 1.0 - bary.x - bary.y;
    let uv_raw = v0.uv * w0
               + v1.uv * bary.x
               + v2.uv * bary.y;
    let vcol_a = v0.color.a * w0 + v1.color.a * bary.x + v2.color.a * bary.y;
    var alpha = mat.base_color.a * inst.inst_color.a * vcol_a;
    if (mat.tex0.x >= 0) {
        let uv = surface_uv(uv_raw, mat, inst);
        alpha *= sample_mat_tex(mat.tex0.x, uv).a;
    }
    if (alpha_mode == 1) {
        return alpha >= mat.emissive_cutoff.w;
    }
    return rand_f32(rng) < clamp(alpha, 0.0, 1.0);
}
"#;

pub(super) const SW_BVH_BINDINGS_WGSL: &str = r#"
struct BvhNode {
    aabb_min: vec3<f32>,
    left: u32,
    aabb_max: vec3<f32>,
    right: u32,
    first_prim: u32,
    prim_count: u32,
    flags: u32,
    _pad: u32,
};

@group(1) @binding(0) var<storage, read> bvh_nodes: array<BvhNode>;
@group(1) @binding(3) var<storage, read> bvh_prims: array<u32>;
"#;

pub(super) const HW_MOTION_BVH_BINDINGS_WGSL: &str = r#"
struct BvhNode {
    aabb_min: vec3<f32>,
    left: u32,
    aabb_max: vec3<f32>,
    right: u32,
    first_prim: u32,
    prim_count: u32,
    flags: u32,
    _pad: u32,
};

@group(1) @binding(3) var<storage, read> bvh_prims: array<u32>;
@group(1) @binding(8) var<storage, read> bvh_nodes: array<BvhNode>;
"#;

pub(super) const BVH_TRAVERSAL_WGSL: &str = r#"
fn safe_inv_dir(d: vec3<f32>) -> vec3<f32> {
    let eps = 1e-12;
    return vec3<f32>(
        1.0 / select(d.x, select(-eps, eps, d.x >= 0.0), abs(d.x) < eps),
        1.0 / select(d.y, select(-eps, eps, d.y >= 0.0), abs(d.y) < eps),
        1.0 / select(d.z, select(-eps, eps, d.z >= 0.0), abs(d.z) < eps),
    );
}

fn intersect_aabb(origin: vec3<f32>, inv_dir: vec3<f32>, bmin: vec3<f32>, bmax: vec3<f32>, tmin: f32, tmax: f32) -> f32 {
    let t0 = (bmin - origin) * inv_dir;
    let t1 = (bmax - origin) * inv_dir;
    let tsmaller = min(t0, t1);
    let tbigger = max(t0, t1);
    let t_enter = max(max(tsmaller.x, tsmaller.y), max(tsmaller.z, tmin));
    let t_exit = min(min(tbigger.x, tbigger.y), min(tbigger.z, tmax));
    return select(1e30, t_enter, t_exit >= t_enter && t_exit >= tmin && t_enter <= tmax);
}

// 顶层 BVH → 按 ray_time 变换到物体空间 → 底层 BVH → Möller–Trumbore 求交（软件全场景与硬件运动实例共用）
fn trace_bvh_closest(origin: vec3<f32>, dir: vec3<f32>, tmin: f32, tmax: f32, ray_time: f32, rng: ptr<function, u32>) -> PtHit {
    var best: PtHit;
    best.hit = false;
    best.t = tmax;
    best.instance_idx = 0u;
    best.primitive_idx = 0u;
    best.barycentrics = vec2<f32>(0.0);
    best.front_face = true;

    let tlas_root = pt.bvh_info.x;
    if (tlas_root == 0xFFFFFFFFu) {
        return best;
    }

    let inv_dir_w = safe_inv_dir(dir);
    let root_node = bvh_nodes[tlas_root];
    let root_t = intersect_aabb(origin, inv_dir_w, root_node.aabb_min, root_node.aabb_max, tmin, best.t);
    if (root_t >= best.t) {
        return best;
    }

    var tlas_stack: array<u32, 64>;
    var tlas_stack_t: array<f32, 64>;
    tlas_stack[0] = tlas_root;
    tlas_stack_t[0] = root_t;
    var tlas_sp = 1u;

    var blas_stack: array<u32, 64>;
    var blas_stack_t: array<f32, 64>;

    while (tlas_sp > 0u) {
        tlas_sp = tlas_sp - 1u;
        let t_node_t = tlas_stack_t[tlas_sp];
        if (t_node_t >= best.t) {
            continue;
        }
        let t_node = bvh_nodes[tlas_stack[tlas_sp]];
        if (t_node.prim_count > 0u) {
            for (var ii = 0u; ii < t_node.prim_count; ii = ii + 1u) {
                let inst_idx = bvh_prims[t_node.first_prim + ii];
                let inst = instances[inst_idx];
                if ((inst.geom_info.w & 0x01u) == 0u) {
                    continue;
                }
                let ray_obj = inst_w2o_ray(inst, origin, dir, ray_time);
                let o_obj = ray_obj.o;
                let d_obj = ray_obj.d;
                let inv_d_obj = safe_inv_dir(d_obj);

                let blas_root = inst.bvh_info.x;
                let b_root_node = bvh_nodes[blas_root];
                let b_root_t = intersect_aabb(o_obj, inv_d_obj, b_root_node.aabb_min, b_root_node.aabb_max, tmin, best.t);
                if (b_root_t >= best.t) {
                    continue;
                }

                let v_off = inst.geom_info.x;
                let i_off = inst.geom_info.y;

                blas_stack[0] = blas_root;
                blas_stack_t[0] = b_root_t;
                var blas_sp = 1u;

                while (blas_sp > 0u) {
                    blas_sp = blas_sp - 1u;
                    if (blas_stack_t[blas_sp] >= best.t) {
                        continue;
                    }
                    let b_node = bvh_nodes[blas_stack[blas_sp]];
                    if (b_node.prim_count > 0u) {
                        let linear_scan = b_node.flags == 1u;
                        for (var k = 0u; k < b_node.prim_count; k = k + 1u) {
                            let tri_idx = select(bvh_prims[b_node.first_prim + k], b_node.first_prim + k, linear_scan);
                            let base_i = i_off + tri_idx * 3u;
                            let p0 = vertices[v_off + indices[base_i + 0u]].position;
                            let p1 = vertices[v_off + indices[base_i + 1u]].position;
                            let p2 = vertices[v_off + indices[base_i + 2u]].position;

                            let e1 = p1 - p0;
                            let e2 = p2 - p0;
                            let h = cross(d_obj, e2);
                            let det = dot(e1, h);
                            if (abs(det) > 1e-12) {
                                let inv_det = 1.0 / det;
                                let s = o_obj - p0;
                                let u = inv_det * dot(s, h);
                                if (u >= -1e-6 && u <= 1.0 + 1e-6) {
                                    let q = cross(s, e1);
                                    let v = inv_det * dot(d_obj, q);
                                    if (v >= -1e-6 && u + v <= 1.0 + 1e-6) {
                                        let t = inv_det * dot(e2, q);
                                        if (t >= tmin && t < best.t) {
                                            let uc = clamp(u, 0.0, 1.0);
                                            let vc = clamp(v, 0.0, 1.0 - uc);
                                            let bary = vec2<f32>(uc, vc);
                                            if (test_candidate_hit(inst_idx, tri_idx, bary, origin + dir * t, rng)) {
                                                best.hit = true;
                                                best.t = t;
                                                best.instance_idx = inst_idx;
                                                best.primitive_idx = tri_idx;
                                                best.barycentrics = bary;
                                                best.front_face = det > 0.0;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        let lc = b_node.left;
                        let rc = b_node.right;
                        let tl = intersect_aabb(o_obj, inv_d_obj, bvh_nodes[lc].aabb_min, bvh_nodes[lc].aabb_max, tmin, best.t);
                        let tr = intersect_aabb(o_obj, inv_d_obj, bvh_nodes[rc].aabb_min, bvh_nodes[rc].aabb_max, tmin, best.t);
                        let hit_l = tl < best.t;
                        let hit_r = tr < best.t;
                        if (hit_l && hit_r) {
                            if (tl <= tr) {
                                if (blas_sp < 64u) { blas_stack[blas_sp] = rc; blas_stack_t[blas_sp] = tr; blas_sp = blas_sp + 1u; }
                                if (blas_sp < 64u) { blas_stack[blas_sp] = lc; blas_stack_t[blas_sp] = tl; blas_sp = blas_sp + 1u; }
                            } else {
                                if (blas_sp < 64u) { blas_stack[blas_sp] = lc; blas_stack_t[blas_sp] = tl; blas_sp = blas_sp + 1u; }
                                if (blas_sp < 64u) { blas_stack[blas_sp] = rc; blas_stack_t[blas_sp] = tr; blas_sp = blas_sp + 1u; }
                            }
                        } else if (hit_l) {
                            if (blas_sp < 64u) { blas_stack[blas_sp] = lc; blas_stack_t[blas_sp] = tl; blas_sp = blas_sp + 1u; }
                        } else if (hit_r) {
                            if (blas_sp < 64u) { blas_stack[blas_sp] = rc; blas_stack_t[blas_sp] = tr; blas_sp = blas_sp + 1u; }
                        }
                    }
                }
            }
        } else {
            let lc = t_node.left;
            let rc = t_node.right;
            let tl = intersect_aabb(origin, inv_dir_w, bvh_nodes[lc].aabb_min, bvh_nodes[lc].aabb_max, tmin, best.t);
            let tr = intersect_aabb(origin, inv_dir_w, bvh_nodes[rc].aabb_min, bvh_nodes[rc].aabb_max, tmin, best.t);
            let hit_l = tl < best.t;
            let hit_r = tr < best.t;
            if (hit_l && hit_r) {
                if (tl <= tr) {
                    if (tlas_sp < 64u) { tlas_stack[tlas_sp] = rc; tlas_stack_t[tlas_sp] = tr; tlas_sp = tlas_sp + 1u; }
                    if (tlas_sp < 64u) { tlas_stack[tlas_sp] = lc; tlas_stack_t[tlas_sp] = tl; tlas_sp = tlas_sp + 1u; }
                } else {
                    if (tlas_sp < 64u) { tlas_stack[tlas_sp] = lc; tlas_stack_t[tlas_sp] = tl; tlas_sp = tlas_sp + 1u; }
                    if (tlas_sp < 64u) { tlas_stack[tlas_sp] = rc; tlas_stack_t[tlas_sp] = tr; tlas_sp = tlas_sp + 1u; }
                }
            } else if (hit_l) {
                if (tlas_sp < 64u) { tlas_stack[tlas_sp] = lc; tlas_stack_t[tlas_sp] = tl; tlas_sp = tlas_sp + 1u; }
            } else if (hit_r) {
                if (tlas_sp < 64u) { tlas_stack[tlas_sp] = rc; tlas_stack_t[tlas_sp] = tr; tlas_sp = tlas_sp + 1u; }
            }
        }
    }
    return best;
}

fn trace_bvh_shadow(origin: vec3<f32>, dir: vec3<f32>, tmin: f32, tmax: f32, ray_time: f32, rng: ptr<function, u32>) -> bool {
    let tlas_root = pt.bvh_info.x;
    if (tlas_root == 0xFFFFFFFFu) {
        return false;
    }
    let inv_dir_w = safe_inv_dir(dir);
    let root_node = bvh_nodes[tlas_root];
    if (intersect_aabb(origin, inv_dir_w, root_node.aabb_min, root_node.aabb_max, tmin, tmax) > tmax) {
        return false;
    }

    var tlas_stack: array<u32, 64>;
    var tlas_sp = 1u;
    tlas_stack[0] = tlas_root;

    var blas_stack: array<u32, 64>;

    while (tlas_sp > 0u) {
        tlas_sp = tlas_sp - 1u;
        let t_node = bvh_nodes[tlas_stack[tlas_sp]];
        if (t_node.prim_count > 0u) {
            for (var ii = 0u; ii < t_node.prim_count; ii = ii + 1u) {
                let inst_idx = bvh_prims[t_node.first_prim + ii];
                let inst = instances[inst_idx];
                if ((inst.geom_info.w & 0x02u) == 0u) {
                    continue;
                }
                let ray_obj = inst_w2o_ray(inst, origin, dir, ray_time);
                let o_obj = ray_obj.o;
                let d_obj = ray_obj.d;
                let inv_d_obj = safe_inv_dir(d_obj);

                let blas_root = inst.bvh_info.x;
                let b_root_node = bvh_nodes[blas_root];
                if (intersect_aabb(o_obj, inv_d_obj, b_root_node.aabb_min, b_root_node.aabb_max, tmin, tmax) > tmax) {
                    continue;
                }

                let v_off = inst.geom_info.x;
                let i_off = inst.geom_info.y;

                blas_stack[0] = blas_root;
                var blas_sp = 1u;
                while (blas_sp > 0u) {
                    blas_sp = blas_sp - 1u;
                    let b_node = bvh_nodes[blas_stack[blas_sp]];
                    if (b_node.prim_count > 0u) {
                        let linear_scan = b_node.flags == 1u;
                        for (var k = 0u; k < b_node.prim_count; k = k + 1u) {
                            let tri_idx = select(bvh_prims[b_node.first_prim + k], b_node.first_prim + k, linear_scan);
                            let base_i = i_off + tri_idx * 3u;
                            let p0 = vertices[v_off + indices[base_i + 0u]].position;
                            let p1 = vertices[v_off + indices[base_i + 1u]].position;
                            let p2 = vertices[v_off + indices[base_i + 2u]].position;

                            let e1 = p1 - p0;
                            let e2 = p2 - p0;
                            let h = cross(d_obj, e2);
                            let det = dot(e1, h);
                            if (abs(det) > 1e-12) {
                                let inv_det = 1.0 / det;
                                let s = o_obj - p0;
                                let u = inv_det * dot(s, h);
                                if (u >= -1e-6 && u <= 1.0 + 1e-6) {
                                    let q = cross(s, e1);
                                    let v = inv_det * dot(d_obj, q);
                                    if (v >= -1e-6 && u + v <= 1.0 + 1e-6) {
                                        let t = inv_det * dot(e2, q);
                                        if (t >= tmin && t <= tmax) {
                                            let uc = clamp(u, 0.0, 1.0);
                                            let vc = clamp(v, 0.0, 1.0 - uc);
                                            if (test_candidate_hit(inst_idx, tri_idx, vec2<f32>(uc, vc), origin + dir * t, rng)) {
                                                return true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        let lc = b_node.left;
                        let rc = b_node.right;
                        if (intersect_aabb(o_obj, inv_d_obj, bvh_nodes[lc].aabb_min, bvh_nodes[lc].aabb_max, tmin, tmax) <= tmax && blas_sp < 64u) {
                            blas_stack[blas_sp] = lc;
                            blas_sp = blas_sp + 1u;
                        }
                        if (intersect_aabb(o_obj, inv_d_obj, bvh_nodes[rc].aabb_min, bvh_nodes[rc].aabb_max, tmin, tmax) <= tmax && blas_sp < 64u) {
                            blas_stack[blas_sp] = rc;
                            blas_sp = blas_sp + 1u;
                        }
                    }
                }
            }
        } else {
            let lc = t_node.left;
            let rc = t_node.right;
            if (intersect_aabb(origin, inv_dir_w, bvh_nodes[lc].aabb_min, bvh_nodes[lc].aabb_max, tmin, tmax) <= tmax && tlas_sp < 64u) {
                tlas_stack[tlas_sp] = lc;
                tlas_sp = tlas_sp + 1u;
            }
            if (intersect_aabb(origin, inv_dir_w, bvh_nodes[rc].aabb_min, bvh_nodes[rc].aabb_max, tmin, tmax) <= tmax && tlas_sp < 64u) {
                tlas_stack[tlas_sp] = rc;
                tlas_sp = tlas_sp + 1u;
            }
        }
    }
    return false;
}

// 仅在指定实例自身 BLAS 内求最近交点（供随机游走次表面找同一网格的出射点）
fn trace_bvh_single_instance(origin: vec3<f32>, dir: vec3<f32>, tmin: f32, tmax: f32, target_inst_idx: u32, ray_time: f32) -> PtHit {
    var best: PtHit;
    best.hit = false;
    best.t = tmax;
    best.instance_idx = target_inst_idx;
    best.primitive_idx = 0u;
    best.barycentrics = vec2<f32>(0.0);
    best.front_face = true;

    let inst = instances[target_inst_idx];
    let ray_obj = inst_w2o_ray(inst, origin, dir, ray_time);
    let o_obj = ray_obj.o;
    let d_obj = ray_obj.d;
    let inv_d_obj = safe_inv_dir(d_obj);

    let blas_root = inst.bvh_info.x;
    let b_root_node = bvh_nodes[blas_root];
    let b_root_t = intersect_aabb(o_obj, inv_d_obj, b_root_node.aabb_min, b_root_node.aabb_max, tmin, best.t);
    if (b_root_t >= best.t) {
        return best;
    }

    let v_off = inst.geom_info.x;
    let i_off = inst.geom_info.y;
    let check_clip = (inst.bvh_info.z & 1u) != 0u && pt.bvh_info.y > 0u;

    var blas_stack: array<u32, 64>;
    var blas_stack_t: array<f32, 64>;
    blas_stack[0] = blas_root;
    blas_stack_t[0] = b_root_t;
    var blas_sp = 1u;

    while (blas_sp > 0u) {
        blas_sp = blas_sp - 1u;
        if (blas_stack_t[blas_sp] >= best.t) {
            continue;
        }
        let b_node = bvh_nodes[blas_stack[blas_sp]];
        if (b_node.prim_count > 0u) {
            let linear_scan = b_node.flags == 1u;
            for (var k = 0u; k < b_node.prim_count; k = k + 1u) {
                let tri_idx = select(bvh_prims[b_node.first_prim + k], b_node.first_prim + k, linear_scan);
                let base_i = i_off + tri_idx * 3u;
                let p0 = vertices[v_off + indices[base_i + 0u]].position;
                let p1 = vertices[v_off + indices[base_i + 1u]].position;
                let p2 = vertices[v_off + indices[base_i + 2u]].position;

                let e1 = p1 - p0;
                let e2 = p2 - p0;
                let h = cross(d_obj, e2);
                let det = dot(e1, h);
                if (abs(det) > 1e-12) {
                    let inv_det = 1.0 / det;
                    let s = o_obj - p0;
                    let u = inv_det * dot(s, h);
                    if (u >= -1e-6 && u <= 1.0 + 1e-6) {
                        let q = cross(s, e1);
                        let v = inv_det * dot(d_obj, q);
                        if (v >= -1e-6 && u + v <= 1.0 + 1e-6) {
                            let t = inv_det * dot(e2, q);
                            if (t >= tmin && t < best.t) {
                                if (!check_clip || !is_point_clipped(origin + dir * t)) {
                                    let uc = clamp(u, 0.0, 1.0);
                                    let vc = clamp(v, 0.0, 1.0 - uc);
                                    best.hit = true;
                                    best.t = t;
                                    best.primitive_idx = tri_idx;
                                    best.barycentrics = vec2<f32>(uc, vc);
                                    best.front_face = det > 0.0;
                                }
                            }
                        }
                    }
                }
            }
        } else {
            let lc = b_node.left;
            let rc = b_node.right;
            let tl = intersect_aabb(o_obj, inv_d_obj, bvh_nodes[lc].aabb_min, bvh_nodes[lc].aabb_max, tmin, best.t);
            let tr = intersect_aabb(o_obj, inv_d_obj, bvh_nodes[rc].aabb_min, bvh_nodes[rc].aabb_max, tmin, best.t);
            let hit_l = tl < best.t;
            let hit_r = tr < best.t;
            if (hit_l && hit_r) {
                if (tl <= tr) {
                    if (blas_sp < 64u) { blas_stack[blas_sp] = rc; blas_stack_t[blas_sp] = tr; blas_sp = blas_sp + 1u; }
                    if (blas_sp < 64u) { blas_stack[blas_sp] = lc; blas_stack_t[blas_sp] = tl; blas_sp = blas_sp + 1u; }
                } else {
                    if (blas_sp < 64u) { blas_stack[blas_sp] = lc; blas_stack_t[blas_sp] = tl; blas_sp = blas_sp + 1u; }
                    if (blas_sp < 64u) { blas_stack[blas_sp] = rc; blas_stack_t[blas_sp] = tr; blas_sp = blas_sp + 1u; }
                }
            } else if (hit_l) {
                if (blas_sp < 64u) { blas_stack[blas_sp] = lc; blas_stack_t[blas_sp] = tl; blas_sp = blas_sp + 1u; }
            } else if (hit_r) {
                if (blas_sp < 64u) { blas_stack[blas_sp] = rc; blas_stack_t[blas_sp] = tr; blas_sp = blas_sp + 1u; }
            }
        }
    }
    return best;
}
"#;

pub(super) const SW_TRACE_WGSL: &str = r#"
fn trace_closest(origin: vec3<f32>, dir: vec3<f32>, tmin: f32, tmax: f32, ray_time: f32, rng: ptr<function, u32>) -> PtHit {
    return trace_bvh_closest(origin, dir, tmin, tmax, ray_time, rng);
}

fn trace_shadow_occluded(origin: vec3<f32>, dir: vec3<f32>, tmin: f32, tmax: f32, ray_time: f32, rng: ptr<function, u32>) -> bool {
    return trace_bvh_shadow(origin, dir, tmin, tmax, ray_time, rng);
}
"#;

pub(super) const SW_SAME_INST_WGSL: &str = r#"
fn trace_same_instance(origin: vec3<f32>, dir: vec3<f32>, tmin: f32, tmax: f32, target_inst_idx: u32, ray_time: f32) -> PtHit {
    return trace_bvh_single_instance(origin, dir, tmin, tmax, target_inst_idx, ray_time);
}
"#;

pub(super) const HW_TRACE_STATIC_WGSL: &str = r#"
@group(1) @binding(0) var tlas: acceleration_structure;

fn trace_closest(origin: vec3<f32>, dir: vec3<f32>, tmin: f32, tmax: f32, ray_time: f32, rng: ptr<function, u32>) -> PtHit {
    let _unused = ray_time;
    var rq: ray_query;
    rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_NONE, 0xFFu, tmin, tmax, origin, dir));
    while (rayQueryProceed(&rq)) {
        let cand = rayQueryGetCandidateIntersection(&rq);
        if (cand.kind == RAY_QUERY_INTERSECTION_TRIANGLE
            && test_candidate_hit(cand.instance_custom_data, cand.primitive_index, cand.barycentrics, origin + dir * cand.t, rng))
        {
            rayQueryConfirmIntersection(&rq);
        }
    }
    let committed = rayQueryGetCommittedIntersection(&rq);
    var out: PtHit;
    out.hit = committed.kind != RAY_QUERY_INTERSECTION_NONE;
    out.t = committed.t;
    out.instance_idx = committed.instance_custom_data;
    out.primitive_idx = committed.primitive_index;
    out.barycentrics = committed.barycentrics;
    out.front_face = committed.front_face;
    return out;
}

fn trace_shadow_occluded(origin: vec3<f32>, dir: vec3<f32>, tmin: f32, tmax: f32, ray_time: f32, rng: ptr<function, u32>) -> bool {
    let _unused = ray_time;
    var rq: ray_query;
    rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_TERMINATE_ON_FIRST_HIT, 0x02u, tmin, tmax, origin, dir));
    while (rayQueryProceed(&rq)) {
        let cand = rayQueryGetCandidateIntersection(&rq);
        if (cand.kind == RAY_QUERY_INTERSECTION_TRIANGLE
            && test_candidate_hit(cand.instance_custom_data, cand.primitive_index, cand.barycentrics, origin + dir * cand.t, rng))
        {
            rayQueryConfirmIntersection(&rq);
            rayQueryTerminate(&rq);
        }
    }
    let hit = rayQueryGetCommittedIntersection(&rq);
    return hit.kind != RAY_QUERY_INTERSECTION_NONE;
}
"#;

pub(super) const HW_TRACE_MOTION_WGSL: &str = r#"
@group(1) @binding(0) var tlas: acceleration_structure;

fn trace_closest(origin: vec3<f32>, dir: vec3<f32>, tmin: f32, tmax: f32, ray_time: f32, rng: ptr<function, u32>) -> PtHit {
    var rq: ray_query;
    rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_NONE, 0xFFu, tmin, tmax, origin, dir));
    while (rayQueryProceed(&rq)) {
        let cand = rayQueryGetCandidateIntersection(&rq);
        if (cand.kind == RAY_QUERY_INTERSECTION_TRIANGLE
            && test_candidate_hit(cand.instance_custom_data, cand.primitive_index, cand.barycentrics, origin + dir * cand.t, rng))
        {
            rayQueryConfirmIntersection(&rq);
        }
    }
    let committed = rayQueryGetCommittedIntersection(&rq);
    var out: PtHit;
    out.hit = committed.kind != RAY_QUERY_INTERSECTION_NONE;
    out.t = select(tmax, committed.t, out.hit);
    out.instance_idx = committed.instance_custom_data;
    out.primitive_idx = committed.primitive_index;
    out.barycentrics = committed.barycentrics;
    out.front_face = committed.front_face;

    if (pt.bvh_info.x != 0xFFFFFFFFu) {
        let mhit = trace_bvh_closest(origin, dir, tmin, out.t, ray_time, rng);
        if (mhit.hit && (!out.hit || mhit.t < out.t)) {
            out = mhit;
        }
    }
    return out;
}

fn trace_shadow_occluded(origin: vec3<f32>, dir: vec3<f32>, tmin: f32, tmax: f32, ray_time: f32, rng: ptr<function, u32>) -> bool {
    var rq: ray_query;
    rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_TERMINATE_ON_FIRST_HIT, 0x02u, tmin, tmax, origin, dir));
    while (rayQueryProceed(&rq)) {
        let cand = rayQueryGetCandidateIntersection(&rq);
        if (cand.kind == RAY_QUERY_INTERSECTION_TRIANGLE
            && test_candidate_hit(cand.instance_custom_data, cand.primitive_index, cand.barycentrics, origin + dir * cand.t, rng))
        {
            rayQueryConfirmIntersection(&rq);
            rayQueryTerminate(&rq);
        }
    }
    let hit = rayQueryGetCommittedIntersection(&rq);
    if (hit.kind != RAY_QUERY_INTERSECTION_NONE) {
        return true;
    }
    if (pt.bvh_info.x != 0xFFFFFFFFu) {
        return trace_bvh_shadow(origin, dir, tmin, tmax, ray_time, rng);
    }
    return false;
}
"#;

pub(super) const HW_SAME_INST_STATIC_WGSL: &str = r#"
fn trace_same_instance(origin: vec3<f32>, dir: vec3<f32>, tmin: f32, tmax: f32, target_inst_idx: u32, ray_time: f32) -> PtHit {
    let _unused = ray_time;
    let check_clip = (instances[target_inst_idx].bvh_info.z & 1u) != 0u && pt.bvh_info.y > 0u;
    var rq: ray_query;
    rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_FORCE_NO_OPAQUE, 0xFFu, tmin, tmax, origin, dir));
    while (rayQueryProceed(&rq)) {
        let cand = rayQueryGetCandidateIntersection(&rq);
        if (cand.kind == RAY_QUERY_INTERSECTION_TRIANGLE && cand.instance_custom_data == target_inst_idx) {
            if (!check_clip || !is_point_clipped(origin + dir * cand.t)) {
                rayQueryConfirmIntersection(&rq);
            }
        }
    }
    let committed = rayQueryGetCommittedIntersection(&rq);
    var out: PtHit;
    out.hit = committed.kind != RAY_QUERY_INTERSECTION_NONE;
    out.t = committed.t;
    out.instance_idx = committed.instance_custom_data;
    out.primitive_idx = committed.primitive_index;
    out.barycentrics = committed.barycentrics;
    out.front_face = committed.front_face;
    return out;
}
"#;

pub(super) const HW_SAME_INST_MOTION_WGSL: &str = r#"
fn trace_same_instance(origin: vec3<f32>, dir: vec3<f32>, tmin: f32, tmax: f32, target_inst_idx: u32, ray_time: f32) -> PtHit {
    if ((instances[target_inst_idx].bvh_info.w & 1u) != 0u) {
        return trace_bvh_single_instance(origin, dir, tmin, tmax, target_inst_idx, ray_time);
    }
    let check_clip = (instances[target_inst_idx].bvh_info.z & 1u) != 0u && pt.bvh_info.y > 0u;
    var rq: ray_query;
    rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_FORCE_NO_OPAQUE, 0xFFu, tmin, tmax, origin, dir));
    while (rayQueryProceed(&rq)) {
        let cand = rayQueryGetCandidateIntersection(&rq);
        if (cand.kind == RAY_QUERY_INTERSECTION_TRIANGLE && cand.instance_custom_data == target_inst_idx) {
            if (!check_clip || !is_point_clipped(origin + dir * cand.t)) {
                rayQueryConfirmIntersection(&rq);
            }
        }
    }
    let committed = rayQueryGetCommittedIntersection(&rq);
    var out: PtHit;
    out.hit = committed.kind != RAY_QUERY_INTERSECTION_NONE;
    out.t = committed.t;
    out.instance_idx = committed.instance_custom_data;
    out.primitive_idx = committed.primitive_index;
    out.barycentrics = committed.barycentrics;
    out.front_face = committed.front_face;
    return out;
}
"#;

pub(super) const VOLUME_DISABLED_WGSL: &str = r#"
fn eval_shadow_trans(
    origin: vec3<f32>,
    dir: vec3<f32>,
    tmin: f32,
    tmax: f32,
    start_in_vol: bool,
    start_vol_density: f32,
    start_vol_inst: u32,
    is_finite_light: bool,
    ray_time: f32,
    rng: ptr<function, u32>,
) -> f32 {
    let _u0 = start_in_vol;
    let _u1 = start_vol_density;
    let _u2 = start_vol_inst;
    let _u3 = is_finite_light;
    return select(1.0, 0.0, trace_shadow_occluded(origin, dir, tmin, tmax, ray_time, rng));
}
"#;

pub(super) const VOLUME_HELPERS_WGSL: &str = r#"
// Henyey-Greenstein 相函数（cos_theta = dot(入射光线前进方向, 散射方向) = dot(ray_dir, to_light)）
fn eval_hg(cos_theta: f32, g: f32) -> f32 {
    let g2 = g * g;
    let denom = max(1.0 + g2 - 2.0 * g * cos_theta, 1e-4);
    return INV_FOUR_PI * (1.0 - g2) / (denom * sqrt(denom));
}

// 精确按 Henyey-Greenstein 相函数逆分布采样散射方向
fn sample_hg(dir: vec3<f32>, g: f32, u1: f32, u2: f32) -> vec3<f32> {
    var cos_theta = 1.0 - 2.0 * u1;
    if (abs(g) > 1e-3) {
        let sq = (1.0 - g * g) / max(1.0 - g + 2.0 * g * u1, 1e-5);
        cos_theta = clamp((1.0 + g * g - sq * sq) / (2.0 * g), -1.0, 1.0);
    }
    let sin_theta = sqrt(max(1.0 - cos_theta * cos_theta, 0.0));
    let phi = TAU * u2;
    let onb = build_onb(dir);
    return normalize(onb * vec3<f32>(sin_theta * cos(phi), sin_theta * sin(phi), cos_theta));
}

fn hit_geom_normal_world(hit: PtHit, ray_time: f32) -> vec3<f32> {
    let inst = instances[hit.instance_idx];
    let base_idx = inst.geom_info.y + hit.primitive_idx * 3u;
    let v0 = vertices[inst.geom_info.x + indices[base_idx + 0u]];
    let v1 = vertices[inst.geom_info.x + indices[base_idx + 1u]];
    let v2 = vertices[inst.geom_info.x + indices[base_idx + 2u]];
    let p0_w = inst_o2w_point(inst, v0.position, ray_time);
    let p1_w = inst_o2w_point(inst, v1.position, ray_time);
    let p2_w = inst_o2w_point(inst, v2.position, ray_time);
    let c = cross(p1_w - p0_w, p2_w - p0_w);
    let len2 = dot(c, c);
    return select(vec3<f32>(0.0, 1.0, 0.0), c * inverseSqrt(len2), len2 > 1e-12);
}

// 穿越体积介质与全局雾时的阴影透射率（实心物体遮挡返回 0，纯体积边界按 exp(-density * d) 衰减）
fn eval_shadow_trans(
    origin: vec3<f32>,
    dir: vec3<f32>,
    tmin: f32,
    tmax: f32,
    start_in_vol: bool,
    start_vol_density: f32,
    start_vol_inst: u32,
    is_finite_light: bool,
    ray_time: f32,
    rng: ptr<function, u32>,
) -> f32 {
    let fog_d = pt.backdrop_fog0.y;
    let fog_tr = select(1.0, exp(-fog_d * max(tmax - tmin, 0.0)), is_finite_light && fog_d > 1e-6);

    // 场景没有材质体积（仅开启全局雾）时走快速单次阴影求交
    if (pt.bvh_info.z == 0u && !start_in_vol) {
        if (trace_shadow_occluded(origin, dir, tmin, tmax, ray_time, rng)) {
            return 0.0;
        }
        return fog_tr;
    }

    var tr = fog_tr;
    var cur_t = tmin;
    var cur_in_vol = start_in_vol;
    var cur_density = start_vol_density;
    var cur_vol_inst = start_vol_inst;

    for (var hop = 0u; hop < 8u; hop = hop + 1u) {
        let rem = tmax - cur_t;
        if (rem <= 1e-5) {
            break;
        }
        let sh = trace_closest(origin + dir * cur_t, dir, 0.0, rem, ray_time, rng);
        if (!sh.hit) {
            if (cur_in_vol && is_finite_light) {
                tr *= exp(-cur_density * rem);
            }
            break;
        }
        if (cur_in_vol) {
            tr *= exp(-cur_density * sh.t);
            if (tr < 1e-4) {
                return 0.0;
            }
        }
        let s_inst = instances[sh.instance_idx];
        let s_mat = materials[s_inst.geom_info.z];
        let step_eps = max(1e-4, (cur_t + sh.t) * 1e-4);
        if ((s_inst.geom_info.w & 0x02u) == 0u) {
            cur_t += sh.t + step_eps;
            continue;
        }
        let is_pure_vol = s_mat.volume.w > 1e-6 && s_mat.extra.w <= 0.001;
        let gn = hit_geom_normal_world(sh, ray_time);
        let entering_v = dot(gn, -dir) >= 0.0;

        if (is_pure_vol) {
            if (entering_v) {
                cur_in_vol = true;
                cur_density = s_mat.volume.w;
                cur_vol_inst = sh.instance_idx;
            } else {
                cur_in_vol = false;
                cur_density = 0.0;
                cur_vol_inst = 0xFFFFFFFFu;
            }
            cur_t += sh.t + step_eps;
            continue;
        }
        // 含内部体积的透射介质（如浊玻璃）：从自身内部穿出时允许按出射透射近似继续向光源求值
        if (cur_in_vol && sh.instance_idx == cur_vol_inst && !entering_v && s_mat.extra.w > 0.001) {
            cur_in_vol = false;
            cur_density = 0.0;
            cur_vol_inst = 0xFFFFFFFFu;
            tr *= s_mat.extra.w;
            cur_t += sh.t + step_eps;
            continue;
        }
        return 0.0;
    }
    return tr;
}
"#;
