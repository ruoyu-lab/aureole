//! Aureole 声明式视图（`.aur`）与样式表（`.aurs`）的零依赖语法层。
//!
//! 本 crate 不依赖任何第三方库，被过程宏（`aureole-markup-macros`）与运行期热重载引擎（`aureole-markup`）共用：
//! - [`parse_aur`] 同时支持花括号块表面（`column.card(gap: 12) { ... }`）与尖括号标签表面（`<column class="card" gap=12>...</column>`），
//!   按文件首个有效记号自动锁定，单文件严禁混用，产出完全一致的 [`ViewIr`]；
//! - [`parse_aurs`] 解析完整的 `.aurs` 样式表（选择器、7 种状态、嵌套规则、`&` 父引用、`>`/空格/`+` 组合子、
//!   `$var` 局部变量、`$surface`/`$accent` 等主题令牌与 `calc(...)`），产出展平后的 [`SheetIr`]；
//! - [`validate_view`] / [`validate_sheet`] 对照单一事实来源表 [`schema`] 做编译期与热重载静态校验。

pub mod ir;
pub mod lexer;
pub mod parser_aur;
pub mod parser_aurs;
pub mod schema;
pub mod span;
pub mod validate;

pub use ir::{
    AttrIr, BinaryOp, CombinatorIr, ComponentImport, CompoundSelectorIr, DeclIr, ElementIr,
    EventIr, ExprIr, InlineStyle, InterpPart, LiteralIr, MediaCondIr, NodeIr, RuleIr, SelectorIr,
    SheetIr, StateIr, StyleUse, SyntaxDialect, UnaryOp, VarDeclIr, ViewIr,
};
pub use parser_aur::{detect_dialect, parse_aur, parse_expr};
pub use parser_aurs::{parse_aurs, parse_aurs_with_vars, scan_aurs_imports};
pub use span::{Diagnostic, LineCol, LineIndex, Span, format_diagnostics};
pub use validate::{length_text_problem, style_value_problem, validate_sheet, validate_view, validate_view_with_vars};
