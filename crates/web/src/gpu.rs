//! WASM 和浏览器 GPU 的帧协议。所有偏移均按四字节对齐，图元和层保持原生布局。
//! 版本、场景是否更新、各段长度、视口和底色占 64 字节；图集命令在末尾。
use super::Snapshot;
use scene::{
    AtlasKind, AtlasUpdate, BlendMode, ImageEncoding, ImageUpdate, LayerTransform, Quad,
    QuadEffect, Viewport,
};
use std::sync::Arc;

const VERSION: u32 = 1;
const GROUP: u32 = 3; // quad.wgsl 的 GROUP
const _: () = {
    assert!(size_of::<Quad>() == 112);
    assert!(size_of::<LayerTransform>() == 48);
    assert!(size_of::<scene::Clip>() == 64);
};

fn page(kind: AtlasKind) -> u32 {
    match kind {
        AtlasKind::Mask => 0,
        AtlasKind::Color => 1,
        AtlasKind::Path => 2,
    }
}

// 命令头为纹理编号、动作（重建、写入、销毁）、矩形和数据长度。
// 编号 0..=3 为固定图集，4 之后为独立图片。
fn texture(out: &mut Vec<u8>, id: u32, op: u32, rect: [u32; 4], bytes: &[u8]) {
    let [x, y, w, h] = rect;
    out.extend_from_slice(bytemuck::cast_slice(&[
        id,
        op,
        x,
        y,
        w,
        h,
        bytes.len() as u32,
    ]));
    out.extend_from_slice(bytes);
    out.resize(out.len().next_multiple_of(4), 0);
}

pub(super) fn updates(out: &mut Vec<u8>, atlas: &[AtlasUpdate]) -> Result<(), String> {
    for update in atlas {
        match update {
            AtlasUpdate::Reset { kind, size } => {
                texture(out, page(*kind), 0, [0, 0, *size, *size], &[])
            }
            AtlasUpdate::Upload {
                kind,
                x,
                y,
                width,
                height,
                pixels,
            } => texture(out, page(*kind), 1, [*x, *y, *width, *height], pixels),
            AtlasUpdate::Image(update) => match update {
                ImageUpdate::ResetAtlas { size } => texture(out, 3, 0, [0, 0, *size, *size], &[]),
                ImageUpdate::Release { id } => texture(out, 4 + id, 2, [0; 4], &[]),
                ImageUpdate::Atlas { image, .. }
                | ImageUpdate::Create { image, .. }
                | ImageUpdate::Write { image, .. } => {
                    if image.encoding != ImageEncoding::Srgb8 {
                        return Err("WebGPU 暂不支持 HDR 图片".into());
                    }
                    let level = image.levels.first().ok_or("缺少图片像素")?;
                    let (id, x, y) = match update {
                        ImageUpdate::Atlas { x, y, .. } => (3, *x, *y),
                        ImageUpdate::Create { id, .. } | ImageUpdate::Write { id, .. } => {
                            (4 + id, 0, 0)
                        }
                        _ => unreachable!(),
                    };
                    if matches!(update, ImageUpdate::Create { .. }) {
                        texture(out, id, 0, [0, 0, level.width, level.height], &[]);
                    }
                    texture(out, id, 1, [x, y, level.width, level.height], &level.pixels);
                }
            },
        }
    }
    Ok(())
}

pub(super) fn packet(
    mut current: Snapshot,
    old: Option<&Snapshot>,
    viewport: Viewport,
    time: f32,
    atlas: &[AtlasUpdate],
) -> Result<(Vec<u8>, Snapshot), String> {
    let list = &current.list;
    let changed = old.is_none_or(|p| !Arc::ptr_eq(&p.list, list));
    if list.extended
        || list.groups.iter().any(|g| {
            g.mask.is_some() || g.filter != 0 || g.blur != 0. || g.blend != BlendMode::Normal
        })
    {
        return Err("WebGPU 暂不支持扩展色域、分组滤镜、模糊、遮罩或特殊混合".into());
    }
    if current.layers.is_empty() {
        current.layers.push(LayerTransform::IDENTITY)
    }
    let header = [
        VERSION,
        changed as u32,
        list.quads.len() as u32,
        current.layers.len() as u32,
        list.clips.len() as u32,
        list.gradients.len() as u32,
        list.quad_effects.len() as u32,
        list.groups.len() as u32,
    ];
    let mut out = Vec::with_capacity(
        64 + current.layers.len() * 48 + if changed { list.quads.len() * 112 } else { 0 },
    );
    out.extend_from_slice(bytemuck::cast_slice(&header));
    let [r, g, b, a] = current.background.to_linear();
    out.extend_from_slice(bytemuck::cast_slice(&[
        viewport.scale_factor,
        time,
        r * a,
        g * a,
        b * a,
        a,
        0.,
        0.,
    ]));
    out.extend_from_slice(bytemuck::cast_slice(&current.layers));
    // 分组合成图元使用屏幕坐标的单位层，每帧仅更新合成透明度。
    for group in &list.groups {
        let layer = current
            .layers
            .get(group.layers.start as usize)
            .ok_or("分组缺少合成层")?;
        out.extend_from_slice(bytemuck::bytes_of(&LayerTransform {
            group_opacity: layer.group_opacity,
            ..LayerTransform::IDENTITY
        }));
    }
    if changed {
        out.extend_from_slice(bytemuck::cast_slice(&list.quads));
        for (i, group) in list.groups.iter().enumerate() {
            let mut q = Quad::new(
                0.,
                0.,
                viewport.width as f32 / viewport.scale_factor,
                viewport.height as f32 / viewport.scale_factor,
            );
            q.kind = GROUP;
            q.clip = group.clip;
            q.layer = (current.layers.len() + i) as u32;
            q.uv = [0., 0., 1., 1.];
            out.extend_from_slice(bytemuck::bytes_of(&q));
        }
        out.extend_from_slice(bytemuck::cast_slice(&list.clips));
        out.extend_from_slice(bytemuck::cast_slice(&list.gradients));
        for effect in &list.quad_effects {
            match *effect {
                QuadEffect::Image { quad, texture } if texture < scene::EXTERNAL_TEXTURE_BASE => {
                    out.extend_from_slice(bytemuck::cast_slice(&[quad, texture + 4]));
                }
                _ => return Err("WebGPU 暂不支持外部纹理、背景模糊或自定义着色器".into()),
            }
        }
        for group in &list.groups {
            out.extend_from_slice(bytemuck::cast_slice(&[
                group.quads.start,
                group.quads.end,
                group.clip,
            ]));
        }
    }
    updates(&mut out, atlas)?;
    Ok((out, current))
}
