//! 编译时查 `.aur` 里用到的名字：写错的名字、控件的值类型不对时报 `.aur` 的行列，而不是指向 `.rs` 里的宏。
//! 这里只有纯函数（不碰 `proc_macro`），单元测试直接调

use std::collections::HashSet;

use markup_syntax::{Diagnostic, LineIndex, ViewIr, schema};

use crate::codegen_view::{BindingCtx, binding_refs};

/// 一个不是字段的名字：应该是 `#[aureole::view_methods]` 里的方法，编译时再对一遍
pub struct MaybeMethod {
    /// 名字
    pub name: String,
    /// 不是方法时报的话（带 `.aur` 的文件、行、列）
    pub message: String,
}

/// 查的结果
pub struct StructCheck {
    /// 字段直接当控件的值、类型不对的（报 `.aur` 的行列）
    pub wrong_types: Vec<Diagnostic>,
    /// 不是字段的名字（每个名字一次，按第一次出现的位置）
    pub maybe_methods: Vec<MaybeMethod>,
}

/// `#[aureole::view]` 的结构体：字段名和类型已知，方法在另一个宏里，留给 [`method_checks_code`] 生成的常量检查
pub fn check_struct(
    struct_name: &str,
    fields: &[String],
    field_types: &[String],
    has_generics: bool,
    ir: &ViewIr,
    ctx: &BindingCtx,
    file: &str,
    src: &str,
) -> StructCheck {
    let lines = LineIndex::new(src);
    let mut wrong_types = Vec::new();
    let mut maybe_methods = Vec::new();
    let mut seen = HashSet::new();
    for r in binding_refs(ir, ctx) {
        if let Some(pos) = fields.iter().position(|f| *f == r.name) {
            let ty = &field_types[pos];
            if let Some((control, want)) = r.control_value
                && let Some(have) = signal_inner(ty)
                && have.rsplit("::").next() != Some(want)
            {
                wrong_types.push(Diagnostic::new(format!("`{control}` 的值要 `Signal<{want}>`，`{}` 是 `{ty}`", r.name), r.span));
            }
            continue;
        }
        // 带泛型的结构体写不了 `Name::常量`，交给编译器
        if has_generics || !seen.insert(r.name.clone()) {
            continue;
        }
        let at = lines.line_col(src, r.span.start);
        let hint = schema::suggest(&r.name, fields.iter().map(String::as_str)).map(|h| format!("。字段里有 `{h}`，是不是写错了？")).unwrap_or_default();
        maybe_methods.push(MaybeMethod {
            message: format!("{file}:{}:{}：`{}` 不是 `{struct_name}` 的字段，也不是 `#[aureole::view_methods]` 里的方法{hint}", at.line, at.col, r.name),
            name: r.name,
        });
    }
    StructCheck { wrong_types, maybe_methods }
}

/// `aur!`：绑定都写在参数里，没传进来的名字直接是错
pub fn check_locals(names: &HashSet<String>, ir: &ViewIr, ctx: &BindingCtx) -> Vec<Diagnostic> {
    binding_refs(ir, ctx)
        .into_iter()
        .filter(|r| !names.contains(&r.name))
        .map(|r| {
            let d = Diagnostic::new(format!("`{}` 没有传进来：`aur!` 的第二个参数里没有它", r.name), r.span);
            match schema::suggest(&r.name, names.iter().map(String::as_str)) {
                Some(hint) => d.with_hint(format!("你是不是想写 `{hint}`？")),
                None => d,
            }
        })
        .collect()
}

/// 编译时对 `#[view_methods]` 生成的方法表（`__AUREOLE_VIEW_METHODS`）查一遍：没有就在常量求值时报 `.aur` 的行列。
/// 没写 `#[view_methods]` 时用默认的空表（同名的固有常量优先于 trait 的默认）
pub fn method_checks_code(struct_name: &str, maybe: &[MaybeMethod]) -> String {
    if maybe.is_empty() {
        return String::new();
    }
    let mut checks = String::new();
    for m in maybe {
        // `panic!` 的参数是格式串：花括号要成对写
        let message = m.message.replace('{', "{{").replace('}', "}}");
        checks.push_str(&format!(
            "if !::aureole::markup::__private::contains_name(<{struct_name}>::__AUREOLE_VIEW_METHODS, {:?}) {{ ::core::panic!({message:?}); }}",
            m.name
        ));
    }
    format!(
        "const _: () = {{ #[allow(dead_code)] trait __AureoleNoViewMethods {{ const __AUREOLE_VIEW_METHODS: &'static [&'static str] = &[]; }} impl<__T: ?::core::marker::Sized> __AureoleNoViewMethods for __T {{}} {checks} }};"
    )
}

/// `Signal<X>` / `aureole::Signal<X>` 里的 `X`；别的类型（自己包的、别名、嵌套泛型）是 `None`，不查
pub fn signal_inner(ty: &str) -> Option<&str> {
    let at = ty.find("Signal<")?;
    let prefix = &ty[..at];
    if !(prefix.is_empty() || (prefix.ends_with("::") && !prefix.contains('<'))) {
        return None;
    }
    let inner = ty[at + "Signal<".len()..].strip_suffix('>')?;
    (!inner.contains('<')).then_some(inner)
}
