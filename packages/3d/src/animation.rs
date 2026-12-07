//! 三维关键帧动画剪辑与状态机播放器（[`AnimationClip`] / [`AnimationPlayer`]）：
//! 支持平移、四元数旋转、缩放与 Morph Targets 变形权重四类轨道，兼容 `Step / Linear / CubicSpline` 三种插值，
//! 并内置平滑交叉淡入淡出（[`AnimationPlayer::crossfade_to`]）与四元数最短路径球面插值混合。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::camera::OrbitCamera;
use crate::extend::FrameDriver;
use crate::math::{Quat, Vec3};
use crate::renderer::Renderer3D;
use crate::scene::{NodeId, Scene3D};
use crate::view::Viewport3D;

/// 关键帧采样插值方式（完整对应 glTF 2.0 动画规范）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Interpolation {
    /// 阶跃跳变（保持前一个关键帧值直到下一个时间点）
    Step,
    /// 线性插值（旋转轨道自动走四元数球面线性插值 `slerp`）
    #[default]
    Linear,
    /// 三次埃尔米特样条（每个关键帧存储 `[in_tangent, value, out_tangent]` 三组采样点）
    CubicSpline,
}

/// 动画轨道的输出通道数据
#[derive(Clone, Debug)]
pub enum AnimationOutput {
    /// 节点局部位置关键帧
    Translations(Vec<Vec3>),
    /// 节点局部四元数旋转关键帧
    Rotations(Vec<Quat>),
    /// 节点局部缩放关键帧
    Scales(Vec<Vec3>),
    /// Morph Targets 变形权重关键帧（`weights_per_key` 为每帧目标数量，`values` 紧凑平铺）
    MorphWeights {
        /// 每个关键帧包含的目标权重数量
        weights_per_key: usize,
        /// 全部关键帧平铺的权重数组（`CubicSpline` 时为 `3 * keys * weights_per_key`）
        values: Vec<f32>,
    },
}

/// 单条动画属性轨道
#[derive(Clone, Debug)]
pub struct AnimationTrack {
    /// 受控场景节点
    pub target: NodeId,
    /// 严格递增的关键帧时间戳（秒）
    pub times: Vec<f32>,
    /// 插值模式
    pub interpolation: Interpolation,
    /// 关键帧输出值
    pub output: AnimationOutput,
}

/// 一份完整的三维动画剪辑（如待机、行走、挥手、表情变化）
#[derive(Clone, Debug)]
pub struct AnimationClip {
    /// 剪辑名称
    pub name: String,
    /// 总时长（秒）
    pub duration: f32,
    /// 轨道列表
    pub tracks: Vec<AnimationTrack>,
}

impl AnimationClip {
    /// 依据轨道自动计算时长并构造动画剪辑
    pub fn new(name: impl Into<String>, tracks: Vec<AnimationTrack>) -> Self {
        let duration = tracks
            .iter()
            .filter_map(|t| t.times.last().copied())
            .fold(0.0_f32, f32::max);
        Self { name: name.into(), duration, tracks }
    }
}

#[derive(Clone, Debug)]
struct ActivePlayback {
    clip: usize,
    time: f32,
    looping: bool,
}

#[derive(Clone, Debug)]
struct CrossfadeState {
    from: ActivePlayback,
    elapsed: f32,
    duration: f32,
}

#[derive(Clone, Debug)]
struct PlayerInner {
    clips: Vec<AnimationClip>,
    current: Option<ActivePlayback>,
    crossfade: Option<CrossfadeState>,
    playing: bool,
    speed: f32,
}

/// 无头可共享三维动画播放器（`Clone + Send + Sync`）：
/// 管理多段 [`AnimationClip`] 的循环播放、变速、定位与平滑交叉淡入淡出（Crossfade）。
#[derive(Clone)]
pub struct AnimationPlayer {
    inner: Arc<Mutex<PlayerInner>>,
}

impl std::fmt::Debug for AnimationPlayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = crate::lock(&self.inner);
        f.debug_struct("AnimationPlayer")
            .field("clips", &s.clips.len())
            .field("playing", &s.playing)
            .field("current_clip", &s.current.as_ref().map(|c| c.clip))
            .finish()
    }
}

impl Default for AnimationPlayer {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl AnimationPlayer {
    /// 用一组动画剪辑构造播放器（若非空默认就绪第 0 段剪辑并开启循环播放）
    pub fn new(clips: Vec<AnimationClip>) -> Self {
        let current = (!clips.is_empty()).then_some(ActivePlayback { clip: 0, time: 0.0, looping: true });
        Self {
            inner: Arc::new(Mutex::new(PlayerInner {
                clips,
                current,
                crossfade: None,
                playing: true,
                speed: 1.0,
            })),
        }
    }

    /// 剪辑数量
    pub fn clip_count(&self) -> usize {
        crate::lock(&self.inner).clips.len()
    }

    /// 读取所有剪辑名称列表（便于 UI 展示剪辑切换器）
    pub fn clip_names(&self) -> Vec<String> {
        crate::lock(&self.inner).clips.iter().map(|c| c.name.clone()).collect()
    }

    /// 追加一段新剪辑并返回其索引
    pub fn add_clip(&self, clip: AnimationClip) -> usize {
        let mut s = crate::lock(&self.inner);
        let idx = s.clips.len();
        s.clips.push(clip);
        if s.current.is_none() {
            s.current = Some(ActivePlayback { clip: idx, time: 0.0, looping: true });
        }
        idx
    }

    /// 立即切换到第 `clip_idx` 段剪辑并从头播放
    pub fn play(&self, clip_idx: usize) {
        let mut s = crate::lock(&self.inner);
        if clip_idx >= s.clips.len() {
            return;
        }
        let looping = s.current.as_ref().is_none_or(|c| c.looping);
        s.current = Some(ActivePlayback { clip: clip_idx, time: 0.0, looping });
        s.crossfade = None;
        s.playing = true;
    }

    /// 在 `duration` 秒内从当前动画平滑交叉淡入淡出（Crossfade）过渡到目标剪辑 `clip_idx`
    pub fn crossfade_to(&self, clip_idx: usize, duration: f32) {
        let mut s = crate::lock(&self.inner);
        if clip_idx >= s.clips.len() {
            return;
        }
        if duration <= 1e-4 {
            let looping = s.current.as_ref().is_none_or(|c| c.looping);
            s.current = Some(ActivePlayback { clip: clip_idx, time: 0.0, looping });
            s.crossfade = None;
            s.playing = true;
            return;
        }
        if let Some(prev) = s.current.clone() {
            if prev.clip == clip_idx {
                s.playing = true;
                return;
            }
            s.crossfade = Some(CrossfadeState { from: prev.clone(), elapsed: 0.0, duration });
            s.current = Some(ActivePlayback { clip: clip_idx, time: 0.0, looping: prev.looping });
        } else {
            s.current = Some(ActivePlayback { clip: clip_idx, time: 0.0, looping: true });
        }
        s.playing = true;
    }

    /// 暂停播放
    pub fn pause(&self) {
        crate::lock(&self.inner).playing = false;
    }

    /// 恢复播放
    pub fn resume(&self) {
        crate::lock(&self.inner).playing = true;
    }

    /// 设置播放开关
    pub fn set_playing(&self, playing: bool) {
        crate::lock(&self.inner).playing = playing;
    }

    /// 当前是否正在播放
    pub fn is_playing(&self) -> bool {
        crate::lock(&self.inner).playing
    }

    /// 设置倍速（默认 `1.0`）
    pub fn set_speed(&self, speed: f32) {
        crate::lock(&self.inner).speed = speed.clamp(0.0, 8.0);
    }

    /// 设置循环播放开关
    pub fn set_looping(&self, looping: bool) {
        let mut s = crate::lock(&self.inner);
        if let Some(cur) = s.current.as_mut() {
            cur.looping = looping;
        }
    }

    /// 跳转到当前剪辑指定秒数
    pub fn seek(&self, time: f32) {
        let mut guard = crate::lock(&self.inner);
        let s = &mut *guard;
        if let Some(cur) = s.current.as_mut() {
            let dur = s.clips.get(cur.clip).map_or(0.0, |c| c.duration);
            cur.time = if dur > 0.0 { time.clamp(0.0, dur) } else { 0.0 };
        }
    }

    /// 当前播放剪辑编号
    pub fn current_clip(&self) -> Option<usize> {
        crate::lock(&self.inner).current.as_ref().map(|c| c.clip)
    }

    /// 当前播放时间（秒）
    pub fn current_time(&self) -> f32 {
        crate::lock(&self.inner).current.as_ref().map_or(0.0, |c| c.time)
    }

    /// 推进 `dt` 秒并把插值/交叉淡入淡出后的结果写回 `scene`；若场景节点有变更返回 `true`
    pub fn advance(&self, dt: f32, scene: &Scene3D) -> bool {
        let dt = dt.max(0.0);
        let (to_eval, from_eval, blend) = {
            let mut guard = crate::lock(&self.inner);
            let s = &mut *guard;
            let delta = if s.playing { dt * s.speed } else { 0.0 };
            let Some(cur) = s.current.as_mut() else { return false };
            let cur_clip_idx = cur.clip;
            let cur_dur = s.clips.get(cur_clip_idx).map_or(0.0, |c| c.duration);
            cur.time = step_time(cur.time, delta, cur_dur, cur.looping);
            let to_time = cur.time;

            let mut from_sample: Option<(usize, f32)> = None;
            let mut blend_weight = 1.0_f32;
            if let Some(cf) = s.crossfade.as_mut() {
                cf.elapsed += dt;
                let from_dur = s.clips.get(cf.from.clip).map_or(0.0, |c| c.duration);
                cf.from.time = step_time(cf.from.time, delta, from_dur, cf.from.looping);
                let w = (cf.elapsed / cf.duration.max(1e-4)).clamp(0.0, 1.0);
                // 平滑三次曲线，避免切换瞬间加速度突变
                blend_weight = w * w * (3.0 - 2.0 * w);
                if w >= 1.0 {
                    s.crossfade = None;
                    blend_weight = 1.0;
                } else {
                    from_sample = Some((cf.from.clip, cf.from.time));
                }
            }

            let to_clip = s.clips.get(cur_clip_idx).cloned();
            let from_clip = from_sample.and_then(|(idx, t)| s.clips.get(idx).cloned().map(|c| (c, t)));
            (to_clip.map(|c| (c, to_time)), from_clip, blend_weight)
        };

        let Some((to_clip, to_time)) = to_eval else { return false };
        let mut to_pose = PoseMap::default();
        evaluate_clip(&to_clip, to_time, &mut to_pose);

        if let Some((from_clip, from_time)) = from_eval {
            let mut from_pose = PoseMap::default();
            evaluate_clip(&from_clip, from_time, &mut from_pose);
            apply_blended_pose(scene, &from_pose, &to_pose, blend);
        } else {
            apply_pose(scene, &to_pose);
        }
        true
    }
}

#[derive(Default)]
struct PoseMap {
    translations: HashMap<NodeId, Vec3>,
    rotations: HashMap<NodeId, Quat>,
    scales: HashMap<NodeId, Vec3>,
    morphs: HashMap<NodeId, Vec<f32>>,
}

fn step_time(cur: f32, delta: f32, duration: f32, looping: bool) -> f32 {
    if duration <= 1e-6 {
        return 0.0;
    }
    let next = cur + delta;
    if looping { next.rem_euclid(duration) } else { next.clamp(0.0, duration) }
}

fn evaluate_clip(clip: &AnimationClip, time: f32, out: &mut PoseMap) {
    for track in &clip.tracks {
        if track.times.is_empty() {
            continue;
        }
        let (i0, i1, t, dt) = find_keyframe_segment(&track.times, time);
        match &track.output {
            AnimationOutput::Translations(vals) => {
                if let Some(v) = sample_vec3(vals, track.interpolation, i0, i1, t, dt) {
                    out.translations.insert(track.target, v);
                }
            }
            AnimationOutput::Rotations(vals) => {
                if let Some(q) = sample_quat(vals, track.interpolation, i0, i1, t, dt) {
                    out.rotations.insert(track.target, q);
                }
            }
            AnimationOutput::Scales(vals) => {
                if let Some(v) = sample_vec3(vals, track.interpolation, i0, i1, t, dt) {
                    out.scales.insert(track.target, v);
                }
            }
            AnimationOutput::MorphWeights { weights_per_key, values } => {
                if *weights_per_key > 0
                    && let Some(w) = sample_weights(values, *weights_per_key, track.interpolation, i0, i1, t, dt)
                {
                    out.morphs.insert(track.target, w);
                }
            }
        }
    }
}

fn apply_pose(scene: &Scene3D, pose: &PoseMap) {
    let mut touched: Vec<NodeId> = pose
        .translations
        .keys()
        .chain(pose.rotations.keys())
        .chain(pose.scales.keys())
        .copied()
        .collect();
    touched.sort_unstable();
    touched.dedup();
    for id in touched {
        let Some(mut tf) = scene.node_transform(id) else { continue };
        if let Some(&tr) = pose.translations.get(&id) {
            tf.translation = tr;
        }
        if let Some(&rot) = pose.rotations.get(&id) {
            tf.rotation = rot;
        }
        if let Some(&sc) = pose.scales.get(&id) {
            tf.scale = sc;
        }
        scene.set_transform(id, tf);
    }
    for (&id, weights) in &pose.morphs {
        scene.set_morph_weights(id, weights.clone());
    }
}

fn apply_blended_pose(scene: &Scene3D, from: &PoseMap, to: &PoseMap, w: f32) {
    let mut touched: Vec<NodeId> = from
        .translations
        .keys()
        .chain(from.rotations.keys())
        .chain(from.scales.keys())
        .chain(to.translations.keys())
        .chain(to.rotations.keys())
        .chain(to.scales.keys())
        .copied()
        .collect();
    touched.sort_unstable();
    touched.dedup();
    for id in touched {
        let Some(mut tf) = scene.node_transform(id) else { continue };
        match (from.translations.get(&id), to.translations.get(&id)) {
            (Some(&a), Some(&b)) => tf.translation = a.lerp(b, w),
            (None, Some(&b)) => tf.translation = tf.translation.lerp(b, w),
            (Some(&a), None) => tf.translation = a.lerp(tf.translation, w),
            (None, None) => {}
        }
        match (from.rotations.get(&id), to.rotations.get(&id)) {
            (Some(&a), Some(&b)) => tf.rotation = a.slerp(b, w),
            (None, Some(&b)) => tf.rotation = tf.rotation.slerp(b, w),
            (Some(&a), None) => tf.rotation = a.slerp(tf.rotation, w),
            (None, None) => {}
        }
        match (from.scales.get(&id), to.scales.get(&id)) {
            (Some(&a), Some(&b)) => tf.scale = a.lerp(b, w),
            (None, Some(&b)) => tf.scale = tf.scale.lerp(b, w),
            (Some(&a), None) => tf.scale = a.lerp(tf.scale, w),
            (None, None) => {}
        }
        scene.set_transform(id, tf);
    }

    let mut morph_nodes: Vec<NodeId> = from.morphs.keys().chain(to.morphs.keys()).copied().collect();
    morph_nodes.sort_unstable();
    morph_nodes.dedup();
    for id in morph_nodes {
        let a = from.morphs.get(&id);
        let b = to.morphs.get(&id);
        let len = a.map_or(0, Vec::len).max(b.map_or(0, Vec::len));
        let mut blended = Vec::with_capacity(len);
        for i in 0..len {
            let va = a.and_then(|v| v.get(i).copied()).unwrap_or(0.0);
            let vb = b.and_then(|v| v.get(i).copied()).unwrap_or(0.0);
            blended.push(va + (vb - va) * w);
        }
        scene.set_morph_weights(id, blended);
    }
}

fn find_keyframe_segment(times: &[f32], time: f32) -> (usize, usize, f32, f32) {
    let n = times.len();
    if n <= 1 || time <= times[0] {
        return (0, 0, 0.0, 0.0);
    }
    if time >= times[n - 1] {
        return (n - 1, n - 1, 0.0, 0.0);
    }
    let idx = times.partition_point(|&t| t <= time);
    let i0 = idx.saturating_sub(1);
    let i1 = idx.min(n - 1);
    let dt = (times[i1] - times[i0]).max(1e-6);
    let t = ((time - times[i0]) / dt).clamp(0.0, 1.0);
    (i0, i1, t, dt)
}

fn sample_vec3(vals: &[Vec3], interp: Interpolation, i0: usize, i1: usize, t: f32, dt: f32) -> Option<Vec3> {
    if vals.is_empty() {
        return None;
    }
    match interp {
        Interpolation::Step => vals.get(i0).copied(),
        Interpolation::Linear => {
            let a = *vals.get(i0)?;
            let b = *vals.get(i1).unwrap_or(&a);
            Some(a.lerp(b, t))
        }
        Interpolation::CubicSpline => {
            let base0 = i0 * 3;
            let base1 = i1 * 3;
            let v0 = *vals.get(base0 + 1)?;
            if i0 == i1 || base1 + 1 >= vals.len() {
                return Some(v0);
            }
            let out0 = vals[base0 + 2];
            let in1 = vals[base1];
            let v1 = vals[base1 + 1];
            let (h00, h10, h01, h11) = hermite_basis(t);
            Some(v0 * h00 + out0 * (dt * h10) + v1 * h01 + in1 * (dt * h11))
        }
    }
}

fn sample_quat(vals: &[Quat], interp: Interpolation, i0: usize, i1: usize, t: f32, dt: f32) -> Option<Quat> {
    if vals.is_empty() {
        return None;
    }
    match interp {
        Interpolation::Step => vals.get(i0).copied().map(Quat::normalize),
        Interpolation::Linear => {
            let a = *vals.get(i0)?;
            let b = *vals.get(i1).unwrap_or(&a);
            Some(a.slerp(b, t))
        }
        Interpolation::CubicSpline => {
            let base0 = i0 * 3;
            let base1 = i1 * 3;
            let v0 = *vals.get(base0 + 1)?;
            if i0 == i1 || base1 + 1 >= vals.len() {
                return Some(v0.normalize());
            }
            let out0 = vals[base0 + 2];
            let in1 = vals[base1];
            let v1 = vals[base1 + 1];
            let (h00, h10, h01, h11) = hermite_basis(t);
            Some(
                Quat::from_xyzw(
                    v0.x * h00 + out0.x * (dt * h10) + v1.x * h01 + in1.x * (dt * h11),
                    v0.y * h00 + out0.y * (dt * h10) + v1.y * h01 + in1.y * (dt * h11),
                    v0.z * h00 + out0.z * (dt * h10) + v1.z * h01 + in1.z * (dt * h11),
                    v0.w * h00 + out0.w * (dt * h10) + v1.w * h01 + in1.w * (dt * h11),
                )
                .normalize(),
            )
        }
    }
}

fn sample_weights(
    vals: &[f32],
    stride: usize,
    interp: Interpolation,
    i0: usize,
    i1: usize,
    t: f32,
    dt: f32,
) -> Option<Vec<f32>> {
    if vals.len() < stride {
        return None;
    }
    let mut out = vec![0.0_f32; stride];
    match interp {
        Interpolation::Step => {
            let start = i0 * stride;
            if start + stride > vals.len() {
                return None;
            }
            out.copy_from_slice(&vals[start..start + stride]);
        }
        Interpolation::Linear => {
            let s0 = i0 * stride;
            let s1 = i1 * stride;
            if s0 + stride > vals.len() {
                return None;
            }
            let b_slice = if s1 + stride <= vals.len() { &vals[s1..s1 + stride] } else { &vals[s0..s0 + stride] };
            for k in 0..stride {
                out[k] = vals[s0 + k] + (b_slice[k] - vals[s0 + k]) * t;
            }
        }
        Interpolation::CubicSpline => {
            let b0 = i0 * 3 * stride;
            let b1 = i1 * 3 * stride;
            if b0 + 2 * stride > vals.len() {
                return None;
            }
            if i0 == i1 || b1 + 2 * stride > vals.len() {
                out.copy_from_slice(&vals[b0 + stride..b0 + 2 * stride]);
                return Some(out);
            }
            let (h00, h10, h01, h11) = hermite_basis(t);
            for k in 0..stride {
                let v0 = vals[b0 + stride + k];
                let out0 = vals[b0 + 2 * stride + k];
                let in1 = vals[b1 + k];
                let v1 = vals[b1 + stride + k];
                out[k] = v0 * h00 + out0 * (dt * h10) + v1 * h01 + in1 * (dt * h11);
            }
        }
    }
    Some(out)
}

#[inline]
fn hermite_basis(t: f32) -> (f32, f32, f32, f32) {
    let t2 = t * t;
    let t3 = t2 * t;
    (2.0 * t3 - 3.0 * t2 + 1.0, t3 - 2.0 * t2 + t, -2.0 * t3 + 3.0 * t2, t3 - t2)
}

/// 动画播放器每帧推进一次；在播时视口连续出帧
impl FrameDriver for AnimationPlayer {
    fn advance(&mut self, scene: &Scene3D, _camera: &OrbitCamera, dt: f32, _elapsed: f32) -> bool {
        let playing = self.is_playing();
        let _ = AnimationPlayer::advance(self, dt, scene);
        playing
    }
}

impl Renderer3D {
    /// 每帧推进这个动画播放器（同 [`Renderer3D::with_driver`]）
    pub fn with_animation(self, player: AnimationPlayer) -> Self {
        self.with_driver(player)
    }
}

impl Viewport3D {
    /// 每帧推进这个动画播放器；在播时视口连续出帧，暂停或播完后不再出帧
    pub fn animation(self, player: AnimationPlayer) -> Self {
        let probe = player.clone();
        self.driver(player).active_while(move || probe.is_playing())
    }
}
