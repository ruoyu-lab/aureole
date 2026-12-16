// 光栅和路径追踪共用。alpha 是感知粗糙度的平方。
fn d_ggx(n_dot_h: f32, alpha: f32) -> f32 {
    let nh = clamp(n_dot_h, 0.0, 1.0);
    let a = max(alpha, 0.0016);
    let ah = a * nh;
    // 分开计算 1 - nh² 和 (alpha * nh)²，镜面中心不以固定 epsilon 截断峰值。
    let ratio = a / ((1.0 - nh) * (1.0 + nh) + ah * ah);
    return ratio * ratio * INV_PI;
}

fn v_smith_ggx(n_dot_v: f32, n_dot_l: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let gv = n_dot_l * sqrt(n_dot_v * n_dot_v * (1.0 - a2) + a2);
    let gl = n_dot_v * sqrt(n_dot_l * n_dot_l * (1.0 - a2) + a2);
    return 0.5 / max(gv + gl, 1e-6);
}

fn f_schlick(v_dot_h: f32, f0: vec3<f32>) -> vec3<f32> {
    let u = clamp(1.0 - v_dot_h, 0.0, 1.0);
    return f0 + (vec3<f32>(1.0) - f0) * (u * u * u * u * u);
}

fn dielectric_reflection(ior: f32, reflectance: f32, transmission: f32) -> vec3<f32> {
    let r = (ior - 1.0) / (ior + 1.0);
    let artist = clamp(reflectance, 0.0, 1.0);
    return vec3<f32>(select(0.16 * artist * artist, r * r, abs(ior - 1.5) > 0.01 || transmission > 0.001));
}

fn medium_transmittance(tint: vec3<f32>, distance: f32, reference: f32) -> vec3<f32> {
    let safe = clamp(tint, vec3<f32>(1e-4), vec3<f32>(1.0));
    return exp(log(safe) * (max(distance, 0.0) / max(reference, 0.01)));
}
