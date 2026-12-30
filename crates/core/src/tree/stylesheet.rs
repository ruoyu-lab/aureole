//! 元素树侧的样式表层叠引擎：管理子树作用域样式表、节点类名集合与按需增量重算。
//!
//! - 没有挂载任何样式表的树：`stylesheets.is_empty()` 一步短路，零开销；
//! - 静止帧：`sheets_dirty == false` 一步短路，零开销；
//! - 仅在样式表热更新、类名变化、子树增删或首次挂载时增量重算受影响子树，
//!   并将样式表动态绑定放进节点独立的 [`Scope`]，重算或卸载时自动释放旧副作用；
//! - 元素直接设的内联属性（`inline_props`）永远优先于样式表规则；失配属性精准调用注册表 `reset` 归位。

mod report;

use std::collections::HashMap;
use std::rc::Rc;

use reactive::{Effect, Scope, Signal, signal};

use super::mount::{self, bind_prop};
use super::{NodeId, Tree, TreeRef};
use crate::handlers::{EventType, Handler, owned};
use crate::layout::Direction;
use crate::property::registry::{Entry, KindMask, PropId, PropSet, PropType, Slot};
use crate::property::Prop;
use crate::style::{DISABLED, FOCUSED, HOVERED, OwnStates, PRESSED, States, Style, TRACKABLE};
use crate::stylesheet::{Combinator, CompoundSelector, ElementSheetProps, RuleCondition, SelectorGroup, StyleRule, StyleSheet, split_classes};

use crate::style::{AppliedStyle, AppliedStyles};

/// 挂在节点冷存储 [`super::node::Cold`] 上的样式表状态（仅用到了类名、部位或样式表的子树节点才分配）。
pub(crate) struct NodeSheetState {
    #[cfg(feature = "inspect")]
    pub(super) sources: Vec<crate::style::SourceMap>,
    /// 控件或自定义组件内部部位名（如 `"thumb"`、`"track"`、`"header"`）
    pub(crate) part: Option<std::borrow::Cow<'static, str>>,
    container: Option<(String, Signal<crate::Rect>)>,
    static_classes: Vec<Box<str>>,
    dynamic_classes: Vec<Vec<Box<str>>>,
    toggle_classes: Vec<(Box<str>, bool)>,
    /// 合并去重后的生效类名列表
    pub(crate) classes: Vec<Box<str>>,
    /// 节点内联写下的属性集合（样式表绝不覆盖这些属性）
    pub(crate) inline_props: PropSet,
    /// 元素自身通过 `Part::style` 和 `.style` / `*_style` 用上的样式对象（层叠顺序：部位默认/外观 < 样式表规则 < 实例样式）
    base_styles: Vec<AppliedStyle>,
    /// `row()` / `column()` 自带的默认排布方向（允许被 `.aurs` 覆盖并在失配/条件为假时恢复）
    default_direction: Option<Direction>,
    /// 上一次样式表匹配实际写入的属性集合（下次失配时负责 reset 归位）
    sheet_props: PropSet,
    /// 上一次样式表绑定所属的独立作用域（下次重算或卸载时 dispose）
    scope: Option<Scope>,
    // 节点仍在绘制退场动画，创建它的作用域已释放。
    frozen: bool,
    /// 节点按需创建的可追踪状态信号（悬停、按下、焦点、禁用）
    pub(super) own_states: Option<OwnStates>,
    /// 元素自带的外部状态（来自 `style_with`）
    extra_states: Option<States>,
    /// 挂载的地方单独定了外观、颜色（见 [`crate::provide_appearance`]、[`crate::theme::provide_theme`]）：
    /// 样式在挂载的作用域以外求值，要带过去
    local: LocalLook,
    /// 本节点的安排掩码（滚动、绕排、网格），校验 `applies_to` 用
    kind_mask: KindMask,
}

/// 挂载的地方自己定的外观和颜色
#[derive(Clone, Copy, Default)]
struct LocalLook {
    appearance: Option<crate::system::LocalAppearance>,
    theme: Option<crate::theme::LocalTheme>,
}

impl LocalLook {
    fn here() -> Self {
        Self { appearance: crate::system::local_appearance(), theme: crate::theme::local_theme() }
    }

    fn provide(self) {
        if let Some(appearance) = self.appearance {
            reactive::provide_context(appearance);
        }
        if let Some(theme) = self.theme {
            reactive::provide_context(theme);
        }
    }
}

impl Default for NodeSheetState {
    fn default() -> Self {
        Self {
            part: None,
            #[cfg(feature = "inspect")]
            sources: Vec::new(),
            container: None,
            static_classes: Vec::new(),
            dynamic_classes: Vec::new(),
            toggle_classes: Vec::new(),
            classes: Vec::new(),
            inline_props: PropSet::EMPTY,
            base_styles: Vec::new(),
            default_direction: None,
            sheet_props: PropSet::EMPTY,
            scope: None,
            frozen: false,
            own_states: None,
            extra_states: None,
            local: LocalLook::default(),
            kind_mask: KindMask::CONTAINER,
        }
    }
}

impl NodeSheetState {
    pub(super) fn container_name(&self) -> Option<&str> {
        self.container.as_ref().map(|(name, _)| name.as_str())
    }

    fn rebuild_classes(&mut self) -> bool {
        let mut next: Vec<Box<str>> = Vec::with_capacity(self.static_classes.len() + self.toggle_classes.len());
        for c in &self.static_classes {
            if !next.iter().any(|x| x.as_ref() == c.as_ref()) {
                next.push(c.clone());
            }
        }
        for group in &self.dynamic_classes {
            for c in group {
                if !next.iter().any(|x| x.as_ref() == c.as_ref()) {
                    next.push(c.clone());
                }
            }
        }
        for (c, on) in &self.toggle_classes {
            if *on && !next.iter().any(|x| x.as_ref() == c.as_ref()) {
                next.push(c.clone());
            }
        }
        if next == self.classes {
            false
        } else {
            self.classes = next;
            true
        }
    }
}

/// 元素树持有的全局样式表表项与脏标记。
#[derive(Default)]
pub(super) struct StyleSheets {
    // 仅测试代理请求报告时记录，普通窗口不保留规则、闭包和来源副本。
    pub(super) reports: Option<Box<report::Captures>>,
    /// 每个挂载了 `.stylesheet(..)` 的子树根节点与其当前生效的样式表
    pub(super) roots: HashMap<NodeId, StyleSheet>,
    /// 是否需要在本帧布局前重算样式表匹配
    pub(super) dirty: bool,
    /// 当前递归 `mount` 是否正处于样式表子树内（仅此期间将 `Part::style` 移交给层叠引擎统一合并）
    pub(super) mounting_depth: usize,
}

/// 节点的逻辑父节点：常规节点取树上 `parent`，浮层宿主节点跳转回声明它的逻辑宿主元素 `owner`。
fn logical_parent(tree: &Tree, id: NodeId) -> Option<NodeId> {
    tree.nodes.get(id).and_then(|n| n.parent).or_else(|| tree.overlays.owner_of(id))
}

/// 判断已挂载节点 `id` 本身或任意逻辑祖先上是否挂载了样式表。
pub(super) fn has_ancestor_sheet(tree: &Tree, id: NodeId) -> bool {
    if tree.stylesheets.is_empty() {
        return false;
    }
    let mut cursor = Some(id);
    while let Some(anc) = cursor {
        if tree.stylesheets.roots.contains_key(&anc) {
            return true;
        }
        cursor = logical_parent(tree, anc);
    }
    false
}

impl StyleSheets {
    pub(super) fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.dirty && !self.roots.is_empty()
    }

    pub(super) fn mark_dirty(&mut self) {
        if !self.roots.is_empty() {
            self.dirty = true;
        }
    }

    pub(super) fn retain(&mut self, keep: impl Fn(NodeId) -> bool) {
        let before = self.roots.len();
        self.roots.retain(|&id, _| keep(id));
        if self.roots.len() != before && !self.roots.is_empty() {
            self.dirty = true;
        }
    }
}

/// 挂载阶段把建造者上的 `part` / `class` / `class_when` / `stylesheet` / 底层样式对象接到元素树节点上。
pub(super) fn attach(
    tree: &TreeRef,
    id: NodeId,
    part: Option<std::borrow::Cow<'static, str>>,
    sheet_props: Option<Box<ElementSheetProps>>,
    applied_styles: AppliedStyles,
    inline_props: PropSet,
    default_direction: Option<Direction>,
    kind_mask: KindMask,
    own_states: Option<OwnStates>,
) {
    let (in_sheet, tracing) = {
        let t = tree.borrow();
        (t.stylesheets.mounting_depth > 0, t.stylesheets.reports.is_some())
    };
    let Some(props) = sheet_props else {
        if tracing && !in_sheet && let Some(name) = &part && let Some(reports) = &mut tree.borrow_mut().stylesheets.reports {
            reports.parts.insert(id, name.clone());
        }
        if in_sheet || own_states.is_some() {
            let base_styles = if in_sheet { applied_styles.into_vec() } else { Vec::new() };
            let mut t = tree.borrow_mut();
            if let Some(cold) = t.nodes.cold_mut(id) {
                cold.sheet = Some(Box::new(NodeSheetState { part: if in_sheet { part } else { None }, inline_props, base_styles, default_direction, kind_mask, own_states, local: LocalLook::here(), ..Default::default() }));
            }
            if in_sheet {
                t.stylesheets.mark_dirty();
            }
        }
        return;
    };

    let ElementSheetProps { bound_styles, container_name, static_classes, dynamic_classes, toggle_classes, stylesheet, extra_states } = *props;
    let container = container_name.as_ref().map(|_| {
        let bounds = signal(crate::Rect::default());
        tree.borrow_mut().measures.add_container(id, bounds);
        (String::new(), bounds)
    });
    let dyn_count = dynamic_classes.len();
    let toggle_count = toggle_classes.len();
    let in_sheet = in_sheet || stylesheet.is_some();

    {
        let mut t = tree.borrow_mut();
        if let Some(cold) = t.nodes.cold_mut(id) {
            let mut state = NodeSheetState {
                #[cfg(feature = "inspect")]
                sources: Vec::new(),
                part,
                container,
                static_classes,
                dynamic_classes: vec![Vec::new(); dyn_count],
                toggle_classes: Vec::with_capacity(toggle_count),
                classes: Vec::new(),
                inline_props,
                base_styles: if in_sheet { applied_styles.into_vec() } else { Vec::new() },
                default_direction,
                sheet_props: PropSet::EMPTY,
                scope: None,
                frozen: false,
                own_states,
                extra_states,
                local: LocalLook::here(),
                kind_mask,
            };
            for (name, _) in &toggle_classes {
                state.toggle_classes.push((name.clone(), false));
            }
            for (index, _) in &bound_styles {
                state.base_styles.insert((*index).min(state.base_styles.len()), (Style::new(), States::new(), None));
            }
            state.rebuild_classes();
            cold.sheet = Some(Box::new(state));
        }
        if !t.stylesheets.is_empty() {
            t.stylesheets.mark_dirty();
        }
    }

    for (index, read) in bound_styles {
        let weak = Rc::downgrade(tree);
        Effect::new(move || {
            let style = read();
            if let Some(tree) = weak.upgrade() {
                let mut t = tree.borrow_mut();
                if let Some(slot) = t.nodes.cold_mut(id).and_then(|c| c.sheet.as_deref_mut()).and_then(|s| s.base_styles.get_mut(index)) {
                    slot.0 = style;
                    t.stylesheets.mark_dirty();
                }
            }
        });
    }
    if let Some(name) = container_name {
        mount::bind(tree, Some(name), move |tree, name: String| {
            if let Some((old, _)) = tree.nodes.cold_mut(id).and_then(|c| c.sheet.as_deref_mut()).and_then(|s| s.container.as_mut())
                && *old != name
            {
                *old = name;
                tree.stylesheets.mark_dirty();
            }
        });
    }
    for (idx, prop) in dynamic_classes.into_iter().enumerate() {
        mount::bind(tree, Some(prop), move |tree, text: String| {
            let mut parsed = Vec::new();
            split_classes(&text, &mut parsed);
            let changed = tree.nodes.cold_mut(id).and_then(|c| c.sheet.as_deref_mut()).is_some_and(|s| {
                if s.dynamic_classes[idx] == parsed {
                    false
                } else {
                    s.dynamic_classes[idx] = parsed;
                    s.rebuild_classes()
                }
            });
            if changed {
                tree.stylesheets.mark_dirty();
            }
        });
    }

    for (idx, (_name, prop)) in toggle_classes.into_iter().enumerate() {
        mount::bind(tree, Some(prop), move |tree, on: bool| {
            let changed = tree.nodes.cold_mut(id).and_then(|c| c.sheet.as_deref_mut()).is_some_and(|s| {
                if s.toggle_classes[idx].1 == on {
                    false
                } else {
                    s.toggle_classes[idx].1 = on;
                    s.rebuild_classes()
                }
            });
            if changed {
                tree.stylesheets.mark_dirty();
            }
        });
    }

    if let Some(sheet_prop) = stylesheet {
        match sheet_prop {
            Prop::Static(sheet) => {
                let mut t = tree.borrow_mut();
                t.stylesheets.roots.insert(id, sheet);
                t.stylesheets.dirty = true;
            }
            Prop::Dynamic(f) => {
                let weak = Rc::downgrade(tree);
                Effect::new(move || {
                    let sheet = f();
                    if let Some(tree) = weak.upgrade() {
                        let mut t = tree.borrow_mut();
                        let unchanged = t.stylesheets.roots.get(&id).is_some_and(|old| old.ptr_eq(&sheet));
                        if !unchanged {
                            t.stylesheets.roots.insert(id, sheet);
                            t.stylesheets.dirty = true;
                        }
                    }
                });
            }
        }
    }
}

/// 节点卸载前销毁其样式表子作用域（释放全部样式表副作用）。
pub(super) fn dispose_node(tree: &mut Tree, id: NodeId) {
    if let Some(reports) = &mut tree.stylesheets.reports { reports.remove(&id); }
    if let Some(scope) = tree.nodes.cold_mut(id).and_then(|c| c.sheet.as_deref_mut()).and_then(|s| s.scope.take()) {
        scope.dispose();
    }
}

/// 退场保留最后一帧的样式和动画轨道。样式表的作用域属于窗口，必须同步
/// 停止这棵子树的订阅，后续换表也不能重新绑定已经释放的控件信号。
pub(super) fn freeze_subtree(tree: &mut Tree, root: NodeId) {
    if tree.stylesheets.is_empty() {
        return;
    }
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        let Some(node) = tree.nodes.get(id) else { continue };
        pending.extend(node.children.iter().copied());
        pending.extend(tree.overlays.hosts_of(id));
        if let Some(reports) = &mut tree.stylesheets.reports { reports.remove(&id); }
        if let Some(sheet) = tree.nodes.cold_mut(id).and_then(|c| c.sheet.as_deref_mut()) {
            sheet.frozen = true;
            if let Some(scope) = sheet.scope.take() {
                scope.dispose();
            }
        }
    }
}

fn frozen(tree: &Tree, id: NodeId) -> bool {
    tree.nodes.cold(id).and_then(|c| c.sheet.as_deref()).is_some_and(|s| s.frozen)
}

/// 在帧管线树外阶段增量重算所有标脏样式表子树的规则匹配与层叠绑定。
pub(super) fn flush(tree: &TreeRef) {
    let root_list: Vec<NodeId> = {
        let mut t = tree.borrow_mut();
        if !t.stylesheets.is_dirty() {
            return;
        }
        t.stylesheets.dirty = false;
        let mut roots: Vec<(usize, NodeId)> = t
            .stylesheets
            .roots
            .keys()
            .copied()
            .filter(|&id| t.nodes.contains_key(id))
            .map(|id| (depth_of(&t, id), id))
            .collect();
        roots.sort_unstable_by_key(|(d, _)| *d);
        roots.into_iter().map(|(_, id)| id).collect()
    };

    if root_list.is_empty() {
        return;
    }

    // 收集被任意样式表覆盖的全部节点（按前序去重），避免嵌套样式表重复处理同一个子孙
    let mut visited = Vec::<NodeId>::new();
    let mut seen = std::collections::HashSet::<NodeId>::new();
    {
        let t = tree.borrow();
        let mut stack = Vec::new();
        for &r in &root_list {
            stack.push(r);
            while let Some(id) = stack.pop() {
                if !seen.insert(id) || frozen(&t, id) {
                    continue;
                }
                visited.push(id);
                if let Some(node) = t.nodes.get(id) {
                    for &c in node.children.iter().rev() {
                        stack.push(c);
                    }
                }
                for host in t.overlays.hosts_of(id) {
                    stack.push(host);
                }
            }
        }
    }

    let mut candidates = Vec::new();
    let mut index = MatchIndex::default();
    for id in visited {
        recompute_node(tree, id, &mut candidates, &mut index);
    }
}

/// 单个节点收集全部覆盖它的祖先样式表，匹配规则、层叠合并并更新节点绑定。
fn recompute_node(tree: &TreeRef, id: NodeId, candidates: &mut Vec<usize>, index: &mut MatchIndex) {
    // 1. 读出节点当前元信息、内联属性集合以及覆盖它的样式表链（由外到内，遇 scoped 隔离边界停止）
    struct MatchHit {
        sheet_depth: usize,
        specificity: (u16, u16),
        order: u32,
        style: Style,
        condition: Option<RuleCondition>,
        guard: Guard,
    }

    let (hits, base_styles, default_direction, inline_props, prev_sheet_props, kind_mask, extra_states, trace_sheets) = {
        let t = tree.borrow();
        if !t.nodes.contains_key(id) {
            return;
        }
        let mut active_sheets: Vec<(usize, StyleSheet)> = Vec::new();
        let mut cursor = Some(id);
        while let Some(anc) = cursor {
            if let Some(sheet) = t.stylesheets.roots.get(&anc) {
                active_sheets.push((depth_of(&t, anc), sheet.clone()));
                // `scoped` 样式表在挂载节点形成组件作用域边界：组件内部后代不再继承外层样式表，
                // 但组件根节点本身仍可接受外层布局类名（如 `<MyCard class="wide" />`）
                if anc != id && sheet.is_scoped() {
                    break;
                }
            }
            cursor = logical_parent(&t, anc);
        }
        active_sheets.reverse(); // 由外层到内层

        let tag = node_tag(&t, id);
        let part = node_part(&t, id);
        let classes: &[Box<str>] = t.nodes.cold(id).and_then(|c| c.sheet.as_deref()).map_or(&[], |s| &s.classes);
        let (base_styles, default_direction, inline_props, prev_sheet_props, kind_mask, extra_states) = match t.nodes.cold(id).and_then(|c| c.sheet.as_deref()) {
            Some(s) => (s.base_styles.clone(), s.default_direction, s.inline_props, s.sheet_props, s.kind_mask, s.extra_states.clone()),
            None => (
                Vec::new(),
                None,
                t.nodes.cold(id).map_or(PropSet::EMPTY, |c| c.sources.set_props()),
                PropSet::EMPTY,
                t.nodes.element_kind(id).map_or(KindMask::CONTAINER, |k| k.kind_mask()),
                None,
            ),
        };

        let mut hits = Vec::new();
        for (sheet_depth, sheet) in &active_sheets {
            sheet.candidates(tag, part, classes, candidates);
            let rules = sheet.rules();
            for &idx in candidates.iter() {
                let rule = &rules[idx];
                if let Some(guard) = index.selector(&t, id, rule, sheet) {
                    let mut condition = rule.condition.clone();
                    let mut matched = true;
                    for (name, test) in &rule.containers {
                        let found = std::iter::successors(logical_parent(&t, id), |&node| logical_parent(&t, node))
                            .filter_map(|node| t.nodes.cold(node)?.sheet.as_deref()?.container.as_ref())
                            .find(|(label, _)| name.is_empty() || label == name.as_ref());
                        let Some((_, bounds)) = found else { matched = false; break };
                        let (bounds, test, prior) = (*bounds, test.clone(), condition.take());
                        condition = Some(Rc::new(move || prior.as_ref().is_none_or(|f| f()) && test(bounds.get())));
                    }
                    if !matched { continue }
                    let target_states = rule.selector.target().map_or(0, |seg| seg.states);
                    let style = rule.style.with_state_mask(target_states);
                    hits.push(MatchHit {
                        sheet_depth: *sheet_depth,
                        specificity: rule.specificity(),
                        order: rule.order,
                        style,
                        condition,
                        guard,
                    });
                }
            }
        }
        let trace_sheets = t.stylesheets.reports.is_some().then_some(active_sheets);
        (hits, base_styles, default_direction, inline_props, prev_sheet_props, kind_mask, extra_states, trace_sheets)
    };

    #[cfg(feature = "inspect")]
    if let Some(state) = tree.borrow_mut().nodes.cold_mut(id).and_then(|c| c.sheet.as_deref_mut()) {
        state.sources.clear();
        state.sources.extend(base_styles.iter().rev().filter_map(|(s, _, _)| s.source_map()));
        state.sources.extend(hits.iter().rev().filter_map(|hit| hit.style.source_map()));
    }

    if hits.is_empty() && base_styles.is_empty() && prev_sheet_props.is_empty() {
        return;
    }

    // 2. 按 (样式表深度, 特异性, 书写序) 从低到高排序并层叠合并
    let mut hits = hits;
    hits.sort_by_key(|h| (h.sheet_depth, h.specificity, h.order));

    // 合并底层 Part::style / .style_with 传入的外部状态与样式表所需自身状态
    let mut states = extra_states.unwrap_or_default();
    for (_, bs_states, _) in &base_styles {
        states = states.overlay(bs_states);
    }
    let mut needed_own_mask = 0u16;
    for (bs, _, _) in &base_styles {
        needed_own_mask |= bs.used_states();
    }
    for hit in &hits {
        needed_own_mask |= hit.style.used_states();
    }
    let provided = states.provided_bits();
    let own_track = needed_own_mask & TRACKABLE & !provided;
    if own_track != 0 {
        let bits = ensure_node_states(tree, id, own_track);
        states = states.with_own_bits(bits, own_track);
    }

    // 释放旧的样式表绑定作用域（避免旧 Effect 在重置或重绑时干扰）
    {
        let mut t = tree.borrow_mut();
        if let Some(old_scope) = t.nodes.cold_mut(id).and_then(|c| c.sheet.as_deref_mut()).and_then(|s| s.scope.take()) {
            old_scope.dispose();
        }
    }

    // 3. 在全新的独立子作用域中合成最终属性：
    //    默认方向 -> 部位样式（Part::style） -> 样式表规则 -> 实例样式（.style / *_style / .style_when），跳过内联属性与不适用属性
    let touches_direction = base_styles.iter().any(|(bs, _, _)| bs.touches(PropId::DIRECTION))
        || hits.iter().any(|h| h.style.touches(PropId::DIRECTION));
    // flush 在挂载作用域以外执行。重算后的媒体查询仍须订阅本节点所属的窗口。
    // 纯静态规则仍然参与层叠和失配回退，但没有需要随规则一起释放的绑定。
    let fixed = base_styles.iter().all(|(style, _, on)| on.is_none() && style.is_static_declaration())
        && hits.iter().all(|hit| matches!(hit.guard, Guard::Always) && hit.condition.is_none() && hit.style.is_static_declaration());
    let scope = (!fixed).then(|| tree.borrow().layout.metrics().map_or_else(Scope::new, |metrics| metrics.child_scope()));
    let mut trace = trace_sheets.as_ref().map(|_| report::Trace::new(&states, needed_own_mask));
    let resolve = || {
        if !fixed {
            let local = tree.borrow().nodes.cold(id).and_then(|c| c.sheet.as_deref()).map(|s| s.local).unwrap_or_default();
            local.provide();
        }
        let mut merged = Style::new();
        if touches_direction && let Some(dir) = default_direction {
            merged = merged.direction(dir);
        }
        let mut cond_states = states.clone();
        let merge_applied = |merged: &mut Style, cond_states: &mut States, bs: &Style, on: Option<reactive::Memo<bool>>| {
            if let Some(memo) = on {
                let (next_states, cond_bit) = std::mem::take(cond_states).with_cond_memo(memo);
                *cond_states = next_states;
                *merged = std::mem::take(merged).extend_with_cond(bs, cond_bit);
            } else {
                *merged = std::mem::take(merged).extend(bs);
            }
        };
        for (bs, _, on) in base_styles.iter().filter(|(bs, _, _)| bs.is_part()) {
            merge_applied(&mut merged, &mut cond_states, bs, *on);
        }
        for hit in hits {
            let guard = match hit.guard {
                Guard::Always => None,
                other => Some(other.bind(tree)),
            };
            let condition = hit.condition;
            let on = (guard.is_some() || condition.is_some()).then(|| {
                reactive::memo(move || condition.as_ref().is_none_or(|test| test()) && guard.as_ref().is_none_or(|test| test()))
            });
            if let (Some(trace), Some(sheets)) = (&mut trace, &trace_sheets) {
                trace.record(sheets, hit.sheet_depth, hit.order, hit.specificity, &hit.style, on);
            }
            merge_applied(&mut merged, &mut cond_states, &hit.style, on);
        }
        for (bs, _, on) in base_styles.iter().filter(|(bs, _, _)| !bs.is_part()) {
            merge_applied(&mut merged, &mut cond_states, bs, *on);
        }
        let (mut props, anims) = merged.resolve_for_node(&cond_states);
        let mut written = mount::bind_shared_spacing(tree, id, &mut props, inline_props);
        for entry in props.into_entries() {
            if inline_props.contains(entry.id) {
                continue;
            }
            let meta = entry.id.metadata();
            if meta.applies_to != KindMask::ANY && !meta.applies_to.intersects(kind_mask) {
                continue;
            }
            written.insert(entry.id);
            bind_prop(tree, id, entry);
        }
        (written, anims)
    };
    let (new_props, new_anims) = match scope {
        Some(scope) => scope.run(resolve),
        None => resolve(),
    };

    // 4. 还原之前命中过、本次失配（且未被内联覆盖）的属性，并写入新过渡与新作用域
    let mut restore_default_dir = None;
    {
        let mut t = tree.borrow_mut();
        if let (Some(reports), Some(trace)) = (&mut t.stylesheets.reports, trace) {
            reports.traces.insert(id, trace);
        }
        for prop in PropId::all() {
            if prev_sheet_props.contains(prop) && !new_props.contains(prop) && !inline_props.contains(prop) {
                if prop == PropId::DIRECTION && default_direction.is_some() {
                    restore_default_dir = default_direction;
                } else {
                    (prop.metadata().reset)(&mut t, id);
                }
            }
        }
        if !new_anims.is_empty() {
            for (prop, curve) in new_anims {
                t.set_sheet_transition(id, prop, curve);
            }
        }
        if let Some(cold) = t.nodes.cold_mut(id) {
            let state = cold.sheet.get_or_insert_with(|| Box::new(NodeSheetState { inline_props, default_direction, kind_mask, ..Default::default() }));
            state.sheet_props = new_props;
            state.scope = scope;
        }
    }
    if let Some(dir) = restore_default_dir {
        bind_prop(tree, id, Entry { id: PropId::DIRECTION, span: true, slot: Slot::Static(dir.store()) });
    }
}

/// 确保已挂载节点 `id` 追踪了 `mask` 中声明的可追踪状态位，返回其状态位信号。
fn ensure_node_states(tree: &TreeRef, id: NodeId, mask: u16) -> Signal<u16> {
    let mut t = tree.borrow_mut();
    let is_editor = t.nodes.kind::<crate::editor::EditorBlock>(id).is_some();
    let is_disabled = t.nodes.get(id).and_then(|n| n.input.as_deref()).is_some_and(|i| i.disabled);

    let (bits, new_bits) = {
        let cold = t.nodes.cold_mut(id).expect("节点冷存储丢失");
        let state = cold.sheet.get_or_insert_with(Default::default);
        let own = match state.own_states {
            Some(own) => own,
            None => {
                let init = if is_disabled { DISABLED } else { 0 };
                let own = OwnStates { bits: reactive::detached(|| signal(init)), tracked: 0 };
                state.own_states = Some(own);
                own
            }
        };
        let new_bits = mask & !own.tracked;
        if new_bits != 0 {
            state.own_states = Some(OwnStates { bits: own.bits, tracked: own.tracked | new_bits });
        }
        (own.bits, new_bits)
    };

    if new_bits != 0 {
        let set = move |bit: u16, on: bool| bits.update(|b| if on { *b |= bit } else { *b &= !bit });
        if new_bits & HOVERED != 0 {
            t.nodes.add_handler(id, EventType::Hover, Handler::Flag(owned(move |inside| set(HOVERED, inside))));
        }
        if new_bits & PRESSED != 0 {
            t.nodes.add_handler(id, EventType::Press, Handler::Flag(owned(move |down| set(PRESSED, down))));
        }
        if new_bits & FOCUSED != 0 {
            let event = if is_editor { EventType::Focus } else { EventType::KeyboardFocus };
            t.nodes.add_handler(id, event, Handler::Flag(owned(move |focused| set(FOCUSED, focused))));
        }
        // 选择器可能在悬停或聚焦期间才通过类名更新变成候选。补上当前状态，
        // 不必等用户先移出再移入。仅更新刚开始追踪的位，保留既有的显式状态。
        let mut initial = 0;
        if new_bits & HOVERED != 0 && t.router.hovered().contains(&id) { initial |= HOVERED; }
        if new_bits & PRESSED != 0 && t.router.press_feedback_mut().contains(&id) { initial |= PRESSED; }
        if new_bits & FOCUSED != 0 {
            let focused = if is_editor { t.router.focused() } else { t.router.keyboard_focus() };
            if focused == Some(id) { initial |= FOCUSED; }
        }
        if is_disabled { initial |= DISABLED; }
        drop(t);
        let old = bits.get_untracked();
        if (old ^ initial) & new_bits != 0 {
            bits.set((old & !new_bits) | (initial & new_bits));
        }
    }

    bits
}

/// 固定显示一个状态：状态位照着 `shown` 写，换走时还回真实的样子（见 [`crate::Element::show_state`]）
pub(super) fn show_state(tree: &TreeRef, id: NodeId, shown: Box<dyn Fn() -> Option<crate::State>>) {
    let weak = Rc::downgrade(tree);
    let last = std::cell::Cell::new(0u16);
    reactive::Effect::new(move || {
        let bit = shown().map_or(0, crate::State::bit) & TRACKABLE;
        let before = last.replace(bit);
        if bit == before {
            return;
        }
        let Some(tree) = weak.upgrade() else { return };
        let bits = ensure_node_states(&tree, id, bit | before);
        let disabled = tree.borrow().nodes.get(id).and_then(|n| n.input.as_deref()).is_some_and(|i| i.disabled);
        let gone = if disabled { before & !DISABLED } else { before };
        bits.update(|b| *b = (*b & !gone) | bit);
    });
}

fn depth_of(tree: &Tree, mut id: NodeId) -> usize {
    let mut d = 0;
    while let Some(p) = logical_parent(tree, id) {
        d += 1;
        id = p;
    }
    d
}

/// 读取节点的语义种类名：优先显式 `tag`，其次元素种类对象 `ElementKind::name()`，最后按容器布局方向回退。
fn node_tag(tree: &Tree, id: NodeId) -> Option<&str> {
    if let Some(tag) = tree.nodes.cold(id).and_then(|c| c.tag) {
        return Some(tag);
    }
    if let Some(kind) = tree.nodes.element_kind(id) {
        return Some(kind.name());
    }
    let layout = tree.nodes.get(id)?.layout;
    let style = tree.layout.try_style(layout)?;
    Some(match style.display {
        crate::layout_types::Display::Grid => "grid",
        _ => match style.flex_direction {
            crate::layout_types::FlexDirection::Column => "column",
            _ => "row",
        },
    })
}

fn node_part(tree: &Tree, id: NodeId) -> Option<&str> {
    tree.nodes.cold(id).and_then(|c| c.sheet.as_deref()).and_then(|s| s.part.as_deref())
}

type Segment = (CompoundSelector, Option<Combinator>);

/// 仅在本次样式重算内复用。首次查询某组兄弟时一次登记全组，避免逐个找下标。
#[derive(Default)]
struct MatchIndex {
    positions: HashMap<NodeId, usize>,
    // 静态 A ~ B 只需记录每个父节点下第一个 A 的位置，避免 B 多时反复扫描整段兄弟。
    // 仅在本轮内以规则地址和段数标识前缀，保留所属样式表，防止热替换后地址被重用。
    first_match: HashMap<(NodeId, *const StyleRule, usize), (usize, StyleSheet)>,
}

impl MatchIndex {
    fn siblings<'a>(&mut self, tree: &'a Tree, child: NodeId) -> Option<(&'a [NodeId], usize)> {
        let parent = tree.nodes.get(child)?.parent?;
        let children = tree.nodes.get(parent)?.children.as_slice();
        if !self.positions.contains_key(&child) {
            self.positions.extend(children.iter().enumerate().map(|(i, &node)| (node, i)));
        }
        Some((children, *self.positions.get(&child)?))
    }

    fn matches(&mut self, tree: &Tree, id: NodeId, seg: &CompoundSelector) -> bool {
        let classes = tree.nodes.cold(id).and_then(|c| c.sheet.as_deref()).map_or(&[][..], |s| s.classes.as_slice());
        let tag = if seg.tag.is_some() { node_tag(tree, id) } else { None };
        let part = if seg.part.is_some() { node_part(tree, id) } else { None };
        if frozen(tree, id) || !seg.matches_static(tag, part, classes) {
            return false;
        }
        seg.positions.is_empty() || self.siblings(tree, id).is_some_and(|(siblings, index)| {
            seg.positions.iter().all(|&p| p.matches(index, siblings.len()))
        })
    }

    // 静态分支在匹配时立即折叠。只给可能成立的动态分支建立状态依赖。
    fn group(&mut self, tree: &Tree, id: NodeId, filter: &SelectorGroup) -> Option<Guard> {
        match filter {
            SelectorGroup::Compound(s) => self.matches(tree, id, s)
                .then(|| Guard::Always.require(id, s.states, s.excluded_states)),
            SelectorGroup::All(items) => items.iter().try_fold(Guard::Always, |guard, item| {
                self.group(tree, id, item).map(|test| guard.and(test))
            }),
            SelectorGroup::Is(items) | SelectorGroup::Where(items) => {
                Guard::any(items.iter().filter_map(|item| self.group(tree, id, item)))
            }
            SelectorGroup::Not(items) => match Guard::any(items.iter().filter_map(|item| self.group(tree, id, item))) {
                None => Some(Guard::Always),
                Some(Guard::Always) => None,
                Some(guard) => Some(Guard::Not(Box::new(guard))),
            },
        }
    }

    fn filters(&mut self, tree: &Tree, id: NodeId, index: usize, filters: &[(usize, SelectorGroup)]) -> Option<Guard> {
        let mut guard = Guard::Always;
        for (i, group) in filters {
            if *i == index {
                guard = guard.and(self.group(tree, id, group)?);
            }
        }
        Some(guard)
    }

    /// 目标段的直接正向状态由 Style 处理，组合条件与其余段交给响应式守卫。
    fn selector(&mut self, tree: &Tree, id: NodeId, rule: &StyleRule, sheet: &StyleSheet) -> Option<Guard> {
        let ((target, _), prefix) = rule.selector.segments.split_last()?;
        if !self.matches(tree, id, target) { return None; }
        if rule.filters.is_empty() {
            if prefix.is_empty() { return Some(Guard::Always.require(id, 0, target.excluded_states)); }
            return self.prefix(tree, id, prefix, rule, sheet).map(|g| g.require(id, 0, target.excluded_states));
        }
        if rule.filters.iter().any(|(i, _)| *i > prefix.len()) { return None; }
        let local = self.filters(tree, id, prefix.len(), &rule.filters)?;
        let guard = self.prefix(tree, id, prefix, rule, sheet)?;
        Some(guard.and(local).require(id, 0, target.excluded_states))
    }

    fn prefix(&mut self, tree: &Tree, child: NodeId, prefix: &[Segment], rule: &StyleRule, sheet: &StyleSheet) -> Option<Guard> {
        let Some(((seg, comb), rest)) = prefix.split_last() else { return Some(Guard::Always) };
        let candidate = |this: &mut Self, id: NodeId| {
            if !this.matches(tree, id, seg) { return None; }
            let mut guard = if rest.is_empty() { Guard::Always } else { this.prefix(tree, id, rest, rule, sheet)? };
            if !rule.filters.is_empty() {
                guard = guard.and(this.filters(tree, id, rest.len(), &rule.filters)?);
            }
            Some(guard.require(id, seg.states, seg.excluded_states))
        };
        match (*comb)? {
            Combinator::Child => candidate(self, tree.nodes.get(child)?.parent?),
            Combinator::Descendant => {
                let parents = std::iter::successors(logical_parent(tree, child), |&id| logical_parent(tree, id));
                Guard::any(parents.filter_map(|id| candidate(self, id)))
            }
            Combinator::NextSibling => {
                let (siblings, idx) = self.siblings(tree, child)?;
                candidate(self, siblings[idx.checked_sub(1)?])
            }
            Combinator::FollowingSibling => {
                let (siblings, idx) = self.siblings(tree, child)?;
                if prefix.iter().all(|(part, _)| part.states == 0 && part.excluded_states == 0)
                    && !rule.filters.iter().any(|(i, f)| *i < prefix.len() && f.dynamic())
                {
                    let parent = tree.nodes.get(child)?.parent?;
                    let key = (parent, std::ptr::from_ref(rule), prefix.len());
                    let first = if let Some((first, _)) = self.first_match.get(&key) {
                        *first
                    } else {
                        let first = siblings.iter().position(|&id| candidate(self, id).is_some()).unwrap_or(siblings.len());
                        self.first_match.insert(key, (first, sheet.clone()));
                        first
                    };
                    return (first < idx).then_some(Guard::Always);
                }
                Guard::any(siblings[..idx].iter().rev().filter_map(|&id| candidate(self, id)))
            }
        }
    }
}

/// 静态匹配不分配。遇到多个同类祖先或兄弟时，其中任意一条路径成立即可。
enum Guard {
    Always,
    State(NodeId, u16, u16),
    Both(Box<(Guard, Guard)>),
    Any(Vec<Guard>),
    Not(Box<Guard>),
}

impl Guard {
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Always, x) | (x, Self::Always) => x,
            (a, b) => Self::Both(Box::new((a, b))),
        }
    }

    fn require(self, id: NodeId, positive: u16, negative: u16) -> Self {
        if positive | negative == 0 { return self; }
        let condition = Self::State(id, positive, negative);
        match self {
            Self::Always => condition,
            guard => Self::Both(Box::new((condition, guard))),
        }
    }

    fn any(mut choices: impl Iterator<Item = Guard>) -> Option<Self> {
        let first = choices.next()?;
        if matches!(first, Self::Always) {
            return Some(first);
        }
        let Some(second) = choices.next() else { return Some(first) };
        let mut all = vec![first];
        for choice in std::iter::once(second).chain(choices) {
            if matches!(choice, Self::Always) {
                return Some(Self::Always);
            }
            all.push(choice);
        }
        Some(Self::Any(all))
    }

    fn bind(self, tree: &TreeRef) -> RuleCondition {
        match self {
            Self::Always => Rc::new(|| true),
            Self::State(id, positive, negative) => {
                let mask = positive | negative;
                let mut states = {
                    let t = tree.borrow();
                    let node = t.nodes.cold(id).and_then(|c| c.sheet.as_deref());
                    let mut states = node.and_then(|n| n.extra_states.clone()).unwrap_or_default();
                    if let Some(node) = node {
                        for (_, supplied, _) in &node.base_styles {
                            states = states.overlay(supplied);
                        }
                    }
                    states
                };
                let track = mask & TRACKABLE & !states.provided_bits();
                if track != 0 {
                    states = states.with_own_bits(ensure_node_states(tree, id, track), track);
                }
                Rc::new(move || states.current(mask) == positive && positive & negative == 0)
            }
            Self::Both(pair) => {
                let (left, right) = *pair;
                let (a, b) = (left.bind(tree), right.bind(tree));
                Rc::new(move || a() && b())
            }
            Self::Not(guard) => {
                let test = guard.bind(tree);
                Rc::new(move || !test())
            }
            Self::Any(choices) => {
                let tests: Vec<_> = choices.into_iter().map(|choice| choice.bind(tree)).collect();
                Rc::new(move || tests.iter().any(|test| test()))
            }
        }
    }
}
