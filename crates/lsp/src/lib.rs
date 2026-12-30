//! Aureole 声明式视图（`.aur`）与样式表（`.aurs`）语言服务器（LSP）。
//!
//! 基于零依赖语法层 `aureole-markup-syntax`、核心属性表 `aureole-core` 与样式表编译器 `aureole-markup`，
//! 为任意支持 LSP 协议的编辑器以及内嵌工作台提供：
//! - 实时诊断（词法、块/标签不混用检查、静态校验、跨文件 `@import` 检查与 `.aurs` 真实属性值编译检查）；
//! - 上下文感知智能补全（元素、基础控件、核心属性与固定枚举值、简写属性、23 个事件、36+6 动态 `$token`、开放 `::part`、`:state`、`@media`、样式路径与同名 `.rs` 绑定）；
//! - 悬停文档（直接读取框架核心元数据与浅/深色默认 HEX 色值）；
//! - 跨文件跳转定义（`use`/`<style>`/`@import`、样式类名、`$var` 变量与同名 `.rs` 字段/方法）；
//! - 类名和 `$var` 在连得到的视图、样式表里一起改名；
//! - 文档大纲、内联色块与取色器、拼写纠错一键快速修复、代码格式化、语义高亮与代码折叠。

pub mod analysis;
pub mod catalog;
pub mod diagnostics;
pub mod format;
pub mod position;
pub mod rename;
pub mod server;
pub mod workspace;

pub use position::{Location, Position, Range, TextIndex, path_to_uri, uri_to_path};
pub use server::{Server, read_message, write_message};
pub use workspace::{DocKind, Workspace};
