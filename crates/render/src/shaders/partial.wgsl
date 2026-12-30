// 局部重画活动区清屏：在裁剪矩形内用线性清屏色不混合地盖掉旧内容。

struct Globals {
    viewport: vec2<f32>,
    origin: vec2<f32>,
    scale: f32,
    time: f32,
    dither: f32,
    headroom: f32,
    extended: f32,
    clip_stop: u32,
    clear: vec4<f32>,
}

@group(0) @binding(0) var<uniform> globals: Globals;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    // 盖住整个视口的一个三角形
    let x = f32(i32(index & 1u) * 4 - 1);
    let y = f32(i32(index >> 1u) * 4 - 1);
    return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment
fn fs_clear() -> @location(0) vec4<f32> {
    return globals.clear;
}
