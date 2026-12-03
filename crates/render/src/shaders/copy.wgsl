// 共用内存的设备上按原样搬一块像素：背景模糊、混合模式拷出背后的内容，外部纹理（CEF 视图）
// 交来的新内容。
//
// 源纹理按位置原样取（不插值），写进目标的视口（就是要写的那块）：两边都用不编码的视图，字节原样不变。目标里的位置到源里的位置
// 差多少打包在实例编号里（横在低 16 位，纵在高 16 位，各加 32768 存成无符号），不用缓冲区。

@group(0) @binding(0) var source: texture_2d<f32>;

struct Out {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) delta: vec2<i32>,
}

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) packed: u32) -> Out {
    // 盖住整个视口的一个三角形
    let x = f32(i32(vertex & 1u) * 4 - 1);
    let y = f32(i32(vertex >> 1u) * 4 - 1);
    var out: Out;
    out.position = vec4<f32>(x, y, 0.0, 1.0);
    out.delta = vec2<i32>(i32(packed & 0xffffu) - 32768, i32(packed >> 16u) - 32768);
    return out;
}

@fragment
fn fs_main(in: Out) -> @location(0) vec4<f32> {
    return textureLoad(source, vec2<i32>(in.position.xy) + in.delta, 0);
}
