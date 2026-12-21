//! 图集与单独纹理。覆盖率按线性值读取，彩色字形未预乘，图片已预乘。
use super::{Error, Pixel, Result, count, mix};
use scene::{AtlasKind, AtlasUpdate, ImageData, ImageEncoding, ImageUpdate, Quad, QuadEffect};
use std::collections::HashMap;

#[derive(Default)]
pub(crate) struct Textures {
    glyphs: HashMap<AtlasKind, Page>,
    images: HashMap<u32, Page>,
}

pub(crate) struct Page {
    width: u32,
    height: u32,
    channels: usize,
    pixels: Vec<u8>,
    decode: &'static [f32; 256],
}
impl Page {
    fn new(w: u32, h: u32, channels: usize) -> Result<Self> {
        let len = count(w, h)? * channels;
        Ok(Self {
            width: w,
            height: h,
            channels,
            pixels: vec![0; len],
            decode: super::color::decode_table(),
        })
    }

    fn upload(&mut self, x: u32, y: u32, w: u32, h: u32, data: &[u8]) -> Result<()> {
        if w == 0
            || h == 0
            || x > self.width
            || y > self.height
            || w > self.width - x
            || h > self.height - y
            || data.len() != w as usize * h as usize * self.channels
        {
            return Err(Error::Invalid("图集上传范围或字节数"));
        }
        let row = w as usize * self.channels;
        for (j, src) in data.chunks_exact(row).enumerate() {
            let start = ((y as usize + j) * self.width as usize + x as usize) * self.channels;
            self.pixels[start..start + row].copy_from_slice(src);
        }
        Ok(())
    }

    fn fetch(&self, x: i32, y: i32) -> Pixel {
        let x = x.clamp(0, self.width as i32 - 1) as usize;
        let y = y.clamp(0, self.height as i32 - 1) as usize;
        let i = (y * self.width as usize + x) * self.channels;
        if self.channels == 1 {
            [self.pixels[i] as f32 / 255.; 4]
        } else {
            let p = &self.pixels[i..i + 4];
            [
                self.decode[p[0] as usize],
                self.decode[p[1] as usize],
                self.decode[p[2] as usize],
                p[3] as f32 / 255.,
            ]
        }
    }

    pub fn sample(&self, q: &Quad, [x, y]: [f32; 2]) -> Pixel {
        let [u0, v0, u1, v1] = q.uv;
        let mut u = u0 + (u1 - u0) * x;
        let mut v = v0 + (v1 - v0) * y;
        if matches!(q.kind, Quad::IMAGE | Quad::IMAGE_TEXTURE) {
            let [l, t] = q.shadow_offset;
            let (r, b) = (q.shadow_blur, q.border_width);
            if u < l || v < t || u > r || v > b {
                return [0.; 4];
            }
            let (du, dv) = (0.5 / self.width as f32, 0.5 / self.height as f32);
            u = u.max(l + du).min(r - du);
            v = v.max(t + dv).min(b - dv);
        }
        let (x, y) = (u * self.width as f32 - 0.5, v * self.height as f32 - 0.5);
        let (a, b) = (x.floor() as i32, y.floor() as i32);
        if q.is_sprite() && q.shadow_color.0[0] != 0 {
            return self.fetch(x.round() as i32, y.round() as i32);
        }
        let (dx, dy) = (x - x.floor(), y - y.floor());
        let row = |j| {
            let left = self.fetch(a, j);
            if dx == 0. {
                left
            } else {
                mix(left, self.fetch(a.saturating_add(1), j), dx)
            }
        };
        let top = row(b);
        if dy == 0. {
            top
        } else {
            mix(top, row(b.saturating_add(1)), dy)
        }
    }
}

fn level(image: &ImageData) -> Result<&scene::ImageLevel> {
    if image.encoding != ImageEncoding::Srgb8 {
        return Err(Error::Unsupported("HDR 图片"));
    }
    image.levels.first().ok_or(Error::Invalid("图片缺少原图"))
}
impl Textures {
    pub fn apply(&mut self, updates: &[AtlasUpdate]) -> Result<()> {
        for update in updates {
            match update {
                AtlasUpdate::Reset { kind, size } => {
                    self.glyphs.insert(
                        *kind,
                        Page::new(*size, *size, kind.bytes_per_pixel() as usize)?,
                    );
                }
                AtlasUpdate::Upload {
                    kind,
                    x,
                    y,
                    width,
                    height,
                    pixels,
                } => {
                    self.glyphs
                        .get_mut(kind)
                        .ok_or(Error::Invalid("未初始化的图集"))?
                        .upload(*x, *y, *width, *height, pixels)?;
                }
                AtlasUpdate::Image(update) => match update {
                    ImageUpdate::ResetAtlas { size } => {
                        self.images.insert(0, Page::new(*size, *size, 4)?);
                    }
                    ImageUpdate::Atlas { x, y, image } => {
                        let l = level(image)?;
                        self.images
                            .get_mut(&0)
                            .ok_or(Error::Invalid("未初始化的图片图集"))?
                            .upload(*x, *y, l.width, l.height, &l.pixels)?;
                    }
                    ImageUpdate::Create { id, image } | ImageUpdate::Write { id, image } => {
                        let l = level(image)?;
                        let mut tex = Page::new(l.width, l.height, 4)?;
                        tex.upload(0, 0, l.width, l.height, &l.pixels)?;
                        self.images.insert(*id, tex);
                    }
                    ImageUpdate::Release { id } => {
                        self.images.remove(id);
                    }
                },
            }
        }
        Ok(())
    }

    pub fn get(&self, kind: u32, index: u32, effects: &[QuadEffect]) -> Result<Option<&Page>> {
        let tex = match kind {
            Quad::SHAPE | Quad::SHADOW | Quad::INSET_SHADOW => return Ok(None),
            Quad::PATH => self.glyphs.get(&AtlasKind::Path),
            Quad::MASK_GLYPH => self.glyphs.get(&AtlasKind::Mask),
            Quad::COLOR_GLYPH => self.glyphs.get(&AtlasKind::Color),
            Quad::IMAGE => self.images.get(&0),
            Quad::IMAGE_TEXTURE => {
                let i = effects
                    .binary_search_by_key(&index, QuadEffect::quad)
                    .map_err(|_| Error::Invalid("缺少图片编号"))?;
                let QuadEffect::Image { texture, .. } = effects[i] else {
                    return Err(Error::Invalid("错误的图片引用"));
                };
                if texture >= scene::EXTERNAL_TEXTURE_BASE {
                    return Err(Error::Unsupported("外部 GPU 纹理"));
                }
                self.images.get(&texture)
            }
            Quad::BACKDROP => return Err(Error::Unsupported("背景模糊")),
            Quad::CUSTOM => return Err(Error::Unsupported("自定义着色器")),
            _ => return Err(Error::Unsupported("未知图元")),
        };
        tex.map(Some).ok_or(Error::Invalid("找不到图元纹理"))
    }
}
