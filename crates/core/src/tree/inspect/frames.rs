//! 每帧主线程分段的耗时、为什么布局。开发工具的时间线开着时才记。
//!
//! 分段：两帧之间处理输入（事件和处理器里的信号、副作用）、收后台线程交回的结果、动画、布局、绘制、
//! 写回信号（滚动偏移、测量结果……和它们触发的副作用）、交给渲染线程和系统（无障碍、输入法、指针形状）。
//! 布局的原因在布局状态里记（改了样式、内容的大小变了、子元素变了、窗口大小变了），只记前几个。

mod geometry;

use std::collections::VecDeque;
use std::time::Duration;

use super::repaints::PaintReason;
use super::{Tree, raw};
use crate::tree::{FrameStats, NodeId};

/// 帧记录最多留这么多（工具一直没来取时丢掉最早的）
const MAX_FRAMES: usize = 600;
/// 一帧最多记几个布局的原因
pub(in crate::tree) const MAX_CAUSES: usize = 8;

/// 主线程上的一帧
#[derive(Clone, Debug, PartialEq)]
pub struct FramePhases {
    /// 这一帧的宿主时刻（显示链接给的预计上屏时刻，统一时钟的秒数）：和渲染线程的一帧按它对上
    pub time: f64,
    /// 这一帧主线程一共用的（不含两帧之间处理输入的）
    pub total: Duration,
    /// 上一帧之后处理输入用的：事件、处理器和它们触发的副作用
    pub input: Duration,
    /// 收后台线程交回的结果（解码好的图片、读好的文件）
    pub tasks: Duration,
    /// 推进动画
    pub animate: Duration,
    /// 布局
    pub layout: Duration,
    /// 生成显示列表
    pub paint: Duration,
    /// 写回信号和它们触发的副作用、滚动、画布
    pub effects: Duration,
    /// 交给渲染线程和系统：无障碍、输入法、指针形状
    pub submit: Duration,
    /// 重新布局了
    pub laid_out: bool,
    /// 显示列表变了
    pub repainted: bool,
    /// 图元数
    pub quads: u32,
    /// 合成层数
    pub layers: u32,
    /// 这一帧结束时还在动的动画数
    pub animations: u32,
    /// 为什么布局（布局了才有）
    pub layout_reason: Option<LayoutReason>,
    /// 为什么重画、是整份重建还是只补了几块（显示列表变了才有）
    pub paint_reason: Option<PaintReason>,
    /// 主线程帧结束时的布局，只有主动跟踪时才记录。
    pub geometry: Option<geometry::Snapshot>,
}

/// 为什么布局
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutReason {
    /// 前几个原因
    pub causes: Vec<LayoutCause>,
    /// 原因一共有几个（只记了前几个）
    pub total_causes: u32,
    /// 布局时重新量了几个带内容的元素（文字、图片……没变的用缓存）
    pub measured: u32,
}

/// 一个布局的原因
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutCause {
    /// 哪个元素；窗口大小变了这类不属于元素的是 `None`
    pub node: Option<u64>,
    /// 元素显示的名字
    pub label: String,
    /// 原因
    pub why: &'static str,
}

/// 布局状态里记的原因（布局节点还没换成元素）
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::tree) enum Why {
    Style,
    Content,
    Children,
    Viewport,
    Other,
}

impl Why {
    fn text(self) -> &'static str {
        match self {
            Self::Style => "布局的属性变了",
            Self::Content => "内容的大小变了",
            Self::Children => "子元素变了",
            Self::Viewport => "窗口大小变了",
            Self::Other => "重新布局",
        }
    }
}

/// 布局状态里一帧的原因（`tree/layout.rs` 记）
#[derive(Default)]
pub(in crate::tree) struct Causes {
    pub(in crate::tree) on: bool,
    pub(in crate::tree) list: Vec<(Option<crate::layout_types::NodeId>, Why)>,
    pub(in crate::tree) total: u32,
    pub(in crate::tree) measured: u32,
}

impl Causes {
    #[inline]
    pub(in crate::tree) fn note(&mut self, node: Option<crate::layout_types::NodeId>, why: Why) {
        if !self.on {
            return;
        }
        self.total += 1;
        if self.list.len() < MAX_CAUSES && !self.list.contains(&(node, why)) {
            self.list.push((node, why));
        }
    }

    fn take(&mut self) -> (Vec<(Option<crate::layout_types::NodeId>, Why)>, u32, u32) {
        (std::mem::take(&mut self.list), std::mem::take(&mut self.total), std::mem::take(&mut self.measured))
    }
}

#[derive(Default)]
pub(in crate::tree) struct Log {
    watched: Option<NodeId>,
    on: bool,
    /// 上一帧之后处理输入用的
    input: Duration,
    /// 这一帧到目前为止推进动画用的（一次推进可能做几遍帧）
    animate: Duration,
    /// 这一帧的布局原因（几遍帧合在一起）
    reason: Option<LayoutReason>,
    /// 这一帧为什么重画（几遍帧合在一起）
    paint: Option<PaintReason>,
    frames: VecDeque<FramePhases>,
}

impl Log {
    pub(super) fn set_on(&mut self, on: bool) {
        self.on = on;
        if !on {
            self.frames.clear();
            self.reason = None;
            self.paint = None;
        }
    }

    pub(super) fn on(&self) -> bool {
        self.on
    }

    /// 一次绘制的原因：一帧里绘制了几遍时合在一起（有一遍整份重建了就算整份重建）
    pub(super) fn note_paint(&mut self, reason: PaintReason) {
        let Some(merged) = self.paint.as_mut() else {
            self.paint = Some(reason);
            return;
        };
        merged.rebuilt |= reason.rebuilt;
        merged.total_causes += reason.total_causes;
        for cause in reason.causes {
            if merged.causes.len() < MAX_CAUSES && !merged.causes.contains(&cause) {
                merged.causes.push(cause);
            }
        }
    }

    pub(super) fn take(&mut self) -> Vec<FramePhases> {
        self.frames.drain(..).collect()
    }
}

/// 一帧在窗口里的几段（`host.rs` 量）
pub(crate) struct FrameTimes {
    pub(crate) time: f64,
    pub(crate) total: Duration,
    pub(crate) tasks: Duration,
    pub(crate) advance: Duration,
}

impl Tree {
    // 帧会进入历史记录。未命名元素用编号，不把正文摘要写入布局和重画原因。
    pub(super) fn frame_label(&self, id: NodeId) -> String {
        self.nodes.name(id).map_or_else(|| format!("#{}", raw(id)), |name| format!("#{name}"))
    }

    /// 处理了一次输入，用了 `took`
    pub(crate) fn note_input(&mut self, took: Duration) {
        if self.inspector.frames.on {
            self.inspector.frames.input += took;
        }
    }

    /// 一遍帧推进动画用了 `took`
    pub(in crate::tree) fn note_animate(&mut self, took: Duration) {
        if self.inspector.frames.on {
            self.inspector.frames.animate += took;
        }
    }

    /// 布局做完：取走布局状态记的原因，布局节点换成元素（重画的原因里"重新布局了"指的就是它们）
    pub(in crate::tree) fn note_layout(&mut self) {
        if !self.layout.causes.on {
            return;
        }
        let (list, total, measured) = self.layout.causes.take();
        // 布局节点换成元素：扫一遍节点（只在记帧、这一帧布局了时）
        let mut owners: Vec<(crate::layout_types::NodeId, NodeId)> = Vec::new();
        if list.iter().any(|(node, _)| node.is_some()) {
            for id in self.nodes.keys() {
                let layout = self.nodes[id].layout;
                if list.iter().any(|(node, _)| *node == Some(layout)) {
                    owners.push((layout, id));
                }
            }
        }
        let causes = list
            .into_iter()
            .map(|(node, why)| {
                let owner = node.and_then(|n| owners.iter().find(|(l, _)| *l == n).map(|(_, id)| *id));
                LayoutCause { node: owner.map(raw), label: owner.map_or_else(|| "窗口".to_owned(), |id| self.frame_label(id)), why: why.text() }
            })
            .collect();
        self.inspector.layout_nodes = owners.iter().map(|(_, id)| *id).collect();
        if !self.inspector.frames.on {
            return;
        }
        let reason = self.inspector.frames.reason.get_or_insert(LayoutReason { causes: Vec::new(), total_causes: 0, measured: 0 });
        reason.causes.extend::<Vec<LayoutCause>>(causes);
        reason.causes.truncate(MAX_CAUSES);
        reason.total_causes += total;
        reason.measured += measured;
    }

    /// 一帧结束：记下这一帧
    pub(crate) fn note_frame(&mut self, stats: &FrameStats, times: FrameTimes) {
        let geometry = self.inspector.frames.watched
            .filter(|_| self.inspector.frames.on)
            .and_then(|id| self.layout_snapshot(id));
        let log = &mut self.inspector.frames;
        if !log.on {
            return;
        }
        let input = std::mem::take(&mut log.input);
        let animate = std::mem::take(&mut log.animate);
        let reason = log.reason.take();
        let paint = log.paint.take();
        let effects = times.advance.saturating_sub(animate + stats.layout_time + stats.paint_time);
        let submit = times.total.saturating_sub(times.tasks + times.advance);
        if log.frames.len() >= MAX_FRAMES {
            log.frames.pop_front();
        }
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        log.frames.push_back(FramePhases {
            geometry,
            time: times.time,
            total: times.total,
            input,
            tasks: times.tasks,
            animate,
            layout: stats.layout_time,
            paint: stats.paint_time,
            effects,
            submit,
            laid_out: stats.laid_out,
            repainted: stats.repainted,
            quads: count(stats.quads),
            layers: count(stats.layers),
            animations: count(stats.animations),
            layout_reason: reason.filter(|_| stats.laid_out),
            paint_reason: paint.filter(|_| stats.repainted),
        });
    }
}
