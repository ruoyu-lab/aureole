//! 局部重画的变化计算与代价估算（纯数据，不碰 GPU，可直接单元测试）。
//!
//! 比较"上一帧实际画出来的画面"与"这一帧要画的画面"，给出保守的屏幕脏矩形（物理像素）：
//! 凡是可能变了的像素都在矩形里，拿不准就退回整窗。
//!
//! 画面简单时（代价上限明显低于整窗重画和贴底图的盈亏线）不留上一份显示列表的副本，
//! 也不做逐图元比较，额外开销接近零。

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use scene::{BlendMode, Clip, DisplayList, Group, GroupMask, LayerTransform, Quad, QuadEffect, Viewport};

use crate::cache::PxRect;
use crate::plan::{ACTIVE_MAX_AREA, ENTER_MAX_AREA, PartialPlan};

/// 便宜的上限门槛：整窗估算代价不到这个值（以"贴一张整窗底图 = 1.0"计）时，
/// 贴底图本身就超过整窗的六成，直接跳过副本保存与逐图元比较
pub(crate) const MIN_FULL_COST: f64 = 1.75;

/// 每个图元的顶点 / 实例固定开销（换算成整窗层数）
pub(crate) const QUAD_VERTEX_COST: f64 = 0.00008;

/// 原地修补或原地比对一次超过这么多图元就不再逐个保存旧值，退回整份处理
const MAX_PATCH_TRACKED: usize = 2048;

/// 图元数不超过这么多时精确遍历估算代价；更大列表改用头部精确 + 低差异抽样，保持 O(1)
const EXACT_COST_LIMIT: usize = 512;
const COST_HEAD_EXACT: usize = 16;
const COST_STRATIFIED_SAMPLES: usize = 240;

/// 换列表前的轻量抽样数（首尾各 4 个 + 中间黄金比例分层 56 个）与原地分块字节比对的块长
const SAMPLE_QUADS: usize = 64;
const SAMPLE_HEAD_EXACT: usize = 4;
const SAMPLE_TAIL_EXACT: usize = 4;
const CHUNK_QUADS: usize = 64;

/// 图元数超过这么多时，单帧大面积换列表直接切入抽样观察，不做整份副本更新（避免上万图元复制尖峰）
const LARGE_LIST_IMMEDIATE_SAMPLE: usize = 2048;
/// 中小列表连续这么多帧大面积换列表后才丢弃 `drawn` 切入抽样观察（1~2 帧切页、换主题、改大小保留副本，立刻恢复）
const DROP_DRAWN_SMALL_LIST_STREAK: u32 = 3;
/// 抽样观察或指数退避期间，连续这么多渲染帧没有新列表也没有修补（只剩合成层动画等）就请调用方补一份当前列表
pub(crate) const REFILL_IDLE_FRAMES: u32 = 4;

/// 连续这么多帧"抽样看着小、实际很大"后进入指数退避（帧数按实际渲染帧计，静止不出帧不算）
pub(crate) const BACKOFF_TRIGGER: u32 = 3;
/// 初始退避帧数与上限（60Hz 下最长约 2 秒，120Hz 下约 1 秒）
pub(crate) const INITIAL_BACKOFF_FRAMES: u32 = 8;
pub(crate) const MAX_BACKOFF_FRAMES: u32 = 120;
/// 抽样观察或退避期间收到不超过这么多图元的原地修补时，立即恢复完整追踪
const SMALL_PATCH_RECOVERY: usize = 256;

/// 防止极端坐标转 `i32` 溢出时的夹取范围（远大于任意渲染目标尺寸）
const COORD_LIMIT: f32 = 1_000_000.0;

/// 低差异黄金比例抽样下标（落入 `start..len`，不与常见网格周期共振）
#[inline]
fn sample_index(k: usize, start: usize, len: usize) -> usize {
    let span = len - start;
    let frac = (k.wrapping_add(1) as u64).wrapping_mul(2_654_435_761) & 0xFFFF_FFFF;
    start + ((frac * span as u64) >> 32) as usize
}

/// 这一帧相对上一帧的变化
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameDirty {
    /// 画面和上一帧完全相同
    Clean,
    /// 只有这一块物理像素范围可能变了（已裁到目标以内）
    Rect(PxRect),
    /// 整窗都可能变了（或无法安全收窄）
    Full,
}

impl FrameDirty {
    /// 并入一个屏幕矩形
    pub fn add(&mut self, rect: PxRect) {
        match *self {
            Self::Clean => *self = Self::Rect(rect),
            Self::Rect(prev) => *self = Self::Rect(prev.union(rect)),
            Self::Full => {}
        }
    }

    /// 并入一个屏幕矩形并检查是否已超过提前退出面积阈值（返回 `true` 时已退回整窗，可立即停止后续比较）
    #[inline]
    pub fn add_checked(&mut self, rect: PxRect, max_area: Option<u64>) -> bool {
        self.add(rect);
        match (*self, max_area) {
            (Self::Full, _) => true,
            (Self::Rect(r), Some(limit)) if r.area() > limit => {
                *self = Self::Full;
                true
            }
            _ => false,
        }
    }
}

/// 一帧里每个分组实际生效的参数与屏幕范围（由规划阶段填好，供下一帧比较）
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GroupSnapshot {
    pub quads: Range<u32>,
    pub layers: Range<u32>,
    pub blur: f32,
    /// 生效的 5 行颜色矩阵（显示列表或 `GroupChange`）；`None` 表示没有滤镜
    pub filter: Option<[[f32; 4]; 5]>,
    pub blend: BlendMode,
    pub offscreen_flag: bool,
    pub mask: Option<GroupMask>,
    pub clip: u32,
    pub group_opacity: f32,
    pub went_offscreen: bool,
    /// 离屏纹理在屏幕上的范围（物理像素）；`None` 表示不可见
    pub rect: Option<PxRect>,
    /// 实际合成到屏幕上的范围（含缓存 `warp`，已裁到目标）
    pub screen_rect: Option<PxRect>,
    /// 缓存命中且带非单位 `warp`
    pub warped: bool,
    /// 缓存近似命中（停下后会重画精化）
    pub approximate: bool,
}

/// 图集、图片、外部纹理在两帧之间发生的变化
#[derive(Default)]
pub(crate) struct AtlasDamage {
    pub mask_reset: bool,
    pub color_reset: bool,
    pub path_reset: bool,
    pub image_atlas_reset: bool,
    /// 写进图集的区域（归一化 UV `[u0, v0, u1, v1]`，含边缘采样余量）
    pub mask_uvs: Vec<[f32; 4]>,
    pub color_uvs: Vec<[f32; 4]>,
    pub path_uvs: Vec<[f32; 4]>,
    pub image_uvs: Vec<[f32; 4]>,
    /// 新建、改写或释放的单独图片 / 外部纹理 / GPU 表面编号
    pub textures: Vec<u32>,
}

impl AtlasDamage {
    pub fn is_empty(&self) -> bool {
        !self.mask_reset
            && !self.color_reset
            && !self.path_reset
            && !self.image_atlas_reset
            && self.mask_uvs.is_empty()
            && self.color_uvs.is_empty()
            && self.path_uvs.is_empty()
            && self.image_uvs.is_empty()
            && self.textures.is_empty()
    }

    pub fn clear(&mut self) {
        self.mask_reset = false;
        self.color_reset = false;
        self.path_reset = false;
        self.image_atlas_reset = false;
        self.mask_uvs.clear();
        self.color_uvs.clear();
        self.path_uvs.clear();
        self.image_uvs.clear();
        self.textures.clear();
    }

    /// 记录一次字形 / 路径图集的写入区域
    pub fn push_atlas_uv(&mut self, kind: scene::AtlasKind, uv: [f32; 4]) {
        const LIMIT: usize = 64;
        let (reset, list) = match kind {
            scene::AtlasKind::Mask => (&mut self.mask_reset, &mut self.mask_uvs),
            scene::AtlasKind::Color => (&mut self.color_reset, &mut self.color_uvs),
            scene::AtlasKind::Path => (&mut self.path_reset, &mut self.path_uvs),
        };
        if *reset {
            return;
        }
        if list.len() >= LIMIT {
            *reset = true;
            list.clear();
        } else {
            list.push(uv);
        }
    }

    /// 记录一次图片图集的写入区域
    pub fn push_image_uv(&mut self, uv: [f32; 4]) {
        const LIMIT: usize = 64;
        if self.image_atlas_reset {
            return;
        }
        if self.image_uvs.len() >= LIMIT {
            self.image_atlas_reset = true;
            self.image_uvs.clear();
        } else {
            self.image_uvs.push(uv);
        }
    }

    /// 记录一张单独图片或外部纹理发生变化
    pub fn push_texture(&mut self, id: u32) {
        if !self.textures.contains(&id) {
            self.textures.push(id);
        }
    }
}

/// 换显示列表时算一次的廉价代价摘要：画面简单时用它立刻挡掉后续副本和比较
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CostSummary {
    /// 所有图元的未裁剪加权逻辑像素面积之和
    pub raw_weighted_area: f64,
    /// 图元数量
    pub quad_count: u32,
    /// 背景模糊、离屏分组带来的上限逻辑像素加权面积
    pub effect_weighted_area: f64,
    /// 特效与分组的固定通道开销（整窗层数）
    pub effect_fixed: f64,
    /// 列表里有读背后内容的效果（目标不能拷贝时整窗会多一次 `root_copy`）
    pub has_backdrop: bool,
}

impl CostSummary {
    /// 估算显示列表的未裁剪代价上限（不分配内存；大图元列表按头部精确 + 黄金比例分层抽样，O(1)）
    pub fn of_list(list: &DisplayList) -> Self {
        let raw_weighted_area = estimate_quads_raw_area(&list.quads);
        let mut effect_weighted_area = 0.0;
        let mut effect_fixed = 0.0;
        let mut has_backdrop = false;
        for e in &list.quad_effects {
            if let QuadEffect::Backdrop { quad, blur, .. } = *e {
                has_backdrop = true;
                if let Some(q) = list.quads.get(quad as usize) {
                    let margin = 3.0 * f64::from(blur.max(0.0));
                    let w = f64::from(q.rect[2].abs()) + 2.0 * margin;
                    let h = f64::from(q.rect[3].abs()) + 2.0 * margin;
                    effect_weighted_area += w * h * 3.0;
                }
                effect_fixed += 0.15;
            }
        }
        for g in &list.groups {
            if g.blend != BlendMode::Normal {
                has_backdrop = true;
            }
            let mut area = 0.0;
            for layer in g.layers.clone() {
                if let Some(&b) = list.layer_bounds.get(layer as usize)
                    && b[0] < b[2]
                    && b[1] < b[3]
                {
                    let m = 3.0 * f64::from(g.blur.max(0.0));
                    area += (f64::from(b[2] - b[0]) + 2.0 * m) * (f64::from(b[3] - b[1]) + 2.0 * m);
                }
            }
            let weight = if g.blur > 0.0 { 4.0 } else { 1.5 };
            effect_weighted_area += area * weight;
            effect_fixed += if g.blur > 0.0 { 0.20 } else { 0.08 };
        }
        Self { raw_weighted_area, quad_count: list.quads.len() as u32, effect_weighted_area, effect_fixed, has_backdrop }
    }

    /// 只有普通图元时
    pub fn of_quads(quads: &[Quad]) -> Self {
        let raw_weighted_area = estimate_quads_raw_area(quads);
        Self { raw_weighted_area, quad_count: quads.len() as u32, effect_weighted_area: 0.0, effect_fixed: 0.0, has_backdrop: false }
    }

    /// 给定逻辑窗口面积时的代价上限（以"贴一层整窗底图 = 1.0"计）
    pub fn upper_bound(&self, logical_screen_area: f64) -> f64 {
        let area = logical_screen_area.max(1.0);
        let quads = self.raw_weighted_area / area + f64::from(self.quad_count) * QUAD_VERTEX_COST;
        let effects = self.effect_weighted_area / area + self.effect_fixed + if self.has_backdrop { 1.0 } else { 0.0 };
        quads + effects
    }

    /// 画面足够简单，不可能值得开局部重画
    pub fn is_cheap(&self, logical_screen_area: f64) -> bool {
        self.upper_bound(logical_screen_area) < MIN_FULL_COST
    }
}

/// 留存的一份显示列表副本（复用 `Vec` 容量），只在画面够重或强制局部重画时保存
#[derive(Clone, Default)]
pub(crate) struct SavedList {
    pub quads: Vec<Quad>,
    pub clips: Vec<Clip>,
    pub gradients: Vec<[f32; 4]>,
    pub groups: Vec<Group>,
    pub quad_effects: Vec<QuadEffect>,
    pub shaders: Vec<Arc<str>>,
    pub animated: bool,
    pub extended: bool,
    /// 不在根层或带裁剪的图元下标：只有合成层变了、显示列表没变时只扫它们，不扫上万个静止根层图元
    pub non_root_quads: Vec<u32>,
}

impl SavedList {
    /// 复用容量地复制一份 `DisplayList`
    pub fn copy_from_list(&mut self, list: &DisplayList) {
        self.quads.clone_from(&list.quads);
        self.clips.clone_from(&list.clips);
        self.gradients.clone_from(&list.gradients);
        self.groups.clone_from(&list.groups);
        self.quad_effects.clone_from(&list.quad_effects);
        self.shaders.clone_from(&list.shaders);
        self.animated = list.animated;
        self.extended = list.extended;
        self.rebuild_non_root();
    }

    /// 复用容量地复制纯图元列表
    pub fn copy_from_quads(&mut self, quads: &[Quad]) {
        self.quads.clear();
        self.quads.extend_from_slice(quads);
        self.clips.clear();
        self.gradients.clear();
        self.groups.clear();
        self.quad_effects.clear();
        self.shaders.clear();
        self.animated = false;
        self.extended = false;
        self.rebuild_non_root();
    }

    fn rebuild_non_root(&mut self) {
        self.non_root_quads.clear();
        for (i, q) in self.quads.iter().enumerate() {
            if q.layer != 0 || q.clip != 0 {
                self.non_root_quads.push(i as u32);
            }
        }
    }

    /// 结构、元数据与图元个数都与 `list` 完全一致（可走原地分块字节比对）
    fn metadata_equals(&self, list: &DisplayList) -> bool {
        self.quads.len() == list.quads.len()
            && self.extended == list.extended
            && self.animated == list.animated
            && self.clips.len() == list.clips.len()
            && self.gradients.len() == list.gradients.len()
            && self.groups == list.groups
            && self.quad_effects == list.quad_effects
            && self.shaders == list.shaders
            && bytemuck::cast_slice::<Clip, u8>(&self.clips) == bytemuck::cast_slice::<Clip, u8>(&list.clips)
            && bytemuck::cast_slice::<[f32; 4], u8>(&self.gradients) == bytemuck::cast_slice::<[f32; 4], u8>(&list.gradients)
    }

    /// 只有纯图元且个数一致、无附加表
    fn plain_metadata_equals(&self, len: usize) -> bool {
        self.quads.len() == len
            && !self.extended
            && !self.animated
            && self.clips.is_empty()
            && self.gradients.is_empty()
            && self.groups.is_empty()
            && self.quad_effects.is_empty()
            && self.shaders.is_empty()
    }

    /// 按逻辑视口裁切后的图元加权代价（整窗层数），只在换列表或改窗口大小且需要决策时算一次；大列表分层抽样 O(1)
    pub fn clipped_quad_cost(&self, viewport: Viewport) -> f64 {
        let scale = f64::from(viewport.scale_factor.max(1e-3));
        let vw = f64::from(viewport.width) / scale;
        let vh = f64::from(viewport.height) / scale;
        let screen_area = (vw * vh).max(1.0);
        let weighted = estimate_quads_clipped_area(&self.quads, vw, vh);
        weighted / screen_area + (self.quads.len() as f64) * QUAD_VERTEX_COST
    }
}

/// 轻量样本快照（最多 64 个图元 ≈ 7 KB）：在退避试探或大面积变化预筛时替代整份副本，避免上万图元的复制尖峰
#[derive(Clone, Default)]
struct SampleSnapshot {
    quad_count: usize,
    samples: Vec<(u32, Quad)>,
    extended: bool,
}

impl SampleSnapshot {
    fn refill(&mut self, quads: &[Quad], extended: bool) {
        self.quad_count = quads.len();
        self.extended = extended;
        self.samples.clear();
        let len = quads.len();
        if len <= SAMPLE_QUADS {
            for (i, &q) in quads.iter().enumerate() {
                self.samples.push((i as u32, q));
            }
            return;
        }
        for (i, &q) in quads.iter().take(SAMPLE_HEAD_EXACT).enumerate() {
            self.samples.push((i as u32, q));
        }
        let tail_start = len - SAMPLE_TAIL_EXACT;
        let rest = SAMPLE_QUADS - SAMPLE_HEAD_EXACT - SAMPLE_TAIL_EXACT;
        for k in 0..rest {
            let idx = sample_index(k, SAMPLE_HEAD_EXACT, tail_start);
            self.samples.push((idx as u32, quads[idx]));
        }
        for (i, &q) in quads.iter().enumerate().skip(tail_start) {
            self.samples.push((i as u32, q));
        }
    }

    /// 校验补给的显示列表与上次抽样记录的 GPU 当前列表是否逐样本一致，防止过时补给混入
    fn matches_exact(&self, quads: &[Quad], extended: bool) -> bool {
        self.quad_count == quads.len()
            && self.extended == extended
            && self.samples.iter().all(|&(idx, q)| {
                quads.get(idx as usize).is_some_and(|lq| bytemuck::bytes_of(&q) == bytemuck::bytes_of(lq))
            })
    }

    /// 抽样预判新列表相对这份样本是否已是无法局部重画的大面积变化（保守：返回 `true` 只会走整窗，不会错画）
    fn is_large_change(
        &self,
        new_quads: &[Quad],
        new_clips: &[Clip],
        new_extended: bool,
        layers: &[LayerTransform],
        viewport: Option<Viewport>,
        area_limit: f64,
    ) -> bool {
        if self.extended != new_extended {
            return true;
        }
        let old_len = self.quad_count;
        let new_len = new_quads.len();
        let max_len = old_len.max(new_len);
        let diff = old_len.abs_diff(new_len);
        if diff > 32 && diff * 4 >= max_len {
            return true;
        }
        let vp_ctx = viewport.map(|vp| {
            let screen = PxRect { x: 0, y: 0, w: vp.width, h: vp.height };
            let limit = (screen.area() as f64 * area_limit) as u64;
            (screen, vp.scale_factor, limit)
        });
        let delta = new_len as isize - old_len as isize;
        let mut bbox: Option<PxRect> = None;
        let mut changed = 0usize;
        let total = self.samples.len().max(1);
        for &(idx, old_q) in &self.samples {
            let i = idx as usize;
            let matches_prefix = new_quads.get(i).is_some_and(|nq| bytemuck::bytes_of(&old_q) == bytemuck::bytes_of(nq));
            let shifted = i as isize + delta;
            let matches_suffix = delta != 0
                && shifted >= 0
                && new_quads.get(shifted as usize).is_some_and(|nq| bytemuck::bytes_of(&old_q) == bytemuck::bytes_of(nq));
            if matches_prefix || matches_suffix {
                continue;
            }
            changed += 1;
            if let Some((screen, scale, limit)) = vp_ctx {
                if let Some(r) = rough_quad_screen_rect(&old_q, new_clips, layers, scale, screen) {
                    let next = bbox.map_or(r, |b| b.union(r));
                    bbox = Some(next);
                    if next.area() > limit {
                        return true;
                    }
                }
                if let Some(new_q) = new_quads.get(i)
                    && let Some(r) = rough_quad_screen_rect(new_q, new_clips, layers, scale, screen)
                {
                    let next = bbox.map_or(r, |b| b.union(r));
                    bbox = Some(next);
                    if next.area() > limit {
                        return true;
                    }
                }
            }
        }
        if vp_ctx.is_none() && changed * 2 >= total {
            return true;
        }
        max_len > MAX_PATCH_TRACKED && changed * 2 >= total
    }
}

/// 不复制整份新列表，直接拿 `drawn` 抽样预判新列表是否已是无法局部重画的大面积变化
fn quick_is_large_change_against_drawn(
    drawn: &SavedList,
    new_quads: &[Quad],
    new_clips: &[Clip],
    new_extended: bool,
    layers: &[LayerTransform],
    viewport: Option<Viewport>,
    area_limit: f64,
) -> bool {
    if drawn.extended != new_extended {
        return true;
    }
    let old_len = drawn.quads.len();
    let new_len = new_quads.len();
    let max_len = old_len.max(new_len);
    let diff = old_len.abs_diff(new_len);
    if diff > 32 && diff * 4 >= max_len {
        return true;
    }
    let vp_ctx = viewport.map(|vp| {
        let screen = PxRect { x: 0, y: 0, w: vp.width, h: vp.height };
        let limit = (screen.area() as f64 * area_limit) as u64;
        (screen, vp.scale_factor, limit)
    });
    let delta = new_len as isize - old_len as isize;
    let mut bbox: Option<PxRect> = None;
    let mut changed = 0usize;
    let total = SAMPLE_QUADS.min(old_len).max(1);
    let mut check_idx = |idx: usize| -> bool {
        let old_q = &drawn.quads[idx];
        let matches_prefix = new_quads.get(idx).is_some_and(|nq| bytemuck::bytes_of(old_q) == bytemuck::bytes_of(nq));
        let shifted = idx as isize + delta;
        let matches_suffix = delta != 0
            && shifted >= 0
            && new_quads.get(shifted as usize).is_some_and(|nq| bytemuck::bytes_of(old_q) == bytemuck::bytes_of(nq));
        if matches_prefix || matches_suffix {
            return false;
        }
        changed += 1;
        if let Some((screen, scale, limit)) = vp_ctx {
            if let Some(r) = rough_quad_screen_rect(old_q, &drawn.clips, layers, scale, screen) {
                let next = bbox.map_or(r, |b| b.union(r));
                bbox = Some(next);
                if next.area() > limit {
                    return true;
                }
            }
            if let Some(new_q) = new_quads.get(idx)
                && let Some(r) = rough_quad_screen_rect(new_q, new_clips, layers, scale, screen)
            {
                let next = bbox.map_or(r, |b| b.union(r));
                bbox = Some(next);
                if next.area() > limit {
                    return true;
                }
            }
        }
        false
    };
    if old_len <= SAMPLE_QUADS {
        for idx in 0..old_len {
            if check_idx(idx) {
                return true;
            }
        }
    } else {
        for idx in 0..SAMPLE_HEAD_EXACT {
            if check_idx(idx) {
                return true;
            }
        }
        let tail_start = old_len - SAMPLE_TAIL_EXACT;
        let rest = SAMPLE_QUADS - SAMPLE_HEAD_EXACT - SAMPLE_TAIL_EXACT;
        for k in 0..rest {
            let idx = sample_index(k, SAMPLE_HEAD_EXACT, tail_start);
            if check_idx(idx) {
                return true;
            }
        }
        for idx in tail_start..old_len {
            if check_idx(idx) {
                return true;
            }
        }
    }
    if vp_ctx.is_none() && changed * 2 >= total {
        return true;
    }
    max_len > MAX_PATCH_TRACKED && changed * 2 >= total
}

#[inline]
fn rough_quad_screen_rect(
    quad: &Quad,
    clips: &[Clip],
    layers: &[LayerTransform],
    scale: f32,
    screen: PxRect,
) -> Option<PxRect> {
    let layer = layers.get(quad.layer as usize).copied().unwrap_or(LayerTransform::IDENTITY);
    let raw = quad_unclipped_px_rect(quad, &layer, scale, screen)?;
    let clipped = apply_clip_chain(raw, quad.clip, 0, clips, layers, scale)?;
    clipped.intersect(screen)
}

#[inline]
fn estimate_quads_raw_area(quads: &[Quad]) -> f64 {
    let len = quads.len();
    if len <= EXACT_COST_LIMIT {
        return quads.iter().map(quad_raw_weighted_area).sum();
    }
    let head: f64 = quads[..COST_HEAD_EXACT].iter().map(quad_raw_weighted_area).sum();
    let mut tail = 0.0;
    for k in 0..COST_STRATIFIED_SAMPLES {
        let idx = sample_index(k, COST_HEAD_EXACT, len);
        tail += quad_raw_weighted_area(&quads[idx]);
    }
    head + tail * ((len - COST_HEAD_EXACT) as f64 / COST_STRATIFIED_SAMPLES as f64)
}

#[inline]
fn estimate_quads_clipped_area(quads: &[Quad], vw: f64, vh: f64) -> f64 {
    let len = quads.len();
    if len <= EXACT_COST_LIMIT {
        return quads.iter().map(|q| quad_clipped_weighted_area(q, vw, vh)).sum();
    }
    let head: f64 = quads[..COST_HEAD_EXACT].iter().map(|q| quad_clipped_weighted_area(q, vw, vh)).sum();
    let mut tail = 0.0;
    for k in 0..COST_STRATIFIED_SAMPLES {
        let idx = sample_index(k, COST_HEAD_EXACT, len);
        tail += quad_clipped_weighted_area(&quads[idx], vw, vh);
    }
    head + tail * ((len - COST_HEAD_EXACT) as f64 / COST_STRATIFIED_SAMPLES as f64)
}

/// 自动模式下的追踪状态：平时正常追踪；大面积换列表时切入轻量 64 图元抽样观察（零整份复制、小变化立刻恢复）；
/// 仅当反复出现"抽样看着小、实际很大"时才用指数退避挡住反复整份复制与分块比对
enum TrackMode {
    /// 正常追踪（保留 `drawn`，逐帧计算精确脏矩形）
    Active,
    /// 轻量抽样观察：不留整份 `drawn`，每次换列表用 64 个图元样本预筛（约 1 µs），
    /// 样本一旦看着只是小变化就立刻重建 `drawn` 恢复 `Active`；连续 `REFILL_IDLE_FRAMES` 帧未换列表也没修补时请求补给
    Sampled { sample: SampleSnapshot, idle_frames: u32, refill_requested: bool },
    /// 指数退避：只拦反复出现的"抽样看着小、实际很大"误判；换列表时仍做便宜抽样，
    /// 样本若已直接看出大变就转回 `Sampled`；无列表更新时同样累计 `idle_frames` 以支持纯合成层动画补给恢复
    Backoff { remaining: u32, interval: u32, sample: SampleSnapshot, idle_frames: u32, refill_requested: bool },
}

/// 元数据一致时原地分块比对的结果
enum InPlaceDiff {
    /// 完成（`self.pending` 已设为 `None` 或 `Patched`）
    Done,
    /// 自动模式下面积已超阈值，提前退出
    EarlyAborted,
    /// 变化的图元超过上限，退回整份复制
    FallbackFull,
}

/// 显示列表在两帧之间发生的变化类型
enum Pending {
    /// 列表没换也没补
    None,
    /// 只原地修补过（或分块比对发现少量图元变化）：记下每个改过的图元在上一帧画完时的原值
    Patched(HashMap<u32, Quad>),
    /// 修补太多，直接按整窗变化处理
    PatchOverflow,
    /// 抽样或提前退出已判定为大面积变化，未复制整份新列表，走整窗重画
    TooDirty,
    /// 换过整份新的显示列表（放在 `DirtyTracker::incoming`）
    Full,
}

/// 跨帧变化追踪器：管理上一帧的列表、层、分组快照和图集更新，算出这一帧的脏矩形
pub(crate) struct DirtyTracker {
    /// 廉价的代价摘要（关闭时不重算；抽样观察下结构未变时直接沿用）
    pub cost: CostSummary,
    cost_valid: bool,
    cost_groups: usize,
    cost_effects: usize,
    /// 上一次渲染的视口（用来判断是否需要按窗口裁剪重算代价）
    last_viewport: Option<Viewport>,
    /// 裁到窗口后的图元加权代价（只在换列表、改视口、修补且需要决策时更新）
    clipped_quad_cost: f64,
    clipped_valid: bool,
    /// 上一帧实际画出来的显示列表（只要是 `Some`，内容必定与 GPU 当前列表一致）
    drawn: Option<SavedList>,
    /// 这一帧新换进来、尚未与 `drawn` 比较的显示列表（复用容量）
    incoming: SavedList,
    /// `diff_quads_in_place` 复用的变化下标缓冲，避免每帧分配
    changed_scratch: Vec<u32>,
    /// `Pending::Patched` 复用的哈希表缓冲，避免每帧修补或原地比对分配
    patched_scratch: HashMap<u32, Quad>,
    /// 抽样观察 / 退避复用的样本缓冲，避免每次切换分配
    sample_scratch: Vec<(u32, Quad)>,
    pending: Pending,
    /// `drawn` / `prev_layers` / `prev_groups` / `prev_time` / `atlas` 是否对应紧邻的上一渲染帧
    committed: bool,
    /// 自上一帧渲染完以来是否收到过整份列表或大幅修补（区分换列表帧与纯合成层动画帧）
    list_updated_this_frame: bool,
    /// 自动模式下的追踪 / 抽样观察 / 指数退避状态
    track_mode: TrackMode,
    /// `Active` 下连续被抽样判定为大面积整份换列表的帧数（中小列表第 1 帧保留副本、第 2 帧切入抽样观察）
    large_list_streak: u32,
    /// 连续"抽样看着小、实际仍整窗无进展"的次数（达到 `BACKOFF_TRIGGER` 后进入指数退避）
    sample_false_neg: u32,
    /// 下一次进入指数退避时的间隔（恢复局部重画或收到小修补后重置回 `INITIAL_BACKOFF_FRAMES`）
    backoff_interval: u32,
    /// 上一帧实际画出来的层表、分组快照、动画时间
    prev_layers: Vec<LayerTransform>,
    prev_groups: Vec<GroupSnapshot>,
    prev_time: Duration,
    /// 两帧之间累积的图集 / 图片 / 外部纹理更新
    pub atlas: AtlasDamage,
}

impl Default for DirtyTracker {
    fn default() -> Self {
        Self {
            cost: CostSummary::default(),
            cost_valid: false,
            cost_groups: 0,
            cost_effects: 0,
            last_viewport: None,
            clipped_quad_cost: 0.0,
            clipped_valid: false,
            drawn: None,
            incoming: SavedList::default(),
            changed_scratch: Vec::new(),
            patched_scratch: HashMap::new(),
            sample_scratch: Vec::new(),
            pending: Pending::None,
            committed: false,
            list_updated_this_frame: false,
            track_mode: TrackMode::Active,
            large_list_streak: 0,
            sample_false_neg: 0,
            backoff_interval: INITIAL_BACKOFF_FRAMES,
            prev_layers: Vec::new(),
            prev_groups: Vec::new(),
            prev_time: Duration::ZERO,
            atlas: AtlasDamage::default(),
        }
    }
}

impl DirtyTracker {
    /// 正在完整跟踪变化（留有上一份列表或待比较的新列表，且未在抽样观察或退避）
    pub fn is_tracking(&self) -> bool {
        matches!(self.track_mode, TrackMode::Active) && (self.drawn.is_some() || matches!(self.pending, Pending::Full))
    }

    /// 这一帧已确定不需要跑局部重画规划（抽样观察、退避、或预筛已判定整窗变化）
    pub fn can_skip_render_planning(&self) -> bool {
        matches!(self.track_mode, TrackMode::Sampled { .. } | TrackMode::Backoff { .. }) || matches!(self.pending, Pending::TooDirty)
    }

    /// 上一次渲染的逻辑窗口面积
    pub fn last_screen_logical_area(&self) -> Option<f64> {
        let vp = self.last_viewport?;
        let scale = f64::from(vp.scale_factor.max(1e-3));
        Some((f64::from(vp.width) / scale) * (f64::from(vp.height) / scale))
    }

    /// 当前列表是否明显太简单（仅在代价摘要有效时返回 `true`）
    pub fn is_cheap(&self, logical_screen_area: f64) -> bool {
        self.cost_valid && self.cost.is_cheap(logical_screen_area)
    }

    /// 上一帧是否已提交干净的历史（用于区分刚建立历史的首帧与连续无进展的帧）
    pub fn is_committed(&self) -> bool {
        self.committed
    }

    /// 这一帧是否发生了整份列表复制（用于 `report_outcome` 判定抽样误判）
    pub fn had_full_list_pending(&self) -> bool {
        matches!(self.pending, Pending::Full | Pending::TooDirty)
    }

    /// 丢弃列表副本后连着 `REFILL_IDLE_FRAMES` 帧未换列表也没修补、且画质代价值得，需要补给此刻的显示列表
    pub fn needs_display_list(&self, logical_screen_area: f64) -> bool {
        if self.drawn.is_some() || self.is_cheap(logical_screen_area) {
            return false;
        }
        match &self.track_mode {
            TrackMode::Sampled { idle_frames, refill_requested, .. }
            | TrackMode::Backoff { idle_frames, refill_requested, .. } => {
                !*refill_requested && *idle_frames >= REFILL_IDLE_FRAMES
            }
            TrackMode::Active => false,
        }
    }

    /// 同 [`Self::needs_display_list`]，并记下已发过请求，避免补给到达前重复请求
    pub fn take_display_list_request(&mut self, logical_screen_area: f64) -> bool {
        if !self.needs_display_list(logical_screen_area) {
            return false;
        }
        match &mut self.track_mode {
            TrackMode::Sampled { refill_requested, .. }
            | TrackMode::Backoff { refill_requested, .. } => {
                *refill_requested = true;
                true
            }
            TrackMode::Active => false,
        }
    }

    /// 回收当前状态里的样本缓冲到 `sample_scratch`
    fn reclaim_mode_sample(&mut self) {
        let old = std::mem::replace(&mut self.track_mode, TrackMode::Active);
        match old {
            TrackMode::Sampled { sample, .. } | TrackMode::Backoff { sample, .. } => {
                self.sample_scratch = sample.samples;
            }
            TrackMode::Active => {}
        }
    }

    /// 取出当前状态里的 `SampleSnapshot`（原地复用缓冲）
    fn take_mode_sample(&mut self) -> SampleSnapshot {
        match std::mem::replace(&mut self.track_mode, TrackMode::Active) {
            TrackMode::Sampled { sample, .. } | TrackMode::Backoff { sample, .. } => sample,
            TrackMode::Active => SampleSnapshot { quad_count: 0, samples: std::mem::take(&mut self.sample_scratch), extended: false },
        }
    }

    /// 响应补给请求，用未变化的 `DisplayList` 重建 `drawn` 历史（不上传 GPU；内容对不上或已收到新列表时返回 `false`）
    pub fn supply_display_list(&mut self, list: &DisplayList, track: bool, auto: bool) -> bool {
        if !track || self.drawn.is_some() {
            return false;
        }
        let matches = match &self.track_mode {
            TrackMode::Sampled { sample, idle_frames, refill_requested }
            | TrackMode::Backoff { sample, idle_frames, refill_requested, .. } => {
                (*refill_requested || *idle_frames >= REFILL_IDLE_FRAMES) && sample.matches_exact(&list.quads, list.extended)
            }
            TrackMode::Active => false,
        };
        if !matches {
            return false;
        }
        self.cost = CostSummary::of_list(list);
        self.cost_valid = true;
        self.cost_groups = list.groups.len();
        self.cost_effects = list.quad_effects.len();
        self.clipped_valid = false;
        if auto
            && let Some(area) = self.last_screen_logical_area()
            && self.cost.is_cheap(area)
        {
            self.drop_history();
            return false;
        }
        self.reclaim_mode_sample();
        let mut saved = SavedList::default();
        saved.copy_from_list(list);
        self.drawn = Some(saved);
        self.pending = Pending::None;
        self.committed = false;
        self.list_updated_this_frame = false;
        self.large_list_streak = 0;
        self.sample_false_neg = 0;
        self.backoff_interval = INITIAL_BACKOFF_FRAMES;
        self.track_mode = TrackMode::Active;
        self.atlas.clear();
        true
    }

    /// 切换局部重画模式时重置退避与提交标记（关掉时同时释放副本）
    pub fn reset_for_mode(&mut self, off: bool) {
        if off {
            self.drop_history();
            self.cost_valid = false;
        } else {
            self.reclaim_mode_sample();
            self.large_list_streak = 0;
            self.sample_false_neg = 0;
            self.backoff_interval = INITIAL_BACKOFF_FRAMES;
            self.list_updated_this_frame = false;
            self.committed = false;
        }
    }

    /// 丢掉留存的列表和历史状态（关掉局部重画或退回简单画面时释放内存）
    pub fn drop_history(&mut self) {
        self.reclaim_mode_sample();
        self.drawn = None;
        self.incoming = SavedList::default();
        self.pending = Pending::None;
        self.committed = false;
        self.list_updated_this_frame = false;
        self.large_list_streak = 0;
        self.sample_false_neg = 0;
        self.backoff_interval = INITIAL_BACKOFF_FRAMES;
        self.prev_layers.clear();
        self.prev_groups.clear();
        self.atlas.clear();
        self.clipped_valid = false;
    }

    /// 抽样观察 / 退避跳过了本帧局部重画规划后调用：推进空闲列表帧数与退避倒数（静止不出帧不会调到这里）
    pub fn end_skipped_frame(&mut self, viewport: Viewport) {
        self.last_viewport = Some(viewport);
        if matches!(self.pending, Pending::TooDirty) {
            self.pending = Pending::None;
        }
        let updated = std::mem::take(&mut self.list_updated_this_frame);
        match &mut self.track_mode {
            TrackMode::Sampled { idle_frames, refill_requested, .. } => {
                if updated {
                    *idle_frames = 0;
                    *refill_requested = false;
                } else {
                    *idle_frames = idle_frames.saturating_add(1);
                }
            }
            TrackMode::Backoff { remaining, interval, idle_frames, refill_requested, .. } => {
                if updated {
                    *idle_frames = 0;
                    *refill_requested = false;
                } else {
                    *idle_frames = idle_frames.saturating_add(1);
                }
                if *remaining <= 1 {
                    let next_interval = interval.saturating_mul(2).min(MAX_BACKOFF_FRAMES);
                    self.backoff_interval = next_interval;
                    let (sample, idle, requested) = match std::mem::replace(&mut self.track_mode, TrackMode::Active) {
                        TrackMode::Backoff { sample, idle_frames, refill_requested, .. } => (sample, idle_frames, refill_requested),
                        _ => unreachable!(),
                    };
                    // 退避期满回到抽样观察试探一次；若紧接着仍是抽样误判，下一次立即以加倍后的间隔重新退避
                    self.sample_false_neg = BACKOFF_TRIGGER.saturating_sub(1);
                    self.track_mode = TrackMode::Sampled { sample, idle_frames: idle, refill_requested: requested };
                    self.committed = false;
                } else {
                    *remaining -= 1;
                }
            }
            TrackMode::Active => {}
        }
    }

    /// 如果 `pending` 是原地修补且随后要换整份或放弃，先把 `drawn` 恢复到上一帧提交时的原值并回收哈希表缓冲
    fn restore_patched_drawn(&mut self) {
        if let Pending::Patched(mut map) = std::mem::replace(&mut self.pending, Pending::None) {
            if let Some(drawn) = self.drawn.as_mut() {
                for (idx, old) in map.drain() {
                    if let Some(slot) = drawn.quads.get_mut(idx as usize) {
                        *slot = old;
                    }
                }
                self.clipped_valid = false;
            } else {
                map.clear();
            }
            self.patched_scratch = map;
        }
    }

    /// 切入轻量抽样观察：丢掉不再一致的 `drawn`，仅留 64 个图元样本
    fn enter_sampled(&mut self, quads: &[Quad], extended: bool) {
        self.drawn = None;
        self.incoming = SavedList::default();
        self.pending = Pending::TooDirty;
        self.committed = false;
        self.clipped_valid = false;
        let mut snap = SampleSnapshot { quad_count: 0, samples: std::mem::take(&mut self.sample_scratch), extended: false };
        snap.refill(quads, extended);
        self.track_mode = TrackMode::Sampled { sample: snap, idle_frames: 0, refill_requested: false };
    }

    /// 连续抽样误判后切入指数退避：保留当前列表的 64 图元样本以识别变化何时变为明显大变或校验补给
    fn enter_backoff(&mut self, quads: &[Quad], extended: bool) {
        self.drawn = None;
        self.incoming = SavedList::default();
        self.pending = Pending::TooDirty;
        self.committed = false;
        self.clipped_valid = false;
        let mut snap = SampleSnapshot { quad_count: 0, samples: std::mem::take(&mut self.sample_scratch), extended: false };
        snap.refill(quads, extended);
        let interval = self.backoff_interval;
        self.track_mode = TrackMode::Backoff { remaining: interval, interval, sample: snap, idle_frames: 0, refill_requested: false };
    }

    /// `Active` 下抽样判定为大面积整份换列表：中小列表第 1 帧保留副本、第 2 帧或大列表立刻切入抽样观察
    fn handle_large_list_change(&mut self, list: &DisplayList) {
        self.large_list_streak = self.large_list_streak.saturating_add(1);
        self.sample_false_neg = 0;
        if list.quads.len() <= LARGE_LIST_IMMEDIATE_SAMPLE && self.large_list_streak < DROP_DRAWN_SMALL_LIST_STREAK {
            let mut saved = self.drawn.take().unwrap_or_default();
            saved.copy_from_list(list);
            self.drawn = Some(saved);
            self.pending = Pending::None;
            self.committed = false;
            self.clipped_valid = false;
            return;
        }
        self.enter_sampled(&list.quads, list.extended);
    }

    fn handle_large_quads_change(&mut self, quads: &[Quad]) {
        self.large_list_streak = self.large_list_streak.saturating_add(1);
        self.sample_false_neg = 0;
        if quads.len() <= LARGE_LIST_IMMEDIATE_SAMPLE && self.large_list_streak < DROP_DRAWN_SMALL_LIST_STREAK {
            let mut saved = self.drawn.take().unwrap_or_default();
            saved.copy_from_quads(quads);
            self.drawn = Some(saved);
            self.pending = Pending::None;
            self.committed = false;
            self.clipped_valid = false;
            return;
        }
        self.enter_sampled(quads, false);
    }

    /// 抽样看着小但分块比对中途面积超限（抽样误判）：累计误判次数，达标进入指数退避
    fn handle_sample_false_negative_list(&mut self, list: &DisplayList) {
        self.large_list_streak = self.large_list_streak.saturating_add(1);
        self.sample_false_neg = self.sample_false_neg.saturating_add(1);
        if self.sample_false_neg >= BACKOFF_TRIGGER {
            self.enter_backoff(&list.quads, list.extended);
        } else if list.quads.len() <= LARGE_LIST_IMMEDIATE_SAMPLE && self.large_list_streak < DROP_DRAWN_SMALL_LIST_STREAK {
            let mut saved = self.drawn.take().unwrap_or_default();
            saved.copy_from_list(list);
            self.drawn = Some(saved);
            self.pending = Pending::None;
            self.committed = false;
            self.clipped_valid = false;
        } else {
            self.enter_sampled(&list.quads, list.extended);
        }
    }

    fn handle_sample_false_negative_quads(&mut self, quads: &[Quad]) {
        self.large_list_streak = self.large_list_streak.saturating_add(1);
        self.sample_false_neg = self.sample_false_neg.saturating_add(1);
        if self.sample_false_neg >= BACKOFF_TRIGGER {
            self.enter_backoff(quads, false);
        } else if quads.len() <= LARGE_LIST_IMMEDIATE_SAMPLE && self.large_list_streak < DROP_DRAWN_SMALL_LIST_STREAK {
            let mut saved = self.drawn.take().unwrap_or_default();
            saved.copy_from_quads(quads);
            self.drawn = Some(saved);
            self.pending = Pending::None;
            self.committed = false;
            self.clipped_valid = false;
        } else {
            self.enter_sampled(quads, false);
        }
    }

    /// 本帧完整规划结束后汇报结果（仅自动模式）：
    /// - 进入局部重画或热身有进展时清零连续大变与误判计数；
    /// - 纯合成层变化（显示列表未换过）绝不进入退避；
    /// - 只有整份换列表且走完复制/大列表比对仍整窗无进展时才计入抽样误判并在连续 `BACKOFF_TRIGGER` 次后退避
    pub fn report_outcome(
        &mut self,
        auto: bool,
        plan: PartialPlan,
        policy_streak: u32,
        had_full_copy: bool,
        was_committed: bool,
    ) {
        let updated = std::mem::take(&mut self.list_updated_this_frame);
        if !auto || !matches!(self.track_mode, TrackMode::Active) {
            return;
        }
        match plan {
            PartialPlan::Capture | PartialPlan::Redraw { .. } => {
                self.large_list_streak = 0;
                self.sample_false_neg = 0;
                self.backoff_interval = INITIAL_BACKOFF_FRAMES;
                return;
            }
            PartialPlan::Full => {
                if policy_streak > 0 {
                    self.large_list_streak = 0;
                    self.sample_false_neg = 0;
                    return;
                }
                if !was_committed {
                    return;
                }
            }
        }
        if !updated {
            return;
        }
        let large_list = self.drawn.as_ref().is_some_and(|d| d.quads.len() > LARGE_LIST_IMMEDIATE_SAMPLE);
        if !had_full_copy && !large_list {
            return;
        }
        self.sample_false_neg = self.sample_false_neg.saturating_add(1);
        if self.sample_false_neg >= BACKOFF_TRIGGER {
            let mut snap = SampleSnapshot { quad_count: 0, samples: std::mem::take(&mut self.sample_scratch), extended: false };
            if let Some(drawn) = self.drawn.as_ref() {
                snap.refill(&drawn.quads, drawn.extended);
            }
            let interval = self.backoff_interval;
            self.drawn = None;
            self.incoming = SavedList::default();
            self.clipped_valid = false;
            self.committed = false;
            self.track_mode = TrackMode::Backoff { remaining: interval, interval, sample: snap, idle_frames: 0, refill_requested: false };
        }
    }

    /// 返回当前列表裁到 `viewport` 后的图元加权代价（仅在列表或视口变化且真的需要决策时算一次）
    pub fn quad_cost(&mut self, viewport: Viewport) -> f64 {
        if self.clipped_valid && self.last_viewport.is_some_and(|vp| same_viewport(vp, viewport)) {
            return self.clipped_quad_cost;
        }
        let cost = match (&self.pending, &self.drawn) {
            (Pending::Full, _) => self.incoming.clipped_quad_cost(viewport),
            (_, Some(drawn)) => drawn.clipped_quad_cost(viewport),
            _ => {
                let scale = f64::from(viewport.scale_factor.max(1e-3));
                let area = (f64::from(viewport.width) / scale * f64::from(viewport.height) / scale).max(1.0);
                self.cost.raw_weighted_area / area + f64::from(self.cost.quad_count) * QUAD_VERTEX_COST
            }
        };
        self.clipped_quad_cost = cost;
        self.clipped_valid = true;
        self.last_viewport = Some(viewport);
        cost
    }

    /// 收到整份新的显示列表。`track`：是否启用局部重画跟踪；`auto`：自动模式（允许廉价筛除、抽样预判、提前退出与退避）；`has_base`：当前是否已有有效底图
    pub fn set_display_list(&mut self, list: &DisplayList, track: bool, auto: bool, has_base: bool) {
        if !track {
            self.drop_history();
            self.cost_valid = false;
            return;
        }
        self.list_updated_this_frame = true;

        // 自动模式抽样观察 / 指数退避：每次换列表都做便宜的 64 图元抽样（约 1 µs），
        // 抽样观察下样本一旦看着只是小变化立刻结束等待并重建历史；退避只拦反复误判
        if auto && matches!(self.track_mode, TrackMode::Sampled { .. } | TrackMode::Backoff { .. }) {
            let large = match &self.track_mode {
                TrackMode::Sampled { sample, .. } | TrackMode::Backoff { sample, .. } => {
                    sample.is_large_change(&list.quads, &list.clips, list.extended, &self.prev_layers, self.last_viewport, ENTER_MAX_AREA)
                }
                TrackMode::Active => unreachable!(),
            };
            let reuse_cost = self.cost_valid
                && list.quads.len().abs_diff(self.cost.quad_count as usize) <= 64
                && list.groups.len() == self.cost_groups
                && list.quad_effects.len() == self.cost_effects;
            if !large || !reuse_cost {
                self.cost = CostSummary::of_list(list);
                self.cost_valid = true;
                self.cost_groups = list.groups.len();
                self.cost_effects = list.quad_effects.len();
                self.clipped_valid = false;
                if let Some(area) = self.last_screen_logical_area()
                    && self.cost.is_cheap(area)
                {
                    self.drop_history();
                    return;
                }
            }
            if large {
                let mut sample = self.take_mode_sample();
                sample.refill(&list.quads, list.extended);
                self.track_mode = TrackMode::Sampled { sample, idle_frames: 0, refill_requested: false };
                self.sample_false_neg = 0;
                self.drawn = None;
                self.pending = Pending::TooDirty;
                self.committed = false;
                return;
            }
            if let TrackMode::Backoff { sample, idle_frames, refill_requested, .. } = &mut self.track_mode {
                sample.refill(&list.quads, list.extended);
                *idle_frames = 0;
                *refill_requested = false;
                self.drawn = None;
                self.pending = Pending::TooDirty;
                self.committed = false;
                return;
            }
            // Sampled 下样本看着已是小变化：立刻结束抽样并重建干净的完整历史，下一帧恢复精确比较与热身
            self.reclaim_mode_sample();
            let mut saved = self.drawn.take().unwrap_or_default();
            saved.copy_from_list(list);
            self.drawn = Some(saved);
            self.pending = Pending::None;
            self.committed = false;
            self.large_list_streak = 0;
            self.track_mode = TrackMode::Active;
            return;
        }

        // 完整追踪状态：先恢复此前未渲染的原地修补，确保 `drawn` 与上一渲染帧严格一致
        self.restore_patched_drawn();

        // 快速路径：代价摘要已有效且新旧列表结构、元数据与图元数完全一致时，先抽样预判再原地分块比对，
        // 少量变化时按差值增量更新代价与裁剪代价，省掉每帧 256 图元代价扫描与整份复制
        if self.cost_valid
            && let Some(drawn) = self.drawn.as_ref()
            && drawn.metadata_equals(list)
        {
            if auto && !drawn.quads.is_empty() {
                let area_limit = if has_base { ACTIVE_MAX_AREA } else { ENTER_MAX_AREA };
                if quick_is_large_change_against_drawn(drawn, &list.quads, &list.clips, list.extended, &self.prev_layers, self.last_viewport, area_limit) {
                    if list.quads.len() <= LARGE_LIST_IMMEDIATE_SAMPLE {
                        self.cost = CostSummary::of_list(list);
                        self.cost_groups = list.groups.len();
                        self.cost_effects = list.quad_effects.len();
                        self.clipped_valid = false;
                    }
                    self.handle_large_list_change(list);
                    return;
                }
            }
            match self.diff_quads_in_place(&list.quads, &list.clips, auto, has_base) {
                InPlaceDiff::Done => {
                    self.large_list_streak = 0;
                    if auto
                        && let Some(area) = self.last_screen_logical_area()
                        && self.cost.is_cheap(area)
                    {
                        self.drop_history();
                    }
                    return;
                }
                InPlaceDiff::EarlyAborted => {
                    if list.quads.len() <= LARGE_LIST_IMMEDIATE_SAMPLE {
                        self.cost = CostSummary::of_list(list);
                        self.cost_groups = list.groups.len();
                        self.cost_effects = list.quad_effects.len();
                        self.clipped_valid = false;
                    }
                    self.handle_sample_false_negative_list(list);
                    return;
                }
                InPlaceDiff::FallbackFull => {}
            }
        }

        self.cost = CostSummary::of_list(list);
        self.cost_valid = true;
        self.cost_groups = list.groups.len();
        self.cost_effects = list.quad_effects.len();
        self.clipped_valid = false;

        // 自动模式下，已知上一帧视口且新列表明显太简单，不等到 render 就直接省掉克隆
        if auto
            && let Some(area) = self.last_screen_logical_area()
            && self.cost.is_cheap(area)
        {
            self.drop_history();
            return;
        }

        if let Some(drawn) = self.drawn.as_ref() {
            // 自动模式：先做 O(1) 抽样预判（≤64 图元时扫完，大列表抽 64 个），明显大变不走完整比对
            if auto && !drawn.quads.is_empty() {
                let area_limit = if has_base { ACTIVE_MAX_AREA } else { ENTER_MAX_AREA };
                if quick_is_large_change_against_drawn(drawn, &list.quads, &list.clips, list.extended, &self.prev_layers, self.last_viewport, area_limit) {
                    self.handle_large_list_change(list);
                    return;
                }
            }
            // 上方快速路径未命中（首次 `cost_valid == false`）时再试一次原地分块比对
            if drawn.metadata_equals(list) {
                match self.diff_quads_in_place(&list.quads, &list.clips, auto, has_base) {
                    InPlaceDiff::Done => {
                        self.large_list_streak = 0;
                        return;
                    }
                    InPlaceDiff::EarlyAborted => {
                        self.handle_sample_false_negative_list(list);
                        return;
                    }
                    InPlaceDiff::FallbackFull => {}
                }
            }
        }

        self.large_list_streak = 0;
        self.incoming.copy_from_list(list);
        self.pending = Pending::Full;
    }

    /// 收到整份纯图元列表
    pub fn set_quads(&mut self, quads: &[Quad], track: bool, auto: bool, has_base: bool) {
        if !track {
            self.drop_history();
            self.cost_valid = false;
            return;
        }
        self.list_updated_this_frame = true;

        if auto && matches!(self.track_mode, TrackMode::Sampled { .. } | TrackMode::Backoff { .. }) {
            let large = match &self.track_mode {
                TrackMode::Sampled { sample, .. } | TrackMode::Backoff { sample, .. } => {
                    sample.is_large_change(quads, &[], false, &self.prev_layers, self.last_viewport, ENTER_MAX_AREA)
                }
                TrackMode::Active => unreachable!(),
            };
            let reuse_cost = self.cost_valid
                && quads.len().abs_diff(self.cost.quad_count as usize) <= 64
                && self.cost_groups == 0
                && self.cost_effects == 0;
            if !large || !reuse_cost {
                self.cost = CostSummary::of_quads(quads);
                self.cost_valid = true;
                self.cost_groups = 0;
                self.cost_effects = 0;
                self.clipped_valid = false;
                if let Some(area) = self.last_screen_logical_area()
                    && self.cost.is_cheap(area)
                {
                    self.drop_history();
                    return;
                }
            }
            if large {
                let mut sample = self.take_mode_sample();
                sample.refill(quads, false);
                self.track_mode = TrackMode::Sampled { sample, idle_frames: 0, refill_requested: false };
                self.sample_false_neg = 0;
                self.drawn = None;
                self.pending = Pending::TooDirty;
                self.committed = false;
                return;
            }
            if let TrackMode::Backoff { sample, idle_frames, refill_requested, .. } = &mut self.track_mode {
                sample.refill(quads, false);
                *idle_frames = 0;
                *refill_requested = false;
                self.drawn = None;
                self.pending = Pending::TooDirty;
                self.committed = false;
                return;
            }
            self.reclaim_mode_sample();
            let mut saved = self.drawn.take().unwrap_or_default();
            saved.copy_from_quads(quads);
            self.drawn = Some(saved);
            self.pending = Pending::None;
            self.committed = false;
            self.large_list_streak = 0;
            self.track_mode = TrackMode::Active;
            return;
        }

        self.cost = CostSummary::of_quads(quads);
        self.cost_valid = true;
        self.cost_groups = 0;
        self.cost_effects = 0;
        self.clipped_valid = false;

        if auto
            && let Some(area) = self.last_screen_logical_area()
            && self.cost.is_cheap(area)
        {
            self.drop_history();
            return;
        }

        self.restore_patched_drawn();

        if let Some(drawn) = self.drawn.as_ref() {
            if auto && !drawn.quads.is_empty() {
                let area_limit = if has_base { ACTIVE_MAX_AREA } else { ENTER_MAX_AREA };
                if quick_is_large_change_against_drawn(drawn, quads, &[], false, &self.prev_layers, self.last_viewport, area_limit) {
                    self.handle_large_quads_change(quads);
                    return;
                }
            }
            if drawn.plain_metadata_equals(quads.len()) {
                match self.diff_quads_in_place(quads, &[], auto, has_base) {
                    InPlaceDiff::Done => {
                        self.large_list_streak = 0;
                        return;
                    }
                    InPlaceDiff::EarlyAborted => {
                        self.handle_sample_false_negative_quads(quads);
                        return;
                    }
                    InPlaceDiff::FallbackFull => {}
                }
            }
        }

        self.large_list_streak = 0;
        self.incoming.copy_from_quads(quads);
        self.pending = Pending::Full;
    }

    /// 元数据与长度相同时，按 64 图元一块用字节切片快速找出真正变了的图元；少量变化直接原地写成 `Pending::Patched`
    fn diff_quads_in_place(&mut self, new_quads: &[Quad], new_clips: &[Clip], auto: bool, has_base: bool) -> InPlaceDiff {
        let Some(drawn) = self.drawn.as_mut() else {
            return InPlaceDiff::FallbackFull;
        };
        let old_bytes = bytemuck::cast_slice::<Quad, u8>(&drawn.quads);
        let new_bytes = bytemuck::cast_slice::<Quad, u8>(new_quads);
        const QUAD_BYTES: usize = std::mem::size_of::<Quad>();
        const CHUNK_BYTES: usize = CHUNK_QUADS * QUAD_BYTES;
        let early_ctx = auto.then_some(self.last_viewport).flatten().map(|vp| {
            let screen = PxRect { x: 0, y: 0, w: vp.width, h: vp.height };
            let limit = if has_base { ACTIVE_MAX_AREA } else { ENTER_MAX_AREA };
            (screen, vp.scale_factor, (screen.area() as f64 * limit) as u64)
        });
        let mut changed = std::mem::take(&mut self.changed_scratch);
        changed.clear();
        let mut bbox: Option<PxRect> = None;
        let mut base = 0usize;
        for (oc, nc) in old_bytes.chunks(CHUNK_BYTES).zip(new_bytes.chunks(CHUNK_BYTES)) {
            if oc != nc {
                let count = oc.len() / QUAD_BYTES;
                for k in 0..count {
                    let idx = base + k;
                    let oq = &drawn.quads[idx];
                    let nq = &new_quads[idx];
                    if bytemuck::bytes_of(oq) != bytemuck::bytes_of(nq) {
                        if let Some((screen, scale, max_area)) = early_ctx {
                            for q in [oq, nq] {
                                if let Some(r) = rough_quad_screen_rect(q, new_clips, &self.prev_layers, scale, screen) {
                                    let next = bbox.map_or(r, |b| b.union(r));
                                    bbox = Some(next);
                                    if next.area() > max_area {
                                        self.changed_scratch = changed;
                                        return InPlaceDiff::EarlyAborted;
                                    }
                                }
                            }
                        }
                        if changed.len() >= MAX_PATCH_TRACKED {
                            self.changed_scratch = changed;
                            return InPlaceDiff::FallbackFull;
                        }
                        changed.push(idx as u32);
                    }
                }
            }
            base += CHUNK_QUADS;
        }
        if changed.is_empty() {
            self.changed_scratch = changed;
            self.pending = Pending::None;
            return InPlaceDiff::Done;
        }
        let vp_info = self.clipped_valid.then_some(self.last_viewport).flatten().map(|vp| {
            let scale = f64::from(vp.scale_factor.max(1e-3));
            let vw = f64::from(vp.width) / scale;
            let vh = f64::from(vp.height) / scale;
            (vw, vh, (vw * vh).max(1.0))
        });
        let mut map = std::mem::take(&mut self.patched_scratch);
        map.clear();
        for &idx in &changed {
            let i = idx as usize;
            let old = drawn.quads[i];
            let new = new_quads[i];
            self.cost.raw_weighted_area = (self.cost.raw_weighted_area + quad_raw_weighted_area(&new) - quad_raw_weighted_area(&old)).max(0.0);
            if let Some((vw, vh, area)) = vp_info {
                self.clipped_quad_cost = (self.clipped_quad_cost + (quad_clipped_weighted_area(&new, vw, vh) - quad_clipped_weighted_area(&old, vw, vh)) / area).max(0.0);
            }
            map.insert(idx, old);
            drawn.quads[i] = new;
            if (new.layer != 0 || new.clip != 0) && (old.layer == 0 && old.clip == 0) && !drawn.non_root_quads.contains(&idx) {
                drawn.non_root_quads.push(idx);
            }
        }
        self.changed_scratch = changed;
        self.pending = Pending::Patched(map);
        InPlaceDiff::Done
    }

    /// 收到原地修补（结构与图元数不变，只改了 `ranges` 里的图元）。
    /// 在覆盖留存的图元之前先记下它们改前的样子，同时增量更新代价估算；退避期间收到小修补会立即结束退避
    pub fn patch_display_list(&mut self, list: &DisplayList, ranges: &[Range<u32>], track: bool, auto: bool) {
        if !track {
            return;
        }
        // 抽样观察或退避期间收到小范围原地修补：这是变化已经变小的明确信号，立刻恢复完整追踪
        if !matches!(self.track_mode, TrackMode::Active) {
            let patched_count: usize = ranges.iter().map(|r| (r.end - r.start) as usize).sum();
            if patched_count > SMALL_PATCH_RECOVERY {
                self.drawn = None;
                self.committed = false;
                self.list_updated_this_frame = true;
                match &mut self.track_mode {
                    TrackMode::Sampled { sample, idle_frames, refill_requested }
                    | TrackMode::Backoff { sample, idle_frames, refill_requested, .. } => {
                        sample.refill(&list.quads, list.extended);
                        *idle_frames = 0;
                        *refill_requested = false;
                    }
                    TrackMode::Active => {}
                }
                return;
            }
            self.cost = CostSummary::of_list(list);
            self.cost_valid = true;
            self.cost_groups = list.groups.len();
            self.cost_effects = list.quad_effects.len();
            self.clipped_valid = false;
            if auto
                && let Some(area) = self.last_screen_logical_area()
                && self.cost.is_cheap(area)
            {
                self.drop_history();
                return;
            }
            self.reclaim_mode_sample();
            let mut saved = self.drawn.take().unwrap_or_default();
            saved.copy_from_list(list);
            self.drawn = Some(saved);
            self.pending = Pending::None;
            self.committed = false;
            self.list_updated_this_frame = false;
            self.large_list_streak = 0;
            self.sample_false_neg = 0;
            self.backoff_interval = INITIAL_BACKOFF_FRAMES;
            self.track_mode = TrackMode::Active;
            return;
        }
        self.large_list_streak = 0;
        if matches!(self.pending, Pending::Full) {
            // 新列表还没渲染过：直接把修补写到 `incoming` 上，并更新未裁剪代价
            for r in ranges {
                for i in r.start as usize..r.end as usize {
                    if let (Some(old), Some(&new)) = (self.incoming.quads.get_mut(i), list.quads.get(i)) {
                        self.cost.raw_weighted_area += quad_raw_weighted_area(&new) - quad_raw_weighted_area(old);
                        *old = new;
                    }
                }
            }
            self.incoming.rebuild_non_root();
            self.clipped_valid = false;
            return;
        }
        let Some(drawn) = self.drawn.as_mut() else {
            // 简单画面没留副本：这里不做遍历（原列表中修补的只是个别图元，不会把简单画面突然变成重画面）
            return;
        };
        if drawn.quads.len() != list.quads.len() {
            self.incoming.copy_from_list(list);
            self.pending = Pending::Full;
            self.clipped_valid = false;
            return;
        }
        let vp_info = self.clipped_valid.then_some(self.last_viewport).flatten().map(|vp| {
            let scale = f64::from(vp.scale_factor.max(1e-3));
            let vw = f64::from(vp.width) / scale;
            let vh = f64::from(vp.height) / scale;
            (vw, vh, (vw * vh).max(1.0))
        });
        if matches!(self.pending, Pending::None) {
            let mut map = std::mem::take(&mut self.patched_scratch);
            map.clear();
            self.pending = Pending::Patched(map);
        }
        let mut overflow = matches!(self.pending, Pending::PatchOverflow);
        for r in ranges {
            for idx in r.start..r.end {
                let i = idx as usize;
                let old = drawn.quads[i];
                let new = list.quads[i];
                self.cost.raw_weighted_area += quad_raw_weighted_area(&new) - quad_raw_weighted_area(&old);
                if let Some((vw, vh, area)) = vp_info {
                    self.clipped_quad_cost += (quad_clipped_weighted_area(&new, vw, vh) - quad_clipped_weighted_area(&old, vw, vh)) / area;
                }
                if !overflow
                    && let Pending::Patched(ref mut map) = self.pending
                {
                    map.entry(idx).or_insert(old);
                    if map.len() > MAX_PATCH_TRACKED {
                        overflow = true;
                    }
                }
                drawn.quads[i] = new;
                if (new.layer != 0 || new.clip != 0) && (old.layer == 0 && old.clip == 0) && !drawn.non_root_quads.contains(&idx) {
                    drawn.non_root_quads.push(idx);
                }
            }
        }
        if overflow {
            self.pending = Pending::PatchOverflow;
        }
    }

    /// 算出这一帧相对上一帧的屏幕脏矩形（物理像素）。
    /// `curr_groups` 是这一帧刚算出来的分组快照（未做局部跳过前的完整分组状态）；
    /// `early_exit_area` 非空时，一旦脏矩形面积超过它就立即返回 `FrameDirty::Full` 停止比较
    pub fn diff_frame(
        &self,
        curr_layers: &[LayerTransform],
        curr_groups: &[GroupSnapshot],
        viewport: Viewport,
        time: Duration,
        early_exit_area: Option<u64>,
    ) -> FrameDirty {
        let screen = PxRect { x: 0, y: 0, w: viewport.width, h: viewport.height };
        let scale = viewport.scale_factor;
        if !self.committed || !matches!(self.track_mode, TrackMode::Active) {
            return FrameDirty::Full;
        }
        let Some(old) = self.drawn.as_ref() else {
            return FrameDirty::Full;
        };
        if matches!(self.pending, Pending::PatchOverflow | Pending::TooDirty) {
            return FrameDirty::Full;
        }
        let new = match self.pending {
            Pending::Full => &self.incoming,
            Pending::None | Pending::Patched(_) => old,
            Pending::PatchOverflow | Pending::TooDirty => return FrameDirty::Full,
        };
        if old.extended != new.extended {
            return FrameDirty::Full;
        }

        let mut dirty = FrameDirty::Clean;
        let time_changed = time != self.prev_time;

        // 1. 哪些合成层变了（旧层表与新层表按字节比较；缺省视为单位变换；≤64 层走栈数组免每帧堆分配）
        let max_layers = self.prev_layers.len().max(curr_layers.len()).max(1);
        let mut layer_stack = [false; 64];
        let mut layer_heap = Vec::new();
        let layer_changed: &mut [bool] = if max_layers <= layer_stack.len() {
            &mut layer_stack[..max_layers]
        } else {
            layer_heap.resize(max_layers, false);
            &mut layer_heap[..]
        };
        let mut any_layer_changed = false;
        for (i, slot) in layer_changed.iter_mut().enumerate() {
            let a = self.prev_layers.get(i).copied().unwrap_or(LayerTransform::IDENTITY);
            let b = curr_layers.get(i).copied().unwrap_or(LayerTransform::IDENTITY);
            if bytemuck::bytes_of(&a) != bytemuck::bytes_of(&b) {
                *slot = true;
                any_layer_changed = true;
            }
        }
        let root_layer_changed = layer_changed[0];

        // 2. 哪些裁剪变了（裁剪表本身变了、父裁剪变了、或裁剪所在合成层变了）
        let is_full_new = matches!(self.pending, Pending::Full);
        let old_clip_dirty = compute_clip_dirty(&old.clips, is_full_new.then_some(&new.clips), layer_changed);
        let new_clip_dirty = if is_full_new {
            compute_clip_dirty(&new.clips, Some(&old.clips), layer_changed)
        } else {
            old_clip_dirty.clone()
        };
        let any_clip_dirty = old_clip_dirty.iter().any(|&v| v) || new_clip_dirty.iter().any(|&v| v);

        // 3. 渐变 / 滤镜表有没有变
        let gradients_same = !is_full_new
            || (old.gradients.len() == new.gradients.len()
                && bytemuck::cast_slice::<[f32; 4], u8>(&old.gradients) == bytemuck::cast_slice::<[f32; 4], u8>(&new.gradients));

        // 4. 分组变化（含 `GroupChange` 模糊 / 滤镜过渡、透明度、范围、近似缓存精化）
        let old_len = old.quads.len();
        let new_len = new.quads.len();
        let (prefix, suffix) = if is_full_new {
            if old_len == new_len {
                (old_len, 0)
            } else {
                common_prefix_suffix(&old.quads, &new.quads)
            }
        } else {
            (old_len, 0)
        };
        let old_tail = old_len - suffix;
        let new_tail = new_len - suffix;
        let quad_delta = new_len as isize - old_len as isize;

        diff_groups(
            &self.prev_groups,
            curr_groups,
            &old_clip_dirty,
            &new_clip_dirty,
            old_tail as u32,
            quad_delta,
            &mut dirty,
        );
        if matches!(dirty, FrameDirty::Full) || matches!((dirty, early_exit_area), (FrameDirty::Rect(r), Some(limit)) if r.area() > limit) {
            return FrameDirty::Full;
        }

        // 5. 特效表变化、随时间变化的着色器、外部纹理 / 大图更新
        diff_effects(
            old,
            new,
            &self.prev_layers,
            curr_layers,
            &self.prev_groups,
            curr_groups,
            is_full_new,
            old_tail as u32,
            new_tail as u32,
            time_changed,
            &self.atlas,
            scale,
            screen,
            &mut dirty,
        );
        if matches!(dirty, FrameDirty::Full) || matches!((dirty, early_exit_area), (FrameDirty::Rect(r), Some(limit)) if r.area() > limit) {
            return FrameDirty::Full;
        }

        // 6. 图元变化（面积一超过提前退出阈值立即停下并返回 `FrameDirty::Full`）
        match &self.pending {
            Pending::None => {
                // 列表没变：只需看层、裁剪、图集变化
                if root_layer_changed {
                    for (i, q) in new.quads.iter().enumerate() {
                        if let Some(r) = quad_dirty_screen_rect(i as u32, q, old, &self.prev_groups, &self.prev_layers, scale, screen)
                            && dirty.add_checked(r, early_exit_area)
                        {
                            return FrameDirty::Full;
                        }
                        if let Some(r) = quad_dirty_screen_rect(i as u32, q, new, curr_groups, curr_layers, scale, screen)
                            && dirty.add_checked(r, early_exit_area)
                        {
                            return FrameDirty::Full;
                        }
                    }
                } else if any_layer_changed || any_clip_dirty {
                    for &idx in &new.non_root_quads {
                        let q = &new.quads[idx as usize];
                        if layer_is_dirty(layer_changed, q.layer) || clip_is_dirty(&old_clip_dirty, q.clip) || clip_is_dirty(&new_clip_dirty, q.clip) {
                            if let Some(r) = quad_dirty_screen_rect(idx, q, old, &self.prev_groups, &self.prev_layers, scale, screen)
                                && dirty.add_checked(r, early_exit_area)
                            {
                                return FrameDirty::Full;
                            }
                            if let Some(r) = quad_dirty_screen_rect(idx, q, new, curr_groups, curr_layers, scale, screen)
                                && dirty.add_checked(r, early_exit_area)
                            {
                                return FrameDirty::Full;
                            }
                        }
                    }
                }
                if !self.atlas.is_empty() {
                    scan_atlas_damage(new, &self.prev_layers, curr_layers, &self.prev_groups, curr_groups, &self.atlas, scale, screen, &mut dirty);
                }
            }
            Pending::Patched(map) => {
                // 原地修补：`drawn.quads[idx]` 已是新值，`map[&idx]` 是改前的旧值
                for (&idx, old_q) in map {
                    let new_q = &new.quads[idx as usize];
                    if bytemuck::bytes_of(old_q) != bytemuck::bytes_of(new_q) {
                        if let Some(r) = quad_dirty_screen_rect(idx, old_q, old, &self.prev_groups, &self.prev_layers, scale, screen)
                            && dirty.add_checked(r, early_exit_area)
                        {
                            return FrameDirty::Full;
                        }
                        if let Some(r) = quad_dirty_screen_rect(idx, new_q, new, curr_groups, curr_layers, scale, screen)
                            && dirty.add_checked(r, early_exit_area)
                        {
                            return FrameDirty::Full;
                        }
                    }
                }
                // 同时还要处理这一帧的层变化、裁剪变化、图集变化
                if root_layer_changed {
                    for (i, q) in new.quads.iter().enumerate() {
                        let idx = i as u32;
                        let old_q = map.get(&idx).unwrap_or(q);
                        if let Some(r) = quad_dirty_screen_rect(idx, old_q, old, &self.prev_groups, &self.prev_layers, scale, screen)
                            && dirty.add_checked(r, early_exit_area)
                        {
                            return FrameDirty::Full;
                        }
                        if let Some(r) = quad_dirty_screen_rect(idx, q, new, curr_groups, curr_layers, scale, screen)
                            && dirty.add_checked(r, early_exit_area)
                        {
                            return FrameDirty::Full;
                        }
                    }
                } else if any_layer_changed || any_clip_dirty {
                    for &idx in &new.non_root_quads {
                        let new_q = &new.quads[idx as usize];
                        let old_q = map.get(&idx).unwrap_or(new_q);
                        let touched = layer_is_dirty(layer_changed, old_q.layer)
                            || layer_is_dirty(layer_changed, new_q.layer)
                            || clip_is_dirty(&old_clip_dirty, old_q.clip)
                            || clip_is_dirty(&new_clip_dirty, new_q.clip);
                        if touched {
                            if let Some(r) = quad_dirty_screen_rect(idx, old_q, old, &self.prev_groups, &self.prev_layers, scale, screen)
                                && dirty.add_checked(r, early_exit_area)
                            {
                                return FrameDirty::Full;
                            }
                            if let Some(r) = quad_dirty_screen_rect(idx, new_q, new, curr_groups, curr_layers, scale, screen)
                                && dirty.add_checked(r, early_exit_area)
                            {
                                return FrameDirty::Full;
                            }
                        }
                    }
                }
                if !self.atlas.is_empty() {
                    scan_atlas_damage_patched(new, map, &self.prev_layers, curr_layers, &self.prev_groups, curr_groups, &self.atlas, scale, screen, &mut dirty);
                }
            }
            Pending::Full => {
                if old_len == new_len {
                    // 图元数一样：逐个按字节比，同时检查层、裁剪、渐变表、图集
                    for i in 0..new_len {
                        let old_q = &old.quads[i];
                        let new_q = &new.quads[i];
                        let changed = bytemuck::bytes_of(old_q) != bytemuck::bytes_of(new_q)
                            || layer_is_dirty(layer_changed, old_q.layer)
                            || clip_is_dirty(&old_clip_dirty, old_q.clip)
                            || clip_is_dirty(&new_clip_dirty, new_q.clip)
                            || (!gradients_same && quad_gradient_changed(old_q, &old.gradients, &new.gradients))
                            || (!self.atlas.is_empty() && quad_hits_atlas(new_q, &self.atlas));
                        if changed {
                            if let Some(r) = quad_dirty_screen_rect(i as u32, old_q, old, &self.prev_groups, &self.prev_layers, scale, screen)
                                && dirty.add_checked(r, early_exit_area)
                            {
                                return FrameDirty::Full;
                            }
                            if let Some(r) = quad_dirty_screen_rect(i as u32, new_q, new, curr_groups, curr_layers, scale, screen)
                                && dirty.add_checked(r, early_exit_area)
                            {
                                return FrameDirty::Full;
                            }
                        }
                    }
                } else {
                    // 图元数不一样：中间段新旧全部算变了
                    for i in prefix..old_tail {
                        if let Some(r) = quad_dirty_screen_rect(i as u32, &old.quads[i], old, &self.prev_groups, &self.prev_layers, scale, screen)
                            && dirty.add_checked(r, early_exit_area)
                        {
                            return FrameDirty::Full;
                        }
                    }
                    for i in prefix..new_tail {
                        if let Some(r) = quad_dirty_screen_rect(i as u32, &new.quads[i], new, curr_groups, curr_layers, scale, screen)
                            && dirty.add_checked(r, early_exit_area)
                        {
                            return FrameDirty::Full;
                        }
                    }
                    // 相同的前缀和后缀：仍要检查层、裁剪、渐变表、图集引用变化
                    let need_indirect = any_layer_changed || any_clip_dirty || !gradients_same || !self.atlas.is_empty();
                    if need_indirect {
                        for i in 0..prefix {
                            let q = &new.quads[i];
                            let changed = layer_is_dirty(layer_changed, q.layer)
                                || clip_is_dirty(&old_clip_dirty, q.clip)
                                || clip_is_dirty(&new_clip_dirty, q.clip)
                                || (!gradients_same && quad_gradient_changed(q, &old.gradients, &new.gradients))
                                || (!self.atlas.is_empty() && quad_hits_atlas(q, &self.atlas));
                            if changed {
                                if let Some(r) = quad_dirty_screen_rect(i as u32, &old.quads[i], old, &self.prev_groups, &self.prev_layers, scale, screen)
                                    && dirty.add_checked(r, early_exit_area)
                                {
                                    return FrameDirty::Full;
                                }
                                if let Some(r) = quad_dirty_screen_rect(i as u32, q, new, curr_groups, curr_layers, scale, screen)
                                    && dirty.add_checked(r, early_exit_area)
                                {
                                    return FrameDirty::Full;
                                }
                            }
                        }
                        for j in 0..suffix {
                            let oi = old_tail + j;
                            let ni = new_tail + j;
                            let q = &new.quads[ni];
                            let changed = layer_is_dirty(layer_changed, q.layer)
                                || clip_is_dirty(&old_clip_dirty, q.clip)
                                || clip_is_dirty(&new_clip_dirty, q.clip)
                                || (!gradients_same && quad_gradient_changed(q, &old.gradients, &new.gradients))
                                || (!self.atlas.is_empty() && quad_hits_atlas(q, &self.atlas));
                            if changed {
                                if let Some(r) = quad_dirty_screen_rect(oi as u32, &old.quads[oi], old, &self.prev_groups, &self.prev_layers, scale, screen)
                                    && dirty.add_checked(r, early_exit_area)
                                {
                                    return FrameDirty::Full;
                                }
                                if let Some(r) = quad_dirty_screen_rect(ni as u32, q, new, curr_groups, curr_layers, scale, screen)
                                    && dirty.add_checked(r, early_exit_area)
                                {
                                    return FrameDirty::Full;
                                }
                            }
                        }
                    }
                }
            }
            Pending::PatchOverflow | Pending::TooDirty => return FrameDirty::Full,
        }

        if matches!((dirty, early_exit_area), (FrameDirty::Rect(r), Some(limit)) if r.area() > limit) {
            return FrameDirty::Full;
        }
        dirty
    }

    /// 这一帧画完以后把状态提交成"上一帧"，供下一帧比较
    pub fn commit_frame(
        &mut self,
        layers: &[LayerTransform],
        groups: Vec<GroupSnapshot>,
        viewport: Viewport,
        time: Duration,
    ) {
        self.last_viewport = Some(viewport);
        if matches!(self.pending, Pending::Full) {
            let mut slot = self.drawn.take().unwrap_or_default();
            std::mem::swap(&mut slot, &mut self.incoming);
            self.drawn = Some(slot);
        }
        if let Pending::Patched(mut map) = std::mem::replace(&mut self.pending, Pending::None) {
            map.clear();
            self.patched_scratch = map;
        }
        self.prev_layers.clear();
        self.prev_layers.extend_from_slice(layers);
        self.prev_groups = groups;
        self.prev_time = time;
        self.atlas.clear();
        self.committed = self.drawn.is_some() && matches!(self.track_mode, TrackMode::Active);
    }
}

/// 单个图元的未裁剪加权逻辑像素面积（用于廉价上限估算）
#[inline]
pub(crate) fn quad_raw_weighted_area(q: &Quad) -> f64 {
    let [_, _, w, h] = q.rect;
    let (mut bw, mut bh) = (f64::from(w.abs()), f64::from(h.abs()));
    let outer_shadow = (q.kind == Quad::SHAPE || q.kind == Quad::SHADOW) && !q.shadow_color.is_transparent();
    if outer_shadow {
        let spread = if q.kind == Quad::SHADOW { f64::from(q.border_width.max(0.0)) } else { 0.0 };
        let extent = 1.5 * f64::from(q.shadow_blur.max(0.0)) + spread;
        bw += 2.0 * extent + f64::from(q.shadow_offset[0].abs());
        bh += 2.0 * extent + f64::from(q.shadow_offset[1].abs());
    }
    let [a, b, c, d] = q.transform;
    let scale2 = f64::from((a * d - b * c).abs()).clamp(0.0, 100.0);
    let area = bw * bh * scale2;
    area * quad_pixel_weight(q, outer_shadow)
}

/// 单个图元裁到逻辑窗口 `[0..vw, 0..vh]` 后的加权面积（快速近似，不做完整矩阵逆）
#[inline]
fn quad_clipped_weighted_area(q: &Quad, vw: f64, vh: f64) -> f64 {
    let outer_shadow = (q.kind == Quad::SHAPE || q.kind == Quad::SHADOW) && !q.shadow_color.is_transparent();
    // 非根层可能有任意变换（滚动、缩放、平移）：不做简单轴对齐裁剪，沿用未裁剪面积夹到一屏以内
    if q.layer != 0 {
        let area = quad_raw_weighted_area(q);
        return area.min(vw * vh * 2.0);
    }
    let [x, y, w, h] = q.rect;
    let (cx, cy) = (f64::from(x) + f64::from(w) * 0.5, f64::from(y) + f64::from(h) * 0.5);
    let (mut hx, mut hy) = (f64::from(w.abs()) * 0.5, f64::from(h.abs()) * 0.5);
    let (mut ox, mut oy) = (0.0, 0.0);
    if outer_shadow {
        let spread = if q.kind == Quad::SHADOW { f64::from(q.border_width.max(0.0)) } else { 0.0 };
        let extent = 1.5 * f64::from(q.shadow_blur.max(0.0)) + spread;
        let dx = f64::from(q.shadow_offset[0]);
        let dy = f64::from(q.shadow_offset[1]);
        let lo_x = (-hx).min(-hx + dx - extent);
        let hi_x = hx.max(hx + dx + extent);
        let lo_y = (-hy).min(-hy + dy - extent);
        let hi_y = hy.max(hy + dy + extent);
        ox = (lo_x + hi_x) * 0.5;
        oy = (lo_y + hi_y) * 0.5;
        hx = (hi_x - lo_x) * 0.5;
        hy = (hi_y - lo_y) * 0.5;
    }
    let [a, b, c, d] = q.transform.map(f64::from);
    let rx = (a * hx).abs() + (c * hy).abs();
    let ry = (b * hx).abs() + (d * hy).abs();
    let mx = cx + a * ox + c * oy;
    let my = cy + b * ox + d * oy;
    let x0 = (mx - rx).clamp(0.0, vw);
    let y0 = (my - ry).clamp(0.0, vh);
    let x1 = (mx + rx).clamp(0.0, vw);
    let y1 = (my + ry).clamp(0.0, vh);
    let area = (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
    area * quad_pixel_weight(q, outer_shadow)
}

#[inline]
fn quad_pixel_weight(q: &Quad, outer_shadow: bool) -> f64 {
    if outer_shadow || q.kind == Quad::INSET_SHADOW {
        1.6
    } else if q.kind == Quad::CUSTOM {
        2.0
    } else if q.gradient != 0 || q.border_gradient() != 0 {
        1.2
    } else {
        0.75
    }
}

/// 高斯模糊（`Encoder::blur`）在物理像素上的最大扩散半径（含降采样网格对齐余量）
pub(crate) fn blur_support_px(blur_logical: f32, scale: f32) -> i32 {
    let sigma = blur_logical * scale;
    if !(sigma.is_finite() && sigma > 0.0) {
        return 0;
    }
    let mut levels = 0u32;
    let mut level_sigma = sigma;
    while level_sigma > 3.0 && levels < 6 {
        level_sigma *= 0.5;
        levels += 1;
    }
    let step = 1i32 << levels;
    let radius = (level_sigma * 3.0).ceil() as i32;
    radius.saturating_mul(step).saturating_add(step.saturating_mul(4)).saturating_add(4)
}

/// 单个图元在屏幕上的未裁剪外接物理像素矩形（忠实对应 `quad.wgsl` 的 `vs_main`，含阴影、扩展、抗锯齿外扩、旋转与透视）。
/// 坐标异常或透视有角落在视点后面时保守地返回整个 `screen`
pub(crate) fn quad_unclipped_px_rect(quad: &Quad, layer: &LayerTransform, scale: f32, screen: PxRect) -> Option<PxRect> {
    let [x, y, w, h] = quad.rect;
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && scale.is_finite() && scale > 0.0) {
        return Some(screen);
    }
    if !(quad.transform.iter().all(|v| v.is_finite())
        && layer.linear.iter().all(|v| v.is_finite())
        && layer.offset.iter().all(|v| v.is_finite())
        && layer.projective[..3].iter().all(|v| v.is_finite()))
    {
        return Some(screen);
    }
    let half = [w * 0.5, h * 0.5];
    let [mut lo_x, mut lo_y, mut hi_x, mut hi_y] = [-half[0], -half[1], half[0], half[1]];
    let outer = quad.kind == Quad::SHAPE || quad.kind == Quad::SHADOW;
    if outer && !quad.shadow_color.is_transparent() {
        let spread = if quad.kind == Quad::SHADOW { quad.border_width.max(0.0) } else { 0.0 };
        let blur = quad.shadow_blur.max(0.0);
        if !(spread.is_finite() && blur.is_finite() && quad.shadow_offset[0].is_finite() && quad.shadow_offset[1].is_finite()) {
            return Some(screen);
        }
        let extent = 1.5 * blur + spread;
        lo_x = lo_x.min(-half[0] + quad.shadow_offset[0] - extent);
        lo_y = lo_y.min(-half[1] + quad.shadow_offset[1] - extent);
        hi_x = hi_x.max(half[0] + quad.shadow_offset[0] + extent);
        hi_y = hi_y.max(half[1] + quad.shadow_offset[1] + extent);
    }
    let expand = matches!(
        quad.kind,
        Quad::SHAPE | Quad::BACKDROP | Quad::CUSTOM | Quad::IMAGE | Quad::IMAGE_TEXTURE | Quad::SHADOW | Quad::INSET_SHADOW
    );

    let [la, lb, lc, ld] = layer.linear;
    let [tx, ty] = layer.offset;
    let [ta, tb, tc, td] = quad.transform;
    let ma = la * ta + lc * tb;
    let mb = lb * ta + ld * tb;
    let mc = la * tc + lc * td;
    let md = lb * tc + ld * td;
    let center_layer = [x + half[0], y + half[1]];

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    if layer.is_projective() {
        let [gx, gy, gz, _] = layer.projective;
        for (cx_bit, cy_bit) in [(0u32, 0u32), (1, 0), (0, 1), (1, 1)] {
            let qx = if cx_bit == 0 { lo_x } else { hi_x };
            let qy = if cy_bit == 0 { lo_y } else { hi_y };
            let p_q = [center_layer[0] + ta * qx + tc * qy, center_layer[1] + tb * qx + td * qy];
            let w_q = gx * p_q[0] + gy * p_q[1] + gz;
            if !w_q.is_finite() || w_q <= 1e-4 {
                return Some(screen);
            }
            let (lx, ly) = if expand {
                let stretch = mat2_mul(projected_stretch(layer, p_q), quad.transform);
                let ms = min_stretch(stretch);
                let step = 1.5 / (ms * scale).max(0.02);
                let sx = if cx_bit == 0 { -1.0 } else { 1.0 };
                let sy = if cy_bit == 0 { -1.0 } else { 1.0 };
                (qx + sx * step, qy + sy * step)
            } else {
                (qx, qy)
            };
            let p = [center_layer[0] + ta * lx + tc * ly, center_layer[1] + tb * lx + td * ly];
            let pw = gx * p[0] + gy * p[1] + gz;
            if !pw.is_finite() || pw <= 1e-4 {
                return Some(screen);
            }
            let sx = (la * p[0] + lc * p[1] + tx) / pw * scale;
            let sy = (lb * p[0] + ld * p[1] + ty) / pw * scale;
            if !(sx.is_finite() && sy.is_finite()) {
                return Some(screen);
            }
            min_x = min_x.min(sx);
            min_y = min_y.min(sy);
            max_x = max_x.max(sx);
            max_y = max_y.max(sy);
        }
    } else {
        if expand {
            let det = (ma * md - mb * mc).abs();
            let pixel_scale = det.sqrt() * scale;
            let margin = 1.5 / pixel_scale.max(1e-3);
            lo_x -= margin;
            lo_y -= margin;
            hi_x += margin;
            hi_y += margin;
        }
        let cx = la * center_layer[0] + lc * center_layer[1] + tx;
        let cy = lb * center_layer[0] + ld * center_layer[1] + ty;
        for (lx, ly) in [(lo_x, lo_y), (hi_x, lo_y), (lo_x, hi_y), (hi_x, hi_y)] {
            let sx = (cx + ma * lx + mc * ly) * scale;
            let sy = (cy + mb * lx + md * ly) * scale;
            if !(sx.is_finite() && sy.is_finite()) {
                return Some(screen);
            }
            min_x = min_x.min(sx);
            min_y = min_y.min(sy);
            max_x = max_x.max(sx);
            max_y = max_y.max(sy);
        }
    }

    if !(min_x < max_x && min_y < max_y) {
        return None;
    }
    // 光栅化边界与 2×2 导数块留 2 物理像素安全余量
    let x0 = (min_x.floor() - 2.0).clamp(-COORD_LIMIT, COORD_LIMIT) as i32;
    let y0 = (min_y.floor() - 2.0).clamp(-COORD_LIMIT, COORD_LIMIT) as i32;
    let x1 = (max_x.ceil() + 2.0).clamp(-COORD_LIMIT, COORD_LIMIT) as i32;
    let y1 = (max_y.ceil() + 2.0).clamp(-COORD_LIMIT, COORD_LIMIT) as i32;
    (x1 > x0 && y1 > y0).then(|| PxRect { x: x0, y: y0, w: (x1 - x0) as u32, h: (y1 - y0) as u32 })
}

/// 图元变化时在屏幕上实际可能影响的区域：沿裁剪链、嵌套离屏分组（含模糊外扩）向上传播，最后裁到 `screen`
fn quad_dirty_screen_rect(
    quad_idx: u32,
    quad: &Quad,
    list: &SavedList,
    groups: &[GroupSnapshot],
    layers: &[LayerTransform],
    scale: f32,
    screen: PxRect,
) -> Option<PxRect> {
    let layer = layers.get(quad.layer as usize).copied().unwrap_or(LayerTransform::IDENTITY);
    let mut rect = quad_unclipped_px_rect(quad, &layer, scale, screen)?;
    if groups.is_empty() {
        rect = apply_clip_chain(rect, quad.clip, 0, &list.clips, layers, scale)?;
        return rect.intersect(screen);
    }
    let mut cur_clip = quad.clip;
    // 分组按前序排列，倒着遍历正好是从最内层包含它的分组到最外层
    for snap in groups.iter().rev() {
        if !(snap.quads.start <= quad_idx && quad_idx < snap.quads.end) {
            continue;
        }
        if !snap.went_offscreen {
            continue;
        }
        let group_rect = snap.rect?;
        rect = apply_clip_chain(rect, cur_clip, snap.clip, &list.clips, layers, scale)?;
        let in_mask = snap.mask.as_ref().is_some_and(|m| m.quads.start <= quad_idx && quad_idx < m.quads.end);
        if !in_mask && snap.blur > 0.0 {
            rect = rect.expand(blur_support_px(snap.blur, scale));
        }
        rect = rect.intersect(group_rect)?;
        // 缓存命中的旧帧若有非单位 warp，直接取整个分组在屏幕上的实际合成范围，保证保守覆盖
        if snap.warped {
            rect = snap.screen_rect?;
        }
        cur_clip = snap.clip;
    }
    rect = apply_clip_chain(rect, cur_clip, 0, &list.clips, layers, scale)?;
    rect.intersect(screen)
}

/// 沿裁剪链从 `first` 走到 `stop`（不含 `stop`）逐层求交。退化或透视越界时保守跳过该层裁剪（不收窄）
fn apply_clip_chain(
    mut rect: PxRect,
    first: u32,
    stop: u32,
    clips: &[Clip],
    layers: &[LayerTransform],
    scale: f32,
) -> Option<PxRect> {
    let mut index = first;
    for _ in 0..16 {
        if index == 0 || index == stop {
            break;
        }
        let Some(clip) = clips.get(index as usize - 1) else { break };
        if let Some(bound) = clip_px_rect(clip, layers, scale) {
            rect = rect.intersect(bound)?;
        }
        if clip.parent >= index {
            break;
        }
        index = clip.parent;
    }
    Some(rect)
}

/// 单个 `Clip` 在屏幕上的保守物理像素外接矩形；退化或有角落在视点后面时返回 `None`（调用方保守不裁剪）
fn clip_px_rect(clip: &Clip, layers: &[LayerTransform], scale: f32) -> Option<PxRect> {
    let [a, b, c, d] = clip.inverse_linear;
    let det = a * d - b * c;
    if !det.is_finite() || det.abs() < 1e-9 {
        return None;
    }
    let layer = layers.get((clip.layer & !Clip::PROJECTIVE) as usize).copied().unwrap_or(LayerTransform::IDENTITY);
    let [cx, cy] = clip.center;
    let [hx, hy] = clip.half_size;
    let [ox, oy] = clip.inverse_offset;
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (ex, ey) in [(cx - hx, cy - hy), (cx + hx, cy - hy), (cx - hx, cy + hy), (cx + hx, cy + hy)] {
        let dx = ex - ox;
        let dy = ey - oy;
        let lx = (d * dx - c * dy) / det;
        let ly = (-b * dx + a * dy) / det;
        let [sx, sy] = layer.project([lx, ly])?;
        if !(sx.is_finite() && sy.is_finite()) {
            return None;
        }
        min_x = min_x.min(sx * scale);
        min_y = min_y.min(sy * scale);
        max_x = max_x.max(sx * scale);
        max_y = max_y.max(sy * scale);
    }
    if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()) {
        return None;
    }
    let x0 = (min_x.floor() - 2.0).clamp(-COORD_LIMIT, COORD_LIMIT) as i32;
    let y0 = (min_y.floor() - 2.0).clamp(-COORD_LIMIT, COORD_LIMIT) as i32;
    let x1 = (max_x.ceil() + 2.0).clamp(-COORD_LIMIT, COORD_LIMIT) as i32;
    let y1 = (max_y.ceil() + 2.0).clamp(-COORD_LIMIT, COORD_LIMIT) as i32;
    // 空裁剪（宽高 <= 0）返回 0×0 矩形（使相交结果为 None）
    let w = (x1 - x0).max(0) as u32;
    let h = (y1 - y0).max(0) as u32;
    Some(PxRect { x: x0, y: y0, w, h })
}

/// 投影层在点 `p` 处的雅可比矩阵（与 `quad.wgsl` 的 `projected_stretch` 一致），列主序 `[a, b, c, d]`
fn projected_stretch(layer: &LayerTransform, p: [f32; 2]) -> [f32; 4] {
    let [la, lb, lc, ld] = layer.linear;
    let [gx, gy, gz, _] = layer.projective;
    let w = (gx * p[0] + gy * p[1] + gz).max(1e-4);
    let sx = (la * p[0] + lc * p[1] + layer.offset[0]) / w;
    let sy = (lb * p[0] + ld * p[1] + layer.offset[1]) / w;
    [(la - sx * gx) / w, (lb - sy * gx) / w, (lc - sx * gy) / w, (ld - sy * gy) / w]
}

fn mat2_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0] * b[0] + a[2] * b[1], a[1] * b[0] + a[3] * b[1], a[0] * b[2] + a[2] * b[3], a[1] * b[2] + a[3] * b[3]]
}

/// 2×2 矩阵的较小奇异值（与 `quad.wgsl` 的 `min_stretch` 一致）
fn min_stretch(m: [f32; 4]) -> f32 {
    let a = m[0] * m[0] + m[1] * m[1];
    let c = m[2] * m[2] + m[3] * m[3];
    let b = m[0] * m[2] + m[1] * m[3];
    let half = 0.5 * (a - c);
    (0.5 * (a + c) - (half * half + b * b).sqrt()).max(0.0).sqrt()
}

/// 算出裁剪表里哪些下标脏了（下标 0 是"不裁剪"，永远为 `false`）
fn compute_clip_dirty(clips: &[Clip], other: Option<&[Clip]>, layer_changed: &[bool]) -> Vec<bool> {
    let mut dirty = vec![false; clips.len() + 1];
    for (i, clip) in clips.iter().enumerate() {
        let idx = i + 1;
        let table_diff = other.is_some_and(|o| o.get(i).is_none_or(|oc| bytemuck::bytes_of(oc) != bytemuck::bytes_of(clip)));
        let layer_diff = layer_is_dirty(layer_changed, clip.layer & !Clip::PROJECTIVE);
        let parent_diff = if clip.parent < idx as u32 { dirty[clip.parent as usize] } else { true };
        dirty[idx] = table_diff || layer_diff || parent_diff;
    }
    dirty
}

#[inline]
fn layer_is_dirty(layer_changed: &[bool], layer: u32) -> bool {
    layer_changed.get(layer as usize).copied().unwrap_or(false)
}

#[inline]
fn clip_is_dirty(clip_dirty: &[bool], clip: u32) -> bool {
    clip != 0 && clip_dirty.get(clip as usize).copied().unwrap_or(true)
}

/// 比较新旧图元数组的相同开头和结尾长度（按字节比）
fn common_prefix_suffix(a: &[Quad], b: &[Quad]) -> (usize, usize) {
    let min_len = a.len().min(b.len());
    let mut prefix = 0;
    while prefix < min_len && bytemuck::bytes_of(&a[prefix]) == bytemuck::bytes_of(&b[prefix]) {
        prefix += 1;
    }
    let max_suffix = min_len - prefix;
    let mut suffix = 0;
    while suffix < max_suffix && bytemuck::bytes_of(&a[a.len() - 1 - suffix]) == bytemuck::bytes_of(&b[b.len() - 1 - suffix]) {
        suffix += 1;
    }
    (prefix, suffix)
}

/// 检查图元引用的渐变 / 滤镜 / 渐变边框在两份渐变表里的内容是否变了
fn quad_gradient_changed(q: &Quad, old_g: &[[f32; 4]], new_g: &[[f32; 4]]) -> bool {
    let is_matrix = matches!(q.kind, Quad::COLOR_GLYPH | Quad::IMAGE | Quad::IMAGE_TEXTURE);
    if q.gradient != 0 && gradient_entry_changed(old_g, new_g, q.gradient, is_matrix) {
        return true;
    }
    let border = q.border_gradient();
    border != 0 && gradient_entry_changed(old_g, new_g, border, false)
}

fn gradient_entry_changed(old_g: &[[f32; 4]], new_g: &[[f32; 4]], index: u32, is_matrix: bool) -> bool {
    let start = index as usize;
    let entry_len = |table: &[[f32; 4]]| -> Option<usize> {
        if is_matrix {
            (start + 5 <= table.len()).then_some(5)
        } else {
            let count = table.get(start + 1)?[3] as usize;
            let len = 2 + count.div_ceil(4) + count;
            (start + len <= table.len()).then_some(len)
        }
    };
    let (Some(ol), Some(nl)) = (entry_len(old_g), entry_len(new_g)) else {
        return true;
    };
    if ol != nl {
        return true;
    }
    bytemuck::cast_slice::<[f32; 4], u8>(&old_g[start..start + ol]) != bytemuck::cast_slice::<[f32; 4], u8>(&new_g[start..start + nl])
}

/// 比较新旧分组快照，把任何参数、位置、范围、裁剪、近似状态有变化的分组都标脏
fn diff_groups(
    old: &[GroupSnapshot],
    new: &[GroupSnapshot],
    old_clip_dirty: &[bool],
    new_clip_dirty: &[bool],
    old_tail: u32,
    quad_delta: isize,
    dirty: &mut FrameDirty,
) {
    let add = |snap: &GroupSnapshot, dirty: &mut FrameDirty| {
        if let Some(r) = snap.screen_rect {
            dirty.add(r);
        }
    };
    if old.len() != new.len() {
        for g in old {
            add(g, dirty);
        }
        for g in new {
            add(g, dirty);
        }
        return;
    }
    for (a, b) in old.iter().zip(new) {
        let same_quads = if quad_delta == 0 || a.quads.end <= old_tail {
            a.quads == b.quads
        } else if a.quads.start >= old_tail {
            (a.quads.start as isize + quad_delta) == b.quads.start as isize
                && (a.quads.end as isize + quad_delta) == b.quads.end as isize
        } else {
            false
        };
        let same_mask = match (&a.mask, &b.mask) {
            (None, None) => true,
            (Some(ma), Some(mb)) => {
                let mq = if quad_delta == 0 || ma.quads.end <= old_tail {
                    ma.quads == mb.quads
                } else if ma.quads.start >= old_tail {
                    (ma.quads.start as isize + quad_delta) == mb.quads.start as isize
                        && (ma.quads.end as isize + quad_delta) == mb.quads.end as isize
                } else {
                    false
                };
                mq && ma.first_layer == mb.first_layer && ma.luminance == mb.luminance
            }
            _ => false,
        };
        let same_filter = match (a.filter, b.filter) {
            (None, None) => true,
            (Some(fa), Some(fb)) => bytemuck::bytes_of(&fa) == bytemuck::bytes_of(&fb),
            _ => false,
        };
        let unchanged = same_quads
            && same_mask
            && same_filter
            && a.layers == b.layers
            && a.blur.to_bits() == b.blur.to_bits()
            && a.blend == b.blend
            && a.offscreen_flag == b.offscreen_flag
            && a.clip == b.clip
            && !clip_is_dirty(old_clip_dirty, a.clip)
            && !clip_is_dirty(new_clip_dirty, b.clip)
            && a.group_opacity.to_bits() == b.group_opacity.to_bits()
            && a.went_offscreen == b.went_offscreen
            && a.rect == b.rect
            && a.screen_rect == b.screen_rect
            && !a.approximate
            && !b.approximate;
        if !unchanged {
            add(a, dirty);
            add(b, dirty);
        }
    }
}

/// 比较特效图元（背景模糊、自定义着色器、大图 / 外部纹理）及其随时间或纹理内容的变化
#[allow(clippy::too_many_arguments)]
fn diff_effects(
    old: &SavedList,
    new: &SavedList,
    old_layers: &[LayerTransform],
    new_layers: &[LayerTransform],
    old_groups: &[GroupSnapshot],
    new_groups: &[GroupSnapshot],
    is_full_new: bool,
    old_tail: u32,
    new_tail: u32,
    time_changed: bool,
    atlas: &AtlasDamage,
    scale: f32,
    screen: PxRect,
    dirty: &mut FrameDirty,
) {
    let mark_old = |q_idx: u32, dirty: &mut FrameDirty| {
        if let Some(q) = old.quads.get(q_idx as usize)
            && let Some(r) = quad_dirty_screen_rect(q_idx, q, old, old_groups, old_layers, scale, screen)
        {
            dirty.add(r);
        }
    };
    let mark_new = |q_idx: u32, dirty: &mut FrameDirty| {
        if let Some(q) = new.quads.get(q_idx as usize)
            && let Some(r) = quad_dirty_screen_rect(q_idx, q, new, new_groups, new_layers, scale, screen)
        {
            dirty.add(r);
        }
    };

    // 随时间变化的自定义着色器，以及内容变了的单独大图 / 外部纹理
    let shaders_tick = time_changed || new.animated || old.animated;
    for e in &new.quad_effects {
        match *e {
            QuadEffect::Shader { quad, .. } if shaders_tick => mark_new(quad, dirty),
            QuadEffect::Image { quad, texture } if atlas.textures.contains(&texture) => mark_new(quad, dirty),
            _ => {}
        }
    }
    for e in &old.quad_effects {
        match *e {
            QuadEffect::Shader { quad, .. } if shaders_tick => mark_old(quad, dirty),
            QuadEffect::Image { quad, texture } if atlas.textures.contains(&texture) => mark_old(quad, dirty),
            _ => {}
        }
    }
    if is_full_new {
        let same_effects = old.quad_effects.len() == new.quad_effects.len()
            && old.quad_effects.iter().zip(&new.quad_effects).all(|(a, b)| effect_matches(a, b, old, new, old_tail, new_tail));
        if !same_effects {
            // 逐个比较：不同步时把两边的特效图元按各自表标脏（未变的后缀特效仍可跳过）
            for oe in &old.quad_effects {
                let matched = new.quad_effects.iter().any(|ne| effect_matches(oe, ne, old, new, old_tail, new_tail));
                if !matched {
                    mark_old(oe.quad(), dirty);
                }
            }
            for ne in &new.quad_effects {
                let matched = old.quad_effects.iter().any(|oe| effect_matches(oe, ne, old, new, old_tail, new_tail));
                if !matched {
                    mark_new(ne.quad(), dirty);
                }
            }
        }
    }
}

fn effect_matches(a: &QuadEffect, b: &QuadEffect, old: &SavedList, new: &SavedList, old_tail: u32, new_tail: u32) -> bool {
    let same_quad = |qa: u32, qb: u32| -> bool {
        if old.quads.len() == new.quads.len() || (qa < old_tail && qb < new_tail) {
            qa == qb
        } else if qa >= old_tail && qb >= new_tail {
            qa - old_tail == qb - new_tail
        } else {
            false
        }
    };
    match (a, b) {
        (
            &QuadEffect::Backdrop { quad: qa, blur: ba, saturation: sa },
            &QuadEffect::Backdrop { quad: qb, blur: bb, saturation: sb },
        ) => same_quad(qa, qb) && ba.to_bits() == bb.to_bits() && sa.to_bits() == sb.to_bits(),
        (&QuadEffect::Shader { quad: qa, shader: sa }, &QuadEffect::Shader { quad: qb, shader: sb }) => {
            same_quad(qa, qb) && old.shaders.get(sa as usize) == new.shaders.get(sb as usize)
        }
        (&QuadEffect::Image { quad: qa, texture: ta }, &QuadEffect::Image { quad: qb, texture: tb }) => same_quad(qa, qb) && ta == tb,
        _ => false,
    }
}

#[inline]
fn same_viewport(a: Viewport, b: Viewport) -> bool {
    a.width == b.width && a.height == b.height && a.scale_factor.to_bits() == b.scale_factor.to_bits()
}

/// 图元是否采样了被图集更新碰到的区域
fn quad_hits_atlas(q: &Quad, atlas: &AtlasDamage) -> bool {
    let uv_overlaps = |a: [f32; 4], list: &[[f32; 4]]| {
        let ax0 = a[0].min(a[2]);
        let ay0 = a[1].min(a[3]);
        let ax1 = a[0].max(a[2]);
        let ay1 = a[1].max(a[3]);
        list.iter().any(|b| ax0 < b[2] && b[0] < ax1 && ay0 < b[3] && b[1] < ay1)
    };
    match q.kind {
        Quad::MASK_GLYPH => atlas.mask_reset || (!atlas.mask_uvs.is_empty() && uv_overlaps(q.uv, &atlas.mask_uvs)),
        Quad::COLOR_GLYPH => atlas.color_reset || (!atlas.color_uvs.is_empty() && uv_overlaps(q.uv, &atlas.color_uvs)),
        Quad::PATH => atlas.path_reset || (!atlas.path_uvs.is_empty() && uv_overlaps(q.uv, &atlas.path_uvs)),
        Quad::IMAGE => {
            atlas.image_atlas_reset
                || (!atlas.image_uvs.is_empty()
                    && (uv_overlaps([q.shadow_offset[0], q.shadow_offset[1], q.shadow_blur, q.border_width], &atlas.image_uvs)
                        || uv_overlaps(q.uv, &atlas.image_uvs)))
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_atlas_damage(
    list: &SavedList,
    old_layers: &[LayerTransform],
    new_layers: &[LayerTransform],
    old_groups: &[GroupSnapshot],
    new_groups: &[GroupSnapshot],
    atlas: &AtlasDamage,
    scale: f32,
    screen: PxRect,
    dirty: &mut FrameDirty,
) {
    if !atlas.mask_reset
        && !atlas.color_reset
        && !atlas.path_reset
        && !atlas.image_atlas_reset
        && atlas.mask_uvs.is_empty()
        && atlas.color_uvs.is_empty()
        && atlas.path_uvs.is_empty()
        && atlas.image_uvs.is_empty()
    {
        return;
    }
    for (i, q) in list.quads.iter().enumerate() {
        if quad_hits_atlas(q, atlas) {
            if let Some(r) = quad_dirty_screen_rect(i as u32, q, list, old_groups, old_layers, scale, screen) {
                dirty.add(r);
            }
            if let Some(r) = quad_dirty_screen_rect(i as u32, q, list, new_groups, new_layers, scale, screen) {
                dirty.add(r);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_atlas_damage_patched(
    list: &SavedList,
    patched_old: &HashMap<u32, Quad>,
    old_layers: &[LayerTransform],
    new_layers: &[LayerTransform],
    old_groups: &[GroupSnapshot],
    new_groups: &[GroupSnapshot],
    atlas: &AtlasDamage,
    scale: f32,
    screen: PxRect,
    dirty: &mut FrameDirty,
) {
    if !atlas.mask_reset
        && !atlas.color_reset
        && !atlas.path_reset
        && !atlas.image_atlas_reset
        && atlas.mask_uvs.is_empty()
        && atlas.color_uvs.is_empty()
        && atlas.path_uvs.is_empty()
        && atlas.image_uvs.is_empty()
    {
        return;
    }
    for (i, new_q) in list.quads.iter().enumerate() {
        let idx = i as u32;
        let old_q = patched_old.get(&idx).unwrap_or(new_q);
        if quad_hits_atlas(old_q, atlas) || quad_hits_atlas(new_q, atlas) {
            if let Some(r) = quad_dirty_screen_rect(idx, old_q, list, old_groups, old_layers, scale, screen) {
                dirty.add(r);
            }
            if let Some(r) = quad_dirty_screen_rect(idx, new_q, list, new_groups, new_layers, scale, screen) {
                dirty.add(r);
            }
        }
    }
}
