//! 预览树的身份与挂载分离。先在候选图上算完差异，再由各个挂载点的 each 提交。
//! 路径、字节偏移都不是节点身份。稳定名称只在当前父节点内有效。
use super::Graph;
use crate::bindings::{Binding, Val, ViewBindings};
use crate::runtime::{self, eval_expr, render_node};
use aureole_core::{Element, Style, scroll, scroll_x, scroll_y, scroll_y_fit};
use markup_syntax::{AttrIr, ClassIr, DeclIr, ExprIr, LiteralIr, NodeIr, schema, slots};
use reactive::{Signal, memo};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

#[derive(Default, Clone, PartialEq)]
struct Appearance {
    classes: Vec<ClassIr>,
    decls: Vec<DeclIr>,
    text: Option<ExprIr>,
}

fn literal(attr: &AttrIr) -> Option<DeclIr> {
    let key = attr.name.as_str();
    if !schema::is_style_prop(key) || matches!(key, "animation" | "grid_area" | "transition") {
        return None;
    }
    let value = match &attr.value {
        ExprIr::Literal(v, _) => match v {
            LiteralIr::Dimension(n, u) => format!("{n}{u}"),
            LiteralIr::Float(n) => n.to_string(),
            LiteralIr::Int(n) => n.to_string(),
            LiteralIr::Bool(b) => b.to_string(),
            LiteralIr::Color(s) | LiteralIr::Str(s) => s.clone(),
        },
        ExprIr::Ident(name, _) if schema::is_view_keyword(key, name) => name.clone(),
        _ => return None,
    };
    Some(DeclIr { prop: key.to_owned(), value, span: attr.span, animation: None })
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Identity(String, String);

fn identity(node: &NodeIr) -> Identity {
    let NodeIr::Element(el) = node else {
        return Identity(if matches!(node, NodeIr::If { .. }) { "if" } else { "for" }.into(), String::new());
    };
    let attr = |key| el.attrs.iter().find(|a| a.name == key).map(|a| &a.value);
    let name = match attr("name") {
        Some(ExprIr::Literal(LiteralIr::Str(s), _)) => format!("#{s}"),
        _ => match el.args.first().or_else(|| attr("value")) {
            Some(ExprIr::Ident(s, _)) => format!("={s}"),
            _ => String::new(),
        },
    };
    Identity(el.tag.clone(), name)
}

struct Entry {
    // 源码坐标独立于节点身份。复用控件时按当前版本读取。
    span: markup_syntax::Span,
    #[cfg(feature = "devtools")]
    sources: Vec<aureole_core::StyleOrigin>,
    identity: Identity,
    head: NodeIr,
    dependencies: Vec<(String, u64)>,
    skin: Appearance,
    children: Vec<u64>,
}

#[derive(Default)]
pub(super) struct Plan {
    pub(super) roots: HashMap<String, u64>,
    nodes: HashMap<u64, Entry>,
    serial: u64,
    pub(super) reused: usize,
    pub(super) created: usize,
}

impl Plan {
    pub(super) fn len(&self) -> usize {
        self.nodes.len()
    }

    pub(super) fn build(graph: &Graph, old: Option<&Plan>) -> Self {
        let mut plan = Plan { serial: old.map_or(0, |p| p.serial), ..Self::default() };
        for key in graph.pages.keys() {
            plan.page(graph, old, key);
        }
        plan
    }

    fn page(&mut self, graph: &Graph, old: Option<&Plan>, key: &str) {
        if self.roots.contains_key(key) {
            return;
        }
        let page = &graph.pages[key];
        for target in page.children.values() {
            self.page(graph, old, target);
        }
        let root = page.ir.root.clone();
        #[cfg(feature = "devtools")]
        let doc = crate::origin::Document::new(key, &graph.files[key]);
        let before = old.and_then(|p| p.roots.get(key)).copied();
        let id = self.build_node(
            root,
            page,
            old,
            before,
            false,
            #[cfg(feature = "devtools")]
            &doc,
        );
        self.roots.insert(key.to_owned(), id);
    }

    fn build_node(
        &mut self,
        mut head: NodeIr,
        page: &super::Page,
        old: Option<&Plan>,
        before: Option<u64>,
        nested: bool,
        #[cfg(feature = "devtools")] doc: &crate::origin::Document<'_>,
    ) -> u64 {
        #[cfg(feature = "devtools")]
        let sources = doc.node(&head);
        let span = match &head {
            NodeIr::Element(el) => el.span,
            _ => markup_syntax::Span::default(),
        };
        let label = identity(&head);
        let mut skin = Appearance::default();
        let mut children = Vec::new();
        let mut is_scroll = false;
        if let NodeIr::Element(el) = &mut head {
            is_scroll = matches!(el.tag.as_str(), "scroll" | "scroll_x" | "scroll_y" | "scroll_y_fit")
                && el.children.len() == 1
                && matches!(el.children[0], NodeIr::Element(_));
            if is_scroll || matches!(el.tag.as_str(), "column" | "row" | "grid" | "flow" | "rect") {
                children = std::mem::take(&mut el.children);
            }
        }
        if nested {
            match &mut head {
                NodeIr::For { body, .. } if matches!(body.as_slice(), [NodeIr::Element(_)]) => {
                    children.append(body);
                }
                NodeIr::If { then_branch, else_branch, .. }
                    if matches!(then_branch.as_slice(), [NodeIr::Element(_)])
                        && matches!(else_branch.as_slice(), [] | [NodeIr::Element(_)]) =>
                {
                    children.append(then_branch);
                    children.append(else_branch);
                }
                _ => {}
            }
        }
        head.clear_spans();
        if let NodeIr::Element(el) = &mut head
            && !schema::is_custom_component(&el.tag)
            && el.tag != "slot"
        {
            skin.classes = std::mem::take(&mut el.classes);
            skin.decls = std::mem::take(&mut el.style);
            if matches!(el.tag.as_str(), "text_field" | "text_area" | "text") {
                let field = if el.tag == "text" { "value" } else { "placeholder" };
                if el.tag == "text" && !el.args.is_empty() {
                    skin.text = Some(el.args.remove(0));
                } else if let Some(i) = el.attrs.iter().position(|a| a.name == field) {
                    skin.text = Some(el.attrs.remove(i).value);
                }
            }
            // 属性顺序参与简写覆盖。只在所有直接样式值都能按声明编译时一起提取。
            let style_attrs = el.attrs.iter().filter(|a| schema::is_style_prop(&a.name));
            if let Some(extra) = style_attrs.map(literal).collect::<Option<Vec<_>>>()
                && !extra.is_empty()
                && crate::sheet::compile_style_ir(&extra).is_ok()
            {
                skin.decls.extend(extra);
                el.attrs.retain(|a| !schema::is_style_prop(&a.name));
            }
        }
        let mut dependencies = Vec::new();
        head.visit_elements(&mut |el| {
            if let Some(path) = page.children.get(&el.tag) {
                dependencies.push((path.clone(), self.roots[path]));
            }
            if let Some(alias) = page.aliases.get(&el.tag) {
                dependencies.push((alias.clone(), 0));
            }
        });
        let previous = before.and_then(|id| old?.nodes.get(&id));
        let mut reuse = previous.is_some_and(|e| e.head == head && e.dependencies == dependencies);
        let mut siblings: HashMap<&Identity, VecDeque<u64>> = HashMap::new();
        if let (true, Some(plan), Some(prev)) = (reuse, old, previous) {
            for &id in &prev.children {
                siblings.entry(&plan.nodes[&id].identity).or_default().push_back(id);
            }
        }
        let children: Vec<_> = children
            .into_iter()
            .map(|n| {
                let prior = siblings.get_mut(&identity(&n)).and_then(VecDeque::pop_front);
                self.build_node(
                    n,
                    page,
                    old,
                    prior,
                    true,
                    #[cfg(feature = "devtools")]
                    doc,
                )
            })
            .collect();
        // 滚动视口只有一个内容根；根类型改变时也要更新持有它的视口。
        if is_scroll && previous.is_some_and(|e| e.children != children) {
            reuse = false;
        }
        let id = if reuse {
            self.reused += 1;
            before.unwrap()
        } else {
            self.serial += 1;
            self.created += 1;
            self.serial
        };
        self.nodes.insert(
            id,
            Entry {
                #[cfg(feature = "devtools")]
                sources,
                span,
                identity: label,
                head,
                skin,
                dependencies,
                children,
            },
        );
        id
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Live {
    graph: Signal<Rc<Graph>>,
    id: u64,
}

#[derive(Clone, PartialEq)]
enum Kind {
    Node,
    Branch(bool),
    Item(String, Val),
}

#[derive(Clone, PartialEq)]
struct Row {
    id: u64,
    key: String,
    kind: Kind,
}

impl Live {
    pub(super) fn new(graph: Signal<Rc<Graph>>, id: u64) -> Self {
        Self { graph, id }
    }

    fn rows(self, bindings: &ViewBindings) -> Vec<Row> {
        let g = self.graph.get();
        let Some(node) = g.plan.nodes.get(&self.id) else { return Vec::new() };
        let mut rows = Vec::new();
        for &id in &node.children {
            match &g.plan.nodes[&id].head {
                NodeIr::Element(e) => {
                    if e.tag == "slot" && e.children.is_empty() && !matches!(bindings.get(slots::outlet(e)), Some(Binding::Slot(_)))
                    {
                        continue;
                    }
                    rows.push(Row { id, key: String::new(), kind: Kind::Node });
                }
                NodeIr::If { cond, else_branch, .. } => {
                    let yes = eval_expr(cond, bindings).as_bool();
                    if yes || !else_branch.is_empty() || g.plan.nodes[&id].children.len() == 2 {
                        let key = g.plan.nodes[&id].children.get(usize::from(!yes)).map_or_else(|| yes.to_string(), u64::to_string);
                        rows.push(Row { id, key, kind: Kind::Branch(yes) });
                    }
                }
                NodeIr::For { item, key, iter, .. } => {
                    if let Val::List(items) = eval_expr(iter, bindings) {
                        for (i, value) in items.into_iter().enumerate() {
                            let key = key.as_ref().map_or_else(
                                || i.to_string(),
                                |k| eval_expr(k, &bindings.with_local(item.clone(), value.clone())).to_display_string(),
                            );
                            let key = match g.plan.nodes[&id].children.first() {
                                Some(root) => format!("{root}/{key}"),
                                None => key,
                            };
                            rows.push(Row { id, key, kind: Kind::Item(item.clone(), value) });
                        }
                    }
                }
            }
        }
        rows
    }

    fn group(self, parent: Element, bindings: &ViewBindings) -> Element {
        let b = bindings.clone();
        let rows = memo(move || self.rows(&b));
        let index = memo(move || {
            rows.with(|items| {
                items
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| matches!(row.kind, Kind::Item(..)))
                    .map(|(i, row)| ((row.id, row.key.clone()), i))
                    .collect::<HashMap<_, _>>()
            })
        });
        let b = bindings.clone();
        parent.each(
            move || rows.get(),
            |row| (row.id, row.key.clone()),
            move |row| {
                let live = Self { id: row.id, ..self };
                let current = live.graph.get_untracked();
                let Some(entry) = current.plan.nodes.get(&row.id) else { return aureole_core::rect() };
                let node = &entry.head;
                match (row.kind, node) {
                    (Kind::Branch(on), NodeIr::If { then_branch, else_branch, .. }) => {
                        if let Some(&id) = entry.children.get(usize::from(!on)) {
                            Self { id, ..self }.render(&b)
                        } else {
                            runtime::wrap_nodes(if on { then_branch } else { else_branch }, &b)
                        }
                    }
                    (Kind::Item(name, _), NodeIr::For { body, .. }) => {
                        let key = (row.id, row.key);
                        let get = move || {
                            let i = index.with(|idx| idx.get(&key).copied());
                            rows.with(|list| match i.and_then(|i| list.get(i)).map(|r| &r.kind) {
                                Some(Kind::Item(_, value)) => value.clone(),
                                _ => Val::None,
                            })
                        };
                        let scope = b.clone().bind(name, Binding::Dynamic(Rc::new(get)));
                        if let Some(&id) = entry.children.first() {
                            Self { id, ..self }.render(&scope)
                        } else {
                            runtime::wrap_nodes(body, &scope)
                        }
                    }
                    _ => live.render(&b),
                }
            },
        )
    }

    pub(crate) fn render(self, bindings: &ViewBindings) -> Element {
        let graph = self.graph.get_untracked();
        let Some(entry) = graph.plan.nodes.get(&self.id) else { return aureole_core::rect() };
        let NodeIr::Element(el) = &entry.head else { return render_node(&entry.head, bindings) };
        if schema::is_custom_component(&el.tag) || el.tag == "slot" {
            return render_node(&entry.head, bindings);
        }
        let content = || Self { id: entry.children[0], ..self }.render(bindings);
        let base = match el.tag.as_str() {
            "scroll" if !entry.children.is_empty() => scroll(content()),
            "scroll_x" if !entry.children.is_empty() => scroll_x(content()),
            "scroll_y" if !entry.children.is_empty() => scroll_y(content()),
            "scroll_y_fit" if !entry.children.is_empty() => scroll_y_fit(content()),
            _ => runtime::build_base_element(el, bindings),
        };
        let node = self.decorate(base, bindings, &el.tag);
        let node = bindings.track_source(node, move || {
            self.graph.with_untracked(|g| g.plan.nodes.get(&self.id).map(|entry| entry.span))
        });
        let built = runtime::apply_element(node, el, bindings);
        if matches!(el.tag.as_str(), "column" | "row" | "grid" | "flow" | "rect") { self.group(built, bindings) } else { built }
    }

    fn decorate(self, node: Element, bindings: &ViewBindings, tag: &str) -> Element {
        let appearance = memo(move || self.graph.with(|g| g.plan.nodes.get(&self.id).map(|e| e.skin.clone())));
        let b = bindings.clone();
        let read_text = move || {
            appearance.with(|skin| {
                skin.as_ref().and_then(|s| s.text.as_ref()).map(|e| eval_expr(e, &b).to_display_string()).unwrap_or_default()
            })
        };
        let node = match tag {
            "text" => aureole_core::text(read_text),
            "text_field" | "text_area" => node.placeholder(read_text),
            _ => node,
        };
        let b = bindings.clone();
        node.class(move || {
            appearance.with(|skin| {
                let mut names = Vec::new();
                if let Some(skin) = skin {
                    for c in &skin.classes {
                        match c {
                            ClassIr::Variant(axis, expr) => {
                                let value = eval_expr(expr, &b).to_display_string();
                                if !value.is_empty() && !value.contains(char::is_whitespace) {
                                    names.push(format!("{axis}-{value}"));
                                }
                            }
                            ClassIr::Static(s) => names.push(s.clone()),
                            ClassIr::When(s, cond) if eval_expr(cond, &b).as_bool() => names.push(s.clone()),
                            ClassIr::Binding(expr) => names.push(eval_expr(expr, &b).to_display_string()),
                            _ => {}
                        }
                    }
                }
                names.join(" ")
            })
        })
        .style(move || {
            let style = appearance
                .with(|skin| skin.as_ref().and_then(|s| crate::sheet::compile_style_ir(&s.decls).ok()).unwrap_or_else(Style::new));
            #[cfg(feature = "devtools")]
            let style = style.with_source_map(move || {
                self.graph.try_with(|g| g.plan.nodes.get(&self.id).map(|e| e.sources.clone())).flatten().unwrap_or_default()
            });
            style
        })
    }
}
