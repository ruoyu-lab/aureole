//! GPU 上的网格、贴图、材质：按这一帧的场景变化同步上去。
//!
//! - 网格、贴图放在场景上，同一块 GPU 上的几个视口共用一份（四视图编辑器不会传四遍、占四份显存）；
//!   材质的绑定组跟着各自渲染器的布局走，每个渲染器一份（很小）。
//! - 最后一个视口走了以后再留 [`RELEASE_GRACE`]：面板弹出成独立窗口、停回主窗口时旧视口先走、新视口后到，
//!   中间不整份放掉再重传；没人再来就在后台放掉。
//! - 贴图的多级纹理在 GPU 上生成（以前在渲染线程上用 CPU 一级级缩，大图第一帧会卡）；
//!   边长超过设备上限的贴图先缩到上限以内再传，不会因为传不上去整张贴图失效。

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use aureole::gpu::{GpuFrameContext, wgpu};

use crate::geometry::{CUSTOM_STRIDE, MeshData, Vertex3D};
use crate::math::Aabb;
use crate::pbr::TextureData;
use crate::renderer::frame::FrameChanges;
use crate::renderer::{GpuMaterial, GpuState, build_mat_bind_group, create_buffer_init, create_mat_buffer, pack_mat_uniform};
use crate::scene::{LinesId, MeshId, PointsId, Scene3D, TextureId};

#[derive(Clone)]
pub(crate) struct GpuMesh {
    pub(crate) vertex_buf: wgpu::Buffer,
    pub(crate) index_buf: wgpu::Buffer,
    pub(crate) index_count: u32,
    pub(crate) skin_buf: Option<wgpu::Buffer>,
    /// 自定义顶点数据（网格带着时才有；自定义着色器画没有的网格时绑一块全零的）
    pub(crate) custom_buf: Option<wgpu::Buffer>,
    pub(crate) vertex_count: u32,
    pub(crate) wire_index_buf: Option<(wgpu::Buffer, u32)>,
    pub(crate) version: u64,
    pub(crate) write_seq: u64,
    /// 局部包围盒（剔除用）：画的时候不用再碰网格数据
    pub(crate) bounds: Aabb,
}

/// GPU 上的一组线段或点：每段（每点）一个实例
#[derive(Clone)]
pub(crate) struct GpuShape {
    pub(crate) buf: wgpu::Buffer,
    pub(crate) count: u32,
    pub(crate) version: u64,
    /// 局部包围盒（剔除用）
    pub(crate) bounds: Aabb,
}

#[derive(Clone)]
pub(crate) struct GpuTexture {
    pub(crate) _texture: wgpu::Texture,
    pub(crate) view: wgpu::TextureView,
    pub(crate) version: u64,
}

/// 最后一个视口走了以后共用资源再留多久
pub(crate) const RELEASE_GRACE: Duration = Duration::from_secs(1);

/// 场景在各块 GPU 上的共用资源（按渲染器拿到的 GPU 编号分开；设备丢了重建时编号会变）
#[derive(Default)]
pub(crate) struct SharedGpu {
    sets: HashMap<u64, GpuSet>,
}

#[derive(Default)]
struct GpuSet {
    /// 用着这一份的渲染器个数：都没了、又过了 [`RELEASE_GRACE`] 就放掉，场景还在也不占显存
    users: usize,
    /// 从什么时候起没人用
    idle_since: Option<Instant>,
    meshes: HashMap<MeshId, GpuMesh>,
    textures: HashMap<TextureId, GpuTexture>,
    lines: HashMap<LinesId, GpuShape>,
    points: HashMap<PointsId, GpuShape>,
}

/// 一个场景在 GPU 上占的资源（所有 GPU 合计；几个视口共用的只算一份）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuUsage3D {
    /// 正在画这个场景的视口个数
    pub viewports: usize,
    /// 传上去的网格个数
    pub meshes: usize,
    /// 传上去的贴图个数（界面贴图不算，它们由界面那边管）
    pub textures: usize,
    /// 网格缓冲和贴图（含各级多级纹理）大约占的字节数
    pub bytes: u64,
}

impl SharedGpu {
    pub(crate) fn usage(&mut self) -> GpuUsage3D {
        self.collect();
        let mut usage = GpuUsage3D::default();
        for set in self.sets.values() {
            usage.viewports += set.users;
            usage.meshes += set.meshes.len();
            usage.textures += set.textures.len();
            for m in set.meshes.values() {
                usage.bytes += m.vertex_buf.size() + m.index_buf.size();
                usage.bytes += m.skin_buf.as_ref().map_or(0, wgpu::Buffer::size);
                usage.bytes += m.custom_buf.as_ref().map_or(0, wgpu::Buffer::size);
                usage.bytes += m.wire_index_buf.as_ref().map_or(0, |(b, _)| b.size());
            }
            for shape in set.lines.values().chain(set.points.values()) {
                usage.bytes += shape.buf.size();
            }
            for t in set.textures.values() {
                let size = t._texture.size();
                usage.bytes += (0..t._texture.mip_level_count())
                    .map(|l| u64::from((size.width >> l).max(1)) * u64::from((size.height >> l).max(1)) * 4)
                    .sum::<u64>();
            }
        }
        usage
    }

    pub(crate) fn join(&mut self, gpu_id: u64) {
        self.collect();
        let set = self.sets.entry(gpu_id).or_default();
        set.users += 1;
        set.idle_since = None;
    }

    /// 一个渲染器走了。返回这一份是不是从此没人用了（过一会儿要放掉）
    pub(crate) fn leave(&mut self, gpu_id: u64) -> bool {
        let Some(set) = self.sets.get_mut(&gpu_id) else { return false };
        set.users = set.users.saturating_sub(1);
        if set.users > 0 {
            return false;
        }
        set.idle_since = Some(Instant::now());
        true
    }

    /// 放掉没人用了、又过了 [`RELEASE_GRACE`] 的
    pub(crate) fn collect(&mut self) {
        self.sets.retain(|_, set| set.users > 0 || set.idle_since.is_none_or(|t| t.elapsed() < RELEASE_GRACE));
    }

    /// 马上放掉所有没人用的
    pub(crate) fn release_idle(&mut self) {
        self.sets.retain(|_, set| set.users > 0);
    }
}

/// 按这一帧的变化同步网格、贴图、材质（不锁场景；只在碰共用资源时锁一下共用表）
pub(crate) fn sync_resources(gpu: &mut GpuState, cx: &mut GpuFrameContext<'_>, scene: &Scene3D, changes: FrameChanges) {
    let FrameChanges { meshes, textures, materials, shaders, lines, points, live, wire_sources } = changes;
    gpu.pbr.sync_shaders(shaders, live.as_ref().map(|l| &l.shaders));
    let mut shared = crate::lock(&scene.shared.gpu);
    let set = shared.sets.entry(gpu.gpu_id).or_default();

    for change in meshes {
        let fresh = set.meshes.get(&change.id).is_none_or(|m| m.version != change.version);
        if fresh {
            set.meshes.insert(change.id, upload_mesh(cx.device, cx.queue, &change.data, change.version, change.write_seq));
        } else if let Some(gm) = set.meshes.get_mut(&change.id)
            && gm.write_seq < change.write_seq
        {
            // 别的视口可能已经写过一部分：只写比共用缓冲新的。中间缺了（超过保留条数）就整体重写
            let oldest = change.writes.first().map_or(u64::MAX, |w| w.seq);
            if gm.write_seq + 1 >= oldest {
                for w in change.writes.iter().filter(|w| w.seq > gm.write_seq) {
                    match (w.custom, &gm.custom_buf) {
                        (false, _) => cx.queue.write_buffer(&gm.vertex_buf, u64::from(w.first_vertex) * Vertex3D::STRIDE, &w.bytes),
                        (true, Some(buf)) => cx.queue.write_buffer(buf, u64::from(w.first_vertex) * CUSTOM_STRIDE, &w.bytes),
                        (true, None) => {}
                    }
                }
            } else {
                cx.queue.write_buffer(&gm.vertex_buf, 0, &change.data.vertex_bytes());
                if let (Some(buf), Some(bytes)) = (&gm.custom_buf, change.data.custom_bytes()) {
                    cx.queue.write_buffer(buf, 0, &bytes);
                }
            }
            gm.write_seq = change.write_seq;
            gm.bounds = change.data.bounds;
        }
        if let Some(gm) = set.meshes.get(&change.id) {
            gpu.meshes.insert(change.id, gm.clone());
        }
    }
    for (id, data) in wire_sources {
        if let Some(gm) = set.meshes.get_mut(&id) {
            if gm.wire_index_buf.is_none() {
                gm.wire_index_buf = build_wireframe_index_buffer(cx.device, cx.queue, &data.indices);
            }
            gpu.meshes.insert(id, gm.clone());
        }
    }

    // 贴图上传了新的或被移除了：之后重建用着它们的材质的绑定组（删掉的退回默认白图）
    let mut textures_changed = !textures.is_empty();
    let max_side = cx.device.limits().max_texture_dimension_2d;
    for change in textures {
        if set.textures.get(&change.id).is_none_or(|t| t.version != change.version) {
            set.textures.insert(change.id, upload_texture(cx.device, cx.queue, &mut gpu.mipmaps, &change.data, change.version, max_side));
        }
        if let Some(tex) = set.textures.get(&change.id) {
            gpu.textures.insert(change.id, tex.clone());
        }
    }

    for change in lines {
        if set.lines.get(&change.id).is_none_or(|l| l.version != change.version) {
            let bytes = change.data.segment_bytes();
            let shape = upload_shape(cx.device, cx.queue, "scene3d.lines", &bytes, change.data.segments.len(), change.version, change.data.bounds());
            set.lines.insert(change.id, shape);
        }
        if let Some(shape) = set.lines.get(&change.id) {
            gpu.lines.insert(change.id, shape.clone());
        }
    }
    for change in points {
        if set.points.get(&change.id).is_none_or(|p| p.version != change.version) {
            let bytes = change.data.point_bytes();
            let shape = upload_shape(cx.device, cx.queue, "scene3d.points", &bytes, change.data.positions.len(), change.version, change.data.bounds());
            set.points.insert(change.id, shape);
        }
        if let Some(shape) = set.points.get(&change.id) {
            gpu.points.insert(change.id, shape.clone());
        }
    }

    if let Some(live) = &live {
        set.lines.retain(|id, _| live.lines.contains(id));
        set.points.retain(|id, _| live.points.contains(id));
        gpu.lines.retain(|id, _| live.lines.contains(id));
        gpu.points.retain(|id, _| live.points.contains(id));
        set.meshes.retain(|id, _| live.meshes.contains(id));
        set.textures.retain(|id, _| live.textures.contains(id));
        gpu.meshes.retain(|id, _| live.meshes.contains(id));
        let before = gpu.textures.len();
        gpu.textures.retain(|id, _| live.textures.contains(id));
        textures_changed |= gpu.textures.len() != before;
        gpu.node_morphs.retain(|_, c| live.meshes.contains(&c.mesh_id));
        gpu.materials.retain(|id, _| live.materials.contains(id));
    }
    drop(shared);

    // 材质：参数变了改统一缓冲，换了贴图或贴图重传了才重建绑定组
    for change in materials {
        let mat = change.mat;
        let tex_versions = texture_versions(gpu, &mat);
        let rebuild = gpu.materials.get(&change.id).is_none_or(|gm| !same_textures(&gm.cached, &mat) || gm.tex_versions != tex_versions);
        if rebuild {
            let uniform_buf = create_mat_buffer(cx.device, cx.queue, &mat);
            let bind_group = build_mat_bind_group(cx.device, gpu, &uniform_buf, &mat);
            gpu.materials.insert(change.id, GpuMaterial { cached: mat, tex_versions, uniform_buf, bind_group });
        } else if let Some(gm) = gpu.materials.get_mut(&change.id) {
            cx.queue.write_buffer(&gm.uniform_buf, 0, &pack_mat_uniform(&mat));
            gm.cached = mat;
        }
    }
    if textures_changed {
        refresh_mat_bindings(gpu, cx.device);
    }
}

/// 界面贴图每帧问一次有没有新内容；贴图换了的材质重建绑定组
pub(crate) fn sync_ui_textures(gpu: &mut GpuState, cx: &mut GpuFrameContext<'_>, ui: &[(TextureId, aureole::gpu::UiTextureTarget)]) {
    let mut changed = false;
    for (id, target) in ui {
        if let Some((tex, rev)) = cx.render_ui_texture(target)
            && gpu.textures.get(id).is_none_or(|t| t.version != rev)
        {
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            gpu.textures.insert(*id, GpuTexture { _texture: tex, view, version: rev });
            changed = true;
        }
    }
    if changed {
        refresh_mat_bindings(gpu, cx.device);
    }
}

/// 贴图重传过（版本变了）的材质重建绑定组
pub(crate) fn refresh_mat_bindings(gpu: &mut GpuState, device: &wgpu::Device) {
    let stale: Vec<_> = gpu
        .materials
        .iter()
        .filter(|(_, gm)| texture_versions(gpu, &gm.cached) != gm.tex_versions)
        .map(|(&id, _)| id)
        .collect();
    for id in stale {
        let Some(mat) = gpu.materials.get(&id).map(|gm| gm.cached.clone()) else { continue };
        let tex_versions = texture_versions(gpu, &mat);
        let bind_group = build_mat_bind_group(device, gpu, &gpu.materials[&id].uniform_buf, &mat);
        if let Some(gm) = gpu.materials.get_mut(&id) {
            gm.bind_group = bind_group;
            gm.tex_versions = tex_versions;
        }
    }
}

/// 材质绑的各张贴图（标准的五张，再加给自定义着色器的两张）
fn texture_slots(mat: &crate::pbr::Material3D) -> [Option<TextureId>; 7] {
    [
        mat.base_color_texture,
        mat.metallic_roughness_texture,
        mat.normal_texture,
        mat.occlusion_texture,
        mat.emissive_texture,
        mat.shader_textures[0],
        mat.shader_textures[1],
    ]
}

fn texture_versions(gpu: &GpuState, mat: &crate::pbr::Material3D) -> [u64; 7] {
    texture_slots(mat).map(|id| id.and_then(|id| gpu.textures.get(&id)).map_or(0, |t| t.version))
}

fn same_textures(a: &crate::pbr::Material3D, b: &crate::pbr::Material3D) -> bool {
    texture_slots(a) == texture_slots(b)
}

fn upload_shape(device: &wgpu::Device, queue: &wgpu::Queue, label: &str, bytes: &[u8], count: usize, version: u64, bounds: Aabb) -> GpuShape {
    // 空的也建一个小缓冲：画的时候按个数为零跳过
    let buf = create_buffer_init(device, queue, label, if bytes.is_empty() { &[0u8; 64] } else { bytes }, wgpu::BufferUsages::VERTEX);
    GpuShape { buf, count: count as u32, version, bounds }
}

pub(crate) fn upload_mesh(device: &wgpu::Device, queue: &wgpu::Queue, data: &MeshData, version: u64, write_seq: u64) -> GpuMesh {
    let vbytes = data.vertex_bytes();
    let ibytes = data.index_bytes();
    let vertex_buf = create_buffer_init(
        device,
        queue,
        "scene3d.mesh_vb",
        if vbytes.is_empty() { &[0u8; 64] } else { &vbytes },
        wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
    );
    let index_buf = create_buffer_init(
        device,
        queue,
        "scene3d.mesh_ib",
        if ibytes.is_empty() { &[0u8; 4] } else { &ibytes },
        wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
    );
    let skin_buf = data.skin_vertex_bytes().map(|sbytes| {
        create_buffer_init(
            device,
            queue,
            "scene3d.mesh_skin_vb",
            if sbytes.is_empty() { &[0u8; 24] } else { &sbytes },
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        )
    });
    let custom_buf = data.custom_bytes().filter(|b| !b.is_empty()).map(|bytes| {
        create_buffer_init(device, queue, "scene3d.mesh_custom_vb", &bytes, wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST)
    });
    GpuMesh {
        vertex_buf,
        index_buf,
        index_count: data.indices.len() as u32,
        skin_buf,
        custom_buf,
        vertex_count: data.vertices.len() as u32,
        wire_index_buf: None,
        version,
        write_seq,
        bounds: data.bounds,
    }
}

fn build_wireframe_index_buffer(device: &wgpu::Device, queue: &wgpu::Queue, indices: &[u32]) -> Option<(wgpu::Buffer, u32)> {
    if indices.len() < 3 {
        return None;
    }
    let mut edges: BTreeSet<(u32, u32)> = BTreeSet::new();
    for tri in indices.as_chunks::<3>().0 {
        for (a, b) in [(tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])] {
            edges.insert(if a < b { (a, b) } else { (b, a) });
        }
    }
    let mut bytes = Vec::with_capacity(edges.len() * 8);
    for (a, b) in &edges {
        bytes.extend_from_slice(&a.to_ne_bytes());
        bytes.extend_from_slice(&b.to_ne_bytes());
    }
    let buf = create_buffer_init(device, queue, "scene3d.mesh_wire_ib", &bytes, wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST);
    Some((buf, (edges.len() * 2) as u32))
}

/// 传一张贴图：只传第 0 级，其余各级在 GPU 上一级级缩出来。边长超过设备上限时先在 CPU 上缩到上限以内（少见）
pub(crate) fn upload_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mipmaps: &mut MipGenerator,
    data: &TextureData,
    version: u64,
    max_side: u32,
) -> GpuTexture {
    let (w, h, pixels) = fit_texture(data, max_side.max(1));
    let mip_level_count = w.max(h).ilog2() + 1;
    let format = if data.srgb { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d.texture"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        &pixels,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    if mip_level_count > 1 {
        // 单独提交：几个视口共用这张贴图，不能等某个视口这一帧的命令才生成
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("scene3d.mipmaps") });
        mipmaps.generate(device, &mut encoder, &tex, format, mip_level_count);
        queue.submit([encoder.finish()]);
    }
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    GpuTexture { _texture: tex, view, version }
}

/// 像素数对不上时补齐或截掉；边长超过上限时按 2 的倍数盒式缩小到上限以内
fn fit_texture(data: &TextureData, max_side: u32) -> (u32, u32, Cow<'_, [u8]>) {
    let (mut w, mut h) = (data.width.max(1), data.height.max(1));
    let expected = (w as usize) * (h as usize) * 4;
    let mut pixels: Cow<'_, [u8]> = if data.rgba.len() == expected {
        Cow::Borrowed(&data.rgba)
    } else {
        let mut v = data.rgba.to_vec();
        v.resize(expected, 255);
        Cow::Owned(v)
    };
    while w > max_side || h > max_side {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let mut out = vec![0u8; (nw as usize) * (nh as usize) * 4];
        for y in 0..nh as usize {
            for x in 0..nw as usize {
                for c in 0..4 {
                    let mut sum = 0u32;
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let sx = (x * 2 + dx).min(w as usize - 1);
                        let sy = (y * 2 + dy).min(h as usize - 1);
                        sum += u32::from(pixels[(sy * w as usize + sx) * 4 + c]);
                    }
                    out[(y * nw as usize + x) * 4 + c] = (sum / 4) as u8;
                }
            }
        }
        (w, h, pixels) = (nw, nh, Cow::Owned(out));
    }
    (w, h, pixels)
}

const MIPMAP_WGSL: &str = r"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var out: VsOut;
    out.pos = vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    out.uv = uv;
    return out;
}

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;

@fragment
fn fs(in: VsOut) -> @location(0) vec4<f32> {
    return textureSample(src, samp, in.uv);
}
";

/// 在 GPU 上生成多级纹理：每一级用线性过滤采上一级（目标像素中心正好落在上一级 2×2 的中间，就是盒式平均）。
/// sRGB 贴图采样时自动换到线性空间、写回时换回去，平均在线性空间里做，缩小后不会发暗
pub(crate) struct MipGenerator {
    shader: Option<wgpu::ShaderModule>,
    layout: Option<(wgpu::BindGroupLayout, wgpu::PipelineLayout)>,
    sampler: Option<wgpu::Sampler>,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
}

impl MipGenerator {
    pub(crate) fn new() -> Self {
        Self { shader: None, layout: None, sampler: None, pipelines: HashMap::new() }
    }

    fn generate(&mut self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, tex: &wgpu::Texture, format: wgpu::TextureFormat, levels: u32) {
        let shader = self
            .shader
            .get_or_insert_with(|| device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("scene3d.mipmap"), source: wgpu::ShaderSource::Wgsl(MIPMAP_WGSL.into()) }))
            .clone();
        let (bgl, pipeline_layout) = self
            .layout
            .get_or_insert_with(|| {
                let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("scene3d.mipmap_bgl"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                            count: None,
                        },
                    ],
                });
                let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("scene3d.mipmap_layout"),
                    bind_group_layouts: &[Some(&bgl)],
                    immediate_size: 0,
                });
                (bgl, layout)
            })
            .clone();
        let sampler = self
            .sampler
            .get_or_insert_with(|| {
                device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("scene3d.mipmap_sampler"),
                    mag_filter: wgpu::FilterMode::Linear,
                    min_filter: wgpu::FilterMode::Linear,
                    ..Default::default()
                })
            })
            .clone();
        let pipeline = self
            .pipelines
            .entry(format)
            .or_insert_with(|| {
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("scene3d.mipmap_pipeline"),
                    layout: Some(&pipeline_layout),
                    vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some("fs"),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                    }),
                    primitive: wgpu::PrimitiveState::default(),
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    multiview_mask: None,
                    cache: None,
                })
            })
            .clone();
        let view_of = |level: u32| {
            tex.create_view(&wgpu::TextureViewDescriptor {
                label: Some("scene3d.mipmap_level"),
                base_mip_level: level,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        for level in 1..levels {
            let src = view_of(level - 1);
            let dst = view_of(level);
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene3d.mipmap_bg"),
                layout: &bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&src) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
                ],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene3d.mipmap_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &dst,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}
