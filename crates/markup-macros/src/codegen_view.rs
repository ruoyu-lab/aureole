//! 编译期 `.aur` 代码生成：
//! - 静态零开销后端：将 [`ViewIr`] 直接展开为原生类型安全的 Aureole 链式 API + 编译期静态 [`StyleSheet`]；
//! - 调试热重载后端：生成绑定表并接入 `aureole::markup::live_view`（由 `aureole-markup` 的 `debug_assertions + devtools` 自动切换）。

use std::collections::{HashMap, HashSet};

use markup_syntax::{
    AttrIr, BinaryOp, ElementIr, EventIr, ExprIr, InterpPart, LiteralIr, NodeIr, UnaryOp, ViewIr,
    schema,
};

use crate::CompiledComponentAsset;

/// 编译期静态代码生成环境（提供当前 `.aur` 引入的声明式子组件、Rust 路径别名与默认插槽状态）。
pub(crate) struct ViewGenEnv<'a> {
    pub components: &'a HashMap<String, CompiledComponentAsset>,
    pub rust_aliases: &'a HashMap<String, String>,
    pub has_default_slot: bool,
}

/// 视图绑定的宿主上下文。
#[derive(Clone)]
pub enum BindingCtx {
    /// `#[aureole::view]` 结构体上下文：已知字段走 `__this.<field>`，其余方法走 `__this.<method>()`。
    Struct {
        /// 结构体上的全部字段名
        fields: HashSet<String>,
        /// 当前循环/嵌套作用域里的局部变量名（如 `for item in items` 中的 `item`）
        locals: HashSet<String>,
        /// 当前视图作用域是否存在待透传给 `<slot />` 子内容的 `__aureole_sheet`
        has_sheet: bool,
    },
    /// `view!("./foo.aur", { a, b })` 函数内局部绑定上下文：每个绑定以 `Rc` 形式存储在 `__b_<name>`。
    Locals {
        /// 绑定表里传入的名字集合
        names: HashSet<String>,
        /// 循环局部变量名
        locals: HashSet<String>,
        /// 当前视图作用域是否存在待透传给 `<slot />` 子内容的 `__aureole_sheet`
        has_sheet: bool,
    },
}

impl BindingCtx {
    fn with_local(&self, name: &str) -> Self {
        let mut next = self.clone();
        match &mut next {
            Self::Struct { locals, .. } | Self::Locals { locals, .. } => {
                locals.insert(name.to_owned());
            }
        }
        next
    }

    fn with_sheet(&self, has_sheet: bool) -> Self {
        let mut next = self.clone();
        match &mut next {
            Self::Struct { has_sheet: hs, .. } | Self::Locals { has_sheet: hs, .. } => {
                *hs = has_sheet;
            }
        }
        next
    }

    fn has_sheet(&self) -> bool {
        match self {
            Self::Struct { has_sheet, .. } | Self::Locals { has_sheet, .. } => *has_sheet,
        }
    }

    fn is_local(&self, name: &str) -> bool {
        match self {
            Self::Struct { locals, .. } | Self::Locals { locals, .. } => locals.contains(name),
        }
    }

    /// 克隆进入闭包所需的上下文变量声明（`let __this = __this.clone();` 或局部 `__b_*` 与循环局部变量克隆）。
    fn capture_clones(&self, used_names: &HashSet<String>) -> String {
        let mut out = match self {
            Self::Struct { .. } => "let __this = __this.clone();".to_owned(),
            Self::Locals { names, .. } => {
                let mut s = String::new();
                for n in names {
                    if used_names.is_empty() || used_names.contains(n) {
                        s.push_str(&format!("let __b_{n} = __b_{n}.clone();"));
                    }
                }
                s
            }
        };
        let locals = match self {
            Self::Struct { locals, .. } | Self::Locals { locals, .. } => locals,
        };
        for loc in locals {
            out.push_str(&format!("let {loc} = {loc}.clone();"));
        }
        if self.has_sheet() {
            out.push_str("let __aureole_sheet = __aureole_sheet.clone();");
        }
        out
    }
}

/// 收集一棵 `ViewIr` 中在事件里以带参方式被调用的动作名（如 `on_click: remove(item.id)` 或 `on_change: set_text`），
/// 供 `view!` 调试期热重载准确按带参回调注册。
pub fn collect_arg_event_handlers(ir: &ViewIr) -> HashSet<String> {
    let mut out = HashSet::new();
    collect_node_event_handlers(&ir.root, &mut out);
    out
}

fn collect_node_event_handlers(node: &NodeIr, out: &mut HashSet<String>) {
    match node {
        NodeIr::Element(el) => {
            for ev in &el.events {
                let passes_arg = matches!(
                    ev.name.as_str(),
                    "on_change"
                        | "on_commit"
                        | "on_submit"
                        | "on_focus"
                        | "on_hover"
                        | "on_press"
                        | "on_key_down"
                        | "on_key_up"
                );
                match &ev.handler {
                    ExprIr::Call { callee, args, .. } if !args.is_empty() => {
                        if let ExprIr::Ident(name, _) = callee.as_ref() {
                            out.insert(name.clone());
                        }
                    }
                    ExprIr::Ident(name, _) if passes_arg => {
                        out.insert(name.clone());
                    }
                    _ => {}
                }
            }
            for ch in &el.children {
                collect_node_event_handlers(ch, out);
            }
        }
        NodeIr::If { then_branch, else_branch, .. } => {
            for n in then_branch {
                collect_node_event_handlers(n, out);
            }
            for n in else_branch {
                collect_node_event_handlers(n, out);
            }
        }
        NodeIr::For { body, .. } => {
            for n in body {
                collect_node_event_handlers(n, out);
            }
        }
    }
}

/// 生成编译期零开销静态 Rust 链式视图表达式。
pub(crate) fn gen_static_view(
    ir: &ViewIr,
    ctx: &BindingCtx,
    sheet_expr: Option<&str>,
    env: &ViewGenEnv<'_>,
) -> Result<String, String> {
    if let Some(sheet) = sheet_expr {
        let scoped_ctx = ctx.with_sheet(true);
        let code = gen_node(&ir.root, &scoped_ctx, env)?;
        Ok(format!(
            "{{ let __aureole_sheet: ::aureole::StyleSheet = {sheet}; ({code}).stylesheet(__aureole_sheet.clone()) }}"
        ))
    } else {
        let scoped_ctx = ctx.with_sheet(false);
        gen_node(&ir.root, &scoped_ctx, env)
    }
}

fn gen_node(node: &NodeIr, ctx: &BindingCtx, env: &ViewGenEnv<'_>) -> Result<String, String> {
    match node {
        NodeIr::Element(el) => gen_element(el, ctx, env),
        NodeIr::If { cond, then_branch, else_branch, .. } => {
            let mut used = HashSet::new();
            collect_expr_idents(cond, &mut used);
            let cond_caps = ctx.capture_clones(&used);
            let cond_code = gen_expr(cond, ctx)?;

            let then_caps = ctx.capture_clones(&HashSet::new());
            let then_code = gen_wrapped_nodes(then_branch, ctx, env)?;

            let mut out = format!(
                "::aureole::column().align(::aureole::Align::Stretch).child_when({{ {cond_caps} move || ({cond_code}) }}, {{ {then_caps} move || {then_code} }})"
            );
            if !else_branch.is_empty() {
                let else_caps = ctx.capture_clones(&HashSet::new());
                let else_code = gen_wrapped_nodes(else_branch, ctx, env)?;
                out.push_str(&format!(
                    ".child_when({{ {cond_caps} move || !({cond_code}) }}, {{ {else_caps} move || {else_code} }})"
                ));
            }
            Ok(out)
        }
        NodeIr::For { item, key, iter, body, .. } => {
            let iter_caps = ctx.capture_clones(&HashSet::new());
            let iter_code = gen_expr(iter, ctx)?;
            let child_ctx = ctx.with_local(item);
            let key_code = match key {
                Some(k) => {
                    let k_expr = gen_expr(k, &child_ctx)?;
                    format!("|{item}| ({k_expr}).clone()")
                }
                None => "|__item| ::std::format!(\"{__item:?}\")".to_owned(),
            };
            let body_caps = ctx.capture_clones(&HashSet::new());
            let body_code = gen_wrapped_nodes(body, &child_ctx, env)?;
            Ok(format!(
                "::aureole::column().align(::aureole::Align::Stretch).each({{ {iter_caps} move || ({iter_code}) }}, {key_code}, {{ {body_caps} move |__{item}_raw| {{ let {item} = ::std::rc::Rc::new(__{item}_raw); {body_code} }} }})"
            ))
        }
    }
}

fn gen_wrapped_nodes(nodes: &[NodeIr], ctx: &BindingCtx, env: &ViewGenEnv<'_>) -> Result<String, String> {
    match nodes {
        [] => Ok("::aureole::rect()".to_owned()),
        [only] => gen_node(only, ctx, env),
        many => {
            let mut out = "::aureole::column().align(::aureole::Align::Stretch)".to_owned();
            for n in many {
                out = gen_append_child(out, n, ctx, env)?;
            }
            Ok(out)
        }
    }
}

fn gen_append_child(
    mut parent: String,
    child: &NodeIr,
    ctx: &BindingCtx,
    env: &ViewGenEnv<'_>,
) -> Result<String, String> {
    match child {
        NodeIr::Element(el) => {
            let c = gen_element(el, ctx, env)?;
            parent.push_str(&format!(".child({c})"));
            Ok(parent)
        }
        NodeIr::If { cond, then_branch, else_branch, .. } => {
            let cond_caps = ctx.capture_clones(&HashSet::new());
            let cond_code = gen_expr(cond, ctx)?;
            let then_caps = ctx.capture_clones(&HashSet::new());
            let then_code = gen_wrapped_nodes(then_branch, ctx, env)?;
            parent.push_str(&format!(
                ".child_when({{ {cond_caps} move || ({cond_code}) }}, {{ {then_caps} move || {then_code} }})"
            ));
            if !else_branch.is_empty() {
                let else_caps = ctx.capture_clones(&HashSet::new());
                let else_code = gen_wrapped_nodes(else_branch, ctx, env)?;
                parent.push_str(&format!(
                    ".child_when({{ {cond_caps} move || !({cond_code}) }}, {{ {else_caps} move || {else_code} }})"
                ));
            }
            Ok(parent)
        }
        NodeIr::For { item, key, iter, body, .. } => {
            let iter_caps = ctx.capture_clones(&HashSet::new());
            let iter_code = gen_expr(iter, ctx)?;
            let child_ctx = ctx.with_local(item);
            let key_code = match key {
                Some(k) => {
                    let k_expr = gen_expr(k, &child_ctx)?;
                    format!("|{item}| ({k_expr}).clone()")
                }
                None => format!("|{item}| ::std::format!(\"{{{item}:?}}\")"),
            };
            let body_caps = ctx.capture_clones(&HashSet::new());
            let body_code = gen_wrapped_nodes(body, &child_ctx, env)?;
            parent.push_str(&format!(
                ".each({{ {iter_caps} move || ({iter_code}) }}, {key_code}, {{ {body_caps} move |__{item}_raw| {{ let {item} = ::std::rc::Rc::new(__{item}_raw); {body_code} }} }})"
            ));
            Ok(parent)
        }
    }
}

fn gen_element(el: &ElementIr, ctx: &BindingCtx, env: &ViewGenEnv<'_>) -> Result<String, String> {
    // 开放自定义/第三方组件与 `<import>` 引入的声明式 `.aur` 子组件
    if schema::is_custom_component(&el.tag) {
        if let Some(comp) = env.components.get(&el.tag) {
            return gen_imported_aur_component(el, comp, ctx, env);
        }
        let target_tag = env.rust_aliases.get(&el.tag).map_or(el.tag.as_str(), String::as_str);
        return gen_custom_component(el, target_tag, ctx, env);
    }

    let mut code = gen_base_element(el, ctx, env)?;

    for cls in &el.classes {
        code.push_str(&format!(".class({cls:?})"));
    }
    for (cls, cond, _) in &el.dynamic_classes {
        let caps = ctx.capture_clones(&HashSet::new());
        let c = gen_expr(cond, ctx)?;
        code.push_str(&format!(".class_when({cls:?}, {{ {caps} move || ({c}) }})"));
    }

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
        code = gen_attr(code, attr, ctx)?;
    }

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
        code = gen_event(code, ev, ctx)?;
    }

    let consumed_children = matches!(
        el.tag.as_str(),
        "scroll" | "scroll_x" | "scroll_y" | "scroll_y_fit" | "rich_text" | "overlay" | "slot"
    );
    if !consumed_children {
        for ch in &el.children {
            code = gen_append_child(code, ch, ctx, env)?;
        }
    }
    Ok(code)
}

fn gen_custom_component(
    el: &ElementIr,
    target_tag: &str,
    ctx: &BindingCtx,
    env: &ViewGenEnv<'_>,
) -> Result<String, String> {
    let mut args_code = Vec::with_capacity(el.args.len());
    for a in &el.args {
        args_code.push(gen_prop_expr(a, ctx, false)?);
    }
    let mut code = format!("{target_tag}({})", args_code.join(", "));

    // 组件自身方法/属性（核心属性与自定义构建器方法均可直接链式调用；`part`/`exit` 在转成 `Element` 后统一挂载）
    let mut post_attrs = Vec::new();
    for attr in &el.attrs {
        if matches!(attr.name.as_str(), "part" | "exit") {
            post_attrs.push(attr);
        } else if schema::prop_spec(&attr.name).is_some() || schema::is_shorthand_prop(&attr.name) {
            code = gen_attr(code, attr, ctx)?;
        } else {
            let v = gen_prop_expr(&attr.value, ctx, false)?;
            code.push_str(&format!(".{}({v})", attr.name));
        }
    }
    for ev in &el.events {
        code = gen_event(code, ev, ctx)?;
    }

    // 统一转为 Element，确保任何返回 `impl View` 的第三方组件都能挂类名、部位、退场动画与子元素
    code = format!("::aureole::View::into_element({code})");
    for attr in post_attrs {
        code = gen_attr(code, attr, ctx)?;
    }
    for cls in &el.classes {
        code.push_str(&format!(".class({cls:?})"));
    }
    for (cls, cond, _) in &el.dynamic_classes {
        let caps = ctx.capture_clones(&HashSet::new());
        let c = gen_expr(cond, ctx)?;
        code.push_str(&format!(".class_when({cls:?}, {{ {caps} move || ({c}) }})"));
    }
    for ch in &el.children {
        code = gen_append_child(code, ch, ctx, env)?;
    }
    Ok(code)
}

#[derive(Default)]
struct ChildUsage {
    value_idents: HashSet<String>,
    bool_cond_idents: HashSet<String>,
    non_bool_idents: HashSet<String>,
    signal_idents: HashSet<String>,
    slot_idents: HashSet<String>,
    /// 事件处理器名 -> 是否需要接收单个事件参数
    event_idents: HashMap<String, bool>,
}

fn analyze_child_usage(root: &NodeIr) -> ChildUsage {
    let mut u = ChildUsage::default();
    let mut locals = HashSet::new();
    collect_child_usage_node(root, &mut locals, &mut u);
    u
}

fn is_two_way_control(tag: &str) -> bool {
    matches!(
        tag,
        "text_field"
            | "text_area"
            | "checkbox"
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
    )
}

fn event_passes_arg(name: &str) -> bool {
    matches!(
        name,
        "on_change"
            | "on_commit"
            | "on_submit"
            | "on_focus"
            | "on_hover"
            | "on_press"
            | "on_key_down"
            | "on_key_up"
    )
}

fn is_enum_keyword_for_attr(attr: &str, kw: &str) -> bool {
    match attr {
        "align" | "align_self" | "justify_items" | "justify_self" => align_variant(kw).is_some(),
        "justify" | "align_content" => justify_variant(kw).is_some(),
        "direction" => direction_variant(kw).is_some(),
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

fn collect_child_usage_node(node: &NodeIr, locals: &mut HashSet<String>, u: &mut ChildUsage) {
    match node {
        NodeIr::Element(el) => {
            if el.tag == "slot" {
                let target = el
                    .args
                    .first()
                    .or_else(|| el.attrs.iter().find(|a| a.name == "of").map(|a| &a.value));
                if let Some(ExprIr::Ident(name, _)) = target
                    && !locals.contains(name)
                {
                    u.slot_idents.insert(name.clone());
                } else if let Some(expr) = target {
                    collect_child_expr(expr, locals, false, u);
                }
            } else {
                let two_way = is_two_way_control(&el.tag);
                for (idx, a) in el.args.iter().enumerate() {
                    if two_way
                        && idx == 0
                        && let ExprIr::Ident(name, _) = a
                        && !locals.contains(name)
                    {
                        u.signal_idents.insert(name.clone());
                        u.value_idents.insert(name.clone());
                        u.non_bool_idents.insert(name.clone());
                        continue;
                    }
                    collect_child_expr(a, locals, false, u);
                }
            }

            for (_, cond, _) in &el.dynamic_classes {
                collect_child_expr(cond, locals, true, u);
            }

            let two_way = is_two_way_control(&el.tag);
            for attr in &el.attrs {
                if el.tag == "slot" && attr.name == "of" {
                    continue;
                }
                if let ExprIr::Ident(kw, _) = &attr.value
                    && is_enum_keyword_for_attr(&attr.name, kw)
                {
                    continue;
                }
                if two_way
                    && matches!(attr.name.as_str(), "value" | "checked")
                    && let ExprIr::Ident(name, _) = &attr.value
                    && !locals.contains(name)
                {
                    u.signal_idents.insert(name.clone());
                    u.value_idents.insert(name.clone());
                    u.non_bool_idents.insert(name.clone());
                    continue;
                }
                let is_bool_attr = attr.name == "disabled";
                collect_child_expr(&attr.value, locals, is_bool_attr, u);
            }

            for ev in &el.events {
                let passes_arg = event_passes_arg(&ev.name);
                match &ev.handler {
                    ExprIr::Ident(name, _) if !locals.contains(name) => {
                        u.event_idents
                            .entry(name.clone())
                            .and_modify(|prev| *prev = *prev || passes_arg)
                            .or_insert(passes_arg);
                    }
                    ExprIr::Call { callee, args, .. } => {
                        if let ExprIr::Ident(name, _) = callee.as_ref()
                            && !locals.contains(name)
                        {
                            u.event_idents
                                .entry(name.clone())
                                .and_modify(|prev| *prev = *prev || !args.is_empty())
                                .or_insert(!args.is_empty());
                        }
                        for a in args {
                            collect_child_expr(a, locals, false, u);
                        }
                    }
                    other => collect_child_expr(other, locals, false, u),
                }
            }

            for ch in &el.children {
                collect_child_usage_node(ch, locals, u);
            }
        }
        NodeIr::If { cond, then_branch, else_branch, .. } => {
            collect_child_expr(cond, locals, true, u);
            for ch in then_branch {
                collect_child_usage_node(ch, locals, u);
            }
            for ch in else_branch {
                collect_child_usage_node(ch, locals, u);
            }
        }
        NodeIr::For { item, key, iter, body, .. } => {
            collect_child_expr(iter, locals, false, u);
            let inserted = locals.insert(item.clone());
            if let Some(k) = key {
                collect_child_expr(k, locals, false, u);
            }
            for ch in body {
                collect_child_usage_node(ch, locals, u);
            }
            if inserted {
                locals.remove(item);
            }
        }
    }
}

fn collect_child_expr(expr: &ExprIr, locals: &HashSet<String>, in_bool_ctx: bool, u: &mut ChildUsage) {
    match expr {
        ExprIr::Ident(name, _) => {
            if locals.contains(name) || name == "auto" || name.contains("::") {
                return;
            }
            u.value_idents.insert(name.clone());
            if in_bool_ctx {
                u.bool_cond_idents.insert(name.clone());
            } else {
                u.non_bool_idents.insert(name.clone());
            }
        }
        ExprIr::Field { base, .. } => collect_child_expr(base, locals, false, u),
        ExprIr::Unary { op, expr, .. } => {
            collect_child_expr(expr, locals, matches!(op, UnaryOp::Not), u);
        }
        ExprIr::Interp { parts, .. } => {
            for p in parts {
                if let InterpPart::Expr(e) = p {
                    collect_child_expr(e, locals, false, u);
                }
            }
        }
        ExprIr::Binary { op, left, right, .. } => {
            let sub_bool = matches!(op, BinaryOp::And | BinaryOp::Or);
            collect_child_expr(left, locals, sub_bool, u);
            collect_child_expr(right, locals, sub_bool, u);
        }
        ExprIr::Ternary { cond, then_expr, else_expr, .. } => {
            collect_child_expr(cond, locals, true, u);
            collect_child_expr(then_expr, locals, in_bool_ctx, u);
            collect_child_expr(else_expr, locals, in_bool_ctx, u);
        }
        ExprIr::Call { callee, args, .. } => {
            if let ExprIr::Ident(name, _) = callee.as_ref()
                && !matches!(name.as_str(), "calc" | "rgb" | "rgba")
            {
                collect_child_expr(callee, locals, false, u);
            }
            for a in args {
                collect_child_expr(a, locals, false, u);
            }
        }
        ExprIr::Tuple(items, _) | ExprIr::List(items, _) => {
            for i in items {
                collect_child_expr(i, locals, false, u);
            }
        }
        ExprIr::Literal(_, _) | ExprIr::Token(_, _) => {}
    }
}

fn gen_imported_aur_component(
    el: &ElementIr,
    comp: &CompiledComponentAsset,
    ctx: &BindingCtx,
    env: &ViewGenEnv<'_>,
) -> Result<String, String> {
    let usage = analyze_child_usage(&comp.ir.root);
    let mut temp_bindings: Vec<(String, String)> = Vec::new();
    let mut bound_names: HashSet<String> = HashSet::new();
    let mut fallthrough_attrs: Vec<&AttrIr> = Vec::new();
    let mut fallthrough_events: Vec<&EventIr> = Vec::new();

    for attr in &el.attrs {
        let name = &attr.name;
        if usage.slot_idents.contains(name) {
            let caps = ctx.capture_clones(&HashSet::new());
            let call = match &attr.value {
                ExprIr::Ident(src, _) => match ctx {
                    BindingCtx::Struct { fields, .. } => {
                        if fields.contains(src) {
                            format!("(__this.{src})()")
                        } else {
                            format!("__this.{src}()")
                        }
                    }
                    BindingCtx::Locals { .. } => format!("(__b_{src})()"),
                },
                other => gen_expr(other, ctx)?,
            };
            temp_bindings.push((
                name.clone(),
                format!("::std::rc::Rc::new({{ {caps} move || ::aureole::View::into_element({call}) }})"),
            ));
            bound_names.insert(name.clone());
        } else if usage.signal_idents.contains(name) {
            let sig = gen_signal_arg(Some(&attr.value), ctx, "()")?;
            temp_bindings.push((name.clone(), format!("::std::rc::Rc::new(({sig}).clone())")));
            bound_names.insert(name.clone());
        } else if usage.value_idents.contains(name) {
            let rhs = if expr_is_static(&attr.value) {
                let v = gen_expr(&attr.value, ctx)?;
                format!("::std::rc::Rc::new(::aureole::markup::PropVal({v}))")
            } else {
                let caps = ctx.capture_clones(&HashSet::new());
                let inner = gen_expr(&attr.value, ctx)?;
                format!("::std::rc::Rc::new(::aureole::markup::PropFn({{ {caps} move || ({inner}) }}))")
            };
            temp_bindings.push((name.clone(), rhs));
            bound_names.insert(name.clone());
        } else if schema::prop_spec(name).is_some()
            || schema::is_shorthand_prop(name)
            || schema::is_element_special_attr(name)
        {
            fallthrough_attrs.push(attr);
        } else {
            let mut msg = format!("组件 `{}` 未声明属性 `{name}`", el.tag);
            let candidates = usage.value_idents.iter().map(String::as_str);
            if let Some(hint) = schema::suggest(name, candidates) {
                msg.push_str(&format!("（你是不是想写 `{hint}`？）"));
            }
            return Err(msg);
        }
    }

    for ev in &el.events {
        if let Some(&passes_arg) = usage.event_idents.get(&ev.name) {
            let closure = gen_event_closure(&ev.handler, ctx, passes_arg)?;
            temp_bindings.push((ev.name.clone(), format!("::std::rc::Rc::new({closure})")));
            bound_names.insert(ev.name.clone());
        } else if usage.value_idents.contains(&ev.name) {
            let closure = gen_event_closure(&ev.handler, ctx, event_passes_arg(&ev.name))?;
            temp_bindings.push((ev.name.clone(), format!("::std::rc::Rc::new({closure})")));
            bound_names.insert(ev.name.clone());
        } else {
            fallthrough_events.push(ev);
        }
    }

    // 未传入的可选事件处理器自动补齐空操作，避免组件内部可点击项必须显式传占位回调
    let mut sorted_events: Vec<(&String, &bool)> = usage.event_idents.iter().collect();
    sorted_events.sort_by_key(|(k, _)| *k);
    for (ev_name, &passes_arg) in sorted_events {
        if !bound_names.contains(ev_name) {
            let noop = if passes_arg {
                "::std::rc::Rc::new(|_| {})"
            } else {
                "::std::rc::Rc::new(|| {})"
            };
            temp_bindings.push((ev_name.clone(), noop.to_owned()));
            bound_names.insert(ev_name.clone());
        }
    }

    // 校验缺失的必填属性（仅用于布尔条件类/分支的标志属性允许缺省并默认为 `false`）
    let mut sorted_values: Vec<&String> = usage.value_idents.iter().collect();
    sorted_values.sort();
    for req in sorted_values {
        if bound_names.contains(req) {
            continue;
        }
        if usage.bool_cond_idents.contains(req) && !usage.non_bool_idents.contains(req) {
            temp_bindings.push((
                req.clone(),
                "::std::rc::Rc::new(::aureole::markup::PropVal(false))".to_owned(),
            ));
            bound_names.insert(req.clone());
        } else {
            return Err(format!("调用组件 `{}` 时缺少必填属性 `{req}`", el.tag));
        }
    }

    // 默认插槽：支持 `<Card><text>...</text></Card>` 以及纯文本简写 `<Badge>已发布</Badge>`，
    // 若调用方持有样式表则延续其词法作用域样式，防止子组件的 `scoped` 阻断父级插槽内容的样式匹配
    let has_default_slot = !el.children.is_empty() || !el.args.is_empty();
    let sheet_attach = if ctx.has_sheet() {
        ".stylesheet(__aureole_sheet.clone())"
    } else {
        ""
    };
    if !el.children.is_empty() {
        let caps = ctx.capture_clones(&HashSet::new());
        let body = gen_wrapped_nodes(&el.children, ctx, env)?;
        temp_bindings.push((
            "__default_slot".to_owned(),
            format!("::std::rc::Rc::new({{ {caps} move || -> ::aureole::Element {{ ({body}){sheet_attach} }} }})"),
        ));
        bound_names.insert("__default_slot".to_owned());
    } else if let Some(first_arg) = el.args.first() {
        let arg = gen_prop_expr(first_arg, ctx, false)?;
        let caps = ctx.capture_clones(&HashSet::new());
        temp_bindings.push((
            "__default_slot".to_owned(),
            format!("::std::rc::Rc::new({{ {caps} move || -> ::aureole::Element {{ ::aureole::text({arg}){sheet_attach} }} }})"),
        ));
        bound_names.insert("__default_slot".to_owned());
    }

    let child_ctx = BindingCtx::Locals { names: bound_names, locals: HashSet::new(), has_sheet: false };
    let child_env = ViewGenEnv {
        components: &comp.components,
        rust_aliases: &comp.rust_aliases,
        has_default_slot,
    };
    let child_view = gen_static_view(&comp.ir, &child_ctx, comp.sheet_expr.as_deref(), &child_env)?;

    // 两阶段绑定（先在父作用域求值 `__prop_i`，再统一遮蔽 `__b_<name>`），避免同名属性互换产生遮蔽错误
    let mut block = String::from("({ ");
    for (idx, (_, rhs)) in temp_bindings.iter().enumerate() {
        block.push_str(&format!("let __prop_{idx} = {rhs}; "));
    }
    for (idx, (name, _)) in temp_bindings.iter().enumerate() {
        block.push_str(&format!("let __b_{name} = __prop_{idx}; "));
    }
    block.push_str(&child_view);
    block.push_str(" })");

    // 外层附着的类名、透传布局属性与事件均放在子作用域块外求值，确保严格读取父作用域
    for cls in &el.classes {
        block.push_str(&format!(".class({cls:?})"));
    }
    for (cls, cond, _) in &el.dynamic_classes {
        let caps = ctx.capture_clones(&HashSet::new());
        let c = gen_expr(cond, ctx)?;
        block.push_str(&format!(".class_when({cls:?}, {{ {caps} move || ({c}) }})"));
    }
    for attr in fallthrough_attrs {
        block = gen_attr(block, attr, ctx)?;
    }
    for ev in fallthrough_events {
        block = gen_event(block, ev, ctx)?;
    }
    Ok(block)
}

fn gen_base_element(el: &ElementIr, ctx: &BindingCtx, env: &ViewGenEnv<'_>) -> Result<String, String> {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let first_arg = el.args.first();

    match el.tag.as_str() {
        "column" => Ok("::aureole::column()".to_owned()),
        "row" => Ok("::aureole::row()".to_owned()),
        "rect" => Ok("::aureole::rect()".to_owned()),
        "grid" => Ok("::aureole::grid()".to_owned()),
        "flow" => Ok("::aureole::flow()".to_owned()),
        "spacer" => Ok("::aureole::rect().grow(1.0f32)".to_owned()),
        "slot" => {
            if let Some(expr) = first_arg.or_else(|| attr("of")) {
                let call = match expr {
                    ExprIr::Ident(name, _) => match ctx {
                        BindingCtx::Struct { fields, .. } => {
                            if fields.contains(name) {
                                format!("(__this.{name})()")
                            } else {
                                format!("__this.{name}()")
                            }
                        }
                        BindingCtx::Locals { .. } => format!("(__b_{name})()"),
                    },
                    other => gen_expr(other, ctx)?,
                };
                return Ok(format!("::aureole::View::into_element({call})"));
            }
            // 无参默认插槽 `<slot />` / `slot`
            if env.has_default_slot {
                Ok("(__b___default_slot)()".to_owned())
            } else if !el.children.is_empty() {
                gen_wrapped_nodes(&el.children, ctx, env)
            } else {
                Ok("::aureole::rect()".to_owned())
            }
        }
        "rich_text" => {
            let mut s = "::aureole::rich_text()".to_owned();
            for ch in &el.children {
                match ch {
                    NodeIr::Element(se) if se.tag == "span" => {
                        s.push_str(&format!(".span({})", gen_span(se, ctx)?));
                    }
                    other => {
                        s.push_str(&format!(".span(::aureole::Span::inline({}))", gen_node(other, ctx, env)?));
                    }
                }
            }
            Ok(s)
        }
        "span" => Ok(format!("::aureole::rich_text().span({})", gen_span(el, ctx)?)),
        "overlay" => gen_overlay(el, ctx, env),
        "scroll" => Ok(format!("::aureole::scroll({})", gen_wrapped_nodes(&el.children, ctx, env)?)),
        "scroll_x" => Ok(format!("::aureole::scroll_x({})", gen_wrapped_nodes(&el.children, ctx, env)?)),
        "scroll_y" => Ok(format!("::aureole::scroll_y({})", gen_wrapped_nodes(&el.children, ctx, env)?)),
        "scroll_y_fit" => Ok(format!("::aureole::scroll_y_fit({})", gen_wrapped_nodes(&el.children, ctx, env)?)),
        "text" => {
            if let Some(expr) = first_arg.or_else(|| attr("value")).or_else(|| attr("text")) {
                let arg = gen_prop_expr(expr, ctx, false)?;
                Ok(format!("::aureole::text({arg})"))
            } else {
                Ok("::aureole::text(\"\")".to_owned())
            }
        }
        "label" => {
            let arg = match first_arg.or_else(|| attr("value")) {
                Some(e) => gen_prop_expr(e, ctx, false)?,
                None => "\"\"".to_owned(),
            };
            let mut s = format!("::aureole::label({arg})");
            if let Some(target) = attr("target") {
                let h = gen_expr(target, ctx)?;
                s.push_str(&format!(".target({h})"));
            }
            Ok(format!("{s}.build().tag_name(\"label\")"))
        }
        "button" => {
            if let Some(expr) = first_arg.or_else(|| attr("label")) {
                let arg = gen_prop_expr(expr, ctx, false)?;
                Ok(format!("::aureole::button(::aureole::text({arg}))"))
            } else if !el.children.is_empty() {
                Ok("::aureole::button(::aureole::row().gap(6.0f32).align(::aureole::Align::Center))".to_owned())
            } else {
                Ok("::aureole::button(\"\")".to_owned())
            }
        }
        "text_field" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")), ctx, "::aureole::signal(::std::string::String::new())")?;
            Ok(format!("::aureole::text_field({sig})"))
        }
        "text_area" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")), ctx, "::aureole::signal(::std::string::String::new())")?;
            Ok(format!("::aureole::text_area({sig})"))
        }
        "checkbox" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")).or_else(|| attr("checked")), ctx, "::aureole::signal(false)")?;
            let mut s = format!("::aureole::checkbox({sig})");
            if let Some(lbl) = attr("label").or_else(|| el.args.get(1)) {
                let l = gen_prop_expr(lbl, ctx, false)?;
                s.push_str(&format!(".label({l})"));
            }
            s = gen_control_common(s, el, ctx)?;
            s = gen_control_events(s, el, ctx)?;
            Ok(format!("{s}.build().tag_name(\"checkbox\")"))
        }
        "switch" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")).or_else(|| attr("checked")), ctx, "::aureole::signal(false)")?;
            let mut s = format!("::aureole::switch({sig})");
            if let Some(lbl) = attr("label").or_else(|| el.args.get(1)) {
                let l = gen_prop_expr(lbl, ctx, false)?;
                s.push_str(&format!(".label({l})"));
            }
            s = gen_control_common(s, el, ctx)?;
            s = gen_control_events(s, el, ctx)?;
            Ok(format!("{s}.build().tag_name(\"switch\")"))
        }
        "slider" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")), ctx, "::aureole::signal(0.0f32)")?;
            let mut s = format!("::aureole::slider({sig})");
            if attr("min").is_some() || attr("max").is_some() {
                let lo = attr("min").map(|e| gen_expr(e, ctx)).transpose()?.unwrap_or_else(|| "0.0f32".to_owned());
                let hi = attr("max").map(|e| gen_expr(e, ctx)).transpose()?.unwrap_or_else(|| "1.0f32".to_owned());
                s.push_str(&format!(".range(({lo}) as f32, ({hi}) as f32)"));
            }
            if let Some(step) = attr("step") {
                let st = gen_expr(step, ctx)?;
                s.push_str(&format!(".step(({st}) as f32)"));
            }
            if let Some(vert) = attr("vertical") {
                let v = gen_expr(vert, ctx)?;
                s.push_str(&format!(".vertical({v})"));
            }
            s = gen_control_common(s, el, ctx)?;
            s = gen_control_events(s, el, ctx)?;
            Ok(format!("{s}.build().tag_name(\"slider\")"))
        }
        "progress_bar" => {
            let val = match first_arg.or_else(|| attr("value")) {
                Some(e) => {
                    if expr_is_static(e) {
                        format!("({}) as f32", gen_expr(e, ctx)?)
                    } else {
                        let caps = ctx.capture_clones(&HashSet::new());
                        let inner = gen_expr(e, ctx)?;
                        format!("{{ {caps} move || ({inner}) as f32 }}")
                    }
                }
                None => "0.0f32".to_owned(),
            };
            Ok(format!("::aureole::progress_bar({val}).build().tag_name(\"progress_bar\")"))
        }
        "number_field" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")), ctx, "::aureole::signal(0.0f64)")?;
            let mut s = format!("::aureole::number_field({sig})");
            if attr("min").is_some() || attr("max").is_some() {
                let lo = attr("min").map(|e| gen_expr(e, ctx)).transpose()?.unwrap_or_else(|| "0.0f64".to_owned());
                let hi = attr("max").map(|e| gen_expr(e, ctx)).transpose()?.unwrap_or_else(|| "100.0f64".to_owned());
                s.push_str(&format!(".range(({lo}) as f64, ({hi}) as f64)"));
            }
            if let Some(step) = attr("step") {
                let st = gen_expr(step, ctx)?;
                s.push_str(&format!(".step(({st}) as f64)"));
            }
            s = gen_control_common(s, el, ctx)?;
            s = gen_control_events(s, el, ctx)?;
            Ok(format!("{s}.build().tag_name(\"number_field\")"))
        }
        "select" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")), ctx, "::aureole::signal(::std::string::String::new())")?;
            let opts = gen_options_expr(el.args.get(1).or_else(|| attr("options")), ctx)?;
            let mut s = format!("::aureole::markup::build_select({sig}, {opts})");
            if let Some(ph) = attr("placeholder") {
                let p = gen_expr(ph, ctx)?;
                s.push_str(&format!(".placeholder({p})"));
            }
            s = gen_control_common(s, el, ctx)?;
            s = gen_control_events(s, el, ctx)?;
            Ok(format!("{s}.build().tag_name(\"select\")"))
        }
        "segmented" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")), ctx, "::aureole::signal(::std::string::String::new())")?;
            let opts = gen_options_expr(el.args.get(1).or_else(|| attr("options")), ctx)?;
            let mut s = format!("::aureole::markup::build_segmented({sig}, {opts})");
            s = gen_control_common(s, el, ctx)?;
            s = gen_control_events(s, el, ctx)?;
            Ok(format!("{s}.build().tag_name(\"segmented\")"))
        }
        "radio_group" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")), ctx, "::aureole::signal(::std::string::String::new())")?;
            let opts = gen_options_expr(el.args.get(1).or_else(|| attr("options")), ctx)?;
            let mut s = format!("::aureole::markup::build_radio_group({sig}, {opts})");
            if let Some(h) = attr("horizontal") {
                let v = gen_expr(h, ctx)?;
                s = format!("(if {v} {{ ({s}).direction(::aureole::Direction::Row) }} else {{ {s} }})");
            }
            s = gen_control_common(s, el, ctx)?;
            s = gen_control_events(s, el, ctx)?;
            Ok(format!("{s}.build().tag_name(\"radio_group\")"))
        }
        "date_picker" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")), ctx, "::aureole::signal(::aureole::today())")?;
            let mut s = format!("::aureole::date_picker({sig})");
            if let Some(ph) = attr("placeholder") {
                let p = gen_expr(ph, ctx)?;
                s.push_str(&format!(".placeholder({p})"));
            }
            s = gen_control_common(s, el, ctx)?;
            s = gen_control_events(s, el, ctx)?;
            Ok(format!("{s}.build().tag_name(\"date_picker\")"))
        }
        "time_picker" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")), ctx, "::aureole::signal(::aureole::Time::new(9, 0))")?;
            let mut s = format!("::aureole::time_picker({sig})");
            if let Some(ph) = attr("placeholder") {
                let p = gen_expr(ph, ctx)?;
                s.push_str(&format!(".placeholder({p})"));
            }
            if let Some(sec) = attr("seconds") {
                let v = gen_expr(sec, ctx)?;
                s.push_str(&format!(".seconds({v})"));
            }
            if let Some(th) = attr("twelve_hour") {
                let v = gen_expr(th, ctx)?;
                s.push_str(&format!(".twelve_hour({v})"));
            }
            s = gen_control_common(s, el, ctx)?;
            s = gen_control_events(s, el, ctx)?;
            Ok(format!("{s}.build().tag_name(\"time_picker\")"))
        }
        "color_picker" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")), ctx, "::aureole::signal(::aureole::Color::hex(0x2563eb))")?;
            let mut s = format!("::aureole::color_picker({sig})");
            s = gen_control_common(s, el, ctx)?;
            s = gen_control_events(s, el, ctx)?;
            Ok(format!("{s}.build().tag_name(\"color_picker\")"))
        }
        "file_picker" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")), ctx, "::aureole::signal(::core::option::Option::<::std::path::PathBuf>::None)")?;
            let mut s = format!("::aureole::file_picker({sig})");
            if let Some(t) = attr("title") {
                let v = gen_expr(t, ctx)?;
                s.push_str(&format!(".title({v})"));
            }
            if let Some(c) = attr("clearable") {
                let v = gen_expr(c, ctx)?;
                s.push_str(&format!(".clearable({v})"));
            }
            if let Some(d) = attr("droppable") {
                let v = gen_expr(d, ctx)?;
                s.push_str(&format!(".droppable({v})"));
            }
            s = gen_control_common(s, el, ctx)?;
            s = gen_control_events(s, el, ctx)?;
            Ok(format!("{s}.build().tag_name(\"file_picker\")"))
        }
        "calendar" => {
            let sig = gen_signal_arg(first_arg.or_else(|| attr("value")), ctx, "::aureole::signal(::aureole::today())")?;
            let mut s = format!("::aureole::calendar({sig})");
            s = gen_control_events(s, el, ctx)?;
            Ok(format!("{s}.build().tag_name(\"calendar\")"))
        }
        "image" => {
            let src = match first_arg.or_else(|| attr("src")).or_else(|| attr("source")) {
                Some(e) => gen_prop_expr(e, ctx, false)?,
                None => "\"\"".to_owned(),
            };
            Ok(format!("::aureole::image({src})"))
        }
        "path" => {
            let d = match first_arg.or_else(|| attr("d")).or_else(|| attr("path")) {
                Some(e) => gen_expr(e, ctx)?,
                None => "\"\"".to_owned(),
            };
            Ok(format!("::aureole::path(::aureole::VectorPath::svg({d}))"))
        }
        other => Err(format!("未知内置元素 `{other}`")),
    }
}

fn gen_control_common(mut code: String, el: &ElementIr, ctx: &BindingCtx) -> Result<String, String> {
    if let Some(dis) = el.attrs.iter().find(|a| a.name == "disabled") {
        let v = gen_prop_expr(&dis.value, ctx, false)?;
        code.push_str(&format!(".disabled({v})"));
    }
    if let Some(fh) = el.attrs.iter().find(|a| a.name == "focus_handle") {
        let h = gen_expr(&fh.value, ctx)?;
        code.push_str(&format!(".focus_handle({h})"));
    }
    Ok(code)
}

fn gen_options_expr(expr: Option<&ExprIr>, ctx: &BindingCtx) -> Result<String, String> {
    let Some(expr) = expr else {
        return Ok("::std::vec::Vec::<(&'static str, &'static str)>::new()".to_owned());
    };
    if let ExprIr::List(items, _) = expr {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            if let ExprIr::Tuple(pair, _) = item
                && pair.len() == 2
            {
                let k = gen_expr(&pair[0], ctx)?;
                let l = gen_expr(&pair[1], ctx)?;
                out.push(format!("({k}, {l})"));
            } else {
                let v = gen_expr(item, ctx)?;
                out.push(format!("({v}, {v})"));
            }
        }
        return Ok(format!("[{}]", out.join(", ")));
    }
    gen_expr(expr, ctx)
}

fn gen_span(el: &ElementIr, ctx: &BindingCtx) -> Result<String, String> {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let content = match el.args.first().or_else(|| attr("value")).or_else(|| attr("text")) {
        Some(e) => gen_prop_expr(e, ctx, false)?,
        None => "\"\"".to_owned(),
    };
    let mut s = format!("::aureole::span({content})");
    for a in &el.attrs {
        match a.name.as_str() {
            "font_size" | "font_weight" => {
                if expr_is_static(&a.value) {
                    let v = gen_expr(&a.value, ctx)?;
                    s.push_str(&format!(".{}(({v}) as f32)", a.name));
                } else {
                    let caps = ctx.capture_clones(&HashSet::new());
                    let inner = gen_expr(&a.value, ctx)?;
                    s.push_str(&format!(".{}({{ {caps} move || ({inner}) as f32 }})", a.name));
                }
            }
            "color" => {
                if let ExprIr::Token(tok, _) = &a.value
                    && schema::PALETTE_TOKENS.contains(&tok.as_str())
                {
                    s.push_str(&format!(".color(::aureole::theme::tone(|__p| __p.{tok}))"));
                } else {
                    let v = gen_prop_expr(&a.value, ctx, false)?;
                    s.push_str(&format!(".color({v})"));
                }
            }
            "italic" | "underline" | "strikethrough" | "code" | "font_family" | "link" => {
                let v = gen_expr(&a.value, ctx)?;
                s.push_str(&format!(".{}({v})", a.name));
            }
            "letter_spacing" => {
                let v = gen_expr(&a.value, ctx)?;
                s.push_str(&format!(".letter_spacing(({v}) as f32)"));
            }
            _ => {}
        }
    }
    for ev in &el.events {
        if ev.name == "on_click" {
            let h = gen_event_closure(&ev.handler, ctx, false)?;
            s.push_str(&format!(".on_click({h})"));
        }
    }
    Ok(s)
}

fn gen_overlay(el: &ElementIr, ctx: &BindingCtx, env: &ViewGenEnv<'_>) -> Result<String, String> {
    let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
    let (anchor_code, content_nodes) = match el.children.as_slice() {
        [] => ("::aureole::rect()".to_owned(), &[][..]),
        [only] => ("::aureole::rect()".to_owned(), std::slice::from_ref(only)),
        [first, rest @ ..] => (gen_node(first, ctx, env)?, rest),
    };
    let caps = ctx.capture_clones(&HashSet::new());
    let body_code = gen_wrapped_nodes(content_nodes, ctx, env)?;
    let mut ov = format!("::aureole::Overlay::new({{ {caps} move || {body_code} }})");
    if let Some(p_expr) = attr("placement") {
        let raw = match p_expr {
            ExprIr::Literal(LiteralIr::Str(s), _) | ExprIr::Ident(s, _) => Some(s.as_str()),
            _ => None,
        };
        if let Some(p_str) = raw {
            if matches!(p_str.trim(), "window" | "center") {
                ov.push_str(".centered(true)");
            } else {
                ov.push_str(&format!(
                    ".placement(::aureole::markup::parse_placement({p_str:?}).unwrap_or_default())"
                ));
            }
        } else {
            let v = gen_expr(p_expr, ctx)?;
            ov.push_str(&format!(
                ".placement(::aureole::markup::parse_placement(&({v})).unwrap_or_default())"
            ));
        }
    }
    if let Some(off) = attr("offset") {
        let v = gen_expr(off, ctx)?;
        ov.push_str(&format!(".offset(({v}) as f32)"));
    }
    if let Some(m) = attr("margin") {
        let v = gen_expr(m, ctx)?;
        ov.push_str(&format!(".margin(({v}) as f32)"));
    }
    if let Some(m) = attr("modal") {
        let v = gen_expr(m, ctx)?;
        ov.push_str(&format!(".modal({v})"));
    }
    if let Some(af) = attr("auto_focus") {
        let v = gen_expr(af, ctx)?;
        ov.push_str(&format!(".auto_focus({v})"));
    }
    if let Some(pt) = attr("passthrough") {
        let v = gen_expr(pt, ctx)?;
        ov.push_str(&format!(".passthrough({v})"));
    }
    if let Some(ev) = el.events.iter().find(|e| e.name == "on_dismiss") {
        let caps_d = ctx.capture_clones(&HashSet::new());
        let call = match &ev.handler {
            ExprIr::Ident(name, _) => match ctx {
                BindingCtx::Struct { .. } => format!("__this.{name}()"),
                BindingCtx::Locals { .. } => format!("(__b_{name})()"),
            },
            ExprIr::Call { callee, args, .. } => {
                let mut call_args = Vec::with_capacity(args.len());
                for a in args {
                    call_args.push(gen_expr(a, ctx)?);
                }
                match callee.as_ref() {
                    ExprIr::Ident(name, _) => match ctx {
                        BindingCtx::Struct { .. } => format!("__this.{name}({})", call_args.join(", ")),
                        BindingCtx::Locals { .. } => format!("(__b_{name})({})", call_args.join(", ")),
                    },
                    other => format!("({})({})", gen_expr(other, ctx)?, call_args.join(", ")),
                }
            }
            other => gen_expr(other, ctx)?,
        };
        ov.push_str(&format!(".on_dismiss({{ {caps_d} move |_| {{ {call}; }} }})"));
    }

    let open_code = match el.args.first().or_else(|| attr("open")) {
        Some(e) => gen_prop_expr(e, ctx, false)?,
        None => "false".to_owned(),
    };
    Ok(format!("({anchor_code}).overlay({open_code}, {ov})"))
}

fn gen_control_events(mut code: String, el: &ElementIr, ctx: &BindingCtx) -> Result<String, String> {
    for ev in &el.events {
        if matches!(ev.name.as_str(), "on_change" | "on_commit") {
            let h = gen_event_closure(&ev.handler, ctx, true)?;
            code.push_str(&format!(".{}({h})", ev.name));
        }
    }
    Ok(code)
}

fn gen_signal_arg(expr: Option<&ExprIr>, ctx: &BindingCtx, default_code: &str) -> Result<String, String> {
    let Some(expr) = expr else {
        return Ok(default_code.to_owned());
    };
    if let ExprIr::Ident(name, _) = expr {
        if ctx.is_local(name) {
            return Ok(name.clone());
        }
        return match ctx {
            BindingCtx::Struct { fields, .. } if fields.contains(name) => Ok(format!("__this.{name}")),
            BindingCtx::Locals { names, .. } if names.contains(name) => Ok(format!("(*__b_{name})")),
            _ => gen_expr(expr, ctx),
        };
    }
    gen_expr(expr, ctx)
}

fn gen_attr(mut code: String, attr: &AttrIr, ctx: &BindingCtx) -> Result<String, String> {
    let name = attr.name.as_str();

    // 简写属性
    match name {
        "size" => {
            if let ExprIr::Tuple(items, _) = &attr.value
                && items.len() == 2
            {
                let w = gen_prop_expr(&items[0], ctx, true)?;
                let h = gen_prop_expr(&items[1], ctx, true)?;
                code.push_str(&format!(".size({w}, {h})"));
                return Ok(code);
            }
            let s = gen_prop_expr(&attr.value, ctx, true)?;
            code.push_str(&format!(".width({s}).height({s})"));
            return Ok(code);
        }
        "border" => {
            if let ExprIr::Tuple(items, _) = &attr.value
                && items.len() == 2
            {
                let w = gen_prop_expr(&items[0], ctx, false)?;
                let c = gen_prop_expr(&items[1], ctx, false)?;
                code.push_str(&format!(".border({w}, {c})"));
                return Ok(code);
            }
            return Ok(code);
        }
        "translation" => {
            if let ExprIr::Tuple(items, _) = &attr.value
                && items.len() == 2
            {
                let x = gen_prop_expr(&items[0], ctx, false)?;
                let y = gen_prop_expr(&items[1], ctx, false)?;
                code.push_str(&format!(".translation({x}, {y})"));
                return Ok(code);
            }
            return Ok(code);
        }
        "full_width" | "full_height" | "full_size" => {
            let v = gen_expr(&attr.value, ctx)?;
            code.push_str(&format!(".{name}({v})"));
            return Ok(code);
        }
        "margin" | "margin_x" | "margin_y" => {
            let v = gen_prop_expr(&attr.value, ctx, true)?;
            code.push_str(&format!(".{name}({v})"));
            return Ok(code);
        }
        "exit" => {
            let v = gen_expr(&attr.value, ctx)?;
            return Ok(format!("::aureole::markup::apply_exit_spec({code}, &::std::string::String::from({v}))"));
        }
        "focus_handle" => {
            let h = gen_expr(&attr.value, ctx)?;
            code.push_str(&format!(".focus_handle({h})"));
            return Ok(code);
        }
        "part" => {
            let p = gen_expr(&attr.value, ctx)?;
            code.push_str(&format!(".part({p})"));
            return Ok(code);
        }
        _ => {}
    }

    // 枚举关键字属性
    if let ExprIr::Ident(kw, _) = &attr.value
        && !is_bound_ident(kw, ctx)
    {
        match name {
            "align" | "align_self" | "justify_items" | "justify_self" => {
                if let Some(v) = align_variant(kw) {
                    code.push_str(&format!(".{name}(::aureole::Align::{v})"));
                    return Ok(code);
                }
            }
            "justify" | "align_content" => {
                if let Some(v) = justify_variant(kw) {
                    code.push_str(&format!(".{name}(::aureole::Justify::{v})"));
                    return Ok(code);
                }
            }
            "direction" => {
                if let Some(v) = direction_variant(kw) {
                    code.push_str(&format!(".{name}(::aureole::Direction::{v})"));
                    return Ok(code);
                }
            }
            _ => {}
        }
    }

    // 动态主题令牌 `$token`
    if let ExprIr::Token(tok, _) = &attr.value {
        if schema::PALETTE_TOKENS.contains(&tok.as_str()) {
            code.push_str(&format!(".{name}(::aureole::theme::tone(|__p| __p.{tok}))"));
            return Ok(code);
        }
        if schema::METRIC_TOKENS.contains(&tok.as_str()) {
            let is_len = schema::prop_spec(name).is_some_and(|p| p.kind == schema::PropKind::Length);
            if is_len {
                code.push_str(&format!(".{name}(move || ::aureole::Length::Px(::aureole::theme::theme().current_metrics().{tok}))"));
            } else {
                code.push_str(&format!(".{name}(move || ::aureole::theme::theme().current_metrics().{tok})"));
            }
            return Ok(code);
        }
    }

    let is_len = schema::prop_spec(name).is_some_and(|p| p.kind == schema::PropKind::Length);
    let is_f32 = schema::prop_spec(name).is_some_and(|p| p.kind == schema::PropKind::Float);

    // 浮点属性（如 `font_size: 16`、`radius: 8px`、`grow: 1`）：字面量统一补 `f32`
    if is_f32 && expr_is_static(&attr.value) {
        let v = gen_expr(&attr.value, ctx)?;
        code.push_str(&format!(".{name}(({v}) as f32)"));
        return Ok(code);
    }

    // `Length` 属性若写成字符串（如 `width: "calc(100% - 20px)"`），经 `set_parsed` 透传
    if is_len
        && let ExprIr::Literal(LiteralIr::Str(s), _) = &attr.value
    {
        let upper = name.to_ascii_uppercase();
        return Ok(format!(
            "::aureole::markup::__private::set_length_text({code}, ::aureole::property::{upper}.id(), {s:?}, ::std::concat!(::std::file!(), \":\", ::std::line!()))"
        ));
    }

    let val_code = gen_prop_expr(&attr.value, ctx, is_len)?;
    code.push_str(&format!(".{name}({val_code})"));
    Ok(code)
}

fn gen_event(mut code: String, ev: &EventIr, ctx: &BindingCtx) -> Result<String, String> {
    if matches!(ev.name.as_str(), "on_key_down" | "on_key_up") {
        let caps = ctx.capture_clones(&HashSet::new());
        let closure = match &ev.handler {
            ExprIr::Ident(name, _) => match ctx {
                BindingCtx::Struct { .. } => {
                    format!("{{ {caps} move |__e: &::aureole::KeyEvent| {{ __this.{name}(::aureole::markup::key_event_name(__e)); }} }}")
                }
                BindingCtx::Locals { .. } => {
                    format!("{{ {caps} move |__e: &::aureole::KeyEvent| {{ (__b_{name})(::aureole::markup::key_event_name(__e)); }} }}")
                }
            },
            ExprIr::Call { callee, args, .. } => {
                let mut pre = String::new();
                let mut call_args = Vec::with_capacity(args.len());
                for (idx, a) in args.iter().enumerate() {
                    let a_code = gen_expr(a, ctx)?;
                    pre.push_str(&format!("let __arg{idx} = ({a_code}).clone();"));
                    call_args.push(format!("__arg{idx}.clone()"));
                }
                let args_joined = call_args.join(", ");
                let call_stmt = match callee.as_ref() {
                    ExprIr::Ident(name, _) => match ctx {
                        BindingCtx::Struct { .. } => format!("__this.{name}({args_joined})"),
                        BindingCtx::Locals { .. } => format!("(__b_{name})({args_joined})"),
                    },
                    other => format!("({})({args_joined})", gen_expr(other, ctx)?),
                };
                format!("{{ {caps} {pre} move |_e: &::aureole::KeyEvent| {{ {call_stmt}; }} }}")
            }
            other => {
                let body = gen_expr(other, ctx)?;
                format!("{{ {caps} move |_e: &::aureole::KeyEvent| {{ {body}; }} }}")
            }
        };
        code.push_str(&format!(".{}({closure})", ev.name));
        return Ok(code);
    }
    let passes_arg = matches!(
        ev.name.as_str(),
        "on_change" | "on_commit" | "on_submit" | "on_focus" | "on_hover" | "on_press"
    );
    let closure = gen_event_closure(&ev.handler, ctx, passes_arg)?;
    code.push_str(&format!(".{}({closure})", ev.name));
    Ok(code)
}

fn gen_event_closure(handler: &ExprIr, ctx: &BindingCtx, passes_arg: bool) -> Result<String, String> {
    let caps = ctx.capture_clones(&HashSet::new());
    match handler {
        ExprIr::Ident(name, _) => {
            if passes_arg {
                match ctx {
                    BindingCtx::Struct { .. } => Ok(format!("{{ {caps} move |__v| {{ __this.{name}(__v); }} }}")),
                    BindingCtx::Locals { .. } => Ok(format!("{{ {caps} move |__v| {{ (__b_{name})(__v); }} }}")),
                }
            } else {
                match ctx {
                    BindingCtx::Struct { .. } => Ok(format!("{{ {caps} move || {{ __this.{name}(); }} }}")),
                    BindingCtx::Locals { .. } => Ok(format!("{{ {caps} move || {{ (__b_{name})(); }} }}")),
                }
            }
        }
        ExprIr::Call { callee, args, .. } => {
            // 预先在闭包外对实参求值并克隆，避免循环项 `item` 被多次移动
            let mut pre = String::new();
            let mut call_args = Vec::with_capacity(args.len());
            for (idx, a) in args.iter().enumerate() {
                let a_code = gen_expr(a, ctx)?;
                pre.push_str(&format!("let __arg{idx} = ({a_code}).clone();"));
                call_args.push(format!("__arg{idx}.clone()"));
            }
            let args_joined = call_args.join(", ");
            let call_stmt = match callee.as_ref() {
                ExprIr::Ident(name, _) => match ctx {
                    BindingCtx::Struct { .. } => format!("__this.{name}({args_joined})"),
                    BindingCtx::Locals { .. } => format!("(__b_{name})({args_joined})"),
                },
                other => format!("({})({args_joined})", gen_expr(other, ctx)?),
            };
            if passes_arg {
                Ok(format!("{{ {caps} {pre} move |_| {{ {call_stmt}; }} }}"))
            } else {
                Ok(format!("{{ {caps} {pre} move || {{ {call_stmt}; }} }}"))
            }
        }
        other => {
            let body = gen_expr(other, ctx)?;
            if passes_arg {
                Ok(format!("{{ {caps} move |_| {{ {body}; }} }}"))
            } else {
                Ok(format!("{{ {caps} move || {{ {body}; }} }}"))
            }
        }
    }
}

fn gen_prop_expr(expr: &ExprIr, ctx: &BindingCtx, as_length: bool) -> Result<String, String> {
    if expr_is_static(expr) {
        let code = gen_expr(expr, ctx)?;
        return Ok(if as_length { wrap_length_literal(expr, code) } else { code });
    }
    let caps = ctx.capture_clones(&HashSet::new());
    let inner = gen_expr(expr, ctx)?;
    Ok(format!("{{ {caps} move || ({inner}) }}"))
}

fn wrap_length_literal(expr: &ExprIr, code: String) -> String {
    match expr {
        ExprIr::Literal(LiteralIr::Int(n), _) => format!("::aureole::px({n}.0f32)"),
        ExprIr::Literal(LiteralIr::Float(f), _) => format!("::aureole::px({f:?}f32)"),
        _ => code,
    }
}

fn gen_expr(expr: &ExprIr, ctx: &BindingCtx) -> Result<String, String> {
    match expr {
        ExprIr::Ident(name, _) => {
            if name == "auto" {
                return Ok("::aureole::auto()".to_owned());
            }
            // 路径枚举常量（如 `Tone::Accent`）直接原样输出
            if name.contains("::") {
                return Ok(name.clone());
            }
            if ctx.is_local(name) {
                return Ok(name.clone());
            }
            match ctx {
                BindingCtx::Struct { fields, .. } => {
                    if fields.contains(name) {
                        Ok(format!("::aureole::markup::ReadPropValue::read_view_val(&__this.{name})"))
                    } else {
                        Ok(format!("__this.{name}()"))
                    }
                }
                BindingCtx::Locals { names, .. } => {
                    if names.contains(name) {
                        Ok(format!("::aureole::markup::ReadPropValue::read_view_val(&__b_{name})"))
                    } else {
                        Ok(name.clone())
                    }
                }
            }
        }
        ExprIr::Field { base, field, .. } => {
            let b = gen_expr(base, ctx)?;
            if field == "len" || field == "is_empty" {
                Ok(format!("({b}).{field}()"))
            } else {
                Ok(format!("(({b}).{field}).clone()"))
            }
        }
        ExprIr::Literal(lit, _) => match lit {
            LiteralIr::Str(s) => Ok(format!("{s:?}")),
            LiteralIr::Int(n) => Ok(format!("{n}")),
            LiteralIr::Float(f) => Ok(format!("{f:?}f32")),
            LiteralIr::Bool(b) => Ok(if *b { "true".to_owned() } else { "false".to_owned() }),
            LiteralIr::Color(hex) => gen_color_literal(hex),
            LiteralIr::Dimension(v, u) => gen_dimension(*v, u),
        },
        ExprIr::Token(tok, _) => {
            if schema::PALETTE_TOKENS.contains(&tok.as_str()) {
                Ok(format!("::aureole::theme::palette().{tok}"))
            } else if schema::METRIC_TOKENS.contains(&tok.as_str()) {
                Ok(format!("::aureole::theme::theme().current_metrics().{tok}"))
            } else {
                Err(format!("未知主题令牌 `${tok}`"))
            }
        }
        ExprIr::Interp { parts, .. } => {
            let mut fmt_str = String::new();
            let mut args = Vec::new();
            for p in parts {
                match p {
                    InterpPart::Text(t) => {
                        for ch in t.chars() {
                            if ch == '{' {
                                fmt_str.push_str("{{");
                            } else if ch == '}' {
                                fmt_str.push_str("}}");
                            } else {
                                fmt_str.push(ch);
                            }
                        }
                    }
                    InterpPart::Expr(e) => {
                        fmt_str.push_str("{}");
                        args.push(gen_expr(e, ctx)?);
                    }
                }
            }
            if args.is_empty() {
                Ok(format!("{fmt_str:?}"))
            } else {
                Ok(format!("::std::format!({fmt_str:?}, {})", args.join(", ")))
            }
        }
        ExprIr::Unary { op, expr, .. } => {
            let inner = gen_expr(expr, ctx)?;
            Ok(match op {
                UnaryOp::Not => format!("!({inner})"),
                UnaryOp::Neg => format!("-({inner})"),
            })
        }
        ExprIr::Binary { op, left, right, .. } => {
            let l = gen_expr(left, ctx)?;
            let r = gen_expr(right, ctx)?;
            let sym = match op {
                BinaryOp::Add => "+",
                BinaryOp::Sub => "-",
                BinaryOp::Mul => "*",
                BinaryOp::Div => "/",
                BinaryOp::Rem => "%",
                BinaryOp::Eq => "==",
                BinaryOp::Ne => "!=",
                BinaryOp::Lt => "<",
                BinaryOp::Le => "<=",
                BinaryOp::Gt => ">",
                BinaryOp::Ge => ">=",
                BinaryOp::And => "&&",
                BinaryOp::Or => "||",
            };
            Ok(format!("(({l}) {sym} ({r}))"))
        }
        ExprIr::Ternary { cond, then_expr, else_expr, .. } => {
            let c = gen_expr(cond, ctx)?;
            let t = gen_expr(then_expr, ctx)?;
            let e = gen_expr(else_expr, ctx)?;
            Ok(format!("(if {c} {{ {t} }} else {{ {e} }})"))
        }
        ExprIr::Call { callee, args, .. } => {
            if let ExprIr::Ident(name, _) = callee.as_ref() {
                match name.as_str() {
                    "calc" if args.len() == 1 => {
                        let a = gen_expr(&args[0], ctx)?;
                        return Ok(format!("::aureole::markup::__private::calc_or_auto(&({a}), ::std::concat!(::std::file!(), \":\", ::std::line!()))"));
                    }
                    "rgba" if args.len() == 4 => {
                        let r = gen_expr(&args[0], ctx)?;
                        let g = gen_expr(&args[1], ctx)?;
                        let b = gen_expr(&args[2], ctx)?;
                        let a = gen_expr(&args[3], ctx)?;
                        return Ok(format!("::aureole::Color::rgba(({r}) as u8, ({g}) as u8, ({b}) as u8, ({a}) as f32)"));
                    }
                    "rgb" if args.len() == 3 => {
                        let r = gen_expr(&args[0], ctx)?;
                        let g = gen_expr(&args[1], ctx)?;
                        let b = gen_expr(&args[2], ctx)?;
                        return Ok(format!("::aureole::Color::rgb(({r}) as u8, ({g}) as u8, ({b}) as u8)"));
                    }
                    _ => {}
                }
            }
            let c = gen_expr(callee, ctx)?;
            let mut a_list = Vec::with_capacity(args.len());
            for a in args {
                a_list.push(gen_expr(a, ctx)?);
            }
            Ok(format!("({c})({})", a_list.join(", ")))
        }
        ExprIr::Tuple(items, _) => {
            let mut list = Vec::with_capacity(items.len());
            for i in items {
                list.push(gen_expr(i, ctx)?);
            }
            Ok(format!("({})", list.join(", ")))
        }
        ExprIr::List(items, _) => {
            let mut list = Vec::with_capacity(items.len());
            for i in items {
                list.push(gen_expr(i, ctx)?);
            }
            Ok(format!("[{}]", list.join(", ")))
        }
    }
}

fn gen_color_literal(hex: &str) -> Result<String, String> {
    let digits = hex.strip_prefix('#').unwrap_or(hex);
    let parse_byte = |s: &str| u8::from_str_radix(s, 16).map_err(|_| format!("无效颜色 `{hex}`"));
    match digits.len() {
        3 => {
            let r = parse_byte(&digits[0..1])? * 17;
            let g = parse_byte(&digits[1..2])? * 17;
            let b = parse_byte(&digits[2..3])? * 17;
            Ok(format!("::aureole::Color::rgb({r}, {g}, {b})"))
        }
        4 => {
            let r = parse_byte(&digits[0..1])? * 17;
            let g = parse_byte(&digits[1..2])? * 17;
            let b = parse_byte(&digits[2..3])? * 17;
            let a = f32::from(parse_byte(&digits[3..4])? * 17) / 255.0;
            Ok(format!("::aureole::Color::rgba({r}, {g}, {b}, {a:?}f32)"))
        }
        6 => Ok(format!("::aureole::Color::hex(0x{digits})")),
        8 => {
            let r = parse_byte(&digits[0..2])?;
            let g = parse_byte(&digits[2..4])?;
            let b = parse_byte(&digits[4..6])?;
            let a = f32::from(parse_byte(&digits[6..8])?) / 255.0;
            Ok(format!("::aureole::Color::rgba({r}, {g}, {b}, {a:?}f32)"))
        }
        _ => Err(format!("无效颜色 `{hex}`")),
    }
}

fn gen_dimension(v: f64, u: &str) -> Result<String, String> {
    let vf = v as f32;
    Ok(match u {
        "px" => format!("::aureole::px({vf:?}f32)"),
        "%" => format!("::aureole::pct({vf:?}f32)"),
        "vw" => format!("::aureole::vw({vf:?}f32)"),
        "vh" => format!("::aureole::vh({vf:?}f32)"),
        "em" => format!("::aureole::em({vf:?}f32)"),
        "rem" => format!("::aureole::rem({vf:?}f32)"),
        "fr" => format!("::aureole::fr({vf:?}f32)"),
        "deg" => format!("::aureole::deg({vf:?}f32)"),
        "rad" => format!("::aureole::rad({vf:?}f32)"),
        "turn" => format!("::aureole::deg(({vf:?}f32) * 360.0)"),
        "ms" => format!("::std::time::Duration::from_secs_f64({:?})", v / 1000.0),
        "s" => format!("::std::time::Duration::from_secs_f64({v:?})"),
        other => return Err(format!("不支持的单位 `{other}`")),
    })
}

fn expr_is_static(expr: &ExprIr) -> bool {
    match expr {
        ExprIr::Literal(_, _) => true,
        ExprIr::Ident(name, _) => name == "auto",
        ExprIr::Unary { expr, .. } => expr_is_static(expr),
        ExprIr::Binary { left, right, .. } => expr_is_static(left) && expr_is_static(right),
        ExprIr::Call { callee, args, .. } => {
            matches!(callee.as_ref(), ExprIr::Ident(n, _) if matches!(n.as_str(), "calc" | "rgb" | "rgba"))
                && args.iter().all(expr_is_static)
        }
        ExprIr::Tuple(items, _) | ExprIr::List(items, _) => items.iter().all(expr_is_static),
        _ => false,
    }
}

fn is_bound_ident(name: &str, ctx: &BindingCtx) -> bool {
    match ctx {
        BindingCtx::Struct { fields, locals, .. } => fields.contains(name) || locals.contains(name),
        BindingCtx::Locals { names, locals, .. } => names.contains(name) || locals.contains(name),
    }
}

fn collect_expr_idents(expr: &ExprIr, out: &mut HashSet<String>) {
    match expr {
        ExprIr::Ident(n, _) => {
            out.insert(n.clone());
        }
        ExprIr::Field { base, .. } | ExprIr::Unary { expr: base, .. } => collect_expr_idents(base, out),
        ExprIr::Interp { parts, .. } => {
            for p in parts {
                if let InterpPart::Expr(e) = p {
                    collect_expr_idents(e, out);
                }
            }
        }
        ExprIr::Binary { left, right, .. } => {
            collect_expr_idents(left, out);
            collect_expr_idents(right, out);
        }
        ExprIr::Ternary { cond, then_expr, else_expr, .. } => {
            collect_expr_idents(cond, out);
            collect_expr_idents(then_expr, out);
            collect_expr_idents(else_expr, out);
        }
        ExprIr::Call { callee, args, .. } => {
            collect_expr_idents(callee, out);
            for a in args {
                collect_expr_idents(a, out);
            }
        }
        ExprIr::Tuple(items, _) | ExprIr::List(items, _) => {
            for i in items {
                collect_expr_idents(i, out);
            }
        }
        ExprIr::Literal(_, _) | ExprIr::Token(_, _) => {}
    }
}

fn align_variant(s: &str) -> Option<&'static str> {
    Some(match s {
        "start" => "Start",
        "center" => "Center",
        "end" => "End",
        "stretch" => "Stretch",
        "baseline" => "Baseline",
        _ => return None,
    })
}

fn justify_variant(s: &str) -> Option<&'static str> {
    Some(match s {
        "start" => "Start",
        "center" => "Center",
        "end" => "End",
        "between" | "space_between" => "SpaceBetween",
        "around" | "space_around" => "SpaceAround",
        "evenly" | "space_evenly" => "SpaceEvenly",
        _ => return None,
    })
}

fn direction_variant(s: &str) -> Option<&'static str> {
    Some(match s {
        "row" => "Row",
        "column" => "Column",
        _ => return None,
    })
}

// ---- 编译时查绑定：名字写错、控件的值类型不对时报 `.aur` 的行列 ----

/// `.aur` 里用到的一个外部名字（结构体字段、`#[view_methods]` 方法、`aur!` 传进来的绑定）
pub struct BindingRef {
    /// 名字
    pub name: String,
    /// 在 `.aur` 里的位置
    pub span: markup_syntax::Span,
    /// 直接当控件的值用时：`(控件, 要的信号里的类型)`，如 `("switch", "bool")`
    pub control_value: Option<(&'static str, &'static str)>,
}

/// 控件的值要的信号类型（只列值类型固定的；`select` 这类泛型的交给编译器）
fn control_value_type(tag: &str) -> Option<(&'static str, &'static str)> {
    Some(match tag {
        "text_field" => ("text_field", "String"),
        "text_area" => ("text_area", "String"),
        "checkbox" => ("checkbox", "bool"),
        "switch" => ("switch", "bool"),
        "slider" => ("slider", "f32"),
        "number_field" => ("number_field", "f64"),
        "color_picker" => ("color_picker", "Color"),
        _ => return None,
    })
}

/// 视图里用到的全部外部名字（`for` 引入的局部变量、枚举关键字、`auto`、内置函数不算）
pub fn binding_refs(ir: &ViewIr, ctx: &BindingCtx) -> Vec<BindingRef> {
    let mut out = Vec::new();
    refs_in_node(&ir.root, ctx, &mut out);
    out
}

fn refs_in_node(node: &NodeIr, ctx: &BindingCtx, out: &mut Vec<BindingRef>) {
    match node {
        NodeIr::Element(el) => {
            let value_type = control_value_type(&el.tag);
            for (i, arg) in el.args.iter().enumerate() {
                let control = if i == 0 { value_type } else { None };
                refs_in_expr(arg, ctx, control, out);
            }
            for (_, cond, _) in &el.dynamic_classes {
                refs_in_expr(cond, ctx, None, out);
            }
            for attr in &el.attrs {
                // `align: center` 这类枚举关键字不是绑定
                if let ExprIr::Ident(kw, _) = &attr.value
                    && !is_bound_ident(kw, ctx)
                    && match attr.name.as_str() {
                        "align" | "align_self" | "justify_items" | "justify_self" => align_variant(kw).is_some(),
                        "justify" | "align_content" => justify_variant(kw).is_some(),
                        "direction" => direction_variant(kw).is_some(),
                        _ => false,
                    }
                {
                    continue;
                }
                let control = if matches!(attr.name.as_str(), "value" | "checked") { value_type } else { None };
                refs_in_expr(&attr.value, ctx, control, out);
            }
            for ev in &el.events {
                refs_in_expr(&ev.handler, ctx, None, out);
            }
            for child in &el.children {
                refs_in_node(child, ctx, out);
            }
        }
        NodeIr::If { cond, then_branch, else_branch, .. } => {
            refs_in_expr(cond, ctx, None, out);
            for n in then_branch.iter().chain(else_branch) {
                refs_in_node(n, ctx, out);
            }
        }
        NodeIr::For { item, key, iter, body, .. } => {
            refs_in_expr(iter, ctx, None, out);
            let inner = ctx.with_local(item);
            if let Some(key) = key {
                refs_in_expr(key, &inner, None, out);
            }
            for n in body {
                refs_in_node(n, &inner, out);
            }
        }
    }
}

fn refs_in_expr(expr: &ExprIr, ctx: &BindingCtx, control: Option<(&'static str, &'static str)>, out: &mut Vec<BindingRef>) {
    match expr {
        ExprIr::Ident(name, span) => {
            if name != "auto" && !name.contains("::") && !ctx.is_local(name) {
                out.push(BindingRef { name: name.clone(), span: *span, control_value: control });
            }
        }
        ExprIr::Field { base, .. } | ExprIr::Unary { expr: base, .. } => refs_in_expr(base, ctx, None, out),
        ExprIr::Literal(..) | ExprIr::Token(..) => {}
        ExprIr::Interp { parts, .. } => {
            for part in parts {
                if let InterpPart::Expr(e) = part {
                    refs_in_expr(e, ctx, None, out);
                }
            }
        }
        ExprIr::Binary { left, right, .. } => {
            refs_in_expr(left, ctx, None, out);
            refs_in_expr(right, ctx, None, out);
        }
        ExprIr::Ternary { cond, then_expr, else_expr, .. } => {
            for e in [cond, then_expr, else_expr] {
                refs_in_expr(e, ctx, None, out);
            }
        }
        ExprIr::Call { callee, args, .. } => {
            let builtin = matches!(callee.as_ref(), ExprIr::Ident(n, _) if matches!(n.as_str(), "calc" | "rgb" | "rgba"));
            if !builtin {
                refs_in_expr(callee, ctx, None, out);
            }
            for a in args {
                refs_in_expr(a, ctx, None, out);
            }
        }
        ExprIr::Tuple(items, _) | ExprIr::List(items, _) => {
            for e in items {
                refs_in_expr(e, ctx, None, out);
            }
        }
    }
}
