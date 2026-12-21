//! 词元的配色

use aureole::Color;
use aureole::theme::palette;

use crate::TokenKind;

/// 单个词元类别的视觉渲染样式。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SyntaxStyle {
    /// 前景色。
    pub color: Color,
    /// 是否粗体。
    pub bold: bool,
    /// 是否斜体。
    pub italic: bool,
}

impl SyntaxStyle {
    /// 构造普通字重词元样式。
    pub const fn new(color: Color) -> Self {
        Self { color, bold: false, italic: false }
    }

    /// 设置粗体。
    pub const fn bold(mut self, enabled: bool) -> Self {
        self.bold = enabled;
        self
    }

    /// 设置斜体。
    pub const fn italic(mut self, enabled: bool) -> Self {
        self.italic = enabled;
        self
    }
}

/// 完整语法配色主题：支持从当前 Aureole [`Theme`](aureole::Theme) 自动派生浅/深色高对比配色，也可整体或局部覆写。
#[derive(Clone, Debug, PartialEq)]
pub struct SyntaxTheme {
    /// 普通正文颜色。
    pub plain: SyntaxStyle,
    /// 普通注释样式。
    pub comment: SyntaxStyle,
    /// 文档注释样式。
    pub doc_comment: SyntaxStyle,
    /// 声明关键字样式。
    pub keyword: SyntaxStyle,
    /// 控制流关键字样式。
    pub control_keyword: SyntaxStyle,
    /// 类型名样式。
    pub ty: SyntaxStyle,
    /// 函数名样式。
    pub function: SyntaxStyle,
    /// 字符串字面量样式。
    pub string: SyntaxStyle,
    /// 数字字面量样式。
    pub number: SyntaxStyle,
    /// 属性与键名样式。
    pub property: SyntaxStyle,
    /// 宏、属性标记与装饰器样式。
    pub macro_style: SyntaxStyle,
    /// 布尔/空值/常量样式。
    pub constant: SyntaxStyle,
    /// 运算符样式。
    pub operator: SyntaxStyle,
    /// 标点样式。
    pub punctuation: SyntaxStyle,
    /// 文档标题样式。
    pub heading: SyntaxStyle,
    /// 配置节标题样式。
    pub section: SyntaxStyle,
    /// 差异新增行样式。
    pub added: SyntaxStyle,
    /// 差异删除行样式。
    pub removed: SyntaxStyle,
}

impl Default for SyntaxTheme {
    fn default() -> Self {
        Self::light()
    }
}

impl SyntaxTheme {
    /// 深色背景用的配色。
    pub fn dark() -> Self {
        Self {
            plain: SyntaxStyle::new(Color::hex(0xdce3ec)),
            comment: SyntaxStyle::new(Color::hex(0x7c8a9e)).italic(true),
            doc_comment: SyntaxStyle::new(Color::hex(0x8ea3ba)).italic(true),
            keyword: SyntaxStyle::new(Color::hex(0xc792ea)).bold(true),
            control_keyword: SyntaxStyle::new(Color::hex(0xf07178)).bold(true),
            ty: SyntaxStyle::new(Color::hex(0xffcb6b)),
            function: SyntaxStyle::new(Color::hex(0x82aaff)),
            string: SyntaxStyle::new(Color::hex(0x98d88a)),
            number: SyntaxStyle::new(Color::hex(0xf78c6c)),
            property: SyntaxStyle::new(Color::hex(0x7fdbca)),
            macro_style: SyntaxStyle::new(Color::hex(0x64d2ff)),
            constant: SyntaxStyle::new(Color::hex(0xff9cac)),
            operator: SyntaxStyle::new(Color::hex(0x89ddff)),
            punctuation: SyntaxStyle::new(Color::hex(0x9aa7b8)),
            heading: SyntaxStyle::new(Color::hex(0x82aaff)).bold(true),
            section: SyntaxStyle::new(Color::hex(0xffcb6b)).bold(true),
            added: SyntaxStyle::new(Color::hex(0x7ee787)),
            removed: SyntaxStyle::new(Color::hex(0xff7b72)),
        }
    }

    /// 浅色背景用的配色。
    pub fn light() -> Self {
        Self {
            plain: SyntaxStyle::new(Color::hex(0x1e2530)),
            comment: SyntaxStyle::new(Color::hex(0x6c7788)).italic(true),
            doc_comment: SyntaxStyle::new(Color::hex(0x52657c)).italic(true),
            keyword: SyntaxStyle::new(Color::hex(0x8b2fc9)).bold(true),
            control_keyword: SyntaxStyle::new(Color::hex(0xc42847)).bold(true),
            ty: SyntaxStyle::new(Color::hex(0x9a5b00)),
            function: SyntaxStyle::new(Color::hex(0x1659c7)),
            string: SyntaxStyle::new(Color::hex(0x1b7a43)),
            number: SyntaxStyle::new(Color::hex(0xc24914)),
            property: SyntaxStyle::new(Color::hex(0x0c6b78)),
            macro_style: SyntaxStyle::new(Color::hex(0x0277bd)),
            constant: SyntaxStyle::new(Color::hex(0xb03a5b)),
            operator: SyntaxStyle::new(Color::hex(0x0e6b8a)),
            punctuation: SyntaxStyle::new(Color::hex(0x5a6577)),
            heading: SyntaxStyle::new(Color::hex(0x1659c7)).bold(true),
            section: SyntaxStyle::new(Color::hex(0x8b2fc9)).bold(true),
            added: SyntaxStyle::new(Color::hex(0x1a7f37)),
            removed: SyntaxStyle::new(Color::hex(0xcf222e)),
        }
    }

    /// 从当前活跃 Aureole [`Theme`](aureole::Theme) 响应式推导语法配色：
    /// 自动跟随浅深色背景，并将正文与函数/标题色微调呼应当前主题调色板。
    pub fn from_theme() -> Self {
        let p = palette();
        let dark = p.background.is_dark();
        let mut theme = if dark { Self::dark() } else { Self::light() };
        theme.plain = SyntaxStyle::new(p.text);
        theme.punctuation = SyntaxStyle::new(p.text.mix(p.muted, 0.55));
        theme.comment = SyntaxStyle::new(p.muted.mix(p.text, if dark { 0.14 } else { 0.08 })).italic(true);
        theme.doc_comment = SyntaxStyle::new(p.muted.mix(theme.function.color, 0.28)).italic(true);
        theme
    }

    /// 查询指定词元类别的配色与字形样式。
    #[inline]
    pub const fn style_for(&self, kind: TokenKind) -> SyntaxStyle {
        match kind {
            TokenKind::Plain => self.plain,
            TokenKind::Comment => self.comment,
            TokenKind::DocComment => self.doc_comment,
            TokenKind::Keyword => self.keyword,
            TokenKind::ControlKeyword => self.control_keyword,
            TokenKind::Type => self.ty,
            TokenKind::Function => self.function,
            TokenKind::String => self.string,
            TokenKind::Number => self.number,
            TokenKind::Property => self.property,
            TokenKind::Macro => self.macro_style,
            TokenKind::Constant => self.constant,
            TokenKind::Operator => self.operator,
            TokenKind::Punctuation => self.punctuation,
            TokenKind::Heading => self.heading,
            TokenKind::Section => self.section,
            TokenKind::Added => self.added,
            TokenKind::Removed => self.removed,
        }
    }
}
