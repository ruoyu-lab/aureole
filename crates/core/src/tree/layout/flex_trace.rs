//! 只保留被跟踪容器最近一次实际放置时的主轴分配。测量和取整不参与。
use super::LayoutState;
use crate::layout_types::NodeId;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Trace {
    parent: Option<NodeId>,
    target: Option<NodeId>,
    values: HashMap<NodeId, [f32; 2]>,
}

impl Trace {
    pub(super) fn begin(&mut self, parent: NodeId) {
        if self.parent == Some(parent) {
            self.values.clear();
        }
    }

    #[inline]
    pub(super) fn record(&mut self, parent: NodeId, child: NodeId, before: f32, after: f32) {
        if self.parent == Some(parent)
            && (self.target == Some(child) || self.values.len() <= LayoutState::TRACKED_SIBLINGS)
        {
            self.values.insert(child, [before, after]);
        }
    }
}

impl LayoutState {
    pub(in crate::tree) const TRACKED_SIBLINGS: usize = 16;

    pub(in crate::tree) fn watch_flex(&mut self, target: Option<NodeId>) {
        let trace = &mut self.tree.trace;
        let parent = target.and_then(|id| self.tree.nodes.get(id)?.parent);
        if trace.target != target || trace.parent != parent {
            trace.values.clear();
            trace.target = target;
            trace.parent = parent;
        }
    }

    pub(in crate::tree) fn flex_allocation(&self, node: NodeId) -> Option<[f32; 2]> {
        self.tree.trace.values.get(&node).copied()
    }
}
