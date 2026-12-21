//! 平面显示列表的根级子树缓存。只存分界下标，指令仍由上一份只读快照持有。
//! 对一处文字更新，只把所在分支压入绘制栈，其他分支合并成前后两个连续区间。
use super::paint::PaintFlags;
use super::{FrameStats, NodeId, Tree};
use std::ops::Range;

#[derive(Clone, Copy)]
pub(super) enum Update {
    Viewport,
    Label(NodeId),
}

#[derive(Default)]
pub(super) struct Branches {
    root: Option<NodeId>,
    structure: u64,
    ends: Vec<u32>,
    pub pending: Option<Update>,
}

pub(super) enum Region {
    Full,
    Unchanged,
    Branch {
        node: NodeId,
        index: usize,
        old: Range<usize>,
    },
}

impl Branches {
    pub fn begin(&mut self, root: Option<NodeId>, structure: u64, count: usize) {
        self.structure = structure;
        self.root = root;
        self.ends.clear();
        if root.is_some() {
            self.ends.reserve_exact(count + 1);
        }
    }
    pub fn discard(&mut self) {
        self.root = None;
    }

    #[inline]
    pub fn enter(&mut self, parent: Option<NodeId>, start: usize) {
        if self.root.is_some() && parent == self.root {
            self.ends.push(start as u32);
        }
    }
    pub fn finish(&mut self, len: usize, region: &Region) {
        if self.root.is_none() {
            return;
        }
        if let Region::Branch { index, .. } = region {
            let previous = *self.ends.last().expect("有子树边界");
            if len != previous as usize {
                for edge in &mut self.ends[index + 1..] {
                    *edge = (*edge as usize + len - previous as usize) as u32;
                }
            }
        } else {
            self.ends.push(len as u32);
        }
    }
}

impl Tree {
    pub(super) fn branch_root(&self) -> Option<NodeId> {
        let &[id] = self.nodes.roots() else {
            return None;
        };
        let node = &self.nodes[id];
        (node.children.len() >= 2
            && node.flags == PaintFlags::default()
            && !node.paint.visible()
            && !self.nodes.sorted()
            && self.overlays.is_empty()
            && self.inlines.is_empty()
            && self.drag_drop.ghost_source().is_none())
        .then_some(id)
    }
    pub(super) fn paint_candidate(&mut self) -> Option<Update> {
        let root = self.paint.branches.root?;
        if self.paint.is_dirty()
            || self.paint.has_patches()
            || self.branch_root() != Some(root)
            || self.nodes.structure() != self.paint.branches.structure
            || self.paint.branches.ends.len() != self.nodes[root].children.len() + 1
        {
            return None;
        }
        self.layout.watch_geometry(self.nodes[root].layout)
    }

    // 取整已确认所有后代的位置、尺寸、内边距不变，且没有层、变换或滚动。
    // 用户根仍需跟随视口更新，保证命中测试和无障碍看到新的外框。
    pub(super) fn place_retained(&mut self) -> bool {
        if self.paint.branches.pending.is_none() || self.paint.worlds_dirty() {
            return false;
        }
        let Some(root) = self.paint.branches.root else {
            return false;
        };
        if self.branch_root() != Some(root)
            || self.nodes.structure() != self.paint.branches.structure
        {
            return false;
        }
        let node = &mut self.nodes[root];
        let layout = self.layout.get(node.layout);
        node.bounds = crate::geometry::Rect {
            x: layout.location.x,
            y: layout.location.y,
            width: layout.size.width,
            height: layout.size.height,
        };
        true
    }

    pub(super) fn paint_region(&mut self, stats: &mut FrameStats) -> Region {
        let Some(update) = self.paint.branches.pending.take() else {
            return Region::Full;
        };
        let Some(root) = self.paint.branches.root else {
            return Region::Full;
        };
        if !stats.laid_out
            || self.nodes.structure() != self.paint.branches.structure
            || self.branch_root() != Some(root)
            || self.paint.has_patches()
            || self.images.system_mut().needs_prepare()
        {
            return Region::Full;
        }
        let children = &self.nodes[root].children;
        let Update::Label(mut node) = update else {
            stats.reused_subtrees = children.len();
            return Region::Unchanged;
        };
        loop {
            let Some(parent) = self.nodes.get(node).and_then(|n| n.parent) else {
                return Region::Full;
            };
            if parent == root {
                break;
            }
            node = parent;
        }
        let index = self.layout.get(self.nodes[node].layout).order as usize;
        if children.get(index) != Some(&node) {
            return Region::Full;
        }
        let offsets = &self.paint.branches.ends;
        stats.reused_subtrees = children.len() - 1;
        Region::Branch {
            node,
            index,
            old: offsets[index] as usize..offsets[index + 1] as usize,
        }
    }
}
