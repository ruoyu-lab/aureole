//! 元素树侧的样式表层叠引擎：管理子树作用域样式表、节点类名集合与按需增量重算。
//!
//! - 没有挂载任何样式表的树：`stylesheets.is_empty()` 一步短路，零开销；
//! - 静止帧：`sheets_dirty == false` 一步短路，零开销；
//! - 仅在样式表热更新、类名变化、子树增删或首次挂载时增量重算受影响子树，
//!   并将样式表动态绑定放进节点独立的 [`Scope`]，重算或卸载时自动释放旧副作用；
//! - 元素直接设的内联属性（`inline_props`）永远优先于样式表规则；失配属性精准调用注册表 `reset` 归位。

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
use crate::stylesheet::{Combinator, CompoundSelector, ElementSheetProps, RuleCondition, Selector, StyleSheet, split_classes};

use crate::style::{AppliedStyle, AppliedStyles};

/// 挂在节点冷存储 [`super::node::Cold`] 上的样式表状态（仅用到了类名、部位或样式表的子树节点才分配）。
pub(crate) struct NodeSheetState {
    /// 控件或自定义组件内部部位名（如 `"thumb"`、`"track"`、`"header"`）
    pub(crate) part: Option<std::borrow::Cow<'static, str>>,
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
    /// 节点按需创建的可追踪状态信号（悬停、按下、焦点、禁用）
    pub(super) own_states: Option<OwnStates>,
    /// 元素自带的外部状态（来自 `style_with`）
    extra_states: Option<States>,
    /// 本节点的安排掩码（滚动、绕排、网格），校验 `applies_to` 用
    kind_mask: KindMask,
}

impl Default for NodeSheetState {
    fn default() -> Self {
        Self {
            part: None,
            static_classes: Vec::new(),
            dynamic_classes: Vec::new(),
            toggle_classes: Vec::new(),
            classes: Vec::new(),
            inline_props: PropSet::EMPTY,
            base_styles: Vec::new(),
            default_direction: None,
            sheet_props: PropSet::EMPTY,
            scope: None,
            own_states: None,
            extra_states: None,
            kind_mask: KindMask::CONTAINER,
        }
    }
}

impl NodeSheetState {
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
    let in_sheet = tree.borrow().stylesheets.mounting_depth > 0;
    let Some(props) = sheet_props else {
        if in_sheet || own_states.is_some() {
            let base_styles = if in_sheet { applied_styles.into_vec() } else { Vec::new() };
            let mut t = tree.borrow_mut();
            if let Some(cold) = t.nodes.cold_mut(id) {
                cold.sheet = Some(Box::new(NodeSheetState { part: if in_sheet { part } else { None }, inline_props, base_styles, default_direction, kind_mask, own_states, ..Default::default() }));
            }
            if in_sheet {
                t.stylesheets.mark_dirty();
            }
        }
        return;
    };

    let ElementSheetProps { static_classes, dynamic_classes, toggle_classes, stylesheet, extra_states } = *props;
    let dyn_count = dynamic_classes.len();
    let toggle_count = toggle_classes.len();
    let in_sheet = in_sheet || stylesheet.is_some();

    {
        let mut t = tree.borrow_mut();
        if let Some(cold) = t.nodes.cold_mut(id) {
            let mut state = NodeSheetState {
                part,
                static_classes,
                dynamic_classes: vec![Vec::new(); dyn_count],
                toggle_classes: Vec::with_capacity(toggle_count),
                classes: Vec::new(),
                inline_props,
                base_styles: if in_sheet { applied_styles.into_vec() } else { Vec::new() },
                default_direction,
                sheet_props: PropSet::EMPTY,
                scope: None,
                own_states,
                extra_states,
                kind_mask,
            };
            for (name, _) in &toggle_classes {
                state.toggle_classes.push((name.clone(), false));
            }
            state.rebuild_classes();
            cold.sheet = Some(Box::new(state));
        }
        if !t.stylesheets.is_empty() {
            t.stylesheets.mark_dirty();
        }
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
    if let Some(scope) = tree.nodes.cold_mut(id).and_then(|c| c.sheet.as_deref_mut()).and_then(|s| s.scope.take()) {
        scope.dispose();
    }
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
                if !seen.insert(id) {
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
    for id in visited {
        recompute_node(tree, id, &mut candidates);
    }
}

/// 单个节点收集全部覆盖它的祖先样式表，匹配规则、层叠合并并更新节点绑定。
fn recompute_node(tree: &TreeRef, id: NodeId, candidates: &mut Vec<usize>) {
    // 1. 读出节点当前元信息、内联属性集合以及覆盖它的样式表链（由外到内，遇 scoped 隔离边界停止）
    struct MatchHit {
        sheet_depth: usize,
        specificity: (u16, u16),
        order: u32,
        style: Style,
        condition: Option<RuleCondition>,
        ancestor_states: Vec<(NodeId, u16)>,
    }

    let (hits, base_styles, default_direction, inline_props, prev_sheet_props, kind_mask, extra_states) = {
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
                let mut ancestor_states = Vec::new();
                if matches_selector(&t, id, &rule.selector, &mut ancestor_states) {
                    let target_states = rule.selector.target().map_or(0, |seg| seg.states);
                    let style = rule.style.with_state_mask(target_states);
                    hits.push(MatchHit {
                        sheet_depth: *sheet_depth,
                        specificity: rule.selector.specificity(),
                        order: rule.order,
                        style,
                        condition: rule.condition.clone(),
                        ancestor_states,
                    });
                }
            }
        }
        (hits, base_styles, default_direction, inline_props, prev_sheet_props, kind_mask, extra_states)
    };

    if hits.is_empty() && base_styles.is_empty() && prev_sheet_props.is_empty() {
        return;
    }

    // 2. 按 (样式表深度, 特异性, 书写序) 从低到高排序并层叠合并
    let mut hits = hits;
    hits.sort_by_key(|h| (h.sheet_depth, h.specificity, h.order));

    // 先确保所有被引用的祖先状态都在对应祖先节点上装好状态追踪信号
    type AncestorConds = Vec<(Signal<u16>, u16)>;
    let mut resolved_ancestor_conds: Vec<(usize, AncestorConds)> = Vec::new();
    for (hi, hit) in hits.iter().enumerate() {
        if !hit.ancestor_states.is_empty() {
            let mut pairs = Vec::with_capacity(hit.ancestor_states.len());
            for &(anc_id, mask) in &hit.ancestor_states {
                let bits = ensure_node_states(tree, anc_id, mask & TRACKABLE);
                pairs.push((bits, mask));
            }
            resolved_ancestor_conds.push((hi, pairs));
        }
    }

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
    let scope = Scope::new();
    let (new_props, new_anims) = scope.run(|| {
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
        for (hi, hit) in hits.iter().enumerate() {
            let anc = resolved_ancestor_conds.iter().find(|(i, _)| *i == hi).map(|(_, p)| p.clone());
            match (anc, &hit.condition) {
                (Some(pairs), Some(rule_cond)) => {
                    let rule_cond = rule_cond.clone();
                    let cond = reactive::memo(move || rule_cond() && pairs.iter().all(|(sig, mask)| sig.get() & *mask == *mask));
                    let (next_states, cond_bit) = cond_states.with_cond_memo(cond);
                    cond_states = next_states;
                    merged = merged.extend_with_cond(&hit.style, cond_bit);
                }
                (Some(pairs), None) => {
                    let cond = reactive::memo(move || pairs.iter().all(|(sig, mask)| sig.get() & *mask == *mask));
                    let (next_states, cond_bit) = cond_states.with_cond_memo(cond);
                    cond_states = next_states;
                    merged = merged.extend_with_cond(&hit.style, cond_bit);
                }
                (None, Some(rule_cond)) => {
                    let rule_cond = rule_cond.clone();
                    let cond = reactive::memo(move || rule_cond());
                    let (next_states, cond_bit) = cond_states.with_cond_memo(cond);
                    cond_states = next_states;
                    merged = merged.extend_with_cond(&hit.style, cond_bit);
                }
                (None, None) => {
                    merged = merged.extend(&hit.style);
                }
            }
        }
        for (bs, _, on) in base_styles.iter().filter(|(bs, _, _)| !bs.is_part()) {
            merge_applied(&mut merged, &mut cond_states, bs, *on);
        }
        let (props, anims) = merged.resolve_for_node(&cond_states);
        let mut written = PropSet::EMPTY;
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
    });

    // 4. 还原之前命中过、本次失配（且未被内联覆盖）的属性，并写入新过渡与新作用域
    let mut restore_default_dir = None;
    {
        let mut t = tree.borrow_mut();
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
            state.scope = Some(scope);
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
        if new_bits & DISABLED != 0 {
            set(DISABLED, is_disabled);
        }
    }

    bits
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
        taffy::Display::Grid => "grid",
        _ => match style.flex_direction {
            taffy::FlexDirection::Column => "column",
            _ => "row",
        },
    })
}

fn node_part(tree: &Tree, id: NodeId) -> Option<&str> {
    tree.nodes.cold(id).and_then(|c| c.sheet.as_deref()).and_then(|s| s.part.as_deref())
}

fn node_matches_compound(tree: &Tree, id: NodeId, seg: &CompoundSelector) -> bool {
    let tag = node_tag(tree, id);
    let part = node_part(tree, id);
    let classes: &[Box<str>] = tree.nodes.cold(id).and_then(|c| c.sheet.as_deref()).map_or(&[], |s| &s.classes);
    seg.matches_static(tag, part, classes)
}

/// 从右向左递归验证完整选择器链（支持 `>` 直接子代、空格后代、`+` 相邻兄弟），并收集非目标段上的动态状态要求。
fn matches_selector(tree: &Tree, id: NodeId, selector: &Selector, ancestor_states: &mut Vec<(NodeId, u16)>) -> bool {
    let Some(last_idx) = selector.segments.len().checked_sub(1) else { return false };
    if !node_matches_compound(tree, id, &selector.segments[last_idx].0) {
        return false;
    }
    if last_idx == 0 {
        return true;
    }
    matches_prefix(tree, id, &selector.segments, last_idx - 1, ancestor_states)
}

fn matches_prefix(
    tree: &Tree,
    child: NodeId,
    segments: &[(CompoundSelector, Option<Combinator>)],
    idx: usize,
    ancestor_states: &mut Vec<(NodeId, u16)>,
) -> bool {
    let (seg, comb) = &segments[idx];
    let Some(comb) = comb else { return false };
    match comb {
        Combinator::Child => {
            let Some(parent) = tree.nodes.get(child).and_then(|n| n.parent) else { return false };
            if !node_matches_compound(tree, parent, seg) {
                return false;
            }
            let saved = ancestor_states.len();
            if seg.states != 0 {
                ancestor_states.push((parent, seg.states));
            }
            if idx == 0 || matches_prefix(tree, parent, segments, idx - 1, ancestor_states) {
                true
            } else {
                ancestor_states.truncate(saved);
                false
            }
        }
        Combinator::Descendant => {
            let mut cursor = logical_parent(tree, child);
            while let Some(anc) = cursor {
                if node_matches_compound(tree, anc, seg) {
                    let saved = ancestor_states.len();
                    if seg.states != 0 {
                        ancestor_states.push((anc, seg.states));
                    }
                    if idx == 0 || matches_prefix(tree, anc, segments, idx - 1, ancestor_states) {
                        return true;
                    }
                    ancestor_states.truncate(saved);
                }
                cursor = logical_parent(tree, anc);
            }
            false
        }
        Combinator::NextSibling => {
            let Some(parent) = tree.nodes.get(child).and_then(|n| n.parent) else { return false };
            let Some(siblings) = tree.nodes.get(parent).map(|n| &n.children) else { return false };
            let Some(pos) = siblings.iter().position(|&c| c == child) else { return false };
            if pos == 0 {
                return false;
            }
            let prev = siblings[pos - 1];
            if !node_matches_compound(tree, prev, seg) {
                return false;
            }
            let saved = ancestor_states.len();
            if seg.states != 0 {
                ancestor_states.push((prev, seg.states));
            }
            if idx == 0 || matches_prefix(tree, prev, segments, idx - 1, ancestor_states) {
                true
            } else {
                ancestor_states.truncate(saved);
                false
            }
        }
    }
}
