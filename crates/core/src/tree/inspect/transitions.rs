//! 开发工具看、改元素声明的过渡。元素上每个属性留一条曲线（样式对象用到元素上时它写的过渡也合进来，后写的算数），
//! 不记是从哪来的：按元素用了的样式对象里写的曲线认——最后一个写了这个属性、曲线又一样的样式对象就是它，
//! 都对不上是元素上写的。样式对象里写的每一条也列出来，被元素上的、后面的样式对象的盖掉了时标出来。
//!
//! 改曲线、加过渡只在应用里临时生效（工具断开时 [`super::TreeInspector::restore_all`] 全部还原），不写回源码：
//! 换掉元素上那条曲线，正在动的从此刻的位置按新曲线接着走；加的那条的轨道停在此刻的值上，之后的变化马上按它过渡。

use animation::{Curve, Tween};

use super::Tree;
use crate::property::registry::PropId;
use crate::tree::NodeId;

/// 元素声明的一条过渡（此刻用的）
#[derive(Clone, Debug, PartialEq)]
pub struct InspectedTransition {
    /// 属性名（`padding_left`）
    pub name: &'static str,
    /// 此刻用的曲线
    pub curve: Curve,
    /// 写在第几个用了的样式对象里（和 [`super::InspectedElement::styles`] 的下标一样）；`None` 是元素上写的、开发工具加的
    pub style: Option<usize>,
    /// 开发工具改过：改之前的曲线；`Some(None)` 是开发工具加的
    pub edited: Option<Option<Curve>>,
}

/// 样式对象里写的一条过渡
#[derive(Clone, Debug, PartialEq)]
pub struct InspectedStyleTransition {
    /// 属性名
    pub name: &'static str,
    /// 写的曲线
    pub curve: Curve,
    /// 被元素上写的、后面的样式对象写的盖掉了
    pub overridden: bool,
}

/// 开发工具改过的过渡：改之前的曲线（`None` 是加的），和加了又撤掉的（元素上那条换成不动的，不再列出来）
#[derive(Default)]
pub(super) struct Edits {
    pub(super) before: std::collections::HashMap<(NodeId, PropId), Option<Curve>>,
    pub(super) hidden: std::collections::HashSet<(NodeId, PropId)>,
}

/// 撤掉开发工具加的过渡时换上的：下一帧就到位，等于没有过渡（时长是 0 的轨道算不在动，新值写不进去）
const INSTANT: Tween = Tween::new(std::time::Duration::from_millis(1));

impl Tree {
    /// 元素此刻的过渡（按声明的顺序），和每个用了的样式对象里写的过渡
    pub(super) fn inspect_transitions(&self, id: NodeId) -> (Vec<InspectedTransition>, Vec<Vec<InspectedStyleTransition>>) {
        let declared: Vec<Vec<(PropId, Curve)>> = self.inspector.styles.get(id).map(|list| list.iter().map(|s| s.inspect_transitions()).collect()).unwrap_or_default();
        let edits = &self.inspector.transitions;
        let mut own: Vec<(PropId, InspectedTransition)> = Vec::new();
        for slot in self.nodes.get(id).map(|n| &n.animations[..]).unwrap_or_default() {
            let key = (id, slot.property);
            if edits.hidden.contains(&key) || own.iter().any(|(p, _)| *p == slot.property) {
                continue;
            }
            let edited = edits.before.get(&key).copied();
            // 认来源按改之前的曲线；开发工具加的算元素上的
            let original = edited.unwrap_or(Some(slot.curve));
            let style = original.and_then(|curve| declared.iter().rposition(|list| list.iter().any(|(p, c)| *p == slot.property && *c == curve)));
            own.push((slot.property, InspectedTransition { name: slot.property.metadata().name, curve: slot.curve, style, edited }));
        }
        let styles = declared
            .iter()
            .enumerate()
            .map(|(i, list)| {
                list.iter()
                    .map(|&(prop, curve)| InspectedStyleTransition {
                        name: prop.metadata().name,
                        curve,
                        overridden: own.iter().find(|(p, _)| *p == prop).is_none_or(|(_, t)| t.style != Some(i)),
                    })
                    .collect()
            })
            .collect();
        (own.into_iter().map(|(_, t)| t).collect(), styles)
    }

    /// 换掉（或者加上）元素上一条过渡的曲线；`None` 撤掉开发工具的改动（加的换成不动的、不再列出来）。
    /// 元素不在、没改过还要撤时返回 `false`
    pub(super) fn set_transition(&mut self, id: NodeId, prop: PropId, curve: Option<Curve>) -> bool {
        if !self.nodes.contains_key(id) {
            return false;
        }
        let key = (id, prop);
        let index = self.nodes[id].animations.iter().position(|s| s.property == prop);
        match curve {
            Some(curve) => {
                let hidden = self.inspector.transitions.hidden.remove(&key);
                match index {
                    Some(index) => {
                        let before = (!hidden).then(|| self.nodes[id].animations[index].curve);
                        self.inspector.transitions.before.entry(key).or_insert(before);
                        self.swap_transition_curve(id, index, curve);
                    }
                    None => {
                        self.inspector.transitions.before.entry(key).or_insert(None);
                        self.add_transition_slot(id, prop, curve);
                    }
                }
                true
            }
            None => {
                let Some(before) = self.inspector.transitions.before.remove(&key) else { return false };
                let Some(index) = index else { return true };
                match before {
                    Some(original) => self.swap_transition_curve(id, index, original),
                    None => {
                        self.swap_transition_curve(id, index, INSTANT.into());
                        self.inspector.transitions.hidden.insert(key);
                    }
                }
                true
            }
        }
    }

    /// 开发工具改过的过渡全部撤掉（工具断开时）
    pub(super) fn restore_transitions(&mut self) {
        let keys: Vec<(NodeId, PropId)> = self.inspector.transitions.before.keys().copied().collect();
        for (id, prop) in keys {
            self.set_transition(id, prop, None);
        }
    }
}
