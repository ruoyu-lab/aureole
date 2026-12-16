// 包围盒只在源实例页变化时更新。包围球覆盖视锥边界时，整页交给精确剔除。
// 关闭剔除或需要逐槽 LOD 判定的页直接保留，避免改变原有统计口径。
struct Bounds {
    lo: vec4<f32>,
    hi: vec4<f32>,
}
struct Changes {
    count: u32,
    ids: array<u32>,
}

@group(0) @binding(0) var<storage, read> source: array<SrcInstance>;
@group(0) @binding(1) var<storage, read> changes: Changes;
@group(0) @binding(2) var<storage, read_write> pages: array<Bounds>;
var<workgroup> lower: array<vec4<f32>, 128>;
var<workgroup> upper: array<vec4<f32>, 128>;

@compute @workgroup_size(128)
fn refit(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let page = changes.ids[group.x];
    let index = page * 128u + lane;
    var lo = vec4<f32>(vec3<f32>(3.402823e38), 1.0);
    var hi = vec4<f32>(vec3<f32>(-3.402823e38), 0.0);
    if (index < changes.count) {
        let sphere = source[index].sphere;
        let lod = source[index].group_lod;
        let bounded = (source[index].inst_info.w & 2u) != 0u && sphere.w >= 0.0
            && lod.z == 0u && bitcast<f32>(lod.w) >= 1e30 && lod.x != 0xffffffffu;
        lo = vec4<f32>(sphere.xyz - sphere.w, select(0.0, 1.0, bounded));
        // 同一主绘制组、无 LOD 分支的完整页可一次预留连续的输出区间。
        let mixed = lod.x != source[page * 128u].group_lod.x;
        hi = vec4<f32>(sphere.xyz + sphere.w, select(0.0, 1.0, mixed));
    }
    lower[lane] = lo;
    upper[lane] = hi;
    for (var stride = 64u; stride > 0u; stride >>= 1u) {
        workgroupBarrier();
        if (lane < stride) {
            lower[lane] = min(lower[lane], lower[lane + stride]);
            upper[lane] = max(upper[lane], upper[lane + stride]);
        }
    }
    if (lane == 0u) {
        pages[page] = Bounds(lower[0], upper[0]);
    }
}

@group(0) @binding(3) var<uniform> params: CullUniform;
@group(0) @binding(4) var<storage, read_write> work: array<u32>;
@group(0) @binding(5) var<storage, read_write> dispatch: atomic<u32>;
@group(0) @binding(6) var<storage, read_write> counters: array<atomic<u32>, 8>;

@compute @workgroup_size(64)
fn schedule(@builtin(global_invocation_id) id: vec3<u32>) {
    let base = id.x * 128u;
    if (base >= params.counts.x) { return; }
    let bounds = pages[id.x];
    var dense = bounds.lo.w > 0.0 && bounds.hi.w == 0.0;
    if (bounds.lo.w > 0.0) {
        for (var i = 0u; i < params.counts.z; i++) {
            let p = params.planes[i];
            let farthest = select(bounds.lo.xyz, bounds.hi.xyz, p.xyz >= vec3<f32>(0.0));
            let nearest = select(bounds.hi.xyz, bounds.lo.xyz, p.xyz >= vec3<f32>(0.0));
            let extent = dot(abs(p.xyz), max(abs(bounds.lo.xyz), abs(bounds.hi.xyz))) + abs(p.w);
            let epsilon = max(1e-5, extent * 1e-6);
            dense = dense && dot(p.xyz, nearest) + p.w > epsilon;
            if (dot(p.xyz, farthest) + p.w < -epsilon) {
                atomicAdd(&counters[2], min(128u, params.counts.x - base));
                atomicAdd(&counters[6], 1u);
                return;
            }
        }
    }
    work[atomicAdd(&dispatch, 1u)] = base | select(0u, DENSE_PAGE, dense);
}
