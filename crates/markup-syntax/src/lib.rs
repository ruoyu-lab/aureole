//! Aureole 声明式视图（`.aur`）与样式表（`.aurs`）的零依赖语法层。
//!
//! 本 crate 不依赖任何第三方库，被过程宏（`aureole-markup-macros`）与运行期热重载引擎（`aureole-markup`）共用：
//! - [`parse_aur`] 同时支持花括号块表面（`column.card(gap: 12) { ... }`）与尖括号标签表面（`<column class="card" gap=12>...</column>`），
//!   按文件首个有效记号自动锁定，单文件严禁混用，产出完全一致的 [`ViewIr`]；
//! - [`parse_aurs`] 解析完整的 `.aurs` 样式表（选择器、7 种状态、嵌套规则、`&` 父引用、结构伪类和关系组合子（空格、`>`、`+`、`~`）、
//!   `$var` 局部变量、`$surface`/`$accent` 等主题令牌与 `calc(...)`），产出展平后的 [`SheetIr`]；
//! - [`validate_view`] / [`validate_sheet`] 对照单一事实来源表 [`schema`] 做编译期与热重载静态校验。

mod grid;
pub mod ir;
pub mod lexer;
pub mod parser_aur;
pub mod parser_aurs;
pub mod schema;
pub mod slots;
pub mod span;
pub mod validate;
pub mod values;

pub use ir::{
    AttrIr, BinaryOp, ChildPositionIr, ClassIr, CombinatorIr, ComponentImport, CompoundSelectorIr, ContainerIr, DeclIr, ElementIr,
    EventIr, ExprIr, InlineStyle, InterpPart, LiteralIr, MediaCondIr, NodeIr, RuleIr, SelectorIr,
    SheetIr, StateIr, StyleUse, SyntaxDialect, UnaryOp, VarDeclIr, ViewIr,
};
pub use parser_aur::{detect_dialect, parse_aur, parse_expr};
pub use parser_aurs::{StyleScope, parse_aurs, parse_aurs_in, scan_aurs_imports, visible_variables};
pub use span::{Diagnostic, LineCol, LineIndex, Span, format_diagnostics};
pub use validate::{length_text_problem, style_value_problem, validate_sheet, validate_view, validate_view_structure};

/// 标识一份源文件版本，供编辑器检测预览之后发生的外部修改。
pub fn source_stamp(src: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    src.hash(&mut h);
    h.finish()
}
