//! 已经隔离合成的分组按稳定 key 保存预乘线性像素。不把普通透明图元擅自合成一层。
//! 命中后仍在当前帧应用外部裁剪和分组透明度，图集更新时统一失效。
use super::{Frame, Pixel, Region};
use scene::{Clip, DisplayList, Group, LayerTransform, Quad, QuadEffect};
use std::collections::VecDeque;

/// 单窗口的默认分组缓存预算（字节）。分块绘制时由所有分块平分。
pub const DEFAULT_CACHE_BUDGET: usize = if cfg!(any(target_os = "ios", target_os = "android", target_arch = "wasm32")) {
    32 << 20
} else {
    64 << 20
};
const MAX_ENTRIES: usize = 128;

/// 该渲染器上次绘制的分组命中计数与当前缓存用量。
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct CacheStats {
    /// 上次渲染复用的分组数。
    pub hits: usize,
    /// 上次渲染为缓存重新光栅化的分组数。
    pub misses: usize,
    /// 其中只修补了受渐变换色影响区域的分组数。
    pub repairs: usize,
    /// 当前缓存的像素和依赖表字节数。
    pub bytes: usize,
}

pub(super) enum Reuse {
    Exact(Raster),
    Repair(Raster, Vec<super::recolor::Patch>),
}

pub(super) struct Raster {
    pub area: Region,
    pub pixels: Vec<Pixel>,
}

pub(super) struct Signature {
    key: u64,
    scale: f32,
    start: u32,
    quads: Box<[Quad]>,
    clips: Box<[Clip]>,
    gradients: Box<[Pixel]>,
    effects: Box<[QuadEffect]>,
    layers: Box<[(usize, LayerTransform)]>,
    cost: usize,
}

struct Entry {
    signature: Signature,
    raster: Raster,
}

pub(super) struct Cache {
    entries: VecDeque<Entry>,
    budget: usize,
    pub stats: CacheStats,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            budget: DEFAULT_CACHE_BUDGET,
            stats: CacheStats::default(),
        }
    }
}

impl Cache {
    pub fn clear(&mut self) {
        self.entries.clear();
        self.stats = CacheStats::default();
    }

    pub fn set_budget(&mut self, bytes: usize) {
        self.budget = bytes;
        while self.stats.bytes > bytes {
            self.evict();
        }
    }

    fn evict(&mut self) {
        if let Some(old) = self.entries.pop_front() {
            self.stats.bytes -= old.signature.cost;
        }
    }

    pub fn store(&mut self, signature: Option<Signature>, raster: Raster) {
        let Some(signature) = signature else { return };
        while self.entries.len() >= MAX_ENTRIES || self.stats.bytes > self.budget - signature.cost {
            self.evict();
        }
        self.stats.bytes += signature.cost;
        self.entries.push_back(Entry { signature, raster });
    }
}

fn quads<'a>(list: &'a DisplayList, group: &Group) -> &'a [Quad] {
    &list.quads[group.quads.start as usize..group.quads.end as usize]
}

impl Entry {
    fn matches(&self, frame: &Frame<'_>, group: &Group, area: Region) -> bool {
        let sig = &self.signature;
        let old = self.raster.area;
        if sig.scale != frame.viewport.scale_factor
            || old.width() != area.width()
            || old.height() != area.height()
            || sig.start != group.quads.start
            || *sig.quads != *quads(frame.list, group)
            || *sig.clips != frame.list.clips
            || *sig.effects != frame.list.quad_effects
        {
            return false;
        }
        // 平移复用必须保持采样点与裁剪的相对位置。非整数倍率仍可复用原位的分组。
        let shift = [
            area.left as i64 - old.left as i64,
            area.top as i64 - old.top as i64,
        ];
        if shift != [0, 0] && !matches!(sig.scale, 1. | 2. | 4. | 8.) {
            return false;
        }
        sig.layers.iter().all(|&(id, old)| {
            let Some(layer) = frame.layers.get(id) else {
                return false;
            };
            if layer.linear != old.linear
                || layer.opacity != old.opacity
                || layer.projective != old.projective
            {
                return false;
            }
            (0..2).all(|axis| {
                if shift[axis] == 0 {
                    return old.offset[axis] == layer.offset[axis];
                }
                let a = old.offset[axis] * sig.scale;
                let b = layer.offset[axis] * sig.scale;
                a.abs() <= 1_048_576.
                    && b.abs() <= 1_048_576.
                    && a.fract() == 0.
                    && b.fract() == 0.
                    && b - a == shift[axis] as f32
            })
        })
    }
}

impl Frame<'_> {
    /// 只存叶子分组。嵌套时照常递归，每层的透明度只乘一次。
    pub(super) fn cached(
        &mut self,
        group: &Group,
        area: Region,
    ) -> (Option<Signature>, Option<Reuse>) {
        if group.key == 0
            || self.cache.budget == 0
            || self.list.animated
            || self
                .list
                .groups
                .get(self.group)
                .is_some_and(|g| g.quads.start < group.quads.end)
        {
            return (None, None);
        }
        if let Some(i) = self
            .cache
            .entries
            .iter()
            .position(|e| e.signature.key == group.key)
        {
            let mut entry = self.cache.entries.remove(i).unwrap();
            self.cache.stats.bytes -= entry.signature.cost;
            if entry.matches(self, group, area) {
                if *entry.signature.gradients == self.list.gradients {
                    self.cache.stats.hits += 1;
                    entry.raster.area = area;
                    for (id, layer) in &mut entry.signature.layers {
                        *layer = self.layers[*id];
                    }
                    return (Some(entry.signature), Some(Reuse::Exact(entry.raster)));
                }
                if entry.raster.area == area
                    && let Some(regions) =
                        self.recolor(&entry.signature.quads, &entry.signature.gradients, area)
                {
                    self.cache.stats.misses += 1;
                    self.cache.stats.repairs += 1;
                    entry
                        .signature
                        .gradients
                        .copy_from_slice(&self.list.gradients);
                    return (
                        Some(entry.signature),
                        Some(Reuse::Repair(entry.raster, regions)),
                    );
                }
            }
        }
        let list = self.list;
        let parts = quads(list, group);
        let mut cost = area.width() as usize * area.height() as usize * size_of::<Pixel>()
            + size_of_val(parts)
            + size_of_val(list.clips.as_slice())
            + size_of_val(list.gradients.as_slice())
            + size_of_val(list.quad_effects.as_slice());
        if cost > self.cache.budget {
            return (None, None);
        }
        let mut ids = Vec::new();
        let mut visited = vec![false; list.clips.len()];
        for q in parts {
            ids.push(q.layer as usize);
            let mut id = q.clip;
            while id != 0 {
                let Some(seen) = visited.get_mut(id as usize - 1) else {
                    return (None, None);
                };
                if std::mem::replace(seen, true) {
                    break;
                }
                let Some(c) = list.clips.get(id as usize - 1) else {
                    return (None, None);
                };
                ids.push((c.layer & !Clip::PROJECTIVE) as usize);
                id = c.parent;
            }
        }
        ids.sort_unstable();
        ids.dedup();
        cost += ids.len() * size_of::<(usize, LayerTransform)>();
        if cost > self.cache.budget || ids.last().is_some_and(|&i| i >= self.layers.len()) {
            return (None, None);
        }
        self.cache.stats.misses += 1;
        (
            Some(Signature {
                key: group.key,
                scale: self.viewport.scale_factor,
                start: group.quads.start,
                quads: parts.into(),
                clips: list.clips.clone().into(),
                gradients: list.gradients.clone().into(),
                effects: list.quad_effects.clone().into(),
                layers: ids.into_iter().map(|i| (i, self.layers[i])).collect(),
                cost,
            }),
            None,
        )
    }
}
