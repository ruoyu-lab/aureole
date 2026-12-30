//! `.aurs` 样式表编译器：将 [`SheetIr`] 编译为 [`StyleSheet`]，
//! 自动支持全部 36 个动态调色板令牌（`$surface` / `$text` / `$accent` 等）、
//! 6 个主题尺寸令牌（`$radius` / `$panel_radius` 等）、常用简写属性与全部核心样式属性。

use markup_syntax::StyleScope;
use markup_syntax::ir::SelectorGroupIr;
use aureole_core::SelectorGroup;
use std::path::{Path, PathBuf};
use markup_syntax::values::{self, CurveKind, CurveSpec, split_value_items};

use animation::{Curve, Spring, Tween};
use aureole_core::property::{self, PropId};
use aureole_core::theme::{self, Metrics, Palette, tone};
use aureole_core::{ChildPosition, Combinator, CompoundSelector, Length, Property, Selector, State, Style, StyleRule, StyleSheet};
use markup_syntax::{
    ChildPositionIr, CombinatorIr, CompoundSelectorIr, DeclIr, MediaCondIr, RuleIr, SelectorIr, SheetIr, StateIr,
    format_diagnostics, parse_aurs, parse_aurs_in, scan_aurs_imports,
    validate_sheet,
};
use scene::Color;

/// 从 `.aurs` 源码解析、校验并编译为 [`StyleSheet`]（不解析跨文件 `@import`）。
pub fn compile_sheet(src: &str, file: &str) -> Result<StyleSheet, String> {
    let ir = parse_aurs(src).map_err(|d| d.format_with(file, src))?;
    if let Some(import) = ir.imports.first() {
        return Err(markup_syntax::Diagnostic::new("样式含有导入，请用 compile_sheet_with_imports 提供文件路径", import.span).format_with(file, src));
    }
    let errs = validate_sheet(&ir);
    if !errs.is_empty() {
        return Err(format_diagnostics(file, src, &errs));
    }
    compile_sheet_ir(&ir, file, src)
}

/// 从磁盘路径与当前源码递归解析 `@import`（含循环引用检测与 `$var` 跨文件传播），
/// 返回合并后的 [`StyleSheet`] 以及全部被间接引入的 `.aurs` 文件路径（供热重载监视）。
pub fn compile_sheet_with_imports(src: &str, file_path: &Path) -> Result<(StyleSheet, Vec<PathBuf>), String> {
    let key = std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_owned());
    let resolve = |parent: &str, name: &str| {
        let path = Path::new(parent).parent()?.join(name);
        let key = std::fs::canonicalize(&path).ok()?;
        Some((key.display().to_string(), std::fs::read_to_string(path).ok()?))
    };
    let compiled = compile_sheet_with_resolver(src, &key.display().to_string(), &resolve)?;
    Ok((compiled.sheet, compiled.deps.into_iter().map(PathBuf::from).collect()))
}

/// 跨文件源解析器借用类型别名。
pub(crate) type ResolverRef<'a> = &'a dyn Fn(&str, &str) -> Option<(String, String)>;
/// 带变量与依赖列表的样式编译产出。
pub(crate) struct CompiledSheetWithDeps {
    pub sheet: StyleSheet,
    pub vars: StyleScope,
    pub deps: Vec<String>,
}

/// 使用自定义源解析器编译 `.aurs`（支持纯内存多文件热预览与 `@import` 链），返回样式表、变量表与已解析的依赖键。
pub(crate) fn compile_sheet_with_resolver(
    src: &str,
    file_key: &str,
    resolve: ResolverRef<'_>,
) -> Result<CompiledSheetWithDeps, String> {
    let mut visiting = Vec::new();
    let mut deps = Vec::new();
    let (sheet, vars) = compile_sheet_resolved_inner(src, file_key, resolve, &mut visiting, &mut deps)?;
    Ok(CompiledSheetWithDeps { sheet, vars, deps })
}

fn compile_sheet_resolved_inner(
    src: &str,
    file_key: &str,
    resolve: ResolverRef<'_>,
    visiting: &mut Vec<String>,
    deps: &mut Vec<String>,
) -> Result<(StyleSheet, StyleScope), String> {
    if let Some(pos) = visiting.iter().position(|k| k == file_key) {
        let chain: Vec<&str> = visiting[pos..]
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(file_key))
            .collect();
        return Err(format!("检测到循环 `@import`：{}", chain.join(" -> ")));
    }
    visiting.push(file_key.to_owned());

    let imports = scan_aurs_imports(src).map_err(|d| d.format_with(file_key, src))?;
    let mut inherited_vars = StyleScope::default();
    let mut merged = StyleSheet::new();
    for imp in imports {
        let Some((child_key, child_src)) = resolve(file_key, &imp.path) else {
            visiting.pop();
            return Err(format!("无法读取 `@import` 样式表 `{}`（自 `{file_key}`）", imp.path));
        };
        if !deps.contains(&child_key) {
            deps.push(child_key.clone());
        }
        let (child_sheet, child_vars) =
            compile_sheet_resolved_inner(&child_src, &child_key, resolve, visiting, deps)?;
        inherited_vars.extend(child_vars);
        merged = merged.extend(&child_sheet);
    }

    let ir = parse_aurs_in(src, &inherited_vars).map_err(|d| d.format_with(file_key, src))?;
    let errs = validate_sheet(&ir);
    if !errs.is_empty() {
        visiting.pop();
        return Err(format_diagnostics(file_key, src, &errs));
    }
    let own_sheet = compile_sheet_ir(&ir, file_key, src)?;
    visiting.pop();
    Ok((merged.extend(&own_sheet), ir.scope))
}

/// 编译 `.aur` 文件内联样式块（自动继承外部 `.aurs` 与前置内联样式的 `$var`，支持内部 `@import` 与 `scoped`，
/// 并将全部解析/校验错误位置精准映射回原 `.aur` 行列号）。
pub(crate) fn compile_inline_style(
    inline: &markup_syntax::InlineStyle,
    aur_file: &str,
    aur_src: &str,
    inherited_vars: &mut StyleScope,
    resolve: ResolverRef<'_>,
) -> Result<StyleSheet, String> {
    let delta = inline.content_span.start;
    let imports = scan_aurs_imports(&inline.source)
        .map_err(|d| d.shift(delta).format_with(aur_file, aur_src))?;
    let mut merged = StyleSheet::new();
    for imp in imports {
        let Some((child_key, child_src)) = resolve(aur_file, &imp.path) else {
            let err = markup_syntax::Diagnostic::new(format!("无法读取内联样式 `@import` 文件 `{}`", imp.path), imp.span);
            return Err(err.shift(delta).format_with(aur_file, aur_src));
        };
        let compiled = compile_sheet_with_resolver(&child_src, &child_key, resolve)?;
        inherited_vars.extend(compiled.vars);
        merged = merged.extend(&compiled.sheet);
    }

    let ir = parse_aurs_in(&inline.source, inherited_vars)
        .map_err(|d| d.shift(delta).format_with(aur_file, aur_src))?;
    let errs: Vec<_> = validate_sheet(&ir).into_iter().map(|d| d.shift(delta)).collect();
    if !errs.is_empty() {
        return Err(format_diagnostics(aur_file, aur_src, &errs));
    }
    let mut ir = ir;
    *inherited_vars = std::mem::take(&mut ir.scope);
    for rule in &mut ir.rules {
        for decl in &mut rule.decls {
            decl.span = decl.span.offset(delta);
        }
    }
    let own = compile_sheet_ir(&ir, aur_file, aur_src)?;
    let mut sheet = merged.extend(&own);
    if inline.scoped {
        sheet = sheet.scoped();
    }
    Ok(sheet)
}

/// 将已解析校验过的 [`SheetIr`] 编译为 [`StyleSheet`]。
pub fn compile_sheet_ir(ir: &SheetIr, file: &str, src: &str) -> Result<StyleSheet, String> {
    let mut rules = Vec::with_capacity(ir.rules.iter().map(|rule| rule.selectors.len()).sum());
    #[cfg(feature = "devtools")]
    let doc = crate::origin::Document::new(file, src);
    for rule in &ir.rules {
        compile_rule(rule, file, src, &mut rules, #[cfg(feature = "devtools")] &doc)?;
    }
    Ok(StyleSheet::from_rules(rules))
}

/// 按令牌名查找动态调色板取色函数（响应浅深色与外观切换）。
pub fn palette_picker(name: &str) -> Option<fn(&Palette) -> Color> {
    Some(match name {
        "background" => |p| p.background,
        "surface" => |p| p.surface,
        "text" => |p| p.text,
        "muted" => |p| p.muted,
        "placeholder" => |p| p.placeholder,
        "border" => |p| p.border,
        "border_hover" => |p| p.border_hover,
        "line" => |p| p.line,
        "indicator" => |p| p.indicator,
        "fill" => |p| p.fill,
        "fill_pressed" => |p| p.fill_pressed,
        "track" => |p| p.track,
        "track_hover" => |p| p.track_hover,
        "track_pressed" => |p| p.track_pressed,
        "accent" => |p| p.accent,
        "accent_hover" => |p| p.accent_hover,
        "accent_pressed" => |p| p.accent_pressed,
        "on_accent" => |p| p.on_accent,
        "accent_text" => |p| p.accent_text,
        "accent_soft" => |p| p.accent_soft,
        "accent_soft_pressed" => |p| p.accent_soft_pressed,
        "danger" => |p| p.danger,
        "danger_hover" => |p| p.danger_hover,
        "danger_pressed" => |p| p.danger_pressed,
        "on_danger" => |p| p.on_danger,
        "danger_soft" => |p| p.danger_soft,
        "success" => |p| p.success,
        "success_soft" => |p| p.success_soft,
        "warning" => |p| p.warning,
        "warning_soft" => |p| p.warning_soft,
        "selection" => |p| p.selection,
        "selection_inactive" => |p| p.selection_inactive,
        "code" => |p| p.code,
        "scrollbar" => |p| p.scrollbar,
        "tooltip" => |p| p.tooltip,
        "on_tooltip" => |p| p.on_tooltip,
        _ => return None,
    })
}

/// 按令牌名查找动态主题尺寸函数（响应外观尺寸切换）。
pub fn metric_picker(name: &str) -> Option<fn(&Metrics) -> f32> {
    Some(match name {
        "control_height" => |m| m.control_height,
        "radius" => |m| m.radius,
        "panel_radius" => |m| m.panel_radius,
        "font_size" => |m| m.font_size,
        "small_font_size" => |m| m.small_font_size,
        "disabled_opacity" => |m| m.disabled_opacity,
        _ => return None,
    })
}

/// 按源顺序编译样式声明。行内 style、样式规则和语言服务共用同一套值校验。
pub fn compile_style_ir(decls: &[DeclIr]) -> Result<Style, markup_syntax::Diagnostic> {
    decls.iter().try_fold(Style::new(), |style, decl| {
        apply_decl(style, decl).map_err(|msg| markup_syntax::Diagnostic::new(msg, decl.span))
    })
}

fn compile_rule(rule: &RuleIr, file: &str, src: &str, out: &mut Vec<StyleRule>, #[cfg(feature = "devtools")] doc: &crate::origin::Document<'_>) -> Result<(), String> {
    let style = compile_style_ir(&rule.decls).map_err(|err| err.format_with(file, src))?;
    #[cfg(feature = "devtools")]
    let style = {
        let sources = doc.declarations(&rule.decls);
        style.with_source_map(move || sources.clone())
    };
    for sel in &rule.selectors {
        let mut built = StyleRule::new(convert_selector(sel), style.clone());
        for (index, segment) in std::iter::once(&sel.head).chain(sel.rest.iter().map(|(_, s)| s)).enumerate() {
            for group in &segment.groups { built = built.filter_at(index, convert_group(group)); }
        }
        if !rule.media.is_empty() {
            let conds = rule.media.clone();
            built = built.when(move || matches_media(&conds, None));
        }
        for query in &rule.containers {
            let conds = query.conditions.clone();
            built = built.in_container(query.name.as_str(), move |rect| matches_media(&conds, Some(rect)));
        }
        out.push(built);
    }
    Ok(())
}

/// 静态展开与热重载共用判定逻辑，在样式作用域中只订阅用到的窗口指标。
pub fn matches_media(conds: &[MediaCondIr], rect: Option<aureole_core::Rect>) -> bool {
    use aureole_core::{HeightClass, SizeClass, WindowShape, window_scale_factor};
    use MediaCondIr::*;
    let size = || rect.map_or_else(aureole_core::window_size, |r| [r.width, r.height]);
    let width = || rect.map_or_else(aureole_core::window_size_class, |r| SizeClass::from_width(r.width));
    let height = || rect.map_or_else(aureole_core::window_height_class, |r| HeightClass::from_height(r.height));
    let shape = || rect.map_or_else(aureole_core::window_shape, |r| WindowShape::from_size([r.width, r.height]));
    conds.iter().all(|c| match *c {
        MinWidth(w) => size()[0] >= w,
        MaxWidth(w) => size()[0] <= w,
        MinHeight(h) => size()[1] >= h,
        MaxHeight(h) => size()[1] <= h,
        Compact => width() == SizeClass::Compact,
        Regular => width() == SizeClass::Regular,
        Wide => width() == SizeClass::Wide,
        Short => height() == HeightClass::Short,
        MediumHeight => height() == HeightClass::Medium,
        Tall => height() == HeightClass::Tall,
        Portrait => shape() == WindowShape::Portrait,
        Landscape => shape() == WindowShape::Landscape,
        Square => shape() == WindowShape::Square,
        MinScale(k) => window_scale_factor() >= k,
        MaxScale(k) => window_scale_factor() <= k,
        MinAspectRatio(k) | MaxAspectRatio(k) => {
            let [w, h] = size();
            h > 0.0 && if matches!(c, MinAspectRatio(_)) { w / h >= k } else { w / h <= k }
        }
        Dark => aureole_core::appearance().is_dark(),
        Light => !aureole_core::appearance().is_dark(),
        ReducedMotion => aureole_core::is_motion_reduced(),
    })
}

fn convert_selector(sel: &SelectorIr) -> Selector {
    let mut out = Selector::simple(convert_compound(&sel.head));
    for (comb, next) in &sel.rest {
        let c = match comb {
            CombinatorIr::Descendant => Combinator::Descendant,
            CombinatorIr::Child => Combinator::Child,
            CombinatorIr::NextSibling => Combinator::NextSibling,
            CombinatorIr::FollowingSibling => Combinator::FollowingSibling,
        };
        out = out.then(c, convert_compound(next));
    }
    out
}

fn convert_group(group: &SelectorGroupIr) -> SelectorGroup {
    let choices = group.branches().iter().map(|branch| {
        let base = SelectorGroup::Compound(convert_compound(branch));
        if branch.groups.is_empty() { return base; }
        SelectorGroup::All(std::iter::once(base).chain(branch.groups.iter().map(convert_group)).collect())
    }).collect();
    match group {
        SelectorGroupIr::Is(_) => SelectorGroup::Is(choices),
        SelectorGroupIr::Where(_) => SelectorGroup::Where(choices),
        SelectorGroupIr::Not(_) => SelectorGroup::Not(choices),
    }
}

fn convert_compound(c: &CompoundSelectorIr) -> CompoundSelector {
    if let Some(class) = c.single_class() {
        return CompoundSelector::class(class);
    }
    let mut out = match &c.tag {
        Some(tag) => CompoundSelector::tag(tag.as_str()),
        None => CompoundSelector::any(),
    };
    if let Some(part) = &c.part {
        out = out.with_part(part.as_str());
    }
    for cls in &c.classes {
        out = out.with_class(cls.as_str());
    }
    for &position in &c.positions {
        out = out.with_position(match position {
            ChildPositionIr::First => ChildPosition::First,
            ChildPositionIr::Last => ChildPosition::Last,
            ChildPositionIr::Only => ChildPosition::Only,
            ChildPositionIr::Nth { step, offset } => ChildPosition::Nth { step, offset },
            ChildPositionIr::NthLast { step, offset } => ChildPosition::NthLast { step, offset },
        });
    }
    let state = |st| match st {
            StateIr::Hovered => State::Hovered,
            StateIr::Focused => State::Focused,
            StateIr::Pressed => State::Pressed,
            StateIr::Selected => State::Selected,
            StateIr::Checked => State::Checked,
            StateIr::Open => State::Open,
            StateIr::Disabled => State::Disabled,
    };
    for &s in &c.states { out = out.with_state(state(s)); }
    out
}

fn apply_decl(mut style: Style, decl: &DeclIr) -> Result<Style, String> {
    let prop = decl.prop.as_str();
    let val = decl.value.trim();
    if let Some(spec) = &decl.animation {
        let mut anim = aureole_core::Animation::default();
        let curve = compile_curve(spec.curve);
        for track in spec.tracks.iter() {
            let id = PropId::from_name(&track.property).ok_or_else(|| format!("未知动画属性 {}", track.property))?;
            let keys = track.keys.iter().map(|(at, value)| (*at, value.as_str()));
            anim = animation_track(anim, id, keys, spec.duration, curve)?;
        }
        let anim = match spec.iterations {
            Some(n) => anim.times(n),
            None => anim.forever(),
        };
        return Ok(style.animation(anim.delay(spec.delay).alternate(spec.alternate)));
    }
    if prop == "transition" {
        return apply_transitions(style, val);
    }
    let fields = values::expand_text(prop, val)?;
    if fields.is_empty() {
        return apply_scalar(style, prop, val);
    }
    for (name, part) in fields {
        style = apply_scalar(style, name, part)?;
    }
    Ok(style)
}

fn apply_scalar(style: Style, prop: &str, val: &str) -> Result<Style, String> {
    let Some(id) = PropId::from_name(prop) else {
        return Err(format!("未知样式属性 `{prop}`"));
    };
    if !id.metadata().styleable {
        return Err(format!("属性 `{prop}` 不能写在 `.aurs` 样式表中"));
    }

    // 3. 动态主题令牌 `$token`
    if let Some(tok) = val.strip_prefix('$')
        && tok.chars().all(markup_syntax::lexer::is_ident_continue)
    {
        return apply_token(style, id, prop, tok);
    }

    if let Some(template) = crate::template::Template::prepare(id, val)? {
        return Ok(template.apply(style));
    }

    // 4. 针对 `f32` 类属性友好支持 `16px` 后缀与常见字重名
    let normalized = values::scalar(prop, val);
    style
        .set_parsed(id, normalized)
        .map_err(|e| format!("属性 `{prop}` 无法解析值 `{val}`：{e}"))
}

fn apply_token(style: Style, id: PropId, prop: &str, tok: &str) -> Result<Style, String> {
    if let Some(pick) = palette_picker(tok) {
        return match prop {
            "background" => Ok(style.set(property::BACKGROUND, tone(pick))),
            "color" => Ok(style.set(property::COLOR, tone(pick))),
            "border_color" => Ok(style.set(property::BORDER_COLOR, tone(pick))),
            "tint" => Ok(style.set(property::TINT, tone(pick))),
            "selection_color" => Ok(style.set(property::SELECTION_COLOR, tone(pick))),
            _ => Err(format!("颜色令牌 `${tok}` 不能用于非颜色属性 `{prop}`")),
        };
    }
    if let Some(pick) = metric_picker(tok) {
        if let Some(key) = id.key::<f32>() {
            return Ok(style.set(key, move || pick(&theme::theme().current_metrics())));
        }
        if let Some(key) = id.key::<Length>() {
            return Ok(style.set(key, move || Length::Px(pick(&theme::theme().current_metrics()))));
        }
        return Err(format!("尺寸令牌 `${tok}` 不能用于属性 `{prop}`"));
    }
    Err(format!("未知的主题令牌 `${tok}`"))
}

fn apply_transitions(mut style: Style, val: &str) -> Result<Style, String> {
    for seg in values::motion_segments(val) {
        let parts = split_value_items(seg);
        let Some(&prop_name) = parts.first() else { continue };
        let Some(prop_id) = PropId::from_name(prop_name) else {
            return Err(format!("`transition` 中的属性 `{prop_name}` 不存在"));
        };
        let Some(prop) = Property::from_id(prop_id) else {
            return Err(format!("属性 `{prop_name}` 不支持过渡动画"));
        };
        let curve = parse_curve(&parts[1..])?;
        style = style.transition(prop, curve);
    }
    Ok(style)
}

pub(crate) fn parse_curve(parts: &[&str]) -> Result<Curve, String> {
    values::curve(parts).map(compile_curve)
}

pub(crate) fn compile_curve(spec: CurveSpec) -> Curve {
    let delay = spec.delay;
    match spec.kind {
        CurveKind::CubicBezier(d, [x, y, u, v]) => Tween::new(d).easing(animation::Easing::CubicBezier(x, y, u, v)).delay(delay).into(),
        CurveKind::Linear(d) => Tween::new(d).linear().delay(delay).into(),
        CurveKind::EaseIn(d) => Tween::new(d).ease_in().delay(delay).into(),
        CurveKind::EaseOut(d) => Tween::new(d).ease_out().delay(delay).into(),
        CurveKind::EaseInOut(d) => Tween::new(d).ease_in_out().delay(delay).into(),
        CurveKind::Smooth => Spring::smooth().delay(delay).into(),
        CurveKind::Snappy => Spring::snappy().delay(delay).into(),
        CurveKind::Bouncy => Spring::bouncy().delay(delay).into(),
        CurveKind::Spring(d, damping) => Spring::new(d, damping).delay(delay).into(),
    }
}

/// 关键帧和退场的值均已在语法层按属性类型核对，再由核心解析颜色与角度。
pub(crate) fn frame_value(id: PropId, raw: &str) -> Result<aureole_core::PropertyValue, String> {
    use aureole_core::property::AnimationKind;
    use aureole_core::{Angle, PropertyValue};
    let invalid = || format!("动画属性 {id:?} 不接受 {raw:?}");
    match id.metadata().animation.map(|a| a.kind) {
        Some(AnimationKind::Fill) => PropId::TINT.metadata().parse(raw).ok()
            .and_then(|v| v.get::<Color>().copied()).map(PropertyValue::Color).ok_or_else(invalid),
        Some(AnimationKind::Number) if matches!(id, PropId::ROTATION | PropId::ROTATION_X | PropId::ROTATION_Y) => {
            id.metadata().parse(raw).ok().and_then(|v| v.get::<Angle>().copied()).map(PropertyValue::from).ok_or_else(invalid)
        }
        Some(AnimationKind::Number) => raw.strip_suffix("px").unwrap_or(raw).parse::<f32>().ok()
            .filter(|v| v.is_finite()).map(PropertyValue::Float).ok_or_else(invalid),
        _ => Err(invalid()),
    }
}

/// 供静态展开和动态样式共用的单条轨道构造器。
pub fn animation_track<'a>(
    anim: aureole_core::Animation,
    id: PropId,
    keys: impl IntoIterator<Item = (f32, &'a str)>,
    duration: std::time::Duration,
    curve: Curve,
) -> Result<aureole_core::Animation, String> {
    let prop = Property::from_id(id).ok_or_else(|| format!("不可动画的属性 {id:?}"))?;
    let mut keys = keys.into_iter();
    let (_, first) = keys.next().ok_or("关键帧缺少首帧")?;
    let mut frames = aureole_core::Keyframes::new(frame_value(id, first)?);
    for (at, value) in keys {
        let time = if at == 1.0 { duration } else { duration.mul_f64(at.into()) };
        frames = frames.at(time, frame_value(id, value)?);
        frames = match curve {
            Curve::Tween(t) => frames.easing(t.easing),
            Curve::Spring(s) => frames.spring(s),
            _ => return Err("不支持的关键帧曲线".into()),
        };
    }
    Ok(anim.track(prop, frames))
}
