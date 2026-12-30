//! 规划一帧：只看显示列表的元数据、此刻的层变换和分组缓存的状态，决定这一帧怎么画。
//!
//! - 哪些分组画进离屏纹理（多大、在屏幕上哪里），哪些直接用缓存的纹理、只重画内容或遮罩、整个重画；
//! - 每个目标（离屏分组的内容和遮罩、根）按什么顺序画哪几段图元，在哪里合成离屏分组、在哪里画特效图元；
//! - 哪些步骤要断开渲染通道（读后面已经画好的内容），根要不要先画进中间纹理；
//! - 每段用哪种管线变体（着色器特性）：按绘制区间选，只有用到特性的那几段图元走带特性的管线，
//!   中间夹着的普通图元太少时并进去（少换一次管线、少一次绘制）。
//!
//! [`plan`] 是纯函数，不碰 GPU，能直接单元测试；编码器（`encoder.rs`）照着 [`RenderPlan`] 写命令。
//! 换显示列表时先把列表整理成 [`ListInfo`]（分组的父子关系、内容签名、着色器特性的区间等，也是纯数据），每帧规划只读它。

use std::ops::Range;
use std::sync::Arc;

use scene::{FeatureRange, ShaderFeatures};

use crate::cache::{CacheState, Decision, PxRect, Signature};
use crate::dirty::{FrameDirty, GroupSnapshot, MIN_FULL_COST, blur_support_px, quad_unclipped_px_rect};
use crate::pass::{QuadEffectPass, PassFeatures, PassSet, quad_effect_pass};
use crate::{BlendMode, DisplayList, FilterChange, Group, GroupChange, LayerTransform, Quad, QuadEffect};

/// 局部重画的策略模式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PartialMode {
    /// 关闭（离屏截图、测试默认）
    #[default]
    Off,
    /// 自动按代价与滞回切换（窗口默认）
    Auto,
    /// 强制总是启用（对照测试用，跳过代价门槛与热身帧数）
    Force,
}

/// 一帧的局部重画计划
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PartialPlan {
    /// 整窗重画（不使用也不拍底图）
    #[default]
    Full,
    /// 拍一张新底图：把完整画面画进底图纹理，再整张贴到目标
    Capture,
    /// 局部重画：根通道先整张贴底图，再只在 `active` 里清屏并重画（`None` 表示画面没变，只贴底图）
    Redraw { active: Option<PxRect> },
}

/// 连续这么多个划算的小变化帧以后才拍底图（过滤静止页、一两帧偶发变化）
pub(crate) const WARMUP_FRAMES: u32 = 4;
/// 进入局部重画（拍底图）的代价上限：贴底图 + 活动区不超过整窗的六成
pub(crate) const ENTER_RATIO: f64 = 0.60;
/// 维持局部重画的代价上限（滞回，避免在临界点来回切）
pub(crate) const EXIT_RATIO: f64 = 0.75;
/// 拍底图时单帧变化占窗口面积的上限
pub(crate) const ENTER_MAX_AREA: f64 = 0.40;
/// 局部重画时活动区占窗口面积的上限
pub(crate) const ACTIVE_MAX_AREA: f64 = 0.50;
/// 拍完底图后至少过这么多帧才允许因活动区变大重新拍底图，防止抖动
pub(crate) const RESNAPSHOT_COOLDOWN: u32 = 4;

/// 局部重画的状态机（滞回、热身、重新拍底图），纯数据，可在规划单元测试里直接驱动
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PartialPolicy {
    /// 当前走整窗重画，`streak` 是连续满足"变化小且划算"的帧数
    Full { streak: u32 },
    /// 已经拍好底图：`active` 是自拍底图以来累积的活动区，`since_capture` 是拍底图之后画了多少帧
    Active { active: Option<PxRect>, since_capture: u32 },
}

impl Default for PartialPolicy {
    fn default() -> Self {
        Self::Full { streak: 0 }
    }
}

impl PartialPolicy {
    /// 回到整窗状态（底图作废、关掉开关时调用）
    pub fn reset(&mut self) {
        *self = Self::Full { streak: 0 };
    }

    /// 当前整窗状态下的连续划算帧数（已拍底图时返回 0）
    pub fn streak(&self) -> u32 {
        match *self {
            Self::Full { streak } => streak,
            Self::Active { .. } => 0,
        }
    }

    /// 决定这一帧走整窗、拍新底图还是局部重画。
    /// `has_base`：渲染器此刻手头有没有和当前窗口参数一致的有效底图；
    /// `expand`：按背景模糊和混合模式把活动区扩到不动点；
    /// `costs`：给定活动区，返回 `(整窗估算代价, 贴底图 + 该活动区估算代价)`
    #[allow(clippy::too_many_arguments)]
    pub fn decide(
        &mut self,
        mode: PartialMode,
        eligible: bool,
        has_base: bool,
        frame_dirty: FrameDirty,
        screen_area: f64,
        expand: impl Fn(Option<PxRect>) -> Option<PxRect>,
        costs: impl Fn(Option<PxRect>) -> (f64, f64),
    ) -> PartialPlan {
        if mode == PartialMode::Off || !eligible || screen_area <= 0.0 {
            self.reset();
            return PartialPlan::Full;
        }
        if !has_base {
            let streak = match *self {
                Self::Full { streak } => streak,
                Self::Active { .. } => 0,
            };
            if mode == PartialMode::Force {
                *self = Self::Active { active: None, since_capture: 0 };
                return PartialPlan::Capture;
            }
            let (FrameDirty::Rect(_) | FrameDirty::Clean) = frame_dirty else {
                *self = Self::Full { streak: 0 };
                return PartialPlan::Full;
            };
            let delta = match frame_dirty {
                FrameDirty::Rect(r) => Some(r),
                _ => None,
            };
            let expanded = expand(delta);
            let area_ratio = expanded.map_or(0.0, |r| r.area() as f64 / screen_area);
            let (full_cost, partial_cost) = costs(expanded);
            if area_ratio <= ENTER_MAX_AREA && full_cost >= MIN_FULL_COST && partial_cost <= ENTER_RATIO * full_cost {
                let next = streak + 1;
                if next >= WARMUP_FRAMES {
                    *self = Self::Active { active: None, since_capture: 0 };
                    return PartialPlan::Capture;
                }
                *self = Self::Full { streak: next };
            } else {
                *self = Self::Full { streak: 0 };
            }
            return PartialPlan::Full;
        }

        // 手头有有效底图
        let (prev_active, since_capture) = match *self {
            Self::Active { active, since_capture } => (active, since_capture),
            Self::Full { .. } => (None, 0),
        };
        if frame_dirty == FrameDirty::Full {
            if mode == PartialMode::Force {
                *self = Self::Active { active: None, since_capture: 0 };
                return PartialPlan::Capture;
            }
            self.reset();
            return PartialPlan::Full;
        }
        let delta = match frame_dirty {
            FrameDirty::Rect(r) => Some(r),
            _ => None,
        };
        let candidate = match (prev_active, delta) {
            (Some(a), Some(b)) => Some(a.union(b)),
            (a, b) => a.or(b),
        };
        let expanded = expand(candidate);
        let area_ratio = expanded.map_or(0.0, |r| r.area() as f64 / screen_area);

        if mode == PartialMode::Force {
            // 强制模式下活动区滚得过大且已跑了几帧时也测重新拍底图
            if area_ratio > 0.65 && since_capture >= 2 {
                *self = Self::Active { active: None, since_capture: 0 };
                return PartialPlan::Capture;
            }
            *self = Self::Active { active: expanded, since_capture: since_capture.saturating_add(1) };
            return PartialPlan::Redraw { active: expanded };
        }

        let (full_cost, partial_cost) = costs(expanded);
        // 滞回：离开门槛比进入门槛宽松（0.75 vs 0.60，面积 0.50 vs 0.40，整窗下限留 15% 缓冲）
        let still_good = area_ratio <= ACTIVE_MAX_AREA
            && full_cost >= MIN_FULL_COST * 0.85
            && partial_cost <= EXIT_RATIO * full_cost;
        if still_good {
            *self = Self::Active { active: expanded, since_capture: since_capture.saturating_add(1) };
            return PartialPlan::Redraw { active: expanded };
        }

        // 活动区太大或不划算：如果这一帧自己的变化仍小且划算（且离上次拍底图已过冷却），重新拍一张底图
        if since_capture >= RESNAPSHOT_COOLDOWN {
            let fresh = expand(delta);
            let fresh_ratio = fresh.map_or(0.0, |r| r.area() as f64 / screen_area);
            let (full_cost_fresh, fresh_partial_cost) = costs(fresh);
            if fresh_ratio <= ENTER_MAX_AREA && full_cost_fresh >= MIN_FULL_COST && fresh_partial_cost <= ENTER_RATIO * full_cost_fresh {
                *self = Self::Active { active: None, since_capture: 0 };
                return PartialPlan::Capture;
            }
        }

        self.reset();
        PartialPlan::Full
    }
}

/// 规划阶段所需的局部重画输入
pub(crate) struct PartialInput<'a> {
    pub mode: PartialMode,
    pub eligible: bool,
    pub has_base: bool,
    pub frame_dirty: FrameDirty,
    /// 裁到窗口后的图元加权代价（不含离屏分组、背景模糊与 `root_copy`）
    pub quad_cost: f64,
    pub policy: &'a mut PartialPolicy,
}

/// 这一帧的颜色矩阵（[`RenderPlan::filters`]）的下标带着这一位：合成图元的 `gradient` 指向每帧上传的那块缓冲，
/// 不是显示列表的渐变表（着色器里的 `FRAME_FILTERS`）。小于 2^24，在着色器里按浮点数传也是准的
pub(crate) const FRAME_FILTERS: u32 = 1 << 22;

/// 隔开两段带特性的图元的普通图元少于这么多个时，把它们并成一段带特性的绘制：少换一次管线、少一次绘制，
/// 代价是这几个普通图元也走带特性的管线。一段绘制开头、结尾不足这么多个的普通图元同样并进来
pub(crate) const MERGE_GAP: u32 = 16;

/// 管线变体怎么选
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Variants {
    /// 按绘制区间：只有用到特性的那几段走带特性的管线
    #[default]
    PerRange,
    /// 整个显示列表一种：用到的特性的并，所有图元都走它（按区间选之前的做法，对照测试用）
    #[cfg_attr(not(test), allow(dead_code))]
    WholeList,
}

/// 一个分组用到的效果
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GroupInfo {
    /// 用到哪几种效果（`pass.rs` 里登记的）
    pub passes: PassSet,
    /// 这些效果合在一起要的
    pub features: PassFeatures,
    /// 组里有渐变：合成到 8 位目标时要抖动
    pub smooth: bool,
    /// 合成时裁剪链要的着色器特性（合成图元只用得到透视的裁剪）
    pub clip_features: ShaderFeatures,
    /// 显示列表里该分组的 5 行颜色矩阵滤镜（`Group::filter != 0` 时取出，供变化比较用）
    pub filter_rows: Option<[[f32; 4]; 5]>,
}

/// 一个特效图元
pub(crate) struct QuadEffectInfo {
    /// 图元的副本：背景模糊每帧要填上采样区域再画
    pub quad: Quad,
    /// 画它的通道
    pub pass: &'static dyn QuadEffectPass,
    /// 通道要的
    pub features: PassFeatures,
    /// 这个图元要的着色器特性
    pub shader_features: ShaderFeatures,
}

/// 换显示列表时从列表整理出来、每帧规划要用的部分
#[derive(Default)]
pub(crate) struct ListInfo {
    /// 图元数
    pub count: u32,
    pub groups: Vec<Group>,
    /// 每个分组用到的效果
    pub group_info: Vec<GroupInfo>,
    /// 每个分组直接包含的分组
    pub children: Vec<Vec<usize>>,
    pub parents: Vec<Option<usize>>,
    /// 不在任何分组里的分组
    pub roots: Vec<usize>,
    pub quad_effects: Vec<QuadEffect>,
    pub effect_info: Vec<QuadEffectInfo>,
    pub shaders: Vec<Arc<str>>,
    pub layer_bounds: Vec<[f32; 4]>,
    /// 每个分组的内容签名，`None` 的不缓存
    pub signatures: Vec<Option<Signature>>,
    /// 要用到着色器特性的图元区间（[`DisplayList::feature_ranges`]）
    pub features: Vec<FeatureRange>,
    /// 整个列表用到的着色器特性
    pub all_features: ShaderFeatures,
}

impl ListInfo {
    /// 整理显示列表：按前序用一个栈找出分组的父子关系，记下哪些分组含渐变、用到哪些效果，
    /// 有带 `key` 的分组时算内容签名，算出要用着色器特性的图元区间
    pub fn new(list: &DisplayList) -> Self {
        let quads = &list.quads;
        let groups = list.groups.clone();
        let mut children = vec![Vec::new(); groups.len()];
        let mut parents = Vec::with_capacity(groups.len());
        let mut roots = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        for (i, group) in groups.iter().enumerate() {
            while stack.last().is_some_and(|&top| groups[top].quads.end <= group.quads.start && groups[top].quads != group.quads) {
                stack.pop();
            }
            let parent = stack.last().copied();
            match parent {
                Some(p) => children[p].push(i),
                None => roots.push(i),
            }
            parents.push(parent);
            stack.push(i);
        }
        let has_gradient = |g: &Group| quads[g.quads.start as usize..g.quads.end as usize].iter().any(|q| q.gradient != 0 || q.border_gradient() != 0);
        let group_info = groups
            .iter()
            .map(|g| {
                let (passes, features) = PassSet::of(g);
                let smooth = !list.gradients.is_empty() && has_gradient(g);
                let filter_rows = (g.filter != 0)
                    .then(|| {
                        let start = g.filter as usize;
                        let slice = list.gradients.get(start..start + 5)?;
                        Some([slice[0], slice[1], slice[2], slice[3], slice[4]])
                    })
                    .flatten();
                GroupInfo { passes, features, smooth, clip_features: list.clip_features(g.clip), filter_rows }
            })
            .collect();
        let features = list.feature_ranges();
        // 外部纹理可以先于下一次主线程重画切换格式。合成必须从第一帧起识别浮点纹理，
        // 窗口是否需要扩展输出则由当前实际内容决定。
        let mut external = false;
        let effect_info = list
            .quad_effects
            .iter()
            .map(|e| {
                let pass = quad_effect_pass(e);
                let mut shader_features = features_at(&features, e.quad());
                if matches!(e, QuadEffect::Image { texture, .. } if *texture >= scene::EXTERNAL_TEXTURE_BASE) {
                    external = true;
                    shader_features |= ShaderFeatures::EXTENDED_COLORS;
                }
                QuadEffectInfo { quad: quads[e.quad() as usize], pass, features: pass.features(e), shader_features }
            })
            .collect();
        let signatures = if groups.iter().any(|g| g.key != 0) { crate::cache::signatures(list) } else { vec![None; groups.len()] };
        // 整页选管线时也要保留外部纹理可能用到的色调映射。
        let mut all_features = features.iter().fold(ShaderFeatures::NONE, |all, range| all | range.features);
        if list.extended || external {
            all_features |= ShaderFeatures::EXTENDED_COLORS;
        }
        if list.clips.iter().any(|c| c.layer & crate::Clip::PROJECTIVE != 0) {
            all_features |= ShaderFeatures::PROJECTIVE_CLIPS;
        }
        Self {
            count: quads.len() as u32,
            groups,
            group_info,
            children,
            parents,
            roots,
            quad_effects: list.quad_effects.clone(),
            effect_info,
            shaders: list.shaders.clone(),
            layer_bounds: list.layer_bounds.clone(),
            signatures,
            features,
            all_features,
        }
    }

    /// 只有 `count` 个普通图元（没有裁剪、分组、特效）
    pub fn plain(count: u32) -> Self {
        Self { count, ..Default::default() }
    }

    /// 分组的内容、遮罩各是哪一段图元（遮罩在最后）
    fn parts(&self, group: usize) -> (Range<u32>, Range<u32>) {
        let g = &self.groups[group];
        match &g.mask {
            Some(mask) => (g.quads.start..mask.quads.start, mask.quads.clone()),
            None => (g.quads.clone(), g.quads.end..g.quads.end),
        }
    }
}

/// 这一帧的参数：规划时要知道的目标和合成层
pub(crate) struct FrameInfo<'a> {
    /// 合成层此刻的变换（至少有根层）
    pub layers: &'a [LayerTransform],
    /// 目标的大小，物理像素
    pub width: u32,
    pub height: u32,
    /// 每逻辑像素对应的物理像素数
    pub scale_factor: f32,
    /// 分组缓存的预算，字节；0 表示不缓存
    pub budget: u64,
    /// 目标能拷贝：背景模糊、混合模式可以直接从里面拷出背后的内容，不用先画进中间纹理
    pub copyable: bool,
    /// 窗口透明、目标是 sRGB 编码的：根先画进中间纹理，最后换算成系统合成要的样子（见 `transparent.rs`）
    pub transparent: bool,
    /// 离屏纹理的边长上限
    pub max_texture: u32,
    /// 管线变体怎么选
    pub variants: Variants,
    /// 模糊、滤镜在渲染线程上动着的分组这一帧的样子
    pub changes: &'a [GroupChange],
}

impl FrameInfo<'_> {
    fn layer(&self, index: u32) -> LayerTransform {
        self.layers.get(index as usize).copied().unwrap_or(LayerTransform::IDENTITY)
    }

    /// 合成器给这个分组的这一帧的样子
    fn change(&self, group: &Group) -> Option<&GroupChange> {
        self.changes.iter().find(|c| c.layer == group.layers.start)
    }
}

/// 画一个目标的一步
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Step {
    /// 主缓冲里的一段普通图元，用带 `features` 的管线
    Draw { quads: Range<u32>, features: ShaderFeatures },
    /// 合成一个离屏分组（下标同 [`ListInfo::groups`]）
    Composite { group: usize, features: ShaderFeatures },
    /// 一个特效图元（下标同 [`ListInfo::quad_effects`]）。`count` 大于 1 时是紧挨着的几个单独纹理的图片，
    /// 同一张纹理、同样的管线，一次画完（画布里用大图集画的图块地图）
    QuadEffect { index: usize, count: u32, features: ShaderFeatures },
}

/// 一个目标要画的步骤
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Steps {
    pub steps: Vec<Step>,
    /// 其中要断开渲染通道（读后面已经画好的内容）的步骤数
    pub breaks: u32,
}

/// 一个分组这一帧怎么画
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GroupPlan {
    /// 离屏纹理在屏幕上的范围，物理像素；`None` 表示看不见
    pub rect: Option<PxRect>,
    /// 范围被屏幕（或纹理边长上限）截掉了一部分
    pub partial: bool,
    pub decision: Decision,
    /// 要重画的内容、遮罩；`None` 表示不画（沿用缓存、不离屏、看不见）
    pub content: Option<Steps>,
    pub mask: Option<Steps>,
    /// 规划时用到了缓存里这个分组的记录：编码时记下它这一帧用过
    pub touch: bool,
    /// 这一帧的分组和它用到的效果：模糊、滤镜在渲染线程上动时（`effective` 是 `Some`）和显示列表里的不一样
    pub effective: Option<Box<Group>>,
    pub info: GroupInfo,
}

/// 一帧的计划
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RenderPlan {
    /// 每个分组怎么画（下标同 [`ListInfo::groups`]）。前序排列里子分组在父分组后面，编码时倒着画（由内向外）
    pub groups: Vec<GroupPlan>,
    /// 根目标的步骤
    pub root: Steps,
    /// 根要先画进中间纹理再贴上去：要读后面的内容，目标又不能拷贝
    pub root_copy: bool,
    /// 把中间纹理贴回根的那一步用的着色器特性
    pub blit: ShaderFeatures,
    /// 贴回根时换算成透明窗口要的样子（这时一定有中间纹理）
    pub transparent: bool,
    /// 这一帧要画的目标数（每个一份全局参数）
    pub targets: usize,
    /// 额外图元数的上限（合成、特效、贴回根）
    pub extras: usize,
    /// 合成分组的次数（每次加一个层）
    pub composites: usize,
    /// 直接用缓存的分组数，其中近似用的
    pub hits: u32,
    pub approximate: u32,
    /// 这一帧的颜色矩阵（滤镜在渲染线程上动的分组，每个 5 行），下标带 [`FRAME_FILTERS`]
    pub filters: Vec<[f32; 4]>,
    /// 这一帧的局部重画计划（整窗 / 拍底图 / 局部重画）
    pub partial: PartialPlan,
}

/// 规划前半段算出来的每个分组状态（未做局部重画跳过前的完整信息），供变化比较与后半段规划共用
pub(crate) struct PreparedGroups {
    rects: Vec<Option<PxRect>>,
    /// 实际合成到屏幕上的范围（含缓存 `warp`，已裁到目标）
    screen_rects: Vec<Option<PxRect>>,
    partial: Vec<bool>,
    offscreen: Vec<bool>,
    effective: Vec<Option<Box<Group>>>,
    infos: Vec<GroupInfo>,
    decisions: Vec<Decision>,
    touches: Vec<bool>,
    filters: Vec<[f32; 4]>,
    /// 每个分组这一帧实际生效的 5 行滤镜矩阵（供 `GroupSnapshot` 比较）
    resolved_filters: Vec<Option<[[f32; 4]; 5]>>,
}

impl PreparedGroups {
    /// 提取这一帧每个分组的快照，供 [`crate::dirty::DirtyTracker`] 和上一帧比较
    pub fn snapshots(&self, list: &ListInfo, frame: &FrameInfo) -> Vec<GroupSnapshot> {
        list.groups
            .iter()
            .enumerate()
            .map(|(i, base)| {
                let g = self.effective[i].as_deref().unwrap_or(base);
                let (warped, approximate) = match self.decisions[i] {
                    Decision::Hit { warp, approximate } => (warp.is_some(), approximate),
                    _ => (false, false),
                };
                GroupSnapshot {
                    quads: base.quads.clone(),
                    layers: base.layers.clone(),
                    blur: g.blur,
                    filter: self.resolved_filters[i],
                    blend: g.blend,
                    offscreen_flag: g.offscreen,
                    mask: base.mask.clone(),
                    clip: base.clip,
                    group_opacity: frame.layer(base.layers.start).group_opacity,
                    went_offscreen: self.offscreen[i],
                    rect: self.rects[i],
                    screen_rect: self.screen_rects[i],
                    warped,
                    approximate,
                }
            })
            .collect()
    }
}

/// 分组要不要先画进离屏纹理再合成：半透明、要求缓存成纹理，或者有要离屏的效果（模糊、滤镜、遮罩、混合模式）。
/// 透明度（`opacity`，分组的层此刻的）为 1、没有效果的直接画在原处，和不分组一样
pub(crate) fn goes_offscreen(group: &Group, features: PassFeatures, opacity: f32) -> bool {
    opacity < 0.999 || group.offscreen || features.offscreen
}

/// 规划前半段：算出每个分组的屏幕范围、是否离屏、分组缓存决定
pub(crate) fn prepare_groups(list: &ListInfo, frame: &FrameInfo, cache: &CacheState) -> PreparedGroups {
    let n = list.groups.len();
    let screen = PxRect { x: 0, y: 0, w: frame.width, h: frame.height };

    // 1. 每个分组在屏幕上的范围，要不要离屏（透明度为 1、没有效果的分组直接画在原处）
    let mut rects: Vec<Option<PxRect>> = Vec::with_capacity(n);
    let mut partial = Vec::with_capacity(n);
    let mut offscreen = Vec::with_capacity(n);
    // 这一帧的分组、用到的效果：模糊、滤镜在渲染线程上动着的（和显示列表里的不一样）按这一帧的值重新算
    let mut effective: Vec<Option<Box<Group>>> = Vec::with_capacity(n);
    let mut infos = Vec::with_capacity(n);
    let mut filters = Vec::new();
    let mut resolved_filters = Vec::with_capacity(n);
    for (i, group) in list.groups.iter().enumerate() {
        let (now, info, filter_rows) = match frame.change(group) {
            None => (None, list.group_info[i], list.group_info[i].filter_rows),
            Some(change) => {
                let (filter, rows) = match change.filter {
                    FilterChange::Unchanged => (group.filter, list.group_info[i].filter_rows),
                    FilterChange::Cleared => (0, None),
                    FilterChange::Matrix(matrix) => {
                        let index = FRAME_FILTERS + filters.len() as u32;
                        let rows = matrix.rows();
                        filters.extend(rows);
                        (index, Some(rows))
                    }
                };
                let now = Group { blur: change.blur, filter, ..group.clone() };
                let (passes, features) = PassSet::of(&now);
                (Some(Box::new(now)), GroupInfo { passes, features, ..list.group_info[i] }, rows)
            }
        };
        let wanted = info.features;
        effective.push(now);
        infos.push(info);
        resolved_filters.push(filter_rows);
        let group = effective[i].as_deref().unwrap_or(group);
        let opacity = frame.layer(group.layers.start).group_opacity;
        let parent_visible = list.parents[i].is_none_or(|p| rects[p].is_some());
        let full = (parent_visible && opacity > 0.0).then(|| group_rect(list, group, wanted.margin, frame)).flatten().map(PxRect::even);
        let rect = full.and_then(|r| r.intersect(screen.expand((wanted.margin * frame.scale_factor).ceil() as i32))).map(|r| r.even().limit(frame.max_texture));
        partial.push(rect != full);
        rects.push(rect);
        offscreen.push(goes_offscreen(group, wanted, opacity));
    }

    // 2. 每个离屏分组这一帧怎么画：用缓存、重画（全部或一部分）。用了缓存的分组里面的分组不用画。
    // 里面有分组的模糊、滤镜被渲染线程改过的：内容签名里记的是显示列表里的，这一帧不用缓存
    let mut stale = vec![false; n];
    if !frame.changes.is_empty() {
        for i in (0..n).filter(|&i| effective[i].is_some()) {
            let mut parent = list.parents[i];
            while let Some(p) = parent {
                stale[p] = true;
                parent = list.parents[p];
            }
        }
    }
    let mut decisions: Vec<Decision> = Vec::with_capacity(n);
    let mut touches = Vec::with_capacity(n);
    let mut screen_rects = Vec::with_capacity(n);
    for i in 0..n {
        let covered = list.parents[i].is_some_and(|p| matches!(decisions[p], Decision::Hit { .. } | Decision::Covered));
        let (decision, touch) = match (rects[i], &list.signatures[i]) {
            _ if covered => (Decision::Covered, false),
            (Some(_), _) if !offscreen[i] => (Decision::Inline, false),
            (None, _) => (Decision::Inline, false),
            (Some(rect), Some(signature)) if frame.budget > 0 && !stale[i] => {
                let blur = effective[i].as_deref().unwrap_or(&list.groups[i]).blur;
                let decision = cache.decide(&list.groups[i], &signature.with_blur(blur), frame.layers, rect, partial[i], frame.scale_factor);
                (decision, cache.contains(signature.key))
            }
            (Some(_), _) => (Decision::Fresh, false),
        };
        // 实际合成到屏幕上的范围：缓存命中且带 warp 时，按缓存记录的矩形经过 warp 算（与 `Encoder::composite_region` 一致）
        let composite_rect = match (decision, list.signatures[i].and_then(|s| cache.rect(s.key))) {
            (Decision::Hit { warp: Some(warp), .. }, Some(cached)) => {
                let s = frame.scale_factor.max(1e-3);
                let b = [cached.x as f32 / s, cached.y as f32 / s, (cached.x + cached.w as i32) as f32 / s, (cached.y + cached.h as i32) as f32 / s];
                let mapped = transform_bounds(&warp, b);
                PxRect::from_bounds(mapped, s).map(|r| r.expand(2)).and_then(|r| r.intersect(screen))
            }
            (Decision::Hit { warp: None, .. }, Some(cached)) => cached.intersect(screen),
            _ => rects[i].and_then(|r| r.intersect(screen)),
        };
        decisions.push(decision);
        touches.push(touch);
        screen_rects.push(composite_rect);
    }

    PreparedGroups { rects, screen_rects, partial, offscreen, effective, infos, decisions, touches, filters, resolved_filters }
}

/// 规划一帧（纯函数，不启用局部重画）
pub(crate) fn plan(list: &ListInfo, frame: &FrameInfo, cache: &CacheState) -> RenderPlan {
    let prepared = prepare_groups(list, frame, cache);
    finish_plan(list, frame, prepared, None)
}

/// 规划后半段：决定局部重画、扩张活动区、跳过活动区外的根级离屏分组与特效，并排布各目标的步骤
pub(crate) fn finish_plan(
    list: &ListInfo,
    frame: &FrameInfo,
    mut prepared: PreparedGroups,
    partial_input: Option<PartialInput<'_>>,
) -> RenderPlan {
    let n = list.groups.len();
    let screen = PxRect { x: 0, y: 0, w: frame.width, h: frame.height };
    let screen_area = screen.area() as f64;

    // 预计算每个特效图元的屏幕范围（背景模糊含 3σ 采样区，供活动区扩张、跳过判断与代价估算共用）
    let effect_rects: Vec<Option<PxRect>> = if partial_input.is_some() {
        list.quad_effects
            .iter()
            .enumerate()
            .map(|(i, e)| effect_screen_rect(e, &list.effect_info[i].quad, frame, screen))
            .collect()
    } else {
        Vec::new()
    };

    // 3. 决定这一帧是整窗、拍新底图还是局部重画
    let partial_plan = match partial_input {
        Some(input) => input.policy.decide(
            input.mode,
            input.eligible && !frame.transparent,
            input.has_base,
            input.frame_dirty,
            screen_area,
            |seed| expand_active_rect(list, frame, &prepared, &effect_rects, seed, screen),
            |active| estimate_costs(list, frame, &prepared, &effect_rects, input.quad_cost, active, screen_area),
        ),
        None => PartialPlan::Full,
    };

    // 4. 局部重画时，把完全落在活动区外面的根级（或内联分组里的）离屏分组及其子孙标为跳过；
    //    与活动区相交的离屏分组必须完整绘制（不裁剪其内部子分组或特效），以保证缓存、模糊光晕、遮罩完全精确
    let mut skip_group = vec![false; n];
    let mut inside_active_offscreen = vec![false; n];
    let cull_active = match partial_plan {
        PartialPlan::Redraw { active } => Some(active),
        PartialPlan::Full | PartialPlan::Capture => None,
    };
    if let Some(active) = cull_active {
        for i in 0..n {
            let parent_skipped = list.parents[i].is_some_and(|p| skip_group[p]);
            let in_offscreen = list.parents[i].is_some_and(|p| inside_active_offscreen[p] || (!skip_group[p] && prepared.offscreen[p]));
            inside_active_offscreen[i] = in_offscreen;
            if parent_skipped {
                skip_group[i] = true;
            } else if in_offscreen {
                skip_group[i] = false;
            } else if prepared.offscreen[i] {
                skip_group[i] = match (active, prepared.screen_rects[i]) {
                    (Some(a), Some(r)) => r.intersect(a).is_none(),
                    _ => true,
                };
            }
        }
    }

    // 5. 每个目标要画的步骤：内容、遮罩、根
    let planner = Planner {
        list,
        rects: &prepared.rects,
        offscreen: &prepared.offscreen,
        variants: frame.variants,
        skip_group: &skip_group,
        effect_rects: &effect_rects,
    };
    let mut plan = RenderPlan::default();
    for (i, &skipped) in skip_group.iter().enumerate() {
        if skipped {
            // 跳过的离屏分组不重画也不合成；若已在分组缓存里，仍标记 touch 保持 LRU 与整窗一致
            plan.groups.push(GroupPlan {
                rect: prepared.rects[i],
                partial: prepared.partial[i],
                decision: Decision::Covered,
                content: None,
                mask: None,
                touch: prepared.touches[i],
                effective: prepared.effective[i].take(),
                info: prepared.infos[i],
            });
            continue;
        }
        let has_mask = list.group_info[i].features.mask;
        let (content, mask) = match prepared.decisions[i] {
            Decision::Fresh => (true, has_mask),
            Decision::Render { content, mask } => (content, mask),
            _ => (false, false),
        };
        let (content_range, mask_range) = list.parts(i);
        let split = list.children[i].partition_point(|&c| list.groups[c].quads.start < content_range.end);
        let (inner, masks) = list.children[i].split_at(split);
        if let Decision::Hit { approximate, .. } = prepared.decisions[i] {
            plan.hits += 1;
            plan.approximate += u32::from(approximate);
        }
        plan.groups.push(GroupPlan {
            rect: prepared.rects[i],
            partial: prepared.partial[i],
            decision: prepared.decisions[i],
            content: content.then(|| planner.steps(content_range, inner, None)),
            mask: mask.then(|| planner.steps(mask_range, masks, None)),
            touch: prepared.touches[i],
            effective: prepared.effective[i].take(),
            info: prepared.infos[i],
        });
    }
    plan.root = match cull_active {
        Some(None) => Steps::default(),
        Some(Some(active)) => planner.steps(0..list.count, &list.roots, Some(active)),
        None => planner.steps(0..list.count, &list.roots, None),
    };
    plan.partial = partial_plan;
    // 背景模糊、混合模式要从目标里拷出已经画好的内容；目标不能拷贝时先画到中间纹理。
    // 拍底图那一帧直接画进底图纹理（底图本身支持拷贝/采样），不需要再另借一张中间纹理
    plan.root_copy = match partial_plan {
        PartialPlan::Capture => false,
        PartialPlan::Redraw { active: None } => false,
        PartialPlan::Redraw { active: Some(_) } => plan.root.breaks > 0 && !frame.copyable,
        PartialPlan::Full => plan.root.breaks > 0 && !frame.copyable || frame.transparent,
    };
    plan.transparent = frame.transparent && matches!(partial_plan, PartialPlan::Full);
    // 贴回去的图元在屏幕坐标里、不裁剪，用不到任何特性
    plan.blit = planner.pick(ShaderFeatures::NONE);

    // 6. 这一帧要的缓冲
    let lists = || plan.groups.iter().flat_map(|g| g.content.iter().chain(&g.mask)).chain([&plan.root]);
    let extra_root_target = usize::from(plan.root_copy || matches!(partial_plan, PartialPlan::Capture));
    plan.targets = 1 + plan.groups.iter().flat_map(|g| g.content.iter().chain(&g.mask)).count() + extra_root_target;
    plan.extras = lists().flat_map(|s| &s.steps).filter(|step| !matches!(step, Step::Draw { .. })).count() + 1;
    plan.composites = lists().flat_map(|s| &s.steps).filter(|step| matches!(step, Step::Composite { .. })).count();
    plan.filters = prepared.filters;
    plan
}

/// 特效图元在屏幕上的物理像素范围：背景模糊包含 3σ 采样区和图元自身抗锯齿范围的并，其它特效取图元屏幕范围
fn effect_screen_rect(effect: &QuadEffect, quad: &Quad, frame: &FrameInfo, screen: PxRect) -> Option<PxRect> {
    let layer = frame.layer(quad.layer);
    let draw = quad_unclipped_px_rect(quad, &layer, frame.scale_factor, screen).and_then(|r| r.intersect(screen));
    match *effect {
        QuadEffect::Backdrop { blur, .. } => {
            let b = transform_bounds(&layer, quad.bounds());
            let margin = 3.0 * blur.max(0.0);
            let sample = PxRect::from_bounds([b[0] - margin, b[1] - margin, b[2] + margin, b[3] + margin], frame.scale_factor)
                .and_then(|r| r.intersect(screen));
            match (draw, sample) {
                (Some(a), Some(b)) => Some(a.union(b)),
                (a, b) => a.or(b),
            }
        }
        QuadEffect::Shader { .. } | QuadEffect::Image { .. } => draw,
    }
}

/// 按背景模糊和混合模式把初始活动区扩到不动点：只要活动区碰到某特效的采样范围，
/// 就把该特效的完整矩形加采样范围（以及其外层模糊分组的光晕）并入活动区，反复执行直到不再变大
fn expand_active_rect(
    list: &ListInfo,
    frame: &FrameInfo,
    prepared: &PreparedGroups,
    effect_rects: &[Option<PxRect>],
    seed: Option<PxRect>,
    screen: PxRect,
) -> Option<PxRect> {
    let mut active = seed.and_then(|r| r.intersect(screen))?.align2(screen);
    let mut effect_fired = vec![false; list.quad_effects.len()];
    let mut group_fired = vec![false; list.groups.len()];

    // 把一段位于 `quad_idx` 处的范围沿祖先模糊分组向上扩到屏幕
    let with_ancestor_blur = |mut rect: PxRect, quad_idx: u32| -> PxRect {
        for g in (0..list.groups.len()).rev() {
            let group = &list.groups[g];
            if !(group.quads.start <= quad_idx && quad_idx < group.quads.end) || !prepared.offscreen[g] {
                continue;
            }
            let blur = prepared.effective[g].as_deref().unwrap_or(group).blur;
            if blur > 0.0
                && let Some(g_rect) = prepared.rects[g]
            {
                rect = rect.expand(blur_support_px(blur, frame.scale_factor));
                if let Some(clamped) = rect.intersect(g_rect) {
                    rect = clamped;
                }
            }
        }
        rect.intersect(screen).unwrap_or(rect)
    };

    loop {
        let mut grew = false;
        for (i, effect) in list.quad_effects.iter().enumerate() {
            if effect_fired[i] || !matches!(effect, QuadEffect::Backdrop { .. }) {
                continue;
            }
            let Some(region) = effect_rects[i] else { continue };
            if active.intersect(region).is_some() {
                effect_fired[i] = true;
                let expanded = with_ancestor_blur(region, effect.quad());
                let next = active.union(expanded).align2(screen);
                if next != active {
                    active = next;
                    grew = true;
                }
            }
        }
        for (i, fired) in group_fired.iter_mut().enumerate() {
            if *fired || !prepared.offscreen[i] || !prepared.infos[i].features.backdrop {
                continue;
            }
            let Some(region) = prepared.screen_rects[i] else { continue };
            if active.intersect(region).is_some() {
                *fired = true;
                // 若在更外层的模糊分组里，沿父链外扩
                let mut expanded = region;
                let mut parent = list.parents[i];
                while let Some(p) = parent {
                    if prepared.offscreen[p] {
                        let blur = prepared.effective[p].as_deref().unwrap_or(&list.groups[p]).blur;
                        if blur > 0.0
                            && let Some(p_rect) = prepared.rects[p]
                        {
                            expanded = expanded.expand(blur_support_px(blur, frame.scale_factor));
                            if let Some(clamped) = expanded.intersect(p_rect) {
                                expanded = clamped;
                            }
                        }
                    }
                    parent = list.parents[p];
                }
                let next = active.union(expanded.intersect(screen).unwrap_or(expanded)).align2(screen);
                if next != active {
                    active = next;
                    grew = true;
                }
            }
        }
        if !grew {
            break;
        }
    }
    Some(active)
}

/// 估算整窗代价与局部重画代价（以"贴一层整窗底图 = 1.0"计）
fn estimate_costs(
    list: &ListInfo,
    frame: &FrameInfo,
    prepared: &PreparedGroups,
    effect_rects: &[Option<PxRect>],
    quad_cost: f64,
    active: Option<PxRect>,
    screen_area: f64,
) -> (f64, f64) {
    let area = screen_area.max(1.0);
    let mut full_extra = 0.0;
    let mut active_extra = 0.0;
    let mut full_root_breaks = false;
    let mut active_root_breaks = false;

    // 离屏分组代价：缓存命中只算合成，重画算离屏绘制 + 模糊 + 遮罩 + 混合模式
    for i in 0..list.groups.len() {
        if !prepared.offscreen[i] || matches!(prepared.decisions[i], Decision::Covered | Decision::Inline) {
            continue;
        }
        let Some(rect) = prepared.screen_rects[i] else { continue };
        let frac = rect.area() as f64 / area;
        let g = prepared.effective[i].as_deref().unwrap_or(&list.groups[i]);
        let is_blend = g.blend != BlendMode::Normal;
        let cost = match prepared.decisions[i] {
            Decision::Hit { .. } => 0.8 * frac + if is_blend { 1.5 * frac + 0.10 } else { 0.0 },
            _ => {
                let mut c = 1.5 * frac + 0.08;
                if g.blur > 0.0 {
                    c += 2.5 * frac + 0.12;
                }
                if g.mask.is_some() {
                    c += 1.0 * frac + 0.05;
                }
                if is_blend {
                    c += 1.5 * frac + 0.10;
                }
                c
            }
        };
        let top = top_offscreen_ancestor(list, &prepared.offscreen, i);
        let is_root_level = top == i;
        full_extra += cost;
        if is_root_level && is_blend {
            full_root_breaks = true;
        }
        // 判断该分组在局部重画时是否会被画出（自身或其最外层离屏祖先与活动区相交）
        let hits = active.is_some_and(|a| prepared.screen_rects[top].is_some_and(|r| r.intersect(a).is_some()));
        if hits {
            active_extra += cost;
            if is_root_level && is_blend {
                active_root_breaks = true;
            }
        }
    }

    // 背景模糊特效代价
    for (i, effect) in list.quad_effects.iter().enumerate() {
        if !matches!(effect, QuadEffect::Backdrop { .. }) {
            continue;
        }
        let Some(rect) = effect_rects[i] else { continue };
        let frac = rect.area() as f64 / area;
        let cost = 3.0 * frac + 0.15;
        let top_group = enclosing_offscreen_group(list, &prepared.offscreen, effect.quad());
        full_extra += cost;
        if top_group.is_none() {
            full_root_breaks = true;
        }
        let hits = match (active, top_group) {
            (Some(a), None) => rect.intersect(a).is_some(),
            (Some(a), Some(g)) => prepared.screen_rects[g].is_some_and(|r| r.intersect(a).is_some()),
            (None, _) => false,
        };
        if hits {
            active_extra += cost;
            if top_group.is_none() {
                active_root_breaks = true;
            }
        }
    }

    let full_root_copy = if full_root_breaks && !frame.copyable { 1.0 } else { 0.0 };
    let active_root_copy = if active_root_breaks && !frame.copyable { 1.0 } else { 0.0 };
    let active_ratio = active.map_or(0.0, |r| r.area() as f64 / area);

    let full_cost = quad_cost + full_extra + full_root_copy;
    let partial_cost = 1.0 + quad_cost * active_ratio + active_extra + active_root_copy;
    (full_cost, partial_cost)
}

/// 包含分组 `i` 的最外层离屏祖先（不含内联分组）；没有时返回 `i` 自己
fn top_offscreen_ancestor(list: &ListInfo, offscreen: &[bool], mut g: usize) -> usize {
    let mut top = g;
    while let Some(p) = list.parents[g] {
        if offscreen[p] {
            top = p;
        }
        g = p;
    }
    top
}

/// 包含图元 `quad` 的最外层离屏分组；不在任何离屏分组里时是 `None`
fn enclosing_offscreen_group(list: &ListInfo, offscreen: &[bool], quad: u32) -> Option<usize> {
    list.groups
        .iter()
        .enumerate()
        .find(|&(i, g)| offscreen[i] && g.quads.start <= quad && quad < g.quads.end)
        .map(|(i, _)| i)
}

/// 这一步要断开渲染通道、拷出后面已经画好的内容（背景模糊、混合模式的分组）
pub(crate) fn breaks_pass(list: &ListInfo, step: &Step) -> bool {
    match *step {
        Step::QuadEffect { index, .. } => list.effect_info[index].features.backdrop,
        Step::Composite { group, .. } => list.group_info[group].features.backdrop,
        Step::Draw { .. } => false,
    }
}

/// 分组在屏幕上的范围：组内各层的图元范围经过此刻的层变换，再外扩 `margin`（逻辑像素，模糊的光晕）
fn group_rect(list: &ListInfo, group: &Group, margin: f32, frame: &FrameInfo) -> Option<PxRect> {
    let mut bounds = crate::EMPTY_BOUNDS;
    for layer in group.layers.clone() {
        let Some(&b) = list.layer_bounds.get(layer as usize) else { continue };
        if b[0] > b[2] {
            continue;
        }
        bounds = union(bounds, transform_bounds(&frame.layer(layer), b));
    }
    PxRect::from_bounds([bounds[0] - margin, bounds[1] - margin, bounds[2] + margin, bounds[3] + margin], frame.scale_factor)
}

/// 层坐标里的矩形经过层的变换后在屏幕上的外接矩形。有透视时矩形的像是凸四边形，四个角的外接矩形就是它的；
/// 有角落在视点后面时（投到无穷远）当作铺满屏幕，交给调用方和目标求交
pub(crate) fn transform_bounds(layer: &LayerTransform, b: [f32; 4]) -> [f32; 4] {
    const FAR: f32 = 1e6;
    let mut out = crate::EMPTY_BOUNDS;
    for corner in [[b[0], b[1]], [b[2], b[1]], [b[0], b[3]], [b[2], b[3]]] {
        let Some([x, y]) = layer.project(corner) else { return [-FAR, -FAR, FAR, FAR] };
        out = [out[0].min(x), out[1].min(y), out[2].max(x), out[3].max(y)];
    }
    out.map(|v| v.clamp(-FAR, FAR))
}

fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// 图元 `quad` 要的着色器特性（`ranges` 按图元下标排列）
fn features_at(ranges: &[FeatureRange], quad: u32) -> ShaderFeatures {
    let i = ranges.partition_point(|r| r.quads.end <= quad);
    ranges.get(i).filter(|r| r.quads.start <= quad).map_or(ShaderFeatures::NONE, |r| r.features)
}

/// 排一个目标的步骤
struct Planner<'a> {
    list: &'a ListInfo,
    rects: &'a [Option<PxRect>],
    offscreen: &'a [bool],
    variants: Variants,
    skip_group: &'a [bool],
    effect_rects: &'a [Option<PxRect>],
}

impl Planner<'_> {
    /// 一步要的着色器特性 `needed` 实际用哪种变体：按区间选时就是它，整页选时是整个列表的并
    fn pick(&self, needed: ShaderFeatures) -> ShaderFeatures {
        match self.variants {
            Variants::PerRange => needed,
            Variants::WholeList => self.list.all_features,
        }
    }

    /// 一段图元（和其中直接包含的分组）按顺序要做的步骤。`cull` 在局部重画排根步骤时给出活动区，跳过落在活动区外的分组和特效
    fn steps(&self, range: Range<u32>, children: &[usize], cull: Option<PxRect>) -> Steps {
        let mut steps = Steps::default();
        self.collect(range, children, cull, &mut steps);
        steps
    }

    fn push(&self, steps: &mut Steps, step: Step) {
        steps.breaks += u32::from(breaks_pass(self.list, &step));
        steps.steps.push(step);
    }

    /// 普通图元合并成一次绘制，遇到离屏分组和特效断开；不离屏的分组展开画在原处
    fn collect(&self, range: Range<u32>, children: &[usize], cull: Option<PxRect>, steps: &mut Steps) {
        let mut cursor = range.start;
        for &g in children {
            let group = &self.list.groups[g];
            self.collect_plain(cursor..group.quads.start, cull, steps);
            if self.rects[g].is_some() {
                if self.offscreen[g] {
                    if !(cull.is_some() && self.skip_group[g]) {
                        let features = self.pick(self.list.group_info[g].clip_features);
                        self.push(steps, Step::Composite { group: g, features });
                    }
                } else {
                    self.collect(group.quads.clone(), &self.list.children[g], cull, steps);
                }
            }
            cursor = group.quads.end;
        }
        self.collect_plain(cursor..range.end, cull, steps);
    }

    /// 一段不含分组的图元：遇到特效图元断开
    fn collect_plain(&self, range: Range<u32>, cull: Option<PxRect>, steps: &mut Steps) {
        if range.is_empty() {
            return;
        }
        let effects = &self.list.quad_effects;
        let first = effects.partition_point(|e| e.quad() < range.start);
        let mut cursor = range.start;
        for (i, effect) in effects.iter().enumerate().skip(first) {
            let quad = effect.quad();
            if quad >= range.end {
                break;
            }
            self.draw(cursor..quad, steps);
            cursor = quad + 1;
            if let Some(active) = cull
                && self.effect_rects.get(i).copied().flatten().is_none_or(|r| r.intersect(active).is_none())
            {
                continue;
            }
            let features = self.pick(self.list.effect_info[i].shader_features);
            if let QuadEffect::Image { texture, .. } = *effect
                && let Some(Step::QuadEffect { index, count, features: same }) = steps.steps.last_mut()
                && *same == features
                && matches!(effects[*index], QuadEffect::Image { quad: first, texture: before } if before == texture && first + *count == quad)
            {
                *count += 1;
                continue;
            }
            self.push(steps, Step::QuadEffect { index: i, count: 1, features });
        }
        self.draw(cursor..range.end, steps);
    }

    /// 一段普通图元：按要的着色器特性切成几次绘制。带特性的几段之间、和这一段的开头结尾之间夹着的普通图元
    /// 不足 [`MERGE_GAP`] 个时并进带特性的那次绘制
    fn draw(&self, range: Range<u32>, steps: &mut Steps) {
        if range.is_empty() {
            return;
        }
        if self.variants == Variants::WholeList {
            self.push_draw(steps, range, self.list.all_features);
            return;
        }
        let ranges = &self.list.features;
        let first = ranges.partition_point(|r| r.quads.end <= range.start);
        // 已经排进步骤的图元到这里为止；正在攒的一段带特性的绘制
        let mut cursor = range.start;
        let mut pending: Option<(Range<u32>, ShaderFeatures)> = None;
        for r in &ranges[first..] {
            if r.quads.start >= range.end {
                break;
            }
            let quads = r.quads.start.max(range.start)..r.quads.end.min(range.end);
            pending = match pending {
                Some((p, features)) if quads.start - p.end < MERGE_GAP => Some((p.start..quads.end, features | r.features)),
                Some(p) => {
                    cursor = self.flush(steps, cursor, p, None);
                    Some((quads, r.features))
                }
                None => Some((quads, r.features)),
            };
        }
        if let Some(p) = pending {
            cursor = self.flush(steps, cursor, p, Some(range.end));
        }
        self.push_draw(steps, cursor..range.end, ShaderFeatures::NONE);
    }

    /// 排出攒好的一段带特性的绘制和它前面的普通图元，返回排到了哪里。前面的普通图元太少时并进来；
    /// `end` 是这一段普通图元的结尾（最后一段时给出），后面剩下的太少时也并进来
    fn flush(&self, steps: &mut Steps, cursor: u32, (quads, features): (Range<u32>, ShaderFeatures), end: Option<u32>) -> u32 {
        let start = if quads.start - cursor < MERGE_GAP { cursor } else { quads.start };
        let stop = match end {
            Some(end) if end - quads.end < MERGE_GAP => end,
            _ => quads.end,
        };
        self.push_draw(steps, cursor..start, ShaderFeatures::NONE);
        self.push_draw(steps, start..stop, features);
        stop
    }

    /// 一次绘制；紧接着上一次、用同样的管线时并进上一次
    fn push_draw(&self, steps: &mut Steps, quads: Range<u32>, features: ShaderFeatures) {
        if quads.is_empty() {
            return;
        }
        if let Some(Step::Draw { quads: last, features: same }) = steps.steps.last_mut()
            && *same == features
            && last.end == quads.start
        {
            last.end = quads.end;
            return;
        }
        steps.steps.push(Step::Draw { quads, features });
    }
}
