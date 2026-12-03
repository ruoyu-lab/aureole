//! 动画的记录：属性动画每次开始（改了目标）时记下起点、终点、曲线和开始的时刻，连同那一刻的轨道（复制一份）。
//! 曲线按复制的轨道算（和屏幕上的一样，弹簧带着打断时的速度），不是逐帧记下来的值。
//! 正在动的一直留着；放完的、被打断的留最近 [`MAX_FINISHED`] 条。
//!
//! 从头再放：轨道回到起点、按（可能换过的）曲线奔向终点，从此刻开始。合成层上的动画把新轨道交给渲染线程。

use std::collections::VecDeque;

use animation::{Curve, CurveTrack, MAX_COMPONENTS, Track};

use super::{Tree, raw};
use crate::compositor::{LayerTrack, is_compositor};
use crate::property::{PropId, PropertyValue};
use crate::tree::{NodeId, layer_key};

/// 放完的最多留这么多条
const MAX_FINISHED: usize = 64;

/// 一段动画
#[derive(Clone, Debug, PartialEq)]
pub struct InspectedAnimation {
    /// 编号：从头再放、取曲线用它认
    pub seq: u64,
    /// 元素的编号
    pub node: u64,
    /// 元素显示的名字
    pub label: String,
    /// 属性名
    pub property: &'static str,
    /// 曲线
    pub curve: Curve,
    /// 起点，写成文字
    pub from: String,
    /// 终点，写成文字
    pub to: String,
    /// 开始的时刻（动画时间，秒）
    pub start: f64,
    /// 停下的时刻（动画时间，秒）；一直在动的（循环的补间）是 `None`
    pub end: Option<f64>,
    /// 开始的时刻（宿主时间：统一时钟的秒数，和事件、帧的时刻对得上）
    pub host_start: f64,
    /// 还在动
    pub running: bool,
    /// 被后来的目标打断了（之后是另一段）
    pub interrupted: bool,
    /// 合成层上的变换、透明度：渲染线程推进
    pub compositor: bool,
}

/// 一段动画按曲线算出来的值
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationCurve {
    /// (时刻, 值)：时刻是动画时间（秒），值是第一个分量（颜色是进度）
    pub points: Vec<(f64, f32)>,
    /// 值的范围：最小、最大（画图用）
    pub range: [f32; 2],
}

struct Entry {
    seq: u64,
    node: NodeId,
    property: PropId,
    curve: Curve,
    /// 开始那一刻的轨道
    track: CurveTrack,
    start: f64,
    /// 开始时的宿主时刻
    host: f64,
    from: Vec<f32>,
    to: Vec<f32>,
    /// 按进度混合两端的（渐变、几层投影、滤镜）：起点、终点是两端的值
    mix: Option<(String, String)>,
    interrupted: bool,
}

#[derive(Default)]
pub(in crate::tree) struct Log {
    next: u64,
    entries: VecDeque<Entry>,
}

impl Log {
    /// 一段动画开始了：同一个元素同一个属性上之前的那段算被打断
    fn push(&mut self, mut entry: Entry, now: f64) {
        for old in self.entries.iter_mut().filter(|e| e.node == entry.node && e.property == entry.property && !e.interrupted) {
            if old.track.end().is_none_or(|end| end > now) {
                old.interrupted = true;
            }
        }
        self.next += 1;
        entry.seq = self.next;
        self.entries.push_back(entry);
        // 只留最近的一些（正在动的不算在里面，它们本来就是最近的）
        if self.entries.len() > MAX_FINISHED * 2 {
            let excess = self.entries.len() - MAX_FINISHED;
            self.entries.drain(..excess);
        }
    }
}

/// 分量写成文字：一个分量是数，四个是颜色
fn text(property: PropId, values: &[f32]) -> String {
    let value = PropertyValue::from_components(property, values);
    match value {
        PropertyValue::Float(v) => crate::property::text::number(v),
        PropertyValue::Color(c) => crate::property::text::color(c),
        other => format!("{other:?}"),
    }
}

impl Tree {
    /// 属性动画开始（`tree/anim.rs` 改目标时）：`track` 是改了目标以后的轨道
    pub(in crate::tree) fn note_animation(&mut self, id: NodeId, property: PropId, track: &CurveTrack, now: f64, from: &[f32]) {
        let entry = Entry {
            seq: 0,
            node: id,
            property,
            curve: track.curve(),
            track: track.clone(),
            start: now,
            host: crate::clock::host_now(),
            from: from.to_vec(),
            to: track.target().to_vec(),
            mix: None,
            interrupted: false,
        };
        self.inspector.motion.push(entry, now);
    }

    /// 按进度混合两端的动画开始（渐变、几层投影、滤镜）
    pub(in crate::tree) fn note_mix(&mut self, id: NodeId, property: PropId, track: &CurveTrack, now: f64, from: &PropertyValue, to: &PropertyValue) {
        let format = |v: &PropertyValue| match v {
            PropertyValue::Float(v) => crate::property::text::number(*v),
            PropertyValue::Color(c) => crate::property::text::color(*c),
            PropertyValue::Gradient(g) => {
                let mut out = String::new();
                g.write_text(&mut out);
                out
            }
            PropertyValue::Shadows(s) => {
                let mut out = String::new();
                s.write_text(&mut out);
                out
            }
            PropertyValue::Filter(f) => {
                let mut out = String::new();
                f.write_text(&mut out);
                out
            }
            other => format!("{other:?}"),
        };
        let entry = Entry {
            seq: 0,
            node: id,
            property,
            curve: track.curve(),
            track: track.clone(),
            start: now,
            host: crate::clock::host_now(),
            from: vec![0.0],
            to: vec![1.0],
            mix: Some((format(from), format(to))),
            interrupted: false,
        };
        self.inspector.motion.push(entry, now);
    }

    pub(super) fn inspect_animations(&self, node: Option<NodeId>) -> Vec<InspectedAnimation> {
        let now = self.anim.time();
        self.inspector
            .motion
            .entries
            .iter()
            .filter(|e| node.is_none_or(|n| n == e.node))
            .filter(|e| self.nodes.contains_key(e.node))
            .map(|e| {
                let end = e.track.end();
                let moving = self.nodes.get(e.node).is_some_and(|n| n.animations.iter().any(|s| s.property == e.property && s.queued));
                let (from, to) = match &e.mix {
                    Some((from, to)) => (from.clone(), to.clone()),
                    None => (text(e.property, &e.from), text(e.property, &e.to)),
                };
                InspectedAnimation {
                    seq: e.seq,
                    node: raw(e.node),
                    label: self.inspect_label(e.node),
                    property: e.property.name(),
                    curve: e.curve,
                    from,
                    to,
                    start: e.start,
                    end,
                    host_start: e.host,
                    running: moving && !e.interrupted && end.is_none_or(|end| end > now),
                    interrupted: e.interrupted,
                    compositor: self.nodes.get(e.node).is_some_and(|n| n.layer) && is_compositor(e.property),
                }
            })
            .collect()
    }

    pub(super) fn animation_curve(&self, seq: u64, samples: usize) -> Option<AnimationCurve> {
        let e = self.inspector.motion.entries.iter().find(|e| e.seq == seq)?;
        // 一直在动的（循环）画两秒
        let end = e.track.end().unwrap_or(e.start + 2.0).max(e.start + 1e-3);
        let samples = samples.clamp(2, 512);
        let mut out = [0.0; MAX_COMPONENTS];
        let mut range = [f32::INFINITY, f32::NEG_INFINITY];
        let points = (0..samples)
            .map(|i| {
                let t = e.start + (end - e.start) * i as f64 / (samples - 1) as f64;
                e.track.sample(t, &mut out);
                range = [range[0].min(out[0]), range[1].max(out[0])];
                (t, out[0])
            })
            .collect();
        Some(AnimationCurve { points, range })
    }

    /// 从头再放一遍：轨道回到起点、奔向终点，从此刻开始；`curve` 给了时先换成它（之后这个属性的过渡都用它）
    pub(super) fn replay_animation(&mut self, seq: u64, curve: Option<Curve>) -> Result<(), String> {
        let (id, property, from, to, mixing) = {
            let e = self.inspector.motion.entries.iter().find(|e| e.seq == seq).ok_or("这段动画的记录已经没了")?;
            (e.node, e.property, e.from.clone(), e.to.clone(), e.mix.is_some())
        };
        let now = self.anim.now();
        let node = self.nodes.get_mut(id).ok_or("元素已经卸载了")?;
        let index = node.animations.iter().position(|s| s.property == property).ok_or("元素上已经没有这个属性的过渡")?;
        let slot = &mut node.animations[index];
        if let Some(curve) = curve {
            slot.curve = curve;
        }
        if mixing != slot.mix.is_some() {
            return Err("这个属性后来换了一种过渡，没法从头放".to_owned());
        }
        let mut track = CurveTrack::new(slot.curve, &from, property.tolerance());
        track.retarget(now, &to);
        slot.track = Some(track.clone());
        let layer = node.layer;
        if !slot.queued {
            slot.queued = true;
            self.anim.queue(id, index);
        }
        if layer && is_compositor(property) {
            self.commit.track(LayerTrack::new(layer_key(id), property, track.clone()));
        }
        self.note_animation(id, property, &track, now, &from);
        Ok(())
    }
}

/// 一个属性此刻的值的分量（改目标前从轨道读）
pub(in crate::tree) fn sample_now(track: &CurveTrack, now: f64) -> Vec<f32> {
    let mut out = [0.0; MAX_COMPONENTS];
    track.sample(now, &mut out);
    out[..track.len()].to_vec()
}
