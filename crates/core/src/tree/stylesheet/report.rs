//! 记录层叠引擎实际命中的规则及其条件。生成报告时只读当前状态，不再次匹配选择器或求值属性。
use super::*;
use crate::property::registry::ValueSource;
use crate::testing::{CascadeRule, ElementInfo, StyleSnapshot};

#[derive(Default)]
pub(in crate::tree) struct Captures {
    pub(super) traces: HashMap<NodeId, Trace>,
    // 未使用样式表的组件通常不会保留部位名，只在调试快照中收集。
    pub(super) parts: HashMap<NodeId, std::borrow::Cow<'static, str>>,
}

impl Captures {
    pub(super) fn remove(&mut self, id: &NodeId) {
        self.parts.remove(id);
        self.traces.remove(id);
    }
}

pub(super) struct Trace {
    states: States,
    mask: u16,
    rules: Vec<Match>,
}

struct Match {
    selector: String,
    depth: usize,
    order: u32,
    specificity: (u16, u16),
    style: Style,
    on: Option<reactive::Memo<bool>>,
}

impl Trace {
    pub(super) fn new(states: &States, mask: u16) -> Self {
        Self {
            states: states.clone(),
            mask,
            rules: Vec::new(),
        }
    }

    pub(super) fn record(
        &mut self,
        sheets: &[(usize, StyleSheet)],
        depth: usize,
        order: u32,
        specificity: (u16, u16),
        style: &Style,
        on: Option<reactive::Memo<bool>>,
    ) {
        let Some(rule) = sheets
            .iter()
            .find(|(d, _)| *d == depth)
            .and_then(|(_, s)| s.rules().get(order as usize))
        else {
            return;
        };
        self.rules.push(Match {
            selector: rule.selector_text(),
            depth,
            order,
            specificity,
            style: style.clone(),
            on,
        });
    }
}

#[derive(Clone, Copy)]
enum Origin {
    Part,
    Instance,
    Rule(usize),
}

impl Tree {
    pub(in crate::tree) fn cascade_snapshot(
        &self,
        id: NodeId,
        info: ElementInfo,
        inherited: &mut Vec<PropSet>,
    ) -> StyleSnapshot {
        inherited.truncate(info.node.depth);
        let mut inheritable = inherited.last().copied().unwrap_or_default();
        let node = self.nodes.cold(id).and_then(|c| c.sheet.as_deref());
        let mut rules = Vec::<CascadeRule>::new();
        let mut winners = HashMap::<PropId, Vec<(u16, Origin)>>::new();
        if let Some(trace) = self
            .stylesheets
            .reports
            .as_ref()
            .and_then(|m| m.traces.get(&id))
            && let Some(sheet) = node
            && !sheet.frozen
        {
            let bits = trace.states.current(trace.mask);
            let mut apply = |s: &Style, on: Option<reactive::Memo<bool>>, origin: Origin| {
                let mut props = PropSet::EMPTY;
                if on.is_none_or(|enabled| enabled.get_untracked()) {
                    s.active_declarations(bits, |prop, mask| {
                        props.insert(prop);
                        if !sheet.sheet_props.contains(prop) || sheet.inline_props.contains(prop) {
                            return;
                        }
                        let layers = winners.entry(prop).or_default();
                        layers.retain(|(previous, _)| !crate::style::replaced_by(*previous, mask));
                        layers.push((mask, origin));
                    });
                }
                props
            };
            for (s, _, on) in sheet.base_styles.iter().filter(|(s, _, _)| s.is_part()) {
                apply(s, *on, Origin::Part);
            }
            for hit in &trace.rules {
                let props = apply(&hit.style, hit.on, Origin::Rule(rules.len()));
                if !props.is_empty() {
                    rules.push(CascadeRule {
                        selector: hit.selector.clone(),
                        depth: hit.depth,
                        order: hit.order,
                        specificity: hit.specificity,
                        properties: props.iter().map(PropId::name).collect(),
                        applied: vec![],
                    });
                }
            }
            for (s, _, on) in sheet.base_styles.iter().filter(|(s, _, _)| !s.is_part()) {
                apply(s, *on, Origin::Instance);
            }
        }
        let display = [
            PropId::BACKGROUND,
            PropId::COLOR,
            PropId::BORDER_COLOR,
            PropId::BORDER_WIDTH,
            PropId::OPACITY,
            PropId::FONT_SIZE,
            PropId::FONT_WEIGHT,
            PropId::RADIUS_TOP_LEFT,
            PropId::RADIUS_TOP_RIGHT,
            PropId::RADIUS_BOTTOM_LEFT,
            PropId::RADIUS_BOTTOM_RIGHT,
            PropId::PADDING_TOP,
            PropId::PADDING_RIGHT,
            PropId::PADDING_BOTTOM,
            PropId::PADDING_LEFT,
            PropId::GAP_X,
            PropId::GAP_Y,
            PropId::WIDTH,
            PropId::HEIGHT,
        ];
        let mut sources = vec![];
        for prop in display
            .into_iter()
            .chain(winners.keys().copied().filter(|p| !display.contains(p)))
        {
            let source = match self.local_prop_source(id, prop) {
                Some(ValueSource::Animated) => "animated",
                Some(ValueSource::Override) => "override",

                fallback => match winners
                    .get(&prop)
                    .and_then(|v| v.iter().max_by_key(|(m, _)| *m))
                    .map(|(_, o)| *o)
                {
                    Some(Origin::Rule(index)) => {
                        rules[index].applied.push(prop.name());
                        "rule"
                    }
                    Some(Origin::Part) => "part",
                    Some(Origin::Instance) => "instance",
                    None if fallback == Some(ValueSource::Style) => "style",
                    None if fallback == Some(ValueSource::Bound) => "binding",
                    None if fallback == Some(ValueSource::Static) => "static",
                    None if inheritable.contains(prop) => "inherited",
                    None => "default",
                },
            };
            if source != "default" && prop.metadata().inherited {
                inheritable.insert(prop);
            }
            sources.push((prop.name(), source));
        }
        inherited.push(inheritable);
        for prop in [PropId::RADIUS, PropId::PADDING, PropId::GAP] {
            if prop
                .targets()
                .iter()
                .all(|p| self.overrides.contains_key(&(id, *p)))
            {
                sources.push((prop.name(), "override"));
            }
        }
        for rule in &mut rules {
            rule.applied.sort_unstable();
        }
        StyleSnapshot {
            info,
            tag: node_tag(self, id).map(str::to_owned),
            part: node_part(self, id).map(str::to_owned).or_else(|| {
                self.stylesheets
                    .reports
                    .as_ref()?
                    .parts
                    .get(&id)
                    .map(ToString::to_string)
            }),
            classes: node
                .map(|n| n.classes.iter().map(ToString::to_string).collect())
                .unwrap_or_default(),
            sources,
            rules,
        }
    }
}
