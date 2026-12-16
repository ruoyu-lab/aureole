//! 路径追踪着色、直接光采样（NEE）、体积散射采样与次表面随机游走 WGSL 片段。

pub(super) const SHADING_AND_LIGHTS_WGSL: &str = r#"
fn rotate_y(v: vec3<f32>, angle: f32) -> vec3<f32> {
    let s = sin(angle);
    let c = cos(angle);
    return vec3<f32>(v.x * c + v.z * s, v.y, -v.x * s + v.z * c);
}

fn dir_to_equirect_uv_raw(dir: vec3<f32>, rotation: f32) -> vec2<f32> {
    let d = normalize(rotate_y(dir, rotation));
    let u = fract(atan2(d.z, d.x) * INV_TAU + 0.5);
    let v = acos(clamp(d.y, -1.0, 1.0)) * INV_PI;
    return vec2<f32>(u, v);
}

fn sample_env_tex(dir: vec3<f32>) -> vec3<f32> {
    let uv_raw = dir_to_equirect_uv_raw(dir, pt.env_params.z);
    let uv = vec2<f32>(uv_raw.x, clamp(uv_raw.y, 0.002, 0.998));
    return textureSampleLevel(env_tex, env_sampler, uv, 0.0).rgb;
}

fn sample_env_radiance(dir: vec3<f32>) -> vec3<f32> {
    return sample_env_tex(dir) * pt.env_params.y;
}

fn cdf_marg(i: u32) -> f32 {
    return textureLoad(env_cdf_tex, vec2<i32>(i32(i), 0), 0).r;
}

fn cdf_cond(y: u32, i: u32) -> f32 {
    return textureLoad(env_cdf_tex, vec2<i32>(i32(i), i32(y + 1u)), 0).r;
}

fn eval_env_pdf(dir: vec3<f32>) -> f32 {
    let w = pt.config.z;
    let h = pt.config.w;
    let uv = dir_to_equirect_uv_raw(dir, pt.env_params.z);
    let x = min(u32(uv.x * f32(w)), w - 1u);
    let y = min(u32(uv.y * f32(h)), h - 1u);
    let py = max(cdf_marg(y + 1u) - cdf_marg(y), 0.0);
    let px_given_y = max(cdf_cond(y, x + 1u) - cdf_cond(y, x), 0.0);
    let p_uv = py * px_given_y * f32(w * h);
    let sin_theta = max(sin(uv.y * PI), 1e-6);
    return p_uv / (2.0 * PI * PI * sin_theta);
}

struct EnvSample {
    dir: vec3<f32>,
    pdf: f32,
};

fn sample_env_importance(u1: f32, u2: f32) -> EnvSample {
    let w = pt.config.z;
    let h = pt.config.w;
    var lo = 0u;
    var hi = h;
    while (lo + 1u < hi) {
        let mid = (lo + hi) >> 1u;
        if (cdf_marg(mid) <= u1) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let y = min(lo, h - 1u);
    let c0_y = cdf_marg(y);
    let c1_y = cdf_marg(y + 1u);
    let py = max(c1_y - c0_y, 1e-12);
    let dv = clamp((u1 - c0_y) / py, 0.0, 0.999999);
    let v = (f32(y) + dv) / f32(h);

    lo = 0u;
    hi = w;
    while (lo + 1u < hi) {
        let mid = (lo + hi) >> 1u;
        if (cdf_cond(y, mid) <= u2) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let x = min(lo, w - 1u);
    let c0_x = cdf_cond(y, x);
    let c1_x = cdf_cond(y, x + 1u);
    let px_given_y = max(c1_x - c0_x, 1e-12);
    let du = clamp((u2 - c0_x) / px_given_y, 0.0, 0.999999);
    let u = (f32(x) + du) / f32(w);

    let theta = v * PI;
    let phi = (u - 0.5) * TAU;
    let sin_theta = sin(theta);
    let local_dir = vec3<f32>(sin_theta * cos(phi), cos(theta), sin_theta * sin(phi));
    let world_dir = normalize(rotate_y(local_dir, -pt.env_params.z));
    let p_uv = py * px_given_y * f32(w * h);
    let pdf = p_uv / (2.0 * PI * PI * max(sin_theta, 1e-6));

    var out: EnvSample;
    out.dir = world_dir;
    out.pdf = pdf;
    return out;
}

// 背景求值（全局雾已在路径追踪主循环中按单次散射大气介质处理，此处不重复叠加解析雾）
fn eval_backdrop(dir: vec3<f32>, ndc: vec2<f32>) -> vec4<f32> {
    let mode = u32(pt.backdrop_color.w + 0.5);
    if (mode == 3u) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    if (mode == 4u) {
        return vec4<f32>(sample_env_radiance(dir), 1.0);
    }
    if (mode == 2u) {
        return vec4<f32>(pt.backdrop_color.rgb, 1.0);
    }
    if (mode == 1u) {
        return vec4<f32>(sample_env_tex(dir), 1.0);
    }
    let base = pt.backdrop_color.rgb;
    let radial = clamp(length(ndc * vec2<f32>(0.62, 0.85)), 0.0, 1.4);
    let horiz = smoothstep(-0.35, 0.55, dir.y);
    let vignette = 1.0 - radial * radial * 0.22;
    let is_dark = pt.backdrop_fog0.x > 0.5;
    if (is_dark) {
        let lift = mix(0.84, 1.24, horiz) * vignette;
        return vec4<f32>(base * lift, 1.0);
    } else {
        let lift = mix(0.92, 1.05, horiz) * (0.94 + 0.06 * vignette);
        return vec4<f32>(base * lift, 1.0);
    }
}

fn build_onb(n: vec3<f32>) -> mat3x3<f32> {
    let sign_z = select(-1.0, 1.0, n.z >= 0.0);
    let a = -1.0 / (sign_z + n.z);
    let b = n.x * n.y * a;
    let t = vec3<f32>(1.0 + sign_z * n.x * n.x * a, sign_z * b, -sign_z * n.x);
    let bt = vec3<f32>(b, sign_z + n.y * n.y * a, -n.y);
    return mat3x3<f32>(t, bt, n);
}

fn sample_cosine_hemisphere(u1: f32, u2: f32) -> vec3<f32> {
    let r = sqrt(clamp(u1, 0.0, 0.999999));
    let phi = TAU * u2;
    let x = r * cos(phi);
    let y = r * sin(phi);
    let z = sqrt(max(1.0 - u1, 0.0));
    return vec3<f32>(x, y, z);
}

fn sample_ggx_vndf(ve: vec3<f32>, alpha: f32, u1: f32, u2: f32) -> vec3<f32> {
    let vh = normalize(vec3<f32>(alpha * ve.x, alpha * ve.y, ve.z));
    let lensq = vh.x * vh.x + vh.y * vh.y;
    let t1 = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(-vh.y, vh.x, 0.0) * inverseSqrt(lensq), lensq > 1e-7);
    let t2 = cross(vh, t1);
    let r = sqrt(clamp(u1, 0.0, 0.999999));
    let phi = TAU * u2;
    let p1 = r * cos(phi);
    var p2 = r * sin(phi);
    let s = 0.5 * (1.0 + vh.z);
    p2 = (1.0 - s) * sqrt(max(1.0 - p1 * p1, 0.0)) + s * p2;
    let nh = p1 * t1 + p2 * t2 + sqrt(max(1.0 - p1 * p1 - p2 * p2, 0.0)) * vh;
    return normalize(vec3<f32>(alpha * nh.x, alpha * nh.y, max(nh.z, 0.0)));
}

fn ggx_g1(n_dot_v: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    return (2.0 * n_dot_v) / max(n_dot_v + sqrt(n_dot_v * n_dot_v * (1.0 - a2) + a2), 1e-6);
}

fn ggx_g2_over_g1(n_dot_v: f32, n_dot_l: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let sv = sqrt(n_dot_v * n_dot_v * (1.0 - a2) + a2);
    let sl = sqrt(n_dot_l * n_dot_l * (1.0 - a2) + a2);
    return (n_dot_l * (n_dot_v + sv)) / max(n_dot_l * sv + n_dot_v * sl, 1e-6);
}

fn fresnel_dielectric(cos_theta_i: f32, eta_i: f32, eta_t: f32) -> f32 {
    let ci = clamp(cos_theta_i, 0.0, 1.0);
    let sin2_i = max(0.0, 1.0 - ci * ci);
    let eta = eta_i / eta_t;
    let sin2_t = eta * eta * sin2_i;
    if (sin2_t >= 1.0) {
        return 1.0;
    }
    let ct = sqrt(max(0.0, 1.0 - sin2_t));
    let rs = (eta_i * ci - eta_t * ct) / max(eta_i * ci + eta_t * ct, 1e-6);
    let rp = (eta_t * ci - eta_i * ct) / max(eta_t * ci + eta_i * ct, 1e-6);
    return 0.5 * (rs * rs + rp * rp);
}

fn power_heuristic(pdf_a: f32, pdf_b: f32) -> f32 {
    let a2 = pdf_a * pdf_a;
    let b2 = pdf_b * pdf_b;
    return a2 / max(a2 + b2, 1e-12);
}

fn clamp_bounce(c: vec3<f32>, bounce: u32, limit: f32) -> vec3<f32> {
    let safe = max(c, vec3<f32>(0.0));
    if (bounce == 0u || limit <= 0.0) {
        return safe;
    }
    let m = max(safe.x, max(safe.y, safe.z));
    if (m > limit) {
        return safe * (limit / m);
    }
    return safe;
}

struct BsdfParams {
    albedo: vec3<f32>,
    f0: vec3<f32>,
    ms_comp: vec3<f32>,
    kd: vec3<f32>,
    alpha: f32,
    clearcoat: f32,
    cc_alpha: f32,
    base_atten: f32,
    p_cc: f32,
    p_spec: f32,
    p_diff: f32,
};

fn eval_bsdf_reflect(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, p: BsdfParams) -> vec3<f32> {
    let n_dot_l = dot(n, l);
    if (n_dot_l <= 0.0) {
        return vec3<f32>(0.0);
    }
    let n_dot_v = max(dot(n, v), 1e-4);
    let h_raw = v + l;
    let h_len2 = dot(h_raw, h_raw);
    if (h_len2 <= 1e-8) {
        return vec3<f32>(0.0);
    }
    let h = h_raw * inverseSqrt(h_len2);
    let n_dot_h = max(dot(n, h), 0.0);
    let v_dot_h = max(dot(v, h), 0.0);

    let d = d_ggx(n_dot_h, p.alpha);
    let vis = v_smith_ggx(n_dot_v, n_dot_l, p.alpha);
    let f = f_schlick(v_dot_h, p.f0);
    let spec = d * vis * f * p.ms_comp;
    let diff = p.kd * p.albedo * INV_PI;
    var total = (diff + spec) * p.base_atten;

    if (p.clearcoat > 0.001) {
        let dc = d_ggx(n_dot_h, p.cc_alpha);
        let vc = v_smith_ggx(n_dot_v, n_dot_l, p.cc_alpha);
        let fc = f_schlick(v_dot_h, vec3<f32>(0.04)).x * p.clearcoat;
        total += vec3<f32>(dc * vc * fc);
    }
    return total;
}

fn eval_bsdf_reflect_pdf(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, p: BsdfParams) -> f32 {
    let n_dot_l = dot(n, l);
    if (n_dot_l <= 0.0) {
        return 0.0;
    }
    let n_dot_v = max(dot(n, v), 1e-4);
    let h_raw = v + l;
    let h_len2 = dot(h_raw, h_raw);
    if (h_len2 <= 1e-8) {
        return 0.0;
    }
    let h = h_raw * inverseSqrt(h_len2);
    let n_dot_h = max(dot(n, h), 0.0);

    var pdf = 0.0;
    if (p.p_diff > 0.0) {
        pdf += p.p_diff * (n_dot_l * INV_PI);
    }
    if (p.p_spec > 0.0) {
        let pdf_spec = ggx_g1(n_dot_v, p.alpha) * d_ggx(n_dot_h, p.alpha) / max(4.0 * n_dot_v, 1e-6);
        pdf += p.p_spec * pdf_spec;
    }
    if (p.p_cc > 0.0) {
        let pdf_cc = ggx_g1(n_dot_v, p.cc_alpha) * d_ggx(n_dot_h, p.cc_alpha) / max(4.0 * n_dot_v, 1e-6);
        pdf += p.p_cc * pdf_cc;
    }
    return pdf;
}

// --- 大量局部光源：Light BVH 零栈随机遍历（功率 + 距离 + 半径裁剪 + 表面半球朝向） ---

struct LightSample {
    light_idx: u32,
    pmf: f32,
    valid: bool,
};

fn eval_light_node_importance(node_idx: u32, pos: vec3<f32>, n: vec3<f32>, use_normal: bool) -> f32 {
    let v0 = light_accel[node_idx * 3u + 0u];
    let v1 = light_accel[node_idx * 3u + 1u];
    let bmin = v0.xyz;
    let energy = v0.w;
    let bmax = v1.xyz;
    let max_r = v1.w;

    let closest = clamp(pos, bmin, bmax);
    let diff = closest - pos;
    let d2 = dot(diff, diff);
    if (d2 >= max_r * max_r) {
        return 0.0;
    }
    if (use_normal) {
        let max_corner = vec3<f32>(
            select(bmin.x, bmax.x, n.x > 0.0),
            select(bmin.y, bmax.y, n.y > 0.0),
            select(bmin.z, bmax.z, n.z > 0.0),
        );
        if (dot(max_corner - pos, n) < -1e-4) {
            return 0.0;
        }
    }
    let d_min = sqrt(d2);
    let ratio = d_min / max(max_r, 1e-4);
    let falloff = clamp(1.0 - ratio * ratio * ratio * ratio, 0.0, 1.0);
    var orient = 1.0;
    if (use_normal) {
        let center = 0.5 * (bmin + bmax);
        let radius = length(0.5 * (bmax - bmin));
        let to_c = center - pos;
        let c_len = length(to_c);
        if (c_len > radius + 1e-4) {
            let sin_a = min(radius / c_len, 1.0);
            orient = clamp(dot(to_c / c_len, n) + sin_a, 0.05, 1.0);
        }
    }
    return energy * (falloff * falloff) * orient / (d2 + 0.15);
}

fn eval_single_light_weight(light_idx: u32, pos: vec3<f32>, n: vec3<f32>, ff_geom_n: vec3<f32>, use_normal: bool) -> f32 {
    let ll = local_lights[light_idx];
    let to_l = ll.pos_range.xyz - pos;
    let dist2 = dot(to_l, to_l);
    let range = ll.pos_range.w;
    if (dist2 >= range * range || dist2 <= 1e-8) {
        return 0.0;
    }
    let dist = sqrt(dist2);
    let l = to_l / dist;
    var geom = 1.0;
    if (use_normal) {
        let nl = dot(n, l);
        if (nl <= 0.0 || dot(ff_geom_n, l) <= 0.0) {
            return 0.0;
        }
        geom = nl;
    }
    var cone = 1.0;
    if (ll.dir_kind.w > 0.5) {
        let cos_theta = dot(-l, ll.dir_kind.xyz);
        let cos_inner = ll.color_inner.w;
        let cos_outer = ll.params.x;
        cone = smoothstep(cos_outer, max(cos_inner, cos_outer + 0.001), cos_theta);
        if (cone <= 0.0001) {
            return 0.0;
        }
    }
    let ratio = dist / range;
    let sf = clamp(1.0 - ratio * ratio * ratio * ratio, 0.0, 1.0);
    let atten = (sf * sf) / (dist2 + 0.15);
    return max(rgb_luma(ll.color_inner.rgb), 1e-5) * atten * cone * geom;
}

fn sample_local_light_bvh(pos: vec3<f32>, n: vec3<f32>, ff_geom_n: vec3<f32>, use_normal: bool, rng: ptr<function, u32>) -> LightSample {
    var out: LightSample;
    out.light_idx = 0u;
    out.pmf = 1.0;
    out.valid = false;

    var node_idx = 0u;
    var pmf = 1.0;
    for (var depth = 0u; depth < 64u; depth = depth + 1u) {
        let v2 = light_accel[node_idx * 3u + 2u];
        let a = bitcast<u32>(v2.x);
        let b = bitcast<u32>(v2.y);
        let is_leaf = bitcast<u32>(v2.z);
        if (is_leaf != 0u) {
            let cnt = min(b, 4u);
            var ws: array<f32, 4>;
            var w_sum = 0.0;
            for (var k = 0u; k < cnt; k = k + 1u) {
                let w = eval_single_light_weight(a + k, pos, n, ff_geom_n, use_normal);
                ws[k] = w;
                w_sum += w;
            }
            if (w_sum <= 0.0) {
                return out;
            }
            let u_pick = rand_f32(rng) * w_sum;
            var acc = 0.0;
            var pick = cnt - 1u;
            for (var k = 0u; k < cnt; k = k + 1u) {
                acc += ws[k];
                if (u_pick <= acc) {
                    pick = k;
                    break;
                }
            }
            out.light_idx = a + pick;
            out.pmf = pmf * (ws[pick] / w_sum);
            out.valid = out.pmf > 1e-9;
            return out;
        }
        let wl = eval_light_node_importance(a, pos, n, use_normal);
        let wr = eval_light_node_importance(b, pos, n, use_normal);
        let ws = wl + wr;
        if (ws <= 0.0) {
            return out;
        }
        let pl = wl / ws;
        if (rand_f32(rng) < pl) {
            node_idx = a;
            pmf *= pl;
        } else {
            node_idx = b;
            pmf *= (1.0 - pl);
        }
    }
    return out;
}

fn eval_local_light_nee(
    light_idx: u32,
    weight_scale: f32,
    hit_pos: vec3<f32>,
    shadow_origin: vec3<f32>,
    n: vec3<f32>,
    ff_geom_n: vec3<f32>,
    v: vec3<f32>,
    eps: f32,
    bsdf: BsdfParams,
    ray_time: f32,
    rng: ptr<function, u32>,
) -> vec3<f32> {
    let ll = local_lights[light_idx];
    let to_l = ll.pos_range.xyz - hit_pos;
    let dist2 = dot(to_l, to_l);
    let range = ll.pos_range.w;
    if (dist2 >= range * range || dist2 <= 1e-8) {
        return vec3<f32>(0.0);
    }
    let dist = sqrt(dist2);
    let l = to_l / dist;
    let n_dot_l = dot(n, l);
    if (n_dot_l <= 0.0 || dot(ff_geom_n, l) <= 0.0) {
        return vec3<f32>(0.0);
    }
    let is_spot = ll.dir_kind.w > 0.5;
    var cone = 1.0;
    if (is_spot) {
        let cos_theta = dot(-l, ll.dir_kind.xyz);
        let cos_inner = ll.color_inner.w;
        let cos_outer = ll.params.x;
        cone = smoothstep(cos_outer, max(cos_inner, cos_outer + 0.001), cos_theta);
        if (cone <= 0.0001) {
            return vec3<f32>(0.0);
        }
    }
    let tmax = dist - 2.0 * eps;
    var tr = 1.0;
    if (tmax > 0.0) {
        tr = eval_shadow_trans(shadow_origin, l, 0.0, tmax, false, 0.0, 0xFFFFFFFFu, true, ray_time, rng);
        if (tr <= 1e-5) {
            return vec3<f32>(0.0);
        }
    }
    let ratio = dist / range;
    let smooth_falloff = clamp(1.0 - ratio * ratio * ratio * ratio, 0.0, 1.0);
    let atten = (smooth_falloff * smooth_falloff) / (dist2 + 0.15);
    let light_rad = ll.color_inner.rgb * (atten * cone * weight_scale * tr);
    return eval_bsdf_reflect(n, v, l, bsdf) * light_rad * n_dot_l;
}

// --- 发光网格三角形直接采样 + MIS ---

struct EmissiveSample {
    valid: bool,
    pos: vec3<f32>,
    geom_n: vec3<f32>,
    emit_rad: vec3<f32>,
    area_pdf: f32,
};

fn sample_emissive_triangle(ray_time: f32, rng: ptr<function, u32>) -> EmissiveSample {
    var out: EmissiveSample;
    out.valid = false;
    let count = pt.light_accel_info.z;
    if (count == 0u) {
        return out;
    }
    let base = pt.light_accel_info.y;
    let u_sel = rand_f32(rng);
    var lo = 0u;
    var hi = count - 1u;
    while (lo < hi) {
        let mid = (lo + hi) >> 1u;
        let cdf = light_accel[base + mid * 2u + 1u].x;
        if (u_sel <= cdf) {
            hi = mid;
        } else {
            lo = mid + 1u;
        }
    }
    let e0 = light_accel[base + lo * 2u + 0u];
    let e1 = light_accel[base + lo * 2u + 1u];
    let inst_idx = bitcast<u32>(e0.x);
    let prim_idx = bitcast<u32>(e0.y);
    let mat_idx = bitcast<u32>(e0.z);

    let inst = instances[inst_idx];
    let mat = materials[mat_idx];
    let base_idx = inst.geom_info.y + prim_idx * 3u;
    let v0 = vertices[inst.geom_info.x + indices[base_idx + 0u]];
    let v1 = vertices[inst.geom_info.x + indices[base_idx + 1u]];
    let v2 = vertices[inst.geom_info.x + indices[base_idx + 2u]];

    let p0_w = inst_o2w_point(inst, v0.position, ray_time);
    let p1_w = inst_o2w_point(inst, v1.position, ray_time);
    let p2_w = inst_o2w_point(inst, v2.position, ray_time);
    let tri_cross = cross(p1_w - p0_w, p2_w - p0_w);
    let len2 = dot(tri_cross, tri_cross);
    if (len2 <= 1e-12) {
        return out;
    }
    let tri_len = sqrt(len2);
    let live_area = 0.5 * tri_len;

    let su = sqrt(clamp(rand_f32(rng), 0.0, 1.0));
    let b1 = 1.0 - su;
    let b2 = rand_f32(rng) * su;
    let b0 = 1.0 - b1 - b2;
    let p_light = p0_w * b0 + p1_w * b1 + p2_w * b2;

    if ((inst.bvh_info.z & 1u) != 0u && pt.bvh_info.y > 0u && is_point_clipped(p_light)) {
        return out;
    }

    var emit_rad = mat.emissive_cutoff.xyz;
    if (mat.tex1.x >= 0) {
        let uv_raw = v0.uv * b0
                   + v1.uv * b1
                   + v2.uv * b2;
        let uv = surface_uv(uv_raw, mat, inst);
        emit_rad *= sample_mat_tex(mat.tex1.x, uv).rgb;
    }

    out.valid = true;
    out.pos = p_light;
    out.geom_n = tri_cross / tri_len;
    out.emit_rad = emit_rad;
    // pmf / live_area（静态网格时严格等于 luma / total_power，与 BSDF 命中端 MIS 精确抵消面积项）
    out.area_pdf = e1.y / max(live_area, 1e-8);
    return out;
}

// 统一表面直接光照（方向光、点/聚光、发光三角形 MIS、环境光 MIS）
fn eval_surface_direct_lighting(
    hit_pos: vec3<f32>,
    shadow_origin: vec3<f32>,
    n: vec3<f32>,
    ff_geom_n: vec3<f32>,
    v: vec3<f32>,
    eps: f32,
    bsdf: BsdfParams,
    bounce: u32,
    ray_time: f32,
    rng: ptr<function, u32>,
) -> vec3<f32> {
    var direct = vec3<f32>(0.0);
    let clamp_lim = pt.env_params.x;
    let has_refl_lobe = (bsdf.p_cc + bsdf.p_spec + bsdf.p_diff) > 1e-5;
    if (!has_refl_lobe) {
        return direct;
    }

    // 1. 方向光
    if (pt.dir_light_dir.w > 1e-4) {
        let l = pt.dir_light_dir.xyz;
        let n_dot_l = dot(n, l);
        if (n_dot_l > 0.0 && dot(ff_geom_n, l) > 0.0) {
            let tr = eval_shadow_trans(shadow_origin, l, 0.0, 1e6, false, 0.0, 0xFFFFFFFFu, false, ray_time, rng);
            if (tr > 1e-5) {
                let light_rad = pt.dir_light_color.rgb * (pt.dir_light_dir.w * tr);
                let contrib = eval_bsdf_reflect(n, v, l, bsdf) * light_rad * n_dot_l;
                direct += clamp_bounce(contrib, bounce, clamp_lim);
            }
        }
    }

    // 2. 点光与聚光（<= 4 盏全部评估，更多时走 Light BVH 功率+距离重要性采样）
    let num_lights = pt.config.y;
    if (num_lights > 0u) {
        if (num_lights <= 4u) {
            for (var li = 0u; li < num_lights; li = li + 1u) {
                let contrib = eval_local_light_nee(li, 1.0, hit_pos, shadow_origin, n, ff_geom_n, v, eps, bsdf, ray_time, rng);
                direct += clamp_bounce(contrib, bounce, clamp_lim);
            }
        } else if (pt.light_accel_info.x > 0u && (pt.light_accel_info.w & 2u) == 0u) {
            let ls = sample_local_light_bvh(hit_pos, n, ff_geom_n, true, rng);
            if (ls.valid) {
                let contrib = eval_local_light_nee(ls.light_idx, 1.0 / ls.pmf, hit_pos, shadow_origin, n, ff_geom_n, v, eps, bsdf, ray_time, rng);
                direct += clamp_bounce(contrib, bounce, clamp_lim);
            }
        } else {
            let li = min(u32(rand_f32(rng) * f32(num_lights)), num_lights - 1u);
            let contrib = eval_local_light_nee(li, f32(num_lights), hit_pos, shadow_origin, n, ff_geom_n, v, eps, bsdf, ray_time, rng);
            direct += clamp_bounce(contrib, bounce, clamp_lim);
        }
    }

    // 3. 发光网格三角形直接采样 + MIS
    if (pt.light_accel_info.z > 0u && (pt.light_accel_info.w & 4u) == 0u) {
        let es = sample_emissive_triangle(ray_time, rng);
        if (es.valid) {
            let to_l = es.pos - hit_pos;
            let dist2 = dot(to_l, to_l);
            if (dist2 > 1e-6) {
                let dist = sqrt(dist2);
                let l = to_l / dist;
                let n_dot_l = dot(n, l);
                let cos_l = abs(dot(es.geom_n, -l));
                if (n_dot_l > 0.0 && dot(ff_geom_n, l) > 0.0 && cos_l > 1e-6) {
                    let p_omega = es.area_pdf * dist2 / cos_l;
                    if (p_omega > 1e-8) {
                        let tmax = dist - max(2.0 * eps, dist * 5e-4);
                        var tr = 1.0;
                        if (tmax > 0.0) {
                            tr = eval_shadow_trans(shadow_origin, l, 0.0, tmax, false, 0.0, 0xFFFFFFFFu, true, ray_time, rng);
                        }
                        if (tr > 1e-5) {
                            let f = eval_bsdf_reflect(n, v, l, bsdf);
                            let b_pdf = eval_bsdf_reflect_pdf(n, v, l, bsdf);
                            let mis = power_heuristic(p_omega, b_pdf);
                            let contrib = f * es.emit_rad * (n_dot_l * tr * mis / p_omega);
                            direct += clamp_bounce(contrib, bounce, clamp_lim);
                        }
                    }
                }
            }
        }
    }

    // 4. 环境光重要性采样 + MIS
    if (pt.env_params.y > 1e-4 && pt.env_params.w > 0.5) {
        let es = sample_env_importance(rand_f32(rng), rand_f32(rng));
        let n_dot_l = dot(n, es.dir);
        if (n_dot_l > 0.0 && dot(ff_geom_n, es.dir) > 0.0 && es.pdf > 1e-6) {
            let tr = eval_shadow_trans(shadow_origin, es.dir, 0.0, 1e6, false, 0.0, 0xFFFFFFFFu, false, ray_time, rng);
            if (tr > 1e-5) {
                let env_rad = sample_env_radiance(es.dir);
                let f = eval_bsdf_reflect(n, v, es.dir, bsdf);
                let b_pdf = eval_bsdf_reflect_pdf(n, v, es.dir, bsdf);
                let mis = power_heuristic(es.pdf, b_pdf);
                let contrib = f * env_rad * (n_dot_l * tr * mis / es.pdf);
                direct += clamp_bounce(contrib, bounce, clamp_lim);
            }
        }
    }

    return direct;
}
"#;

pub(super) const VOLUME_NEE_WGSL: &str = r#"
// 将介质光线段 [0, seg_len]（起点 seg_o）裁剪到局部光源作用球与聚光灯外锥面内，返回 [s_lo, s_hi]
fn clip_ray_to_light_interval(seg_o: vec3<f32>, ray_dir: vec3<f32>, seg_len: f32, ll: PtLight) -> vec2<f32> {
    let empty = vec2<f32>(1.0, 0.0);
    let to_l = ll.pos_range.xyz - seg_o;
    let delta = dot(to_l, ray_dir);
    let d_perp2 = max(dot(to_l, to_l) - delta * delta, 0.0);
    let range = ll.pos_range.w;
    let h2 = range * range - d_perp2;
    if (h2 <= 0.0) {
        return empty;
    }
    let h = sqrt(h2);
    var t0 = max(0.0, delta - h);
    var t1 = min(seg_len, delta + h);
    if (t1 <= t0 + 1e-6) {
        return empty;
    }

    // 聚光灯外半角 < 90° 时单叶圆锥为凸集，与光线的交集必为单个闭区间；外锥余弦放宽 0.002 防浮点边界漏切
    if (ll.dir_kind.w > 0.5 && ll.params.x > 0.02) {
        let c = max(ll.params.x - 0.002, 0.0);
        let c2 = c * c;
        let v = seg_o - ll.pos_range.xyz;
        let u = ll.dir_kind.xyz;
        let s0 = dot(v, u);
        let s1 = dot(ray_dir, u);
        if (abs(s1) < 1e-7) {
            if (s0 < -1e-4) {
                return empty;
            }
        } else {
            let t_plane = -s0 / s1;
            if (s1 > 0.0) {
                t0 = max(t0, t_plane);
            } else {
                t1 = min(t1, t_plane);
            }
        }
        if (t1 <= t0 + 1e-6) {
            return empty;
        }
        let vd = dot(v, ray_dir);
        let vv = dot(v, v);
        let a = s1 * s1 - c2;
        let b = 2.0 * (s0 * s1 - c2 * vd);
        let k = s0 * s0 - c2 * vv;
        if (abs(a) < 1e-7) {
            if (abs(b) < 1e-7) {
                if (k < 0.0) {
                    return empty;
                }
            } else {
                let t_lin = -k / b;
                if (b > 0.0) {
                    t0 = max(t0, t_lin);
                } else {
                    t1 = min(t1, t_lin);
                }
            }
        } else {
            let disc = b * b - 4.0 * a * k;
            if (a < 0.0) {
                if (disc <= 0.0) {
                    return empty;
                }
                let sd = sqrt(disc);
                let r_lo = (-b + sd) / (2.0 * a);
                let r_hi = (-b - sd) / (2.0 * a);
                t0 = max(t0, r_lo);
                t1 = min(t1, r_hi);
            } else if (disc > 0.0) {
                let sd = sqrt(disc);
                let r_lo = (-b - sd) / (2.0 * a);
                let r_hi = (-b + sd) / (2.0 * a);
                let l1 = min(t1, r_lo);
                let r0 = max(t0, r_hi);
                let has_l = l1 > t0 + 1e-6;
                let has_r = t1 > r0 + 1e-6;
                if (has_l && !has_r) {
                    t1 = l1;
                } else if (has_r && !has_l) {
                    t0 = r0;
                } else if (!has_l && !has_r) {
                    return empty;
                }
            }
        }
    }
    if (t1 <= t0 + 1e-6) {
        return empty;
    }
    return vec2<f32>(t0, t1);
}

fn eval_equiangular_pdf(s: f32, s_lo: f32, s_hi: f32, delta: f32, d_eff: f32) -> f32 {
    if (s < s_lo || s > s_hi || s_hi <= s_lo + 1e-6) {
        return 0.0;
    }
    let theta_a = atan((s_lo - delta) / d_eff);
    let theta_b = atan((s_hi - delta) / d_eff);
    let d_theta = theta_b - theta_a;
    if (d_theta <= 1e-7) {
        return 0.0;
    }
    let dt = s - delta;
    return d_eff / (d_theta * (d_eff * d_eff + dt * dt));
}

// 评估单盏点光/聚光在体积散射点 pos 处的单次散射贡献（不含介质自由程密度项）
fn eval_single_local_light_volume(
    light_idx: u32,
    weight_scale: f32,
    pos: vec3<f32>,
    ray_dir: vec3<f32>,
    phase_g: f32,
    vol_albedo: vec3<f32>,
    in_vol: bool,
    vol_density: f32,
    vol_inst: u32,
    ray_time: f32,
    rng: ptr<function, u32>,
) -> vec3<f32> {
    let ll = local_lights[light_idx];
    let to_l = ll.pos_range.xyz - pos;
    let dist2 = dot(to_l, to_l);
    let range = ll.pos_range.w;
    if (dist2 >= range * range || dist2 <= 1e-8) {
        return vec3<f32>(0.0);
    }
    let dist = sqrt(dist2);
    let l = to_l / dist;
    var cone = 1.0;
    if (ll.dir_kind.w > 0.5) {
        let cos_theta = dot(-l, ll.dir_kind.xyz);
        cone = smoothstep(ll.params.x, max(ll.color_inner.w, ll.params.x + 0.001), cos_theta);
        if (cone <= 0.0001) {
            return vec3<f32>(0.0);
        }
    }
    let tmax = dist - max(1e-4, dist * 2e-4);
    let tr = select(1.0, eval_shadow_trans(pos, l, 0.0, tmax, in_vol, vol_density, vol_inst, true, ray_time, rng), tmax > 0.0);
    if (tr <= 1e-5) {
        return vec3<f32>(0.0);
    }
    let ratio = dist / range;
    let sf = clamp(1.0 - ratio * ratio * ratio * ratio, 0.0, 1.0);
    let atten = (sf * sf) / (dist2 + 0.15);
    let phase = eval_hg(dot(ray_dir, l), phase_g);
    return vol_albedo * ll.color_inner.rgb * (atten * cone * weight_scale * tr * phase);
}

// 介质段内对点光/聚光做等角采样 + 自由程采样多重重要性采样（严格无偏，大幅压低雾中光束与局部光体散射方差）
fn eval_volume_local_lights_mis(
    seg_o: vec3<f32>,
    ray_dir: vec3<f32>,
    seg_len: f32,
    sigma: f32,
    has_free_sample: bool,
    s_free: f32,
    free_pdf_scale: f32,
    free_weight_scale: f32,
    opacity_scale: f32,
    phase_g: f32,
    vol_albedo: vec3<f32>,
    in_vol: bool,
    vol_density: f32,
    vol_inst: u32,
    bounce: u32,
    ray_time: f32,
    rng: ptr<function, u32>,
) -> vec3<f32> {
    var total = vec3<f32>(0.0);
    let clamp_lim = pt.env_params.x;
    let num_lights = pt.config.y;
    for (var li = 0u; li < num_lights; li = li + 1u) {
        let ll = local_lights[li];
        let interval = clip_ray_to_light_interval(seg_o, ray_dir, seg_len, ll);
        if (interval.y <= interval.x + 1e-6) {
            continue;
        }
        let to_l = ll.pos_range.xyz - seg_o;
        let delta = dot(to_l, ray_dir);
        let d_perp2 = max(dot(to_l, to_l) - delta * delta, 0.0);
        // 衰减分母为 dist^2 + 0.15 = (s - delta)^2 + (d_perp^2 + 0.15)，用 d_eff 精确抵消衰减且天然无奇异点
        let d_eff = sqrt(d_perp2 + 0.15);
        let theta_a = atan((interval.x - delta) / d_eff);
        let theta_b = atan((interval.y - delta) / d_eff);
        let d_theta = theta_b - theta_a;

        // 策略 1：自由程（或截断指数）采样分支 + Power Heuristic MIS
        if (has_free_sample) {
            let p_free = sigma * exp(-sigma * s_free) * free_pdf_scale;
            let p_eq = eval_equiangular_pdf(s_free, interval.x, interval.y, delta, d_eff);
            let w_free = power_heuristic(p_free, p_eq);
            if (w_free > 1e-6) {
                let p_pos = seg_o + ray_dir * s_free;
                let c_free = eval_single_local_light_volume(
                    li, free_weight_scale * w_free, p_pos, ray_dir, phase_g, vol_albedo, in_vol, vol_density, vol_inst, ray_time, rng,
                );
                total += clamp_bounce(c_free, bounce, clamp_lim);
            }
        }

        // 策略 2：等角采样分支 + Power Heuristic MIS
        if (d_theta > 1e-7) {
            let u_eq = rand_f32(rng);
            let s_eq = clamp(delta + d_eff * tan(mix(theta_a, theta_b, u_eq)), interval.x, interval.y);
            let dt = s_eq - delta;
            let p_eq = d_eff / (d_theta * (d_eff * d_eff + dt * dt));
            let tr_eq = exp(-sigma * s_eq);
            let p_free = sigma * tr_eq * free_pdf_scale;
            let w_eq = power_heuristic(p_eq, p_free);
            if (p_eq > 1e-8 && w_eq > 1e-6) {
                let eq_scale = opacity_scale * (sigma * tr_eq) * w_eq / p_eq;
                let p_pos = seg_o + ray_dir * s_eq;
                let c_eq = eval_single_local_light_volume(
                    li, eq_scale, p_pos, ray_dir, phase_g, vol_albedo, in_vol, vol_density, vol_inst, ray_time, rng,
                );
                total += clamp_bounce(c_eq, bounce, clamp_lim);
            }
        }
    }
    return total;
}

// 体积散射点直接光照估计（供材质内部均匀介质与全局大气雾单次散射共用）
fn eval_volume_direct_lighting(
    pos: vec3<f32>,
    ray_dir: vec3<f32>,
    phase_g: f32,
    vol_albedo: vec3<f32>,
    in_vol: bool,
    vol_density: f32,
    vol_inst: u32,
    is_global_fog: bool,
    include_local_lights: bool,
    bounce: u32,
    ray_time: f32,
    rng: ptr<function, u32>,
) -> vec3<f32> {
    var direct = vec3<f32>(0.0);
    let clamp_lim = pt.env_params.x;

    // 1. 方向光
    if (pt.dir_light_dir.w > 1e-4) {
        let l = pt.dir_light_dir.xyz;
        let tr = eval_shadow_trans(pos, l, 0.0, 1e6, in_vol, vol_density, vol_inst, false, ray_time, rng);
        if (tr > 1e-5) {
            let cos_t = dot(ray_dir, l);
            let phase = eval_hg(cos_t, phase_g);
            var scatter_col = vol_albedo;
            if (is_global_fog && pt.extra.x > 1e-4) {
                let sun_t = clamp(pt.extra.x * pow(max(cos_t, 0.0), 3.0), 0.0, 1.0);
                scatter_col = mix(vol_albedo, pt.fog_sun.rgb, sun_t);
            }
            let light_rad = pt.dir_light_color.rgb * (pt.dir_light_dir.w * tr);
            direct += clamp_bounce(scatter_col * light_rad * phase, bounce, clamp_lim);
        }
    }

    // 2. 点光与聚光（少量局部光在开启等角采样时已由 eval_volume_local_lights_mis 处理，此处负责大量光源或关闭等角时的自由程路径）
    let num_lights = pt.config.y;
    if (include_local_lights && num_lights > 0u) {
        if (num_lights <= 4u) {
            for (var li = 0u; li < num_lights; li = li + 1u) {
                let contrib = eval_single_local_light_volume(
                    li, 1.0, pos, ray_dir, phase_g, vol_albedo, in_vol, vol_density, vol_inst, ray_time, rng,
                );
                direct += clamp_bounce(contrib, bounce, clamp_lim);
            }
        } else {
            var chosen = 0u;
            var w_scale = f32(num_lights);
            var ok = true;
            if (pt.light_accel_info.x > 0u && (pt.light_accel_info.w & 2u) == 0u) {
                let ls = sample_local_light_bvh(pos, vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), false, rng);
                ok = ls.valid;
                chosen = ls.light_idx;
                w_scale = select(0.0, 1.0 / ls.pmf, ls.valid);
            } else {
                chosen = min(u32(rand_f32(rng) * f32(num_lights)), num_lights - 1u);
            }
            if (ok) {
                let contrib = eval_single_local_light_volume(
                    chosen, w_scale, pos, ray_dir, phase_g, vol_albedo, in_vol, vol_density, vol_inst, ray_time, rng,
                );
                direct += clamp_bounce(contrib, bounce, clamp_lim);
            }
        }
    }

    // 3. 发光网格三角形
    if (pt.light_accel_info.z > 0u && (pt.light_accel_info.w & 4u) == 0u) {
        let es = sample_emissive_triangle(ray_time, rng);
        if (es.valid) {
            let to_l = es.pos - pos;
            let dist2 = dot(to_l, to_l);
            if (dist2 > 1e-6) {
                let dist = sqrt(dist2);
                let l = to_l / dist;
                let cos_l = abs(dot(es.geom_n, -l));
                if (cos_l > 1e-6) {
                    let p_omega = es.area_pdf * dist2 / cos_l;
                    if (p_omega > 1e-8) {
                        let tmax = dist - max(2e-4, dist * 5e-4);
                        let tr = select(1.0, eval_shadow_trans(pos, l, 0.0, tmax, in_vol, vol_density, vol_inst, true, ray_time, rng), tmax > 0.0);
                        if (tr > 1e-5) {
                            let phase = eval_hg(dot(ray_dir, l), phase_g);
                            let mis = select(power_heuristic(p_omega, phase), 1.0, is_global_fog);
                            let contrib = vol_albedo * es.emit_rad * (phase * tr * mis / p_omega);
                            direct += clamp_bounce(contrib, bounce, clamp_lim);
                        }
                    }
                }
            }
        }
    }

    // 4. 环境光重要性采样
    if (pt.env_params.y > 1e-4 && pt.env_params.w > 0.5) {
        let es = sample_env_importance(rand_f32(rng), rand_f32(rng));
        if (es.pdf > 1e-6) {
            let tr = eval_shadow_trans(pos, es.dir, 0.0, 1e6, in_vol, vol_density, vol_inst, false, ray_time, rng);
            if (tr > 1e-5) {
                let env_rad = sample_env_radiance(es.dir);
                let phase = eval_hg(dot(ray_dir, es.dir), phase_g);
                let mis = select(power_heuristic(es.pdf, phase), 1.0, is_global_fog);
                let contrib = vol_albedo * env_rad * (phase * tr * mis / es.pdf);
                direct += clamp_bounce(contrib, bounce, clamp_lim);
            }
        }
    }

    return direct;
}
"#;

pub(super) const SSS_WALK_WGSL: &str = r#"
struct SssWalkResult {
    exited: bool,
    exit_pos: vec3<f32>,
    exit_geom_n: vec3<f32>,
    exit_n: vec3<f32>,
    weight: vec3<f32>,
};

// 随机游走次表面散射：从入射点进入网格内部，按各通道平均自由程 (sss_color * sss_radius)
// 做英雄通道 MIS 自由程采样与各向同性游走，直到命中同一网格实例的边界出射
fn run_subsurface_walk(
    inst_idx: u32,
    entry_pos: vec3<f32>,
    entry_geom_n: vec3<f32>,
    albedo: vec3<f32>,
    sss_color: vec3<f32>,
    sss_radius: f32,
    eps: f32,
    ray_time: f32,
    rng: ptr<function, u32>,
) -> SssWalkResult {
    var out: SssWalkResult;
    out.exited = false;
    out.exit_pos = entry_pos;
    out.exit_geom_n = entry_geom_n;
    out.exit_n = entry_geom_n;
    out.weight = vec3<f32>(0.0);

    let mfp = max(sss_color * sss_radius, vec3<f32>(1e-4));
    let sigma_t = vec3<f32>(1.0) / mfp;
    let a = clamp(albedo, vec3<f32>(0.0), vec3<f32>(0.999));
    // 由目标漫反射反照率反推各向同性多次散射的单次散射反照率，使厚实物体表面亮度与 base_color 一致
    let alpha_sss = vec3<f32>(1.0) - exp(-5.09406 * a + 2.61188 * a * a - 4.31805 * a * a * a);

    let in_onb = build_onb(-entry_geom_n);
    var walk_dir = normalize(in_onb * sample_cosine_hemisphere(rand_f32(rng), rand_f32(rng)));
    var walk_pos = entry_pos - entry_geom_n * max(eps, 1e-4);
    var walk_w = vec3<f32>(1.0);

    for (var step = 0u; step < 64u; step = step + 1u) {
        let w_sum = walk_w.x + walk_w.y + walk_w.z;
        if (w_sum <= 1e-6) {
            return out;
        }
        let p_ch = walk_w / w_sum;
        let u_ch = rand_f32(rng);
        var sigma_ch = sigma_t.z;
        if (u_ch < p_ch.x) {
            sigma_ch = sigma_t.x;
        } else if (u_ch < p_ch.x + p_ch.y) {
            sigma_ch = sigma_t.y;
        }
        let s = -log(max(1.0 - rand_f32(rng), 1e-7)) / sigma_ch;
        let hit = trace_same_instance(walk_pos, walk_dir, 0.0, s, inst_idx, ray_time);
        if (hit.hit) {
            let tr = exp(-sigma_t * hit.t);
            let pdf_exit = max(dot(p_ch, tr), 1e-6);
            walk_w *= tr / pdf_exit;

            let inst = instances[inst_idx];
            let base_idx = inst.geom_info.y + hit.primitive_idx * 3u;
            let v0 = vertices[inst.geom_info.x + indices[base_idx + 0u]];
            let v1 = vertices[inst.geom_info.x + indices[base_idx + 1u]];
            let v2 = vertices[inst.geom_info.x + indices[base_idx + 2u]];
            let b = hit.barycentrics;
            let w0 = 1.0 - b.x - b.y;
            let p0_w = inst_o2w_point(inst, v0.position, ray_time);
            let p1_w = inst_o2w_point(inst, v1.position, ray_time);
            let p2_w = inst_o2w_point(inst, v2.position, ray_time);
            let gc = cross(p1_w - p0_w, p2_w - p0_w);
            let gl2 = dot(gc, gc);
            var gn = select(walk_dir, gc * inverseSqrt(gl2), gl2 > 1e-12);
            if (dot(gn, walk_dir) < 0.0) {
                gn = -gn;
            }
            let ln = pool_normal(v0) * w0 + pool_normal(v1) * b.x + pool_normal(v2) * b.y;
            let wn_raw = inst_normal_dir(inst, ln, ray_time);
            let wnl2 = dot(wn_raw, wn_raw);
            var sn = select(gn, wn_raw * inverseSqrt(wnl2), wnl2 > 1e-12);
            if (dot(sn, gn) < 0.0) {
                sn = -sn;
            }

            out.exited = true;
            out.exit_pos = walk_pos + walk_dir * hit.t;
            out.exit_geom_n = gn;
            out.exit_n = sn;
            out.weight = walk_w;
            return out;
        }

        walk_pos = walk_pos + walk_dir * s;
        let tr = exp(-sigma_t * s);
        let pdf_scat = max(dot(p_ch, sigma_t * tr), 1e-6);
        walk_w *= (alpha_sss * sigma_t * tr) / pdf_scat;

        let z = 1.0 - 2.0 * rand_f32(rng);
        let r = sqrt(max(1.0 - z * z, 0.0));
        let phi = TAU * rand_f32(rng);
        walk_dir = vec3<f32>(r * cos(phi), r * sin(phi), z);

        if (step >= 10u) {
            let p_surv = clamp(max(walk_w.x, max(walk_w.y, walk_w.z)), 0.15, 0.98);
            if (rand_f32(rng) > p_surv) {
                break;
            }
            walk_w /= p_surv;
        }
    }
    return out;
}
"#;
