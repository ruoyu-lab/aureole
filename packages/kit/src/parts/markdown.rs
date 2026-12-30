//! Markdown 视图（[`crate::markdown`](fn@crate::markdown)、[`crate::code_block`]）的部位与语法高亮配色。

use aureole::prelude::*;
use aureole::theme::{Metrics, Part, tone};
use aureole_highlight::{SyntaxTheme, TokenKind};

use super::{clamped_radius, inner_radius, lerp, words};

fn code_box_radius(m: &Metrics) -> f32 {
    m.radius.min(m.panel_radius).max(0.0)
}

fn code_copy_height(m: &Metrics) -> f32 {
    (lerp(m, 22.0, 26.0) * 0.5).round() * 2.0
}

fn code_header_pad(m: &Metrics) -> f32 {
    lerp(m, 3.0, 5.0).round()
}

/// 等宽字体回退序列，供围栏代码块使用
const MONO: &str = "SF Mono, Menlo, Consolas, DejaVu Sans Mono";

/// 一种词元的默认样子：颜色跟着当前外观（[`SyntaxTheme::from_theme`]，和代码编辑器同一套），粗体的字重 600。
/// 斜体在画片段时按 [`SyntaxTheme`] 加（注释、文档注释）
fn syntax(kind: TokenKind) -> Style {
    if aureole::theme::is_unstyled() { return Style::new(); }
    let style = Style::new().color(move || SyntaxTheme::from_theme().style_for(kind).color);
    if SyntaxTheme::light().style_for(kind).bold { style.font_weight(600.0) } else { style }
}

/// 整篇文档：块与块之间的纵向节奏（默认正文颜色放这里，便于引用块覆盖为次要色）
pub static ROOT: Part = Part::new("kit.markdown", |m| Style::new().min_width(0).gap(lerp(m, 10.0, 14.0)).color(tone(|p| p.text)));
/// 非首块标题上方的额外留白，拉开章节层次
pub static HEADING_TOP: Part = Part::new("kit.markdown.heading_top", |m| Style::new().margin_top(lerp(m, 6.0, 10.0)));
/// 一级标题
pub static H1: Part = Part::new("kit.markdown.h1", |m| words(lerp(m, 21.0, 26.0), 700.0).color(tone(|p| p.text)).line_height(1.3));
/// 一级标题下面的细线
pub static H1_LINE: Part = Part::new("kit.markdown.h1_line", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
/// 二级标题
pub static H2: Part = Part::new("kit.markdown.h2", |m| words(lerp(m, 17.0, 21.0), 650.0).color(tone(|p| p.text)).line_height(1.35));
/// 三级标题
pub static H3: Part = Part::new("kit.markdown.h3", |m| words(lerp(m, 15.0, 18.0), 600.0).color(tone(|p| p.text)).line_height(1.4));
/// 四级标题
pub static H4: Part = Part::new("kit.markdown.h4", |m| words(lerp(m, 14.0, 16.0), 600.0).color(tone(|p| p.text)).line_height(1.45));
/// 五级标题
pub static H5: Part = Part::new("kit.markdown.h5", |m| words(m.font_size, 600.0).color(tone(|p| p.text)).line_height(1.5));
/// 六级标题
pub static H6: Part = Part::new("kit.markdown.h6", |m| words(m.small_font_size, 600.0).color(tone(|p| p.muted)).line_height(1.5));
/// 正文段落（颜色从父容器继承：顶层是正文色，引用块里是次要色）
pub static PARAGRAPH: Part = Part::new("kit.markdown.paragraph", |m| words(m.font_size, 400.0).line_height(1.65));
/// 引用块容器：左边竖条 + 里面的块
pub static QUOTE: Part = Part::new("kit.markdown.quote", |m| Style::new().gap(lerp(m, 10.0, 14.0)).padding_y(2).min_width(0));
/// 引用块左侧的竖条
pub static QUOTE_BAR: Part = Part::new("kit.markdown.quote.bar", |_| Style::new().width(3).shrink(0).radius(1.5).background(tone(|p| p.border)));
/// 引用块里的内容列
pub static QUOTE_BODY: Part = Part::new("kit.markdown.quote.body", |m| Style::new().grow(1).min_width(0).gap(lerp(m, 6.0, 8.0)).color(tone(|p| p.muted)));
/// 列表容器
pub static LIST: Part = Part::new("kit.markdown.list", |m| Style::new().min_width(0).gap(lerp(m, 4.0, 6.0)).padding_left(lerp(m, 2.0, 4.0)));
/// 列表里的一项：左边记号、右边内容
pub static LIST_ITEM: Part = Part::new("kit.markdown.list_item", |m| Style::new().min_width(0).gap(lerp(m, 6.0, 8.0)).align(Align::Start));
/// 无序列表的圆点槽（与正文首行中心对齐）
pub static BULLET: Part = Part::new("kit.markdown.bullet", |m| {
    let h = (m.font_size * 1.65).round();
    Style::new().width(lerp(m, 14.0, 18.0)).height(h).shrink(0).align(Align::Center).justify(Justify::Center)
});
/// 有序列表的序号（等宽数字对齐）
pub static ORDER: Part = Part::new("kit.markdown.order", |m| {
    words(m.font_size, 500.0).color(tone(|p| p.muted)).line_height(1.65).tabular_numbers(true).min_width(lerp(m, 18.0, 22.0)).text_align(TextAlign::End).shrink(0)
});
/// 任务列表的方框（偶数尺寸 + 1 像素描边，确保内部对勾四边严格居中；完成时是 `selected` 状态）
pub static TASK_BOX: Part = Part::new("kit.markdown.task_box", |m| {
    let size = if m.control_height < 28.0 {
        14.0
    } else if m.control_height > 32.0 {
        18.0
    } else {
        16.0
    };
    let top = ((m.font_size * 1.65 - size) * 0.5).round().max(0.0);
    Style::new()
        .size(size, size)
        .margin_top(top)
        .shrink(0)
        .radius(clamped_radius(m.radius.min(4.0), size))
        .align(Align::Center)
        .justify(Justify::Center)
        .border(1, tone(|p| p.indicator))
        .background(tone(|p| p.surface))
        .selected(|s| s.background(tone(|p| p.accent)).border_color(tone(|p| p.accent)).color(tone(|p| p.on_accent)))
}).unstyled(|s, _| s.border(1, tone(|p| p.indicator)));
/// 任务列表方框内的对勾（偶数尺寸，与方框同心对齐）
pub static TASK_MARK: Part = Part::new("kit.markdown.task_mark", |m| {
    let mark = if m.control_height < 28.0 { 10.0 } else { 12.0 };
    Style::new().size(mark, mark).shrink(0)
});
/// 列表项右侧的内容列
pub static LIST_CONTENT: Part = Part::new("kit.markdown.list_content", |m| Style::new().grow(1).min_width(0).gap(lerp(m, 4.0, 6.0)));
/// 代码块外框
pub static CODE_BOX: Part = Part::new("kit.markdown.code_box", |m| {
    Style::new().min_width(0).radius(code_box_radius(m)).background(tone(|p| p.fill)).border(1, tone(|p| p.line)).clip(true)
});
/// 代码块顶部条：语言标签和复制按钮（复制按钮到外框上、下、右留白严格等距）
pub static CODE_HEADER: Part = Part::new("kit.markdown.code_header", |m| {
    let pad = code_header_pad(m);
    let min_h = code_copy_height(m) + 2.0 * pad;
    Style::new()
        .min_height(min_h)
        .padding_left(lerp(m, 12.0, 14.0))
        .padding_right(pad)
        .padding_y(pad)
        .gap(8)
        .align(Align::Center)
        .justify(Justify::SpaceBetween)
});
/// 代码块的语言名称
pub static CODE_LANG: Part = Part::new("kit.markdown.code_lang", |m| words(m.small_font_size, 500.0).color(tone(|p| p.muted)));
/// 代码块右上角的复制按钮（复制成功时短时进入 `selected` 状态；圆角与代码块外框同心）
pub static CODE_COPY: Part = Part::new("kit.markdown.code_copy", |m| {
    let h = code_copy_height(m);
    let pad = code_header_pad(m);
    Style::new()
        .height(h)
        .padding_x(lerp(m, 6.0, 8.0))
        .gap(4)
        .radius(inner_radius(code_box_radius(m), pad, h))
        .align(Align::Center)
        .justify(Justify::Center)
        .shrink(0)
        .color(tone(|p| p.muted))
        .font_size(m.small_font_size)
        .font_weight(500.0)
        .hovered(|s| s.background(tone(|p| p.fill_pressed)).color(tone(|p| p.text)))
        .pressed(|s| s.background(tone(|p| p.border)).color(tone(|p| p.text)))
        .selected(|s| s.color(tone(|p| p.accent_text)))
});
/// 代码块顶部条和正文之间的细线
pub static CODE_DIVIDER: Part = Part::new("kit.markdown.code_divider", |_| Style::new().height(1).shrink(0).background(tone(|p| p.line)));
/// 代码正文内边距（在横向滚动容器内部）
pub static CODE_BODY: Part = Part::new("kit.markdown.code_body", |m| {
    Style::new().min_height(lerp(m, 22.0, 26.0)).padding_x(lerp(m, 12.0, 14.0)).padding_y(lerp(m, 10.0, 12.0))
});
/// 代码正文的等宽字形
pub static CODE_TEXT: Part = Part::new("kit.markdown.code_text", |m| {
    words(lerp(m, 12.0, 13.5), 400.0).font_family(MONO).color(tone(|p| p.text)).line_height(1.55)
});
/// 语法高亮：注释
pub static SYNTAX_COMMENT: Part = Part::new("kit.markdown.syntax.comment", |_| syntax(TokenKind::Comment));
/// 语法高亮：文档注释（`///`、`//!`）
pub static SYNTAX_DOC_COMMENT: Part = Part::new("kit.markdown.syntax.doc_comment", |_| syntax(TokenKind::DocComment));
/// 语法高亮：声明和修饰的关键字（`fn`、`pub`、`struct`）
pub static SYNTAX_KEYWORD: Part = Part::new("kit.markdown.syntax.keyword", |_| syntax(TokenKind::Keyword));
/// 语法高亮：控制流的关键字（`if`、`return`、`match`）
pub static SYNTAX_CONTROL_KEYWORD: Part = Part::new("kit.markdown.syntax.control_keyword", |_| syntax(TokenKind::ControlKeyword));
/// 语法高亮：类型名
pub static SYNTAX_TYPE: Part = Part::new("kit.markdown.syntax.type", |_| syntax(TokenKind::Type));
/// 语法高亮：函数与方法名
pub static SYNTAX_FUNCTION: Part = Part::new("kit.markdown.syntax.function", |_| syntax(TokenKind::Function));
/// 语法高亮：字符串字面量
pub static SYNTAX_STRING: Part = Part::new("kit.markdown.syntax.string", |_| syntax(TokenKind::String));
/// 语法高亮：数字字面量
pub static SYNTAX_NUMBER: Part = Part::new("kit.markdown.syntax.number", |_| syntax(TokenKind::Number));
/// 语法高亮：字段、属性键、命令行选项
pub static SYNTAX_PROPERTY: Part = Part::new("kit.markdown.syntax.property", |_| syntax(TokenKind::Property));
/// 语法高亮：宏、注解、属性标记、变量引用
pub static SYNTAX_MACRO: Part = Part::new("kit.markdown.syntax.macro", |_| syntax(TokenKind::Macro));
/// 语法高亮：布尔值、空值和常量
pub static SYNTAX_CONSTANT: Part = Part::new("kit.markdown.syntax.constant", |_| syntax(TokenKind::Constant));
/// 语法高亮：运算符
pub static SYNTAX_OPERATOR: Part = Part::new("kit.markdown.syntax.operator", |_| syntax(TokenKind::Operator));
/// 语法高亮：标点
pub static SYNTAX_PUNCTUATION: Part = Part::new("kit.markdown.syntax.punctuation", |_| syntax(TokenKind::Punctuation));
/// 语法高亮：Markdown 源码里的标题
pub static SYNTAX_HEADING: Part = Part::new("kit.markdown.syntax.heading", |_| syntax(TokenKind::Heading));
/// 语法高亮：配置节头、标记的标签名、差异段头
pub static SYNTAX_SECTION: Part = Part::new("kit.markdown.syntax.section", |_| syntax(TokenKind::Section));
/// 语法高亮：差异新增行
pub static SYNTAX_ADDED: Part = Part::new("kit.markdown.syntax.added", |_| syntax(TokenKind::Added));
/// 语法高亮：差异删除行
pub static SYNTAX_REMOVED: Part = Part::new("kit.markdown.syntax.removed", |_| syntax(TokenKind::Removed));
/// 分割线
pub static RULE: Part = Part::new("kit.markdown.rule", |m| {
    let gap = lerp(m, 4.0, 6.0);
    Style::new().height(1).shrink(0).margin_top(gap).margin_bottom(gap).background(tone(|p| p.line))
}).unstyled(|s, _| s.background(tone(|p| p.border)));
/// 表格外框（用 1 像素内边距露出外框线底色，避免被单元格不透明背景盖住）
pub static TABLE: Part = Part::new("kit.markdown.table", |m| {
    Style::new().min_width(0).radius(code_box_radius(m)).padding(1).background(tone(|p| p.border)).clip(true)
});
/// 表格网格（内圆角与外框对齐，1 像素间隙露出细线作为单元格分隔线）
pub static TABLE_GRID: Part = Part::new("kit.markdown.table_grid", |m| {
    Style::new().radius(inner_radius(code_box_radius(m), 1.0, m.control_height)).gap(1).background(tone(|p| p.line)).clip(true)
});
/// 表头单元格
pub static TABLE_HEAD: Part = Part::new("kit.markdown.table_head", |m| {
    words(m.small_font_size, 600.0).color(tone(|p| p.text)).line_height(1.45).padding_x(lerp(m, 10.0, 12.0)).padding_y(lerp(m, 7.0, 9.0)).background(tone(|p| p.fill)).min_width(0)
});
/// 表格数据单元格
pub static TABLE_CELL: Part = Part::new("kit.markdown.table_cell", |m| {
    words(m.font_size, 400.0).color(tone(|p| p.text)).line_height(1.5).padding_x(lerp(m, 10.0, 12.0)).padding_y(lerp(m, 7.0, 9.0)).background(tone(|p| p.surface)).min_width(0)
});
/// 独占一段的图片容器
pub static IMAGE_FIGURE: Part = Part::new("kit.markdown.image_figure", |_| Style::new().gap(6).align(Align::Start).min_width(0));
/// 块级图片本身
pub static IMAGE: Part = Part::new("kit.markdown.image", |m| Style::new().max_width(pct(100)).radius(code_box_radius(m)).clip(true));
/// 图片下方的说明文字（来自 alt）
pub static IMAGE_CAPTION: Part = Part::new("kit.markdown.image_caption", |m| words(m.small_font_size, 400.0).color(tone(|p| p.muted)));
/// 行内图片（嵌入在富文本行内）
pub static INLINE_IMAGE: Part = Part::new("kit.markdown.inline_image", |m| {
    let h = lerp(m, 18.0, 22.0);
    Style::new().height(h).radius(clamped_radius(m.radius.min(4.0), h)).clip(true)
});
/// 未提供图片加载器或图片不可用时的占位标签
pub static IMAGE_FALLBACK: Part = Part::new("kit.markdown.image_fallback", |m| {
    let py = lerp(m, 4.0, 5.0);
    let h = m.small_font_size + py * 2.0;
    words(m.small_font_size, 400.0)
        .color(tone(|p| p.muted))
        .padding_x(lerp(m, 8.0, 10.0))
        .padding_y(py)
        .gap(6)
        .align(Align::Center)
        .radius(clamped_radius(m.radius, h))
        .background(tone(|p| p.fill))
        .border(1, tone(|p| p.line))
});
