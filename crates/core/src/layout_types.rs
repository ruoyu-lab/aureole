//! 布局节点沿用主表的代际编号，样式和几何结构只保留框架使用的字段。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LayoutTag {}
pub(crate) type LayoutKey = arena::Id<LayoutTag>;

pub(crate) type NodeId = LayoutKey;
mod native;
pub(crate) use native::*;
