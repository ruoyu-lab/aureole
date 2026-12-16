// 每个姿态独立记录关节矩阵，支持应用上传的调色板和 GPU 动画。先比较矩阵，再将
// 受影响叶页压入临时队列。重拟合与选择依次复用队列，无需读回姿态或调度长度。
@group(0) @binding(13) var<storage, read_write> pose_dispatch: array<atomic<u32>>;
var<workgroup> moved: atomic<u32>;

@compute @workgroup_size(64)
fn mark_pose(@builtin(workgroup_id) group: vec3u, @builtin(local_invocation_index) lane: u32,
             @builtin(num_workgroups) grid: vec3u) {
    let slot = group.x + group.y * grid.x;
    if slot >= p.draw.y { return; }
    let pages = tree[0];
    let table = tree[1];
    let joints = tree[table];
    let deps = table + 1u + joints;
    let history = pages * p.draw.y + slot * joints * 17u;
    let mask = (pages + joints * 17u) * p.draw.y;
    let base = instances[p.draw.x + slot].info.x - 1u;
    let reset = p.changes == INVALID;

    for (var j = lane; j < joints; j += 64u) {
        let mat = bones[base + tree[table + 1u + j]];
        let start = history + j * 17u;
        var changed = reset;
        for (var col = 0u; col < 4u; col++) {
            let values = bitcast<vec4u>(mat[col]);
            for (var r = 0u; r < 4u; r++) {
                let old = atomicExchange(&deviations[start + 4u * col + r], values[r]);
                changed = changed || old != values[r];
            }
        }
        atomicStore(&deviations[start + 16u], u32(changed));
        if changed { atomicStore(&moved, 1u); }
    }
    storageBarrier();
    workgroupBarrier();
    if p.changes == 0u && atomicLoad(&moved) == 0u { return; }
    for (var id = lane; id < pages; id += 64u) {
        let n = node(id);
        if tree[n + 10u] != 0u { continue; }
        var dirty = reset;
        if !reset && p.changes != 0u {
            dirty = (atomicLoad(&deviations[mask + (id >> 5u)]) & (1u << (id & 31u))) != 0u;
        }
        let first = cluster(tree[n + 8u]);
        for (var k = tree[first + 9u]; !dirty && k < tree[first + 10u]; k++) {
            let joint = tree[deps + k];
            dirty = atomicLoad(&deviations[history + 17u * joint + 16u]) != 0u;
        }
        if !dirty { continue; }
        invalidate_branch(slot, id);
        if capture_stats() {
            atomicAdd(&totals[6], tree[n + 9u]);
            if !reset { atomicAdd(&totals[7], 1u); }
        }
        let i = atomicAdd(&work.count, 1u);
        work.jobs[i] = vec2u(id, slot);
        if p.grid == 0u {
            atomicAdd(&pose_dispatch[0], 1u);
        } else {
            atomicMax(&pose_dispatch[0], min(i + 1u, p.grid));
            if i >= p.grid { atomicMax(&pose_dispatch[1], i / p.grid + 1u); }
        }
    }
}
