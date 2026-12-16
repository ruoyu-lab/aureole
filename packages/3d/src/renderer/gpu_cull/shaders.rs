//! GPU 剔除与保守层级深度（Hi-Z）金字塔构建的 WGSL 计算着色器。

pub(super) const HIZ_MIP0_1X_WGSL: &str = r#"
struct Dims {
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
};

@group(0) @binding(0) var src_depth_1x: texture_depth_2d;
@group(0) @binding(1) var dst_mip: texture_storage_2d<r32float, write>;
@group(0) @binding(2) var<uniform> dims: Dims;

@compute @workgroup_size(8, 8, 1)
fn build_mip0_1x(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= dims.dst_w || gid.y >= dims.dst_h) {
        return;
    }
    let d = textureLoad(src_depth_1x, vec2<i32>(i32(gid.x), i32(gid.y)), 0);
    textureStore(dst_mip, vec2<i32>(i32(gid.x), i32(gid.y)), vec4<f32>(d, 0.0, 0.0, 1.0));
}
"#;

pub(super) const HIZ_MIP0_4X_WGSL: &str = r#"
struct Dims {
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
};

@group(0) @binding(0) var src_depth_4x: texture_depth_multisampled_2d;
@group(0) @binding(1) var dst_mip: texture_storage_2d<r32float, write>;
@group(0) @binding(2) var<uniform> dims: Dims;

@compute @workgroup_size(8, 8, 1)
fn build_mip0_4x(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= dims.dst_w || gid.y >= dims.dst_h) {
        return;
    }
    let coord = vec2<i32>(i32(gid.x), i32(gid.y));
    let d0 = textureLoad(src_depth_4x, coord, 0);
    let d1 = textureLoad(src_depth_4x, coord, 1);
    let d2 = textureLoad(src_depth_4x, coord, 2);
    let d3 = textureLoad(src_depth_4x, coord, 3);
    // Reversed-Z：取四个子采样中最小深度（最远表面），保证保守零误剔
    let min_d = min(min(d0, d1), min(d2, d3));
    textureStore(dst_mip, coord, vec4<f32>(min_d, 0.0, 0.0, 1.0));
}
"#;

pub(super) const HIZ_DOWN_WGSL: &str = r#"
struct Dims {
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
};

@group(0) @binding(0) var src_mip: texture_2d<f32>;
@group(0) @binding(1) var dst_mip: texture_storage_2d<r32float, write>;
@group(0) @binding(2) var<uniform> dims: Dims;

@compute @workgroup_size(8, 8, 1)
fn downsample(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= dims.dst_w || gid.y >= dims.dst_h) {
        return;
    }
    let x0 = gid.x * 2u;
    let x1 = select(min(x0 + 1u, dims.src_w - 1u), dims.src_w - 1u, gid.x + 1u == dims.dst_w);
    let y0 = gid.y * 2u;
    let y1 = select(min(y0 + 1u, dims.src_h - 1u), dims.src_h - 1u, gid.y + 1u == dims.dst_h);
    var min_d: f32 = 1.0;
    for (var y = y0; y <= y1; y = y + 1u) {
        for (var x = x0; x <= x1; x = x + 1u) {
            min_d = min(min_d, textureLoad(src_mip, vec2<i32>(i32(x), i32(y)), 0).x);
        }
    }
    textureStore(dst_mip, vec2<i32>(i32(gid.x), i32(gid.y)), vec4<f32>(min_d, 0.0, 0.0, 1.0));
}
"#;

pub(super) const GPU_CULL_WGSL: &str = concat!(include_str!("types.wgsl"), r#"
struct CompactedInstance {
    m0: vec4<f32>,
    m1: vec4<f32>,
    m2: vec4<f32>,
    m3: vec4<f32>,
    color: vec4<f32>,
    inst_info: vec4<u32>,
};

struct GroupMeta {
    index_count: u32,
    output_base: u32,
    tri_count: u32,
    first_instance: u32,
};

struct IndirectArgs {
    index_count: u32,
    instance_count: atomic<u32>,
    first_index: u32,
    base_vertex: i32,
    first_instance: u32,
};

@group(0) @binding(0) var<uniform> u: CullUniform;
@group(0) @binding(1) var<storage, read> src_instances: array<SrcInstance>;
@group(0) @binding(2) var<storage, read> groups: array<GroupMeta>;
@group(0) @binding(3) var<storage, read_write> visibility: array<u32>;
@group(0) @binding(4) var<storage, read_write> drawn_p1: array<u32>;
@group(0) @binding(5) var<storage, read_write> indirect_args: array<IndirectArgs>;
@group(0) @binding(6) var<storage, read_write> compacted: array<CompactedInstance>;
@group(0) @binding(7) var<storage, read_write> stats: array<atomic<u32>, 8>;
@group(0) @binding(8) var hiz_tex: texture_2d<f32>;
@group(0) @binding(9) var<storage, read> work: array<u32>;

fn source_index(id: u32) -> u32 {
    if (arrayLength(&work) == 1u) { return id; }
    return (work[id / 128u] & ~DENSE_PAGE) + id % 128u;
}

@compute @workgroup_size(64, 1, 1)
fn reset_indirect(@builtin(global_invocation_id) gid: vec3<u32>) {
    let g = gid.x;
    if (g >= u.counts.y) {
        return;
    }
    let gmeta = groups[g];
    indirect_args[g].index_count = gmeta.index_count;
    atomicStore(&indirect_args[g].instance_count, 0u);
    indirect_args[g].first_index = 0u;
    indirect_args[g].base_vertex = 0;
    indirect_args[g].first_instance = gmeta.first_instance;
}

fn passes_frustum(center: vec3<f32>, radius: f32) -> bool {
    let n = u.counts.z;
    for (var i = 0u; i < n; i = i + 1u) {
        let p = u.planes[i];
        if (dot(p.xyz, center) + p.w < -radius) {
            return false;
        }
    }
    return true;
}

fn is_occluded_hiz(center: vec3<f32>, radius: f32) -> bool {
    let occ_on = (u.hiz_params.w & 1u) != 0u;
    let hiz_valid = (u.hiz_params.w & 2u) != 0u;
    if (!occ_on || !hiz_valid) {
        return false;
    }
    let hiz_w = u.hiz_params.x;
    let hiz_h = u.hiz_params.y;
    let mip_count = u.hiz_params.z;
    if (hiz_w == 0u || hiz_h == 0u || mip_count == 0u) {
        return false;
    }

    let c = (u.view * vec4<f32>(center, 1.0)).xyz;
    let cam_near = u.camera_pos_near.w;
    var ndc_min_x: f32;
    var ndc_max_x: f32;
    var ndc_min_y: f32;
    var ndc_max_y: f32;
    var nearest_z: f32;

    if (u.counts.w == 0u) {
        // 透视 Reversed-Z 无限远投影：前方为 -z
        let cz = -c.z;
        if (cz - radius <= cam_near * 1.05) {
            return false;
        }
        nearest_z = cam_near / (cz - radius);

        let d_xz2 = c.x * c.x + cz * cz;
        let d_yz2 = c.y * c.y + cz * cz;
        let r2 = radius * radius;
        if (d_xz2 <= r2 || d_yz2 <= r2) {
            return false;
        }
        let tx = sqrt(d_xz2 - r2);
        let vx_min = c.x * tx - radius * cz;
        let vz_min = cz * tx + radius * c.x;
        let vx_max = c.x * tx + radius * cz;
        let vz_max = cz * tx - radius * c.x;
        ndc_min_x = select(-1.0, (vx_min / vz_min) * u.proj[0][0], vz_min > 1e-6);
        ndc_max_x = select(1.0, (vx_max / vz_max) * u.proj[0][0], vz_max > 1e-6);

        let ty = sqrt(d_yz2 - r2);
        let vy_min = c.y * ty - radius * cz;
        let vz_ymin = cz * ty + radius * c.y;
        let vy_max = c.y * ty + radius * cz;
        let vz_ymax = cz * ty - radius * c.y;
        ndc_min_y = select(-1.0, (vy_min / vz_ymin) * u.proj[1][1], vz_ymin > 1e-6);
        ndc_max_y = select(1.0, (vy_max / vz_ymax) * u.proj[1][1], vz_ymax > 1e-6);
    } else {
        // 正交 Reversed-Z 投影
        ndc_min_x = (c.x - radius) * u.proj[0][0] + u.proj[3][0];
        ndc_max_x = (c.x + radius) * u.proj[0][0] + u.proj[3][0];
        ndc_min_y = (c.y - radius) * u.proj[1][1] + u.proj[3][1];
        ndc_max_y = (c.y + radius) * u.proj[1][1] + u.proj[3][1];
        nearest_z = (c.z + radius) * u.proj[2][2] + u.proj[3][2];
        if (nearest_z >= 0.9999) {
            return false;
        }
    }

    if (ndc_max_x < -1.0 || ndc_min_x > 1.0 || ndc_max_y < -1.0 || ndc_min_y > 1.0) {
        return false;
    }

    let fw = f32(hiz_w);
    let fh = f32(hiz_h);
    let px0 = u32(clamp(floor((ndc_min_x * 0.5 + 0.5) * fw) - 1.0, 0.0, fw - 1.0));
    let px1 = u32(clamp(ceil((ndc_max_x * 0.5 + 0.5) * fw) + 1.0, 0.0, fw - 1.0));
    let py0 = u32(clamp(floor((0.5 - ndc_max_y * 0.5) * fh) - 1.0, 0.0, fh - 1.0));
    let py1 = u32(clamp(ceil((0.5 - ndc_min_y * 0.5) * fh) + 1.0, 0.0, fh - 1.0));

    var tx0 = px0;
    var tx1 = px1;
    var ty0 = py0;
    var ty1 = py1;
    var lw = hiz_w;
    var lh = hiz_h;
    var level = 0u;
    loop {
        if ((tx1 - tx0 <= 2u && ty1 - ty0 <= 2u) || level + 1u >= mip_count) {
            break;
        }
        lw = max(lw >> 1u, 1u);
        lh = max(lh >> 1u, 1u);
        tx0 = min(tx0 >> 1u, lw - 1u);
        tx1 = min(tx1 >> 1u, lw - 1u);
        ty0 = min(ty0 >> 1u, lh - 1u);
        ty1 = min(ty1 >> 1u, lh - 1u);
        level = level + 1u;
    }

    var hiz_min_z: f32 = 1.0;
    for (var y = ty0; y <= ty1; y = y + 1u) {
        for (var x = tx0; x <= tx1; x = x + 1u) {
            hiz_min_z = min(hiz_min_z, textureLoad(hiz_tex, vec2<i32>(i32(x), i32(y)), i32(level)).x);
        }
    }
    return nearest_z < hiz_min_z - 1e-5;
}

fn write_instance(inst: SrcInstance, dst: u32) {
    // 清除给剔除用的 bit1/bit2，留着着色器要的 clippable(bit0)、贴图块编号(bits3..15) 与 outline_tag(bits16..31)
    let clean_flags = inst.inst_info.w & 0xFFFFFFF9u;
    compacted[dst] = CompactedInstance(
        inst.m0,
        inst.m1,
        inst.m2,
        inst.m3,
        inst.color,
        vec4<u32>(inst.inst_info.x, inst.inst_info.y, inst.inst_info.z, clean_flags),
    );
}

fn emit_instance(inst: SrcInstance, group_id: u32, count_stats: bool) {
    let slot = atomicAdd(&indirect_args[group_id].instance_count, 1u);
    let gmeta = groups[group_id];
    let dst = gmeta.output_base + slot;
    write_instance(inst, dst);
    if (count_stats) {
        atomicAdd(&stats[0], 1u);
        atomicAdd(&stats[1], gmeta.tri_count);
    }
}

fn passes_lod(center: vec3<f32>, group_lod: vec4<u32>) -> bool {
    let lod_min = bitcast<f32>(group_lod.z);
    let lod_max = bitcast<f32>(group_lod.w);
    if (lod_min <= 0.0 && lod_max > 1e20) {
        return true;
    }
    let dist = length(center - u.camera_pos_near.xyz);
    return dist >= lod_min && dist < lod_max;
}

// 每个工作组对应一个源页。遮挡测试仍逐槽执行，只有整页通过才使用连续输出。
// 工作组变量由 WGSL 在每个工作组启动前清零，只有未通过的槽需要写标志。
var<workgroup> page_partial: atomic<u32>;
var<workgroup> page_dst: u32;

@compute @workgroup_size(128)
fn cull_pass1(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let idx = source_index(gid.x);
    let occ_on = (u.hiz_params.w & 1u) != 0u;
    let hiz_valid = (u.hiz_params.w & 2u) != 0u;
    if (arrayLength(&work) > 1u) {
        let dense = (work[gid.x / 128u] & DENSE_PAGE) != 0u;
        var visible = true;
        if (occ_on) {
            if (dense && idx < u.counts.x) {
                let sphere = src_instances[idx].sphere;
                visible = !hiz_valid || (visibility[idx] != 0u && !is_occluded_hiz(sphere.xyz, sphere.w));
                drawn_p1[idx] = select(0u, 1u, visible);
                if (!visible) {
                    atomicStore(&page_partial, 1u);
                } else {
                    visibility[idx] = 1u;
                }
            }
            workgroupBarrier();
        }
        if (lane == 0u) {
            page_dst = 0xffffffffu;
            if (dense && atomicLoad(&page_partial) == 0u) {
                let group = src_instances[idx].group_lod.x;
                if (group < u.counts.y) {
                    let n = min(128u, u.counts.x - idx);
                    page_dst = groups[group].output_base + atomicAdd(&indirect_args[group].instance_count, n);
                    atomicAdd(&stats[0], n);
                    atomicAdd(&stats[1], n * groups[group].tri_count);
                    atomicAdd(&stats[7], 1u);
                }
            }
        }
        workgroupBarrier();
        if (dense) {
            if (idx < u.counts.x && visible) {
                let inst = src_instances[idx];
                if (page_dst != 0xffffffffu) {
                    write_instance(inst, page_dst + lane);
                } else if (inst.group_lod.x < u.counts.y) {
                    emit_instance(inst, inst.group_lod.x, true);
                }
            }
            return;
        }
    }
    if (idx >= u.counts.x) {
        return;
    }
    let inst = src_instances[idx];
    let group_id = inst.group_lod.x;
    if (group_id >= u.counts.y || inst.sphere.w < 0.0) {
        drawn_p1[idx] = 0u;
        return;
    }
    // 开启两遍遮挡剔除且上一帧 Hi-Z 有效时，Pass 1 只画上一帧可见的物体，其余交由 Pass 2 测新深度
    if (occ_on && hiz_valid && visibility[idx] == 0u) {
        drawn_p1[idx] = 0u;
        return;
    }
    if (!passes_lod(inst.sphere.xyz, inst.group_lod)) {
        drawn_p1[idx] = 0u;
        visibility[idx] = 0u;
        return;
    }
    let frustum_cull = (inst.inst_info.w & 2u) != 0u;
    if (frustum_cull && !passes_frustum(inst.sphere.xyz, inst.sphere.w)) {
        drawn_p1[idx] = 0u;
        visibility[idx] = 0u;
        if (!occ_on) {
            atomicAdd(&stats[2], 1u);
        }
        return;
    }
    if (occ_on && frustum_cull && is_occluded_hiz(inst.sphere.xyz, inst.sphere.w)) {
        // 被上一帧深度挡住：Pass 1 先不画，留给 Pass 2 用本帧新深度金字塔复核
        drawn_p1[idx] = 0u;
        return;
    }
    drawn_p1[idx] = 1u;
    visibility[idx] = 1u;
    emit_instance(inst, group_id, true);
}

@compute @workgroup_size(128)
fn cull_pass2(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = source_index(gid.x);
    if (idx >= u.counts.x) {
        return;
    }
    if (drawn_p1[idx] != 0u) {
        return;
    }
    let inst = src_instances[idx];
    let group_id = inst.group_lod.x;
    if (group_id >= u.counts.y || inst.sphere.w < 0.0) {
        visibility[idx] = 0u;
        return;
    }
    if (!passes_lod(inst.sphere.xyz, inst.group_lod)) {
        visibility[idx] = 0u;
        return;
    }
    let frustum_cull = (inst.inst_info.w & 2u) != 0u;
    if (frustum_cull && !passes_frustum(inst.sphere.xyz, inst.sphere.w)) {
        visibility[idx] = 0u;
        atomicAdd(&stats[2], 1u);
        return;
    }
    if (frustum_cull && is_occluded_hiz(inst.sphere.xyz, inst.sphere.w)) {
        visibility[idx] = 0u;
        atomicAdd(&stats[3], 1u);
        return;
    }
    visibility[idx] = 1u;
    emit_instance(inst, group_id, true);
}

@compute @workgroup_size(128)
fn cull_shadow(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = source_index(gid.x);
    if (idx >= u.counts.x) {
        return;
    }
    let inst = src_instances[idx];
    let sgroup = inst.group_lod.y;
    if (sgroup >= u.counts.y || inst.sphere.w < 0.0) {
        return;
    }
    if ((inst.inst_info.w & 4u) == 0u) {
        return;
    }
    if (!passes_frustum(inst.sphere.xyz, inst.sphere.w)) {
        return;
    }
    emit_instance(inst, sgroup, false);
}
"#);
