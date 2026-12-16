//! Wavefront MTL 材质库解析与写出：
//! 支持 `Kd`、`Ks`/`Ns`（换算为 PBR 粗糙度）、`d`/`Tr`、`Ke`、`Ni`、`map_Kd`、`map_Bump`/`bump`/`norm`、`map_Ke`，
//! 以及 PBR 扩展键 `Pr`、`Pm`、`map_Pr`、`map_Pm`（自动合并为 G 粗糙度 / B 金属度贴图）。

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use aureole::{decode_srgb, encode_srgb};
use crate::pbr::{AlphaMode, Material3D, TextureData};

use super::{checked_lines, parse_finite_f32};

/// 解析后的单条 MTL 材质定义（纯 CPU，可在后台线程加载）
#[derive(Clone, Debug)]
pub struct MtlSurface {
    /// 材质名称
    pub name: String,
    /// PBR 材质参数（贴图编号在实例化进场景时绑定）
    pub mat: Material3D,
    /// 基础色贴图（`map_Kd`，sRGB）
    pub base_color_texture: Option<TextureData>,
    /// 金属度-粗糙度贴图（由 `map_Pr` / `map_Pm` 合成，线性）
    pub metallic_roughness_texture: Option<TextureData>,
    /// 切线空间法线贴图（`map_Bump` / `bump` / `norm`，线性）
    pub normal_texture: Option<TextureData>,
    /// 自发光贴图（`map_Ke`，sRGB）
    pub emissive_texture: Option<TextureData>,
}

/// 解析后的 MTL 材质库
#[derive(Clone, Debug, Default)]
pub struct MtlLibrary {
    /// 按材质名索引的材质定义表
    pub surfaces: BTreeMap<String, MtlSurface>,
}

/// 写出单个 MTL 材质时引用的外部贴图文件名
#[derive(Clone, Debug, Default)]
pub(crate) struct MtlTextureNames {
    pub(crate) map_kd: Option<String>,
    pub(crate) map_bump: Option<String>,
    pub(crate) map_pr: Option<String>,
    pub(crate) map_pm: Option<String>,
    pub(crate) map_ke: Option<String>,
}

#[derive(Clone, Debug)]
struct PendingMtl {
    name: String,
    mat: Material3D,
    has_explicit_pr: bool,
    map_kd: Option<String>,
    map_bump: Option<String>,
    map_pr: Option<String>,
    map_pm: Option<String>,
    map_ke: Option<String>,
}

impl PendingMtl {
    fn new(name: String) -> Self {
        let mut mat = Material3D::standard(aureole::Color::WHITE);
        mat.roughness = 0.5;
        mat.metallic = 0.0;
        Self {
            name,
            mat,
            has_explicit_pr: false,
            map_kd: None,
            map_bump: None,
            map_pr: None,
            map_pm: None,
            map_ke: None,
        }
    }

    fn finish(self, base_dir: Option<&Path>) -> MtlSurface {
        let base_color_texture = self.map_kd.as_deref().and_then(|p| load_texture_file(p, base_dir, true));
        let normal_texture = self.map_bump.as_deref().and_then(|p| load_texture_file(p, base_dir, false));
        let emissive_texture = self.map_ke.as_deref().and_then(|p| load_texture_file(p, base_dir, true));

        let pr_tex = self.map_pr.as_deref().and_then(|p| load_texture_file(p, base_dir, false));
        let pm_tex = self.map_pm.as_deref().and_then(|p| load_texture_file(p, base_dir, false));
        let metallic_roughness_texture = combine_roughness_metallic(pr_tex.as_ref(), pm_tex.as_ref());

        MtlSurface {
            name: self.name,
            mat: self.mat,
            base_color_texture,
            metallic_roughness_texture,
            normal_texture,
            emissive_texture,
        }
    }
}

impl MtlLibrary {
    /// 从 MTL 字节流解析材质库（`base_dir` 为空时不读取外部贴图）
    pub fn from_bytes(bytes: &[u8], base_dir: Option<&Path>) -> Result<Self, String> {
        let text = std::str::from_utf8(bytes).map_err(|e| format!("MTL 文件不是有效的 UTF-8：{e}"))?;
        Self::parse_str(text, base_dir)
    }

    /// 从磁盘文件加载 MTL 材质库
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref();
        let bytes = std::fs::read(path).map_err(|e| format!("读取 MTL `{}` 失败：{e}", path.display()))?;
        Self::from_bytes(&bytes, path.parent())
    }

    /// 解析 MTL 文本
    pub fn parse_str(text: &str, base_dir: Option<&Path>) -> Result<Self, String> {
        let mut surfaces = BTreeMap::new();
        let mut current: Option<PendingMtl> = None;

        for (line_no, line_res) in checked_lines(text).enumerate() {
            let raw = line_res?;
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split_whitespace();
            let Some(keyword) = parts.next() else { continue };
            let rest = line[keyword.len()..].trim();

            if keyword.eq_ignore_ascii_case("newmtl") {
                if let Some(prev) = current.take() {
                    let surf = prev.finish(base_dir);
                    surfaces.insert(surf.name.clone(), surf);
                }
                if rest.is_empty() {
                    return Err(format!("MTL 第 {} 行：`newmtl` 缺少名称", line_no + 1));
                }
                current = Some(PendingMtl::new(rest.to_owned()));
                continue;
            }

            let Some(cur) = current.as_mut() else {
                // 允许在首个 newmtl 前出现注释或无关声明；但对数值属性要求先声明材质名
                continue;
            };

            match keyword {
                "Kd" | "kd" => {
                    let rgb = parse_rgb(rest, line_no + 1, "Kd")?;
                    cur.mat.base_color[..3].copy_from_slice(&rgb.map(|c| decode_srgb(c.clamp(0.0, 1.0))));
                }
                "Ks" | "ks" => {
                    let rgb = parse_rgb(rest, line_no + 1, "Ks")?;
                    // 若未显式指定反射率，用 Ks 亮度近似 F0 基准
                    let lum = (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]).clamp(0.0, 1.0);
                    cur.mat.reflectance = (lum * 0.5 + 0.25).clamp(0.0, 1.0);
                }
                "Ns" | "ns" => {
                    let ns = parse_first_f32(rest, line_no + 1, "Ns")?;
                    if !cur.has_explicit_pr {
                        // Blinn-Phong 指数换算为 GGX 感知粗糙度
                        cur.mat.roughness = (2.0 / (ns.max(0.0) + 2.0)).sqrt().clamp(0.04, 1.0);
                    }
                }
                "d" => {
                    let d = parse_first_f32(rest, line_no + 1, "d")?.clamp(0.0, 1.0);
                    cur.mat.base_color[3] = d;
                    if d < 0.999 {
                        cur.mat.alpha_mode = AlphaMode::Blend;
                    }
                }
                "Tr" | "tr" => {
                    let tr = parse_first_f32(rest, line_no + 1, "Tr")?.clamp(0.0, 1.0);
                    let alpha = (1.0 - tr).clamp(0.0, 1.0);
                    cur.mat.base_color[3] = alpha;
                    if alpha < 0.999 {
                        cur.mat.alpha_mode = AlphaMode::Blend;
                    }
                }
                "Ke" | "ke" => {
                    let rgb = parse_rgb(rest, line_no + 1, "Ke")?;
                    cur.mat.emissive = [rgb[0].max(0.0), rgb[1].max(0.0), rgb[2].max(0.0)];
                }
                "Ni" | "ni" => {
                    let ior = parse_first_f32(rest, line_no + 1, "Ni")?;
                    cur.mat.ior = ior.clamp(1.0, 2.8);
                }
                "Pr" | "pr" => {
                    let pr = parse_first_f32(rest, line_no + 1, "Pr")?;
                    cur.mat.roughness = pr.clamp(0.04, 1.0);
                    cur.has_explicit_pr = true;
                }
                "Pm" | "pm" => {
                    let pm = parse_first_f32(rest, line_no + 1, "Pm")?;
                    cur.mat.metallic = pm.clamp(0.0, 1.0);
                }
                "map_Kd" | "map_kd" => {
                    let (path, _) = parse_map_directive(rest, line_no + 1)?;
                    if !path.is_empty() {
                        cur.map_kd = Some(path);
                    }
                }
                "map_Bump" | "map_bump" | "bump" | "norm" => {
                    let (path, bump_mult) = parse_map_directive(rest, line_no + 1)?;
                    if let Some(bm) = bump_mult {
                        cur.mat.normal_scale = bm;
                    }
                    if !path.is_empty() {
                        cur.map_bump = Some(path);
                    }
                }
                "map_Pr" | "map_pr" => {
                    let (path, _) = parse_map_directive(rest, line_no + 1)?;
                    if !path.is_empty() {
                        cur.map_pr = Some(path);
                    }
                }
                "map_Pm" | "map_pm" => {
                    let (path, _) = parse_map_directive(rest, line_no + 1)?;
                    if !path.is_empty() {
                        cur.map_pm = Some(path);
                    }
                }
                "map_Ke" | "map_ke" => {
                    let (path, _) = parse_map_directive(rest, line_no + 1)?;
                    if !path.is_empty() {
                        cur.map_ke = Some(path);
                    }
                }
                _ => {
                    // 忽略 Ka / illum / Tf / map_d 等其余非核心键
                }
            }
        }

        if let Some(last) = current {
            let surf = last.finish(base_dir);
            surfaces.insert(surf.name.clone(), surf);
        }
        Ok(Self { surfaces })
    }
}

/// 将材质列表序列化为 MTL 文本
pub(crate) fn format_mtl(entries: &[(String, Material3D, MtlTextureNames)]) -> String {
    let mut out = String::from("# Aureole MTL\n");
    for (name, mat, texs) in entries {
        let _ = writeln!(out, "\nnewmtl {name}");
        let [r, g, b, _] = mat.base_color;
        let [r, g, b] = [r, g, b].map(|c| encode_srgb(c.clamp(0.0, 1.0)));
        let _ = writeln!(out, "Kd {r:.6} {g:.6} {b:.6}");

        // 反推近似 Blinn-Phong Ns，同时写出精确 PBR 键 Pr / Pm
        let rough = mat.roughness.clamp(0.04, 1.0);
        let ns = (2.0 / (rough * rough) - 2.0).clamp(0.0, 1000.0);
        let _ = writeln!(out, "Ks 0.500000 0.500000 0.500000");
        let _ = writeln!(out, "Ns {ns:.4}");
        let _ = writeln!(out, "Pr {rough:.6}");
        let _ = writeln!(out, "Pm {:.6}", mat.metallic.clamp(0.0, 1.0));
        let _ = writeln!(out, "d {:.6}", mat.base_color[3].clamp(0.0, 1.0));
        if (mat.ior - 1.5).abs() > 1e-4 {
            let _ = writeln!(out, "Ni {:.6}", mat.ior);
        }
        if mat.emissive[0] > 0.0 || mat.emissive[1] > 0.0 || mat.emissive[2] > 0.0 {
            let _ = writeln!(out, "Ke {:.6} {:.6} {:.6}", mat.emissive[0], mat.emissive[1], mat.emissive[2]);
        }
        if let Some(p) = &texs.map_kd {
            let _ = writeln!(out, "map_Kd {p}");
        }
        if let Some(p) = &texs.map_bump {
            if (mat.normal_scale - 1.0).abs() > 1e-4 {
                let _ = writeln!(out, "map_Bump -bm {:.4} {p}", mat.normal_scale);
            } else {
                let _ = writeln!(out, "map_Bump {p}");
            }
        }
        if let Some(p) = &texs.map_pr {
            let _ = writeln!(out, "map_Pr {p}");
        }
        if let Some(p) = &texs.map_pm {
            let _ = writeln!(out, "map_Pm {p}");
        }
        if let Some(p) = &texs.map_ke {
            let _ = writeln!(out, "map_Ke {p}");
        }
    }
    out
}

fn parse_first_f32(rest: &str, line_no: usize, key: &str) -> Result<f32, String> {
    let tok = rest.split_whitespace().next().ok_or_else(|| format!("MTL 第 {line_no} 行：`{key}` 缺少数值"))?;
    parse_finite_f32(tok, &format!("MTL 第 {line_no} 行 `{key}`"))
}

fn parse_rgb(rest: &str, line_no: usize, key: &str) -> Result<[f32; 3], String> {
    let mut iter = rest.split_whitespace();
    let r = iter.next().ok_or_else(|| format!("MTL 第 {line_no} 行：`{key}` 缺少 R 分量"))?;
    let r = parse_finite_f32(r, &format!("MTL 第 {line_no} 行 `{key}`"))?;
    let g = match iter.next() {
        Some(t) => parse_finite_f32(t, &format!("MTL 第 {line_no} 行 `{key}`"))?,
        None => r,
    };
    let b = match iter.next() {
        Some(t) => parse_finite_f32(t, &format!("MTL 第 {line_no} 行 `{key}`"))?,
        None => g,
    };
    Ok([r, g, b])
}

/// 解析 `map_*` 行中的可选参数（如 `-bm 1.5`、`-s 1 1 1`）与最终文件路径
fn parse_map_directive(rest: &str, line_no: usize) -> Result<(String, Option<f32>), String> {
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    let mut i = 0usize;
    let mut bump_mult = None;
    while i < tokens.len() && tokens[i].starts_with('-') {
        match tokens[i] {
            "-bm" => {
                let val_tok = tokens.get(i + 1).ok_or_else(|| format!("MTL 第 {line_no} 行：`-bm` 缺少数值"))?;
                bump_mult = Some(parse_finite_f32(val_tok, &format!("MTL 第 {line_no} 行 `-bm`"))?);
                i += 2;
            }
            "-blendu" | "-blendv" | "-cc" | "-clamp" | "-imfchan" | "-texres" => {
                i += 2;
            }
            "-mm" => {
                i += 3;
            }
            "-o" | "-s" | "-t" => {
                i += 1;
                let mut skipped = 0;
                while skipped < 3 && i < tokens.len() && tokens[i].parse::<f32>().is_ok() {
                    i += 1;
                    skipped += 1;
                }
            }
            _ => break,
        }
    }
    if i >= tokens.len() {
        return Ok((String::new(), bump_mult));
    }
    Ok((tokens[i..].join(" "), bump_mult))
}

fn load_texture_file(rel_path: &str, base_dir: Option<&Path>, srgb: bool) -> Option<TextureData> {
    let dir = base_dir?;
    // 兼容 Windows 风格反斜杠路径
    let normalized = rel_path.replace('\\', "/");
    let full = dir.join(normalized);
    TextureData::from_file(&full, srgb).ok()
}

/// 将独立的 `map_Pr`（粗糙度）与 `map_Pm`（金属度）合成为 glTF 约定贴图（G=粗糙度、B=金属度）
fn combine_roughness_metallic(pr: Option<&TextureData>, pm: Option<&TextureData>) -> Option<TextureData> {
    let (w, h) = match (pr, pm) {
        (Some(a), Some(b)) => (a.width.max(b.width), a.height.max(b.height)),
        (Some(a), None) => (a.width, a.height),
        (None, Some(b)) => (b.width, b.height),
        (None, None) => return None,
    };
    let pixel_count = (w as usize).checked_mul(h as usize)?;
    let byte_count = pixel_count.checked_mul(4)?;
    let mut out = vec![255u8; byte_count];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let dst = (y * w as usize + x) * 4;
            let g = pr.map_or(255u8, |t| sample_channel_nearest(t, x, y, w, h, 1));
            let b = pm.map_or(255u8, |t| sample_channel_nearest(t, x, y, w, h, 2));
            out[dst] = 255;
            out[dst + 1] = g;
            out[dst + 2] = b;
            out[dst + 3] = 255;
        }
    }
    Some(TextureData::new(w, h, out, false))
}

fn sample_channel_nearest(tex: &TextureData, x: usize, y: usize, out_w: u32, out_h: u32, preferred_ch: usize) -> u8 {
    let sx = (x * tex.width as usize / out_w.max(1) as usize).min(tex.width.saturating_sub(1) as usize);
    let sy = (y * tex.height as usize / out_h.max(1) as usize).min(tex.height.saturating_sub(1) as usize);
    let idx = (sy * tex.width as usize + sx) * 4;
    tex.rgba.get(idx + preferred_ch).or_else(|| tex.rgba.get(idx)).copied().unwrap_or(255)
}
