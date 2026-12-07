//! Aureole 的语法高亮：代码编辑器和 Markdown 代码块（`aureole-kit`）共用。
//!
//! - 词法按行做，每行带进出的状态（[`LexerState`]），改了一行只重算到状态和原来一样的那行为止；
//! - [`highlight`] 一次高亮一整段（Markdown 代码块这样用）；
//! - [`SyntaxTheme::from_theme`] 跟着当前外观的深浅色和调色板给每种词元配色，两处用的是同一套；
//! - 自己的语言实现 [`Highlighter`]。
//!
//! ```
//! use aureole_highlight::{Language, TokenKind, highlight};
//!
//! let code = "fn main() {}";
//! let spans = highlight(Language::Rust, code);
//! assert!(spans.iter().any(|s| s.kind == TokenKind::Keyword && &code[s.range.clone()] == "fn"));
//! ```

use std::ops::Range as StdRange;

mod lex;
mod more;
mod theme;

pub use lex::BuiltinHighlighter;
pub use theme::{SyntaxStyle, SyntaxTheme};

/// 认得的语言。以后会加，`match` 时写 `_` 分支
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Language {
    /// Rust 语言。
    Rust,
    /// TypeScript 语言。
    TypeScript,
    /// JavaScript 语言。
    JavaScript,
    /// JSON / JSONC 数据格式。
    Json,
    /// TOML 配置格式。
    Toml,
    /// Python 语言。
    Python,
    /// SQL 查询语言。
    Sql,
    /// Markdown 文档格式。
    Markdown,
    /// YAML 配置格式。
    Yaml,
    /// Shell 命令与脚本（sh、bash、zsh）。
    Shell,
    /// XML、SVG 这类尖括号标记。
    Markup,
    /// 样式表（`style`、`scss`）。
    Style,
    /// 差异补丁（diff、patch）。
    Diff,
    /// 别的类 C 语言（C、C++、Go、Java、Kotlin、Swift……）：通用的关键字、注释、字符串、数字。
    Generic,
    /// 纯文本（不做语法着色）。
    #[default]
    PlainText,
}

impl Language {
    /// 全部内置语言枚举列表。
    pub const ALL: [Self; 15] = [
        Self::Rust,
        Self::TypeScript,
        Self::JavaScript,
        Self::Json,
        Self::Toml,
        Self::Python,
        Self::Sql,
        Self::Markdown,
        Self::Yaml,
        Self::Shell,
        Self::Markup,
        Self::Style,
        Self::Diff,
        Self::Generic,
        Self::PlainText,
    ];

    /// 状态栏与语言切换器的标准展示名。
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::TypeScript => "TypeScript",
            Self::JavaScript => "JavaScript",
            Self::Json => "JSON",
            Self::Toml => "TOML",
            Self::Python => "Python",
            Self::Sql => "SQL",
            Self::Markdown => "Markdown",
            Self::Yaml => "YAML",
            Self::Shell => "Shell",
            Self::Markup => "XML",
            Self::Style => "样式表",
            Self::Diff => "Diff",
            Self::Generic => "通用",
            Self::PlainText => "纯文本",
        }
    }

    /// 该语言的单行注释前缀（用于 `⌘/` / `Ctrl+/` 切换注释）。
    pub const fn line_comment_prefix(self) -> Option<&'static str> {
        match self {
            Self::Rust | Self::TypeScript | Self::JavaScript | Self::Json | Self::Generic => Some("//"),
            Self::Toml | Self::Python | Self::Yaml | Self::Shell => Some("#"),
            Self::Sql => Some("--"),
            Self::Markdown | Self::Markup | Self::Style | Self::Diff | Self::PlainText => None,
        }
    }

    /// 根据语言名或常见缩写解析语言，认不出的是纯文本。
    pub fn from_name(name: &str) -> Self {
        Self::known(name).unwrap_or(Self::PlainText)
    }

    /// Markdown 代码块围栏上写的语言：没写、写了 `text` 是纯文本，认不出的按通用规则高亮
    pub fn from_fence(tag: &str) -> Self {
        let tag = tag.trim();
        if tag.is_empty() {
            return Self::PlainText;
        }
        Self::known(tag).unwrap_or(Self::Generic)
    }

    fn known(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "rs" | "rust" => Self::Rust,
            "ts" | "tsx" | "typescript" => Self::TypeScript,
            "js" | "jsx" | "mjs" | "cjs" | "javascript" => Self::JavaScript,
            "json" | "jsonc" => Self::Json,
            "toml" | "ini" | "cfg" | "conf" => Self::Toml,
            "py" | "python" => Self::Python,
            "sql" => Self::Sql,
            "md" | "markdown" => Self::Markdown,
            "yaml" | "yml" => Self::Yaml,
            "sh" | "bash" | "zsh" | "shell" | "console" => Self::Shell,
            "xml" | "svg" | "markup" => Self::Markup,
            "style" | "scss" => Self::Style,
            "diff" | "patch" => Self::Diff,
            "c" | "h" | "cpp" | "cc" | "hpp" | "go" | "java" | "kt" | "kts" | "kotlin" | "swift" | "cs" | "dart" | "zig" => Self::Generic,
            "text" | "txt" | "plain" | "plaintext" => Self::PlainText,
            _ => return None,
        })
    }

    /// 根据文件扩展名推断语言。
    pub fn from_extension(ext: &str) -> Self {
        Self::from_name(ext.trim_start_matches('.'))
    }
}

/// 词元的种类。以后会加，`match` 时写 `_` 分支
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TokenKind {
    /// 普通标识符与空白。
    #[default]
    Plain,
    /// 普通注释。
    Comment,
    /// 文档注释（如 Rust `///` / `//!`）。
    DocComment,
    /// 声明与修饰关键字（如 `fn`、`struct`、`const`、`pub`）。
    Keyword,
    /// 控制流关键字（如 `if`、`else`、`match`、`return`、`for`、`while`、`await`）。
    ControlKeyword,
    /// 类型名与内建基础类型。
    Type,
    /// 函数与方法名。
    Function,
    /// 字符串与字符字面量。
    String,
    /// 数字与日期字面量。
    Number,
    /// 属性名、字段键名与配置键。
    Property,
    /// 宏调用、属性标记、生命周期与装饰器。
    Macro,
    /// 布尔值、空值与常量字面量。
    Constant,
    /// 运算符。
    Operator,
    /// 标点与定界符。
    Punctuation,
    /// 文档标题（Markdown 标题）。
    Heading,
    /// 配置节标题（TOML `[section]`）、标记的标签名、差异的段头。
    Section,
    /// 差异里新增的行。
    Added,
    /// 差异里删掉的行。
    Removed,
}

impl TokenKind {
    /// 全部种类，按声明的顺序
    pub const ALL: [Self; 18] = [
        Self::Plain,
        Self::Comment,
        Self::DocComment,
        Self::Keyword,
        Self::ControlKeyword,
        Self::Type,
        Self::Function,
        Self::String,
        Self::Number,
        Self::Property,
        Self::Macro,
        Self::Constant,
        Self::Operator,
        Self::Punctuation,
        Self::Heading,
        Self::Section,
        Self::Added,
        Self::Removed,
    ];
}

/// 行内单个无重叠词元片段（行内字节区间）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightSpan {
    /// 行内字节范围 `[start, end)`。
    pub range: StdRange<usize>,
    /// 词元类别。
    pub kind: TokenKind,
}

/// 跨行词法状态：决定下一行的扫描入口上下文，支撑增量脏行重算与提前收敛。以后会加，`match` 时写 `_` 分支
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LexerState {
    /// 常规代码上下文。
    #[default]
    Normal,
    /// 跨行块注释 `/* ... */`（Rust 支持嵌套层数 `depth >= 1`，其他语言恒为 1）。
    BlockComment {
        /// 注释嵌套深度。
        depth: u16,
    },
    /// Rust 跨行原始字符串 `r#"..."#`（记录起始 `#` 数量）。
    RawString {
        /// 定界符 `#` 个数。
        hashes: u8,
    },
    /// TypeScript / JavaScript 跨行反引号模板字符串 `` `...` ``。
    TemplateString,
    /// Python / TOML 跨行三引号字符串（`b'"'` 或 `b'\''`）。
    TripleQuote {
        /// 引号字节（`b'"'` 或 `b'\''`）。
        quote: u8,
    },
    /// 标记里跨行的注释 `<!-- ... -->`。
    MarkupComment,
    /// Markdown 围栏代码块（```` ``` ```` 或 `~~~`）。
    MarkdownCodeFence {
        /// 围栏符号字节（`b'`'` 或 `b'~'`）。
        marker: u8,
        /// 起始围栏重复次数。
        count: u8,
    },
}

/// 单行词法分析结果：词元片段列表 + 行尾出口状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineHighlight {
    /// 行内有序、无重叠词元片段列表。
    pub spans: Vec<HighlightSpan>,
    /// 供下一行使用的入口状态。
    pub end_state: LexerState,
}

/// 可插拔语法高亮接口：应用可实现此 trait 接入自定义语言或语义着色器。
pub trait Highlighter {
    /// 以 `start_state` 为入口状态对单行文本分词，返回本行片段及行尾出口状态。
    fn tokenize_line(&self, lang: Language, line: &str, start_state: LexerState) -> LineHighlight;
}

/// 高亮一整段代码：逐行用 [`BuiltinHighlighter`]，范围是在整段里的字节位置，片段紧挨着、盖满整段；
/// 换行算普通文字，跨行的注释、字符串里的换行跟着它们
pub fn highlight(lang: Language, code: &str) -> Vec<HighlightSpan> {
    highlight_with(&BuiltinHighlighter, lang, code)
}

/// 同 [`highlight`]，用自己的高亮器
pub fn highlight_with(highlighter: &dyn Highlighter, lang: Language, code: &str) -> Vec<HighlightSpan> {
    let mut out: Vec<HighlightSpan> = Vec::new();
    let mut state = LexerState::Normal;
    let mut offset = 0;
    let mut push = |range: StdRange<usize>, kind: TokenKind| {
        if range.is_empty() {
            return;
        }
        match out.last_mut() {
            Some(last) if last.kind == kind && last.range.end == range.start => last.range.end = range.end,
            _ => out.push(HighlightSpan { range, kind }),
        }
    };
    for raw in code.split_inclusive('\n') {
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\n').unwrap_or(line);
        let result = highlighter.tokenize_line(lang, line, state);
        // 跨行的注释、字符串里，换行跟着前面的种类，整段注释是一个片段
        let carried = if result.end_state == LexerState::Normal { TokenKind::Plain } else { result.spans.last().map_or(TokenKind::Plain, |s| s.kind) };
        let mut cursor = 0;
        for span in result.spans {
            push(offset + cursor..offset + span.range.start, TokenKind::Plain);
            push(offset + span.range.start..offset + span.range.end, span.kind);
            cursor = span.range.end;
        }
        push(offset + cursor..offset + raw.len(), if cursor == line.len() { carried } else { TokenKind::Plain });
        state = result.end_state;
        offset += raw.len();
    }
    out
}
