// 存储写入不受延迟深度测试保护，必须手动剔除被实心表面挡住的样本。
// 每个采样点有独立的计数与深度顺序，避免多重采样时重复收集完整覆盖掩码。
struct LayerRecord { depth: u32, rg: u32, ba: u32 }
@group(GROUP) @binding(0) var<storage, read_write> layer_counts: array<atomic<u32>>;
@group(GROUP) @binding(1) var<storage, read_write> layer_colors: array<LayerRecord>;
@group(GROUP) @binding(2) var solid_depth: DEPTH_TYPE;

fn capture_layer(pos: vec4<f32>, premul: vec4<f32>, sample_id: u32) {
    let px = vec2<u32>(pos.xy);
    if (premul.a <= 0.0 || pos.z < textureLoad(solid_depth, vec2<i32>(px), i32(sample_id))) { return; }
    let width = textureDimensions(solid_depth).x;
    let pixels = arrayLength(&layer_counts);
    let pixel = ((px.y * width + px.x) * SAMPLES + sample_id) % pixels;
    let capacity = arrayLength(&layer_colors) / pixels;
    let slot = atomicAdd(&layer_counts[pixel], 1u);
    if (slot < capacity) {
        let rgb = clamp(premul.rgb, vec3<f32>(-65504.0), vec3<f32>(65504.0));
        layer_colors[pixel * capacity + slot] = LayerRecord(bitcast<u32>(pos.z),
            pack2x16float(rgb.rg), pack2x16float(vec2<f32>(rgb.b, clamp(premul.a, 0.0, 1.0))));
    }
}
