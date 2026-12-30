//! `.aur` 视图运行期解释器：把 [`ViewIr`] + [`ViewBindings`] 求值并构造成真实的 [`Element`] 树。
//!
//! 供调试期热重载引擎使用：视图结构变动时重新求值 [`ViewIr`]，绑定表中的所有 [`Signal`] 原地保留，
//! 样式表则以响应式 `Signal<StyleSheet>` 挂到根节点上，改 `.aurs` 时原地热换、不重建任何元素。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use aureole_core::property::{PropId, PropType};
use aureole_core::theme::{self, tone};
use aureole_core::{
    Align, Date, Direction, Element, Fill, FocusHandle, Justify, Length, Overlay,
    Span, StyleSheet, Time, column, flow, grid, image, path, rect, rich_text, row, scroll,
    scroll_x, scroll_y, scroll_y_fit, span, text, text_area, text_field,
};
use controls::{
    button, calendar, checkbox, color_picker, date_picker, file_picker, label, number_field,
    progress_bar, radio_group, segmented, select, slider, switch, time_picker,
};
use markup_syntax::slots::{self, DEFAULT_SLOT};
use markup_syntax::{
    AttrIr, BinaryOp, ClassIr, ElementIr, EventIr, ExprIr, InterpPart, LiteralIr, NodeIr, UnaryOp, ViewIr,
    schema,
};
use reactive::{Signal, signal};
use scene::Color;

use crate::bindings::{
    ActionFn, Binding, ComponentProps, Val, ViewBindings, apply_exit_spec,
    parse_placement,
};
use crate::sheet::{metric_picker, palette_picker};

/// 视图里用到的名字，各自第一次出现在哪里
pub(crate) type Usage = HashMap<String, markup_syntax::Span>;

/// 视图从外面要的数据和事件
pub(crate) fn collect_component_usage(root: &NodeIr) -> (Usage, Usage) {
    let mut idents = Usage::new();
    let mut events = Usage::new();
    let mut locals = HashSet::new();
    walk_usage(root, &mut locals, &mut idents, &mut events);
    (idents, events)
}

fn walk_usage(
    node: &NodeIr,
    locals: &mut HashSet<String>,
    idents: &mut Usage,
    events: &mut Usage,
) {
    match node {
        NodeIr::Element(el) => {
            for a in &el.args {
                walk_expr_usage(a, locals, idents);
            }
            for expr in el.classes.iter().filter_map(ClassIr::expression) {
                walk_expr_usage(expr, locals, idents);
            }
            for attr in &el.attrs {
                if let ExprIr::Ident(kw, _) = &attr.value
                    && schema::is_view_keyword(&attr.name, kw)
                {
                    continue;
                }
                walk_expr_usage(&attr.value, locals, idents);
            }
            for ev in &el.events {
                match &ev.handler {
                    ExprIr::Ident(name, span) if !locals.contains(name) => {
                        events.entry(name.clone()).or_insert(*span);
                    }
                    ExprIr::Call { callee, args, .. } => {
                        if let ExprIr::Ident(name, span) = callee.as_ref()
                            && !locals.contains(name)
                        {
                            events.entry(name.clone()).or_insert(*span);
                        }
                        for a in args {
                            walk_expr_usage(a, locals, idents);
                        }
                    }
                    other => walk_expr_usage(other, locals, idents),
                }
            }
            for ch in &el.children {
                walk_usage(ch, locals, idents, events);
            }
        }
        NodeIr::If { cond, then_branch, else_branch, .. } => {
            walk_expr_usage(cond, locals, idents);
            for ch in then_branch {
                walk_usage(ch, locals, idents, events);
            }
            for ch in else_branch {
                walk_usage(ch, locals, idents, events);
            }
        }
        NodeIr::For { item, key, iter, body, .. } => {
            walk_expr_usage(iter, locals, idents);
            let inserted = locals.insert(item.clone());
            if let Some(k) = key {
                walk_expr_usage(k, locals, idents);
            }
            for ch in body {
                walk_usage(ch, locals, idents, events);
            }
            if inserted {
                locals.remove(item);
            }
        }
    }
}

fn walk_expr_usage(expr: &ExprIr, locals: &HashSet<String>, idents: &mut Usage) {
    match expr {
        ExprIr::Ident(name, span) => {
            if !locals.contains(name) && name != "auto" && !name.contains("::") {
                idents.entry(name.clone()).or_insert(*span);
            }
        }
        ExprIr::Field { base, .. } | ExprIr::Unary { expr: base, .. } => walk_expr_usage(base, locals, idents),
        ExprIr::Interp { parts, .. } => {
            for p in parts {
                if let InterpPart::Expr(e) = p {
                    walk_expr_usage(e, locals, idents);
                }
            }
        }
        ExprIr::Binary { left, right, .. } => {
            walk_expr_usage(left, locals, idents);
            walk_expr_usage(right, locals, idents);
        }
        ExprIr::Ternary { cond, then_expr, else_expr, .. } => {
            walk_expr_usage(cond, locals, idents);
            walk_expr_usage(then_expr, locals, idents);
            walk_expr_usage(else_expr, locals, idents);
        }
        ExprIr::Call { callee, args, .. } => {
            if let ExprIr::Ident(name, _) = callee.as_ref()
                && !matches!(name.as_str(), "calc" | "rgb" | "rgba")
            {
                walk_expr_usage(callee, locals, idents);
            }
            for a in args {
                walk_expr_usage(a, locals, idents);
            }
        }
        ExprIr::Tuple(items, _) | ExprIr::List(items, _) => {
            for i in items {
                walk_expr_usage(i, locals, idents);
            }
        }
        ExprIr::Literal(_, _) | ExprIr::Token(_, _) => {}
    }
}

/// 把一份 [`ViewIr`] 与运行期绑定表渲染成 [`Element`]，并挂载可选的响应式样式表信号。
pub fn render_view(ir: &ViewIr, bindings: &ViewBindings, sheet: Option<Signal<StyleSheet>>) -> Element {
    let mut root = render_node(&ir.root, bindings);
    if let Some(sheet_sig) = sheet {
        root = root.stylesheet(sheet_sig);
    }
    root
}

/// 渲染单个节点。
pub fn render_node(node: &NodeIr, bindings: &ViewBindings) -> Element {
    match node {
        NodeIr::Element(el) => render_element(el, bindings),
        NodeIr::If { cond, then_branch, else_branch, .. } => {
            let cond_then = cond.clone();
            let b_then = bindings.clone();
            let then_nodes = then_branch.clone();

            let cond_else = cond.clone();
            let b_else = bindings.clone();
            let else_nodes = else_branch.clone();

            let mut host = column().align(Align::Stretch);
            host = host.child_when(
                move || eval_expr(&cond_then, &b_then).as_bool(),
                {
                    let b = bindings.clone();
                    move || wrap_nodes(&then_nodes, &b)
                },
            );
            if !else_nodes.is_empty() {
                host = host.child_when(
                    move || !eval_expr(&cond_else, &b_else).as_bool(),
                    {
                        let b = bindings.clone();
                        move || wrap_nodes(&else_nodes, &b)
                    },
                );
            }
            host
        }
        NodeIr::For { item, key, iter, body, .. } => {
            let iter_expr = iter.clone();
            let b_iter = bindings.clone();
            let item_name = item.clone();
            let key_expr = key.clone();
            let b_key = bindings.clone();
            let body_nodes = body.clone();
            let b_body = bindings.clone();

            column().align(Align::Stretch).each(
                move || match eval_expr(&iter_expr, &b_iter) {
                    Val::List(v) => v.into_iter().enumerate().collect::<Vec<_>>(),
                    _ => Vec::new(),
                },
                move |(idx, val)| match &key_expr {
                    Some(k) => {
                        let scoped = b_key.with_local(item_name.clone(), val.clone());
                        eval_expr(k, &scoped).to_display_string()
                    }
                    None => idx.to_string(),
                },
                {
                    let item_name = item.clone();
                    move |(_, val)| {
                        let scoped = b_body.with_local(item_name.clone(), val);
                        wrap_nodes(&body_nodes, &scoped)
                    }
                },
            )
        }
    }
}

pub(crate) fn wrap_nodes(nodes: &[NodeIr], bindings: &ViewBindings) -> Element {
    match nodes {
        [] => rect(),
        [only] => render_node(only, bindings),
        many => {
            let mut c = column().align(Align::Stretch);
            for n in many {
                c = append_child(c, n, bindings);
            }
            c
        }
    }
}

fn render_element(el: &ElementIr, bindings: &ViewBindings) -> Element {
    // 开放自定义/第三方组件：走当前视图的组件工厂，再应用 `.class` / `.class_when` 与核心布局属性
    if schema::is_custom_component(&el.tag) {
        return render_custom_component(el, bindings);
    }

    apply_element(build_base_element(el, bindings), el, bindings)
}

pub(crate) fn apply_element(mut built: Element, el: &ElementIr, bindings: &ViewBindings) -> Element {

    let span = el.span;
    if span.end > span.start {
        built = bindings.track_source(built, move || Some(span));
    }
    built = apply_appearance(built, el, bindings);

    // 命名属性（跳过已由控件构造函数消费的特有属性；内置控件已消费 `focus_handle` 与 `disabled`）
    let control_handles_focus_disabled = matches!(
        el.tag.as_str(),
        "checkbox"
            | "switch"
            | "slider"
            | "number_field"
            | "select"
            | "segmented"
            | "radio_group"
            | "date_picker"
            | "time_picker"
            | "color_picker"
            | "file_picker"
    );
    let extra = schema::element_spec(&el.tag).map_or(&[][..], |s| s.extra_attrs);
    for attr in &el.attrs {
        if extra.contains(&attr.name.as_str()) {
            continue;
        }
        if control_handles_focus_disabled && matches!(attr.name.as_str(), "focus_handle" | "disabled") {
            continue;
        }
        built = apply_attr(built, attr, bindings);
    }

    // 事件绑定（控件 on_change / on_commit 与浮层 on_dismiss 已在构建时接好；其余元素通用事件在此挂载）
    let control_handles_change = matches!(
        el.tag.as_str(),
        "checkbox"
            | "switch"
            | "slider"
            | "number_field"
            | "select"
            | "segmented"
            | "radio_group"
            | "date_picker"
            | "time_picker"
            | "color_picker"
            | "file_picker"
            | "calendar"
    );
    for ev in &el.events {
        if control_handles_change && matches!(ev.name.as_str(), "on_change" | "on_commit") {
            continue;
        }
        if el.tag == "overlay" && ev.name == "on_dismiss" {
            continue;
        }
        built = apply_event(built, ev, bindings);
    }

    // 子节点（scroll / rich_text / overlay / slot 已在构建阶段消费子节点，此处跳过）
    let consumed_children = matches!(
        el.tag.as_str(),
        "scroll" | "scroll_x" | "scroll_y" | "scroll_y_fit" | "rich_text" | "overlay" | "slot"
    );
    if !consumed_children {
        for child in &el.children {
            built = append_child(built, child, bindings);
        }
    }

    built
}

fn append_child(mut parent: Element, child: &NodeIr, bindings: &ViewBindings) -> Element {
    match child {
        NodeIr::Element(e) if e.tag == "slot" && e.children.is_empty()
            && !matches!(bindings.get(slots::outlet(e)), Some(Binding::Slot(_))) => parent,
        NodeIr::Element(e) => parent.child(render_element(e, bindings)),
        NodeIr::If { cond, then_branch, else_branch, .. } => {
            let cond_then = cond.clone();
            let b_then = bindings.clone();
            let then_nodes = then_branch.clone();
            parent = parent.child_when(
                move || eval_expr(&cond_then, &b_then).as_bool(),
                {
                    let b = bindings.clone();
                    move || wrap_nodes(&then_nodes, &b)
                },
            );
            if !else_branch.is_empty() {
                let cond_else = cond.clone();
                let b_else = bindings.clone();
                let else_nodes = else_branch.clone();
                parent = parent.child_when(
                    move || !eval_expr(&cond_else, &b_else).as_bool(),
                    {
                        let b = bindings.clone();
                        move || wrap_nodes(&else_nodes, &b)
                    },
                );
            }
            parent
        }
        NodeIr::For { item, key, iter, body, .. } => {
            let iter_expr = iter.clone();
            let b_iter = bindings.clone();
            let item_name = item.clone();
            let key_expr = key.clone();
            let b_key = bindings.clone();
            let body_nodes = body.clone();
            let b_body = bindings.clone();
            parent.each(
                move || match eval_expr(&iter_expr, &b_iter) {
                    Val::List(v) => v.into_iter().enumerate().collect::<Vec<_>>(),
                    _ => Vec::new(),
                },
                move |(idx, val)| match &key_expr {
                    Some(k) => {
                        let scoped = b_key.with_local(item_name.clone(), val.clone());
                        eval_expr(k, &scoped).to_display_string()
                    }
                    None => idx.to_string(),
                },
                {
                    let item_name = item.clone();
                    move |(_, val)| {
                        let scoped = b_body.with_local(item_name.clone(), val);
                        wrap_nodes(&body_nodes, &scoped)
                    }
                },
            )
        }
    }
}

fn render_custom_component(el: &ElementIr, bindings: &ViewBindings) -> Element {
    // 优先匹配由 `<import>` / `import` 引入的声明式 `.aur` 子组件
    if let Some(comp) = bindings.lookup_aur_component(&el.tag) {
        return render_imported_aur_component(el, &comp, bindings);
    }

    let args: Vec<Val> = el.args.iter().map(|a| eval_expr(a, bindings)).collect();
    let mut attr_readers: HashMap<String, Rc<dyn Fn() -> Val>> = HashMap::new();
    for attr in &el.attrs {
        let expr = attr.value.clone();
        let b = bindings.clone();
        attr_readers.insert(attr.name.clone(), Rc::new(move || eval_expr(&expr, &b)));
    }
    let mut event_map: HashMap<String, ActionFn> = HashMap::new();
    for ev in &el.events {
        let handler = ev.handler.clone();
        let b = bindings.clone();
        event_map.insert(ev.name.clone(), Rc::new(move |ev_args: &[Val]| invoke_handler(&handler, &b, ev_args)));
    }
    let children: Vec<Element> = el.children.iter().map(|c| render_node(c, bindings)).collect();

    let mut props = ComponentProps::new(args, attr_readers, event_map, children);
    for attr in &el.attrs {
        if let ExprIr::Ident(name, _) = &attr.value
            && let Some(native) = bindings.native(name)
        {
            props.native.insert(attr.name.clone(), native);
        }
    }
    let consumed = props.consumed.clone();
    let path = bindings.component_path(&el.tag);
    let Some((arity, factory)) = bindings.factory(&path) else {
        return text(format!("组件 `{path}` 缺少视图局部工厂"));
    };
    if arity.is_some_and(|n| n != props.args().len()) {
        return text(format!("组件 `{path}` 的参数发生变化，请重新编译 Rust"));
    }
    let mut built = factory(props);
    built = apply_appearance(built, el, bindings);
    // 工厂读过的属性和事件由它负责，避免重复挂载或覆盖组件的自定义行为。
    let consumed = consumed.borrow();
    for attr in &el.attrs {
        if matches!(attr.name.as_str(), "name" | "part" | "container_name" | "exit")
            || (!consumed.contains(&attr.name) && common_attr(&attr.name))
        {
            built = apply_attr(built, attr, bindings);
        }
    }
    for event in &el.events {
        if !consumed.contains(&event.name) && schema::is_event(&event.name) {
            built = apply_event(built, event, bindings);
        }
    }
    built
}

fn common_attr(name: &str) -> bool {
    schema::prop_spec(name).is_some() || schema::is_shorthand_prop(name) || schema::is_element_special_attr(name)
}

fn render_imported_aur_component(
    el: &ElementIr,
    comp: &crate::hot::PageScope,
    parent_bindings: &ViewBindings,
) -> Element {
    let (root, ir) = comp.root();
    let (used_idents, used_events) = collect_component_usage(&ir.root);
    let mut child_bindings = parent_bindings.fork_for_child(comp.clone());
    let mut fallthrough_attrs = Vec::new();
    let mut fallthrough_events = Vec::new();

    for attr in &el.attrs {
        if used_idents.contains_key(&attr.name) {
            // 若调用方直接传入双向信号、焦点句柄或插槽绑定，原样透传以保持双向控件联动
            if let ExprIr::Ident(src_name, _) = &attr.value
                && let Some(existing) = parent_bindings.get(src_name)
                && !matches!(existing, Binding::Value(_))
            {
                child_bindings = child_bindings.bind(attr.name.clone(), existing);
            } else {
                let expr = attr.value.clone();
                let pb = parent_bindings.clone();
                child_bindings = child_bindings.bind(
                    attr.name.clone(),
                    Binding::Dynamic(Rc::new(move || eval_expr(&expr, &pb))),
                );
            }
        } else if common_attr(&attr.name) {
            fallthrough_attrs.push(attr);
        } else {
            let expr = attr.value.clone();
            let pb = parent_bindings.clone();
            child_bindings = child_bindings.bind(
                attr.name.clone(),
                Binding::Dynamic(Rc::new(move || eval_expr(&expr, &pb))),
            );
        }
        if let ExprIr::Ident(source, _) = &attr.value
            && let Some(value) = parent_bindings.native(source)
        {
            child_bindings.forward_native(attr.name.clone(), value);
        }
    }

    for ev in &el.events {
        if used_events.contains_key(&ev.name) || used_idents.contains_key(&ev.name) {
            let handler = ev.handler.clone();
            if let ExprIr::Ident(name, _) = &handler && let Some(Binding::Event(f)) = parent_bindings.get(name) {
                child_bindings = child_bindings.bind(ev.name.clone(), Binding::Event(f));
                continue;
            }
            let pb = parent_bindings.clone();
            child_bindings = child_bindings.bind_action_args(
                ev.name.clone(),
                move |ev_args| invoke_handler(&handler, &pb, ev_args),
            );
        } else {
            fallthrough_events.push(ev);
        }
    }

    // 子组件声明的可选属性/事件若调用方未传入，分别绑定为 `Val::None` 与空操作，
    // 防止未传布尔属性被 `eval_expr` 按枚举字符串回退成真值，也避免触发误报日志
    for ev_name in used_events.keys() {
        if child_bindings.get(ev_name).is_none() {
            child_bindings = child_bindings.bind_action_args(ev_name.clone(), |_| {});
        }
    }
    for prop_name in used_idents.keys() {
        if child_bindings.get(prop_name).is_none() {
            child_bindings = child_bindings.bind(prop_name.clone(), Binding::Value(Val::None));
        }
    }

    // 内容按需构建，闭包在调用方求值。命名与默认插槽保留同一份调用方样式。
    let parent_sheet = parent_bindings.active_sheet();
    for (name, nodes) in slots::contents(el) {
        let slot_nodes = nodes.into_owned();
        let pb = parent_bindings.clone();
        child_bindings = child_bindings.bind_slot(name, move || {
            let content = wrap_nodes(&slot_nodes, &pb);
            if let Some(sheet) = parent_sheet { content.stylesheet(sheet) } else { content }
        });
    }
    if let Some(first_arg) = el.args.first() {
        let arg = first_arg.clone();
        let pb = parent_bindings.clone();
        child_bindings = child_bindings.bind(
            DEFAULT_SLOT,
            Binding::Slot(Rc::new(move || {
                let a = arg.clone();
                let b = pb.clone();
                let mut el = text(move || eval_expr(&a, &b).to_display_string());
                if let Some(ps) = parent_sheet {
                    el = el.stylesheet(ps);
                }
                el
            })),
        );
    }

    let mut built = root.render(&child_bindings).stylesheet(comp.sheet);

    // 外层附着在 `<MyCard class="wide" grow=1 ... />` 上的类名与透传布局属性/事件挂在子组件根节点上
    built = apply_appearance(built, el, parent_bindings);
    for attr in fallthrough_attrs {
        built = apply_attr(built, attr, parent_bindings);
    }
    for ev in fallthrough_events {
        built = apply_event(built, ev, parent_bindings);
    }
    built
}

pub(crate) fn build_base_element(el: &ElementIr, bindings: &ViewBindings) -> Element {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let first_arg = el.args.first();

    match el.tag.as_str() {
        "column" => column(),
        "row" => row(),
        "rect" => rect(),
        "grid" => grid(),
        "flow" => flow(),
        "spacer" => rect().grow(1.0),
        "slot" => {
            match bindings.get(slots::outlet(el)) {
                Some(Binding::Slot(f)) => f(),
                _ => wrap_nodes(&el.children, bindings),
            }
        }
        "rich_text" => {
            let mut rt = rich_text();
            for ch in &el.children {
                match ch {
                    NodeIr::Element(se) if se.tag == "span" => {
                        rt = rt.span(render_span(se, bindings, true));
                    }
                    other => {
                        rt = rt.span(Span::inline(render_node(other, bindings)));
                    }
                }
            }
            rt
        }
        "span" => {
            // 独立书写时回退为单段 rich_text，确保容错
            rich_text().span(render_span(el, bindings, false))
        }
        "overlay" => render_overlay(el, bindings),
        "scroll" => scroll(wrap_nodes(&el.children, bindings)),
        "scroll_x" => scroll_x(wrap_nodes(&el.children, bindings)),
        "scroll_y" => scroll_y(wrap_nodes(&el.children, bindings)),
        "scroll_y_fit" => scroll_y_fit(wrap_nodes(&el.children, bindings)),
        "text" => {
            if let Some(expr) = first_arg.or_else(|| attr("value")) {
                let expr = expr.clone();
                let b = bindings.clone();
                text(move || eval_expr(&expr, &b).to_display_string())
            } else {
                text("")
            }
        }
        "label" => {
            let expr = first_arg.or_else(|| attr("value")).cloned();
            let mut l = match expr {
                Some(e) => {
                    let b = bindings.clone();
                    label(move || eval_expr(&e, &b).to_display_string())
                }
                None => label(""),
            };
            if let Some(handle) = resolve_focus_handle(attr("target"), bindings) {
                l = l.target(handle);
            }
            l.build().tag_name("label")
        }
        "button" => {
            if let Some(expr) = first_arg.or_else(|| attr("label")) {
                let expr = expr.clone();
                let b = bindings.clone();
                button(text(move || eval_expr(&expr, &b).to_display_string()))
            } else if !el.children.is_empty() {
                // 带子元素的按钮（先放空容器，子节点在 render_element 尾部挂上）
                button(row().gap(6.0).align(Align::Center))
            } else {
                button("")
            }
        }
        "text_field" | "text_area" => {
            let value = resolve_string_signal(first_arg.or_else(|| attr("value")), bindings);
            let input = if el.tag == "text_field" { text_field(value) } else { text_area(value) };
            if let Some(ExprIr::Literal(LiteralIr::Str(name), _)) = attr("name") {
                bindings.track_editor(input, name, value, resolve_focus_handle(attr("focus_handle"), bindings))
            } else {
                input
            }
        }
        "checkbox" => {
            let sig = resolve_bool_signal(first_arg.or_else(|| attr("value")), bindings);
            let mut cb = checkbox(sig);
            if let Some(lbl) = attr("label").or_else(|| el.args.get(1)) {
                let expr = lbl.clone();
                let b = bindings.clone();
                cb = cb.label(move || eval_expr(&expr, &b).to_display_string());
            }
            if let Some(dis) = attr("disabled") {
                let expr = dis.clone();
                let b = bindings.clone();
                cb = cb.disabled(move || eval_expr(&expr, &b).as_bool());
            }
            if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
                cb = cb.focus_handle(handle);
            }
            for ev in &el.events {
                if ev.name == "on_change" {
                    let h = ev.handler.clone();
                    let b = bindings.clone();
                    cb = cb.on_change(move |v: bool| invoke_handler(&h, &b, &[Val::Bool(v)]));
                } else if ev.name == "on_commit" {
                    let h = ev.handler.clone();
                    let b = bindings.clone();
                    cb = cb.on_commit(move |v: bool| invoke_handler(&h, &b, &[Val::Bool(v)]));
                }
            }
            cb.build().tag_name("checkbox")
        }
        "switch" => {
            let sig = resolve_bool_signal(first_arg.or_else(|| attr("value")), bindings);
            let mut sw = switch(sig);
            if let Some(lbl) = attr("label").or_else(|| el.args.get(1)) {
                let expr = lbl.clone();
                let b = bindings.clone();
                sw = sw.label(move || eval_expr(&expr, &b).to_display_string());
            }
            if let Some(dis) = attr("disabled") {
                let expr = dis.clone();
                let b = bindings.clone();
                sw = sw.disabled(move || eval_expr(&expr, &b).as_bool());
            }
            if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
                sw = sw.focus_handle(handle);
            }
            for ev in &el.events {
                if ev.name == "on_change" {
                    let h = ev.handler.clone();
                    let b = bindings.clone();
                    sw = sw.on_change(move |v: bool| invoke_handler(&h, &b, &[Val::Bool(v)]));
                } else if ev.name == "on_commit" {
                    let h = ev.handler.clone();
                    let b = bindings.clone();
                    sw = sw.on_commit(move |v: bool| invoke_handler(&h, &b, &[Val::Bool(v)]));
                }
            }
            sw.build().tag_name("switch")
        }
        "slider" => {
            let sig = resolve_f32_signal(first_arg.or_else(|| attr("value")), bindings);
            let mut sl = slider(sig);
            let min = attr("min").and_then(|e| eval_expr(e, bindings).as_f32());
            let max = attr("max").and_then(|e| eval_expr(e, bindings).as_f32());
            if min.is_some() || max.is_some() {
                sl = sl.range(min.unwrap_or(0.0), max.unwrap_or(1.0));
            }
            if let Some(step) = attr("step").and_then(|e| eval_expr(e, bindings).as_f32()) {
                sl = sl.step(step);
            }
            if let Some(direction) = attr("direction").and_then(|e| Direction::parse(&eval_expr(e, bindings).to_display_string()).ok()) {
                sl = sl.direction(direction);
            }
            if let Some(dis) = attr("disabled") {
                let expr = dis.clone();
                let b = bindings.clone();
                sl = sl.disabled(move || eval_expr(&expr, &b).as_bool());
            }
            if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
                sl = sl.focus_handle(handle);
            }
            for ev in &el.events {
                if ev.name == "on_change" {
                    let h = ev.handler.clone();
                    let b = bindings.clone();
                    sl = sl.on_change(move |v: f32| invoke_handler(&h, &b, &[Val::Float(f64::from(v))]));
                } else if ev.name == "on_commit" {
                    let h = ev.handler.clone();
                    let b = bindings.clone();
                    sl = sl.on_commit(move |v: f32| invoke_handler(&h, &b, &[Val::Float(f64::from(v))]));
                }
            }
            sl.build().tag_name("slider")
        }
        "progress_bar" => {
            let expr = first_arg.or_else(|| attr("value")).cloned();
            let pb = match expr {
                Some(e) => {
                    let b = bindings.clone();
                    progress_bar(move || eval_expr(&e, &b).as_f32().unwrap_or(0.0))
                }
                None => progress_bar(0.0f32),
            };
            pb.build().tag_name("progress_bar")
        }
        "number_field" => {
            let sig = resolve_f64_signal(first_arg.or_else(|| attr("value")), bindings);
            let mut nf = number_field(sig);
            let min = attr("min").and_then(|e| eval_expr(e, bindings).as_f64());
            let max = attr("max").and_then(|e| eval_expr(e, bindings).as_f64());
            if min.is_some() || max.is_some() {
                nf = nf.range(min.unwrap_or(0.0), max.unwrap_or(100.0));
            }
            if let Some(step) = attr("step").and_then(|e| eval_expr(e, bindings).as_f64()) {
                nf = nf.step(step);
            }
            if let Some(dis) = attr("disabled") {
                let expr = dis.clone();
                let b = bindings.clone();
                nf = nf.disabled(move || eval_expr(&expr, &b).as_bool());
            }
            if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
                nf = nf.focus_handle(handle);
            }
            for ev in &el.events {
                if ev.name == "on_change" {
                    let h = ev.handler.clone();
                    let b = bindings.clone();
                    nf = nf.on_change(move |v: f64| invoke_handler(&h, &b, &[Val::Float(v)]));
                } else if ev.name == "on_commit" {
                    let h = ev.handler.clone();
                    let b = bindings.clone();
                    nf = nf.on_commit(move |v: f64| invoke_handler(&h, &b, &[Val::Float(v)]));
                }
            }
            nf.build().tag_name("number_field")
        }
        "select" | "segmented" | "radio_group" => render_choice(el, bindings),
        "date_picker" => render_date_picker(el, bindings),
        "time_picker" => render_time_picker(el, bindings),
        "color_picker" => render_color_picker(el, bindings),
        "file_picker" => render_file_picker(el, bindings),
        "calendar" => render_calendar(el, bindings),
        "image" => {
            let src = first_arg
                .or_else(|| attr("src"))
                .map(|e| eval_expr(e, bindings).to_display_string())
                .unwrap_or_default();
            image(src)
        }
        "path" => {
            let d = first_arg
                .or_else(|| attr("d"))
                .map(|e| eval_expr(e, bindings).to_display_string())
                .unwrap_or_default();
            path(aureole_core::VectorPath::svg(&d))
        }
        other => {
            tracing::warn!(tag = other, "`.aur` 解释器遇到未内置的元素标签，回退为空容器");
            column()
        }
    }
}

fn resolve_string_signal(expr: Option<&ExprIr>, bindings: &ViewBindings) -> Signal<String> {
    if let Some(ExprIr::Ident(name, _)) = expr
        && let Some(Binding::StringSignal(sig)) = bindings.get(name)
    {
        return sig;
    }
    let init = expr.map(|e| eval_expr(e, bindings).to_display_string()).unwrap_or_default();
    signal(init)
}

fn resolve_bool_signal(expr: Option<&ExprIr>, bindings: &ViewBindings) -> Signal<bool> {
    if let Some(ExprIr::Ident(name, _)) = expr
        && let Some(Binding::BoolSignal(sig)) = bindings.get(name)
    {
        return sig;
    }
    let init = expr.is_some_and(|e| eval_expr(e, bindings).as_bool());
    signal(init)
}

fn resolve_f32_signal(expr: Option<&ExprIr>, bindings: &ViewBindings) -> Signal<f32> {
    if let Some(ExprIr::Ident(name, _)) = expr
        && let Some(Binding::F32Signal(sig)) = bindings.get(name)
    {
        return sig;
    }
    let init = expr.and_then(|e| eval_expr(e, bindings).as_f32()).unwrap_or(0.0);
    signal(init)
}

fn resolve_f64_signal(expr: Option<&ExprIr>, bindings: &ViewBindings) -> Signal<f64> {
    if let Some(ExprIr::Ident(name, _)) = expr
        && let Some(Binding::F64Signal(sig)) = bindings.get(name)
    {
        return sig;
    }
    let init = expr.and_then(|e| eval_expr(e, bindings).as_f64()).unwrap_or(0.0);
    signal(init)
}

fn resolve_focus_handle(expr: Option<&ExprIr>, bindings: &ViewBindings) -> Option<FocusHandle> {
    if let Some(ExprIr::Ident(name, _)) = expr
        && let Some(Binding::Focus(h)) = bindings.get(name)
    {
        return Some(h);
    }
    None
}

fn render_span(el: &ElementIr, bindings: &ViewBindings, inline: bool) -> Span {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let mut s = if let Some(expr) = el.args.first().or_else(|| attr("value")) {
        let expr = expr.clone();
        let b = bindings.clone();
        span(move || eval_expr(&expr, &b).to_display_string())
    } else {
        span("")
    };
    if inline {
        for decl in &el.style {
            s = crate::__private::span_declaration(s, &decl.prop, &decl.value);
        }
    }
    for a in &el.attrs {
        if matches!(a.name.as_str(), "color" | "font_size" | "font_weight" | "letter_spacing")
            && let ExprIr::Literal(LiteralIr::Str(value), _) = &a.value
        {
            s = crate::__private::span_declaration(s, &a.name, value);
            continue;
        }
        match a.name.as_str() {
            "font_size" => {
                let expr = a.value.clone();
                let b = bindings.clone();
                s = s.font_size(move || eval_expr(&expr, &b).as_f32().unwrap_or(14.0));
            }
            "font_weight" => {
                let expr = a.value.clone();
                let b = bindings.clone();
                s = s.font_weight(move || eval_expr(&expr, &b).as_f32().unwrap_or(400.0));
            }
            "color" => {
                if let ExprIr::Token(tok, _) = &a.value
                    && let Some(pick) = palette_picker(tok)
                {
                    s = s.color(tone(pick));
                } else {
                    let expr = a.value.clone();
                    let b = bindings.clone();
                    s = s.color(move || eval_expr(&expr, &b).as_color().unwrap_or(Color::BLACK));
                }
            }
            "italic" => s = s.italic(eval_expr(&a.value, bindings).as_bool()),
            "underline" => s = s.underline(eval_expr(&a.value, bindings).as_bool()),
            "strikethrough" => s = s.strikethrough(eval_expr(&a.value, bindings).as_bool()),
            "code" => s = s.code(eval_expr(&a.value, bindings).as_bool()),
            "font_family" => s = s.font_family(eval_expr(&a.value, bindings).to_display_string()),
            "letter_spacing" => {
                if let Some(v) = eval_expr(&a.value, bindings).as_f32() {
                    s = s.letter_spacing(v);
                }
            }
            "link" => s = s.link(eval_expr(&a.value, bindings).to_display_string()),
            _ => {}
        }
    }
    for ev in &el.events {
        if ev.name == "on_click" {
            let h = ev.handler.clone();
            let b = bindings.clone();
            s = s.on_click(move || invoke_handler(&h, &b, &[]));
        }
    }
    s
}

fn render_overlay(el: &ElementIr, bindings: &ViewBindings) -> Element {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let (anchor, content_nodes) = match el.children.as_slice() {
        [] => (rect(), Vec::new()),
        [only] => (rect(), vec![only.clone()]),
        [first, rest @ ..] => (render_node(first, bindings), rest.to_vec()),
    };

    let b_view = bindings.clone();
    let mut ov = Overlay::new(move || wrap_nodes(&content_nodes, &b_view));
    if let Some(p_expr) = attr("placement") {
        let p_str = eval_expr(p_expr, bindings).to_display_string();
        if p_str.trim() == "center" {
            ov = ov.centered(true);
        } else if let Some(p) = parse_placement(&p_str) {
            ov = ov.placement(p);
        }
    }
    if let Some(off) = attr("offset").and_then(|e| eval_expr(e, bindings).as_f32()) {
        ov = ov.offset(off);
    }
    if let Some(m) = attr("margin").and_then(|e| eval_expr(e, bindings).as_f32()) {
        ov = ov.margin(m);
    }
    if let Some(m) = attr("modal") {
        ov = ov.modal(eval_expr(m, bindings).as_bool());
    }
    if let Some(af) = attr("auto_focus") {
        ov = ov.auto_focus(eval_expr(af, bindings).as_bool());
    }
    if let Some(pt) = attr("passthrough") {
        ov = ov.passthrough(eval_expr(pt, bindings).as_bool());
    }
    if let Some(ev) = el.events.iter().find(|e| e.name == "on_dismiss") {
        let h = ev.handler.clone();
        let b = bindings.clone();
        ov = ov.on_dismiss(move |_| invoke_handler(&h, &b, &[]));
    }

    let open_expr = el.args.first().or_else(|| attr("open")).cloned();
    match open_expr {
        Some(e) => {
            let b = bindings.clone();
            anchor.overlay(move || eval_expr(&e, &b).as_bool(), ov)
        }
        None => anchor.overlay(false, ov),
    }
}

/// 用同一条路径创建选择控件，保留原始信号。只在读取选项和发出回调时转换值。
fn render_choice(el: &ElementIr, bindings: &ViewBindings) -> Element {
    let value = el.args.first().or_else(|| el.attrs.iter().find(|a| a.name == "value").map(|a| &a.value));
    if let Some(ExprIr::Ident(name, _)) = value
        && let Some(Binding::Choice(choice)) = bindings.get(name)
    {
        return (choice.render)(el, bindings);
    }
    build_choice(resolve_string_signal(value, bindings), el, bindings)
}

pub(crate) fn build_choice<K>(sig: Signal<K>, el: &ElementIr, bindings: &ViewBindings) -> Element
where
    K: Clone + PartialEq + crate::FromVal + Into<Val> + 'static,
{
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let options = match el.args.get(1).or_else(|| attr("options")).map(|e| eval_expr(e, bindings)) {
        Some(Val::List(items)) => items,
        _ => Vec::new(),
    };
    let mut pairs = Vec::with_capacity(options.len());
    for item in options {
        let (key, label) = match &item {
            Val::List(pair) if pair.len() == 2 => (&pair[0], pair[1].to_display_string()),
            other => (other, other.to_display_string()),
        };
        let Some(key) = K::from_val(key) else {
            return text(format!("选项 {} 不是有效的 {}", key.to_display_string(), std::any::type_name::<K>()));
        };
        pairs.push((key, label));
    }
    macro_rules! finish {
        ($builder:expr, $tag:literal) => {{
            let mut control = $builder;
            if let Some(dis) = attr("disabled") {
                let (expr, b) = (dis.clone(), bindings.clone());
                control = control.disabled(move || eval_expr(&expr, &b).as_bool());
            }
            if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
                control = control.focus_handle(handle);
            }
            for ev in &el.events {
                let (handler, b) = (ev.handler.clone(), bindings.clone());
                let forward = move |v: K| invoke_handler(&handler, &b, &[v.into()]);
                match ev.name.as_str() {
                    "on_change" => control = control.on_change(forward),
                    "on_commit" => control = control.on_commit(forward),
                    _ => {}
                }
            }
            control.build().tag_name($tag)
        }};
    }
    match el.tag.as_str() {
        "select" => {
            let mut control = select(sig, pairs);
            if let Some(ph) = attr("placeholder") {
                control = control.placeholder(eval_expr(ph, bindings).to_display_string());
            }
            finish!(control, "select")
        }
        "segmented" => finish!(segmented(sig, pairs), "segmented"),
        "radio_group" => {
            let mut control = radio_group(sig, pairs);
            if let Some(direction) = attr("direction").and_then(|e| Direction::parse(&eval_expr(e, bindings).to_display_string()).ok()) {
                control = control.direction(direction);
            }
            finish!(control, "radio_group")
        }
        _ => unreachable!("仅选择控件走选项绑定"),
    }
}

fn render_date_picker(el: &ElementIr, bindings: &ViewBindings) -> Element {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let val_expr = el.args.first().or_else(|| attr("value"));
    if let Some(ExprIr::Ident(n, _)) = val_expr
        && let Some(Binding::OptDateSignal(sig)) = bindings.get(n)
    {
        let mut dp = date_picker(sig);
        if let Some(flag) = attr("show_today_button") {
            dp = dp.show_today_button(eval_expr(flag, bindings).as_bool());
        }
        if let Some(ph) = attr("placeholder") {
            dp = dp.placeholder(eval_expr(ph, bindings).to_display_string());
        }
        if let Some(dis) = attr("disabled") {
            let (e, b) = (dis.clone(), bindings.clone());
            dp = dp.disabled(move || eval_expr(&e, &b).as_bool());
        }
        if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
            dp = dp.focus_handle(handle);
        }
        for ev in &el.events {
            if ev.name == "on_change" {
                let (h, b) = (ev.handler.clone(), bindings.clone());
                dp = dp.on_change(move |v: Option<Date>| invoke_handler(&h, &b, &[Val::from(v)]));
            } else if ev.name == "on_commit" {
                let (h, b) = (ev.handler.clone(), bindings.clone());
                dp = dp.on_commit(move |v: Option<Date>| invoke_handler(&h, &b, &[Val::from(v)]));
            }
        }
        return dp.build().tag_name("date_picker");
    }
    let sig = match val_expr {
        Some(ExprIr::Ident(n, _)) => match bindings.get(n) {
            Some(Binding::DateSignal(s)) => s,
            _ => signal(aureole_core::today()),
        },
        _ => signal(aureole_core::today()),
    };
    let mut dp = date_picker(sig);
    if let Some(flag) = attr("show_today_button") {
        dp = dp.show_today_button(eval_expr(flag, bindings).as_bool());
    }
    if let Some(ph) = attr("placeholder") {
        dp = dp.placeholder(eval_expr(ph, bindings).to_display_string());
    }
    if let Some(dis) = attr("disabled") {
        let (e, b) = (dis.clone(), bindings.clone());
        dp = dp.disabled(move || eval_expr(&e, &b).as_bool());
    }
    if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
        dp = dp.focus_handle(handle);
    }
    for ev in &el.events {
        if ev.name == "on_change" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            dp = dp.on_change(move |v: Date| invoke_handler(&h, &b, &[Val::from(v)]));
        } else if ev.name == "on_commit" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            dp = dp.on_commit(move |v: Date| invoke_handler(&h, &b, &[Val::from(v)]));
        }
    }
    dp.build().tag_name("date_picker")
}

fn render_time_picker(el: &ElementIr, bindings: &ViewBindings) -> Element {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let val_expr = el.args.first().or_else(|| attr("value"));
    if let Some(ExprIr::Ident(n, _)) = val_expr
        && let Some(Binding::OptTimeSignal(sig)) = bindings.get(n)
    {
        let mut tp = time_picker(sig);
        if let Some(flag) = attr("show_now_button") {
            tp = tp.show_now_button(eval_expr(flag, bindings).as_bool());
        }
        if let Some(ph) = attr("placeholder") {
            tp = tp.placeholder(eval_expr(ph, bindings).to_display_string());
        }
        if let Some(sec) = attr("show_seconds") {
            tp = tp.show_seconds(eval_expr(sec, bindings).as_bool());
        }
        if let Some(th) = attr("twelve_hour") {
            tp = tp.twelve_hour(eval_expr(th, bindings).as_bool());
        }
        if let Some(dis) = attr("disabled") {
            let (e, b) = (dis.clone(), bindings.clone());
            tp = tp.disabled(move || eval_expr(&e, &b).as_bool());
        }
        if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
            tp = tp.focus_handle(handle);
        }
        for ev in &el.events {
            if ev.name == "on_change" {
                let (h, b) = (ev.handler.clone(), bindings.clone());
                tp = tp.on_change(move |v: Option<Time>| invoke_handler(&h, &b, &[Val::from(v)]));
            } else if ev.name == "on_commit" {
                let (h, b) = (ev.handler.clone(), bindings.clone());
                tp = tp.on_commit(move |v: Option<Time>| invoke_handler(&h, &b, &[Val::from(v)]));
            }
        }
        return tp.build().tag_name("time_picker");
    }
    let sig = match val_expr {
        Some(ExprIr::Ident(n, _)) => match bindings.get(n) {
            Some(Binding::TimeSignal(s)) => s,
            _ => signal(Time::new(9, 0)),
        },
        _ => signal(Time::new(9, 0)),
    };
    let mut tp = time_picker(sig);
    if let Some(flag) = attr("show_now_button") {
        tp = tp.show_now_button(eval_expr(flag, bindings).as_bool());
    }
    if let Some(ph) = attr("placeholder") {
        tp = tp.placeholder(eval_expr(ph, bindings).to_display_string());
    }
    if let Some(sec) = attr("show_seconds") {
        tp = tp.show_seconds(eval_expr(sec, bindings).as_bool());
    }
    if let Some(th) = attr("twelve_hour") {
        tp = tp.twelve_hour(eval_expr(th, bindings).as_bool());
    }
    if let Some(dis) = attr("disabled") {
        let (e, b) = (dis.clone(), bindings.clone());
        tp = tp.disabled(move || eval_expr(&e, &b).as_bool());
    }
    if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
        tp = tp.focus_handle(handle);
    }
    for ev in &el.events {
        if ev.name == "on_change" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            tp = tp.on_change(move |v: Time| invoke_handler(&h, &b, &[Val::from(v)]));
        } else if ev.name == "on_commit" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            tp = tp.on_commit(move |v: Time| invoke_handler(&h, &b, &[Val::from(v)]));
        }
    }
    tp.build().tag_name("time_picker")
}

fn render_color_picker(el: &ElementIr, bindings: &ViewBindings) -> Element {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let val_expr = el.args.first().or_else(|| attr("value"));
    let sig = match val_expr {
        Some(e @ ExprIr::Ident(n, _)) => match bindings.get(n) {
            Some(Binding::ColorSignal(s)) => s,
            _ => signal(eval_expr(e, bindings).as_color().unwrap_or(Color::hex(0x2563eb))),
        },
        Some(e) => signal(eval_expr(e, bindings).as_color().unwrap_or(Color::hex(0x2563eb))),
        None => signal(Color::hex(0x2563eb)),
    };
    let mut cp = color_picker(sig);
    if let Some(flag) = attr("alpha_enabled") {
        cp = cp.alpha_enabled(eval_expr(flag, bindings).as_bool());
    }
    if let Some(flag) = attr("show_value_field") {
        cp = cp.show_value_field(eval_expr(flag, bindings).as_bool());
    }
    if let Some(dis) = attr("disabled") {
        let (e, b) = (dis.clone(), bindings.clone());
        cp = cp.disabled(move || eval_expr(&e, &b).as_bool());
    }
    if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
        cp = cp.focus_handle(handle);
    }
    for ev in &el.events {
        if ev.name == "on_change" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            cp = cp.on_change(move |v: Color| invoke_handler(&h, &b, &[Val::Color(v)]));
        } else if ev.name == "on_commit" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            cp = cp.on_commit(move |v: Color| invoke_handler(&h, &b, &[Val::Color(v)]));
        }
    }
    cp.build().tag_name("color_picker")
}

fn render_file_picker(el: &ElementIr, bindings: &ViewBindings) -> Element {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let val_expr = el.args.first().or_else(|| attr("value"));
    let sig = match val_expr {
        Some(ExprIr::Ident(n, _)) => match bindings.get(n) {
            Some(Binding::PathSignal(s)) => s,
            _ => signal(None),
        },
        _ => signal(None),
    };
    let mut fp = file_picker(sig);
    if let Some(t) = attr("title") {
        fp = fp.title(eval_expr(t, bindings).to_display_string());
    }
    if let Some(c) = attr("clearable") {
        fp = fp.clearable(eval_expr(c, bindings).as_bool());
    }
    if let Some(d) = attr("droppable") {
        fp = fp.droppable(eval_expr(d, bindings).as_bool());
    }
    if let Some(dis) = attr("disabled") {
        let (e, b) = (dis.clone(), bindings.clone());
        fp = fp.disabled(move || eval_expr(&e, &b).as_bool());
    }
    if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
        fp = fp.focus_handle(handle);
    }
    for ev in &el.events {
        if ev.name == "on_change" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            fp = fp.on_change(move |v: Option<std::path::PathBuf>| invoke_handler(&h, &b, &[Val::from(v)]));
        } else if ev.name == "on_commit" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            fp = fp.on_commit(move |v: Option<std::path::PathBuf>| invoke_handler(&h, &b, &[Val::from(v)]));
        }
    }
    fp.build().tag_name("file_picker")
}

fn render_calendar(el: &ElementIr, bindings: &ViewBindings) -> Element {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let val_expr = el.args.first().or_else(|| attr("value"));
    if let Some(ExprIr::Ident(n, _)) = val_expr
        && let Some(Binding::OptDateSignal(sig)) = bindings.get(n)
    {
        let mut cal = calendar(sig);
        if let Some(flag) = attr("show_today_button") {
            cal = cal.show_today_button(eval_expr(flag, bindings).as_bool());
        }
        for ev in &el.events {
            if ev.name == "on_change" {
                let (h, b) = (ev.handler.clone(), bindings.clone());
                cal = cal.on_change(move |v: Option<Date>| invoke_handler(&h, &b, &[Val::from(v)]));
            } else if ev.name == "on_commit" {
                let (h, b) = (ev.handler.clone(), bindings.clone());
                cal = cal.on_commit(move |v: Option<Date>| invoke_handler(&h, &b, &[Val::from(v)]));
            }
        }
        return cal.build().tag_name("calendar");
    }
    let sig = match val_expr {
        Some(ExprIr::Ident(n, _)) => match bindings.get(n) {
            Some(Binding::DateSignal(s)) => s,
            _ => signal(aureole_core::today()),
        },
        _ => signal(aureole_core::today()),
    };
    let mut cal = calendar(sig);
    if let Some(flag) = attr("show_today_button") {
        cal = cal.show_today_button(eval_expr(flag, bindings).as_bool());
    }
    for ev in &el.events {
        if ev.name == "on_change" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            cal = cal.on_change(move |v: Date| invoke_handler(&h, &b, &[Val::from(v)]));
        } else if ev.name == "on_commit" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            cal = cal.on_commit(move |v: Date| invoke_handler(&h, &b, &[Val::from(v)]));
        }
    }
    cal.build().tag_name("calendar")
}

fn apply_appearance(mut built: Element, el: &ElementIr, bindings: &ViewBindings) -> Element {
    for class in &el.classes {
        built = match class {
            ClassIr::Variant(name, expr) => {
                let (expr, b) = (expr.clone(), bindings.clone());
                built.variant(name.clone(), move || eval_expr(&expr, &b).to_display_string())
            }
            ClassIr::Static(name) => built.class(name.clone()),
            ClassIr::Binding(expr) => {
                let (expr, b) = (expr.clone(), bindings.clone());
                built.class(move || eval_expr(&expr, &b).to_display_string())
            }
            ClassIr::When(name, cond) => {
                let (cond, b) = (cond.clone(), bindings.clone());
                built.class_when(name.clone(), move || eval_expr(&cond, &b).as_bool())
            }
        };
    }
    if !el.style.is_empty() {
        match crate::sheet::compile_style_ir(&el.style) {
            Ok(style) => built = built.style(&style),
            Err(err) => tracing::warn!(error = %err, "行内样式无效"),
        }
    }
    built
}

fn apply_attr(el: Element, attr: &AttrIr, bindings: &ViewBindings) -> Element {
    match markup_syntax::values::expand_attr(attr) {
        Ok(fields) if fields.is_empty() => apply_field(el, attr, bindings),
        Ok(fields) => fields.iter().fold(el, |el, field| apply_field(el, field, bindings)),
        Err(error) => {
            tracing::warn!(prop = attr.name, %error, "无法展开视图属性");
            el
        }
    }
}

fn apply_field(el: Element, attr: &AttrIr, bindings: &ViewBindings) -> Element {
    let name = attr.name.as_str();
    match name {
        "transition" => return crate::apply_transition_spec(el, &eval_expr(&attr.value, bindings).to_display_string()),
        "exit" => {
            let raw = eval_expr(&attr.value, bindings).to_display_string();
            return apply_exit_spec(el, &raw);
        }
        "focus_handle" => {
            if let Some(handle) = resolve_focus_handle(Some(&attr.value), bindings) {
                return el.focus_handle(handle);
            }
            return el;
        }
        "part" => {
            let p = eval_expr(&attr.value, bindings).to_display_string();
            return el.part(p);
        }
        _ => {}
    }

    let expr = attr.value.clone();
    let b = bindings.clone();
    match name {
        "container_name" => return el.container_name(move || eval_expr(&expr, &b).to_display_string()),
        "grid_area" => return el.grid_area(move || eval_expr(&expr, &b).to_display_string()),
        "full_width" => return el.full_width(move || eval_expr(&expr, &b).as_bool()),
        "full_height" => return el.full_height(move || eval_expr(&expr, &b).as_bool()),
        "full_size" => return el.full_size(move || eval_expr(&expr, &b).as_bool()),
        _ => {}
    }

    // 简写拆开的边、轴和直接书写的属性都通过注册类型绑定。
    let Some(id) = PropId::from_name(name) else { return el };
    if let Some(key) = id.key::<String>() {
        return el.set(key, move || eval_expr(&expr, &b).to_display_string());
    }
    if let ExprIr::Literal(LiteralIr::Str(text), _) = &expr {
        return crate::__private::element_parsed(el, id, markup_syntax::values::scalar(name, text), ".aur");
    }
    if let Some(key) = id.key::<Length>() {
        return el.set(key, move || eval_expr(&expr, &b).as_length().unwrap_or_else(|| key.default_value()));
    }
    if let Some(key) = id.key::<f32>() {
        return el.set(key, move || eval_expr(&expr, &b).as_f32().unwrap_or_else(|| key.default_value()));
    }
    if let Some(key) = id.key::<bool>() {
        return el.set(key, move || eval_expr(&expr, &b).as_bool());
    }
    if let Some(key) = id.key::<i32>() {
        return el.set(key, move || eval_expr(&expr, &b).as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or_else(|| key.default_value()));
    }
    if let Some(key) = id.key::<usize>() {
        return el.set(key, move || eval_expr(&expr, &b).as_i64().and_then(|n| usize::try_from(n).ok()).unwrap_or_else(|| key.default_value()));
    }
    if let Some(key) = id.key::<Color>() {
        return el.set(key, move || eval_expr(&expr, &b).as_color().unwrap_or_else(|| key.default_value()));
    }
    if let Some(key) = id.key::<Fill>() {
        return el.set(key, move || eval_expr(&expr, &b).as_color().map(Fill::Color).unwrap_or_else(|| key.default_value()));
    }
    macro_rules! layout_enum {
        ($ty:ty) => {
            if let Some(key) = id.key::<$ty>() {
                return el.set(key, move || <$ty>::parse(&eval_expr(&expr, &b).to_display_string()).unwrap_or_else(|_| key.default_value()));
            }
        };
    }
    layout_enum!(Align);
    layout_enum!(Justify);
    layout_enum!(Direction);
    layout_enum!(aureole_core::GridFlow);
    layout_enum!(aureole_core::ReadingDirection);
    crate::__private::element_parsed(el, id, &expr_to_parse_text(&expr, &b), ".aur")
}

fn apply_event(el: Element, ev: &EventIr, bindings: &ViewBindings) -> Element {
    let handler = ev.handler.clone();
    let b = bindings.clone();
    match ev.name.as_str() {
        "on_click" => el.on_click(move || invoke_handler(&handler, &b, &[])),
        "on_secondary_click" => el.on_secondary_click(move || invoke_handler(&handler, &b, &[])),
        "on_double_click" => el.on_double_click(move || invoke_handler(&handler, &b, &[])),
        "on_middle_click" => el.on_middle_click(move || invoke_handler(&handler, &b, &[])),
        "on_change" => el.on_change(move |s: String| invoke_handler(&handler, &b, &[Val::Str(s)])),
        "on_commit" => el.on_commit(move |s: String| invoke_handler(&handler, &b, &[Val::Str(s)])),
        "on_submit" => el.on_submit(move |s: String| invoke_handler(&handler, &b, &[Val::Str(s)])),
        "on_focus" => el.on_focus(move |f: bool| invoke_handler(&handler, &b, &[Val::Bool(f)])),
        "on_hover" => el.on_hover(move |h: bool| invoke_handler(&handler, &b, &[Val::Bool(h)])),
        "on_press" => el.on_press(move |p: bool| invoke_handler(&handler, &b, &[Val::Bool(p)])),
        "on_keyboard_focus" => el.on_keyboard_focus(move |v: bool| invoke_handler(&handler, &b, &[Val::Bool(v)])),
        "on_mount" => el.on_mount(move || invoke_handler(&handler, &b, &[])),
        _ => apply_native_event(el, &ev.name, handler, b),
    }
}

macro_rules! native_handlers {
    ($($ty:ident => [$($name:ident),+]),+ $(,)?) => {
        fn apply_native_event(el: Element, name: &str, handler: ExprIr, bindings: ViewBindings) -> Element {
            // 直接引用的回调在挂载时解析一次。显式调用的参数需要等事件触发时再读。
            let native = match &handler {
                ExprIr::Ident(key, _) => match bindings.get(key) {
                    Some(Binding::Event(f)) => Some(f.invoke),
                    _ => None,
                },
                _ => None,
            };
            match name {
                $($(stringify!($name) => el.$name(move |event: &aureole_core::$ty| {
                    if let Some(f) = &native {
                        f(event);
                    } else {
                        invoke_handler(&handler, &bindings, &[]);
                    }
                }),)+)+
                other => {
                    tracing::warn!(event = other, "未知事件");
                    el
                }
            }
        }
    };
}
markup_syntax::native_events!(native_handlers);

fn invoke_handler(expr: &ExprIr, bindings: &ViewBindings, event_args: &[Val]) {
    match expr {
        ExprIr::Ident(name, _) => bindings.invoke(name, event_args),
        ExprIr::Call { callee, args, .. } => {
            if let ExprIr::Ident(name, _) = callee.as_ref() {
                let evaluated: Vec<Val> = args.iter().map(|a| eval_expr(a, bindings)).collect();
                bindings.invoke(name, &evaluated);
            }
        }
        _ => {}
    }
}

/// 在给定绑定环境下求值纯视图表达式。
pub fn eval_expr(expr: &ExprIr, bindings: &ViewBindings) -> Val {
    match expr {
        ExprIr::Ident(name, _) => match bindings.get(name) {
            Some(b) => b.read(),
            // 允许枚举关键字（如 `center`、`between`、`auto`）直接按字符串透传
            None => Val::Str(name.clone()),
        },
        ExprIr::Field { base, field, .. } => eval_expr(base, bindings).field(field),
        ExprIr::Literal(lit, _) => match lit {
            LiteralIr::Str(s) => Val::Str(s.clone()),
            LiteralIr::Int(n) => Val::Int(*n),
            LiteralIr::Float(f) => Val::Float(*f),
            LiteralIr::Bool(b) => Val::Bool(*b),
            LiteralIr::Color(hex) => PropId::TINT
                .metadata()
                .parse(hex)
                .ok()
                .and_then(|v| v.get::<Color>().copied())
                .map_or(Val::Str(hex.clone()), Val::Color),
            LiteralIr::Dimension(v, u) => {
                let s = format!("{v}{u}");
                PropId::WIDTH
                    .metadata()
                    .parse(&s)
                    .ok()
                    .and_then(|val| val.get::<Length>().copied())
                    .map_or(Val::Float(*v), Val::Length)
            }
        },
        ExprIr::Token(tok, _) => {
            if let Some(pick) = palette_picker(tok) {
                Val::Color(pick(&theme::palette()))
            } else if let Some(pick) = metric_picker(tok) {
                Val::Float(f64::from(pick(&theme::theme().current_metrics())))
            } else {
                Val::None
            }
        }
        ExprIr::Interp { parts, .. } => {
            let mut out = String::new();
            for p in parts {
                match p {
                    InterpPart::Text(t) => out.push_str(t),
                    InterpPart::Expr(e) => out.push_str(&eval_expr(e, bindings).to_display_string()),
                }
            }
            Val::Str(out)
        }
        ExprIr::Unary { op, expr, .. } => {
            let v = eval_expr(expr, bindings);
            match op {
                UnaryOp::Not => Val::Bool(!v.as_bool()),
                UnaryOp::Neg => match v {
                    Val::Int(n) => Val::Int(-n),
                    Val::Float(f) => Val::Float(-f),
                    Val::Length(Length::Px(p)) => Val::Length(Length::Px(-p)),
                    other => other,
                },
            }
        }
        ExprIr::Binary { op, left, right, .. } => {
            match op {
                BinaryOp::And => return Val::Bool(eval_expr(left, bindings).as_bool() && eval_expr(right, bindings).as_bool()),
                BinaryOp::Or => return Val::Bool(eval_expr(left, bindings).as_bool() || eval_expr(right, bindings).as_bool()),
                _ => {}
            }
            let l = eval_expr(left, bindings);
            let r = eval_expr(right, bindings);
            eval_binary(*op, l, r)
        }
        ExprIr::Ternary { cond, then_expr, else_expr, .. } => {
            if eval_expr(cond, bindings).as_bool() {
                eval_expr(then_expr, bindings)
            } else {
                eval_expr(else_expr, bindings)
            }
        }
        ExprIr::Call { callee, args, .. } => {
            if let ExprIr::Ident(name, _) = callee.as_ref() {
                match name.as_str() {
                    "calc" => {
                        if let Some(first) = args.first() {
                            let s = eval_expr(first, bindings).to_display_string();
                            if let Ok(len) = aureole_core::calc(&s) {
                                return Val::Length(len);
                            }
                        }
                    }
                    "rgba" if args.len() == 4 => {
                        let r = eval_expr(&args[0], bindings).as_f32().unwrap_or(0.0) as u8;
                        let g = eval_expr(&args[1], bindings).as_f32().unwrap_or(0.0) as u8;
                        let b = eval_expr(&args[2], bindings).as_f32().unwrap_or(0.0) as u8;
                        let a = eval_expr(&args[3], bindings).as_f32().unwrap_or(1.0);
                        return Val::Color(Color::rgba(r, g, b, a));
                    }
                    "rgb" if args.len() == 3 => {
                        let r = eval_expr(&args[0], bindings).as_f32().unwrap_or(0.0) as u8;
                        let g = eval_expr(&args[1], bindings).as_f32().unwrap_or(0.0) as u8;
                        let b = eval_expr(&args[2], bindings).as_f32().unwrap_or(0.0) as u8;
                        return Val::Color(Color::rgb(r, g, b));
                    }
                    _ => {}
                }
            }
            Val::None
        }
        ExprIr::Tuple(items, _) | ExprIr::List(items, _) => Val::List(items.iter().map(|i| eval_expr(i, bindings)).collect()),
    }
}

fn eval_binary(op: BinaryOp, l: Val, r: Val) -> Val {
    match op {
        BinaryOp::Eq => Val::Bool(l == r),
        BinaryOp::Ne => Val::Bool(l != r),
        BinaryOp::Add => match (l, r) {
            (Val::Int(a), Val::Int(b)) => Val::Int(a + b),
            (Val::Length(a), Val::Length(b)) => Val::Length(a + b),
            (Val::Str(a), b) => Val::Str(format!("{a}{}", b.to_display_string())),
            (a, Val::Str(b)) => Val::Str(format!("{}{b}", a.to_display_string())),
            (a, b) => Val::Float(a.as_f64().unwrap_or(0.0) + b.as_f64().unwrap_or(0.0)),
        },
        BinaryOp::Sub => match (l, r) {
            (Val::Int(a), Val::Int(b)) => Val::Int(a - b),
            (Val::Length(a), Val::Length(b)) => Val::Length(a - b),
            (a, b) => Val::Float(a.as_f64().unwrap_or(0.0) - b.as_f64().unwrap_or(0.0)),
        },
        BinaryOp::Mul => match (l, r) {
            (Val::Int(a), Val::Int(b)) => Val::Int(a * b),
            (Val::Length(a), b) => Val::Length(a * b.as_f32().unwrap_or(1.0)),
            (a, b) => Val::Float(a.as_f64().unwrap_or(0.0) * b.as_f64().unwrap_or(0.0)),
        },
        BinaryOp::Div => match (l, r) {
            (Val::Length(a), b) => Val::Length(a / b.as_f32().unwrap_or(1.0)),
            (a, b) => {
                let d = b.as_f64().unwrap_or(1.0);
                Val::Float(if d == 0.0 { 0.0 } else { a.as_f64().unwrap_or(0.0) / d })
            }
        },
        BinaryOp::Rem => match (l, r) {
            (Val::Int(a), Val::Int(b)) if b != 0 => Val::Int(a % b),
            _ => Val::Int(0),
        },
        BinaryOp::Lt => Val::Bool(l.as_f64().unwrap_or(0.0) < r.as_f64().unwrap_or(0.0)),
        BinaryOp::Le => Val::Bool(l.as_f64().unwrap_or(0.0) <= r.as_f64().unwrap_or(0.0)),
        BinaryOp::Gt => Val::Bool(l.as_f64().unwrap_or(0.0) > r.as_f64().unwrap_or(0.0)),
        BinaryOp::Ge => Val::Bool(l.as_f64().unwrap_or(0.0) >= r.as_f64().unwrap_or(0.0)),
        BinaryOp::And | BinaryOp::Or => unreachable!(),
    }
}

fn expr_to_parse_text(expr: &ExprIr, bindings: &ViewBindings) -> String {
    match expr {
        ExprIr::Literal(LiteralIr::Dimension(v, u), _) => format!("{v}{u}"),
        ExprIr::Literal(LiteralIr::Color(c), _) => c.clone(),
        _ => eval_expr(expr, bindings).to_display_string(),
    }
}
