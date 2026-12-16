struct LayerRecord { depth: u32, rg: u32, ba: u32 }
@group(0) @binding(2) var<storage, read> counts: array<u32>;
@group(0) @binding(3) var<storage, read> colors: array<LayerRecord>;

// 反向深度使用正浮点数，按位升序即从远到近。共面片元以颜色打破并列，消除原子写入顺序的影响。
fn farther(a: LayerRecord, b: LayerRecord) -> bool {
    if (a.depth != b.depth) { return a.depth < b.depth; }
    if (a.rg != b.rg) { return a.rg < b.rg; }
    return a.ba < b.ba;
}

fn resolve_layers(px: vec2<i32>, sample_id: u32) -> vec4<f32> {
    let pixels = arrayLength(&counts);
    let pixel = ((u32(px.y) * textureDimensions(accum_tex).x + u32(px.x)) * SAMPLES + sample_id) % pixels;
    let n = counts[pixel];
    let capacity = arrayLength(&colors) / pixels;
    // 只对溢出像素采用覆盖全部片元的加权结果。不能合成随机抵达的前几层。
    if (n > capacity) { return weighted(px); }
    var sorted: array<LayerRecord, 8>;
    for (var i = 0u; i < n; i++) {
        let item = colors[pixel * capacity + i];
        var j = i;
        while (j > 0u && farther(item, sorted[j - 1u])) {
            sorted[j] = sorted[j - 1u];
            j--;
        }
        sorted[j] = item;
    }
    var result = vec4<f32>(0.0);
    for (var j = 0u; j < n; j++) {
        let item = sorted[j];
        let layer = vec4<f32>(unpack2x16float(item.rg), unpack2x16float(item.ba));
        result = layer + result * (1.0 - layer.a);
    }
    return result;
}
