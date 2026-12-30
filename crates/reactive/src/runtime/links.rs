//! 信号通常只有一个观察者，绑定通常也只读一个信号。
//! 单条边直接放在节点里，多条边仍然连续存放。切换依赖时保留订阅顺序。
use super::NodeId;
use std::ops::Deref;

#[derive(Default)]
pub(super) enum Links {
    #[default]
    Empty,
    One(NodeId),
    Many(Vec<NodeId>),
}

impl Deref for Links {
    type Target = [NodeId];

    #[inline]
    fn deref(&self) -> &[NodeId] {
        match self {
            Self::Empty => &[],
            Self::One(id) => std::slice::from_ref(id),
            Self::Many(ids) => ids,
        }
    }
}

impl Links {
    pub(super) fn push(&mut self, id: NodeId) {
        match self {
            Self::Empty => *self = Self::One(id),
            Self::One(first) => *self = Self::Many(vec![*first, id]),
            Self::Many(ids) => ids.push(id),
        }
    }

    /// 再放一条就要分配
    pub(super) fn is_full(&self) -> bool {
        match self {
            Self::Empty => false,
            Self::One(_) => true,
            Self::Many(ids) => ids.len() == ids.capacity(),
        }
    }

    /// 扩容前去掉不要的边。留下的超过一半时照样扩容，下次清理至少隔开这么多次添加，均摊下来每次添加仍是常数时间
    pub(super) fn prune(&mut self, keep: impl FnMut(&NodeId) -> bool) {
        self.retain(keep);
        if let Self::Many(ids) = self
            && ids.len() > ids.capacity() / 2
        {
            ids.reserve(ids.len());
        }
    }

    pub(super) fn swap_remove(&mut self, index: usize) {
        match self {
            Self::Many(ids) => {
                ids.swap_remove(index);
            }
            Self::One(_) if index == 0 => *self = Self::Empty,
            _ => unreachable!("删除的依赖必须存在"),
        }
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&NodeId) -> bool) {
        match self {
            Self::One(id) if !keep(id) => *self = Self::Empty,
            Self::Many(ids) => ids.retain(keep),
            _ => {}
        }
    }

    // 直接接管首次计算收集的边。已有公共前缀时才需要拼接。
    pub(super) fn replace_suffix(&mut self, matched: usize, new: Self) {
        if matched == 0 {
            *self = new;
            return;
        }
        if let Self::Many(ids) = self {
            ids.truncate(matched);
            ids.extend_from_slice(&new);
        } else {
            for &id in new.iter() {
                self.push(id);
            }
        }
    }
}
