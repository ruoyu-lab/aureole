use super::{
    Error, Pixel, Point, Result, coverage, distance, mix, mul, premul, sub, texture::Page,
    transform,
};
use scene::{Color, ColorSpace, DisplayList, Quad};

pub enum Paint<'a> {
    Solid(Pixel),
    Gradient {
        linear: Pixel,
        offset: Point,
        shape: u32,
        space: ColorSpace,
        positions: &'a [Pixel],
        colors: &'a [Pixel],
    },
}
impl<'a> Paint<'a> {
    pub fn new(list: &'a DisplayList, id: u32, color: Color) -> Result<Self> {
        if id == 0 {
            return Ok(Self::Solid(premul(color.to_linear())));
        }
        let invalid = Error::Invalid("渐变表");
        let Some(&[linear, [x, y, flags, n], ref rest @ ..]) = list.gradients.get(id as usize..)
        else {
            return Err(invalid);
        };
        let n = n as usize;
        if n == 0 || n > rest.len() {
            return Err(invalid);
        }
        let (positions, rest) = rest.split_at(n.div_ceil(4));
        let colors = rest.get(..n).ok_or(invalid)?;
        let space = match (flags as u32 >> 2) & 3 {
            0 => ColorSpace::Oklab,
            1 => ColorSpace::LinearRgb,
            2 => ColorSpace::Srgb,
            _ => return Err(invalid),
        };
        Ok(Self::Gradient {
            linear,
            offset: [x, y],
            shape: flags as u32 & 3,
            space,
            positions,
            colors,
        })
    }
    fn at(&self, p: Point, cache: Option<&mut (f32, Pixel)>) -> Pixel {
        match self {
            Self::Solid(c) => *c,
            Self::Gradient {
                linear,
                offset,
                shape,
                space,
                positions,
                colors,
            } => {
                let [x, y] = transform(*linear, p, *offset);
                let t = match shape {
                    0 => x,
                    1 => (x * x + y * y).sqrt(),
                    _ => (x.atan2(-y) / std::f32::consts::TAU).rem_euclid(1.),
                };
                if let Some((previous, color)) = cache.as_deref()
                    && *previous == t
                {
                    return *color;
                }
                let at = |i: usize| positions[i / 4][i % 4];
                let mut i = 0;
                while i < colors.len() && at(i) <= t {
                    i += 1
                }
                let c = if i == 0 {
                    colors[0]
                } else if i == colors.len() {
                    colors[i - 1]
                } else {
                    mix(
                        colors[i - 1],
                        colors[i],
                        (t - at(i - 1)) / (at(i) - at(i - 1)),
                    )
                };
                let result = space.convert(c, ColorSpace::LinearRgb);
                if let Some(entry) = cache {
                    *entry = (t, result);
                }
                result
            }
        }
    }
}

pub(super) fn shadow(
    q: &Quad,
    p: Point,
    half: Point,
    aa: f32,
    spread: f32,
    last: &mut (f32, f32),
) -> f32 {
    let d = if spread == 0. {
        distance(sub(p, q.shadow_offset), half, q.radii)
    } else {
        let base = scene::normalize_radii(q.radii, half);
        let half = [(half[0] + spread).max(0.), (half[1] + spread).max(0.)];
        let radii = base.map(|r| if r <= 0. { 0. } else { (r + spread).max(0.) });
        distance(sub(p, q.shadow_offset), half, radii)
    };
    if q.shadow_blur <= 0. {
        return coverage(d, aa);
    }
    // 沿圆角矩形的法线近似高斯积分，模糊半径为两倍标准差。
    let z = (d * 2. / q.shadow_blur).clamp(-4., 4.);
    if last.0 != z {
        *last = (
            z,
            0.5 * (1. - (0.7978846 * (z + 0.044715 * z * z * z)).tanh()),
        );
    }
    last.1
}

fn light(fill: Pixel) -> f32 {
    ((fill[0] * 0.2126 + fill[1] * 0.7152 + fill[2] * 0.0722) / fill[3].max(1e-6))
        .clamp(0., 1.)
        .cbrt()
}

fn glyph_alpha(c: f32, light: f32) -> f32 {
    if c == 0. || c == 1. {
        return c;
    }
    let index = (c * 255.).round() as u8;
    let [dark, bright] = if index as f32 / 255. == c {
        static TABLE: std::sync::OnceLock<[[f32; 2]; 256]> = std::sync::OnceLock::new();
        TABLE.get_or_init(|| {
            std::array::from_fn(|i| {
                let v = i as f32 / 255.;
                [1. - (1. - v).powf(1.8), v.powf(1.8)]
            })
        })[index as usize]
    } else {
        [1. - (1. - c).powf(1.8), c.powf(1.8)]
    };
    dark * (1. - light) + bright * light
}

// 在图元边界准备不随采样点变化的值。缓存只对精确相等的参数复用，
// 不量化渐变位置、双线性纹理覆盖率或阴影距离。
pub(super) struct Shader<'a> {
    q: &'a Quad,
    half: Point,
    aa: f32,
    tex: Option<&'a Page>,
    fill: Paint<'a>,
    border: Paint<'a>,
    ink: Option<f32>,
    shadow: Pixel,
    last_shadow: (f32, f32),
    columns: Vec<(f32, Pixel)>,
    ramp: Option<super::effects::Ramp>,
    last_fill: (f32, Pixel),
}

impl<'a> Shader<'a> {
    pub fn new(
        q: &'a Quad,
        half: Point,
        aa: f32,
        tex: Option<&'a Page>,
        fill: Paint<'a>,
        border: Paint<'a>,
        width: usize,
        effects: &super::effects::Effects,
    ) -> Self {
        let ink = match &fill {
            Paint::Solid(c) if q.kind == Quad::MASK_GLYPH => Some(light(*c)),
            _ => None,
        };
        let mut ramp = effects.take_ramp(&fill, width);
        let columns = ramp
            .as_mut()
            .map(|r| std::mem::take(&mut r.samples))
            .unwrap_or_default();
        Self {
            q,
            half,
            aa,
            tex,
            fill,
            border,
            ink,
            shadow: premul(q.shadow_color.to_linear()),
            last_shadow: (f32::NAN, 0.),
            columns,
            ramp,
            last_fill: (f32::NAN, [0.; 4]),
        }
    }
    pub fn recycle(self, effects: &super::effects::Effects) {
        if let Some(mut ramp) = self.ramp {
            ramp.samples = self.columns;
            effects.put_ramp(ramp);
        }
    }
    // 形状内部不必重复计算距离、描边和阴影。仅对不透明的线性渐变原位覆盖。
    pub fn opaque_linear(&self) -> bool {
        matches!(&self.fill, Paint::Gradient{shape:0,colors,..} if colors.iter().all(|c| c[3]==1.))
    }

    pub fn linear_span(
        &mut self,
        dst: &mut [Pixel],
        start: u32,
        left: u32,
        scale: f32,
        dx: f32,
        y: f32,
    ) {
        let Paint::Gradient { linear, offset, .. } = &self.fill else {
            unreachable!()
        };
        if linear[0] == 0. {
            dst.fill(self.fill.at([0., y], Some(&mut self.last_fill)));
            return;
        }
        let x = |i| ((start + i as u32) as f32 + 0.5) / scale - dx;
        if self.columns.is_empty() {
            for (i, d) in dst.iter_mut().enumerate() {
                *d = self.fill.at([x(i), y], None);
            }
        } else {
            let by = linear[2] * y;
            for (i, (d, entry)) in dst
                .iter_mut()
                .zip(&mut self.columns[(start - left) as usize..])
                .enumerate()
            {
                let px = x(i);
                let t = linear[0] * px + by + offset[0];
                *d = if t == entry.0 {
                    entry.1
                } else {
                    self.fill.at([px, y], Some(entry))
                };
            }
        }
    }

    #[inline]
    pub fn at(&mut self, p: Point, pos: Point, column: usize, mask: Option<[f32; 2]>) -> Pixel {
        let Self {
            q,
            half,
            aa,
            tex,
            fill,
            border,
            ink,
            shadow: shadow_color,
            last_shadow,
            columns,
            last_fill,
            ..
        } = self;
        let (q, half, aa) = (*q, *half, *aa);
        let mut fill_at = || fill.at(pos, Some(columns.get_mut(column).unwrap_or(last_fill)));
        if let Some(tex) = tex {
            if p[0].abs() > half[0] || p[1].abs() > half[1] {
                return [0.; 4];
            }
            let uv = [0.5 + p[0] / (2. * half[0]), 0.5 + p[1] / (2. * half[1])];
            let c = tex.sample(q, uv);
            match q.kind {
                Quad::COLOR_GLYPH => return premul(c),
                Quad::PATH => return mul(fill_at(), c[0]),
                Quad::MASK_GLYPH => {
                    if c[0] == 0. {
                        return [0.; 4];
                    }
                    let color = fill_at();
                    return mul(
                        color,
                        glyph_alpha(c[0], ink.unwrap_or_else(|| light(color))),
                    );
                }
                _ => {
                    let cov = coverage(distance(p, half, q.radii), aa);
                    if q.is_sprite() {
                        let color = fill_at();
                        return std::array::from_fn(|i| color[i] * c[i] * cov);
                    }
                    return mul(c, cov);
                }
            }
        }
        let (d, cov) = if let Some([cov, _]) = mask {
            (0., cov)
        } else {
            let d = distance(p, half, q.radii);
            (d, coverage(d, aa))
        };
        if matches!(q.kind, Quad::SHADOW | Quad::INSET_SHADOW) {
            let inset = q.kind == Quad::INSET_SHADOW;
            if (!inset && cov == 1.) || (inset && cov == 0.) {
                return [0.; 4];
            }
            let spread = if inset {
                -q.border_width
            } else {
                q.border_width
            };
            let a = mask.map_or_else(|| shadow(q, p, half, aa, spread, last_shadow), |m| m[1]);
            let color = if q.gradient == 0 {
                *shadow_color
            } else {
                mul(fill_at(), shadow_color[3])
            };
            return mul(
                color,
                if inset {
                    cov * (1. - a)
                } else {
                    (1. - cov) * a
                },
            );
        }
        if cov == 0. && q.shadow_color.is_transparent() {
            return [0.; 4];
        }
        if cov == 0. {
            let a = mask.map_or_else(|| shadow(q, p, half, aa, 0., last_shadow), |m| m[1]);
            return mul(*shadow_color, a);
        }
        let fill = fill_at();
        if cov == 1. && q.border_width == 0. {
            return fill;
        }
        let inner = if q.border_width <= 0. {
            cov
        } else {
            coverage(d + q.border_width.max(0.), aa)
        };
        let border = border.at(p, None);
        let mut out = std::array::from_fn(|i| fill[i] * inner + border[i] * (cov - inner));
        if !q.shadow_color.is_transparent() && cov < 1. {
            let c = mul(
                *shadow_color,
                (1. - cov) * mask.map_or_else(|| shadow(q, p, half, aa, 0., last_shadow), |m| m[1]),
            );
            for i in 0..4 {
                out[i] += c[i];
            }
        }
        out
    }
}
