//! 路径追踪动画网格计算着色器变形：
//!
//! 每帧在路径追踪与硬件加速结构更新之前，对所有带骨骼蒙皮或非零变形目标权重的节点，
//! 在 GPU 计算着色器中先混合 Morph Targets、再按骨骼矩阵调色板（与光栅 `vs_skinned` 完全一致的
//! `mat4` 线性混合与 `cofactor_mat3` 法线变换）算出变形后的顶点，直接写进 [`GeometryPool`] 中
//! 该节点专用的顶点段，硬件 BLAS 更新与软件退化求交共用同一份变形结果。

use std::collections::HashMap;
use std::num::NonZeroU64;

use aureole::gpu::wgpu;

use crate::geometry::MeshData;
use crate::math::Mat4;
use crate::raytrace::geometry_pool::{GeometryPool, POOL_VERTEX_STRIDE};
use crate::renderer::frame::FrameData;
use crate::renderer::{GpuMaterial, create_buffer_init, custom_deform_shader_source};
use crate::scene::{MaterialId, MeshId, ShaderId};

const DEFORM_PARAMS_SIZE: u64 = 112;
const GPU_SKIN_VERTEX_STRIDE: u64 = 32;
const GPU_MORPH_DELTA_STRIDE: u64 = 32;

const DEFORM_WGSL: &str = r#"
struct DeformParams {
    base_vertex_offset: u32,
    dst_vertex_offset: u32,
    vertex_count: u32,
    morph_target_count: u32,
    skin_offset: u32,
    skin_count: u32,
    morph_weight_offset: u32,
    // bit 0 = 启用变形目标, bit 1 = 启用骨骼蒙皮, bit 2 = 有自定义顶点数据缓冲
    flags: u32,
    time: f32,
    instance_index: u32,
    _pad0: u32,
    _pad1: u32,
    mat_params: array<vec4<f32>, 4>,
};

struct GpuSkinVertex {
    joints: vec4<u32>,
    weights: vec4<f32>,
};

struct GpuMorphDelta {
    pos_delta: vec4<f32>,
    norm_delta: vec4<f32>,
};

@group(0) @binding(0) var<uniform> params: DeformParams;
@group(0) @binding(1) var<storage, read_write> pool_vertices: array<PoolVertex>;
@group(0) @binding(2) var<storage, read> skin_matrices: array<mat4x4<f32>>;
@group(0) @binding(3) var<storage, read> morph_weights: array<f32>;

@group(1) @binding(0) var<storage, read> skin_verts: array<GpuSkinVertex>;
@group(1) @binding(1) var<storage, read> morph_deltas: array<GpuMorphDelta>;
@group(1) @binding(2) var<storage, read> custom_verts: array<vec4<f32>>;

fn cofactor_mat3(m: mat3x3<f32>) -> mat3x3<f32> {
    let c0 = cross(m[1], m[2]);
    let c1 = cross(m[2], m[0]);
    let c2 = cross(m[0], m[1]);
    return mat3x3<f32>(c0, c1, c2);
}

@compute @workgroup_size(64, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let vi = gid.x;
    if (vi >= params.vertex_count) {
        return;
    }

    let base = pool_vertices[params.base_vertex_offset + vi];
    var pos = base.position;
    var nrm = pool_normal(base);
    var tan = pool_tangent(base);

    // 1. 变形目标混合（先位置与法线增量叠加，再归一化法线；与光栅 evaluate_morph_vertex_bytes 一致）
    if ((params.flags & 1u) != 0u) {
        for (var t = 0u; t < params.morph_target_count; t = t + 1u) {
            let w = morph_weights[params.morph_weight_offset + t];
            if (abs(w) > 1e-5) {
                let d = morph_deltas[t * params.vertex_count + vi];
                pos += d.pos_delta.xyz * w;
                nrm += d.norm_delta.xyz * w;
            }
        }
        let nl2 = dot(nrm, nrm);
        if (nl2 > 1e-8) {
            nrm = nrm * inverseSqrt(nl2);
        }
    }

    // 2. 骨骼蒙皮线性混合（与光栅 vs_skinned / eval_skin_matrix 完全一致）
    if ((params.flags & 2u) != 0u && params.skin_count > 0u) {
        let sv = skin_verts[vi];
        let max_j = params.skin_count - 1u;
        let m0 = skin_matrices[params.skin_offset + min(sv.joints.x, max_j)];
        let m1 = skin_matrices[params.skin_offset + min(sv.joints.y, max_j)];
        let m2 = skin_matrices[params.skin_offset + min(sv.joints.z, max_j)];
        let m3 = skin_matrices[params.skin_offset + min(sv.joints.w, max_j)];
        let w = sv.weights;
        let skin = mat4x4<f32>(
            m0[0] * w.x + m1[0] * w.y + m2[0] * w.z + m3[0] * w.w,
            m0[1] * w.x + m1[1] * w.y + m2[1] * w.z + m3[1] * w.w,
            m0[2] * w.x + m1[2] * w.y + m2[2] * w.z + m3[2] * w.w,
            m0[3] * w.x + m1[3] * w.y + m2[3] * w.z + m3[3] * w.w,
        );
        pos = (skin * vec4<f32>(pos, 1.0)).xyz;
        let s3 = mat3x3<f32>(skin[0].xyz, skin[1].xyz, skin[2].xyz);
        let nm = cofactor_mat3(s3);
        let sn = nm * nrm;
        let snl2 = dot(sn, sn);
        if (snl2 > 1e-10) {
            nrm = sn * inverseSqrt(snl2);
        }
        let st = s3 * tan.xyz;
        let stl2 = dot(st, st);
        if (stl2 > 1e-10) {
            tan = vec4<f32>(st * inverseSqrt(stl2), tan.w);
        }
    }

    pool_vertices[params.dst_vertex_offset + vi] = pool_vertex(pos,nrm,tan,base.uv,base.color);
}
"#;

struct DeformDispatch {
    mesh_id: MeshId,
    dyn_offset: u32,
    vertex_count: u32,
    custom_key: Option<(ShaderId, u64)>,
}

struct MeshDeformAssets {
    version: u64,
    write_seq: u64,
    _skin_buf: Option<wgpu::Buffer>,
    _morph_buf: Option<wgpu::Buffer>,
    _custom_buf: Option<wgpu::Buffer>,
    has_custom: bool,
    bind_group: wgpu::BindGroup,
}

/// 路径追踪骨骼蒙皮、变形目标与自定义 `vertex(input, v)` 计算通道
pub(crate) struct DeformPass {
    frame_bgl: wgpu::BindGroupLayout,
    mesh_bgl: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    pipeline: wgpu::ComputePipeline,
    /// 自定义 `vertex(input, v)` 计算管线缓存，键为 `(ShaderId, version)`
    custom_pipelines: HashMap<(ShaderId, u64), wgpu::ComputePipeline>,
    param_align: u64,
    params_buf: wgpu::Buffer,
    params_capacity: u64,
    skin_buf: wgpu::Buffer,
    skin_capacity: u64,
    morph_weights_buf: wgpu::Buffer,
    morph_weights_capacity: u64,
    dummy_buf: wgpu::Buffer,
    mesh_assets: HashMap<MeshId, MeshDeformAssets>,
    frame_bg: Option<wgpu::BindGroup>,
    last_pool_gen: u64,
    last_scene_rev: u64,
    last_time_bits: u32,
}

impl DeformPass {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let param_align = u64::from(device.limits().min_uniform_buffer_offset_alignment).max(DEFORM_PARAMS_SIZE);

        let frame_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.pt_deform_frame_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: NonZeroU64::new(DEFORM_PARAMS_SIZE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(POOL_VERTEX_STRIDE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(4),
                    },
                    count: None,
                },
            ],
        });

        let mesh_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.pt_deform_mesh_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(GPU_SKIN_VERTEX_STRIDE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(GPU_MORPH_DELTA_STRIDE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(16),
                    },
                    count: None,
                },
            ],
        });

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.pt_deform_shader"),
            source: wgpu::ShaderSource::Wgsl([crate::geometry::GEOMETRY_VERTEX_WGSL, DEFORM_WGSL].concat().into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.pt_deform_layout"),
            bind_group_layouts: &[Some(&frame_bgl), Some(&mesh_bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("scene3d.pt_deform_pipeline"),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some("main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        let params_capacity = param_align * 4;
        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.pt_deform_params"),
            size: params_capacity,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut id_mat = Vec::with_capacity(64);
        Mat4::IDENTITY.write_bytes(&mut id_mat);
        let skin_buf = create_buffer_init(
            device,
            queue,
            "scene3d.pt_deform_skins",
            &id_mat,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let morph_weights_buf = create_buffer_init(
            device,
            queue,
            "scene3d.pt_deform_morph_weights",
            &[0u8; 16],
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let dummy_buf = create_buffer_init(
            device,
            queue,
            "scene3d.pt_deform_dummy",
            &[0u8; 32],
            wgpu::BufferUsages::STORAGE,
        );

        Self {
            frame_bgl,
            mesh_bgl,
            pipeline_layout,
            pipeline,
            custom_pipelines: HashMap::new(),
            param_align,
            params_buf,
            params_capacity,
            skin_buf,
            skin_capacity: 64,
            morph_weights_buf,
            morph_weights_capacity: 16,
            dummy_buf,
            mesh_assets: HashMap::new(),
            frame_bg: None,
            last_pool_gen: u64::MAX,
            last_scene_rev: u64::MAX,
            last_time_bits: u32::MAX,
        }
    }

    /// 对当前帧全部动画与自定义顶点节点编码一次计算变形通道，将结果写入 `pool.vertex_buf` 各节点专属切片。
    /// 返回本次是否实际执行了顶点变形（为真时硬件路径须更新动画节点 BLAS）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        pool: &GeometryPool,
        frame: &FrameData,
        gpu_materials: &HashMap<MaterialId, GpuMaterial>,
        time: f32,
    ) -> bool {
        self.custom_pipelines.retain(|(id, ver), _| {
            frame.shaders.get(id).is_some_and(|(cur_ver, _, hv)| *cur_ver == *ver && *hv)
        });
        if pool.anim_slices.is_empty() {
            self.mesh_assets.clear();
            self.last_pool_gen = pool.generation;
            self.last_scene_rev = frame.revision;
            self.last_time_bits = time.to_bits();
            return false;
        }
        let any_custom_vertex = frame.nodes.iter().any(|n| {
            pool.anim_slices.contains_key(&n.id)
                && gpu_materials
                    .get(&n.mat)
                    .and_then(|m| m.cached.shader)
                    .and_then(|sid| frame.shaders.get(&sid))
                    .is_some_and(|(_, _, hv)| *hv)
        });
        if self.last_pool_gen == pool.generation
            && self.last_scene_rev == frame.revision
            && (!any_custom_vertex || self.last_time_bits == time.to_bits())
        {
            return false;
        }

        // 1. 确保每个被动画节点引用的基础网格都已上传其蒙皮权重与变形目标增量缓冲
        let mut live_meshes = std::collections::HashSet::new();
        for anim in pool.anim_slices.values() {
            live_meshes.insert(anim.mesh_id);
            let Some(&(version, write_seq, ref data)) = frame.mesh_data.get(&anim.mesh_id) else { continue };
            let stale = self.mesh_assets.get(&anim.mesh_id).is_none_or(|a| a.version != version || a.write_seq != write_seq);
            if stale {
                let assets = upload_mesh_deform_assets(device, queue, &self.mesh_bgl, &self.dummy_buf, version, write_seq, data);
                self.mesh_assets.insert(anim.mesh_id, assets);
            }
        }
        self.mesh_assets.retain(|id, _| live_meshes.contains(id));

        // 2. 打包所有动画节点的蒙皮矩阵、变形权重与动态偏移参数
        let mut skin_bytes: Vec<u8> = Vec::new();
        let mut skin_mat_count = 0u32;
        let mut morph_w_bytes: Vec<u8> = Vec::new();
        let mut morph_w_count = 0u32;
        let mut param_bytes: Vec<u8> = Vec::new();
        let mut dispatches: Vec<DeformDispatch> = Vec::new();

        for node in &frame.nodes {
            let Some(&anim) = pool.anim_slices.get(&node.id) else { continue };
            let Some((_, _, data)) = frame.mesh_data.get(&anim.mesh_id) else { continue };
            let Some(mesh_asset) = self.mesh_assets.get(&anim.mesh_id) else { continue };
            if anim.vertex_count == 0 {
                continue;
            }

            let mut flags = 0u32;
            let morph_target_count = data.morph_targets.len() as u32;
            let morph_weight_offset = morph_w_count;
            if let Some((weights, _)) = &node.morph
                && node.mesh == Some(anim.mesh_id)
                && morph_target_count > 0
            {
                flags |= 1;
                for t in 0..morph_target_count as usize {
                    let w = weights.get(t).copied().unwrap_or(0.0);
                    morph_w_bytes.extend_from_slice(&w.to_ne_bytes());
                }
                morph_w_count += morph_target_count;
            }

            let skin_offset = skin_mat_count;
            let skin_count = if data.skin_weights.is_some() && !node.skin_palette.is_empty() {
                flags |= 2;
                for m in &node.skin_palette {
                    m.write_bytes(&mut skin_bytes);
                }
                let n = node.skin_palette.len() as u32;
                skin_mat_count += n;
                n
            } else {
                0
            };
            if mesh_asset.has_custom {
                flags |= 4;
            }

            let mat_params = gpu_materials.get(&node.mat).map_or([[0.0f32; 4]; 4], |m| m.cached.params);
            let custom_key = gpu_materials.get(&node.mat).and_then(|m| m.cached.shader).and_then(|sid| {
                let (ver, src, hv) = frame.shaders.get(&sid)?;
                if !*hv {
                    return None;
                }
                let key = (sid, *ver);
                self.custom_pipelines.entry(key).or_insert_with(|| {
                    let (wgsl, _) = custom_deform_shader_source(src);
                    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("scene3d.pt_deform_custom_vertex_shader"),
                        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
                    });
                    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                        label: Some("scene3d.pt_deform_custom_vertex_pipeline"),
                        layout: Some(&self.pipeline_layout),
                        module: &module,
                        entry_point: Some("main"),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        cache: None,
                    })
                });
                Some(key)
            });

            let dyn_offset = (dispatches.len() as u64 * self.param_align) as u32;
            let start = param_bytes.len();
            for u in [
                anim.base_vertex_offset,
                anim.dst_vertex_offset,
                anim.vertex_count,
                morph_target_count,
                skin_offset,
                skin_count,
                morph_weight_offset,
                flags,
            ] {
                param_bytes.extend_from_slice(&u.to_ne_bytes());
            }
            param_bytes.extend_from_slice(&time.to_ne_bytes());
            for u in [0u32, 0u32, 0u32] {
                param_bytes.extend_from_slice(&u.to_ne_bytes());
            }
            for row in mat_params {
                for f in row {
                    param_bytes.extend_from_slice(&f.to_ne_bytes());
                }
            }
            param_bytes.resize(start + self.param_align as usize, 0);
            dispatches.push(DeformDispatch {
                mesh_id: anim.mesh_id,
                dyn_offset,
                vertex_count: anim.vertex_count,
                custom_key,
            });
        }

        if dispatches.is_empty() {
            self.last_pool_gen = pool.generation;
            self.last_scene_rev = frame.revision;
            self.last_time_bits = time.to_bits();
            return false;
        }

        if skin_bytes.is_empty() {
            Mat4::IDENTITY.write_bytes(&mut skin_bytes);
        }
        if morph_w_bytes.is_empty() {
            morph_w_bytes.resize(16, 0);
        }

        let mut rebind = self.last_pool_gen != pool.generation || self.frame_bg.is_none();

        let params_needed = param_bytes.len() as u64;
        if params_needed > self.params_capacity {
            let next_cap = params_needed.next_power_of_two().max(self.param_align * 8);
            self.params_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.pt_deform_params"),
                size: next_cap,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.params_capacity = next_cap;
            rebind = true;
        }
        queue.write_buffer(&self.params_buf, 0, &param_bytes);

        let skin_needed = skin_bytes.len() as u64;
        if skin_needed > self.skin_capacity {
            let next_cap = skin_needed.next_power_of_two().max(4096);
            self.skin_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.pt_deform_skins"),
                size: next_cap,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.skin_capacity = next_cap;
            rebind = true;
        }
        queue.write_buffer(&self.skin_buf, 0, &skin_bytes);

        let morph_needed = morph_w_bytes.len() as u64;
        if morph_needed > self.morph_weights_capacity {
            let next_cap = morph_needed.next_power_of_two().max(256);
            self.morph_weights_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.pt_deform_morph_weights"),
                size: next_cap,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.morph_weights_capacity = next_cap;
            rebind = true;
        }
        queue.write_buffer(&self.morph_weights_buf, 0, &morph_w_bytes);

        if rebind {
            self.frame_bg = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene3d.pt_deform_frame_bg"),
                layout: &self.frame_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &self.params_buf,
                            offset: 0,
                            size: NonZeroU64::new(DEFORM_PARAMS_SIZE),
                        }),
                    },
                    wgpu::BindGroupEntry { binding: 1, resource: pool.vertex_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: self.skin_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: self.morph_weights_buf.as_entire_binding() },
                ],
            }));
        }

        // 3. 在单个计算通道内派发全部动画与自定义顶点节点的变形
        if let Some(frame_bg) = &self.frame_bg {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("scene3d.pt_deform_pass"),
                timestamp_writes: None,
            });
            for d in &dispatches {
                if let Some(assets) = self.mesh_assets.get(&d.mesh_id) {
                    let pipe = d
                        .custom_key
                        .and_then(|k| self.custom_pipelines.get(&k))
                        .unwrap_or(&self.pipeline);
                    pass.set_pipeline(pipe);
                    pass.set_bind_group(0, frame_bg, &[d.dyn_offset]);
                    pass.set_bind_group(1, &assets.bind_group, &[]);
                    pass.dispatch_workgroups(d.vertex_count.div_ceil(64), 1, 1);
                }
            }
        }

        self.last_pool_gen = pool.generation;
        self.last_scene_rev = frame.revision;
        self.last_time_bits = time.to_bits();
        true
    }
}

fn upload_mesh_deform_assets(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mesh_bgl: &wgpu::BindGroupLayout,
    dummy_buf: &wgpu::Buffer,
    version: u64,
    write_seq: u64,
    data: &MeshData,
) -> MeshDeformAssets {
    let skin_buf = data.skin_weights.as_ref().filter(|sw| !sw.is_empty()).map(|sw| {
        let mut bytes = Vec::with_capacity(sw.len() * GPU_SKIN_VERTEX_STRIDE as usize);
        for sv in sw {
            for j in sv.joints {
                bytes.extend_from_slice(&u32::from(j).to_ne_bytes());
            }
            for w in sv.weights {
                bytes.extend_from_slice(&w.to_ne_bytes());
            }
        }
        create_buffer_init(device, queue, "scene3d.pt_deform_mesh_skin", &bytes, wgpu::BufferUsages::STORAGE)
    });

    let morph_buf = (!data.morph_targets.is_empty() && !data.vertices.is_empty()).then(|| {
        let v_count = data.vertices.len();
        let mut bytes = Vec::with_capacity(data.morph_targets.len() * v_count * GPU_MORPH_DELTA_STRIDE as usize);
        for target in &data.morph_targets {
            for vi in 0..v_count {
                let dp = target.position_deltas.get(vi).copied().unwrap_or([0.0; 3]);
                let dn = target.normal_deltas.as_ref().and_then(|l| l.get(vi).copied()).unwrap_or([0.0; 3]);
                for f in [dp[0], dp[1], dp[2], 0.0, dn[0], dn[1], dn[2], 0.0] {
                    bytes.extend_from_slice(&f.to_ne_bytes());
                }
            }
        }
        create_buffer_init(device, queue, "scene3d.pt_deform_mesh_morph", &bytes, wgpu::BufferUsages::STORAGE)
    });

    let custom_buf = data.custom_bytes().filter(|b| !b.is_empty()).map(|bytes| {
        create_buffer_init(device, queue, "scene3d.pt_deform_mesh_custom", &bytes, wgpu::BufferUsages::STORAGE)
    });
    let has_custom = custom_buf.is_some();

    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene3d.pt_deform_mesh_bg"),
        layout: mesh_bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: skin_buf.as_ref().unwrap_or(dummy_buf).as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: morph_buf.as_ref().unwrap_or(dummy_buf).as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: custom_buf.as_ref().unwrap_or(dummy_buf).as_entire_binding() },
        ],
    });

    MeshDeformAssets { version, write_seq, _skin_buf: skin_buf, _morph_buf: morph_buf, _custom_buf: custom_buf, has_custom, bind_group }
}
