//! 声明式视图热重载。先编译完整依赖图，再一次性切换。样式变化保留已挂载的节点。

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use aureole_core::host::FrameTimer;

use aureole_core::{Align, Element, StyleSheet, column, text};
use markup_syntax::{NodeIr, ViewIr, format_diagnostics, parse_aur, validate_view_structure};
use reactive::{Signal, batch, effect, signal};
use scene::Color;

use crate::bindings::ViewBindings;
pub(crate) mod live;
use crate::sheet::{ResolverRef, compile_inline_style, compile_sheet_with_resolver};

#[cfg(feature = "devtools")]
pub(crate) mod disk;

/// 把引用文件和相对路径解析为稳定的文件标识和 UTF-8 源码。
pub type SourceResolver = Rc<dyn Fn(&str, &str) -> Option<(String, String)>>;

/// 一次成功更新对挂载树的影响。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reload {
    /// 所有文件均未变化。
    Unchanged,
    /// 仅替换样式表，不重建视图。
    Styles,
    /// 视图结构或组件绑定发生变化。
    View,
}

/// 一次成功热更新的模板差异和实测时间。循环体按一个模板计数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReloadStats {
    /// 本次更新类型。
    pub kind: Reload,
    /// 保持身份的模板节点数。
    pub retained: usize,
    /// 新增或替换的模板节点数。
    pub created: usize,
    /// 不再使用的模板节点数。
    pub removed: usize,
    /// 监视线程收到文件事件到主线程处理的时间。内存更新为零。
    pub watch: Duration,
    /// 编译、校验及生成更新计划的时间。
    pub prepare: Duration,
    /// 从本批文件事件或内存调用到首个完成布局和绘制的帧。
    pub frame: Option<Duration>,
}

type Files = BTreeMap<String, Rc<str>>;

struct Page {
    ir: Arc<ViewIr>,
    body: String,
    sheet: StyleSheet,
    children: HashMap<String, String>,
    aliases: HashMap<String, String>,
}

#[derive(Default)]
struct Graph {
    plan: Rc<live::Plan>,
    timing: Option<(FrameTimer, Duration)>,
    files: Files,
    pages: HashMap<String, Page>,
}

impl Graph {
    fn compile(entry: &str, source: &str, resolver: ResolverRef<'_>) -> Result<Self, String> {
        let files = RefCell::new(Files::from([(entry.to_owned(), Rc::from(source))]));
        let resolve = |parent: &str, path: &str| {
            let (key, source) = resolver(parent, path)?;
            let mut files = files.borrow_mut();
            match files.entry(key.clone()) {
                std::collections::btree_map::Entry::Occupied(old) => Some((key, old.get().to_string())),
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(Rc::from(source.as_str()));
                    Some((key, source))
                }
            }
        };
        let mut graph = Self::default();
        graph.load(entry, source, &resolve, &mut Vec::new())?;
        graph.files = files.into_inner();
        Ok(graph)
    }

    fn load(&mut self, key: &str, source: &str, resolver: ResolverRef<'_>, visiting: &mut Vec<String>) -> Result<(), String> {
        if self.pages.contains_key(key) {
            return Ok(());
        }
        if let Some(pos) = visiting.iter().position(|k| k == key) {
            return Err(format!("检测到循环组件引入：{} -> {key}", visiting[pos..].join(" -> ")));
        }
        visiting.push(key.to_owned());
        let ir = parse_aur(source).map_err(|e| e.format_with(key, source))?;
        let mut vars = markup_syntax::StyleScope::default();
        let mut sheet = StyleSheet::new();
        for usage in &ir.styles {
            let Some((path, text)) = resolver(key, &usage.path) else {
                return Err(
                    markup_syntax::Diagnostic::new(format!("无法读取样式表 `{}`", usage.path), usage.span).format_with(key, source)
                );
            };
            let compiled = compile_sheet_with_resolver(&text, &path, resolver)?;
            vars.extend(compiled.vars);
            sheet = sheet.extend(&compiled.sheet);
        }
        let errors = validate_for_mount(&ir);
        if !errors.is_empty() {
            return Err(format_diagnostics(key, source, &errors));
        }
        for inline in &ir.inline_styles {
            let part = compile_inline_style(inline, key, source, &mut vars, resolver)?;
            sheet = sheet.extend(&part);
        }
        if ir.styles.iter().any(|s| s.scoped) || ir.inline_styles.iter().any(|s| s.scoped) {
            sheet = sheet.scoped();
        }
        let mut children = HashMap::new();
        let mut aliases = HashMap::new();
        for import in &ir.imports {
            if !import.is_aur {
                aliases.insert(import.alias.clone(), import.source.clone());
                continue;
            }
            let Some((path, text)) = resolver(key, &import.source) else {
                return Err(markup_syntax::Diagnostic::new(format!("找不到组件 `{}`", import.source), import.source_span)
                    .format_with(key, source));
            };
            self.load(&path, &text, resolver, visiting)?;
            let errors = markup_syntax::slots::validate_import(&ir, &import.alias, &self.pages[&path].ir);
            if !errors.is_empty() { return Err(format_diagnostics(key, source, &errors)); }
            children.insert(import.alias.clone(), path);
        }
        // 源码范围随上方的样式块变化。只比较根节点原文，避免行列偏移触发重建。
        let span = match &ir.root {
            NodeIr::Element(el) => el.span,
            NodeIr::If { span, .. } | NodeIr::For { span, .. } => *span,
        };
        let body = source[span.start..span.end].to_owned();
        self.pages.insert(key.to_owned(), Page { ir: Arc::new(ir), body, sheet, children, aliases });
        visiting.pop();
        Ok(())
    }

    fn check_bindings(&self, entry: &str, host: &ViewBindings) -> Result<(), String> {
        let page = &self.pages[entry];
        let (names, events) = crate::runtime::collect_component_usage(&page.ir.root);
        // 先报最靠前的那个
        let missing = names.iter().chain(&events).filter(|(name, _)| host.get(name).is_none()).min_by_key(|(_, span)| span.start);
        if let Some((name, span)) = missing {
            return Err(markup_syntax::Diagnostic::new(format!("未绑定 `{name}`，请检查拼写或在 Rust 中声明后重新编译"), *span)
                .format_with(entry, &self.files[entry]));
        }
        self.check_page(entry, host, host)
    }

    fn check_page(&self, key: &str, scope: &ViewBindings, host: &ViewBindings) -> Result<(), String> {
        use crate::bindings::{Binding, Val};
        use markup_syntax::{Diagnostic, ExprIr, schema};
        let page = &self.pages[key];
        let mut error = None;
        page.ir.root.visit_elements(&mut |el| {
            if error.is_some() {
                return;
            }
            let fail = |message: String, span| Diagnostic::new(message, span).format_with(key, &self.files[key]);
            // 更改事件名时也要验证 Rust 参数类型。保留上一版可交互的树，避免挂上永远收不到事件的回调。
            if !schema::is_custom_component(&el.tag) {
                for event in &el.events {
                    let ExprIr::Ident(name, _) = &event.handler else { continue };
                    let Some(binding) = scope.get(name) else { continue };
                    let expected = schema::native_event_type(&event.name);
                    let valid = match &binding {
                        Binding::Event(f) => f.accepts(&event.name),
                        Binding::Action(_) => expected.is_none(),
                        _ => false,
                    };
                    if !valid {
                        let hint = expected.map_or_else(|| "值回调".to_owned(), |ty| format!("参数 &{ty}，忽略事件请写 {name}()"));
                        error = Some(fail(format!("`{}` 与 `{name}` 的类型不匹配，需要{hint}", event.name), event.span));
                        return;
                    }
                }
            }
            if let Some(child) = page.children.get(&el.tag) {
                let mut local = ViewBindings::new();
                for attr in &el.attrs {
                    if let ExprIr::Ident(name, _) = &attr.value
                        && let Some(binding) = scope.get(name)
                    {
                        local = local.bind(&attr.name, binding);
                    }
                }
                for event in &el.events {
                    if let ExprIr::Ident(name, _) = &event.handler && let Some(binding) = scope.get(name) {
                        local = local.bind(&event.name, binding);
                    }
                }
                error = self.check_page(child, &local, host).err();
            } else if schema::is_custom_component(&el.tag) {
                let name = page.aliases.get(&el.tag).unwrap_or(&el.tag);
                let message = match host.factory(name) {
                    None => Some(format!("未登记组件 `{name}`，请重新编译 Rust 或提供视图局部工厂")),
                    Some((Some(count), _)) if *count != el.args.len() => Some(format!("组件 `{name}` 需要 {count} 个参数")),
                    Some((Some(_), _))
                        if el.attrs.iter().any(|a| {
                            !schema::is_element_special_attr(&a.name)
                                && !schema::is_shorthand_prop(&a.name)
                                && schema::prop_spec(&a.name).is_none()
                        }) =>
                    {
                        Some(format!("组件 `{name}` 增加了原生属性，请提供局部工厂后重新编译"))
                    }
                    _ => None,
                };
                error = message.map(|msg| fail(msg, el.span));
            } else {
                let attr = |name: &str| el.attrs.iter().find(|a| a.name == name).map(|a| &a.value);
                let Some(ExprIr::Ident(name, span)) = el.args.first().or_else(|| attr("value")) else { return };
                let binding = scope.get(name);
                let expected = match (el.tag.as_str(), &binding) {
                    ("text_field" | "text_area", Some(Binding::StringSignal(_)))
                    | ("checkbox" | "switch", Some(Binding::BoolSignal(_)))
                    | ("slider", Some(Binding::F32Signal(_)))
                    | ("number_field", Some(Binding::F64Signal(_)))
                    | ("color_picker", Some(Binding::ColorSignal(_))) => return,
                    ("text_field" | "text_area", _) => "String",
                    ("checkbox" | "switch", _) => "bool",
                    ("slider", _) => "f32",
                    ("number_field", _) => "f64",
                    ("color_picker", _) => "Color",
                    ("select" | "segmented" | "radio_group", _) => "",
                    _ => return,
                };
                if !expected.is_empty() && binding.is_some() {
                    error = Some(fail(format!("`{}` 的 `{name}` 需要 Signal<{expected}>", el.tag), *span));
                    return;
                }
                let choice = match binding {
                    Some(Binding::Choice(choice)) => choice,
                    None | Some(Binding::StringSignal(_)) => return,
                    _ => {
                        error = Some(fail(format!("`{name}` 需要字符串、usize 或派生了 ViewData 的枚举信号"), *span));
                        return;
                    }
                };
                let Some(ExprIr::List(items, _)) = el.args.get(1).or_else(|| attr("options")) else { return };
                for item in items {
                    let key = match item {
                        ExprIr::Tuple(parts, _) if parts.len() == 2 => &parts[0],
                        expr => expr,
                    };
                    let value = match key {
                        ExprIr::Ident(v, _) if v.contains("::") => Val::Str(v.clone()),
                        ExprIr::Literal(..) => crate::runtime::eval_expr(key, scope),
                        _ => continue,
                    };
                    if !(choice.accepts)(&value) {
                        error =
                            Some(fail(format!("选项 `{}` 与 `{}` 不匹配", value.to_display_string(), choice.key_type), key.span()));
                        break;
                    }
                }
            }
        });
        error.map_or(Ok(()), Err)
    }

    fn change(&self, next: &Self) -> Reload {
        if self.files == next.files {
            return Reload::Unchanged;
        }
        if self.pages.len() == next.pages.len()
            && self.pages.iter().all(|(key, old)| {
                next.pages
                    .get(key)
                    .is_some_and(|new| old.body == new.body && old.children == new.children && old.aliases == new.aliases)
            })
        {
            Reload::Styles
        } else {
            Reload::View
        }
    }

}

/// 绑定当前组件的词法环境，子组件按需挂载，并始终从已提交的图查找导入关系。
#[derive(Clone)]
pub(crate) struct PageScope {
    graph: Signal<Rc<Graph>>,
    pub(crate) path: Rc<str>,
    pub sheet: Signal<StyleSheet>,
}

impl PageScope {
    fn attach(graph: Signal<Rc<Graph>>, path: Rc<str>) -> Self {
        let sheet = signal(graph.with_untracked(|g| g.pages[&*path].sheet.clone()));
        let key = path.clone();
        effect(move || {
            if let Some(next) = graph.with(|g| g.pages.get(&*key).map(|p| p.sheet.clone())) {
                sheet.set(next);
            }
        });
        Self { graph, path, sheet }
    }

    pub fn alias(&self, tag: &str) -> Option<String> {
        self.graph.with_untracked(|g| g.pages.get(&*self.path)?.aliases.get(tag).cloned())
    }

    pub fn child(&self, tag: &str) -> Option<Self> {
        let path = self.graph.with_untracked(|g| g.pages.get(&*self.path)?.children.get(tag).cloned())?;
        Some(Self::attach(self.graph, path.into()))
    }

    pub fn root(&self) -> (live::Live, Arc<ViewIr>) {
        self.graph.with_untracked(|g| (live::Live::new(self.graph, g.plan.roots[&*self.path]), g.pages[&*self.path].ir.clone()))
    }
}

fn normalize(path: &Path) -> String {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if result.file_name().is_some() => {
                result.pop();
            }
            _ => result.push(part),
        }
    }
    // 相对标识也用于内存里的依赖图，各平台统一用 /。保留盘符、UNC 和扩展路径的原生写法。
    let name = result.to_string_lossy();
    if cfg!(windows) && !result.has_root() && !matches!(result.components().next(), Some(Component::Prefix(_))) {
        name.replace('\\', "/")
    } else {
        name.into_owned()
    }
}

fn relative(parent: &str, path: &str) -> String {
    normalize(&Path::new(parent).parent().unwrap_or(Path::new("")).join(path))
}

/// 可挂载的实时预览。一次更新只有在所有相关文件都通过校验后才会生效。
#[derive(Clone)]
pub struct HotSession {
    entry: Rc<str>,
    sources: Rc<RefCell<Files>>,
    resolver: Option<SourceResolver>,
    graph: Signal<Rc<Graph>>,
    revision: Signal<u64>,
    stats: Signal<Option<ReloadStats>>,
    error: Signal<Option<String>>,
    instances: Rc<RefCell<Vec<std::rc::Weak<ViewBindings>>>>,
    #[cfg(feature = "devtools")]
    watcher: Option<Rc<disk::Watcher>>,
}

impl HotSession {
    /// 在内存中打开一个视图。依赖按文件名提供，顺序无关，支持递归组件和样式导入。
    pub fn new(entry: &str, source: &str, dependencies: &[(&str, &str)]) -> Result<Self, String> {
        let mut files = Files::new();
        for &(path, text) in dependencies {
            let key = normalize(Path::new(path));
            if files.insert(key.clone(), Rc::from(text)).is_some() {
                return Err(format!("重复提供文件 `{key}`"));
            }
        }
        Self::open(entry, source, files, None)
    }

    /// 通过自定义解析器读取依赖。解析器的外部数据改变后调用 [Self::refresh]。
    pub fn with_resolver(entry: &str, source: &str, resolver: SourceResolver) -> Result<Self, String> {
        Self::open(entry, source, Files::new(), Some(resolver))
    }

    fn open(entry: &str, source: &str, mut files: Files, resolver: Option<SourceResolver>) -> Result<Self, String> {
        let entry = normalize(Path::new(entry));
        if files.insert(entry.clone(), Rc::from(source)).is_some() {
            return Err(format!("入口文件 `{entry}` 不能同时作为依赖"));
        }
        let mut graph = compile_sources(&entry, &files, resolver.as_deref())?;
        graph.plan = Rc::new(live::Plan::build(&graph, None));
        Ok(Self {
            entry: Rc::from(entry),
            sources: Rc::new(RefCell::new(files)),
            resolver,
            graph: signal(Rc::new(graph)),
            revision: signal(0),
            stats: signal(None),
            error: signal(None),
            instances: Rc::default(),
            #[cfg(feature = "devtools")]
            watcher: None,
        })
    }

    /// 按文件标识更新入口、组件或任意层级的样式表。失败时保留全部上次成功的源码和界面。
    pub fn reload(&self, path: &str, source: &str) -> Result<Reload, String> {
        let start = FrameTimer::start();
        let key = normalize(Path::new(path));
        // 外部解析器可在同一次保存中改变其他依赖。只有自包含快照才可跳过编译。
        if self.resolver.is_none() && self.error.with_untracked(Option::is_none)
            && self.sources.borrow().get(&key).is_some_and(|old| old.as_ref() == source)
        {
            return Ok(Reload::Unchanged);
        }
        let mut files = self.sources.borrow().clone();
        files.insert(key, Rc::from(source));
        let next = compile_sources(&self.entry, &files, self.resolver.as_deref());
        self.commit(next, Some(files), start, Duration::ZERO)
    }

    /// 重新解析当前入口的全部外部依赖。
    pub fn refresh(&self) -> Result<Reload, String> {
        let start = FrameTimer::start();
        let next = compile_sources(&self.entry, &self.sources.borrow(), self.resolver.as_deref());
        self.commit(next, None, start, Duration::ZERO)
    }

    fn commit(&self, next: Result<Graph, String>, files: Option<Files>, timer: FrameTimer, watch: Duration) -> Result<Reload, String> {
        let mut next = next
            .and_then(|graph| {
                let mut instances = self.instances.borrow_mut();
                instances.retain(|host| host.strong_count() > 0);
                for host in instances.iter().filter_map(std::rc::Weak::upgrade) {
                    graph.check_bindings(&self.entry, &host)?;
                }
                Ok(graph)
            })
            .inspect_err(|error| {
                self.error.set_if_changed(Some(error.clone()));
            })?;
        let old = self.graph.get_untracked();
        let change = old.change(&next);
        if change != Reload::Unchanged {
            // 组件的导入关系由每个调用节点单独跟踪，增删导入不应换掉整个窗口。
            let unchanged_sheets = old.files.iter().filter(|(k, _)| !old.pages.contains_key(*k))
                .eq(next.files.iter().filter(|(k, _)| !next.pages.contains_key(*k)));
            for (key, page) in &mut next.pages {
                if let Some(previous) = old.pages.get(key)
                    && previous.ir.styles == page.ir.styles && previous.ir.inline_styles == page.ir.inline_styles
                    && unchanged_sheets
                {
                    page.sheet = previous.sheet.clone();
                }
            }
            // 视图文本仅改了注释时，源码定位仍需跟随。纯样式表更新复用原计划。
            let spans_stable = next.pages.keys().all(|key| old.files.get(key) == next.files.get(key));
            next.plan = if change == Reload::Styles && spans_stable { old.plan.clone() }
                else { Rc::new(live::Plan::build(&next, Some(old.plan.as_ref()))) };
            next.timing = Some((timer, watch));
        }
        if let Some(files) = files {
            *self.sources.borrow_mut() = files;
        }
        if change == Reload::View {
            for host in self.instances.borrow().iter().filter_map(std::rc::Weak::upgrade) {
                host.prepare_remount();
            }
        }
        batch(|| {
            if change != Reload::Unchanged {
                let (retained, created) = if change == Reload::Styles { (old.plan.len(), 0) }
                    else { (next.plan.reused, next.plan.created) };
                self.stats.set(Some(ReloadStats {
                    kind: change, retained, created, removed: old.plan.len().saturating_sub(retained),
                    watch, prepare: timer.elapsed(), frame: None,
                }));
                self.graph.set(Rc::new(next));
            }
            if change == Reload::View {
                self.revision.update(|n| *n += 1);
            }
            self.error.set_if_changed(None);
        });
        Ok(change)
    }

    /// 最近一次成功修改的统计。失败和内容未变的保存保留上一次数据。
    pub fn stats(&self) -> Option<ReloadStats> { self.stats.get() }

    /// 当前的错误提示，修复后自动清空，响应式。
    pub fn error(&self) -> Option<String> {
        self.error.get()
    }

    /// 上次成功挂载的文件标识，包含入口，按名称排序。
    pub fn files(&self) -> Vec<String> {
        self.graph.with(|g| g.files.keys().cloned().collect())
    }

    /// 视图结构修订号。只更新样式、重复保存或校验失败时保持不变。
    pub fn revision(&self) -> u64 {
        self.revision.get()
    }

    /// 在挂载前检查所有引用的字段、动作、组件和插槽。不会调用应用处理器。
    pub fn validate(&self, bindings: &ViewBindings) -> Result<(), String> {
        self.graph.with_untracked(|g| g.check_bindings(&self.entry, bindings))
    }

    /// 用给定的 Rust 状态挂载。结构变化时复用绑定，样式更新不触碰输入框、滚动和焦点。
    pub fn into_element(self, bindings: ViewBindings) -> Element {
        let bindings = self.attach(bindings);
        self.mount(bindings)
    }

    fn attach(&self, bindings: ViewBindings) -> Rc<ViewBindings> {
        let bindings = Rc::new(bindings.for_preview());
        self.instances.borrow_mut().push(Rc::downgrade(&bindings));
        if let Err(message) = self.validate(&bindings) {
            self.error.set(Some(message));
        }
        bindings
    }

    fn mount(self, bindings: Rc<ViewBindings>) -> Element {
        #[cfg(feature = "devtools")]
        let watcher = self.watcher;
        let Self { entry, graph, error, stats, .. } = self;
        let active = Rc::downgrade(&bindings);
        let target = entry.clone();
        let root_key = reactive::memo(move || graph.with(|g| g.plan.roots[&*target]));
        let root = entry.clone();
        column()
            .align(Align::Stretch)
            .stylesheet(move || {
                #[cfg(feature = "devtools")]
                let _keep_alive = &watcher;
                let current = graph.get();
                if let Some((timer, watch)) = current.timing {
                    let expected = Rc::downgrade(&current);
                    let active = active.clone();
                    timer.on_frame(move |elapsed| {
                        if graph.try_with(|g| expected.ptr_eq(&Rc::downgrade(g))) != Some(true) { return; }
                        if let Some(instance) = active.upgrade() { instance.finish_remount(); }
                        if let Some(mut report) = stats.get_untracked() && report.frame.is_none()
                        {
                            report.frame = Some(watch + elapsed);
                            tracing::info!(?report, "热重载首帧完成");
                            stats.set(Some(report));
                        }
                    });
                }
                current.pages[&*root].sheet.clone()
            })
            .each(
                move || vec![root_key.get()],
                |rev| *rev,
                move |root_id| {
                    let scope = PageScope::attach(graph, entry.clone());
                    let b = (*bindings).clone().with_page(scope);
                    let root = live::Live::new(graph, root_id).render(&b);
                    root.on_mount(move || b.finish_remount())
                },
            )
            .child_when(move || error.with(Option::is_some), move || error_banner(error))
    }
}

fn compile_sources(entry: &str, files: &Files, resolver: Option<ResolverRef<'_>>) -> Result<Graph, String> {
    let get = |parent: &str, path: &str| {
        let key = relative(parent, path);
        if let Some(text) = files.get(&key) {
            return Some((key, text.to_string()));
        }
        let (key, text) = resolver?(parent, path)?;
        let text = files.get(&key).map_or(text, ToString::to_string);
        Some((key, text))
    };
    Graph::compile(entry, &files[entry], &get)
}

/// 切换视图前先用真实属性解析器检查行内声明，包括当前未展开的分支。
fn validate_for_mount(ir: &ViewIr) -> Vec<markup_syntax::Diagnostic> {
    let mut errors = validate_view_structure(ir);
    if errors.is_empty() {
        ir.root.visit_elements(&mut |el| {
            if !el.style.is_empty()
                && let Err(error) = crate::sheet::compile_style_ir(&el.style)
            {
                errors.push(error);
            }
        });
    }
    errors
}

fn error_banner(err_sig: Signal<Option<String>>) -> Element {
    column()
        .name("aureole_markup_error_banner")
        .inset_x(8)
        .inset_top(8)
        .stack_order(i32::MAX)
        .padding_x(12.0)
        .padding_y(10.0)
        .radius(6.0)
        .background(Color::hex(0x2d1215))
        .border(1.0, Color::hex(0xe5534b))
        .gap(4.0)
        .child(text("标记热重载错误（已保留上次可用界面）").font_size(12.0).font_weight(600.0).color(Color::hex(0xff8a80)))
        .child(text(move || err_sig.get().unwrap_or_default()).font_size(12.0).color(Color::hex(0xffd7d5)))
}
