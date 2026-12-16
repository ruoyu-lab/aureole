//! `.aur` 视图运行期解释器：把 [`ViewIr`] + [`ViewBindings`] 求值并构造成真实的 [`Element`] 树。
//!
//! 供调试期热重载引擎使用：视图结构变动时重新求值 [`ViewIr`]，绑定表中的所有 [`Signal`] 原地保留，
//! 样式表则以响应式 `Signal<StyleSheet>` 挂到根节点上，改 `.aurs` 时原地热换、不重建任何元素。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use aureole_core::property::PropId;
use aureole_core::theme::{self, tone};
use aureole_core::{
    Align, Date, Direction, Element, FocusHandle, Justify, KeyEvent, Length, Overlay, Property,
    Span, StyleSheet, Time, column, flow, grid, image, path, rect, rich_text, row, scroll,
    scroll_x, scroll_y, scroll_y_fit, span, text, text_area, text_field,
};
use controls::{
    button, calendar, checkbox, color_picker, date_picker, file_picker, label, number_field,
    progress_bar, radio_group, segmented, select, slider, switch, time_picker,
};
use markup_syntax::{
    AttrIr, BinaryOp, ElementIr, EventIr, ExprIr, InterpPart, LiteralIr, NodeIr, UnaryOp, ViewIr,
    schema,
};
use reactive::{Signal, signal};
use scene::Color;

use crate::bindings::{
    ActionFn, Binding, ComponentProps, DEFAULT_SLOT, Val, ViewBindings, apply_exit_spec,
    key_event_name, parse_placement,
};
use crate::sheet::{metric_picker, palette_picker, parse_curve, split_value_items};

/// 运行期已编译的声明式 `.aur` 子组件（供 `<import>` / `import` 在热重载与内存预览中递归渲染）。
#[derive(Clone)]
pub struct CompiledAurComponent {
    /// 子组件视图 IR
    pub ir: Arc<ViewIr>,
    /// 子组件合并后的样式表（含外部 `.aurs` 与同文件内联 `<style [scoped]>`）
    pub sheet: StyleSheet,
    /// 该子组件自身引入的下级 `.aur` 子组件
    pub children: Rc<HashMap<String, CompiledAurComponent>>,
    /// 该子组件自身引入的 Rust 组件路径别名
    pub rust_aliases: Rc<HashMap<String, String>>,
    /// 子组件表达式里引用的自由标识符集合
    pub used_idents: Rc<HashSet<String>>,
    /// 子组件事件处理器里直接引用的事件回调名集合
    pub used_events: Rc<HashSet<String>>,
}

impl CompiledAurComponent {
    /// 从已校验的子组件 IR、样式表与下级依赖构造运行期组件描述。
    pub fn new(
        ir: Arc<ViewIr>,
        sheet: StyleSheet,
        children: HashMap<String, CompiledAurComponent>,
        rust_aliases: HashMap<String, String>,
    ) -> Self {
        let (used_idents, used_events) = collect_component_usage(&ir.root);
        Self {
            ir,
            sheet,
            children: Rc::new(children),
            rust_aliases: Rc::new(rust_aliases),
            used_idents: Rc::new(used_idents),
            used_events: Rc::new(used_events),
        }
    }
}

fn collect_component_usage(root: &NodeIr) -> (HashSet<String>, HashSet<String>) {
    let mut idents = HashSet::new();
    let mut events = HashSet::new();
    let mut locals = HashSet::new();
    walk_usage(root, &mut locals, &mut idents, &mut events);
    (idents, events)
}

fn is_runtime_enum_keyword(attr: &str, kw: &str) -> bool {
    match attr {
        "align" | "align_self" | "justify_items" | "justify_self" => {
            matches!(kw, "start" | "center" | "end" | "stretch" | "baseline")
        }
        "justify" | "align_content" => {
            matches!(kw, "start" | "center" | "end" | "between" | "space_between" | "around" | "space_around" | "evenly" | "space_evenly")
        }
        "direction" => matches!(kw, "row" | "column"),
        "placement" => matches!(
            kw,
            "top"
                | "top_start"
                | "top_end"
                | "bottom"
                | "bottom_start"
                | "bottom_end"
                | "left"
                | "left_start"
                | "left_end"
                | "right"
                | "right_start"
                | "right_end"
                | "window"
                | "center"
        ),
        _ => false,
    }
}

fn walk_usage(
    node: &NodeIr,
    locals: &mut HashSet<String>,
    idents: &mut HashSet<String>,
    events: &mut HashSet<String>,
) {
    match node {
        NodeIr::Element(el) => {
            for a in &el.args {
                walk_expr_usage(a, locals, idents);
            }
            for (_, cond, _) in &el.dynamic_classes {
                walk_expr_usage(cond, locals, idents);
            }
            for attr in &el.attrs {
                if let ExprIr::Ident(kw, _) = &attr.value
                    && is_runtime_enum_keyword(&attr.name, kw)
                {
                    continue;
                }
                walk_expr_usage(&attr.value, locals, idents);
            }
            for ev in &el.events {
                match &ev.handler {
                    ExprIr::Ident(name, _) if !locals.contains(name) => {
                        events.insert(name.clone());
                    }
                    ExprIr::Call { callee, args, .. } => {
                        if let ExprIr::Ident(name, _) = callee.as_ref()
                            && !locals.contains(name)
                        {
                            events.insert(name.clone());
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

fn walk_expr_usage(expr: &ExprIr, locals: &HashSet<String>, idents: &mut HashSet<String>) {
    match expr {
        ExprIr::Ident(name, _) => {
            if !locals.contains(name) && name != "auto" && !name.contains("::") {
                idents.insert(name.clone());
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

fn wrap_nodes(nodes: &[NodeIr], bindings: &ViewBindings) -> Element {
    match nodes {
        [] => rect(),
        [only] => render_node(only, bindings),
        many => {
            let mut c = column().align(Align::Stretch);
            for n in many {
                c = c.child(render_node(n, bindings));
            }
            c
        }
    }
}

fn render_element(el: &ElementIr, bindings: &ViewBindings) -> Element {
    // 开放自定义/第三方组件：走局部或全局组件工厂，再应用 `.class` / `.class_when` 与核心布局属性
    if schema::is_custom_component(&el.tag) {
        return render_custom_component(el, bindings);
    }

    let mut built = build_base_element(el, bindings);

    // 静态样式类名
    for cls in &el.classes {
        built = built.class(cls.clone());
    }
    // 动态条件类名
    for (cls, cond, _) in &el.dynamic_classes {
        let cls = cls.clone();
        let cond = cond.clone();
        let b = bindings.clone();
        built = built.class_when(cls, move || eval_expr(&cond, &b).as_bool());
    }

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
    let mut built = if let Some(factory) = bindings.lookup_component(&el.tag) {
        factory(props)
    } else {
        tracing::warn!(
            component = %el.tag,
            "调试热重载未找到开放组件工厂：请调用 `aureole::markup::register_component` 或使用 `slot(...)` 嵌入"
        );
        let mut fallback = column();
        for ch in props.into_children() {
            fallback = fallback.child(ch);
        }
        fallback
    };

    for cls in &el.classes {
        built = built.class(cls.clone());
    }
    for (cls, cond, _) in &el.dynamic_classes {
        let cls = cls.clone();
        let cond = cond.clone();
        let b = bindings.clone();
        built = built.class_when(cls, move || eval_expr(&cond, &b).as_bool());
    }
    // 工厂读过的属性和事件由它负责，避免重复挂载或覆盖组件的自定义行为。
    let consumed = consumed.borrow();
    for attr in &el.attrs {
        if matches!(attr.name.as_str(), "name" | "part" | "exit")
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
    comp: &CompiledAurComponent,
    parent_bindings: &ViewBindings,
) -> Element {
    let has_child_sheet = !comp.sheet.is_empty() || comp.sheet.is_scoped();
    let child_sheet_sig = has_child_sheet.then(|| signal(comp.sheet.clone()));
    let mut child_bindings = parent_bindings.fork_for_child(
        comp.children.clone(),
        comp.rust_aliases.clone(),
        child_sheet_sig,
    );
    let mut fallthrough_attrs = Vec::new();
    let mut fallthrough_events = Vec::new();

    for attr in &el.attrs {
        if comp.used_idents.contains(&attr.name) {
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
        if comp.used_events.contains(&ev.name) || comp.used_idents.contains(&ev.name) {
            let handler = ev.handler.clone();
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
    for ev_name in comp.used_events.iter() {
        if child_bindings.get(ev_name).is_none() {
            child_bindings = child_bindings.bind_action_args(ev_name.clone(), |_| {});
        }
    }
    for prop_name in comp.used_idents.iter() {
        if child_bindings.get(prop_name).is_none() {
            child_bindings = child_bindings.bind(prop_name.clone(), Binding::Value(Val::None));
        }
    }

    // 默认插槽：优先使用子节点；若标签仅含纯文本（如 `<Badge>已发布</Badge>`）则自动包装为 `text`，
    // 并延续调用方的词法作用域样式表，避免子组件的 `scoped` 阻断父级给插槽内容写的样式规则。
    let parent_sheet = parent_bindings.active_sheet();
    if !el.children.is_empty() {
        let slot_nodes = el.children.clone();
        let pb = parent_bindings.clone();
        child_bindings = child_bindings.bind(
            DEFAULT_SLOT,
            Binding::Slot(Rc::new(move || {
                let mut el = wrap_nodes(&slot_nodes, &pb);
                if let Some(ps) = parent_sheet {
                    el = el.stylesheet(ps);
                }
                el
            })),
        );
    } else if let Some(first_arg) = el.args.first() {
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

    let mut built = render_node(&comp.ir.root, &child_bindings);
    if has_child_sheet {
        built = built.stylesheet(comp.sheet.clone());
    }

    // 外层附着在 `<MyCard class="wide" grow=1 ... />` 上的类名与透传布局属性/事件挂在子组件根节点上
    for cls in &el.classes {
        built = built.class(cls.clone());
    }
    for (cls, cond, _) in &el.dynamic_classes {
        let cls = cls.clone();
        let cond = cond.clone();
        let pb = parent_bindings.clone();
        built = built.class_when(cls, move || eval_expr(&cond, &pb).as_bool());
    }
    for attr in fallthrough_attrs {
        built = apply_attr(built, attr, parent_bindings);
    }
    for ev in fallthrough_events {
        built = apply_event(built, ev, parent_bindings);
    }
    built
}

fn build_base_element(el: &ElementIr, bindings: &ViewBindings) -> Element {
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
            if let Some(slot_expr) = first_arg.or_else(|| attr("of")) {
                if let ExprIr::Ident(slot_name, _) = slot_expr
                    && let Some(Binding::Slot(f)) = bindings.get(slot_name)
                {
                    return f();
                }
                if !el.children.is_empty() {
                    return wrap_nodes(&el.children, bindings);
                }
                tracing::warn!("`slot` 未找到对应的视图插槽绑定");
                return rect();
            }
            // 无参默认插槽 `<slot />` / `slot`：优先渲染调用方传入的子内容，否则渲染兜底子节点
            if let Some(Binding::Slot(f)) = bindings.get(DEFAULT_SLOT) {
                return f();
            }
            if !el.children.is_empty() {
                return wrap_nodes(&el.children, bindings);
            }
            rect()
        }
        "rich_text" => {
            let mut rt = rich_text();
            for ch in &el.children {
                match ch {
                    NodeIr::Element(se) if se.tag == "span" => {
                        rt = rt.span(render_span(se, bindings));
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
            rich_text().span(render_span(el, bindings))
        }
        "overlay" => render_overlay(el, bindings),
        "scroll" => scroll(wrap_nodes(&el.children, bindings)),
        "scroll_x" => scroll_x(wrap_nodes(&el.children, bindings)),
        "scroll_y" => scroll_y(wrap_nodes(&el.children, bindings)),
        "scroll_y_fit" => scroll_y_fit(wrap_nodes(&el.children, bindings)),
        "text" => {
            if let Some(expr) = first_arg.or_else(|| attr("value")).or_else(|| attr("text")) {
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
        "text_field" => {
            let sig = resolve_string_signal(first_arg.or_else(|| attr("value")), bindings);
            text_field(sig)
        }
        "text_area" => {
            let sig = resolve_string_signal(first_arg.or_else(|| attr("value")), bindings);
            text_area(sig)
        }
        "checkbox" => {
            let sig = resolve_bool_signal(first_arg.or_else(|| attr("value")).or_else(|| attr("checked")), bindings);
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
            let sig = resolve_bool_signal(first_arg.or_else(|| attr("value")).or_else(|| attr("checked")), bindings);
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
            if attr("vertical").is_some_and(|e| eval_expr(e, bindings).as_bool()) {
                sl = sl.vertical(true);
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
        "select" => render_select(el, bindings),
        "segmented" => render_segmented(el, bindings),
        "radio_group" => render_radio_group(el, bindings),
        "date_picker" => render_date_picker(el, bindings),
        "time_picker" => render_time_picker(el, bindings),
        "color_picker" => render_color_picker(el, bindings),
        "file_picker" => render_file_picker(el, bindings),
        "calendar" => render_calendar(el, bindings),
        "image" => {
            let src = first_arg
                .or_else(|| attr("src"))
                .or_else(|| attr("source"))
                .map(|e| eval_expr(e, bindings).to_display_string())
                .unwrap_or_default();
            image(src)
        }
        "path" => {
            let d = first_arg
                .or_else(|| attr("d"))
                .or_else(|| attr("path"))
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

fn render_span(el: &ElementIr, bindings: &ViewBindings) -> Span {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let mut s = if let Some(expr) = el.args.first().or_else(|| attr("value")).or_else(|| attr("text")) {
        let expr = expr.clone();
        let b = bindings.clone();
        span(move || eval_expr(&expr, &b).to_display_string())
    } else {
        span("")
    };
    for a in &el.attrs {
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
        if matches!(p_str.trim(), "window" | "center") {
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

fn extract_string_options(expr: Option<&ExprIr>, bindings: &ViewBindings) -> Vec<(String, String)> {
    let Some(expr) = expr else { return Vec::new() };
    let Val::List(items) = eval_expr(expr, bindings) else { return Vec::new() };
    items
        .into_iter()
        .map(|item| match item {
            Val::List(pair) if pair.len() >= 2 => (pair[0].to_display_string(), pair[1].to_display_string()),
            other => {
                let s = other.to_display_string();
                (s.clone(), s)
            }
        })
        .collect()
}

fn extract_usize_options(expr: Option<&ExprIr>, bindings: &ViewBindings) -> Vec<(usize, String)> {
    let Some(expr) = expr else { return Vec::new() };
    let Val::List(items) = eval_expr(expr, bindings) else { return Vec::new() };
    items
        .into_iter()
        .enumerate()
        .map(|(idx, item)| match item {
            Val::List(pair) if pair.len() >= 2 => {
                let k = pair[0].as_i64().map_or(idx, |n| n.max(0) as usize);
                (k, pair[1].to_display_string())
            }
            other => (idx, other.to_display_string()),
        })
        .collect()
}

fn render_select(el: &ElementIr, bindings: &ViewBindings) -> Element {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let val_expr = el.args.first().or_else(|| attr("value"));
    let opt_expr = el.args.get(1).or_else(|| attr("options"));
    let is_usize = matches!(val_expr, Some(ExprIr::Ident(n, _)) if matches!(bindings.get(n), Some(Binding::UsizeSignal(_))));

    if is_usize {
        let sig = match val_expr {
            Some(ExprIr::Ident(n, _)) => match bindings.get(n) {
                Some(Binding::UsizeSignal(s)) => s,
                _ => signal(0usize),
            },
            _ => signal(0usize),
        };
        let mut s = select(sig, extract_usize_options(opt_expr, bindings));
        if let Some(ph) = attr("placeholder") {
            s = s.placeholder(eval_expr(ph, bindings).to_display_string());
        }
        if let Some(dis) = attr("disabled") {
            let (e, b) = (dis.clone(), bindings.clone());
            s = s.disabled(move || eval_expr(&e, &b).as_bool());
        }
        if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
            s = s.focus_handle(handle);
        }
        for ev in &el.events {
            if ev.name == "on_change" {
                let (h, b) = (ev.handler.clone(), bindings.clone());
                s = s.on_change(move |v: usize| invoke_handler(&h, &b, &[Val::Int(v as i64)]));
            } else if ev.name == "on_commit" {
                let (h, b) = (ev.handler.clone(), bindings.clone());
                s = s.on_commit(move |v: usize| invoke_handler(&h, &b, &[Val::Int(v as i64)]));
            }
        }
        return s.build().tag_name("select");
    }

    let sig = resolve_string_signal(val_expr, bindings);
    let mut s = select(sig, extract_string_options(opt_expr, bindings));
    if let Some(ph) = attr("placeholder") {
        s = s.placeholder(eval_expr(ph, bindings).to_display_string());
    }
    if let Some(dis) = attr("disabled") {
        let (e, b) = (dis.clone(), bindings.clone());
        s = s.disabled(move || eval_expr(&e, &b).as_bool());
    }
    if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
        s = s.focus_handle(handle);
    }
    for ev in &el.events {
        if ev.name == "on_change" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            s = s.on_change(move |v: String| invoke_handler(&h, &b, &[Val::Str(v)]));
        } else if ev.name == "on_commit" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            s = s.on_commit(move |v: String| invoke_handler(&h, &b, &[Val::Str(v)]));
        }
    }
    s.build().tag_name("select")
}

fn render_segmented(el: &ElementIr, bindings: &ViewBindings) -> Element {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let val_expr = el.args.first().or_else(|| attr("value"));
    let opt_expr = el.args.get(1).or_else(|| attr("options"));
    let is_usize = matches!(val_expr, Some(ExprIr::Ident(n, _)) if matches!(bindings.get(n), Some(Binding::UsizeSignal(_))));

    if is_usize {
        let sig = match val_expr {
            Some(ExprIr::Ident(n, _)) => match bindings.get(n) {
                Some(Binding::UsizeSignal(s)) => s,
                _ => signal(0usize),
            },
            _ => signal(0usize),
        };
        let mut s = segmented(sig, extract_usize_options(opt_expr, bindings));
        if let Some(dis) = attr("disabled") {
            let (e, b) = (dis.clone(), bindings.clone());
            s = s.disabled(move || eval_expr(&e, &b).as_bool());
        }
        if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
            s = s.focus_handle(handle);
        }
        for ev in &el.events {
            if ev.name == "on_change" {
                let (h, b) = (ev.handler.clone(), bindings.clone());
                s = s.on_change(move |v: usize| invoke_handler(&h, &b, &[Val::Int(v as i64)]));
            } else if ev.name == "on_commit" {
                let (h, b) = (ev.handler.clone(), bindings.clone());
                s = s.on_commit(move |v: usize| invoke_handler(&h, &b, &[Val::Int(v as i64)]));
            }
        }
        return s.build().tag_name("segmented");
    }

    let sig = resolve_string_signal(val_expr, bindings);
    let mut s = segmented(sig, extract_string_options(opt_expr, bindings));
    if let Some(dis) = attr("disabled") {
        let (e, b) = (dis.clone(), bindings.clone());
        s = s.disabled(move || eval_expr(&e, &b).as_bool());
    }
    if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
        s = s.focus_handle(handle);
    }
    for ev in &el.events {
        if ev.name == "on_change" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            s = s.on_change(move |v: String| invoke_handler(&h, &b, &[Val::Str(v)]));
        } else if ev.name == "on_commit" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            s = s.on_commit(move |v: String| invoke_handler(&h, &b, &[Val::Str(v)]));
        }
    }
    s.build().tag_name("segmented")
}

fn render_radio_group(el: &ElementIr, bindings: &ViewBindings) -> Element {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let val_expr = el.args.first().or_else(|| attr("value"));
    let opt_expr = el.args.get(1).or_else(|| attr("options"));
    let horiz = attr("horizontal").is_some_and(|e| eval_expr(e, bindings).as_bool());
    let is_usize = matches!(val_expr, Some(ExprIr::Ident(n, _)) if matches!(bindings.get(n), Some(Binding::UsizeSignal(_))));

    if is_usize {
        let sig = match val_expr {
            Some(ExprIr::Ident(n, _)) => match bindings.get(n) {
                Some(Binding::UsizeSignal(s)) => s,
                _ => signal(0usize),
            },
            _ => signal(0usize),
        };
        let mut rg = radio_group(sig, extract_usize_options(opt_expr, bindings));
        if horiz {
            rg = rg.direction(Direction::Row);
        }
        if let Some(dis) = attr("disabled") {
            let (e, b) = (dis.clone(), bindings.clone());
            rg = rg.disabled(move || eval_expr(&e, &b).as_bool());
        }
        if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
            rg = rg.focus_handle(handle);
        }
        for ev in &el.events {
            if ev.name == "on_change" {
                let (h, b) = (ev.handler.clone(), bindings.clone());
                rg = rg.on_change(move |v: usize| invoke_handler(&h, &b, &[Val::Int(v as i64)]));
            } else if ev.name == "on_commit" {
                let (h, b) = (ev.handler.clone(), bindings.clone());
                rg = rg.on_commit(move |v: usize| invoke_handler(&h, &b, &[Val::Int(v as i64)]));
            }
        }
        return rg.build().tag_name("radio_group");
    }

    let sig = resolve_string_signal(val_expr, bindings);
    let mut rg = radio_group(sig, extract_string_options(opt_expr, bindings));
    if horiz {
        rg = rg.direction(Direction::Row);
    }
    if let Some(dis) = attr("disabled") {
        let (e, b) = (dis.clone(), bindings.clone());
        rg = rg.disabled(move || eval_expr(&e, &b).as_bool());
    }
    if let Some(handle) = resolve_focus_handle(attr("focus_handle"), bindings) {
        rg = rg.focus_handle(handle);
    }
    for ev in &el.events {
        if ev.name == "on_change" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            rg = rg.on_change(move |v: String| invoke_handler(&h, &b, &[Val::Str(v)]));
        } else if ev.name == "on_commit" {
            let (h, b) = (ev.handler.clone(), bindings.clone());
            rg = rg.on_commit(move |v: String| invoke_handler(&h, &b, &[Val::Str(v)]));
        }
    }
    rg.build().tag_name("radio_group")
}

fn render_date_picker(el: &ElementIr, bindings: &ViewBindings) -> Element {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let val_expr = el.args.first().or_else(|| attr("value"));
    if let Some(ExprIr::Ident(n, _)) = val_expr
        && let Some(Binding::OptDateSignal(sig)) = bindings.get(n)
    {
        let mut dp = date_picker(sig);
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
        if let Some(ph) = attr("placeholder") {
            tp = tp.placeholder(eval_expr(ph, bindings).to_display_string());
        }
        if let Some(sec) = attr("seconds") {
            tp = tp.seconds(eval_expr(sec, bindings).as_bool());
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
    if let Some(ph) = attr("placeholder") {
        tp = tp.placeholder(eval_expr(ph, bindings).to_display_string());
    }
    if let Some(sec) = attr("seconds") {
        tp = tp.seconds(eval_expr(sec, bindings).as_bool());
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

fn apply_attr(el: Element, attr: &AttrIr, bindings: &ViewBindings) -> Element {
    let name = attr.name.as_str();

    // 简写属性
    match name {
        "size" => {
            if let ExprIr::Tuple(items, _) = &attr.value
                && items.len() == 2
            {
                let (w, h) = (items[0].clone(), items[1].clone());
                let (b1, b2) = (bindings.clone(), bindings.clone());
                return el
                    .width(move || eval_expr(&w, &b1).as_length().unwrap_or(Length::Auto))
                    .height(move || eval_expr(&h, &b2).as_length().unwrap_or(Length::Auto));
            }
            let e1 = attr.value.clone();
            let e2 = attr.value.clone();
            let (b1, b2) = (bindings.clone(), bindings.clone());
            return el
                .width(move || eval_expr(&e1, &b1).as_length().unwrap_or(Length::Auto))
                .height(move || eval_expr(&e2, &b2).as_length().unwrap_or(Length::Auto));
        }
        "full_width" => {
            let e = attr.value.clone();
            let b = bindings.clone();
            return el.width(move || if eval_expr(&e, &b).as_bool() { Length::Pct(100.0) } else { Length::Auto });
        }
        "full_height" => {
            let e = attr.value.clone();
            let b = bindings.clone();
            return el.height(move || if eval_expr(&e, &b).as_bool() { Length::Pct(100.0) } else { Length::Auto });
        }
        "full_size" => {
            let (e1, e2) = (attr.value.clone(), attr.value.clone());
            let (b1, b2) = (bindings.clone(), bindings.clone());
            return el
                .width(move || if eval_expr(&e1, &b1).as_bool() { Length::Pct(100.0) } else { Length::Auto })
                .height(move || if eval_expr(&e2, &b2).as_bool() { Length::Pct(100.0) } else { Length::Auto });
        }
        "border" => {
            if let ExprIr::Tuple(items, _) = &attr.value
                && items.len() == 2
            {
                let (w, c) = (items[0].clone(), items[1].clone());
                let (b1, b2) = (bindings.clone(), bindings.clone());
                return el
                    .border_width(move || eval_expr(&w, &b1).as_f32().unwrap_or(1.0))
                    .border_color(move || eval_expr(&c, &b2).as_color().unwrap_or(Color::TRANSPARENT));
            }
            let text = eval_expr(&attr.value, bindings).to_display_string();
            let parts: Vec<&str> = split_value_items(&text).into_iter().filter(|p| !p.eq_ignore_ascii_case("solid")).collect();
            if parts.len() == 2 {
                let w = parts[0].strip_suffix("px").unwrap_or(parts[0]).parse::<f32>().unwrap_or(1.0);
                let el = el.border_width(w);
                if let Some(tok) = parts[1].strip_prefix('$')
                    && let Some(pick) = palette_picker(tok)
                {
                    return el.border_color(tone(pick));
                }
                if let Ok(v) = PropId::TINT.metadata().parse(parts[1])
                    && let Some(c) = v.get::<Color>().copied()
                {
                    return el.border_color(c);
                }
                return el;
            }
            return el;
        }
        "margin" => {
            let e = attr.value.clone();
            let b = bindings.clone();
            return el.margin(move || eval_expr(&e, &b).as_length().unwrap_or(Length::Px(0.0)));
        }
        "margin_x" => {
            let e = attr.value.clone();
            let b = bindings.clone();
            return el.margin_x(move || eval_expr(&e, &b).as_length().unwrap_or(Length::Px(0.0)));
        }
        "margin_y" => {
            let e = attr.value.clone();
            let b = bindings.clone();
            return el.margin_y(move || eval_expr(&e, &b).as_length().unwrap_or(Length::Px(0.0)));
        }
        "translation" => {
            if let ExprIr::Tuple(items, _) = &attr.value
                && items.len() == 2
            {
                let (x, y) = (items[0].clone(), items[1].clone());
                let (b1, b2) = (bindings.clone(), bindings.clone());
                return el
                    .translation_x(move || eval_expr(&x, &b1).as_f32().unwrap_or(0.0))
                    .translation_y(move || eval_expr(&y, &b2).as_f32().unwrap_or(0.0));
            }
            return el;
        }
        "transition" => {
            let raw = eval_expr(&attr.value, bindings).to_display_string();
            let mut cur = el;
            for seg in raw.split(',') {
                let parts: Vec<&str> = seg.split_whitespace().collect();
                if let Some(&pname) = parts.first()
                    && let Some(pid) = PropId::from_name(pname)
                    && let Some(prop) = Property::from_id(pid)
                    && let Ok(curve) = parse_curve(&parts[1..])
                {
                    cur = cur.transition(prop, curve);
                }
            }
            return cur;
        }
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

    // 主题 `$token` 直接绑定
    if let ExprIr::Token(tok, _) = &attr.value {
        if let Some(pick) = palette_picker(tok) {
            return match name {
                "background" => el.background(tone(pick)),
                "color" => el.color(tone(pick)),
                "border_color" => el.border_color(tone(pick)),
                "tint" => el.tint(tone(pick)),
                "selection_color" => el.selection_color(tone(pick)),
                _ => el,
            };
        }
        if let Some(pick) = metric_picker(tok) {
            return match name {
                "radius" => el.radius(move || pick(&theme::theme().current_metrics())),
                "font_size" => el.font_size(move || pick(&theme::theme().current_metrics())),
                "height" => el.height(move || Length::Px(pick(&theme::theme().current_metrics()))),
                "opacity" => el.opacity(move || pick(&theme::theme().current_metrics())),
                _ => el,
            };
        }
    }

    // 常见响应式核心属性直接走类型化响应式闭包，避免仅静态求值一次
    let expr = attr.value.clone();
    let b = bindings.clone();
    match name {
        "width" => return el.width(move || eval_expr(&expr, &b).as_length().unwrap_or(Length::Auto)),
        "height" => return el.height(move || eval_expr(&expr, &b).as_length().unwrap_or(Length::Auto)),
        "min_width" => return el.min_width(move || eval_expr(&expr, &b).as_length().unwrap_or(Length::Auto)),
        "min_height" => return el.min_height(move || eval_expr(&expr, &b).as_length().unwrap_or(Length::Auto)),
        "max_width" => return el.max_width(move || eval_expr(&expr, &b).as_length().unwrap_or(Length::Auto)),
        "max_height" => return el.max_height(move || eval_expr(&expr, &b).as_length().unwrap_or(Length::Auto)),
        "gap" => return el.gap(move || eval_expr(&expr, &b).as_length().unwrap_or(Length::Px(0.0))),
        "gap_x" => return el.gap_x(move || eval_expr(&expr, &b).as_length().unwrap_or(Length::Px(0.0))),
        "gap_y" => return el.gap_y(move || eval_expr(&expr, &b).as_length().unwrap_or(Length::Px(0.0))),
        "padding" => return el.padding(move || eval_expr(&expr, &b).as_length().unwrap_or(Length::Px(0.0))),
        "padding_x" => return el.padding_x(move || eval_expr(&expr, &b).as_length().unwrap_or(Length::Px(0.0))),
        "padding_y" => return el.padding_y(move || eval_expr(&expr, &b).as_length().unwrap_or(Length::Px(0.0))),
        "grow" => return el.grow(move || eval_expr(&expr, &b).as_f32().unwrap_or(0.0)),
        "shrink" => return el.shrink(move || eval_expr(&expr, &b).as_f32().unwrap_or(1.0)),
        "opacity" => return el.opacity(move || eval_expr(&expr, &b).as_f32().unwrap_or(1.0)),
        "scale" => return el.scale(move || eval_expr(&expr, &b).as_f32().unwrap_or(1.0)),
        "radius" => return el.radius(move || eval_expr(&expr, &b).as_f32().unwrap_or(0.0)),
        "border_width" => return el.border_width(move || eval_expr(&expr, &b).as_f32().unwrap_or(0.0)),
        "font_size" => return el.font_size(move || eval_expr(&expr, &b).as_f32().unwrap_or(14.0)),
        "font_weight" => return el.font_weight(move || eval_expr(&expr, &b).as_f32().unwrap_or(400.0)),
        "disabled" => return el.disabled(move || eval_expr(&expr, &b).as_bool()),
        "clip" => return el.clip(move || eval_expr(&expr, &b).as_bool()),
        "wrap" => return el.wrap(move || eval_expr(&expr, &b).as_bool()),
        "focusable" => return el.focusable(move || eval_expr(&expr, &b).as_bool()),
        "placeholder" => return el.placeholder(move || eval_expr(&expr, &b).to_display_string()),
        "name" => return el.name(move || eval_expr(&expr, &b).to_display_string()),
        "background" => {
            return el.background(move || eval_expr(&expr, &b).as_color().unwrap_or(Color::TRANSPARENT));
        }
        "color" => {
            return el.color(move || eval_expr(&expr, &b).as_color().unwrap_or(Color::BLACK));
        }
        "border_color" => {
            return el.border_color(move || eval_expr(&expr, &b).as_color().unwrap_or(Color::TRANSPARENT));
        }
        "align" => {
            if let Some(a) = parse_align(&eval_expr(&expr, &b).to_display_string()) {
                return el.align(a);
            }
        }
        "justify" => {
            if let Some(j) = parse_justify(&eval_expr(&expr, &b).to_display_string()) {
                return el.justify(j);
            }
        }
        "direction" => {
            if let Some(d) = parse_direction(&eval_expr(&expr, &b).to_display_string()) {
                return el.direction(d);
            }
        }
        _ => {}
    }

    // 兜底：经属性注册表 `set_parsed` 统一处理全部 132 条核心属性
    if let Some(id) = PropId::from_name(name) {
        let val_str = expr_to_parse_text(&attr.value, bindings);
        match el.set_parsed(id, &val_str) {
            Ok(el) => return el,
            Err(e) => {
                tracing::warn!(prop = name, value = val_str, error = %e, "`.aur` 属性解析失败");
                return rect();
            }
        }
    }
    el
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
        "on_key_down" => el.on_key_down(move |e: &KeyEvent| invoke_handler(&handler, &b, &[Val::Str(key_event_name(e))])),
        "on_key_up" => el.on_key_up(move |e: &KeyEvent| invoke_handler(&handler, &b, &[Val::Str(key_event_name(e))])),
        "on_mount" => el.on_mount(move || invoke_handler(&handler, &b, &[])),
        "on_pointer_enter" => el.on_pointer_enter(move || invoke_handler(&handler, &b, &[])),
        "on_pointer_leave" => el.on_pointer_leave(move || invoke_handler(&handler, &b, &[])),
        other => {
            tracing::warn!(event = other, "`.aur` 解释器暂未接入该事件");
            el
        }
    }
}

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

fn parse_align(s: &str) -> Option<Align> {
    Some(match s.trim() {
        "start" => Align::Start,
        "center" => Align::Center,
        "end" => Align::End,
        "stretch" => Align::Stretch,
        "baseline" => Align::Baseline,
        _ => return None,
    })
}

fn parse_justify(s: &str) -> Option<Justify> {
    Some(match s.trim() {
        "start" => Justify::Start,
        "center" => Justify::Center,
        "end" => Justify::End,
        "between" | "space_between" | "space-between" => Justify::SpaceBetween,
        "around" | "space_around" | "space-around" => Justify::SpaceAround,
        "evenly" | "space_evenly" | "space-evenly" => Justify::SpaceEvenly,
        _ => return None,
    })
}

fn parse_direction(s: &str) -> Option<Direction> {
    Some(match s.trim() {
        "row" => Direction::Row,
        "column" => Direction::Column,
        _ => return None,
    })
}

/// 包装一份共享 [`ViewIr`] 的便捷别名。
pub type SharedViewIr = Arc<ViewIr>;
