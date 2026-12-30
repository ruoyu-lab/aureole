//! glTF 2.0 文档到 [`GltfAsset`]：按依赖的先后，先是缓冲区和访问器，再是贴图、材质、网格、节点、蒙皮和动画。

use super::*;

/// 缓冲区和怎么从里面取数据
struct BinaryData {
    buffers: Vec<Vec<u8>>,
    /// 每个缓冲区在磁盘上的源路径与起始偏移，供内嵌贴图流式重载
    file_origins: Vec<Option<(PathBuf, u64)>>,
    views: Vec<BufferViewDef>,
    accessors: Vec<AccessorDef>,
}

/// 贴图用哪张图、放大时要不要取最近的像素
struct TextureTable {
    to_image: Vec<Option<usize>>,
    nearest: Vec<bool>,
}

impl TextureTable {
    /// 贴图引用（`{ "index": .. }`）指到的图片
    fn image(&self, info: Option<&JsonValue>) -> Option<usize> {
        let index = info?.get("index").and_then(JsonValue::as_usize)?;
        *self.to_image.get(index)?
    }
}

pub(super) fn parse_gltf_document(
    json_text: &str,
    glb_bin: Option<&[u8]>,
    glb_bin_file_offset: Option<u64>,
    source_path: Option<&Path>,
    base_dir: Option<&Path>,
) -> Result<GltfAsset, String> {
    let root = JsonValue::parse(json_text)?;
    let (buffers, file_origins) = parse_buffers(&root, glb_bin, glb_bin_file_offset, source_path, base_dir)?;
    let bin = BinaryData { buffers, file_origins, views: parse_views(&root), accessors: parse_accessors(&root) };
    let textures = parse_textures(&root)?;
    let (surfaces, srgb_images) = parse_surfaces(&root, &textures);
    let images = parse_images(&root, &bin, &srgb_images, base_dir);
    let meshes = parse_meshes(&root, &bin)?;
    let (nodes, root_nodes) = parse_nodes(&root);
    let skins = parse_skins(&root, &bin);
    let animations = parse_animations(&root, &bin);
    Ok(GltfAsset {
        images,
        surfaces,
        meshes,
        nodes,
        root_nodes,
        skins,
        animations,
        source_path: source_path.map(Path::to_path_buf),
    })
}

type LoadedBuffers = (Vec<Vec<u8>>, Vec<Option<(PathBuf, u64)>>);

fn parse_buffers(
    root: &JsonValue,
    glb_bin: Option<&[u8]>,
    glb_bin_file_offset: Option<u64>,
    source_path: Option<&Path>,
    base_dir: Option<&Path>,
) -> Result<LoadedBuffers, String> {
    let mut buffers: Vec<Vec<u8>> = Vec::new();
    let mut buffer_file_origins: Vec<Option<(PathBuf, u64)>> = Vec::new();
    if let Some(arr) = root.get("buffers").and_then(JsonValue::as_array) {
        for (i, b) in arr.iter().enumerate() {
            if let Some(uri) = b.get("uri").and_then(JsonValue::as_str) {
                buffers.push(load_uri_bytes(uri, base_dir)?);
                let origin = if !uri.starts_with("data:") {
                    base_dir.map(|dir| (dir.join(uri), 0u64))
                } else {
                    None
                };
                buffer_file_origins.push(origin);
            } else if i == 0
                && let Some(bin) = glb_bin
            {
                buffers.push(bin.to_vec());
                let origin = source_path.zip(glb_bin_file_offset).map(|(p, off)| (p.to_path_buf(), off));
                buffer_file_origins.push(origin);
            } else {
                buffers.push(Vec::new());
                buffer_file_origins.push(None);
            }
        }
    }
    Ok((buffers, buffer_file_origins))
}

fn parse_views(root: &JsonValue) -> Vec<BufferViewDef> {
    let mut views: Vec<BufferViewDef> = Vec::new();
    if let Some(arr) = root.get("bufferViews").and_then(JsonValue::as_array) {
        for v in arr {
            views.push(BufferViewDef {
                buffer: v.get("buffer").and_then(JsonValue::as_usize).unwrap_or(0),
                byte_offset: v.get("byteOffset").and_then(JsonValue::as_usize).unwrap_or(0),
                byte_length: v.get("byteLength").and_then(JsonValue::as_usize).unwrap_or(0),
                byte_stride: v.get("byteStride").and_then(JsonValue::as_usize),
            });
        }
    }
    views
}

fn parse_accessors(root: &JsonValue) -> Vec<AccessorDef> {
    let mut accessors: Vec<AccessorDef> = Vec::new();
    if let Some(arr) = root.get("accessors").and_then(JsonValue::as_array) {
        for a in arr {
            accessors.push(AccessorDef {
                buffer_view: a.get("bufferView").and_then(JsonValue::as_usize),
                byte_offset: a.get("byteOffset").and_then(JsonValue::as_usize).unwrap_or(0),
                component_type: a.get("componentType").and_then(JsonValue::as_u32).unwrap_or(5126),
                normalized: a.get("normalized").and_then(JsonValue::as_bool).unwrap_or(false),
                count: a.get("count").and_then(JsonValue::as_usize).unwrap_or(0),
                kind: a.get("type").and_then(JsonValue::as_str).unwrap_or("SCALAR").to_owned(),
            });
        }
    }
    accessors
}

/// 纹理到图片的映射（显式检查不支持的 KHR_texture_basisu 扩展）
fn parse_textures(root: &JsonValue) -> Result<TextureTable, String> {
    let basisu_required = root
        .get("extensionsRequired")
        .and_then(JsonValue::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("KHR_texture_basisu")));
    let mut tex_to_image: Vec<Option<usize>> = Vec::new();
    // 采样器写着放大时取最近的像素（像素画模型）
    const NEAREST: usize = 9728;
    let nearest_samplers: Vec<bool> = root
        .get("samplers")
        .and_then(JsonValue::as_array)
        .map(|arr| arr.iter().map(|s| s.get("magFilter").and_then(JsonValue::as_usize) == Some(NEAREST)).collect())
        .unwrap_or_default();
    let mut nearest_textures: Vec<bool> = Vec::new();
    let mut basisu_missing_fallback = false;
    if let Some(arr) = root.get("textures").and_then(JsonValue::as_array) {
        for (ti, t) in arr.iter().enumerate() {
            let fallback_source = t.get("source").and_then(JsonValue::as_usize);
            let has_basisu = t.get("extensions").and_then(|e| e.get("KHR_texture_basisu")).is_some();
            if has_basisu {
                if let Some(src) = fallback_source {
                    tracing::warn!(
                        "glTF 纹理 #{ti} 使用了不支持的 KHR_texture_basisu 超压缩扩展，已自动退回普通图片源（image #{src}）"
                    );
                } else {
                    basisu_missing_fallback = true;
                    tracing::warn!(
                        "glTF 纹理 #{ti} 使用了不支持的 KHR_texture_basisu 超压缩扩展，且未提供普通图片退路（不支持超压缩转码）"
                    );
                }
            }
            tex_to_image.push(fallback_source);
            nearest_textures.push(t.get("sampler").and_then(JsonValue::as_usize).is_some_and(|s| nearest_samplers.get(s) == Some(&true)));
        }
    }
    if basisu_required && basisu_missing_fallback {
        return Err(
            "不支持 glTF 扩展 KHR_texture_basisu（超压缩转码纹理），且文件中部分贴图未提供普通图片退路".to_owned(),
        );
    }
    Ok(TextureTable { to_image: tex_to_image, nearest: nearest_textures })
}

/// 材质，和各图片是不是 sRGB（基础色、自发光是，其余不是）
fn parse_surfaces(root: &JsonValue, textures: &TextureTable) -> (Vec<GltfSurfaceDef>, HashMap<usize, bool>) {
    let mut srgb_images = HashMap::new();
    let mut surfaces = Vec::new();
    if let Some(arr) = root.get("materials").and_then(JsonValue::as_array) {
        for m in arr {
            surfaces.push(parse_surface(m, textures, &mut srgb_images));
        }
    }
    (surfaces, srgb_images)
}

fn parse_surface(m: &JsonValue, textures: &TextureTable, srgb_images: &mut HashMap<usize, bool>) -> GltfSurfaceDef {
    let mut mat = Material3D::standard(aureole::Color::WHITE);
    mat.roughness = 1.0;
    mat.metallic = 1.0;
    // 颜色贴图一律按 sRGB；数据贴图只在没有别的材质拿它当颜色时才按线性
    let mut color_image = |info: Option<&JsonValue>| {
        let image = textures.image(info)?;
        srgb_images.insert(image, true);
        Some(image)
    };

    let pbr = m.get("pbrMetallicRoughness");
    let base_color_texture = pbr.and_then(|pbr| pbr.get("baseColorTexture"));
    let base_color_image = color_image(base_color_texture);
    let emissive_texture = m.get("emissiveTexture");
    let mut data_image = |info: Option<&JsonValue>| {
        let image = textures.image(info)?;
        srgb_images.entry(image).or_insert(false);
        Some(image)
    };
    let mr_image = data_image(pbr.and_then(|pbr| pbr.get("metallicRoughnessTexture")));
    let normal_image = data_image(m.get("normalTexture"));
    let occlusion_image = data_image(m.get("occlusionTexture"));
    let emissive_image = textures.image(emissive_texture);
    if let Some(image) = emissive_image {
        srgb_images.insert(image, true);
    }

    if let Some(pbr) = pbr {
        if let Some(bc) = pbr.get("baseColorFactor").and_then(JsonValue::as_f32_array4) {
            mat.base_color = bc;
        }
        if let Some(mf) = pbr.get("metallicFactor").and_then(JsonValue::as_f32) {
            mat.metallic = mf.clamp(0.0, 1.0);
        }
        if let Some(rf) = pbr.get("roughnessFactor").and_then(JsonValue::as_f32) {
            mat.roughness = rf.clamp(0.04, 1.0);
        }
        if base_color_image.is_some()
            && let Some(ti) = base_color_texture.and_then(|o| o.get("index")).and_then(JsonValue::as_usize)
        {
            mat.pixelated = textures.nearest.get(ti) == Some(&true);
        }
    } else {
        mat.metallic = 0.0;
        mat.roughness = 0.5;
    }
    if let Some(scale) = m.get("normalTexture").and_then(|t| t.get("scale")).and_then(JsonValue::as_f32) {
        mat.normal_scale = scale;
    }
    if let Some(strength) = m.get("occlusionTexture").and_then(|t| t.get("strength")).and_then(JsonValue::as_f32) {
        mat.occlusion_strength = strength.clamp(0.0, 1.0);
    }
    // 只有一套贴图坐标变换：两张贴图都写了时以自发光的为准
    for info in [base_color_texture, emissive_texture].into_iter().flatten() {
        apply_uv_transform(info, &mut mat);
    }

    if let Some(em) = m.get("emissiveFactor").and_then(JsonValue::as_f32_array3) {
        mat.emissive = em;
    }
    if let Some(mode) = m.get("alphaMode").and_then(JsonValue::as_str) {
        mat.alpha_mode = match mode {
            "MASK" => AlphaMode::Mask(m.get("alphaCutoff").and_then(JsonValue::as_f32).unwrap_or(0.5)),
            "BLEND" => AlphaMode::Blend,
            _ => AlphaMode::Opaque,
        };
    }
    if let Some(ds) = m.get("doubleSided").and_then(JsonValue::as_bool) {
        mat.double_sided = ds;
    }

    if let Some(ext) = m.get("extensions") {
        apply_extensions(ext, &mut mat);
    }
    GltfSurfaceDef { base: mat, base_color_image, mr_image, normal_image, occlusion_image, emissive_image }
}

/// `KHR_texture_transform`
fn apply_uv_transform(tex_info: &JsonValue, mat: &mut Material3D) {
    if let Some(xf) = tex_info.get("extensions").and_then(|e| e.get("KHR_texture_transform")) {
        if let Some(arr) = xf.get("scale").and_then(JsonValue::as_array)
            && arr.len() >= 2
        {
            mat.uv_scale = [arr[0].as_f32().unwrap_or(1.0), arr[1].as_f32().unwrap_or(1.0)];
        }
        if let Some(arr) = xf.get("offset").and_then(JsonValue::as_array)
            && arr.len() >= 2
        {
            mat.uv_offset = [arr[0].as_f32().unwrap_or(0.0), arr[1].as_f32().unwrap_or(0.0)];
        }
        if let Some(rot) = xf.get("rotation").and_then(JsonValue::as_f32) {
            mat.uv_rotation = rot;
        }
    }
}

/// 主流的物理材质扩展
fn apply_extensions(ext: &JsonValue, mat: &mut Material3D) {
    if let Some(em_ext) = ext.get("KHR_materials_emissive_strength")
        && let Some(strength) = em_ext.get("emissiveStrength").and_then(JsonValue::as_f32)
    {
        mat.emissive = [mat.emissive[0] * strength, mat.emissive[1] * strength, mat.emissive[2] * strength];
    }
    if let Some(cc) = ext.get("KHR_materials_clearcoat") {
        mat.clearcoat = cc.get("clearcoatFactor").and_then(JsonValue::as_f32).unwrap_or(0.0).clamp(0.0, 1.0);
        mat.clearcoat_roughness = cc.get("clearcoatRoughnessFactor").and_then(JsonValue::as_f32).unwrap_or(0.06).clamp(0.04, 1.0);
    }
    if let Some(tr) = ext.get("KHR_materials_transmission") {
        mat.transmission = tr.get("transmissionFactor").and_then(JsonValue::as_f32).unwrap_or(0.0).clamp(0.0, 1.0);
    }
    if let Some(ior) = ext.get("KHR_materials_ior")
        && let Some(v) = ior.get("ior").and_then(JsonValue::as_f32)
    {
        mat.ior = v.clamp(1.0, 2.8);
    }
    if let Some(vol) = ext.get("KHR_materials_volume") {
        if let Some(th) = vol.get("thicknessFactor").and_then(JsonValue::as_f32) {
            mat.thickness = th.clamp(0.0, 10.0);
        }
        if let Some(ac) = vol.get("attenuationColor").and_then(JsonValue::as_f32_array3) {
            mat.attenuation_color = ac;
        }
    }
    if ext.get("KHR_materials_unlit").is_some() {
        mat.unlit = true;
    }
}

/// 解码内嵌或外部图片（同时记录文件源路径与偏移，支持预算降级后的按需重载）
fn parse_images(root: &JsonValue, bin: &BinaryData, srgb_images: &HashMap<usize, bool>, base_dir: Option<&Path>) -> Vec<TextureData> {
    let mut images: Vec<TextureData> = Vec::new();
    if let Some(arr) = root.get("images").and_then(JsonValue::as_array) {
        for (idx, img) in arr.iter().enumerate() {
            let srgb = srgb_images.get(&idx).copied().unwrap_or(true);
            let mut file_source: Option<crate::streaming::TextureFileSource> = None;
            let encoded: Option<Vec<u8>> = if let Some(bvi) = img.get("bufferView").and_then(JsonValue::as_usize) {
                bin.views.get(bvi).and_then(|bv| {
                    let end = bv.byte_offset.checked_add(bv.byte_length)?;
                    if let Some(Some((path, base_off))) = bin.file_origins.get(bv.buffer) {
                        file_source = Some(crate::streaming::TextureFileSource::FileSlice {
                            path: path.clone(),
                            offset: base_off.saturating_add(bv.byte_offset as u64),
                            len: bv.byte_length,
                            srgb,
                        });
                    }
                    bin.buffers.get(bv.buffer).and_then(|b| b.get(bv.byte_offset..end)).map(|s| s.to_vec())
                })
            } else if let Some(uri) = img.get("uri").and_then(JsonValue::as_str) {
                if !uri.starts_with("data:")
                    && let Some(dir) = base_dir
                {
                    file_source = Some(crate::streaming::TextureFileSource::File { path: dir.join(uri), srgb });
                }
                load_uri_bytes(uri, base_dir).ok()
            } else {
                None
            };
            let tex = match encoded.and_then(|b| TextureData::from_encoded(&b, srgb).ok()) {
                Some(mut t) => {
                    t.source = file_source.map(std::sync::Arc::new);
                    t
                }
                None => TextureData::new(1, 1, vec![255, 255, 255, 255], srgb),
            };
            images.push(tex);
        }
    }
    images
}

/// 网格图元（含蒙皮与变形目标）
fn parse_meshes(root: &JsonValue, bin: &BinaryData) -> Result<Vec<GltfMesh>, String> {
    let mut meshes: Vec<GltfMesh> = Vec::new();
    if let Some(arr) = root.get("meshes").and_then(JsonValue::as_array) {
        for (mi, mesh_json) in arr.iter().enumerate() {
            let name = mesh_json.get("name").and_then(JsonValue::as_str).map(str::to_owned).unwrap_or_else(|| format!("mesh_{mi}"));
            let weights: Vec<f32> = mesh_json
                .get("weights")
                .and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(JsonValue::as_f32).collect())
                .unwrap_or_default();

            let mut primitives = Vec::new();
            if let Some(prims) = mesh_json.get("primitives").and_then(JsonValue::as_array) {
                for prim in prims {
                    if let Some(mesh) = parse_primitive(prim, bin, mi)? {
                        primitives.push(GltfPrimitive { mesh, mat_index: prim.get(KEY_MAT_REF).and_then(JsonValue::as_usize) });
                    }
                }
            }
            meshes.push(GltfMesh { name, primitives, weights });
        }
    }
    Ok(meshes)
}

/// 一个图元的顶点和三角形；不是三角形列表或没有顶点时是 `None`
fn parse_primitive(prim: &JsonValue, bin: &BinaryData, mi: usize) -> Result<Option<MeshData>, String> {
    let mode = prim.get("mode").and_then(JsonValue::as_u32).unwrap_or(4);
    if mode != 4 {
        return Ok(None); // 仅构建标准三角形列表图元
    }
    let Some(attrs) = prim.get("attributes") else { return Ok(None) };
    let Some(pos_acc) = attrs.get("POSITION").and_then(JsonValue::as_usize) else { return Ok(None) };
    let positions = read_vec3_accessor(&bin.accessors, &bin.views, &bin.buffers, pos_acc)?;
    if positions.is_empty() {
        return Ok(None);
    }
    let count = positions.len();
    let normals = attrs
        .get("NORMAL")
        .and_then(JsonValue::as_usize)
        .and_then(|a| read_vec3_accessor(&bin.accessors, &bin.views, &bin.buffers, a).ok());
    let tangents = attrs
        .get("TANGENT")
        .and_then(JsonValue::as_usize)
        .and_then(|a| read_vec4_accessor(&bin.accessors, &bin.views, &bin.buffers, a).ok());
    let uvs = attrs
        .get("TEXCOORD_0")
        .and_then(JsonValue::as_usize)
        .and_then(|a| read_vec2_accessor(&bin.accessors, &bin.views, &bin.buffers, a).ok());
    let colors = attrs
        .get("COLOR_0")
        .and_then(JsonValue::as_usize)
        .and_then(|a| read_color_accessor(&bin.accessors, &bin.views, &bin.buffers, a).ok());

    let mut indices = if let Some(idx_acc) = prim.get("indices").and_then(JsonValue::as_usize) {
        read_indices_accessor(&bin.accessors, &bin.views, &bin.buffers, idx_acc)?
    } else {
        (0..count as u32).collect()
    };
    // 下标指到顶点外面的文件不合规：拾取、包围盒、切线都会读错，直接报错。凑不满三角形的尾巴丢掉
    if let Some(&bad) = indices.iter().find(|&&i| i as usize >= count) {
        return Err(format!("网格 {mi} 的图元：下标 {bad} 超出了顶点数 {count}"));
    }
    indices.truncate(indices.len() / 3 * 3);

    let mut vertices = Vec::with_capacity(count);
    for (i, &p) in positions.iter().enumerate() {
        let n = normals.as_ref().and_then(|v| v.get(i).copied()).unwrap_or([0.0, 1.0, 0.0]);
        let uv = uvs.as_ref().and_then(|v| v.get(i).copied()).unwrap_or([0.0, 0.0]);
        let mut vert = Vertex3D::new(p, n, uv);
        if let Some(t) = tangents.as_ref().and_then(|v| v.get(i).copied()) {
            vert.tangent = t;
        }
        if let Some(c) = colors.as_ref().and_then(|v| v.get(i).copied()) {
            vert.color = c;
        }
        vertices.push(vert);
    }

    let mut mesh_data = if tangents.is_some() {
        let bounds = crate::geometry::compute_bounds(&vertices);
        MeshData {
            vertices,
            indices,
            bounds,
            dynamic: false,
            skin_weights: None,
            morph_targets: Vec::new(),
            custom: Vec::new(),
        }
    } else {
        MeshData::new(vertices, indices)
    };
    if normals.is_none() {
        mesh_data.recompute_normals_and_tangents();
    }
    mesh_data = read_skin_weights(attrs, bin, mesh_data);
    Ok(Some(read_morph_targets(prim, bin, mesh_data)))
}

/// 骨骼蒙皮的顶点属性；数量对不上顶点时不用
fn read_skin_weights(attrs: &JsonValue, bin: &BinaryData, mut mesh_data: MeshData) -> MeshData {
    let count = mesh_data.vertices.len();
    if let (Some(j_acc), Some(w_acc)) = (
        attrs.get("JOINTS_0").and_then(JsonValue::as_usize),
        attrs.get("WEIGHTS_0").and_then(JsonValue::as_usize),
    ) {
        let joints = read_joints_accessor(&bin.accessors, &bin.views, &bin.buffers, j_acc).unwrap_or_default();
        let jw = read_vec4_accessor(&bin.accessors, &bin.views, &bin.buffers, w_acc).unwrap_or_default();
        if joints.len() == count && jw.len() == count {
            let sv: Vec<SkinVertex> = joints.into_iter().zip(jw).map(|(j, w)| SkinVertex::new(j, w)).collect();
            mesh_data = mesh_data.with_skin_weights(sv);
        }
    }
    mesh_data
}

/// 变形目标
fn read_morph_targets(prim: &JsonValue, bin: &BinaryData, mut mesh_data: MeshData) -> MeshData {
    let count = mesh_data.vertices.len();
    if let Some(targets_json) = prim.get("targets").and_then(JsonValue::as_array) {
        let mut targets = Vec::with_capacity(targets_json.len());
        for (ti, t_obj) in targets_json.iter().enumerate() {
            let dp = t_obj
                .get("POSITION")
                .and_then(JsonValue::as_usize)
                .and_then(|a| read_vec3_accessor(&bin.accessors, &bin.views, &bin.buffers, a).ok())
                .unwrap_or_else(|| vec![[0.0; 3]; count]);
            let dn = t_obj
                .get("NORMAL")
                .and_then(JsonValue::as_usize)
                .and_then(|a| read_vec3_accessor(&bin.accessors, &bin.views, &bin.buffers, a).ok());
            targets.push(MorphTarget {
                name: format!("target_{ti}"),
                position_deltas: dp,
                normal_deltas: dn,
            });
        }
        mesh_data = mesh_data.with_morph_targets(targets);
    }
    mesh_data
}

/// 场景节点，和默认场景的根节点
fn parse_nodes(root: &JsonValue) -> (Vec<GltfNodeDef>, Vec<usize>) {
    let mut nodes: Vec<GltfNodeDef> = Vec::new();
    if let Some(arr) = root.get("nodes").and_then(JsonValue::as_array) {
        for (ni, n) in arr.iter().enumerate() {
            let name = n.get("name").and_then(JsonValue::as_str).map(str::to_owned).unwrap_or_else(|| format!("node_{ni}"));
            let transform = if let Some(mat_arr) = n.get("matrix").and_then(JsonValue::as_array)
                && mat_arr.len() == 16
            {
                let mut f = [0.0_f32; 16];
                for (k, v) in mat_arr.iter().enumerate() {
                    f[k] = v.as_f32().unwrap_or(0.0);
                }
                decompose_mat4(Mat4::from_cols([
                    [f[0], f[1], f[2], f[3]],
                    [f[4], f[5], f[6], f[7]],
                    [f[8], f[9], f[10], f[11]],
                    [f[12], f[13], f[14], f[15]],
                ]))
            } else {
                let translation = n.get("translation").and_then(JsonValue::as_f32_array3).map_or(Vec3::ZERO, Vec3::from);
                let rotation = n
                    .get("rotation")
                    .and_then(JsonValue::as_f32_array4)
                    .map_or(Quat::IDENTITY, |q| Quat::from_xyzw(q[0], q[1], q[2], q[3]).normalize());
                let scale = n.get("scale").and_then(JsonValue::as_f32_array3).map_or(Vec3::ONE, Vec3::from);
                Transform3D { translation, rotation, scale }
            };
            let children = n
                .get("children")
                .and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(JsonValue::as_usize).collect())
                .unwrap_or_default();
            let weights = n
                .get("weights")
                .and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(JsonValue::as_f32).collect())
                .unwrap_or_default();
            nodes.push(GltfNodeDef {
                name,
                transform,
                children,
                mesh: n.get("mesh").and_then(JsonValue::as_usize),
                skin: n.get("skin").and_then(JsonValue::as_usize),
                weights,
            });
        }
    }

    let default_scene = root.get("scene").and_then(JsonValue::as_usize).unwrap_or(0);
    let root_nodes: Vec<usize> = root
        .get("scenes")
        .and_then(JsonValue::as_array)
        .and_then(|s| s.get(default_scene))
        .and_then(|sc| sc.get("nodes"))
        .and_then(JsonValue::as_array)
        .map(|a| a.iter().filter_map(JsonValue::as_usize).collect())
        .unwrap_or_default();
    (nodes, root_nodes)
}

fn parse_skins(root: &JsonValue, bin: &BinaryData) -> Vec<GltfSkinDef> {
    let mut skins: Vec<GltfSkinDef> = Vec::new();
    if let Some(arr) = root.get("skins").and_then(JsonValue::as_array) {
        for sk in arr {
            let joints: Vec<usize> = sk
                .get("joints")
                .and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(JsonValue::as_usize).collect())
                .unwrap_or_default();
            let ibms = sk
                .get("inverseBindMatrices")
                .and_then(JsonValue::as_usize)
                .and_then(|a| read_mat4_accessor(&bin.accessors, &bin.views, &bin.buffers, a).ok())
                .unwrap_or_else(|| vec![Mat4::IDENTITY; joints.len()]);
            skins.push(GltfSkinDef { joints, inverse_bind_matrices: ibms });
        }
    }
    skins
}

/// 关键帧动画
fn parse_animations(root: &JsonValue, bin: &BinaryData) -> Vec<GltfAnimationDef> {
    let mut animations: Vec<GltfAnimationDef> = Vec::new();
    if let Some(arr) = root.get("animations").and_then(JsonValue::as_array) {
        for (ai, anim) in arr.iter().enumerate() {
            let name = anim.get("name").and_then(JsonValue::as_str).map(str::to_owned).unwrap_or_else(|| format!("clip_{ai}"));
            let Some(samplers) = anim.get("samplers").and_then(JsonValue::as_array) else { continue };
            let Some(channels) = anim.get("channels").and_then(JsonValue::as_array) else { continue };

            let tracks = channels.iter().filter_map(|ch| parse_track(ch, samplers, bin)).collect();
            animations.push(GltfAnimationDef { name, tracks });
        }
    }
    animations
}

/// 一条通道；引用不全或类型不认识的跳过
fn parse_track(ch: &JsonValue, samplers: &[JsonValue], bin: &BinaryData) -> Option<GltfTrackDef> {
    let sampler_idx = ch.get("sampler").and_then(JsonValue::as_usize)?;
    let sampler = samplers.get(sampler_idx)?;
    let target = ch.get("target")?;
    let target_node = target.get("node").and_then(JsonValue::as_usize)?;
    let path = target.get("path").and_then(JsonValue::as_str)?;
    let in_acc = sampler.get("input").and_then(JsonValue::as_usize)?;
    let out_acc = sampler.get("output").and_then(JsonValue::as_usize)?;

    let times = read_f32_scalar_accessor(&bin.accessors, &bin.views, &bin.buffers, in_acc).unwrap_or_default();
    if times.is_empty() {
        return None;
    }
    let interpolation = match sampler.get("interpolation").and_then(JsonValue::as_str) {
        Some("STEP") => Interpolation::Step,
        Some("CUBICSPLINE") => Interpolation::CubicSpline,
        _ => Interpolation::Linear,
    };

    let output = match path {
        "translation" => {
            let vals: Vec<Vec3> = read_vec3_accessor(&bin.accessors, &bin.views, &bin.buffers, out_acc)
                .unwrap_or_default()
                .into_iter()
                .map(Vec3::from)
                .collect();
            AnimationOutput::Translations(vals)
        }
        "rotation" => {
            let vals: Vec<Quat> = read_vec4_accessor(&bin.accessors, &bin.views, &bin.buffers, out_acc)
                .unwrap_or_default()
                .into_iter()
                .map(|q| Quat::from_xyzw(q[0], q[1], q[2], q[3]).normalize())
                .collect();
            AnimationOutput::Rotations(vals)
        }
        "scale" => {
            let vals: Vec<Vec3> = read_vec3_accessor(&bin.accessors, &bin.views, &bin.buffers, out_acc)
                .unwrap_or_default()
                .into_iter()
                .map(Vec3::from)
                .collect();
            AnimationOutput::Scales(vals)
        }
        "weights" => {
            let vals = read_f32_scalar_accessor(&bin.accessors, &bin.views, &bin.buffers, out_acc).unwrap_or_default();
            let divisor = if interpolation == Interpolation::CubicSpline { times.len() * 3 } else { times.len() };
            let per_key = vals.len().checked_div(divisor).unwrap_or(0);
            AnimationOutput::MorphWeights { weights_per_key: per_key, values: vals }
        }
        _ => return None,
    };
    Some(GltfTrackDef { target_node, times, interpolation, output })
}
