// 从根开始在工作组中并行遍历，遇到不可见或误差达标的节点即停止展开。
// 元数据由 virtual_mesh/resident.rs 生成，全部地址以 u32 为单位。
struct Params {
    planes: array<vec4f, 6>,
    eye: vec4f,         // w 是近面距离，正交投影为零
    forward: vec4f,     // w 是投影到像素的比例
    draw: vec4u,        // 首槽、实例数、完整索引数、标志
    pixel_error: f32,
    changes: u32, // 稀疏页数。姿态队列用 INVALID 表示首帧或历史失效。
    shared_indices: u32,
    grid: u32,  // 超大队列的二维调度宽度，单行时为零
}
struct Instance { world: mat4x4f, color: vec4f, info: vec4u }
struct Draw { count: atomic<u32>, instances: u32, first: u32, base: i32, slot: u32 }
struct Box { center: vec3f, extent: vec3f }

@group(0) @binding(0) var<storage, read> tree: array<u32>;
@group(0) @binding(1) var<storage, read_write> deviations: array<atomic<u32>>;
@group(0) @binding(2) var<storage, read> vertices: array<PoolVertex>;
@group(0) @binding(3) var<storage, read> instances: array<Instance>;
@group(0) @binding(4) var<uniform> p: Params;
struct Queue { count: atomic<u32>, jobs: array<vec2u> }
@group(0) @binding(5) var<storage, read_write> work: Queue;
@group(0) @binding(6) var<storage, read_write> dispatch: array<atomic<u32>>;
@group(0) @binding(7) var<storage, read_write> commands: array<Draw>;
@group(0) @binding(8) var<storage, read_write> indices: array<u32>;
@group(0) @binding(9) var<storage, read_write> totals: array<atomic<u32>>;
@group(0) @binding(10) var<storage, read> weights: array<u32>;
@group(0) @binding(11) var<storage, read> bones: array<mat4x4f>;

const INVALID = 0xffffffffu;
const REPEATED_VERTEX = 0x80000000u; // 只标记同一叶页内第二次及以后的顶点引用。
const WHOLE_PAGE = 0x80000000u; // 层次记录至少占 12 个字，页号最高位可携带视锥分类。
const OUTSIDE = 0u;
const PARTIAL = 1u;
const INSIDE = 2u;

fn node(i: u32) -> u32 { return 4u + i * 12u; }
fn cluster(i: u32) -> u32 { return node(tree[0] + i); }
fn xyz(i: u32) -> vec3f { return bitcast<vec3f>(vec3u(tree[i], tree[i + 1u], tree[i + 2u])); }
fn skinned() -> bool { return (p.draw.w & 2u) != 0u; }
fn capture_stats() -> bool { return (p.draw.w & 4u) != 0u; }

fn position(v: u32, slot: u32) -> vec3f {
    let pos = vertices[v].position;
    if !skinned() { return pos; }
    let base = instances[p.draw.x + slot].info.x - 1u;
    var result = vec3f(0.);
    for (var k = 0u; k < 4u; k++) {
        let j = (weights[6u * v + k / 2u] >> ((k % 2u) * 16u)) & 65535u;
        let w = bitcast<f32>(weights[6u * v + 2u + k]);
        result += (bones[base + j] * vec4f(pos, 1.)).xyz * w;
    }
    return result;
}

// 写入过的叶页和祖先先清零，未改动的兄弟子树继续保存上次的最大位移。
// 清零与归约分成两次 dispatch，支持移除峰值、多个叶页共享祖先及相邻页同时修改。
@group(0) @binding(12) var<storage, read> dirty_pages: array<u32>;

fn invalidate_branch(slot: u32, page: u32) {
    var id = page;
    while id != INVALID {
        atomicStore(&deviations[slot * tree[0] + id], 0u);
        id = tree[node(id) + 7u];
    }
}

@compute @workgroup_size(64)
fn invalidate(@builtin(global_invocation_id) gid: vec3u) {
    if gid.x < p.changes { invalidate_branch(0u, dirty_pages[2u + gid.x]); }
}

var<workgroup> max_distance: atomic<u32>;

@compute @workgroup_size(64)
fn refit(@builtin(workgroup_id) group: vec3u, @builtin(local_invocation_index) lane: u32,
         @builtin(num_workgroups) grid: vec3u) {
    let pose = (p.draw.w & 16u) != 0u;
    let sparse = p.changes != 0u;
    let job = group.x + group.y * grid.x;
    var slot = job / tree[0];
    var id = job % tree[0];
    if pose {
        if job >= dirty_pages[0] { return; }
        id = dirty_pages[2u + 2u * job];
        slot = dirty_pages[3u + 2u * job];
    } else if sparse {
        if job >= p.changes { return; }
        id = dirty_pages[2u + job];
    } else if slot >= select(1u, p.draw.y, skinned()) { return; }
    let n = node(id);
    if tree[n + 10u] != 0u { return; }
    let first = cluster(tree[n + 8u]);
    let last = cluster(tree[n + 8u] + tree[n + 9u] - 1u);
    let end = tree[last + 3u] + tree[last + 7u];
    var d = 0.;
    for (var i = tree[first + 3u] + lane; i < end; i += 64u) {
        let v = tree[tree[2] + i];
        if (v & REPEATED_VERTEX) != 0u { continue; }
        d = max(d, distance(position(v, slot), xyz(tree[3] + 3u * v)));
    }
    // 非负浮点数的位序与数值顺序一致。
    atomicMax(&max_distance, bitcast<u32>(d));
    workgroupBarrier();
    if lane != 0u { return; }
    var bits = atomicLoad(&max_distance);
    loop {
        atomicMax(&deviations[slot * tree[0] + id], bits);
        let parent = tree[node(id) + 7u];
        if parent == INVALID { break; }
        if sparse || pose {
            // 同时修改的兄弟也会独立向上传播，最晚完成的一支补齐共同祖先。
            let sibling = tree[node(id) + 11u];
            bits = max(bits, atomicLoad(&deviations[slot * tree[0] + sibling]));
        }
        id = parent;
    }
}

fn displacement(slot: u32, id: u32) -> f32 {
    let pose = select(0u, slot, skinned());
    return bitcast<f32>(atomicLoad(&deviations[pose * tree[0] + id]));
}

fn bounds(offset: u32, m: mat4x4f, d: f32) -> Box {
    let lo = xyz(offset);
    let hi = xyz(offset + 4u);
    let r = (hi - lo) * 0.5 + vec3f(d);
    return Box((m * vec4f((lo + hi) * 0.5, 1.)).xyz,
               abs(m[0].xyz) * r.x + abs(m[1].xyz) * r.y + abs(m[2].xyz) * r.z);
}

fn classify(b: Box) -> u32 {
    if (p.draw.w & 1u) == 0u { return INSIDE; }
    var result = INSIDE;
    for (var i = 0u; i < 6u; i++) {
        let plane = p.planes[i];
        let distance_to_plane = dot(b.center, plane.xyz) + plane.w;
        let radius = dot(b.extent, abs(plane.xyz));
        let eps = max(1e-5, (dot(abs(b.center), abs(plane.xyz)) + radius + abs(plane.w)) * 1e-6);
        if distance_to_plane + radius < -eps { return OUTSIDE; }
        if distance_to_plane - radius < eps { result = PARTIAL; }
    }
    return result;
}

fn refine(n: u32, b: Box, d: f32, scale: f32) -> bool {
    if tree[n + 10u] == 0u { return false; }
    if p.pixel_error <= 0. { return true; }
    var depth = 1.;
    if p.eye.w > 0. {
        depth = max(p.eye.w, dot(b.center - p.eye.xyz, p.forward.xyz) - dot(b.extent, abs(p.forward.xyz)));
    }
    let projected = (bitcast<f32>(tree[n + 3u]) + 2. * d) * scale * p.forward.w;
    if (p.draw.w & 8u) != 0u && p.eye.w > 0. {
        // 反转非负浮点位序，零初始化的计数器可直接归约最小余量。
        let margin = abs(projected / p.pixel_error - depth);
        atomicMax(&totals[3], ~bitcast<u32>(margin));
    }
    return projected > p.pixel_error * depth;
}

// 0 是终止标记。内部节点 +10 指向左孩子，左孩子 +11 指向右孩子。
fn visit(entry: u32, slot: u32, m: mat4x4f, scale: f32) -> u32 {
    let id = entry & ~WHOLE_PAGE;
    let n = node(id);
    // 父页覆盖所有子页，位移也是子树最大值。已入镜的分支无需重复测试六个平面。
    var coverage = INSIDE;
    if (entry & WHOLE_PAGE) == 0u || tree[n + 10u] != 0u {
        let d = displacement(slot, id);
        let b = bounds(n, m, d);
        if (entry & WHOLE_PAGE) == 0u {
            coverage = classify(b);
            if coverage == OUTSIDE { return 0u; }
        }
        if refine(n, b, d, scale) {
            return tree[n + 10u] | select(0u, WHOLE_PAGE, coverage == INSIDE);
        }
    }
    if p.shared_indices != 0u {
        // 以整页为可见上界预留，后续逐簇剔除只能缩小区间。
        let first = cluster(tree[n + 8u]);
        let last = cluster(tree[n + 8u] + tree[n + 9u] - 1u);
        atomicAdd(&commands[slot].count, tree[last + 3u] + tree[last + 7u] - tree[first + 3u]);
    }
    var i: u32;
    if p.grid == 0u {
        i = atomicAdd(&dispatch[0], 1u);
    } else {
        i = atomicAdd(&work.count, 1u);
        atomicMax(&dispatch[0], min(p.grid, i + 1u));
        if i >= p.grid { atomicMax(&dispatch[1], i / p.grid + 1u); }
    }
    work.jobs[i] = vec2u(id | select(0u, WHOLE_PAGE, coverage == INSIDE), slot);
    if capture_stats() { atomicAdd(&totals[0], 1u); }
    return 0u;
}

fn right_child(left: u32) -> u32 {
    return tree[node(left & ~WHOLE_PAGE) + 11u] | (left & WHOLE_PAGE);
}

fn init_command(slot: u32) {
    if p.shared_indices == 0u { atomicStore(&commands[slot].count, 0u); }
    commands[slot].instances = 1u;
    commands[slot].first = slot * p.draw.z;
    commands[slot].base = 0;
    commands[slot].slot = p.draw.x + slot;
}

// 前六层展开到工作组共享的二叉树，每个槽只有一个写者。第七层起每个线程
// 独占一棵子树，沿父链和兄弟链接前进。不需要全局层间栅栏，也没有固定深度栈。
var<workgroup> frontier: array<u32, 128>;

@compute @workgroup_size(64)
fn select_pages(@builtin(workgroup_id) group: vec3u, @builtin(local_invocation_index) lane: u32,
                @builtin(num_workgroups) grid: vec3u) {
    let task = group.x + group.y * grid.x;
    let single = (p.draw.w & 32u) != 0u;
    let slot = select(task, task * 64u + lane, single);
    if !single && task >= p.draw.y { return; }
    if single {
        if slot < p.draw.y {
            init_command(slot);
            _ = visit(0u, slot, instances[p.draw.x + slot].world, 1.);
            if capture_stats() { atomicAdd(&totals[5], 1u); }
        }
        return;
    }
    let m = instances[p.draw.x + slot].world;
    let scale = max(length(m[0].xyz), max(length(m[1].xyz), length(m[2].xyz)));
    var visits = 0u;
    if lane == 0u {
        init_command(slot);
        let child = visit(0u, slot, m, scale);
        visits = 1u;
        if child != 0u {
            frontier[2] = child;
            frontier[3] = right_child(child);
        }
    }
    if workgroupUniformLoad(&frontier[2]) == 0u {
        if lane == 0u && capture_stats() { atomicAdd(&totals[5], 1u); }
        return;
    }
    for (var base = 2u; base < 64u; base *= 2u) {
        if lane < base {
            let index = base + lane;
            let id = frontier[index];
            if id != 0u {
                visits++;
                let child = visit(id, slot, m, scale);
                if child != 0u {
                    frontier[index * 2u] = child;
                    frontier[index * 2u + 1u] = right_child(child);
                }
            }
        }
        workgroupBarrier();
    }
    let root = frontier[64u + lane];
    var id = root & ~WHOLE_PAGE;
    var inherited = root & WHOLE_PAGE;
    while id != 0u {
        visits++;
        let child = visit(id | inherited, slot, m, scale);
        if child != 0u {
            id = child & ~WHOLE_PAGE;
            inherited = child & WHOLE_PAGE;
            continue;
        }
        loop {
            if id == (root & ~WHOLE_PAGE) { id = 0u; break; }
            let parent = tree[node(id) + 7u];
            if tree[node(parent) + 10u] == id {
                id = tree[node(id) + 11u];
                break;
            }
            id = parent;
            // 跨过父边界时退回子树入口的保守分类。
            inherited = root & WHOLE_PAGE;
        }
    }
    if visits != 0u && capture_stats() { atomicAdd(&totals[5], visits); }
}

// 每 64 个实例共用一个连续区间。按槽号确定性分配，不会因线程先后而在两帧间切换回退对象。
// 索引流前缀保留一份完整原始网格，超额时整实例复用它，禁止截断半个网格。
var<workgroup> offsets: array<u32, 64>;

@compute @workgroup_size(64)
fn reserve_indices(@builtin(workgroup_id) group: vec3u, @builtin(local_invocation_index) lane: u32) {
    let base = group.x * 64u;
    let count = min(64u, p.draw.y - base);
    let slot = base + lane;
    if lane < count { offsets[lane] = atomicLoad(&commands[slot].count); }
    workgroupBarrier();
    if lane == 0u {
        var cursor = p.draw.z + base * p.shared_indices;
        var available = count * p.shared_indices;
        for (var i = 0u; i < count; i++) {
            let len = offsets[i];
            if len <= available {
                offsets[i] = cursor;
                cursor += len;
                available -= len;
            } else {
                offsets[i] = 0u;
            }
        }
    }
    workgroupBarrier();
    if lane < count {
        let fallback = offsets[lane] == 0u;
        commands[slot].first = offsets[lane];
        atomicStore(&commands[slot].count, select(0u, p.draw.z, fallback));
        if fallback && capture_stats() {
            atomicAdd(&totals[2], p.draw.z / 3u);
            atomicAdd(&totals[4], 1u);
        }
    }
}

// 每个工作组消费一页。整页只广播一次源、目标和长度；池满回退时不读取簇。
// 局部可见页每 64 个簇并行分类，压紧后一次性预留连续输出。
var<workgroup> page_job: vec4u;
var<workgroup> lengths: array<u32, 64>;
var<workgroup> page_start: u32;

fn reserve_span(slot: u32, count: u32, len: u32) -> u32 {
    if capture_stats() {
        atomicAdd(&totals[1], count);
        atomicAdd(&totals[2], len / 3u);
    }
    return commands[slot].first + atomicAdd(&commands[slot].count, len);
}

fn page_span(index: u32) -> vec4u {
    if p.grid != 0u && index >= atomicLoad(&work.count) { return vec4u(0u); }
    let job = work.jobs[index];
    let slot = job.y;
    if p.shared_indices != 0u && commands[slot].first == 0u { return vec4u(0u); }
    let id = job.x & ~WHOLE_PAGE;
    let n = node(id);
    let first = tree[n + 8u];
    let count = tree[n + 9u];
    if (job.x & WHOLE_PAGE) == 0u { return vec4u(first, slot, count, id); }
    let start = tree[cluster(first) + 3u];
    let last = cluster(first + count - 1u);
    let len = tree[last + 3u] + tree[last + 7u] - start;
    return vec4u(tree[2] + start, reserve_span(slot, count, len), len, INVALID);
}

fn copy_span(src: u32, dst: u32, len: u32, lane: u32) {
    for (var t = lane; t < len; t += 64u) {
        indices[dst + t] = tree[src + t] & ~REPEATED_VERTEX;
    }
}

@compute @workgroup_size(64)
fn emit(@builtin(workgroup_id) group: vec3u, @builtin(local_invocation_index) lane: u32) {
    if lane == 0u { page_job = page_span(group.x + p.grid * group.y); }
    let job = workgroupUniformLoad(&page_job);
    if job.z == 0u { return; }
    if job.w == INVALID {
        copy_span(job.x, job.y, job.z, lane);
        return;
    }
    let m = instances[p.draw.x + job.y].world;
    let d = displacement(job.y, job.w);
    for (var base = 0u; base < job.z; base += 64u) {
        let count = min(job.z - base, 64u);
        if lane < count {
            let c = cluster(job.x + base + lane);
            lengths[lane] = select(0u, tree[c + 7u], classify(bounds(c, m, d)) != OUTSIDE);
        }
        workgroupBarrier();
        if lane == 0u {
            var len = 0u;
            var visible = 0u;
            for (var i = 0u; i < count; i++) {
                len += lengths[i];
                visible += u32(lengths[i] != 0u);
            }
            page_start = 0u;
            if len != 0u { page_start = reserve_span(job.y, visible, len); }
        }
        var dst = workgroupUniformLoad(&page_start);
        for (var i = 0u; i < count; i++) {
            let len = lengths[i];
            if len != 0u {
                let src = tree[2] + tree[cluster(job.x + base + i) + 3u];
                copy_span(src, dst, len, lane);
                dst += len;
            }
        }
        workgroupBarrier();
    }
}
