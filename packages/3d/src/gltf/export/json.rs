//! glTF 2.0 导出文档的 JSON 序列化、材质扩展写出与数值转义工具。

use std::fmt::Write as _;

use crate::pbr::AlphaMode;

use super::super::KEY_MAT_REF;
use super::*;

impl ExportDoc {
    pub(super) fn serialize_json(
        &self,
        views: &[ExportBufferView],
        images: &[ExportImageRef],
        buffer_desc: Option<(Option<&str>, usize)>,
    ) -> String {
        let mut out = String::with_capacity(4096);
        out.push_str(r#"{"asset":{"version":"2.0","generator":"aureole-3d"}"#);

        if !self.extensions_used.is_empty() {
            out.push_str(r#","extensionsUsed":["#);
            for (i, ext) in self.extensions_used.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_str(&mut out, ext);
            }
            out.push(']');
        }

        out.push_str(r#","scene":0,"scenes":[{"nodes":["#);
        for (i, &r) in self.root_nodes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{r}");
        }
        out.push_str("]}]");

        if !self.nodes.is_empty() {
            out.push_str(r#","nodes":["#);
            for (i, n) in self.nodes.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('{');
                let mut first = true;
                let mut sep = |s: &mut String| {
                    if !first {
                        s.push(',');
                    }
                    first = false;
                };
                if !n.name.is_empty() {
                    sep(&mut out);
                    out.push_str(r#""name":"#);
                    write_json_str(&mut out, &n.name);
                }
                if n.translation.x != 0.0 || n.translation.y != 0.0 || n.translation.z != 0.0 {
                    sep(&mut out);
                    out.push_str(r#""translation":["#);
                    write_f64(&mut out, n.translation.x);
                    out.push(',');
                    write_f64(&mut out, n.translation.y);
                    out.push(',');
                    write_f64(&mut out, n.translation.z);
                    out.push(']');
                }
                let q = n.rotation.normalize();
                if (q.x).abs() > 1e-7 || (q.y).abs() > 1e-7 || (q.z).abs() > 1e-7 || (q.w - 1.0).abs() > 1e-7 {
                    sep(&mut out);
                    out.push_str(r#""rotation":["#);
                    write_f32(&mut out, q.x);
                    out.push(',');
                    write_f32(&mut out, q.y);
                    out.push(',');
                    write_f32(&mut out, q.z);
                    out.push(',');
                    write_f32(&mut out, q.w);
                    out.push(']');
                }
                if (n.scale.x - 1.0).abs() > 1e-7 || (n.scale.y - 1.0).abs() > 1e-7 || (n.scale.z - 1.0).abs() > 1e-7 {
                    sep(&mut out);
                    out.push_str(r#""scale":["#);
                    write_f32(&mut out, n.scale.x);
                    out.push(',');
                    write_f32(&mut out, n.scale.y);
                    out.push(',');
                    write_f32(&mut out, n.scale.z);
                    out.push(']');
                }
                if !n.children.is_empty() {
                    sep(&mut out);
                    out.push_str(r#""children":["#);
                    for (ci, &c) in n.children.iter().enumerate() {
                        if ci > 0 {
                            out.push(',');
                        }
                        let _ = write!(out, "{c}");
                    }
                    out.push(']');
                }
                if let Some(m) = n.mesh {
                    sep(&mut out);
                    let _ = write!(out, r#""mesh":{m}"#);
                }
                if let Some(sk) = n.skin {
                    sep(&mut out);
                    let _ = write!(out, r#""skin":{sk}"#);
                }
                if !n.weights.is_empty() {
                    sep(&mut out);
                    out.push_str(r#""weights":["#);
                    for (wi, &w) in n.weights.iter().enumerate() {
                        if wi > 0 {
                            out.push(',');
                        }
                        write_f32(&mut out, w);
                    }
                    out.push(']');
                }
                if let Some(cam) = n.camera {
                    sep(&mut out);
                    let _ = write!(out, r#""camera":{cam}"#);
                }
                if let Some(light) = n.light {
                    sep(&mut out);
                    let _ = write!(out, r#""extensions":{{"KHR_lights_punctual":{{"light":{light}}}}}"#);
                }
                out.push('}');
            }
            out.push(']');
        }

        if !self.meshes.is_empty() {
            out.push_str(r#","meshes":["#);
            for (i, m) in self.meshes.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(r#"{"name":"#);
                write_json_str(&mut out, &m.name);
                out.push_str(r#","primitives":[{"attributes":{"POSITION":"#);
                let _ = write!(out, r#"{},"NORMAL":{},"TANGENT":{},"TEXCOORD_0":{}"#, m.pos_acc, m.norm_acc, m.tangent_acc, m.uv_acc);
                if let Some(c) = m.color_acc {
                    let _ = write!(out, r#","COLOR_0":{c}"#);
                }
                if let (Some(j), Some(w)) = (m.joints_acc, m.weights_acc) {
                    let _ = write!(out, r#","JOINTS_0":{j},"WEIGHTS_0":{w}"#);
                }
                let _ = write!(out, r#"}},"indices":{}"#, m.indices_acc);
                if let Some(mi) = m.mat_idx {
                    let _ = write!(out, r#","{KEY_MAT_REF}":{mi}"#);
                }
                if !m.targets.is_empty() {
                    out.push_str(r#","targets":["#);
                    for (ti, t) in m.targets.iter().enumerate() {
                        if ti > 0 {
                            out.push(',');
                        }
                        let _ = write!(out, r#"{{"POSITION":{}"#, t.pos_acc);
                        if let Some(na) = t.norm_acc {
                            let _ = write!(out, r#","NORMAL":{na}"#);
                        }
                        out.push('}');
                    }
                    out.push(']');
                }
                out.push_str("}]}");
            }
            out.push(']');
        }

        if !self.materials.is_empty() {
            out.push_str(r#","materials":["#);
            for (i, em) in self.materials.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_surface_json(&mut out, em);
            }
            out.push(']');
        }

        if !images.is_empty() {
            // 像素画材质的贴图：放大时取最近的像素
            let nearest = |image: usize| {
                let uses = |m: &ExportMaterial| [m.base_color_tex, m.mr_tex, m.normal_tex, m.occlusion_tex, m.emissive_tex].contains(&Some(image));
                self.materials.iter().any(|m| m.mat.pixelated && uses(m))
            };
            if (0..images.len()).any(nearest) {
                out.push_str(r#","samplers":[{"magFilter":9728,"minFilter":9987}]"#);
            }
            out.push_str(r#","textures":["#);
            for i in 0..images.len() {
                if i > 0 {
                    out.push(',');
                }
                let sampler = if nearest(i) { r#","sampler":0"# } else { "" };
                let _ = write!(out, r#"{{"source":{i}{sampler}}}"#);
            }
            out.push_str(r#"],"images":["#);
            for (i, img) in images.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                match img {
                    ExportImageRef::BufferView(bv) => {
                        let _ = write!(out, r#"{{"bufferView":{bv},"mimeType":"image/png"}}"#);
                    }
                    ExportImageRef::Uri(uri) => {
                        out.push_str(r#"{"uri":"#);
                        write_json_str(&mut out, uri);
                        out.push_str(r#","mimeType":"image/png"}"#);
                    }
                }
            }
            out.push(']');
        }

        if !self.skins.is_empty() {
            out.push_str(r#","skins":["#);
            for (i, sk) in self.skins.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(r#"{"joints":["#);
                for (ji, &j) in sk.joints.iter().enumerate() {
                    if ji > 0 {
                        out.push(',');
                    }
                    let _ = write!(out, "{j}");
                }
                let _ = write!(out, r#"],"inverseBindMatrices":{}}}"#, sk.ibm_acc);
            }
            out.push(']');
        }

        if !self.animations.is_empty() {
            out.push_str(r#","animations":["#);
            for (i, anim) in self.animations.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(r#"{"name":"#);
                write_json_str(&mut out, &anim.name);
                out.push_str(r#","samplers":["#);
                for (si, sp) in anim.samplers.iter().enumerate() {
                    if si > 0 {
                        out.push(',');
                    }
                    let _ = write!(out, r#"{{"input":{},"output":{},"interpolation":"{}"}}"#, sp.input_acc, sp.output_acc, sp.interpolation);
                }
                out.push_str(r#"],"channels":["#);
                for (ci, ch) in anim.channels.iter().enumerate() {
                    if ci > 0 {
                        out.push(',');
                    }
                    let _ = write!(
                        out,
                        r#"{{"sampler":{},"target":{{"node":{},"path":"{}"}}}}"#,
                        ch.sampler, ch.target_node, ch.path
                    );
                }
                out.push_str("]}");
            }
            out.push(']');
        }

        if !self.cameras.is_empty() {
            out.push_str(r#","cameras":["#);
            for (i, cam) in self.cameras.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                match *cam {
                    Projection3D::Perspective { fov_y, near } => {
                        out.push_str(r#"{"type":"perspective","perspective":{"yfov":"#);
                        write_f32(&mut out, fov_y.max(1e-3));
                        out.push_str(r#","znear":"#);
                        write_f32(&mut out, near.max(1e-4));
                        out.push_str("}}");
                    }
                    Projection3D::Orthographic { half_height, near, far } => {
                        out.push_str(r#"{"type":"orthographic","orthographic":{"xmag":"#);
                        write_f32(&mut out, half_height.max(1e-4));
                        out.push_str(r#","ymag":"#);
                        write_f32(&mut out, half_height.max(1e-4));
                        out.push_str(r#","znear":"#);
                        write_f32(&mut out, near);
                        out.push_str(r#","zfar":"#);
                        write_f32(&mut out, far.max(near + 1e-3));
                        out.push_str("}}");
                    }
                }
            }
            out.push(']');
        }

        if !self.lights.is_empty() {
            out.push_str(r#","extensions":{"KHR_lights_punctual":{"lights":["#);
            for (i, light) in self.lights.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                match *light {
                    ExportLight::Directional(d) => {
                        out.push_str(r#"{"type":"directional","color":["#);
                        write_f32_arr3(&mut out, d.color);
                        out.push_str(r#"],"intensity":"#);
                        write_f32(&mut out, d.intensity.max(0.0));
                        out.push('}');
                    }
                    ExportLight::Point(p) => {
                        out.push_str(r#"{"type":"point","color":["#);
                        write_f32_arr3(&mut out, p.color);
                        out.push_str(r#"],"intensity":"#);
                        write_f32(&mut out, p.intensity.max(0.0));
                        out.push_str(r#","range":"#);
                        write_f32(&mut out, p.range.max(0.01));
                        out.push('}');
                    }
                    ExportLight::Spot(s) => {
                        out.push_str(r#"{"type":"spot","color":["#);
                        write_f32_arr3(&mut out, s.color);
                        out.push_str(r#"],"intensity":"#);
                        write_f32(&mut out, s.intensity.max(0.0));
                        out.push_str(r#","range":"#);
                        write_f32(&mut out, s.range.max(0.01));
                        out.push_str(r#","spot":{"innerConeAngle":"#);
                        write_f32(&mut out, s.inner_angle);
                        out.push_str(r#","outerConeAngle":"#);
                        write_f32(&mut out, s.outer_angle);
                        out.push_str("}}");
                    }
                }
            }
            out.push_str("]}}");
        }

        if !self.accessors.is_empty() {
            out.push_str(r#","accessors":["#);
            for (i, acc) in self.accessors.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(
                    out,
                    r#"{{"bufferView":{},"componentType":{},"count":{},"type":"{}""#,
                    acc.buffer_view, acc.component_type, acc.count, acc.kind
                );
                if let Some(min) = &acc.min {
                    out.push_str(r#","min":["#);
                    for (k, &v) in min.iter().enumerate() {
                        if k > 0 {
                            out.push(',');
                        }
                        write_f32(&mut out, v);
                    }
                    out.push(']');
                }
                if let Some(max) = &acc.max {
                    out.push_str(r#","max":["#);
                    for (k, &v) in max.iter().enumerate() {
                        if k > 0 {
                            out.push(',');
                        }
                        write_f32(&mut out, v);
                    }
                    out.push(']');
                }
                out.push('}');
            }
            out.push(']');
        }

        if !views.is_empty() {
            out.push_str(r#","bufferViews":["#);
            for (i, bv) in views.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, r#"{{"buffer":0,"byteOffset":{},"byteLength":{}"#, bv.byte_offset, bv.byte_length);
                if let Some(t) = bv.target {
                    let _ = write!(out, r#","target":{t}"#);
                }
                out.push('}');
            }
            out.push(']');
        }

        if let Some((uri, byte_length)) = buffer_desc {
            out.push_str(r#","buffers":[{"byteLength":"#);
            let _ = write!(out, "{byte_length}");
            if let Some(u) = uri {
                out.push_str(r#","uri":"#);
                write_json_str(&mut out, u);
            }
            out.push_str("}]");
        }

        out.push('}');
        out
    }
}

pub(super) fn has_volume_ext(mat: &Material3D) -> bool {
    mat.transmission > 0.0
        || (mat.thickness - 0.5).abs() > 1e-5
        || (mat.attenuation_color[0] - 1.0).abs() > 1e-5
        || (mat.attenuation_color[1] - 1.0).abs() > 1e-5
        || (mat.attenuation_color[2] - 1.0).abs() > 1e-5
}

pub(super) fn has_uv_transform(mat: &Material3D) -> bool {
    (mat.uv_scale[0] - 1.0).abs() > 1e-5
        || (mat.uv_scale[1] - 1.0).abs() > 1e-5
        || mat.uv_offset[0].abs() > 1e-5
        || mat.uv_offset[1].abs() > 1e-5
        || mat.uv_rotation.abs() > 1e-5
}

fn write_uv_transform_ext(out: &mut String, mat: &Material3D) {
    if !has_uv_transform(mat) {
        return;
    }
    out.push_str(r#","extensions":{"KHR_texture_transform":{"scale":["#);
    write_f32(out, mat.uv_scale[0]);
    out.push(',');
    write_f32(out, mat.uv_scale[1]);
    out.push_str(r#"],"offset":["#);
    write_f32(out, mat.uv_offset[0]);
    out.push(',');
    write_f32(out, mat.uv_offset[1]);
    out.push_str(r#"],"rotation":"#);
    write_f32(out, mat.uv_rotation);
    out.push_str("}}");
}

fn write_surface_json(out: &mut String, em: &ExportMaterial) {
    let mat = &em.mat;
    out.push_str(r#"{"pbrMetallicRoughness":{"baseColorFactor":["#);
    for (k, &c) in mat.base_color.iter().enumerate() {
        if k > 0 {
            out.push(',');
        }
        write_f32(out, c);
    }
    out.push_str(r#"],"metallicFactor":"#);
    write_f32(out, mat.metallic.clamp(0.0, 1.0));
    out.push_str(r#","roughnessFactor":"#);
    write_f32(out, mat.roughness.clamp(0.04, 1.0));
    if let Some(ti) = em.base_color_tex {
        let _ = write!(out, r#","baseColorTexture":{{"index":{ti}"#);
        write_uv_transform_ext(out, mat);
        out.push('}');
    }
    if let Some(ti) = em.mr_tex {
        let _ = write!(out, r#","metallicRoughnessTexture":{{"index":{ti}}}"#);
    }
    out.push('}');

    if let Some(ti) = em.normal_tex {
        let _ = write!(out, r#","normalTexture":{{"index":{ti},"scale":"#);
        write_f32(out, mat.normal_scale);
        out.push('}');
    }
    if let Some(ti) = em.occlusion_tex {
        let _ = write!(out, r#","occlusionTexture":{{"index":{ti},"strength":"#);
        write_f32(out, mat.occlusion_strength.clamp(0.0, 1.0));
        out.push('}');
    }
    if let Some(ti) = em.emissive_tex {
        let _ = write!(out, r#","emissiveTexture":{{"index":{ti}"#);
        write_uv_transform_ext(out, mat);
        out.push('}');
    }

    let max_em = mat.emissive[0].max(mat.emissive[1]).max(mat.emissive[2]);
    let emissive_strength = if max_em > 1.0 { Some(max_em) } else { None };
    if max_em > 0.0 {
        let factor = if let Some(strength) = emissive_strength {
            [mat.emissive[0] / strength, mat.emissive[1] / strength, mat.emissive[2] / strength]
        } else {
            mat.emissive
        };
        out.push_str(r#","emissiveFactor":["#);
        write_f32_arr3(out, factor);
        out.push(']');
    }

    match mat.alpha_mode {
        AlphaMode::Opaque => {}
        AlphaMode::Mask(cutoff) => {
            out.push_str(r#","alphaMode":"MASK","alphaCutoff":"#);
            write_f32(out, cutoff);
        }
        AlphaMode::Blend => {
            out.push_str(r#","alphaMode":"BLEND""#);
        }
    }
    if mat.double_sided {
        out.push_str(r#","doubleSided":true"#);
    }

    let mut exts: Vec<String> = Vec::new();
    if let Some(strength) = emissive_strength {
        let mut s = String::from(r#""KHR_materials_emissive_strength":{"emissiveStrength":"#);
        write_f32(&mut s, strength);
        s.push('}');
        exts.push(s);
    }
    if mat.clearcoat > 0.0 {
        let mut s = String::from(r#""KHR_materials_clearcoat":{"clearcoatFactor":"#);
        write_f32(&mut s, mat.clearcoat.clamp(0.0, 1.0));
        s.push_str(r#","clearcoatRoughnessFactor":"#);
        write_f32(&mut s, mat.clearcoat_roughness.clamp(0.04, 1.0));
        s.push('}');
        exts.push(s);
    }
    if mat.transmission > 0.0 {
        let mut s = String::from(r#""KHR_materials_transmission":{"transmissionFactor":"#);
        write_f32(&mut s, mat.transmission.clamp(0.0, 1.0));
        s.push('}');
        exts.push(s);
    }
    if (mat.ior - 1.5).abs() > 1e-5 {
        let mut s = String::from(r#""KHR_materials_ior":{"ior":"#);
        write_f32(&mut s, mat.ior.clamp(1.0, 2.8));
        s.push('}');
        exts.push(s);
    }
    if has_volume_ext(mat) {
        let mut s = String::from(r#""KHR_materials_volume":{"thicknessFactor":"#);
        write_f32(&mut s, mat.thickness.clamp(0.0, 10.0));
        s.push_str(r#","attenuationColor":["#);
        write_f32_arr3(&mut s, mat.attenuation_color);
        s.push_str("]}");
        exts.push(s);
    }
    if mat.unlit {
        exts.push(r#""KHR_materials_unlit":{}"#.to_owned());
    }

    if !exts.is_empty() {
        out.push_str(r#","extensions":{"#);
        for (i, e) in exts.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(e);
        }
        out.push('}');
    }
    out.push('}');
}

#[inline]
pub(super) fn sanitize_f32(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn write_f32(out: &mut String, v: f32) {
    let f = sanitize_f32(v);
    if f == 0.0 {
        out.push('0');
    } else {
        let _ = write!(out, "{f}");
    }
}

fn write_f64(out: &mut String, v: f64) {
    let f = if v.is_finite() { v } else { 0.0 };
    if f == 0.0 {
        out.push('0');
    } else {
        let _ = write!(out, "{f}");
    }
}

fn write_f32_arr3(out: &mut String, arr: [f32; 3]) {
    write_f32(out, arr[0]);
    out.push(',');
    write_f32(out, arr[1]);
    out.push(',');
    write_f32(out, arr[2]);
}

fn write_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str(r#"\""#),
            '\\' => out.push_str(r#"\\"#),
            '\n' => out.push_str(r#"\n"#),
            '\r' => out.push_str(r#"\r"#),
            '\t' => out.push_str(r#"\t"#),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
