// Vertex3D 的连续 64 字节布局。WGSL 的 vec3 对齐会补入空隙，法线和切线按实际偏移拆读。
struct PoolVertex {
    position: vec3f,
    nx: f32,
    nyz: vec2f,
    txy: vec2f,
    tzw: vec2f,
    uv: vec2f,
    color: vec4f,
}
fn pool_normal(v: PoolVertex) -> vec3f {
    return vec3f(v.nx, v.nyz);
}
fn pool_tangent(v: PoolVertex) -> vec4f {
    return vec4f(v.txy, v.tzw);
}
fn pool_vertex(pos: vec3f, n: vec3f, t: vec4f, uv: vec2f, color: vec4f) -> PoolVertex {
    return PoolVertex(pos, n.x, n.yz, t.xy, t.zw, uv, color);
}
