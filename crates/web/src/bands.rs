//! 分块 Worker 只接收本帧显示列表、图集增量和物理行号，不复制 UI 树。
//! 头部为 12 个 u32。层、图元、裁剪和渐变按原 POD 格式，纹理指令与 GPU 共用。
use super::Snapshot;
use cpu::{Region, Renderer};
use scene::{
    AtlasKind, AtlasUpdate, BlendMode, Color, DisplayList, Group, ImageData, ImageEncoding,
    ImageLevel, ImageUpdate, QuadEffect, Viewport,
};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;

const VERSION: u32 = 1;
// 仅自动调度在同一批有序 Worker 上使用。完整包始终能独立建立场景。
const REUSE_GEOMETRY: u32 = 2;
const INVALID: &str = "无效的 CPU 分块数据";

pub(super) fn packet(
    snapshot: &Snapshot,
    previous: Option<&Snapshot>,
    v: Viewport,
    atlas: &[AtlasUpdate],
) -> Result<Vec<u8>, String> {
    let list = &snapshot.list;
    if list.extended
        || list.groups.iter().any(|g| {
            g.blur != 0. || g.filter != 0 || g.mask.is_some() || g.blend != BlendMode::Normal
        })
    {
        return Err("分块渲染不支持扩展色域、滤镜、遮罩和特殊混合".into());
    }
    let reuse = previous.is_some_and(|p| {
        let old = &p.list;
        std::sync::Arc::ptr_eq(list, old)
            || (old.groups == list.groups
                && old.quad_effects == list.quad_effects
                && old.clips == list.clips
                && old.quads == list.quads)
    });
    let header = [
        if reuse { REUSE_GEOMETRY } else { VERSION },
        v.width,
        v.height,
        v.scale_factor.to_bits(),
        u32::from_le_bytes(snapshot.background.0),
        snapshot.layers.len() as u32,
        list.quads.len() as u32,
        list.clips.len() as u32,
        list.gradients.len() as u32,
        list.groups.len() as u32,
        list.quad_effects.len() as u32,
        list.animated as u32,
    ];
    let mut bytes = bytemuck::cast_slice(&header).to_vec();
    bytes.extend_from_slice(bytemuck::cast_slice(&snapshot.layers));
    if reuse {
        bytes.extend_from_slice(bytemuck::cast_slice(&list.gradients));
        super::gpu::updates(&mut bytes, atlas)?;
        return Ok(bytes);
    }
    bytes.extend_from_slice(bytemuck::cast_slice(&list.quads));
    bytes.extend_from_slice(bytemuck::cast_slice(&list.clips));
    bytes.extend_from_slice(bytemuck::cast_slice(&list.gradients));
    for g in &list.groups {
        bytes.extend_from_slice(bytemuck::cast_slice(&[
            g.quads.start,
            g.quads.end,
            g.layers.start,
            g.layers.end,
            g.clip,
            g.key as u32,
            (g.key >> 32) as u32,
        ]));
    }
    for e in &list.quad_effects {
        let QuadEffect::Image { quad, texture } = *e else {
            return Err("分块渲染不支持自定义图元".into());
        };
        bytes.extend_from_slice(bytemuck::cast_slice(&[quad, texture]));
    }
    super::gpu::updates(&mut bytes, atlas)?;
    Ok(bytes)
}

fn take<'a>(bytes: &mut &'a [u8], len: usize) -> Result<&'a [u8], String> {
    let (data, rest) = bytes.split_at_checked(len).ok_or(INVALID)?;
    *bytes = rest;
    Ok(data)
}
fn read<T: bytemuck::Pod>(bytes: &mut &[u8]) -> Result<T, String> {
    Ok(bytemuck::pod_read_unaligned(take(bytes, size_of::<T>())?))
}
fn array<T: bytemuck::Pod>(bytes: &mut &[u8], n: u32, out: &mut Vec<T>) -> Result<(), String> {
    let len = (n as usize).checked_mul(size_of::<T>()).ok_or(INVALID)?;
    let data = take(bytes, len)?;
    out.resize(n as usize, T::zeroed());
    bytemuck::cast_slice_mut(out).copy_from_slice(data);
    Ok(())
}

fn textures(mut bytes: &[u8]) -> Result<Vec<AtlasUpdate>, String> {
    let mut updates = vec![];
    while !bytes.is_empty() {
        let [id, op, x, y, w, h, len]: [u32; 7] = read(&mut bytes)?;
        let pixels = take(&mut bytes, len as usize)?;
        take(&mut bytes, ((4 - len % 4) % 4) as usize)?;
        let image = || {
            std::sync::Arc::new(ImageData {
                size: [w, h],
                encoding: ImageEncoding::Srgb8,
                levels: vec![ImageLevel {
                    width: w,
                    height: h,
                    pixels: pixels.to_vec(),
                }],
            })
        };
        let update = match (id, op) {
            (0..=2, 0..=1) => {
                let kind = [AtlasKind::Mask, AtlasKind::Color, AtlasKind::Path][id as usize];
                if op == 0 {
                    AtlasUpdate::Reset { kind, size: w }
                } else {
                    AtlasUpdate::Upload {
                        kind,
                        x,
                        y,
                        width: w,
                        height: h,
                        pixels: pixels.to_vec(),
                    }
                }
            }
            (3, 0) => AtlasUpdate::Image(ImageUpdate::ResetAtlas { size: w }),
            (3, 1) => AtlasUpdate::Image(ImageUpdate::Atlas {
                x,
                y,
                image: image(),
            }),
            // 独立图片的第 0 级覆盖整张纹理，收到像素时一次性创建或替换。
            (4.., 0) => continue,
            (4.., 1) => AtlasUpdate::Image(ImageUpdate::Write {
                id: id - 4,
                image: image(),
            }),
            (4.., 2) => AtlasUpdate::Image(ImageUpdate::Release { id: id - 4 }),
            _ => return Err(INVALID.into()),
        };
        updates.push(update);
    }
    Ok(updates)
}

/// 一个水平分块的渲染器，跨帧保留纹理。每个 Worker 仅持有一个实例。
#[derive(Default)]
#[cfg_attr(target_arch = "wasm32", wasm_bindgen)]
pub struct BandRenderer {
    renderer: Renderer,
    scene: DisplayList,
    layers: Vec<scene::LayerTransform>,
    ready: bool,
    pixels: Vec<u8>,
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen)]
impl BandRenderer {
    /// 按分块数分配原有的图层缓存预算。
    #[cfg_attr(target_arch = "wasm32", wasm_bindgen(constructor))]
    pub fn new(count: u32) -> Self {
        let mut renderer = Renderer::default();
        renderer.set_cache_budget(cpu::DEFAULT_CACHE_BUDGET / count.max(1) as usize);
        Self {
            renderer,
            ..Default::default()
        }
    }

    /// 对同一帧的指令只处理给定范围的物理行。
    pub fn render(&mut self, bytes: &[u8], top: u32, bottom: u32) -> Result<Vec<u8>, String> {
        self.draw(bytes, top, bottom)?;
        Ok(std::mem::take(&mut self.pixels))
    }
    fn draw(&mut self, bytes: &[u8], top: u32, bottom: u32) -> Result<(), String> {
        let mut input = bytes;
        let [
            version,
            width,
            height,
            s,
            bg,
            nl,
            nq,
            nc,
            ng,
            groups,
            effects,
            animated,
        ]: [u32; 12] = read(&mut input)?;
        if !matches!(version, VERSION | REUSE_GEOMETRY)
            || width == 0
            || top >= bottom
            || bottom > height
            || width.saturating_mul(height) > 16 * 1024 * 1024
        {
            return Err(INVALID.into());
        }
        let viewport = Viewport {
            width,
            height,
            scale_factor: f32::from_bits(s),
        };
        let list = &mut self.scene;
        if version == REUSE_GEOMETRY
            && (!self.ready
                || list.quads.len() != nq as usize
                || list.clips.len() != nc as usize
                || list.groups.len() != groups as usize
                || list.quad_effects.len() != effects as usize)
        {
            return Err(INVALID.into());
        }
        self.ready = false;
        array(&mut input, nl, &mut self.layers)?;
        if version == VERSION {
            array(&mut input, nq, &mut list.quads)?;
            array(&mut input, nc, &mut list.clips)?;
            list.groups.clear();
            list.quad_effects.clear();
        }
        array(&mut input, ng, &mut list.gradients)?;
        list.animated = animated != 0;
        if version == VERSION {
            for _ in 0..groups {
                let [first, end, layer, stop, clip, lo, hi]: [u32; 7] = read(&mut input)?;
                list.groups.push(Group {
                    quads: first..end,
                    layers: layer..stop,
                    clip,
                    key: u64::from(lo) | (u64::from(hi) << 32),
                    ..Default::default()
                });
            }
            for _ in 0..effects {
                let [quad, texture]: [u32; 2] = read(&mut input)?;
                list.quad_effects.push(QuadEffect::Image { quad, texture });
            }
        }
        self.renderer
            .apply_atlas(&textures(input)?)
            .map_err(|e| e.to_string())?;
        self.renderer
            .render_region_into(
                list,
                &self.layers,
                viewport,
                Color(bg.to_le_bytes()),
                Region {
                    left: 0,
                    top,
                    right: width,
                    bottom,
                },
                &mut self.pixels,
            )
            .map_err(|e| e.to_string())?;
        self.ready = true;
        Ok(())
    }
    /// 同步写入可转移的像素缓冲。借用的切片仅在 putPatch 调用中有效。
    #[cfg(target_arch = "wasm32")]
    pub fn render_to(
        &mut self,
        bytes: &[u8],
        top: u32,
        bottom: u32,
        sink: &super::PatchSink,
    ) -> Result<(), JsValue> {
        self.draw(bytes, top, bottom)?;
        let pixels = &self.pixels;
        let height = bottom - top;
        let width = pixels.len() as u32 / height / 4;
        sink.put_patch(pixels, 0, top, width, height)
    }

    /// 分组缓存命中、未中、字节数及其中仅修补渐变的次数。
    pub fn stats(&self) -> Vec<u32> {
        let stats = self.renderer.cache_stats();
        vec![
            stats.hits as u32,
            stats.misses as u32,
            stats.bytes as u32,
            stats.repairs as u32,
        ]
    }
}
