// 正的反向深度按位转成无符号整数后仍然越近越大，零表示空。
// 同一个采样点的片元并发插入，每个槽只增不减，向后传递较小值。
// 相同深度只保留一次，满了丢最远层。读回与插入由渲染通道边界分隔。
@group(GROUP) @binding(0) var<storage, read_write> glass_depths: array<atomic<u32>>;
@group(GROUP) @binding(1) var<uniform> glass: vec4<u32>; // width, samples, layers, rank

fn select_glass(pos: vec4<f32>, sample_id: u32) {
    let base = ((u32(pos.y) * glass.x + u32(pos.x)) * glass.y + sample_id) * glass.z;
    var key = bitcast<u32>(max(pos.z, 0.0));
    if (glass.w == glass.z) {
        for (var i = 0u; i < glass.z; i++) {
            let old = atomicMax(&glass_depths[base + i], key);
            if (old == 0u || old == key) { break; }
            key = min(old, key);
        }
        discard;
    }
    if (key == 0u || atomicLoad(&glass_depths[base + glass.w]) != key) { discard; }
}
