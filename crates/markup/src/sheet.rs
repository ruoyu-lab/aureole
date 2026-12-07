//! `.aurs` 样式表编译器：将 [`SheetIr`] 编译为 [`StyleSheet`]，
//! 自动支持全部 36 个动态调色板令牌（`$surface` / `$text` / `$accent` 等）、
//! 6 个主题尺寸令牌（`$radius` / `$panel_radius` 等）、常用简写属性与全部 96 条核心样式属性。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use animation::{Curve, Spring, Tween};
use aureole_core::property::{self, PropId};
use aureole_core::theme::{self, Metrics, Palette, tone};
use aureole_core::{Combinator, CompoundSelector, Length, Property, Selector, State, Style, StyleRule, StyleSheet};
use markup_syntax::{
    CombinatorIr, CompoundSelectorIr, DeclIr, MediaCondIr, RuleIr, SelectorIr, SheetIr, StateIr,
    format_diagnostics, parse_aurs, parse_aurs_with_vars, scan_aurs_imports, schema,
    validate_sheet,
};
use scene::Color;

/// 从 `.aurs` 源码解析、校验并编译为 [`StyleSheet`]（不解析跨文件 `@import`）。
pub fn compile_sheet(src: &str, file: &str) -> Result<StyleSheet, String> {
    let ir = parse_aurs(src).map_err(|d| d.format_with(file, src))?;
    let errs = validate_sheet(&ir);
    if !errs.is_empty() {
        return Err(format_diagnostics(file, src, &errs));
    }
    compile_sheet_ir(&ir, file, src)
}

/// 从磁盘路径与当前源码递归解析 `@import`（含循环引用检测与 `$var` 跨文件传播），
/// 返回合并后的 [`StyleSheet`] 以及全部被间接引入的 `.aurs` 文件路径（供热重载监视）。
pub fn compile_sheet_with_imports(src: &str, file_path: &Path) -> Result<(StyleSheet, Vec<PathBuf>), String> {
    let mut visiting = Vec::new();
    let mut deps = Vec::new();
    let (sheet, _vars) = compile_sheet_recursive(Some(src), file_path, &mut visiting, &mut deps)?;
    Ok((sheet, deps))
}

/// 样式变量表（`$var` 名 -> 原始值文本）。
pub(crate) type VarMap = HashMap<String, String>;
/// 跨文件源解析器借用类型别名。
pub(crate) type ResolverRef<'a> = &'a dyn Fn(&str, &str) -> Option<(String, String)>;
/// 带变量与依赖列表的样式编译产出。
pub(crate) struct CompiledSheetWithDeps<P> {
    pub sheet: StyleSheet,
    pub vars: VarMap,
    pub deps: Vec<P>,
}

/// 同 [`compile_sheet_with_imports`]，额外返回全部声明与继承的 `$var` 样式变量表（供同文件内联 `<style>` 继承）。
pub(crate) fn compile_sheet_with_imports_and_vars(
    src: &str,
    file_path: &Path,
) -> Result<CompiledSheetWithDeps<PathBuf>, String> {
    let mut visiting = Vec::new();
    let mut deps = Vec::new();
    let (sheet, vars) = compile_sheet_recursive(Some(src), file_path, &mut visiting, &mut deps)?;
    Ok(CompiledSheetWithDeps { sheet, vars, deps })
}

/// 使用自定义源解析器编译 `.aurs`（支持纯内存多文件热预览与 `@import` 链），返回样式表、变量表与已解析的依赖键。
pub(crate) fn compile_sheet_with_resolver(
    src: &str,
    file_key: &str,
    resolver: Option<ResolverRef<'_>>,
) -> Result<CompiledSheetWithDeps<String>, String> {
    let mut visiting = Vec::new();
    let mut deps = Vec::new();
    let (sheet, vars) = compile_sheet_resolved_inner(src, file_key, resolver, &mut visiting, &mut deps)?;
    Ok(CompiledSheetWithDeps { sheet, vars, deps })
}

fn compile_sheet_resolved_inner(
    src: &str,
    file_key: &str,
    resolver: Option<ResolverRef<'_>>,
    visiting: &mut Vec<String>,
    deps: &mut Vec<String>,
) -> Result<(StyleSheet, VarMap), String> {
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
    let mut inherited_vars: HashMap<String, String> = HashMap::new();
    let mut merged = StyleSheet::new();
    if !imports.is_empty()
        && let Some(resolve) = resolver
    {
        for imp in imports {
            let Some((child_key, child_src)) = resolve(file_key, &imp.path) else {
                visiting.pop();
                return Err(format!("无法读取 `@import` 样式表 `{}`（自 `{file_key}`）", imp.path));
            };
            if !deps.contains(&child_key) {
                deps.push(child_key.clone());
            }
            let (child_sheet, child_vars) =
                compile_sheet_resolved_inner(&child_src, &child_key, resolver, visiting, deps)?;
            inherited_vars.extend(child_vars);
            merged = merged.extend(&child_sheet);
        }
    }

    let ir = parse_aurs_with_vars(src, &inherited_vars).map_err(|d| d.format_with(file_key, src))?;
    let errs = validate_sheet(&ir);
    if !errs.is_empty() {
        visiting.pop();
        return Err(format_diagnostics(file_key, src, &errs));
    }
    for v in &ir.vars {
        inherited_vars.insert(v.name.clone(), v.value.clone());
    }
    let own_sheet = compile_sheet_ir(&ir, file_key, src)?;
    visiting.pop();
    Ok((merged.extend(&own_sheet), inherited_vars))
}

/// 编译 `.aur` 文件内联样式块（自动继承外部 `.aurs` 与前置内联样式的 `$var`，支持内部 `@import` 与 `scoped`，
/// 并将全部解析/校验错误位置精准映射回原 `.aur` 行列号）。
pub(crate) fn compile_inline_style(
    inline: &markup_syntax::InlineStyle,
    aur_file: &str,
    aur_src: &str,
    inherited_vars: &mut VarMap,
    resolver: Option<ResolverRef<'_>>,
) -> Result<(StyleSheet, Vec<String>), String> {
    let delta = inline.content_span.start;
    let imports = scan_aurs_imports(&inline.source)
        .map_err(|d| d.shift(delta).format_with(aur_file, aur_src))?;
    let mut merged = StyleSheet::new();
    let mut deps = Vec::new();
    if !imports.is_empty()
        && let Some(resolve) = resolver
    {
        for imp in imports {
            let Some((child_key, child_src)) = resolve(aur_file, &imp.path) else {
                return Err(format!("无法读取内联样式 `@import` 文件 `{}`（自 `{aur_file}`）", imp.path));
            };
            if !deps.contains(&child_key) {
                deps.push(child_key.clone());
            }
            let compiled = compile_sheet_with_resolver(&child_src, &child_key, resolver)?;
            for d in compiled.deps {
                if !deps.contains(&d) {
                    deps.push(d);
                }
            }
            inherited_vars.extend(compiled.vars);
            merged = merged.extend(&compiled.sheet);
        }
    }

    let ir = parse_aurs_with_vars(&inline.source, inherited_vars)
        .map_err(|d| d.shift(delta).format_with(aur_file, aur_src))?;
    let errs: Vec<_> = validate_sheet(&ir).into_iter().map(|d| d.shift(delta)).collect();
    if !errs.is_empty() {
        return Err(format_diagnostics(aur_file, aur_src, &errs));
    }
    for v in &ir.vars {
        inherited_vars.insert(v.name.clone(), v.value.clone());
    }
    let own = compile_sheet_ir(&ir, aur_file, &inline.source)?;
    let mut sheet = merged.extend(&own);
    if inline.scoped {
        sheet = sheet.scoped();
    }
    Ok((sheet, deps))
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn compile_sheet_recursive(
    override_src: Option<&str>,
    file_path: &Path,
    visiting: &mut Vec<PathBuf>,
    deps: &mut Vec<PathBuf>,
) -> Result<(StyleSheet, HashMap<String, String>), String> {
    let key = canonical_or_raw(file_path);
    if let Some(pos) = visiting.iter().position(|p| p == &key) {
        let chain: Vec<String> = visiting[pos..]
            .iter()
            .chain(std::iter::once(&key))
            .map(|p| p.display().to_string())
            .collect();
        return Err(format!("检测到循环 `@import`：{}", chain.join(" -> ")));
    }
    visiting.push(key);

    let owned_src;
    let src = match override_src {
        Some(s) => s,
        None => {
            owned_src = std::fs::read_to_string(file_path)
                .map_err(|e| format!("无法读取 `@import` 样式表 `{}`：{e}", file_path.display()))?;
            &owned_src
        }
    };
    let label = file_path.display().to_string();
    let imports = scan_aurs_imports(src).map_err(|d| d.format_with(&label, src))?;

    let mut inherited_vars: HashMap<String, String> = HashMap::new();
    let mut merged = StyleSheet::new();
    let base_dir = file_path.parent().unwrap_or_else(|| Path::new("."));
    for imp in imports {
        let child_path = base_dir.join(&imp.path);
        if !deps.contains(&child_path) {
            deps.push(child_path.clone());
        }
        let (child_sheet, child_vars) = compile_sheet_recursive(None, &child_path, visiting, deps)?;
        inherited_vars.extend(child_vars);
        merged = merged.extend(&child_sheet);
    }

    let ir = parse_aurs_with_vars(src, &inherited_vars).map_err(|d| d.format_with(&label, src))?;
    let errs = validate_sheet(&ir);
    if !errs.is_empty() {
        visiting.pop();
        return Err(format_diagnostics(&label, src, &errs));
    }
    for v in &ir.vars {
        inherited_vars.insert(v.name.clone(), v.value.clone());
    }
    let own_sheet = compile_sheet_ir(&ir, &label, src)?;
    visiting.pop();
    Ok((merged.extend(&own_sheet), inherited_vars))
}

/// 将已解析校验过的 [`SheetIr`] 编译为 [`StyleSheet`]。
pub fn compile_sheet_ir(ir: &SheetIr, file: &str, src: &str) -> Result<StyleSheet, String> {
    let mut rules = Vec::new();
    for rule in &ir.rules {
        compile_rule(rule, file, src, &mut rules)?;
    }
    Ok(StyleSheet::from_rules(rules))
}

/// 按顺序合并多份样式表（后引入的规则同特异性时优先）。
pub fn merge_sheets(sheets: &[StyleSheet]) -> StyleSheet {
    sheets.iter().fold(StyleSheet::new(), |acc, s| acc.extend(s))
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

fn compile_rule(rule: &RuleIr, file: &str, src: &str, out: &mut Vec<StyleRule>) -> Result<(), String> {
    let mut style = Style::new();
    for decl in &rule.decls {
        style = apply_decl(style, decl).map_err(|msg| {
            markup_syntax::Diagnostic::new(msg, decl.span).format_with(file, src)
        })?;
    }
    for sel in &rule.selectors {
        let mut built = StyleRule::new(convert_selector(sel), style.clone());
        if !rule.media.is_empty() {
            let conds = rule.media.clone();
            built = built.when(move || eval_media_conds(&conds));
        }
        out.push(built);
    }
    Ok(())
}

fn eval_media_conds(conds: &[MediaCondIr]) -> bool {
    conds.iter().all(|c| match *c {
        MediaCondIr::MinWidth(w) => aureole_core::window_size()[0] >= w,
        MediaCondIr::MaxWidth(w) => aureole_core::window_size()[0] <= w,
        MediaCondIr::MinHeight(h) => aureole_core::window_size()[1] >= h,
        MediaCondIr::MaxHeight(h) => aureole_core::window_size()[1] <= h,
        MediaCondIr::Compact => aureole_core::window_size_class() == aureole_core::SizeClass::Compact,
        MediaCondIr::Regular => aureole_core::window_size_class() == aureole_core::SizeClass::Regular,
        MediaCondIr::Wide => aureole_core::window_size_class() == aureole_core::SizeClass::Wide,
        MediaCondIr::Dark => aureole_core::appearance().is_dark(),
        MediaCondIr::Light => !aureole_core::appearance().is_dark(),
        MediaCondIr::ReducedMotion => aureole_core::is_motion_reduced(),
    })
}

fn convert_selector(sel: &SelectorIr) -> Selector {
    let mut out = Selector::simple(convert_compound(&sel.head));
    for (comb, next) in &sel.rest {
        let c = match comb {
            CombinatorIr::Descendant => Combinator::Descendant,
            CombinatorIr::Child => Combinator::Child,
            CombinatorIr::NextSibling => Combinator::NextSibling,
        };
        out = out.then(c, convert_compound(next));
    }
    out
}

fn convert_compound(c: &CompoundSelectorIr) -> CompoundSelector {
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
    for st in &c.states {
        let s = match st {
            StateIr::Hovered => State::Hovered,
            StateIr::Focused => State::Focused,
            StateIr::Pressed => State::Pressed,
            StateIr::Selected => State::Selected,
            StateIr::Checked => State::Checked,
            StateIr::Open => State::Open,
            StateIr::Disabled => State::Disabled,
        };
        out = out.with_state(s);
    }
    out
}

fn apply_decl(style: Style, decl: &DeclIr) -> Result<Style, String> {
    let prop = decl.prop.as_str();
    let val = decl.value.trim();

    // 1. 简写属性
    match prop {
        "size" => return apply_size(style, val),
        "full_width" => return apply_full_axis(style, property::WIDTH.id(), val),
        "full_height" => return apply_full_axis(style, property::HEIGHT.id(), val),
        "full_size" => {
            let s = apply_full_axis(style, property::WIDTH.id(), val)?;
            return apply_full_axis(s, property::HEIGHT.id(), val);
        }
        "border" => return apply_border(style, val),
        "padding" => return apply_box_edges(style, val, [property::PADDING_TOP.id(), property::PADDING_RIGHT.id(), property::PADDING_BOTTOM.id(), property::PADDING_LEFT.id()], Some((property::PADDING.id(), property::PADDING_Y.id(), property::PADDING_X.id()))),
        "margin" => return apply_box_edges(style, val, [property::MARGIN_TOP.id(), property::MARGIN_RIGHT.id(), property::MARGIN_BOTTOM.id(), property::MARGIN_LEFT.id()], None),
        "margin_x" => {
            let s = apply_length_value(style, property::MARGIN_LEFT.id(), val)?;
            return apply_length_value(s, property::MARGIN_RIGHT.id(), val);
        }
        "margin_y" => {
            let s = apply_length_value(style, property::MARGIN_TOP.id(), val)?;
            return apply_length_value(s, property::MARGIN_BOTTOM.id(), val);
        }
        "inset" => return apply_box_edges(style, val, [property::INSET_TOP.id(), property::INSET_RIGHT.id(), property::INSET_BOTTOM.id(), property::INSET_LEFT.id()], None),
        "inset_x" => {
            let s = apply_length_value(style, property::INSET_LEFT.id(), val)?;
            return apply_length_value(s, property::INSET_RIGHT.id(), val);
        }
        "inset_y" => {
            let s = apply_length_value(style, property::INSET_TOP.id(), val)?;
            return apply_length_value(s, property::INSET_BOTTOM.id(), val);
        }
        "translation" => return apply_pair_f32(style, val, property::TRANSLATION_X.id(), property::TRANSLATION_Y.id()),
        "transform_origin" => return apply_pair_f32(style, val, property::TRANSFORM_ORIGIN_X.id(), property::TRANSFORM_ORIGIN_Y.id()),
        "stroke_range" => return apply_pair_f32(style, val, property::STROKE_START.id(), property::STROKE_END.id()),
        "transition" => return apply_transitions(style, val),
        _ => {}
    }

    // 2. 核心注册属性
    let Some(id) = PropId::from_name(prop) else {
        return Err(format!("未知样式属性 `{prop}`"));
    };
    if !id.metadata().styleable {
        return Err(format!("属性 `{prop}` 不能写在 `.aurs` 样式表中"));
    }

    // 3. 动态主题令牌 `$token`
    if let Some(tok) = val.strip_prefix('$')
        && !tok.contains(char::is_whitespace)
    {
        return apply_token(style, id, prop, tok);
    }

    // 4. 针对 `f32` 类属性友好支持 `16px` 后缀与常见字重名
    let normalized = normalize_scalar_value(prop, val);
    style
        .set_parsed(id, &normalized)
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
        let kind = schema::prop_spec(prop).map(|p| p.kind);
        return match kind {
            Some(schema::PropKind::Float) => apply_reactive_f32(style, id, move || pick(&theme::theme().current_metrics())),
            Some(schema::PropKind::Length) => apply_reactive_length(style, id, move || Length::Px(pick(&theme::theme().current_metrics()))),
            _ => Err(format!("尺寸令牌 `${tok}` 不能用于属性 `{prop}`")),
        };
    }
    Err(format!("未知的主题令牌 `${tok}`"))
}

fn apply_reactive_f32(style: Style, id: PropId, f: impl Fn() -> f32 + 'static) -> Result<Style, String> {
    Ok(match id {
        x if x == property::RADIUS.id() => style.set(property::RADIUS, f),
        x if x == property::BORDER_WIDTH.id() => style.set(property::BORDER_WIDTH, f),
        x if x == property::FONT_SIZE.id() => style.set(property::FONT_SIZE, f),
        x if x == property::FONT_WEIGHT.id() => style.set(property::FONT_WEIGHT, f),
        x if x == property::LINE_HEIGHT.id() => style.set(property::LINE_HEIGHT, f),
        x if x == property::LETTER_SPACING.id() => style.set(property::LETTER_SPACING, f),
        x if x == property::OPACITY.id() => style.set(property::OPACITY, f),
        x if x == property::SCALE.id() => style.set(property::SCALE, f),
        x if x == property::GROW.id() => style.set(property::GROW, f),
        x if x == property::SHRINK.id() => style.set(property::SHRINK, f),
        x if x == property::BLUR.id() => style.set(property::BLUR, f),
        x if x == property::BACKDROP_BLUR.id() => style.set(property::BACKDROP_BLUR, f),
        x if x == property::TRANSLATION_X.id() => style.set(property::TRANSLATION_X, f),
        x if x == property::TRANSLATION_Y.id() => style.set(property::TRANSLATION_Y, f),
        _ => return Err(format!("属性 `{}` 暂不支持动态尺寸令牌绑定", id.name())),
    })
}

fn apply_reactive_length(style: Style, id: PropId, f: impl Fn() -> Length + 'static) -> Result<Style, String> {
    Ok(match id {
        x if x == property::WIDTH.id() => style.set(property::WIDTH, f),
        x if x == property::HEIGHT.id() => style.set(property::HEIGHT, f),
        x if x == property::MIN_WIDTH.id() => style.set(property::MIN_WIDTH, f),
        x if x == property::MIN_HEIGHT.id() => style.set(property::MIN_HEIGHT, f),
        x if x == property::MAX_WIDTH.id() => style.set(property::MAX_WIDTH, f),
        x if x == property::MAX_HEIGHT.id() => style.set(property::MAX_HEIGHT, f),
        x if x == property::PADDING.id() => style.set(property::PADDING, f),
        x if x == property::PADDING_X.id() => style.set(property::PADDING_X, f),
        x if x == property::PADDING_Y.id() => style.set(property::PADDING_Y, f),
        x if x == property::PADDING_LEFT.id() => style.set(property::PADDING_LEFT, f),
        x if x == property::PADDING_RIGHT.id() => style.set(property::PADDING_RIGHT, f),
        x if x == property::PADDING_TOP.id() => style.set(property::PADDING_TOP, f),
        x if x == property::PADDING_BOTTOM.id() => style.set(property::PADDING_BOTTOM, f),
        x if x == property::GAP.id() => style.set(property::GAP, f),
        x if x == property::GAP_X.id() => style.set(property::GAP_X, f),
        x if x == property::GAP_Y.id() => style.set(property::GAP_Y, f),
        x if x == property::MARGIN_LEFT.id() => style.set(property::MARGIN_LEFT, f),
        x if x == property::MARGIN_RIGHT.id() => style.set(property::MARGIN_RIGHT, f),
        x if x == property::MARGIN_TOP.id() => style.set(property::MARGIN_TOP, f),
        x if x == property::MARGIN_BOTTOM.id() => style.set(property::MARGIN_BOTTOM, f),
        x if x == property::INSET_LEFT.id() => style.set(property::INSET_LEFT, f),
        x if x == property::INSET_RIGHT.id() => style.set(property::INSET_RIGHT, f),
        x if x == property::INSET_TOP.id() => style.set(property::INSET_TOP, f),
        x if x == property::INSET_BOTTOM.id() => style.set(property::INSET_BOTTOM, f),
        x if x == property::BASIS.id() => style.set(property::BASIS, f),
        _ => return Err(format!("属性 `{}` 暂不支持动态长度令牌绑定", id.name())),
    })
}

fn apply_length_value(style: Style, id: PropId, val: &str) -> Result<Style, String> {
    let v = val.trim();
    if let Some(tok) = v.strip_prefix('$') {
        return apply_token(style, id, id.name(), tok);
    }
    style.set_parsed(id, v).map_err(|e| format!("无效的长度 `{v}`：{e}"))
}

fn apply_size(style: Style, val: &str) -> Result<Style, String> {
    let parts = split_value_items(val);
    match parts.as_slice() {
        [a] => {
            let s = apply_length_value(style, property::WIDTH.id(), a)?;
            apply_length_value(s, property::HEIGHT.id(), a)
        }
        [w, h] => {
            let s = apply_length_value(style, property::WIDTH.id(), w)?;
            apply_length_value(s, property::HEIGHT.id(), h)
        }
        _ => Err(format!("`size` 需要 1 个或 2 个长度值，实际 `{val}`")),
    }
}

fn apply_full_axis(style: Style, id: PropId, val: &str) -> Result<Style, String> {
    match val.trim() {
        "true" => style.set_parsed(id, "100%").map_err(|e| e.to_string()),
        "false" => style.set_parsed(id, "auto").map_err(|e| e.to_string()),
        _ => Err(format!("期望 `true` 或 `false`，实际 `{val}`")),
    }
}

fn apply_border(style: Style, val: &str) -> Result<Style, String> {
    if val.eq_ignore_ascii_case("none") || val == "0" {
        return Ok(style.border(0.0, Color::TRANSPARENT));
    }
    let parts: Vec<&str> = split_value_items(val)
        .into_iter()
        .filter(|p| !p.eq_ignore_ascii_case("solid"))
        .collect();
    if parts.len() != 2 {
        return Err(format!("`border` 期望 `宽度 颜色`（例如 `1px $border` 或 `1px #d0d7de`），实际 `{val}`"));
    }
    let w_str = parts[0].strip_suffix("px").unwrap_or(parts[0]);
    let width: f32 = w_str.parse().map_err(|_| format!("`border` 宽度无效：`{}`", parts[0]))?;
    let s = style.border_width(width);
    if let Some(tok) = parts[1].strip_prefix('$') {
        let Some(pick) = palette_picker(tok) else {
            return Err(format!("未知的颜色令牌 `${tok}`"));
        };
        Ok(s.set(property::BORDER_COLOR, tone(pick)))
    } else {
        s.set_parsed(property::BORDER_COLOR.id(), parts[1])
            .map_err(|e| format!("`border` 颜色无效 `{}`：{e}", parts[1]))
    }
}

fn apply_box_edges(
    style: Style,
    val: &str,
    edges: [PropId; 4], // top, right, bottom, left
    shorthand_single: Option<(PropId, PropId, PropId)>, // all, y, x
) -> Result<Style, String> {
    let parts = split_value_items(val);
    match parts.as_slice() {
        [all] => {
            if let Some((all_id, _, _)) = shorthand_single {
                apply_length_value(style, all_id, all)
            } else {
                let s = apply_length_value(style, edges[0], all)?;
                let s = apply_length_value(s, edges[1], all)?;
                let s = apply_length_value(s, edges[2], all)?;
                apply_length_value(s, edges[3], all)
            }
        }
        [vy, vx] => {
            if let Some((_, y_id, x_id)) = shorthand_single {
                let s = apply_length_value(style, y_id, vy)?;
                apply_length_value(s, x_id, vx)
            } else {
                let s = apply_length_value(style, edges[0], vy)?;
                let s = apply_length_value(s, edges[2], vy)?;
                let s = apply_length_value(s, edges[1], vx)?;
                apply_length_value(s, edges[3], vx)
            }
        }
        [top, right, bottom, left] => {
            let s = apply_length_value(style, edges[0], top)?;
            let s = apply_length_value(s, edges[1], right)?;
            let s = apply_length_value(s, edges[2], bottom)?;
            apply_length_value(s, edges[3], left)
        }
        _ => Err(format!("边距简写需要 1、2 或 4 个长度值，实际 `{val}`")),
    }
}

fn apply_pair_f32(style: Style, val: &str, a: PropId, b: PropId) -> Result<Style, String> {
    let parts = split_value_items(val);
    let [x, y] = parts.as_slice() else {
        return Err(format!("需要 2 个数值，实际 `{val}`"));
    };
    let s = style.set_parsed(a, x.strip_suffix("px").unwrap_or(x)).map_err(|e| e.to_string())?;
    s.set_parsed(b, y.strip_suffix("px").unwrap_or(y)).map_err(|e| e.to_string())
}

fn apply_transitions(mut style: Style, val: &str) -> Result<Style, String> {
    for segment in val.split(',') {
        let seg = segment.trim();
        if seg.is_empty() {
            continue;
        }
        let parts: Vec<&str> = seg.split_whitespace().collect();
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

/// 解析过渡曲线参数，如 `180ms ease_out`、`0.2s linear`、`spring`、`snappy`。
pub fn parse_curve(parts: &[&str]) -> Result<Curve, String> {
    if parts.is_empty() {
        return Ok(Tween::new(Duration::from_millis(160)).ease_out().into());
    }
    // 弹簧预设可直接单独写：`transition: scale spring` / `scale snappy`
    if parts.len() == 1 {
        match parts[0] {
            "spring" => return Ok(Spring::smooth().into()),
            "snappy" => return Ok(Spring::snappy().into()),
            "smooth" | "gentle" => return Ok(Spring::smooth().into()),
            "bouncy" => return Ok(Spring::bouncy().into()),
            _ => {}
        }
    }
    let dur = parse_duration(parts[0])?;
    let kind = parts.get(1).copied().unwrap_or("ease_out");
    Ok(match kind {
        "linear" => Tween::new(dur).linear().into(),
        "ease_in" | "ease-in" => Tween::new(dur).ease_in().into(),
        "ease_out" | "ease-out" => Tween::new(dur).ease_out().into(),
        "ease_in_out" | "ease-in-out" | "ease" => Tween::new(dur).ease_in_out().into(),
        "spring" => Spring::new(dur, 0.85).into(),
        "snappy" => Spring::new(dur, 1.0).into(),
        "bouncy" => Spring::new(dur, 0.65).into(),
        other => return Err(format!("未知的过渡曲线 `{other}`（支持 linear、ease_in、ease_out、ease_in_out、spring、snappy、gentle、bouncy）")),
    })
}

fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    if let Some(ms) = s.strip_suffix("ms") {
        let v: f64 = ms.parse().map_err(|_| format!("无效的毫秒时长 `{s}`"))?;
        Ok(Duration::from_secs_f64((v / 1000.0).max(0.0)))
    } else if let Some(sec) = s.strip_suffix('s') {
        let v: f64 = sec.parse().map_err(|_| format!("无效的秒时长 `{s}`"))?;
        Ok(Duration::from_secs_f64(v.max(0.0)))
    } else {
        let v: f64 = s.parse().map_err(|_| format!("无效的时长 `{s}`（请加 ms 或 s）"))?;
        Ok(Duration::from_secs_f64((v / 1000.0).max(0.0)))
    }
}

fn normalize_scalar_value(prop: &str, val: &str) -> String {
    if prop == "font_weight" {
        return match val {
            "thin" => "100".to_owned(),
            "light" => "300".to_owned(),
            "normal" | "regular" => "400".to_owned(),
            "medium" => "500".to_owned(),
            "semibold" => "600".to_owned(),
            "bold" => "700".to_owned(),
            "black" => "900".to_owned(),
            _ => val.to_owned(),
        };
    }
    if let Some(spec) = schema::prop_spec(prop)
        && spec.kind == schema::PropKind::Float
        && let Some(stripped) = val.strip_suffix("px")
    {
        return stripped.trim().to_owned();
    }
    val.to_owned()
}

/// 按空白或逗号切分多值简写，但保留括号内的整体（例如 `calc(100% - 16px)` 或 `rgba(0, 0, 0, 0.1)` 不被切碎）。
pub(crate) fn split_value_items(val: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = val.as_bytes();
    let mut start = None;
    let mut depth = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => {
                if start.is_none() {
                    start = Some(i);
                }
                depth += 1;
            }
            b')' => depth = depth.saturating_sub(1),
            b' ' | b'\t' | b'\n' | b'\r' | b',' if depth == 0 => {
                if let Some(s) = start.take() {
                    out.push(&val[s..i]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
    }
    if let Some(s) = start {
        out.push(&val[s..]);
    }
    out
}
