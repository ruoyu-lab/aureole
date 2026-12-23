//! 吸附不改变普通文档流。布局后计算活动区间，两端按各自当前的滚动物理采样。
use super::{NodeId, Tree, layer_key};
use crate::{Length, compositor::StickyLink};

pub(in crate::tree) const STICKY: u8 = 4;

pub(in crate::tree) struct Sticky {
    edges: [Length; 4],
    pub link: Option<StickyLink>,
}

impl Tree {
    pub(in crate::tree) fn sticky_edge(&self, id: NodeId, index: usize) -> Option<Length> {
        self.scrolls.sticky.get(&id).map(|s| s.edges[index])
    }

    pub(in crate::tree) fn set_sticky(&mut self, id: NodeId, index: usize, value: Length) {
        if self.sticky_edge(id, index).unwrap_or(Length::Auto) == value {
            return;
        }
        let state = self.scrolls.sticky.entry(id).or_insert(Sticky { edges: [Length::Auto; 4], link: None });
        state.edges[index] = value;
        if state.edges == [Length::Auto; 4] {
            self.scrolls.sticky.remove(&id);
            if self.nodes[id].motion & STICKY != 0 {
                self.nodes[id].shift = [0.; 2];
                self.nodes[id].motion &= !STICKY;
            }
        }
        self.layout.invalidate();
        self.paint.invalidate();
        self.paint.mark_worlds();
    }

    fn sticky_range(&self, id: NodeId, edges: [Length; 4]) -> Option<(NodeId, StickyLink)> {
        let node = self.nodes.get(id)?;
        if node.scrolled || self.layout.style(node.layout).position.is_out_of_flow() {
            return None;
        }
        let parent = node.parent?;
        // 纵向虚拟列表外还有横向视口。只声明一条轴时，跳过只滚动另一条轴的内层视口。
        let x = edges[..2].iter().any(|edge| *edge != Length::Auto);
        let y = edges[2..].iter().any(|edge| *edge != Length::Auto);
        let viewport = std::iter::successors(Some(parent), |&p| self.nodes[p].parent)
            .find(|&p| self.nodes[p].scroll.as_ref().is_some_and(|s| !s.own && ((x && s.axes[0]) || (y && s.axes[1]))))?;
        let v = self.layout_rect(viewport)?;
        let p = self.layout_rect(parent)?;
        let b = self.layout_rect(id)?;
        let padding = self.layout.get(self.nodes[parent].layout).padding;
        let mut link = StickyLink {
            viewport: layer_key(viewport),
            near: [f32::NEG_INFINITY; 2],
            far: [f32::INFINITY; 2],
            min: [0.; 2],
            max: [0.; 2],
        };
        for axis in 0..2 {
            let (start, size, at, len, parent_at, parent_end) = if axis == 0 {
                (v.x, v.width, b.x, b.width, p.x + padding.left, p.x + p.width - padding.right)
            } else {
                (v.y, v.height, b.y, b.height, p.y + padding.top, p.y + p.height - padding.bottom)
            };
            if let Some(inset) = self.layout.sticky_length(node.layout, edges[axis * 2], size) {
                link.near[axis] = start + inset - at;
            }
            if let Some(inset) = self.layout.sticky_length(node.layout, edges[axis * 2 + 1], size) {
                link.far[axis] = start + size - inset - at - len;
            }
            link.min[axis] = (parent_at - at).min(0.);
            link.max[axis] = (parent_end - at - len).max(0.);
        }
        Some((viewport, link))
    }

    pub(in crate::tree) fn layout_sticky(&mut self) {
        if self.scrolls.sticky.is_empty() {
            return;
        }
        let mut sticky = std::mem::take(&mut self.scrolls.sticky);
        for (&id, state) in &mut sticky {
            let old = state.link.take();
            if let Some((viewport, link)) = self.sticky_range(id, state.edges) {
                let shown = self.nodes[viewport].scroll.as_ref().unwrap().shown;
                let node = &mut self.nodes[id];
                node.shift = link.offset(shown);
                node.layer = true;
                node.motion |= STICKY;
                node.refresh_flags();
                state.link = Some(link);
            } else if old.is_some() {
                self.nodes[id].shift = [0.; 2];
                self.nodes[id].motion &= !STICKY;
            }
            if old != state.link {
                self.paint.invalidate();
            }
        }
        self.scrolls.sticky = sticky;
    }
}
