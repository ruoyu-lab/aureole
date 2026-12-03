// 共用内存的设备上把像素写进纹理：字形、路径的图集，图片（图集和单独的纹理，各级 mip）。
//
// 缓冲区开头是每一块的描述（8 个 u32：这一级里的横、纵、宽、高，像素从第几个字节开始，这一级的宽、高，一个空位），后面是逐行
// 紧密排列的像素。每一块是一个实例：顶点着色器盖住这一级里的那一块，片元着色器按像素位置取出对应的字节原样写出。

@group(0) @binding(0) var<storage, read> data: array<u32>;

struct Block {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) rect: vec4<u32>,
    @location(1) @interpolate(flat) start: u32,
}

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> Block {
    let at = instance * 8u;
    let rect = vec4<u32>(data[at], data[at + 1u], data[at + 2u], data[at + 3u]);
    let corner = vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u));
    // 边落在整像素上：盖住的正好是这一块的像素（像素中心离边半个像素，换算的误差碰不到）
    let p = (vec2<f32>(rect.xy) + corner * vec2<f32>(rect.zw)) / vec2<f32>(f32(data[at + 5u]), f32(data[at + 6u]));
    var out: Block;
    out.position = vec4<f32>(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
    out.rect = rect;
    out.start = data[at + 4u];
    return out;
}

/// 这个像素在这一块里的序号
fn texel(block: Block) -> u32 {
    let xy = vec2<u32>(block.position.xy) - block.rect.xy;
    return xy.y * block.rect.z + xy.x;
}

// 覆盖率（单色字形、路径）：一个像素一个字节
@fragment
fn fs_coverage(block: Block) -> @location(0) vec4<f32> {
    let index = block.start + texel(block);
    let byte = (data[index >> 2u] >> ((index & 3u) * 8u)) & 0xffu;
    return vec4<f32>(f32(byte) / 255.0, 0.0, 0.0, 1.0);
}

// 彩色字形、8 位的图片：一个像素四个字节（RGBA，每块从 4 字节对齐的地方开始）。写进不编码的视图，字节原样不变
@fragment
fn fs_color(block: Block) -> @location(0) vec4<f32> {
    return unpack4x8unorm(data[(block.start >> 2u) + texel(block)]);
}

// 广色域、HDR 的图片：一个像素四个半精度浮点（8 字节，本机字节序），原样写进半精度浮点的纹理
@fragment
fn fs_float(block: Block) -> @location(0) vec4<f32> {
    let at = (block.start >> 2u) + texel(block) * 2u;
    return vec4<f32>(unpack2x16float(data[at]), unpack2x16float(data[at + 1u]));
}
