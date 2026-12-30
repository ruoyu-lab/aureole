//! 逻辑伪类在同一个节点上求值，不把分支展开为多条规则。

use super::{ChildPosition, Combinator, CompoundSelector, State, StyleRule};
use std::fmt::Write;

/// 同一节点上的选择条件。用 [StyleRule::filter] 限制目标，或 [StyleRule::filter_at] 限制选择器链的指定段。
/// 分支可以嵌套，多个独立条件相交。每条规则只参与一次层叠。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SelectorGroup {
    /// 单个复合选择器。
    Compound(CompoundSelector),
    /// 同时满足所有条件，特异性相加。
    All(Vec<Self>),
    /// `:is(...)`，满足任一分支。特异性取全部分支中的最大值。
    Is(Vec<Self>),
    /// `:where(...)`，满足任一分支。特异性为零。
    Where(Vec<Self>),
    /// `:not(...)`，所有分支均不匹配。特异性取全部分支中的最大值。
    Not(Vec<Self>),
}

impl From<CompoundSelector> for SelectorGroup {
    fn from(compound: CompoundSelector) -> Self { Self::Compound(compound) }
}

impl SelectorGroup {
    /// 匹配任一复合选择器，如 `:is(.primary, button:hover)`。
    pub fn is(options: impl IntoIterator<Item = impl Into<Self>>) -> Self {
        Self::Is(options.into_iter().map(Into::into).collect())
    }

    /// 匹配任一复合选择器，不增加规则特异性。
    pub fn where_any(options: impl IntoIterator<Item = impl Into<Self>>) -> Self {
        Self::Where(options.into_iter().map(Into::into).collect())
    }

    /// 排除任意一个匹配项，如 `:not(.muted, :disabled)`。
    pub fn not_any(options: impl IntoIterator<Item = impl Into<Self>>) -> Self {
        Self::Not(options.into_iter().map(Into::into).collect())
    }

    fn specificity(&self) -> (u16, u16) {
        match self {
            Self::Compound(segment) => segment.specificity(),
            Self::All(items) => items.iter().map(Self::specificity).fold((0, 0), add),
            Self::Is(items) | Self::Not(items) => items.iter().map(Self::specificity).max().unwrap_or_default(),
            Self::Where(_) => (0, 0),
        }
    }

    pub(crate) fn dynamic(&self) -> bool {
        match self {
            Self::Compound(s) => s.states | s.excluded_states != 0,
            Self::All(items) | Self::Is(items) | Self::Not(items) | Self::Where(items) => items.iter().any(Self::dynamic),
        }
    }

    // 仅当每条可命中路径都有正向键时才允许分桶。任何一个分支是通配或纯否定都需回到通配桶。
    pub(super) fn index_keys<'a>(&'a self, out: &mut Vec<&'a CompoundSelector>) -> bool {
        let start = out.len();
        let covered = match self {
            Self::Compound(s) if s.part.is_some() || !s.classes.is_empty() || s.tag.is_some() => {
                out.push(s);
                true
            }
            Self::Compound(_) | Self::Not(_) => false,
            Self::All(items) => items.iter().any(|item| item.index_keys(out)),
            Self::Where(items) | Self::Is(items) => !items.is_empty() && items.iter().all(|item| item.index_keys(out)),
        };
        if !covered { out.truncate(start); }
        covered
    }

    fn write(&self, out: &mut String) {
        let (prefix, items) = match self {
            Self::Compound(s) => return compound_text(s, out),
            Self::All(parts) => {
                for part in parts { part.write(out); }
                return;
            }
            Self::Is(parts) => (":is(", parts),
            Self::Not(parts) => (":not(", parts),
            Self::Where(parts) => (":where(", parts),
        };
        out.push_str(prefix);
        for (i, part) in items.iter().enumerate() {
            if i > 0 { out.push_str(", "); }
            let start = out.len();
            part.write(out);
            if start == out.len() { out.push('*'); }
        }
        out.push(')');
    }
}

fn add((a, b): (u16, u16), (c, d): (u16, u16)) -> (u16, u16) {
    (a.saturating_add(c), b.saturating_add(d))
}

impl StyleRule {
    /// 在最右端附加一个匹配条件。可多次调用，所有条件必须同时成立。
    ///
    /// ```
    /// use aureole_core::{CompoundSelector as C, Selector, SelectorGroup, Style, StyleRule};
    /// let rule = StyleRule::new(Selector::simple(C::tag("button")), Style::new().height(32))
    ///     .filter(SelectorGroup::is([C::class("save"), C::class("submit")]));
    /// assert_eq!(rule.specificity(), (1, 1));
    /// ```
    pub fn filter(self, test: SelectorGroup) -> Self {
        let target = self.selector.segments.len().saturating_sub(1);
        self.filter_at(target, test)
    }

    /// 在指定复合段附加条件，下标从最左端的 0 开始。指定的段不存在时该规则不匹配。
    pub fn filter_at(mut self, segment: usize, test: SelectorGroup) -> Self {
        self.filters.push((segment, test));
        self
    }

    /// 完整规则的特异性，包含逻辑伪类的权重。
    pub fn specificity(&self) -> (u16, u16) {
        self.filters.iter().map(|(_, test)| test.specificity()).fold(self.selector.specificity(), add)
    }

    pub(crate) fn selector_text(&self) -> String {
        let mut out = String::new();
        for (index, (segment, comb)) in self.selector.segments.iter().enumerate() {
            let start = out.len();
            compound_text(segment, &mut out);
            for (_, filter) in self.filters.iter().filter(|(i, _)| *i == index) { filter.write(&mut out); }
            if start == out.len() { out.push('*'); }
            if let Some(comb) = comb {
                out.push_str(match comb {
                    Combinator::Descendant => " ",
                    Combinator::Child => " > ",
                    Combinator::NextSibling => " + ",
                    Combinator::FollowingSibling => " ~ ",
                });
            }
        }
        out
    }
}

fn compound_text(s: &CompoundSelector, out: &mut String) {
    if let Some(tag) = &s.tag { out.push_str(tag); }
    for name in &s.classes { let _ = write!(out, ".{name}"); }
    if let Some(part) = &s.part { let _ = write!(out, "::{part}"); }
    for name in &s.excluded_classes { let _ = write!(out, ":not(.{name})"); }
    for (state, name) in State::ALL.into_iter().zip(["hover", "focus", "pressed", "selected", "checked", "open", "disabled"]) {
        if s.states & state.bit() != 0 { let _ = write!(out, ":{name}"); }
        if s.excluded_states & state.bit() != 0 { let _ = write!(out, ":not(:{name})"); }
    }
    for p in &s.positions {
        match p {
            ChildPosition::First => out.push_str(":first_child"),
            ChildPosition::Last => out.push_str(":last_child"),
            ChildPosition::Only => out.push_str(":only_child"),
            ChildPosition::Nth { step, offset } | ChildPosition::NthLast { step, offset } => {
                let name = if matches!(p, ChildPosition::Nth { .. }) { "nth_child" } else { "nth_last_child" };
                let _ = write!(out, ":{name}(");
                match (*step, *offset) {
                    (2, 0) => out.push_str("even"),
                    (2, 1) => out.push_str("odd"),
                    (0, b) => { let _ = write!(out, "{b}"); }
                    (a, 0) => { let _ = write!(out, "{a}n"); }
                    (a, b) => { let _ = write!(out, "{a}n{b:+}"); }
                }
                out.push(')');
            }
        }
    }
}
