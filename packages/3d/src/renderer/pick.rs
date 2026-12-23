//! 按需 GPU 整数 ID 缓冲像素/框选拾取通道（`Rg32Uint` + Reversed-Z 深度）：
//! - 仅在 [`crate::GpuPickQueue`] 收到查询请求的当帧按需执行，常规渲染帧零显存分配与零额外绘制开销；
//! - 原生复用主场景的实例化缓冲与骨骼蒙皮矩阵，对静态网格、海量 GPU 实例化批次与实时蒙皮角色均能像素级精确回读 `(NodeId, instance_index)`。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use aureole::gpu::{GpuFrameContext, wgpu};

use crate::math::Mat4;
use crate::picking::{GpuPickQuery, PendingGpuPick, PickItem};
use crate::renderer::demand::PbrPipelines;
use crate::renderer::shaders::custom_pick_shader_source;
use crate::renderer::shadow::{CLIP_UNIFORM_SIZE, pack_clip_uniform};
use crate::renderer::{DrawBatch, GpuMaterial, GpuMesh, NodeMorphCache, custom_layout, instance_layout, skin_layout, vertex_layout};
use crate::scene::{INSTANCE_BATCH_ID_BIT, InstancesId, MaterialId, MeshId, NodeId, ResolvedClipPlane, ShaderId};

const PICK_UNIFORM_SIZE: u64 = 64 + 16 + CLIP_UNIFORM_SIZE;

type PickCallback = Box<dyn FnOnce(Vec<PickItem>) + Send>;
pub(crate) type CompletedGpuPick = (u64, Vec<PickItem>, Option<PickCallback>);

const PICK_ID_WGSL: &str = r#"
struct PickUniform {
    view_proj: mat4x4<f32>,
    time_pad: vec4<f32>,
    clip_info: vec4<u32>,
    clip_planes: array<vec4<f32>, 12>,
};

@group(0) @binding(0)
var<uniform> u: PickUniform;

@group(0) @binding(1)
var<storage, read> skin_mats: array<mat4x4<f32>>;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) @interpolate(flat) id_pair: vec2<u32>,
    @location(1) world_pos: vec3<f32>,
    @location(2) @interpolate(flat) clippable: u32,
};

@vertex
fn vs_static(
    @location(0) position: vec3<f32>,
    @location(5) m0: vec4<f32>,
    @location(6) m1: vec4<f32>,
    @location(7) m2: vec4<f32>,
    @location(8) m3: vec4<f32>,
    @location(10) inst_info: vec4<u32>,
) -> VsOut {
    let model = mat4x4<f32>(m0, m1, m2, m3);
    let world_p = model * vec4<f32>(position, 1.0);
    var out: VsOut;
    out.clip = u.view_proj * world_p;
    out.id_pair = vec2<u32>(inst_info.y, inst_info.z);
    out.world_pos = world_p.xyz;
    out.clippable = inst_info.w & 1u;
    return out;
}

@vertex
fn vs_skinned(
    @location(0) position: vec3<f32>,
    @location(5) m0: vec4<f32>,
    @location(6) m1: vec4<f32>,
    @location(7) m2: vec4<f32>,
    @location(8) m3: vec4<f32>,
    @location(10) inst_info: vec4<u32>,
    @location(11) joints: vec4<u32>,
    @location(12) weights: vec4<f32>,
) -> VsOut {
    let model = mat4x4<f32>(m0, m1, m2, m3);
    var p = vec4<f32>(position, 1.0);
    if (inst_info.x > 0u) {
        let base = inst_info.x - 1u;
        let sm = skin_mats[base + joints.x] * weights.x
               + skin_mats[base + joints.y] * weights.y
               + skin_mats[base + joints.z] * weights.z
               + skin_mats[base + joints.w] * weights.w;
        p = sm * p;
    }
    let world_p = model * p;
    var out: VsOut;
    out.clip = u.view_proj * world_p;
    out.id_pair = vec2<u32>(inst_info.y, inst_info.z);
    out.world_pos = world_p.xyz;
    out.clippable = inst_info.w & 1u;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec2<u32> {
    if (in.clippable != 0u) {
        let count = u.clip_info.x;
        for (var i = 0u; i < count; i = i + 1u) {
            let pl = u.clip_planes[i];
            if (dot(pl.xyz, in.world_pos) > pl.w) {
                discard;
            }
        }
    }
    return in.id_pair;
}
"#;

pub(crate) struct GpuPickPass {
    bgl: wgpu::BindGroupLayout,
    uniform_buf: wgpu::Buffer,
    static_cull: wgpu::RenderPipeline,
    static_double: wgpu::RenderPipeline,
    skinned_cull: wgpu::RenderPipeline,
    skinned_double: wgpu::RenderPipeline,
    /// 自定义 `vertex(input, v)` 着色器拾取管线缓存，键为 `(ShaderId, version, skinned, double_sided)`
    custom_pipelines: HashMap<(ShaderId, u64, bool, bool), wgpu::RenderPipeline>,
    /// 路径追踪等未建主通道全零缓冲时的按需占位自定义顶点缓冲
    fallback_zero_custom: Option<wgpu::Buffer>,
    size: [u32; 2],
    targets: Option<(wgpu::Texture, wgpu::TextureView, wgpu::Texture, wgpu::TextureView)>,
}

impl GpuPickPass {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.pick_id_shader"),
            source: wgpu::ShaderSource::Wgsl(PICK_ID_WGSL.into()),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.pick_id_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(PICK_UNIFORM_SIZE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(64),
                    },
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.pick_id_layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.pick_id_uniform"),
            size: PICK_UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let make_pipe = |entry: &str, skinned: bool, double_sided: bool| {
            let buffers_static = [Some(vertex_layout()), Some(instance_layout())];
            let buffers_skinned = [Some(vertex_layout()), Some(instance_layout()), Some(skin_layout())];
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("scene3d.pick_id_pipeline"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    buffers: if skinned { &buffers_skinned } else { &buffers_static },
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rg32Uint,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    cull_mode: if double_sided { None } else { Some(wgpu::Face::Back) },
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count: 1, mask: !0, alpha_to_coverage_enabled: false },
                multiview_mask: None,
                cache: None,
            })
        };

        Self {
            bgl,
            uniform_buf,
            static_cull: make_pipe("vs_static", false, false),
            static_double: make_pipe("vs_static", false, true),
            skinned_cull: make_pipe("vs_skinned", true, false),
            skinned_double: make_pipe("vs_skinned", true, true),
            custom_pipelines: HashMap::new(),
            fallback_zero_custom: None,
            size: [0, 0],
            targets: None,
        }
    }

    /// 清理已删除或更新版本的自定义顶点拾取管线
    pub(crate) fn retain_custom_shaders(&mut self, live: Option<&HashSet<ShaderId>>, changed: &[ShaderId]) {
        if !changed.is_empty() {
            self.custom_pipelines.retain(|(id, _, _, _), _| !changed.contains(id));
        }
        if let Some(live) = live {
            self.custom_pipelines.retain(|(id, _, _, _), _| live.contains(id));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn ensure_custom_pipeline(
        &mut self,
        device: &wgpu::Device,
        mat_bgl: &wgpu::BindGroupLayout,
        id: ShaderId,
        version: u64,
        source: &str,
        skinned: bool,
        double_sided: bool,
    ) {
        let key = (id, version, skinned, double_sided);
        if self.custom_pipelines.contains_key(&key) {
            return;
        }
        let (wgsl, _) = custom_pick_shader_source(source);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.pick_id_custom_vertex_shader"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.pick_id_custom_vertex_layout"),
            bind_group_layouts: &[Some(&self.bgl), Some(mat_bgl)],
            immediate_size: 0,
        });
        let buffers = [Some(vertex_layout()), Some(instance_layout()), skinned.then(skin_layout), Some(custom_layout())];
        let pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scene3d.pick_id_custom_vertex_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some(if skinned { "vs_skinned" } else { "vs_static" }),
                compilation_options: Default::default(),
                buffers: &buffers,
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rg32Uint,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: if double_sided { None } else { Some(wgpu::Face::Back) },
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState { count: 1, mask: !0, alpha_to_coverage_enabled: false },
            multiview_mask: None,
            cache: None,
        });
        self.custom_pipelines.insert(key, pipe);
    }

    fn ensure_targets(&mut self, device: &wgpu::Device, size: [u32; 2]) {
        let size = [size[0].max(1), size[1].max(1)];
        if self.targets.is_some() && self.size == size {
            return;
        }
        let id_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.pick_id_tex"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rg32Uint,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let id_view = id_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.pick_id_depth"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
        self.targets = Some((id_tex, id_view, depth_tex, depth_view));
        self.size = size;
    }

    /// 画一次 ID 图并排上各个查询的回读：不等 GPU，返回（马上就有结果的空查询, 还在等的回读）。
    /// 回读由 [`poll_readbacks`] 在之后的帧里收（以前在这里阻塞等 GPU，悬停拾取时每一帧都卡）
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn submit_queries(
        &mut self,
        cx: &GpuFrameContext<'_>,
        view_proj: Mat4,
        time: f32,
        clip_planes: &[ResolvedClipPlane],
        mat_bgl: &wgpu::BindGroupLayout,
        instance_buf: &wgpu::Buffer,
        skin_buf: &wgpu::Buffer,
        meshes: &std::collections::HashMap<MeshId, GpuMesh>,
        materials: &std::collections::HashMap<MaterialId, GpuMaterial>,
        pbr: &PbrPipelines,
        zero_custom: Option<&wgpu::Buffer>,
        node_morphs: &std::collections::HashMap<NodeId, NodeMorphCache>,
        batches: &[&[DrawBatch]],
        queries: Vec<PendingGpuPick>,
    ) -> (Vec<CompletedGpuPick>, Vec<Readback>) {
        let (device, queue, size, scale_factor) = (cx.device, cx.queue, cx.size, cx.scale_factor);
        if queries.is_empty() || size[0] == 0 || size[1] == 0 {
            return (queries.into_iter().map(|q| (q.id, Vec::new(), q.callback)).collect(), Vec::new());
        }
        // 为带自定义 vertex(input, v) 的批次按需编译拾取管线并确保占位自定义顶点缓冲够大
        let mut need_zero = 0u64;
        for list in batches {
            for b in *list {
                if let Some((sid, ver, src)) = pbr.vertex_shader_source(b.shader) {
                    let skinned = b.skinned && meshes.get(&b.mesh).is_some_and(|m| m.skin_buf.is_some());
                    self.ensure_custom_pipeline(device, mat_bgl, sid, ver, src, skinned, b.double_sided);
                    if let Some(gm) = meshes.get(&b.mesh)
                        && gm.custom_buf.is_none()
                    {
                        need_zero = need_zero.max(u64::from(gm.vertex_count.max(1)) * crate::geometry::CUSTOM_STRIDE);
                    }
                }
            }
        }
        let shared_zero_ok = zero_custom.is_some_and(|b| b.size() >= need_zero);
        if need_zero > 0
            && !shared_zero_ok
            && need_zero > self.fallback_zero_custom.as_ref().map_or(0, wgpu::Buffer::size)
        {
            self.fallback_zero_custom = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.pick_zero_custom_vb"),
                size: need_zero.next_power_of_two(),
                usage: wgpu::BufferUsages::VERTEX,
                mapped_at_creation: false,
            }));
        }
        self.ensure_targets(device, size);
        let effective_zero = if shared_zero_ok { zero_custom } else { self.fallback_zero_custom.as_ref() };
        let (id_tex, id_view, _depth_tex, depth_view) = self.targets.as_ref().expect("pick targets ready");

        let mut vp_bytes = Vec::with_capacity(PICK_UNIFORM_SIZE as usize);
        view_proj.write_bytes(&mut vp_bytes);
        for f in [time, 0.0_f32, 0.0_f32, 0.0_f32] {
            vp_bytes.extend_from_slice(&f.to_ne_bytes());
        }
        pack_clip_uniform(clip_planes, &mut vp_bytes);
        queue.write_buffer(&self.uniform_buf, 0, &vp_bytes);

        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.pick_id_bg"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniform_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: skin_buf.as_entire_binding() },
            ],
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("scene3d.pick_id_encoder"),
        });

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene3d.pick_id_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: id_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &bg, &[]);
            pass.set_vertex_buffer(1, instance_buf.slice(..));

            for list in batches {
                for b in *list {
                    let Some(gm) = meshes.get(&b.mesh) else { continue };
                    let skinned = b.skinned && gm.skin_buf.is_some();
                    let vbuf = if b.has_morph {
                        node_morphs.get(&b.node).map_or(&gm.vertex_buf, |c| &c.vertex_buf)
                    } else {
                        &gm.vertex_buf
                    };
                    if let Some((sid, ver, _)) = pbr.vertex_shader_source(b.shader)
                        && let Some(pipe) = self.custom_pipelines.get(&(sid, ver, skinned, b.double_sided))
                        && let Some(gmat) = materials.get(&b.mat)
                        && let Some(custom_buf) = gm.custom_buf.as_ref().or(effective_zero)
                    {
                        pass.set_pipeline(pipe);
                        pass.set_bind_group(1, &gmat.bind_group, &[]);
                        pass.set_vertex_buffer(0, gm.vertices(vbuf));
                        if skinned && let Some(sb) = &gm.skin_buf {
                            pass.set_vertex_buffer(2, sb.slice(..));
                        }
                        pass.set_vertex_buffer(3, custom_buf.slice(..));
                    } else {
                        let pipe = match (skinned, b.double_sided) {
                            (true, true) => &self.skinned_double,
                            (true, false) => &self.skinned_cull,
                            (false, true) => &self.static_double,
                            (false, false) => &self.static_cull,
                        };
                        pass.set_pipeline(pipe);
                        pass.set_vertex_buffer(0, gm.vertices(vbuf));
                        if skinned {
                            if let Some(sb) = &gm.skin_buf {
                                pass.set_vertex_buffer(2, sb.slice(..));
                            } else {
                                continue;
                            }
                        }
                    }
                    pass.set_index_buffer(gm.indices(), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..gm.index_count, 0, b.first_instance..(b.first_instance + b.instance_count));
                }
            }
        }

        // 计算所有查询在物理像素空间中的裁剪区域并安排 Staging 回读缓冲
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 { scale_factor } else { 1.0 };
        let w_max = size[0];
        let h_max = size[1];
        let mut jobs: Vec<Readback> = Vec::with_capacity(queries.len());
        let mut empty_results = Vec::new();

        for q in queries {
            let (x0, y0, x1, y1) = match q.query {
                GpuPickQuery::Pixel(p) => {
                    let px = (p.x * scale).floor() as i32;
                    let py = (p.y * scale).floor() as i32;
                    if px < 0 || py < 0 || px >= w_max as i32 || py >= h_max as i32 {
                        empty_results.push((q.id, Vec::new(), q.callback));
                        continue;
                    }
                    (px as u32, py as u32, (px as u32 + 1).min(w_max), (py as u32 + 1).min(h_max))
                }
                GpuPickQuery::Box { min, max } => {
                    let lx0 = (min.x.min(max.x) * scale).floor().clamp(0.0, (w_max - 1) as f32) as u32;
                    let ly0 = (min.y.min(max.y) * scale).floor().clamp(0.0, (h_max - 1) as f32) as u32;
                    let lx1 = ((min.x.max(max.x) * scale).ceil() as u32).clamp(lx0 + 1, w_max);
                    let ly1 = ((min.y.max(max.y) * scale).ceil() as u32).clamp(ly0 + 1, h_max);
                    (lx0, ly0, lx1, ly1)
                }
            };
            let rw = x1.saturating_sub(x0).max(1);
            let rh = y1.saturating_sub(y0).max(1);
            let unpadded_bpr = rw * 8; // Rg32Uint = 8 bytes/pixel
            let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
            let padded_bpr = unpadded_bpr.div_ceil(align) * align;
            let total_bytes = u64::from(padded_bpr) * u64::from(rh);

            let staging = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.pick_id_readback"),
                size: total_bytes,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: id_tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: x0, y: y0, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &staging,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(padded_bpr),
                        rows_per_image: Some(rh),
                    },
                },
                wgpu::Extent3d { width: rw, height: rh, depth_or_array_layers: 1 },
            );
            jobs.push(Readback {
                id: q.id,
                callback: q.callback,
                buf: staging,
                width: rw,
                height: rh,
                padded_bpr,
                state: Arc::new(AtomicU8::new(READBACK_WAITING)),
            });
        }

        if jobs.is_empty() {
            return (empty_results, Vec::new());
        }

        cx.submit(encoder.finish());
        for job in &jobs {
            let state = Arc::clone(&job.state);
            job.buf.slice(..).map_async(wgpu::MapMode::Read, move |res| {
                state.store(if res.is_ok() { READBACK_READY } else { READBACK_FAILED }, Ordering::Release);
            });
        }
        (empty_results, jobs)
    }
}

const READBACK_WAITING: u8 = 0;
const READBACK_READY: u8 = 1;
const READBACK_FAILED: u8 = 2;

/// 一个还在等 GPU 的拾取回读
pub(crate) struct Readback {
    id: u64,
    callback: Option<PickCallback>,
    buf: wgpu::Buffer,
    width: u32,
    height: u32,
    padded_bpr: u32,
    state: Arc<AtomicU8>,
}

/// 收已经回读好的拾取结果（不阻塞：只让设备处理一下已完成的回调）
pub(crate) fn poll_readbacks(device: &wgpu::Device, readbacks: &mut Vec<Readback>) -> Vec<CompletedGpuPick> {
    if readbacks.is_empty() {
        return Vec::new();
    }
    let _ = device.poll(wgpu::PollType::Poll);
    let mut done = Vec::new();
    let mut i = 0;
    while i < readbacks.len() {
        let state = readbacks[i].state.load(Ordering::Acquire);
        if state == READBACK_WAITING {
            i += 1;
            continue;
        }
        let job = readbacks.swap_remove(i);
        let mut found = BTreeSet::new();
        if state == READBACK_READY
            && let Ok(mapped) = job.buf.slice(..).get_mapped_range()
        {
            for y in 0..job.height as usize {
                let row_start = y * job.padded_bpr as usize;
                for x in 0..job.width as usize {
                    let off = row_start + x * 8;
                    let node_raw = u32::from_ne_bytes([mapped[off], mapped[off + 1], mapped[off + 2], mapped[off + 3]]);
                    if node_raw == 0 {
                        continue;
                    }
                    let inst_raw = u32::from_ne_bytes([mapped[off + 4], mapped[off + 5], mapped[off + 6], mapped[off + 7]]);
                    let instance = if inst_raw == 0 { None } else { Some((inst_raw - 1) as usize) };
                    if (node_raw & INSTANCE_BATCH_ID_BIT) != 0 && node_raw < 0xFFFF_0000 {
                        let batch_id = InstancesId(node_raw & !INSTANCE_BATCH_ID_BIT);
                        found.insert(PickItem::for_instances(batch_id, instance.unwrap_or(0)));
                    } else {
                        found.insert(PickItem::for_node(NodeId(node_raw), instance));
                    }
                }
            }
            drop(mapped);
            job.buf.unmap();
        }
        done.push((job.id, found.into_iter().collect(), job.callback));
    }
    done
}
