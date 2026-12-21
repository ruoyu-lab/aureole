//! 布局位置相对父节点，包含取整，不含滚动和合成层变换。不读取名称、文本或信号值。
use super::super::{SourceLine, TreeInspector, node_id, raw};
use crate::layout_types::{Dimension, FlexDirection};
use crate::tree::{NodeId, Tree};

const SIBLINGS: usize = crate::tree::layout::LayoutState::TRACKED_SIBLINGS;

/// 一次局部采样，目标在首位。
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// 父节点（根元素没有父节点）。
    pub parent: Option<u64>,
    /// 没有采集的同级节点数。
    pub omitted: usize,
    /// 目标、父节点和同级节点。
    pub boxes: Vec<LayoutBox>,
}

/// 一帧里的节点布局。
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutBox {
    /// 带代际的节点编号。
    pub id: u64,
    /// 左、上、宽、高。
    pub rect: [f32; 4],
    /// 当前样式中的宽和高。
    pub size: [String; 2],
    /// 主轴起始尺寸。
    pub basis: String,
    /// 弹性增长、收缩系数。
    pub factors: [f32; 2],
    /// 是否按横向分配。
    pub row: bool,
    /// 主轴实际分配前后（取整之前），未经过分配时留空。
    pub allocation: Option<[f32; 2]>,
    /// 创建位置。
    pub source: Option<SourceLine>,
}

fn dimension(d: Dimension) -> String {
    match d {
        Dimension::Auto => "auto".into(),
        Dimension::MinContent => "min-content".into(),
        Dimension::MaxContent => "max-content".into(),
        Dimension::Length(v) => v.to_string(),
        Dimension::Percent(v) => format!("{}%", v * 100.),
        Dimension::Calc(_) => "calc(…)".into(),
    }
}

impl TreeInspector {
    /// 仅在时间线开启时调用。传入空值停止跟踪，不触发布局或额外帧。
    pub fn watch_layout(&self, target: Option<u64>) {
        let mut tree = self.0.borrow_mut();
        let id = target
            .map(node_id)
            .filter(|id| tree.nodes.get(*id).is_some());
        tree.inspector.frames.watched = id;
        let layout = id.map(|id| tree.nodes[id].layout);
        tree.layout.watch_flex(layout);
    }
}

impl Tree {
    pub(super) fn layout_snapshot(&self, id: NodeId) -> Option<Snapshot> {
        let parent = self.nodes.get(id)?.parent;
        let siblings = parent.map(|p| &self.nodes[p].children);
        let mut boxes = Vec::with_capacity(siblings.map_or(1, |s| s.len().min(SIBLINGS + 1) + 1));
        for key in std::iter::once(id).chain(parent).chain(
            siblings
                .into_iter()
                .flat_map(|s| s.iter().copied())
                .filter(|k| *k != id)
                .take(SIBLINGS),
        ) {
            let node = &self.nodes[key];
            let style = self.layout.style(node.layout);
            let b = self.layout.get(node.layout);
            let row = node.parent.is_some_and(|p| {
                self.layout.style(self.nodes[p].layout).flex_direction == FlexDirection::Row
            });
            boxes.push(LayoutBox {
                id: raw(key),
                rect: [b.location.x, b.location.y, b.size.width, b.size.height],
                size: [dimension(style.size.width), dimension(style.size.height)],
                basis: dimension(style.flex_basis),
                factors: [style.flex_grow, style.flex_shrink],
                row,
                allocation: self.layout.flex_allocation(node.layout),
                source: self
                    .inspector
                    .records
                    .get(key)
                    .map(|r| SourceLine::of(r.location)),
            });
        }
        Some(Snapshot {
            parent: parent.map(raw),
            omitted: siblings.map_or(0, |s| s.len().saturating_sub(1 + SIBLINGS)),
            boxes,
        })
    }
}
