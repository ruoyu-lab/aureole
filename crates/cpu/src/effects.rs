//! 图层内容变动时仍可复用的阴影覆盖率、渐变颜色。所有缓存都保存线性 f32，
//! 不缓存裁剪、透明度或目标底色。只在查找和归还时加锁。
use super::{
    Pixel, Point, coverage, distance,
    paint::{self, Paint},
};
use scene::{ColorSpace, LayerTransform, Quad};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock},
};

const MASK_BUDGET: usize = 4 << 20;
const RAMP_BUDGET: usize = 2 << 20;
const LIMIT: usize = 64;

#[derive(Default)]
pub(super) struct Effects {
    masks: Mutex<VecDeque<Slot>>,
    ramps: Mutex<VecDeque<Ramp>>,
}

#[derive(Clone, Copy, PartialEq)]
struct Geometry {
    size: Point,
    radius: f32,
    offset: Point,
    blur: f32,
    spread: f32,
    scale: f32,
}

// 直边中间距两端都很远的列（行）有同样的距离场覆盖率，压缩成一列（行）。
struct Axis {
    first: i32,
    split: i32,
    skip: i32,
    len: usize,
}
impl Axis {
    fn new(size: i32, pad: i32, margin: i32) -> Self {
        let skip = (size - 2 * margin - 1).max(0);
        Self {
            first: -pad,
            split: margin,
            skip,
            len: (size + 2 * pad - skip) as usize,
        }
    }
    fn original(&self, i: usize) -> i32 {
        let v = self.first + i as i32;
        if v > self.split { v + self.skip } else { v }
    }
    fn index(&self, v: i32) -> usize {
        (v - (v - self.split).clamp(0, self.skip) - self.first) as usize
    }
}

struct Slot {
    key: Geometry,
    bytes: usize,
    ready: Arc<OnceLock<Arc<Mask>>>,
}

pub(super) struct Mask {
    x: Axis,
    y: Axis,
    data: Box<[[f32; 2]]>,
}
impl Mask {
    fn build(key: Geometry, q: &Quad, x: Axis, y: Axis) -> Self {
        let half = key.size.map(|s| s * 0.5);
        let aa = key.scale;
        let mut last = (f32::NAN, 0.);
        let mut data = Vec::with_capacity(x.len * y.len);
        for j in 0..y.len {
            let py = (y.original(j) as f32 + 0.5) / aa - half[1];
            for i in 0..x.len {
                let px = (x.original(i) as f32 + 0.5) / aa - half[0];
                let p = [px, py];
                let cov = coverage(distance(p, half, q.radii), aa);
                let shadow = paint::shadow(q, p, half, aa, key.spread, &mut last);
                data.push([cov, shadow]);
            }
        }
        Self {
            x,
            y,
            data: data.into_boxed_slice(),
        }
    }
    #[inline]
    pub fn at(&self, px: i32, py: i32) -> [f32; 2] {
        self.data[self.y.index(py) * self.x.len + self.x.index(px)]
    }
}

pub(super) struct Shadow {
    pub mask: Arc<Mask>,
    pub origin: [i32; 2],
}

pub(super) type Sample = (f32, Pixel);
pub(super) struct Ramp {
    space: ColorSpace,
    positions: Box<[Pixel]>,
    colors: Box<[Pixel]>,
    pub samples: Vec<Sample>,
}
impl Ramp {
    fn bytes(&self) -> usize {
        size_of_val(&*self.colors)
            + size_of_val(&*self.positions)
            + self.samples.capacity() * size_of::<Sample>()
    }
}

impl Effects {
    pub fn shadow(&self, q: &Quad, layer: LayerTransform, scale: f32) -> Option<Shadow> {
        if q.shadow_color.is_transparent()
            || !matches!(q.kind, Quad::SHAPE | Quad::SHADOW | Quad::INSET_SHADOW)
            || q.transform != LayerTransform::IDENTITY.linear
            || layer.linear != q.transform
            || q.radii != [q.radii[0]; 4]
            || !matches!(scale, 1. | 2. | 4. | 8.)
            || (q.kind == Quad::SHAPE && q.border_width != 0.)
        {
            return None;
        }
        let [x, y, w, h] = q.rect;
        let [dx, dy] = layer.offset;
        let coords = [x, y, w, h, dx, dy].map(|v| v * scale);
        if coords
            .iter()
            .any(|v| v.fract() != 0. || v.abs() > 1_048_576.)
            || [
                q.radii[0],
                q.shadow_offset[0],
                q.shadow_offset[1],
                q.shadow_blur,
                q.border_width,
            ]
            .iter()
            .any(|v| !v.is_finite() || (v * scale).abs() > 2048.)
        {
            return None;
        }
        let [x, y, w, h, dx, dy] = coords.map(|v| v as i32);
        let origin = [x + dx, y + dy];
        let spread = if q.kind == Quad::INSET_SHADOW {
            -q.border_width
        } else {
            q.border_width
        };
        let key = Geometry {
            size: [q.rect[2], q.rect[3]],
            radius: q.radii[0],
            offset: q.shadow_offset,
            blur: q.shadow_blur,
            spread,
            scale,
        };
        // 几何和阴影的采样位置固定在同一物理像素网格，平移不影响查表。
        let axis = |n: i32, off: f32| {
            let d = off.abs() + spread.abs() + 2. * q.shadow_blur.abs();
            let pad = ((d + 2.) * scale).ceil() as i32 + 2;
            // 当两个分量都在内部，超过 2 倍模糊半径后 tanh 的输入已经截断。
            let margin = pad + (key.radius.max(0.) * scale).ceil() as i32;
            Axis::new(n, pad, margin)
        };
        let (a, b) = (axis(w, key.offset[0]), axis(h, key.offset[1]));
        let cost = a
            .len
            .checked_mul(b.len)?
            .checked_mul(size_of::<[f32; 2]>())?;
        if cost > MASK_BUDGET / 2 {
            return None;
        }
        let ready = {
            let mut queue = self.masks.lock().unwrap();
            let slot = if let Some(i) = queue.iter().position(|m| m.key == key) {
                queue.remove(i).unwrap()
            } else {
                while queue.len() >= LIMIT
                    || queue.iter().map(|m| m.bytes).sum::<usize>() + cost > MASK_BUDGET
                {
                    queue.pop_back();
                }
                Slot {
                    key,
                    bytes: cost,
                    ready: Arc::default(),
                }
            };
            let ready = slot.ready.clone();
            queue.push_front(slot);
            ready
        };
        // 不在队列锁内建表。收到相同投影的多个分块只构造一次。
        let mask = ready
            .get_or_init(|| Arc::new(Mask::build(key, q, a, b)))
            .clone();
        Some(Shadow { mask, origin })
    }

    pub fn take_ramp(&self, paint: &Paint<'_>, width: usize) -> Option<Ramp> {
        let Paint::Gradient {
            space,
            positions,
            colors,
            shape: 0,
            linear,
            ..
        } = paint
        else {
            return None;
        };
        if width > 8192 || colors.len() > 256 || linear[0].abs() <= linear[2].abs() {
            return None;
        }
        let mut queue = self.ramps.lock().unwrap();
        if let Some(i) = queue.iter().position(|r| {
            r.space == *space
                && &*r.positions == *positions
                && &*r.colors == *colors
                && r.samples.len() == width
        }) {
            return queue.remove(i);
        }
        Some(Ramp {
            space: *space,
            positions: (*positions).into(),
            colors: (*colors).into(),
            samples: vec![(f32::NAN, [0.; 4]); width],
        })
    }
    pub fn put_ramp(&self, ramp: Ramp) {
        let mut queue = self.ramps.lock().unwrap();
        while queue.len() >= LIMIT
            || queue.iter().map(Ramp::bytes).sum::<usize>() + ramp.bytes() > RAMP_BUDGET
        {
            queue.pop_back();
        }
        queue.push_front(ramp);
    }
}
