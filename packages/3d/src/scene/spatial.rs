//! 世界空间包围盒树。拓扑与叶索引共享，更新只复制包含脏节点的包围盒页。
//! 查询顺序按原下标恢复，保证等距拾取和碰撞结果与线性遍历一致。

use std::sync::Arc;

use crate::math::Aabb;

const LEAF: usize = 8;
const PAGE: usize = 64;

struct Node {
    parent: u32,
    // 叶子记录 order 的起点和个数，分支记录两个子节点的起点。
    first: u32,
    count: u32,
}

#[derive(Default)]
struct Topology {
    nodes: Vec<Node>,
    order: Vec<u32>,
    leaf: Vec<u32>,
}

#[derive(Clone, Default)]
pub(super) struct BoundsTree {
    layout: Arc<Topology>,
    bounds: Vec<Arc<[Aabb]>>,
}

impl Topology {
    fn split(&mut self, items: &mut [(u32, Aabb)], index: usize, bounds: &mut Vec<Aabb>) {
        let mut total = Aabb::EMPTY;
        let mut centers = Aabb::EMPTY;
        for &(_, b) in items.iter() {
            total = total.union(b);
            if !b.is_empty() {
                centers.include(b.center());
            }
        }
        bounds[index] = total;
        if items.len() <= LEAF {
            self.nodes[index].first = self.order.len() as u32;
            self.nodes[index].count = items.len() as u32;
            for &(id, _) in items.iter() {
                self.leaf[id as usize] = index as u32;
                self.order.push(id);
            }
            return;
        }
        let size = centers.max - centers.min;
        let component = |b: Aabb| {
            let p = b.center();
            if size.x >= size.y && size.x >= size.z { p.x } else if size.y >= size.z { p.y } else { p.z }
        };
        let mid = items.len() / 2;
        items.select_nth_unstable_by(mid, |a, b| component(a.1).total_cmp(&component(b.1)));
        let child = self.nodes.len();
        self.nodes[index].first = child as u32;
        for _ in 0..2 {
            self.nodes.push(Node { parent: index as u32, first: 0, count: 0 });
            bounds.push(Aabb::EMPTY);
        }
        let (left, right) = items.split_at_mut(mid);
        self.split(left, child, bounds);
        self.split(right, child + 1, bounds);
    }
}

impl BoundsTree {
    pub(super) fn build(count: usize, bounds: impl Fn(usize) -> Aabb) -> Self {
        if count == 0 {
            return Self::default();
        }
        let mut items: Vec<_> = (0..count).map(|i| (i as u32, bounds(i))).collect();
        let mut layout = Topology {
            nodes: vec![Node { parent: 0, first: 0, count: 0 }],
            order: Vec::with_capacity(count),
            leaf: vec![0; count],
        };
        let mut boxes = vec![Aabb::EMPTY];
        layout.split(&mut items, 0, &mut boxes);
        Self { layout: Arc::new(layout), bounds: boxes.chunks(PAGE).map(Arc::from).collect() }
    }

    fn get(&self, index: usize) -> Aabb {
        self.bounds[index / PAGE][index % PAGE]
    }

    pub(super) fn root(&self) -> Aabb {
        if self.bounds.is_empty() { Aabb::EMPTY } else { self.get(0) }
    }

    pub(super) fn refit(&self, changed: impl Iterator<Item = usize>, bounds: impl Fn(usize) -> Aabb) -> Self {
        let mut dirty = vec![0u64; self.bounds.len()];
        for item in changed {
            let mut i = self.layout.leaf[item] as usize;
            loop {
                let mask = 1u64 << (i % PAGE);
                if dirty[i / PAGE] & mask != 0 {
                    break;
                }
                dirty[i / PAGE] |= mask;
                if i == 0 {
                    break;
                }
                i = self.layout.nodes[i].parent as usize;
            }
        }
        self.update(dirty, bounds)
    }

    pub(super) fn refit_all(&self, bounds: impl Fn(usize) -> Aabb) -> Self {
        let dirty = self.bounds.iter().map(|page| u64::MAX >> (PAGE - page.len())).collect();
        self.update(dirty, bounds)
    }

    fn update(&self, dirty: Vec<u64>, bounds: impl Fn(usize) -> Aabb) -> Self {
        let mut next = self.clone();
        // 子节点总在父节点之后分配，倒序只需处理一次公共祖先。
        for (page, mut bits) in dirty.into_iter().enumerate().rev() {
            if bits == 0 {
                continue;
            }
            let (head, tail) = next.bounds.split_at_mut(page + 1);
            let row = Arc::make_mut(&mut head[page]);
            while bits != 0 {
                let offset = 63 - bits.leading_zeros() as usize;
                bits ^= 1u64 << offset;
                let node = &self.layout.nodes[page * PAGE + offset];
                let first = node.first as usize;
                row[offset] = if node.count == 0 {
                    let child = |i: usize| {
                        if i / PAGE == page { row[i % PAGE] } else { tail[i / PAGE - page - 1][i % PAGE] }
                    };
                    child(first).union(child(first + 1))
                } else {
                    self.layout.order[first..first + node.count as usize].iter()
                        .fold(Aabb::EMPTY, |acc, &i| acc.union(bounds(i as usize)))
                };
            }
        }
        next
    }

    pub(super) fn candidates(&self, test: &impl Fn(Aabb) -> bool, out: &mut Vec<usize>) {
        out.clear();
        if self.bounds.is_empty() {
            return;
        }
        let mut stack = [0usize; 64];
        let mut len = 1;
        while len > 0 {
            len -= 1;
            let i = stack[len];
            if !test(self.get(i)) {
                continue;
            }
            let node = &self.layout.nodes[i];
            let first = node.first as usize;
            if node.count == 0 {
                stack[len] = first + 1;
                stack[len + 1] = first;
                len += 2;
            } else {
                out.extend(self.layout.order[first..first + node.count as usize].iter().map(|&i| i as usize));
            }
        }
        out.sort_unstable();
    }
}
