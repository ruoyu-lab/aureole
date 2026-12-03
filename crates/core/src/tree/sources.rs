//! 属性的来源和覆盖层：节点上每个属性的值从哪来（[`Source`]），临时盖掉一个值（[`Tree::override_prop`]）。
//!
//! - 挂载时记下元素设了哪些属性、其中哪些是绑定、哪些是样式对象设的：三个按编号的位集，放在节点不常读的那一半，
//!   不用分配。正在动画、继承、覆盖着这几种在查询时现算。
//! - 覆盖层：被覆盖的属性立刻写成覆盖的值（不做动画）。之后绑定、样式对象的状态再给新值时不写进节点，
//!   记下来；撤掉覆盖时写回记下的值：覆盖前读出来的，或者覆盖期间绑定给的最新值。
//!   读不回来（网格轨道、图片来源）又没有新值的，撤掉时回到默认值。
//! - 某个状态下的值（开发工具，`inspect` 特性）：样式对象按状态选出的值写进节点之前，此刻的状态正好落在改过的那一层
//!   （样式对象和改过的值里对得上此刻状态、优先级最高的那一层）时换成改过的值；平时那一层（掩码 0）也能改。
//!   元素上的覆盖照样盖过它。撤掉时写回样式对象最后给的值。样式对象没按状态绑定的属性（链式方法设的、默认的）
//!   也能改：开发工具给元素补上记状态的处理器，状态一变按此刻的状态重新选（`tree/inspect` 的 `refresh_state_edits`）。
//! - 删掉属性（开发工具）：覆盖层上换成元素没写它时的值，撤掉覆盖就回来。
//! - 遮罩（要挂一个元素）、布局位置（布局算出来的）不能覆盖。时间线开始播放时会接管被覆盖的属性，
//!   播放期间按时间线走，停下以后回到覆盖的值。

use std::collections::HashMap;

use super::{NodeId, Tree};
use crate::property::registry::{AnyValue, PropId, PropSet, PropType, Props, Slot, ValueSource};

/// 节点上设了的属性（挂载时从建造者记下）
#[derive(Clone, Copy, Default)]
pub(super) struct Sources {
    set: PropSet,
    bound: PropSet,
    span: PropSet,
}

impl Sources {
    pub(super) fn of(props: &Props) -> Self {
        let mut sources = Self::default();
        for entry in props.entries() {
            sources.set.insert(entry.id);
            if entry.span {
                sources.span.insert(entry.id);
            } else if !matches!(entry.slot, Slot::Static(_)) {
                sources.bound.insert(entry.id);
            }
        }
        sources
    }

    /// 元素在代码里设了这个属性（链式方法、绑定、样式对象平时的值都算在 `set` 里；开发工具分它和样式对象的另看）
    #[cfg(feature = "inspect")]
    pub(super) fn contains(&self, prop: PropId) -> bool {
        self.set.contains(prop) && !self.span.contains(prop)
    }

    /// 设在了不适用的元素上，没有绑定
    pub(super) fn forget(&mut self, prop: PropId) {
        self.set.remove(prop);
        self.bound.remove(prop);
        self.span.remove(prop);
    }
}

/// 被覆盖着的属性：撤掉覆盖时回到的值（`None` 是读不回来，回到默认值）
pub(super) type Overrides = HashMap<(NodeId, PropId), Option<AnyValue>>;

/// 节点上一个属性在各状态下改过的值
#[cfg(feature = "inspect")]
pub(super) type StateOverrides = HashMap<(NodeId, PropId), StateEdits>;

/// 一个属性在各状态下改过的值
#[cfg(feature = "inspect")]
pub(super) struct StateEdits {
    /// 样式对象给这个属性写了值的状态，按优先级从高到低，最后是平时（0）
    pub(super) layers: Vec<u16>,
    /// 改过的：状态的掩码和值
    pub(super) values: Vec<(u16, AnyValue)>,
    /// 样式对象最后给的值（撤掉时写回）
    pub(super) latest: Option<AnyValue>,
    /// 此刻用着改过的哪一层（`None` 是没用改过的）：状态变了、换了层才重新写
    pub(super) shown: Option<u16>,
}

#[cfg(feature = "inspect")]
impl StateEdits {
    /// 此刻（状态位 `bits`）该用的那一层：对得上的、优先级最高的
    pub(super) fn top(&self, bits: u16) -> Option<u16> {
        self.layers.iter().copied().find(|m| m & !bits == 0)
    }

    /// 此刻那一层改过时是改过的值
    pub(super) fn pick(&self, bits: u16) -> Option<(u16, &AnyValue)> {
        let top = self.top(bits)?;
        self.values.iter().find(|(m, _)| *m == top).map(|(m, v)| (*m, v))
    }
}

impl Tree {
    /// 开发工具给这个属性的某个状态下的值此刻正用着（不开 `inspect` 时没有）
    fn tool_state_value(&self, id: NodeId, prop: PropId) -> bool {
        #[cfg(feature = "inspect")]
        return self.state_value_shown(id, prop);
        #[cfg(not(feature = "inspect"))]
        {
            let _ = (id, prop);
            false
        }
    }

    /// 节点上一个属性此刻的值从哪来。节点不在时是 `None`。
    /// 先后：覆盖着、正在动画、样式对象设的、绑定、静态值、从祖先继承、默认值
    #[allow(dead_code, reason = "属性系统按名字读写、覆盖、查来源的底层能力，现在只有测试用")]
    pub(crate) fn prop_source(&self, id: NodeId, prop: PropId) -> Option<ValueSource> {
        let node = self.nodes.get(id)?;
        if !self.overrides.is_empty() && self.overrides.contains_key(&(id, prop)) {
            return Some(ValueSource::Override);
        }
        let animating = node.animations.iter().any(|s| s.property == prop && s.queued);
        if animating || (node.motion & super::timeline::TAKEN != 0 && self.motion.is_taken(id, prop)) {
            return Some(ValueSource::Animated);
        }
        let sources = &self.nodes.cold(id)?.sources;
        Some(if sources.span.contains(prop) {
            ValueSource::Style
        } else if sources.bound.contains(prop) {
            ValueSource::Bound
        } else if sources.set.contains(prop) {
            ValueSource::Static
        } else if self.tool_state_value(id, prop) {
            // 元素自己没设、开发工具给的某个状态下的值正用着：是元素自己的（和样式对象按状态选的值一样），不算继承
            ValueSource::Style
        } else if prop.metadata().inherited && self.ancestors(id).any(|a| self.nodes.cold(a).is_some_and(|c| c.sources.set.contains(prop))) {
            ValueSource::Inherited
        } else {
            ValueSource::Default
        })
    }

    /// 节点上不是默认值的属性和它们的来源，按编号
    #[allow(dead_code, reason = "属性系统按名字读写、覆盖、查来源的底层能力，现在只有测试用")]
    pub(crate) fn prop_sources(&self, id: NodeId) -> Vec<(PropId, ValueSource)> {
        PropId::all().filter_map(|p| Some((p, self.prop_source(id, p)?))).filter(|(_, s)| *s != ValueSource::Default).collect()
    }

    /// 覆盖层：把节点上一个属性临时换成 `value`（立刻生效，不做动画），盖过链式方法、绑定和样式对象；
    /// 再覆盖一次换成新的值。`None` 撤掉覆盖，回到底下的值（覆盖期间绑定给过新值的，回到最新的）。
    /// 值的类型不对、节点不在、属性不能覆盖（遮罩、布局位置）、要撤掉的没被覆盖时什么都不做，返回 `false`
    #[allow(dead_code, reason = "属性系统按名字读写、覆盖、查来源的底层能力，现在只有测试用")]
    pub(crate) fn override_prop(&mut self, id: NodeId, prop: PropId, value: Option<AnyValue>) -> bool {
        if !self.nodes.contains_key(id) {
            return false;
        }
        let meta = prop.metadata();
        match value {
            Some(value) => {
                if matches!(prop, PropId::MASK | PropId::LAYOUT_POSITION) || !meta.accepts(&value) {
                    return false;
                }
                if !self.overrides.contains_key(&(id, prop)) {
                    let base = (meta.read)(self, id);
                    self.overrides.insert((id, prop), base);
                }
                super::anim::instantly(|| (meta.write)(self, id, &value))
            }
            None => {
                #[cfg(feature = "inspect")]
                self.removed_props.remove(&(id, prop));
                let Some(base) = self.overrides.remove(&(id, prop)) else { return false };
                super::anim::instantly(|| match base {
                    Some(base) => {
                        (meta.write)(self, id, &base);
                    }
                    None => (meta.reset)(self, id),
                });
                true
            }
        }
    }

    /// 覆盖层上去掉元素自己设的值（开发工具删掉属性）：能继承的跟着祖先，别的回到默认值。撤掉同 [`Self::override_prop`]
    #[cfg(feature = "inspect")]
    pub(crate) fn unset_prop(&mut self, id: NodeId, prop: PropId) -> bool {
        if !self.nodes.contains_key(id) || matches!(prop, PropId::MASK | PropId::LAYOUT_POSITION) {
            return false;
        }
        let meta = prop.metadata();
        if !self.overrides.contains_key(&(id, prop)) {
            let base = (meta.read)(self, id);
            self.overrides.insert((id, prop), base);
        }
        super::anim::instantly(|| (meta.reset)(self, id));
        true
    }

    /// 被覆盖着的属性
    #[allow(dead_code, reason = "属性系统按名字读写、覆盖、查来源的底层能力，现在只有测试用")]
    pub(crate) fn is_overridden(&self, id: NodeId, prop: PropId) -> bool {
        !self.overrides.is_empty() && self.overrides.contains_key(&(id, prop))
    }

    /// 绑定要写新值时先过这里：属性被覆盖着就把新值记成撤掉覆盖后回到的值，返回 `None`（不写）；否则原样还回去
    #[inline]
    pub(crate) fn hold_back<T: PropType>(&mut self, id: NodeId, prop: PropId, value: T) -> Option<T> {
        #[cfg(feature = "inspect")]
        let value = if self.state_overrides.is_empty() { value } else { self.state_edit(id, prop, value) };
        // 开发工具记着属性为什么变了：这一次是谁引起的
        #[cfg(feature = "inspect")]
        if self.inspector.changes.on {
            self.note_change(id, prop, &value);
        }
        if self.overrides.is_empty() {
            return Some(value);
        }
        match self.overrides.get_mut(&(id, prop)) {
            Some(base) => {
                *base = Some(AnyValue::new(value));
                None
            }
            None => Some(value),
        }
    }

    /// 卸载了的节点上的覆盖一起去掉
    pub(super) fn forget_overrides(&mut self) {
        if !self.overrides.is_empty() {
            let nodes = &self.nodes;
            self.overrides.retain(|(id, _), _| nodes.contains_key(*id));
        }
        #[cfg(feature = "inspect")]
        if !self.state_overrides.is_empty() {
            let nodes = &self.nodes;
            self.state_overrides.retain(|(id, _), _| nodes.contains_key(*id));
        }
        #[cfg(feature = "inspect")]
        if !self.removed_props.is_empty() {
            let nodes = &self.nodes;
            self.removed_props.retain(|(id, _)| nodes.contains_key(*id));
        }
    }

    /// 设在了不适用的元素上的属性不算设了
    pub(super) fn forget_source(&mut self, id: NodeId, prop: PropId) {
        if let Some(cold) = self.nodes.cold_mut(id) {
            cold.sources.forget(prop);
        }
    }

    /// 父节点、祖父节点……直到根
    #[allow(dead_code, reason = "属性系统按名字读写、覆盖、查来源的底层能力，现在只有测试用")]
    fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.nodes.get(id).and_then(|n| n.parent), |&p| self.nodes.get(p).and_then(|n| n.parent))
    }
}
