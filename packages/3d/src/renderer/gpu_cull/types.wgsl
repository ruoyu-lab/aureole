// 页首地址对齐到 128，最低位用作主通道整页提交标志。
const DENSE_PAGE = 1u;

struct CullUniform {
    planes: array<vec4<f32>, 6>,
    view: mat4x4<f32>,
    proj: mat4x4<f32>,
    camera_pos_near: vec4<f32>,
    counts: vec4<u32>,     // x=instance_count, y=group_count, z=plane_count, w=is_ortho
    hiz_params: vec4<u32>, // x=hiz_w, y=hiz_h, z=mip_count, w=flags (bit0=occ_on, bit1=hiz_valid)
};

struct SrcInstance {
    m0: vec4<f32>,
    m1: vec4<f32>,
    m2: vec4<f32>,
    m3: vec4<f32>,
    color: vec4<f32>,
    inst_info: vec4<u32>, // x=skin(0), y=id, z=inst_idx+1, w=flags
    sphere: vec4<f32>,    // xyz=world_center, w=radius
    group_lod: vec4<u32>, // x=main_group, y=shadow_group, z=lod_min_bits, w=lod_max_bits
};
