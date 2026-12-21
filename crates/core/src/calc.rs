//! 混合单位长度计算表达式（`calc(...)`、`min(...)`、`max(...)`、`clamp(...)` 与视口/字号单位 `vw`/`vh`/`em`/`rem`）。
//!
//! 表达式按规范化键驻留在全局去重表里，节点和 [`Length`](crate::Length) 只持有一个 4 字节的 [`CalcId`]：
//! `Length` 和布局样式共用同一个编号，
//! 布局求解阶段按实时父参考尺寸、窗口视口与节点继承字号求值。

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{OnceLock, RwLock};

use crate::layout_types::style::CalcHandle;

use crate::layout::Length;

/// 已驻留的长度计算表达式句柄（4 字节，`Copy`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CalcId(u32);

/// 一个计算表达式对动态环境的依赖标记（用于窗口改大小或继承字号变化时精准标脏）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CalcDeps {
    /// 依赖窗口视口大小（包含 `vw` 或 `vh`）
    pub viewport: bool,
    /// 依赖当前字号或根字号（包含 `em` 或 `rem`）
    pub font: bool,
}

impl CalcDeps {
    pub(crate) const fn merge(self, other: Self) -> Self {
        Self { viewport: self.viewport || other.viewport, font: self.font || other.font }
    }
}

/// 计算表达式求值所需的实时上下文。
#[derive(Clone, Copy, Debug)]
pub(crate) struct CalcEnv {
    /// 百分比参照尺寸（来自当前布局输入）
    pub basis: f32,
    /// 窗口内容区宽高 `[width, height]`（逻辑像素）
    pub viewport: [f32; 2],
    /// 当前节点继承后的字号（逻辑像素，用于 `em`）
    pub font_size: f32,
    /// 根节点默认字号（逻辑像素，用于 `rem`）
    pub root_font_size: f32,
}

/// 长度计算表达式节点（不可变，驻留后共享求值）。
#[derive(Clone, Debug)]
pub(crate) enum CalcExpr {
    Px(f32),
    Pct(f32),
    Vw(f32),
    Vh(f32),
    Em(f32),
    Rem(f32),
    Add(Box<CalcExpr>, Box<CalcExpr>),
    Sub(Box<CalcExpr>, Box<CalcExpr>),
    Mul(Box<CalcExpr>, f32),
    Div(Box<CalcExpr>, f32),
    Min(Vec<CalcExpr>),
    Max(Vec<CalcExpr>),
    Clamp(Box<CalcExpr>, Box<CalcExpr>, Box<CalcExpr>),
}

impl CalcExpr {
    fn eval(&self, env: CalcEnv) -> f32 {
        let v = match self {
            Self::Px(v) => *v,
            Self::Pct(v) => env.basis * (*v / 100.0),
            Self::Vw(v) => env.viewport[0] * (*v / 100.0),
            Self::Vh(v) => env.viewport[1] * (*v / 100.0),
            Self::Em(v) => env.font_size * *v,
            Self::Rem(v) => env.root_font_size * *v,
            Self::Add(a, b) => a.eval(env) + b.eval(env),
            Self::Sub(a, b) => a.eval(env) - b.eval(env),
            Self::Mul(a, s) => a.eval(env) * *s,
            Self::Div(a, s) => if *s == 0.0 { 0.0 } else { a.eval(env) / *s },
            Self::Min(items) => items.iter().map(|e| e.eval(env)).fold(f32::INFINITY, f32::min),
            Self::Max(items) => items.iter().map(|e| e.eval(env)).fold(f32::NEG_INFINITY, f32::max),
            Self::Clamp(lo, val, hi) => {
                let lo = lo.eval(env);
                let hi = hi.eval(env);
                val.eval(env).min(hi).max(lo)
            }
        };
        if v.is_finite() { v } else { 0.0 }
    }

    fn deps(&self) -> CalcDeps {
        match self {
            Self::Px(_) | Self::Pct(_) => CalcDeps::default(),
            Self::Vw(_) | Self::Vh(_) => CalcDeps { viewport: true, font: false },
            Self::Em(_) | Self::Rem(_) => CalcDeps { viewport: false, font: true },
            Self::Add(a, b) | Self::Sub(a, b) => a.deps().merge(b.deps()),
            Self::Mul(a, _) | Self::Div(a, _) => a.deps(),
            Self::Min(items) | Self::Max(items) => items.iter().fold(CalcDeps::default(), |acc, e| acc.merge(e.deps())),
            Self::Clamp(a, b, c) => a.deps().merge(b.deps()).merge(c.deps()),
        }
    }

    /// 尝试折叠为无需计算表达式的基础 [`Length`]；无法折叠时驻留为 [`Length::Calc`]。
    pub(crate) fn into_length(self) -> Length {
        match self.simplify() {
            Self::Px(v) => Length::Px(v),
            Self::Pct(v) => Length::Pct(v),
            Self::Vw(v) => Length::Vw(v),
            Self::Vh(v) => Length::Vh(v),
            Self::Em(v) => Length::Em(v),
            Self::Rem(v) => Length::Rem(v),
            other => Length::Calc(intern(other)),
        }
    }

    /// 常数折叠同类单位与纯标量乘除。
    fn simplify(self) -> Self {
        match self {
            Self::Add(a, b) => match (a.simplify(), b.simplify()) {
                (Self::Px(x), Self::Px(y)) => Self::Px(x + y),
                (Self::Pct(x), Self::Pct(y)) => Self::Pct(x + y),
                (Self::Vw(x), Self::Vw(y)) => Self::Vw(x + y),
                (Self::Vh(x), Self::Vh(y)) => Self::Vh(x + y),
                (Self::Em(x), Self::Em(y)) => Self::Em(x + y),
                (Self::Rem(x), Self::Rem(y)) => Self::Rem(x + y),
                (a, Self::Px(0.0)) | (Self::Px(0.0), a) => a,
                (a, b) => Self::Add(Box::new(a), Box::new(b)),
            },
            Self::Sub(a, b) => match (a.simplify(), b.simplify()) {
                (Self::Px(x), Self::Px(y)) => Self::Px(x - y),
                (Self::Pct(x), Self::Pct(y)) => Self::Pct(x - y),
                (Self::Vw(x), Self::Vw(y)) => Self::Vw(x - y),
                (Self::Vh(x), Self::Vh(y)) => Self::Vh(x - y),
                (Self::Em(x), Self::Em(y)) => Self::Em(x - y),
                (Self::Rem(x), Self::Rem(y)) => Self::Rem(x - y),
                (a, Self::Px(0.0)) => a,
                (a, b) => Self::Sub(Box::new(a), Box::new(b)),
            },
            Self::Mul(a, s) => match a.simplify() {
                Self::Px(x) => Self::Px(x * s),
                Self::Pct(x) => Self::Pct(x * s),
                Self::Vw(x) => Self::Vw(x * s),
                Self::Vh(x) => Self::Vh(x * s),
                Self::Em(x) => Self::Em(x * s),
                Self::Rem(x) => Self::Rem(x * s),
                other => Self::Mul(Box::new(other), s),
            },
            Self::Div(a, s) if s != 0.0 => match a.simplify() {
                Self::Px(x) => Self::Px(x / s),
                Self::Pct(x) => Self::Pct(x / s),
                Self::Vw(x) => Self::Vw(x / s),
                Self::Vh(x) => Self::Vh(x / s),
                Self::Em(x) => Self::Em(x / s),
                Self::Rem(x) => Self::Rem(x / s),
                other => Self::Div(Box::new(other), s),
            },
            Self::Min(items) => {
                let items: Vec<_> = items.into_iter().map(Self::simplify).collect();
                if items.iter().all(|e| matches!(e, Self::Px(_))) {
                    let v = items.iter().filter_map(|e| if let Self::Px(x) = e { Some(*x) } else { None }).fold(f32::INFINITY, f32::min);
                    Self::Px(v)
                } else {
                    Self::Min(items)
                }
            }
            Self::Max(items) => {
                let items: Vec<_> = items.into_iter().map(Self::simplify).collect();
                if items.iter().all(|e| matches!(e, Self::Px(_))) {
                    let v = items.iter().filter_map(|e| if let Self::Px(x) = e { Some(*x) } else { None }).fold(f32::NEG_INFINITY, f32::max);
                    Self::Px(v)
                } else {
                    Self::Max(items)
                }
            }
            Self::Clamp(lo, val, hi) => {
                let (lo, val, hi) = (lo.simplify(), val.simplify(), hi.simplify());
                if let (Self::Px(a), Self::Px(v), Self::Px(b)) = (&lo, &val, &hi) {
                    Self::Px(v.min(*b).max(*a))
                } else {
                    Self::Clamp(Box::new(lo), Box::new(val), Box::new(hi))
                }
            }
            other => other,
        }
    }

    fn format_inner(&self, out: &mut String, parent_prec: u8) {
        let num = |out: &mut String, v: f32| {
            let r = (v * 1000.0).round() / 1000.0;
            let _ = if r == 0.0 { out.write_str("0") } else { write!(out, "{r}") };
        };
        match self {
            Self::Px(v) => {
                num(out, *v);
                out.push_str("px");
            }
            Self::Pct(v) => {
                num(out, *v);
                out.push('%');
            }
            Self::Vw(v) => {
                num(out, *v);
                out.push_str("vw");
            }
            Self::Vh(v) => {
                num(out, *v);
                out.push_str("vh");
            }
            Self::Em(v) => {
                num(out, *v);
                out.push_str("em");
            }
            Self::Rem(v) => {
                num(out, *v);
                out.push_str("rem");
            }
            Self::Add(a, b) => {
                let wrap = parent_prec > 1;
                if wrap { out.push('('); }
                a.format_inner(out, 1);
                out.push_str(" + ");
                b.format_inner(out, 1);
                if wrap { out.push(')'); }
            }
            Self::Sub(a, b) => {
                let wrap = parent_prec > 1;
                if wrap { out.push('('); }
                a.format_inner(out, 1);
                out.push_str(" - ");
                b.format_inner(out, 2);
                if wrap { out.push(')'); }
            }
            Self::Mul(a, s) => {
                let wrap = parent_prec > 2;
                if wrap { out.push('('); }
                a.format_inner(out, 2);
                out.push_str(" * ");
                num(out, *s);
                if wrap { out.push(')'); }
            }
            Self::Div(a, s) => {
                let wrap = parent_prec > 2;
                if wrap { out.push('('); }
                a.format_inner(out, 2);
                out.push_str(" / ");
                num(out, *s);
                if wrap { out.push(')'); }
            }
            Self::Min(items) => {
                out.push_str("min(");
                for (i, item) in items.iter().enumerate() {
                    if i > 0 { out.push_str(", "); }
                    item.format_inner(out, 0);
                }
                out.push(')');
            }
            Self::Max(items) => {
                out.push_str("max(");
                for (i, item) in items.iter().enumerate() {
                    if i > 0 { out.push_str(", "); }
                    item.format_inner(out, 0);
                }
                out.push(')');
            }
            Self::Clamp(lo, val, hi) => {
                out.push_str("clamp(");
                lo.format_inner(out, 0);
                out.push_str(", ");
                val.format_inner(out, 0);
                out.push_str(", ");
                hi.format_inner(out, 0);
                out.push(')');
            }
        }
    }

    fn format_top(&self, out: &mut String) {
        match self {
            Self::Min(_) | Self::Max(_) | Self::Clamp(_, _, _) => self.format_inner(out, 0),
            _ => {
                out.push_str("calc(");
                self.format_inner(out, 0);
                out.push(')');
            }
        }
    }
}

struct CalcEntry {
    expr: CalcExpr,
    deps: CalcDeps,
    /// 单一项 `vw`/`vh`/`em`/`rem` 还原用（复合表达式为 `None`）
    unit: Option<Length>,
}

struct CalcStore {
    entries: Vec<CalcEntry>,
    by_key: HashMap<String, CalcId>,
}

fn store() -> &'static RwLock<CalcStore> {
    static STORE: OnceLock<RwLock<CalcStore>> = OnceLock::new();
    STORE.get_or_init(|| RwLock::new(CalcStore { entries: Vec::new(), by_key: HashMap::new() }))
}

fn key_of(expr: &CalcExpr) -> String {
    let mut s = String::new();
    expr.format_top(&mut s);
    s
}

pub(crate) fn intern(expr: CalcExpr) -> CalcId {
    let unit = match &expr {
        CalcExpr::Vw(v) => Some(Length::Vw(*v)),
        CalcExpr::Vh(v) => Some(Length::Vh(*v)),
        CalcExpr::Em(v) => Some(Length::Em(*v)),
        CalcExpr::Rem(v) => Some(Length::Rem(*v)),
        _ => None,
    };
    let key = key_of(&expr);
    if let Ok(guard) = store().read()
        && let Some(&id) = guard.by_key.get(&key)
    {
        return id;
    }
    let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
    if let Some(&id) = guard.by_key.get(&key) {
        return id;
    }
    let id = CalcId((guard.entries.len() + 1) as u32);
    let deps = expr.deps();
    guard.entries.push(CalcEntry { expr, deps, unit });
    guard.by_key.insert(key, id);
    id
}

/// 把任意支持参与计算的 [`Length`] 转为内部表达式节点（`Auto`/`Fr`/`MinContent`/`MaxContent` 返回 `None`）。
pub(crate) fn length_to_expr(len: Length) -> Option<CalcExpr> {
    match len {
        Length::Px(v) => Some(CalcExpr::Px(v)),
        Length::Pct(v) => Some(CalcExpr::Pct(v)),
        Length::Vw(v) => Some(CalcExpr::Vw(v)),
        Length::Vh(v) => Some(CalcExpr::Vh(v)),
        Length::Em(v) => Some(CalcExpr::Em(v)),
        Length::Rem(v) => Some(CalcExpr::Rem(v)),
        Length::Calc(id) => expr_of(id),
        Length::Auto | Length::Fr(_) | Length::MinContent | Length::MaxContent => None,
    }
}

pub(crate) fn expr_of(id: CalcId) -> Option<CalcExpr> {
    let guard = store().read().unwrap_or_else(|e| e.into_inner());
    guard.entries.get(id.0.checked_sub(1)? as usize).map(|e| e.expr.clone())
}

/// 按句柄实时求值计算表达式。
pub(crate) fn resolve_handle(handle: CalcHandle, env: CalcEnv) -> f32 {
    let id = handle;
    let guard = store().read().unwrap_or_else(|e| e.into_inner());
    guard.entries.get((id.0 - 1) as usize).map_or(0.0, |e| e.expr.eval(env))
}

/// 从布局树的 `CalcHandle` 还原出对应的 [`Length`]。
pub(crate) fn length_from_handle(handle: CalcHandle) -> Length {
    let id = handle;
    let guard = store().read().unwrap_or_else(|e| e.into_inner());
    match guard.entries.get((id.0 - 1) as usize) {
        Some(entry) => entry.unit.unwrap_or(Length::Calc(id)),
        None => Length::Auto,
    }
}

/// 格式化 `CalcId` 为可读文本（`calc(...)` / `min(...)` / `max(...)` / `clamp(...)`）。
pub(crate) fn format_id(id: CalcId, out: &mut String) {
    let guard = store().read().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard.entries.get((id.0 - 1) as usize) {
        entry.expr.format_top(out);
    } else {
        out.push_str("calc(0px)");
    }
}

/// 查询 `CalcHandle` 的环境依赖（是否包含 `vw`/`vh` 或 `em`/`rem`）。
pub(crate) fn deps_of_handle(handle: CalcHandle) -> CalcDeps {
    let id = handle;
    let guard = store().read().unwrap_or_else(|e| e.into_inner());
    guard.entries.get((id.0 - 1) as usize).map_or_else(CalcDeps::default, |e| e.deps)
}

/// 扫描一份布局样式上所有长度字段对视口/字号的依赖总和。
pub(crate) fn deps_of_style(s: &crate::layout_types::Style) -> CalcDeps {
    use crate::layout_types::style::{ExpandedDimension, ExpandedLengthPercentage, ExpandedLengthPercentageAuto};
    let dim = |d: crate::layout_types::Dimension| match d.expand() {
        ExpandedDimension::Calc(h) => deps_of_handle(h),
        _ => CalcDeps::default(),
    };
    let lp = |d: crate::layout_types::LengthPercentage| match d.expand() {
        ExpandedLengthPercentage::Calc(h) => deps_of_handle(h),
        _ => CalcDeps::default(),
    };
    let lpa = |d: crate::layout_types::LengthPercentageAuto| match d.expand() {
        ExpandedLengthPercentageAuto::Calc(h) => deps_of_handle(h),
        _ => CalcDeps::default(),
    };

    let mut deps = CalcDeps::default();
    if s.display == crate::layout_types::Display::Grid {
        use crate::layout::grid::Part;
        for list in [&s.grid_template_columns, &s.grid_template_rows, &s.grid_auto_columns, &s.grid_auto_rows] {
            for part in &list.0 {
                let tracks = match part {
                    Part::Single(t) => std::slice::from_ref(t),
                    Part::Repeat(_, group) => group.as_slice(),
                    Part::Line(_) | Part::Subgrid => continue,
                };
                for t in tracks {
                    for handle in [t.min.calc_handle(), t.max.calc_handle()].into_iter().flatten() {
                        deps = deps.merge(deps_of_handle(handle));
                    }
                }
            }
        }
    }
    deps.merge(dim(s.size.width))
        .merge(dim(s.size.height))
        .merge(lpa(s.min_size.width))
        .merge(lpa(s.min_size.height))
        .merge(lpa(s.max_size.width))
        .merge(lpa(s.max_size.height))
        .merge(dim(s.flex_basis))
        .merge(lp(s.padding.left))
        .merge(lp(s.padding.right))
        .merge(lp(s.padding.top))
        .merge(lp(s.padding.bottom))
        .merge(lp(s.gap.width))
        .merge(lp(s.gap.height))
        .merge(lpa(s.margin.left))
        .merge(lpa(s.margin.right))
        .merge(lpa(s.margin.top))
        .merge(lpa(s.margin.bottom))
        .merge(lpa(s.inset.left))
        .merge(lpa(s.inset.right))
        .merge(lpa(s.inset.top))
        .merge(lpa(s.inset.bottom))
}

// ---- 表达式解析器 ----

/// 解析 `calc(...)`、`min(...)`、`max(...)`、`clamp(...)` 或纯表达式文本（如 `"100% - 24px"`）为 [`Length`]。
pub(crate) fn parse_calc(input: &str) -> Result<Length, String> {
    let mut p = Parser { src: input.trim(), pos: 0 };
    let expr = p.parse_expr()?;
    p.skip_ws();
    if p.pos < p.src.len() {
        return Err(format!("长度计算表达式尾部存在多余内容：“{}”", &p.src[p.pos..]));
    }
    Ok(expr.into_length())
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.rest().chars().next() {
            if c.is_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn eat(&mut self, expected: char) -> bool {
        self.skip_ws();
        if self.peek() == Some(expected) {
            self.pos += expected.len_utf8();
            true
        } else {
            false
        }
    }

    fn parse_expr(&mut self) -> Result<CalcExpr, String> {
        let mut lhs = self.parse_term()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('+') => {
                    self.pos += 1;
                    let rhs = self.parse_term()?;
                    lhs = CalcExpr::Add(Box::new(lhs), Box::new(rhs));
                }
                Some('-') => {
                    self.pos += 1;
                    let rhs = self.parse_term()?;
                    lhs = CalcExpr::Sub(Box::new(lhs), Box::new(rhs));
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_term(&mut self) -> Result<CalcExpr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('*') => {
                    self.pos += 1;
                    let (rhs, is_scalar) = self.parse_factor_with_kind()?;
                    lhs = match (lhs, rhs, is_scalar) {
                        (a, CalcExpr::Px(s), true) => CalcExpr::Mul(Box::new(a), s),
                        (CalcExpr::Px(s), b, false) => CalcExpr::Mul(Box::new(b), s),
                        _ => return Err("长度乘法必须是一侧长度、一侧纯数字系数".to_owned()),
                    };
                }
                Some('/') => {
                    self.pos += 1;
                    let (rhs, is_scalar) = self.parse_factor_with_kind()?;
                    match (rhs, is_scalar) {
                        (CalcExpr::Px(s), true) if s != 0.0 => lhs = CalcExpr::Div(Box::new(lhs), s),
                        (CalcExpr::Px(0.0), true) => return Err("长度除法不能除以 0".to_owned()),
                        _ => return Err("长度除法的除数必须是非零纯数字".to_owned()),
                    }
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<CalcExpr, String> {
        self.skip_ws();
        match self.peek() {
            Some('+') => {
                self.pos += 1;
                self.parse_unary()
            }
            Some('-') => {
                self.pos += 1;
                let inner = self.parse_unary()?;
                Ok(CalcExpr::Mul(Box::new(inner), -1.0))
            }
            _ => Ok(self.parse_factor_with_kind()?.0),
        }
    }

    /// 返回 `(表达式, 是否为无单位纯数字)`。
    fn parse_factor_with_kind(&mut self) -> Result<(CalcExpr, bool), String> {
        self.skip_ws();
        if self.eat('(') {
            let e = self.parse_expr()?;
            if !self.eat(')') {
                return Err("长度计算表达式缺少右括号 `)`".to_owned());
            }
            return Ok((e, false));
        }

        // 函数调用：calc(...) / min(...) / max(...) / clamp(...)
        if self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            let start = self.pos;
            while let Some(c) = self.peek() {
                if c.is_ascii_alphanumeric() || c == '_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let name = &self.src[start..self.pos];
            if !self.eat('(') {
                return Err(format!("长度计算中不认识的标识符：“{name}”"));
            }
            let mut args = Vec::new();
            if !self.eat(')') {
                loop {
                    args.push(self.parse_expr()?);
                    if self.eat(',') {
                        continue;
                    }
                    if self.eat(')') {
                        break;
                    }
                    return Err(format!("函数 `{name}(..)` 缺少 `,` 或 `)`"));
                }
            }
            let expr = match name.to_ascii_lowercase().as_str() {
                "calc" if args.len() == 1 => args.pop().unwrap(),
                "min" if !args.is_empty() => CalcExpr::Min(args),
                "max" if !args.is_empty() => CalcExpr::Max(args),
                "clamp" if args.len() == 3 => {
                    let hi = args.pop().unwrap();
                    let val = args.pop().unwrap();
                    let lo = args.pop().unwrap();
                    CalcExpr::Clamp(Box::new(lo), Box::new(val), Box::new(hi))
                }
                _ => return Err(format!("不支持的长度计算函数或参数个数不对：`{name}`")),
            };
            return Ok((expr, false));
        }

        // 数字 + 可选单位
        let start = self.pos;
        let mut saw_dot = false;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.pos += 1;
            } else if c == '.' && !saw_dot {
                saw_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(format!("期望长度或数字，却遇到：“{}”", self.rest()));
        }
        let num_str = &self.src[start..self.pos];
        let val: f32 = num_str.parse().map_err(|_| format!("“{num_str}”不是有效数字"))?;

        let u_start = self.pos;
        if self.peek() == Some('%') {
            self.pos += 1;
            return Ok((CalcExpr::Pct(val), false));
        }
        while let Some(c) = self.peek() {
            if c.is_ascii_alphabetic() {
                self.pos += 1;
            } else {
                break;
            }
        }
        let unit = &self.src[u_start..self.pos];
        match unit.to_ascii_lowercase().as_str() {
            "" => Ok((CalcExpr::Px(val), true)),
            "px" => Ok((CalcExpr::Px(val), false)),
            "vw" => Ok((CalcExpr::Vw(val), false)),
            "vh" => Ok((CalcExpr::Vh(val), false)),
            "em" => Ok((CalcExpr::Em(val), false)),
            "rem" => Ok((CalcExpr::Rem(val), false)),
            other => Err(format!("不支持的长度单位：“{other}”（支持 px、%、vw、vh、em、rem）")),
        }
    }
}
