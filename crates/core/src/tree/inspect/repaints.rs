//! 为什么重画、哪些元素是合成层。开发工具开着记录时才记（时间线、应用里闪一下、元素树里的热点）。
//!
//! 主线程每帧要么只补几块图元（颜色、圆角、边框、一层外投影、半透明元素的透明度变了：`tree/patch.rs`），
//! 要么整份重建显示列表（别的属性、内容、布局变了）；合成层上的变换、透明度的动画在渲染线程上推进，主线程不用重画。
//! 绘制前记下原因（`tree/paint.rs` 的 [`PaintWhy`]），一次绘制完取走：进这一帧的记录、记进最近一秒的热点、
//! 工具要闪一下时交给画框的（`highlight.rs`）。
//!
//! 合成层的原因不存：按元素此刻的样子现算，和生成显示列表时判断要不要给它一层的条件一样（`tree/walk.rs`）。

use std::collections::{HashMap, VecDeque};

use super::frames::MAX_CAUSES;
use super::{Tree, raw};
use crate::compositor::is_compositor;
use crate::property::PropId;
use crate::tree::NodeId;
use crate::tree::paint::PaintWhy;

/// 热点留多久（秒）：元素树里标的是最近这么久里重画了几次
pub(super) const HEAT_WINDOW: f64 = 1.0;
/// 热点最多记这么多条
const MAX_HEAT: usize = 2048;

/// 一帧里显示列表为什么变了
#[derive(Clone, Debug, PartialEq)]
pub struct PaintReason {
    /// 整份重建了；假的是只补了几块图元
    pub rebuilt: bool,
    /// 前几个原因（补的时候是补了的元素和属性）
    pub causes: Vec<PaintCause>,
    /// 原因一共有几个
    pub total_causes: u32,
}

/// 一个重画的原因
#[derive(Clone, Debug, PartialEq)]
pub struct PaintCause {
    /// 哪个元素；重新布局了、不属于元素的是 `None`
    pub node: Option<u64>,
    /// 元素显示的名字
    pub label: String,
    /// 变了的属性
    pub property: Option<&'static str>,
    /// 原因
    pub why: &'static str,
    /// 能补的改动：只补了几块的帧里是补了的；整份重建的帧里它不是重建的原因（别的原因要整份重建，顺带画了）
    pub patch: bool,
}

impl PaintCause {
    /// 开发工具自己画的框引起的
    pub fn is_from_inspector(&self) -> bool {
        self.why == PaintWhy::Inspector.text()
    }
}

impl PaintReason {
    /// 只是开发工具画框、闪一下引起的整份重建（顺带画了的能补的改动不算）
    pub fn is_inspector_only(&self) -> bool {
        self.rebuilt && self.causes.iter().any(PaintCause::is_from_inspector) && self.causes.iter().all(|c| c.is_from_inspector() || c.patch)
    }
}

impl PaintWhy {
    pub(super) fn text(self) -> &'static str {
        match self {
            Self::Property(_) => "属性变了",
            Self::Unpatchable(_) => "属性变了，这一次补不了",
            Self::Layout => "重新布局了",
            Self::Content => "内容变了",
            Self::Focus => "焦点换了",
            Self::Overlay => "浮层开关、挪了",
            Self::Exit => "退场结束",
            Self::Layer => "成了合成层",
            Self::Scroll => "滚动条、露出来的部分",
            Self::Effects => "裁剪、着色器、效果变了",
            Self::Inspector => "开发工具画框",
        }
    }

    fn property(self) -> Option<PropId> {
        match self {
            Self::Property(p) | Self::Unpatchable(p) => Some(p),
            _ => None,
        }
    }
}

/// 最近重画过的元素：时刻、元素、整份重建（假的是补）
#[derive(Default)]
pub(super) struct Heat {
    list: VecDeque<(f64, NodeId, bool)>,
}

impl Heat {
    fn note(&mut self, time: f64, id: NodeId, rebuilt: bool) {
        if self.list.len() >= MAX_HEAT {
            self.list.pop_front();
        }
        self.list.push_back((time, id, rebuilt));
    }

    /// 最近 [`HEAT_WINDOW`] 秒里每个元素引起的整份重建、补了几次
    pub(super) fn counts(&self, now: f64) -> HashMap<NodeId, [u16; 2]> {
        let mut counts: HashMap<NodeId, [u16; 2]> = HashMap::new();
        for &(time, node, rebuilt) in self.list.iter().rev() {
            if now - time > HEAT_WINDOW {
                break;
            }
            let count = &mut counts.entry(node).or_default()[usize::from(!rebuilt)];
            *count = count.saturating_add(1);
        }
        counts
    }

    pub(super) fn clear(&mut self) {
        self.list.clear();
    }
}

impl Tree {
    /// 要不要记重画的原因：时间线在记帧、应用里要闪一下、元素树要标热点
    pub(super) fn refresh_noting(&mut self) {
        let on = self.inspector.frames.on() || self.inspector.highlight.wants_flashes() || self.inspector.heat_on;
        if on != self.paint.noting() {
            self.paint.set_noting(on);
            if !on {
                self.inspector.heat.clear();
            }
        }
        self.layout.causes.on = on;
    }

    /// 一次绘制完（`rebuilt` 为假是只补了几块）：记进这一帧、热点，要闪一下的交给画框的。
    ///
    /// 整份重建时，要重建的原因标红；能补的改动顺带画了，标绿（不是原因）。没有要重建的原因、只有能补的改动却整份重建了，
    /// 是这一次补不了，它们就是原因。只因为开发工具画框整份重建的，能补的改动照样算补
    pub(in crate::tree) fn note_paint(&mut self, rebuilt: bool) {
        let Some(note) = self.paint.take_note(rebuilt) else { return };
        let layout_nodes = std::mem::take(&mut self.inspector.layout_nodes);
        let failed = note.rebuilt && note.rebuild.is_empty() && !note.patched.is_empty();
        // 应用自己要整份重建（不算开发工具画框）
        let real = failed || note.rebuild.iter().any(|&(_, why)| why != PaintWhy::Inspector);
        let mut nodes: Vec<(NodeId, bool)> = Vec::new();
        for &(node, why) in &note.rebuild {
            match (node, why) {
                (_, PaintWhy::Inspector) => {}
                // 重新布局引起的：引起布局的那些元素
                (_, PaintWhy::Layout) => nodes.extend(layout_nodes.iter().map(|&id| (id, true))),
                (Some(id), _) => nodes.push((id, true)),
                (None, _) => {}
            }
        }
        nodes.extend(note.patched.iter().map(|&(id, _)| (id, failed)));
        if !nodes.is_empty() || real {
            let now = self.anim.host();
            for &(id, rebuilt) in &nodes {
                self.inspector.heat.note(now, id, rebuilt);
            }
            if self.inspector.highlight.wants_flashes() {
                self.inspector.highlight.flash(&nodes, real, now);
            }
        }
        if !self.inspector.frames.on() {
            return;
        }
        let cause = |node: Option<NodeId>, why: PaintWhy, patch: bool| PaintCause {
            node: node.filter(|&id| self.nodes.contains_key(id)).map(raw),
            label: node.filter(|&id| self.nodes.contains_key(id)).map_or_else(String::new, |id| self.frame_label(id)),
            property: why.property().map(|p| p.metadata().name),
            why: why.text(),
            patch,
        };
        let mut causes: Vec<PaintCause> = note.rebuild.iter().map(|&(node, why)| cause(node, why, false)).collect();
        for &(id, p) in &note.patched {
            if causes.len() >= MAX_CAUSES {
                break;
            }
            let why = match p {
                None => PaintWhy::Content,
                Some(p) if failed => PaintWhy::Unpatchable(p),
                Some(p) => PaintWhy::Property(p),
            };
            causes.push(cause(Some(id), why, !failed));
        }
        self.inspector.frames.note_paint(PaintReason { rebuilt: note.rebuilt, causes, total_causes: note.total });
    }

    /// 元素为什么是合成层（不是时 `None`）：和生成显示列表时判断要不要给它一层的条件一样
    pub(super) fn layer_reason(&self, id: NodeId) -> Option<String> {
        let node = self.nodes.get(id)?;
        let paint = &node.paint;
        let mut reasons: Vec<String> = Vec::new();
        if node.layer {
            let declared: Vec<&str> = node.animations.iter().filter(|s| is_compositor(s.property)).map(|s| s.property.metadata().name).collect();
            if !declared.is_empty() {
                reasons.push(format!("声明了 {} 动画", declared.join("、")));
            } else if node.animations.iter().any(|s| s.property == PropId::LAYOUT_POSITION) {
                reasons.push("布局位置的过渡".to_owned());
            } else if node.scrolled {
                reasons.push("滚动的内容".to_owned());
            } else if self.overlays.hosts().any(|h| self.nodes.get(h).is_some_and(|n| n.children.first() == Some(&id))) {
                reasons.push("浮层".to_owned());
            } else if node.motion & crate::tree::timeline::TAKEN != 0 {
                reasons.push("时间线在动它".to_owned());
            } else if self.has_exit(id) {
                reasons.push("退场动画".to_owned());
            } else {
                reasons.push("拖放的预览".to_owned());
            }
        }
        if let Some(extra) = node.extra.as_deref().filter(|e| e.needs_layer()) {
            reasons.push(if extra.flight().is_some() { "共享元素在飞" } else if extra.backface_hidden && !extra.has_rotation() { "背面不可见" } else { "3D 旋转" }.to_owned());
        }
        if paint.blur > 0.0 {
            reasons.push("模糊".to_owned());
        }
        if let Some(effects) = paint.effects.as_deref() {
            reasons.push(if effects.cache { "缓存成纹理" } else if effects.forces_group() { "混合模式、遮罩" } else { "滤镜" }.to_owned());
        }
        if paint.opacity < 1.0 && paint.opacity > 0.0 {
            reasons.push("半透明".to_owned());
        }
        (!reasons.is_empty()).then(|| reasons.join(" · "))
    }
}
