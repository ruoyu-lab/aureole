//! Markdown 视图：把 Markdown 渲染成原生排版元素，零第三方依赖，样式全走 [`crate::parts::markdown`]。
//!
//! - 静态文档和实时 / 流式内容用同一个入口 [`markdown`]：传 `&str` / `String` 时直接建树，
//!   传信号或闭包时按块增量 diff（前面没变的段落、代码块、表格不重建，复制状态和选区不丢）。
//! - 默认开启跨块文本选择（`selection_root`），可拖动跨段落 / 列表 / 表格 / 代码块选字并用 ⌘C / Ctrl+C 复制。
//! - 围栏代码块支持横向滚动与一键复制按钮（带短暂的“已复制”对勾反馈）。

/// 代码块的语法高亮：和代码编辑器共用的 [`aureole_highlight`]
pub use aureole_highlight as highlight;
pub mod parser;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use aureole::host::{DragOutRequest, HostWindow, RenderFrame, TreeUpdate, WindowHost, WindowTree};
use aureole::kinds::{AvailableSpace, MeasureContext, PaintContext, StyleContext};
use aureole::prelude::*;
use aureole::property::Dirty;
use aureole::theme::{Part, palette, tone};
use aureole::{Cursor, ElementKind, Fill, ImageFit, ImageSource, ImeRequest, InlineAlign, Prop, Scope, TextAlign, Track, Tracks, after, clipboard, memo, open_url, rich_text, scroll_x, span, untracked};

use crate::glyphs;
use crate::parts::markdown as part;
use aureole_highlight::{Language, SyntaxTheme, TokenKind};
use parser::{Block, CachedBlock, IncrementalDoc, Inline, ListItem, TableAlign};

/// 链接回调
type LinkHandler = Rc<dyn Fn(&str)>;
/// 复制回调
type CopyHandler = Rc<dyn Fn(&str)>;
/// 图片来源解析器
type ImageResolver = Rc<dyn Fn(&str) -> Option<ImageSource>>;

/// Markdown 与代码块各子部位的局部样式覆写
#[derive(Clone, Default)]
struct MarkdownStyles {
    heading: Style,
    paragraph: Style,
    quote: Style,
    list: Style,
    code_box: Style,
    code_header: Style,
    code_lang: Style,
    code_copy: Style,
    code_body: Style,
    code_text: Style,
    table: Style,
    rule: Style,
    image: Style,
}

/// 渲染期共享的配置（克隆成本只是几个 `Rc` 引用计数与共享的惰性高亮色缓存）
#[derive(Clone)]
struct Config {
    on_link: Option<LinkHandler>,
    on_copy: Option<CopyHandler>,
    image: Option<ImageResolver>,
    copy_button: bool,
    code_header: bool,
    styles: MarkdownStyles,
    /// 整个 Markdown / CodeBlock 实例共用的惰性语法配色缓存（同一主题下只探测一次，不随代码块重建反复创建临时树）
    syntax: Option<Memo<[ResolvedSyntax; SYNTAX_COUNT]>>,
}

fn shared_syntax_memo(code_text_style: &Style) -> Option<Memo<[ResolvedSyntax; SYNTAX_COUNT]>> {
    let syntax_styles: [Style; SYNTAX_COUNT] = SYNTAX_PARTS.map(|p| p.style());
    // 没有任何词元样式时按普通代码正文排版，省掉分词和临时探测树。用户改写某个部位会重新启用高亮。
    if syntax_styles.iter().all(Style::is_empty) {
        return None;
    }
    let base_for_probe = part::CODE_TEXT.style().extend(code_text_style);
    Some(memo(move || {
        let _ = palette();
        probe_syntax_styles(&base_for_probe, &syntax_styles)
    }))
}

/// Markdown 视图，[`markdown`] 建
pub struct Markdown {
    source: Prop<String>,
    selectable: bool,
    copy_button: bool,
    code_header: bool,
    on_link: Option<LinkHandler>,
    on_copy: Option<CopyHandler>,
    image: Option<ImageResolver>,
    styles: MarkdownStyles,
    after: crate::ElementCalls,
}

/// 渲染一段 Markdown 内容：支持标题、段落、粗体/斜体/删除线、行内代码、链接与自动链接、图片、
/// 引用块、有序/无序/任务列表（含嵌套）、管道表格（含列对齐）、围栏代码块（带复制按钮）和分割线。
///
/// 传入静态字符串时一次建好；传入信号或闭包时自动按块增量更新，适合笔记实时预览和流式输出。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// let doc = signal("# 欢迎\n\n支持 **加粗**、`行内代码` 与 [链接](https://example.com)。".to_owned());
/// page("文档").child(markdown(doc).on_link_click(|url| toast(format!("打开 {url}"))));
/// ```
pub fn markdown<S: Into<String> + 'static>(source: impl IntoProp<S>) -> Markdown {
    Markdown {
        source: crate::text_prop(source),
        selectable: true,
        copy_button: true,
        code_header: true,
        on_link: None,
        on_copy: None,
        image: None,
        styles: MarkdownStyles::default(),
        after: Vec::new(),
    }
}

impl Markdown {
    /// 是否允许跨段落拖动选中并复制（默认 `true`）
    pub fn selectable(mut self, selectable: bool) -> Self {
        self.selectable = selectable;
        self
    }

    /// 是否在围栏代码块顶部显示一键复制按钮（默认 `true`）
    pub fn show_copy_button(mut self, show: bool) -> Self {
        self.copy_button = show;
        self
    }

    /// 是否显示代码块顶部写着语言名、放着复制按钮的那一条（默认 `true`）；浮层里地方小，只要代码时关掉
    pub fn show_code_header(mut self, show: bool) -> Self {
        self.code_header = show;
        self
    }

    /// 点击链接时调用，参数是链接地址；不设时默认用系统打开安全协议（`http://`、`https://`、`mailto:`）的链接
    pub fn on_link_click(mut self, handler: impl Fn(&str) + 'static) -> Self {
        self.on_link = Some(Rc::new(handler));
        self
    }

    /// 点击代码块的复制按钮后调用（内容已写入系统剪贴板），参数是复制出来的代码文本
    pub fn on_copy(mut self, handler: impl Fn(&str) + 'static) -> Self {
        self.on_copy = Some(Rc::new(handler));
        self
    }

    /// 按图片地址解析成 [`ImageSource`]；返回 `None` 或未设置时显示带图标的占位标签（不会擅自读取任意本地路径）
    pub fn image(mut self, resolver: impl Fn(&str) -> Option<ImageSource> + 'static) -> Self {
        self.image = Some(Rc::new(resolver));
        self
    }

    /// 覆写各级标题样式
    pub fn heading_style(mut self, style: &Style) -> Self {
        self.styles.heading = self.styles.heading.extend(style);
        self
    }

    /// 覆写正文段落样式
    pub fn paragraph_style(mut self, style: &Style) -> Self {
        self.styles.paragraph = self.styles.paragraph.extend(style);
        self
    }

    /// 覆写引用块外框样式
    pub fn quote_style(mut self, style: &Style) -> Self {
        self.styles.quote = self.styles.quote.extend(style);
        self
    }

    /// 覆写列表容器样式
    pub fn list_style(mut self, style: &Style) -> Self {
        self.styles.list = self.styles.list.extend(style);
        self
    }

    /// 覆写围栏代码块外框样式
    pub fn code_box_style(mut self, style: &Style) -> Self {
        self.styles.code_box = self.styles.code_box.extend(style);
        self
    }

    /// 覆写围栏代码块顶部栏样式
    pub fn code_header_style(mut self, style: &Style) -> Self {
        self.styles.code_header = self.styles.code_header.extend(style);
        self
    }

    /// 覆写围栏代码块语言标签样式
    pub fn code_lang_style(mut self, style: &Style) -> Self {
        self.styles.code_lang = self.styles.code_lang.extend(style);
        self
    }

    /// 覆写围栏代码块复制按钮样式
    pub fn code_copy_style(mut self, style: &Style) -> Self {
        self.styles.code_copy = self.styles.code_copy.extend(style);
        self
    }

    /// 覆写围栏代码块内容区样式
    pub fn code_body_style(mut self, style: &Style) -> Self {
        self.styles.code_body = self.styles.code_body.extend(style);
        self
    }

    /// 覆写围栏代码块文字基础样式
    pub fn code_text_style(mut self, style: &Style) -> Self {
        self.styles.code_text = self.styles.code_text.extend(style);
        self
    }

    /// 覆写表格外框样式
    pub fn table_style(mut self, style: &Style) -> Self {
        self.styles.table = self.styles.table.extend(style);
        self
    }

    /// 覆写水平分割线样式
    pub fn rule_style(mut self, style: &Style) -> Self {
        self.styles.rule = self.styles.rule.extend(style);
        self
    }

    /// 覆写图片元素样式
    pub fn image_style(mut self, style: &Style) -> Self {
        self.styles.image = self.styles.image.extend(style);
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`
    pub fn build(self) -> Element {
        let Markdown { source, selectable, copy_button, code_header, on_link, on_copy, image, styles, after } = self;
        let syntax = shared_syntax_memo(&styles.code_text);
        let cfg = Config { on_link, on_copy, image, copy_button, code_header, styles, syntax };

        let mut root = column().style(&part::ROOT.style()).name("markdown").accessibility_role(Role::Document);
        if selectable {
            root = root.selection_root(true);
        }

        root = match source {
            Prop::Static(src) => {
                let blocks = parser::parse(&src);
                root.children(blocks.into_iter().enumerate().map(|(i, b)| render_block(&b, i == 0, 0, &cfg)))
            }
            Prop::Dynamic(read) => {
                let cfg_render = cfg.clone();
                let doc = RefCell::new(IncrementalDoc::default());
                root.each(
                    move || {
                        let src = read();
                        let (blocks, _) = doc.borrow_mut().update(&src);
                        keyed_blocks(blocks)
                    },
                    |item| item.clone(),
                    move |(is_first, block, _)| render_block(&block.block, is_first, 0, &cfg_render),
                )
            }
        };

        after.into_iter().fold(root, |el, f| f(el))
    }
}

impl View for Markdown {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Markdown);

/// 独立代码块视图，[`code_block`] 建。直接复用 Markdown 视图的零依赖高亮器、横向滚动与复制按钮
pub struct CodeBlock {
    lang: Prop<String>,
    source: Prop<String>,
    copy_button: bool,
    code_header: bool,
    on_copy: Option<CopyHandler>,
    selectable: bool,
    styles: MarkdownStyles,
    after: crate::ElementCalls,
}

/// 独立展示一段带语法高亮与复制按钮的代码块（`lang` 与 `source` 均支持静态字符串或响应式信号/闭包）
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// code_block("json", "{\n  \"ok\": true\n}").on_copy(|_| toast("已复制"));
/// ```
pub fn code_block<L: Into<String> + 'static, S: Into<String> + 'static>(lang: impl IntoProp<L>, source: impl IntoProp<S>) -> CodeBlock {
    CodeBlock {
        lang: crate::text_prop(lang),
        source: crate::text_prop(source),
        copy_button: true,
        code_header: true,
        on_copy: None,
        selectable: true,
        styles: MarkdownStyles::default(),
        after: Vec::new(),
    }
}

impl CodeBlock {
    /// 是否显示右上角「复制」按钮（默认 `true`）
    pub fn show_copy_button(mut self, show: bool) -> Self {
        self.copy_button = show;
        self
    }

    /// 是否显示顶部写着语言名、放着复制按钮的那一条（默认 `true`）；浮层里地方小，只要代码时关掉
    pub fn show_code_header(mut self, show: bool) -> Self {
        self.code_header = show;
        self
    }

    /// 点「复制」并写入剪贴板后回调（拿到代码全文）
    pub fn on_copy(mut self, handler: impl Fn(&str) + 'static) -> Self {
        self.on_copy = Some(Rc::new(handler));
        self
    }

    /// 是否允许拖选代码正文（默认 `true`）
    pub fn selectable(mut self, selectable: bool) -> Self {
        self.selectable = selectable;
        self
    }

    /// 覆写代码块外框容器样式
    pub fn box_style(mut self, style: &Style) -> Self {
        self.styles.code_box = self.styles.code_box.extend(style);
        self
    }

    /// 覆写代码块顶部栏样式
    pub fn header_style(mut self, style: &Style) -> Self {
        self.styles.code_header = self.styles.code_header.extend(style);
        self
    }

    /// 覆写语言标签文字样式
    pub fn lang_style(mut self, style: &Style) -> Self {
        self.styles.code_lang = self.styles.code_lang.extend(style);
        self
    }

    /// 覆写右上角复制按钮样式
    pub fn copy_style(mut self, style: &Style) -> Self {
        self.styles.code_copy = self.styles.code_copy.extend(style);
        self
    }

    /// 覆写代码内容区容器样式
    pub fn body_style(mut self, style: &Style) -> Self {
        self.styles.code_body = self.styles.code_body.extend(style);
        self
    }

    /// 覆写代码正文基础文字样式
    pub fn text_style(mut self, style: &Style) -> Self {
        self.styles.code_text = self.styles.code_text.extend(style);
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`
    pub fn build(self) -> Element {
        let CodeBlock { lang, source, copy_button, code_header, on_copy, selectable, styles, after } = self;
        let syntax = shared_syntax_memo(&styles.code_text);
        let cfg = Rc::new(Config { on_link: None, image: None, on_copy, copy_button, code_header, styles, syntax });
        let body = match (lang, source) {
            (Prop::Static(l), Prop::Static(s)) => render_code_block(&l, &s, &cfg),
            (lang, source) => {
                let lang_fn = crate::shared_text(lang);
                let src_fn = crate::shared_text(source);
                column().min_width(0).child_keyed(
                    move || (lang_fn(), src_fn()),
                    move |(l, s)| render_code_block(&l, &s, &cfg),
                )
            }
        };
        let el = if selectable { body.selection_root(true) } else { body };
        after.into_iter().fold(el, |el, f| f(el))
    }
}

impl View for CodeBlock {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] CodeBlock);

/// 为每个顶层块生成唯一且稳定的键 `(是否首块, 缓存块, 同内容出现次序)`：
/// 流式追加或局部编辑时，未变的块复用 `Rc<Block>` 与预计算哈希，键比较与散列均为 O(1)，节点不重建也不丢交互状态。
fn keyed_blocks(blocks: Vec<CachedBlock>) -> Vec<(bool, CachedBlock, usize)> {
    let mut seen: HashMap<(bool, CachedBlock), usize> = HashMap::with_capacity(blocks.len());
    blocks
        .into_iter()
        .enumerate()
        .map(|(i, block)| {
            let is_first = i == 0;
            let ord = seen.entry((is_first, block.clone())).or_insert(0);
            let current = *ord;
            *ord += 1;
            (is_first, block, current)
        })
        .collect()
}

/// 渲染单个块级节点；`list_depth` 用于嵌套无序列表切换圆点样式
fn render_block(block: &Block, is_first: bool, list_depth: usize, cfg: &Config) -> Element {
    match block {
        Block::Heading { level, inlines } => render_heading(*level, inlines, is_first, cfg),
        Block::Paragraph(inlines) => render_paragraph(inlines, cfg),
        Block::Code { lang, code } => render_code_block(lang, code, cfg),
        Block::Quote(blocks) => render_blockquote(blocks, list_depth, cfg),
        Block::List { ordered, start, items } => render_list(*ordered, *start, items, list_depth, cfg),
        Block::Table { alignments, header, rows } => render_table(alignments, header, rows, cfg),
        Block::ThematicBreak => rect().style(&part::RULE.style()).style(&cfg.styles.rule).name("markdown:rule"),
    }
}

fn render_heading(level: u8, inlines: &[Inline], is_first: bool, cfg: &Config) -> Element {
    let (heading_part, base_weight) = match level {
        1 => (&part::H1, 700.0),
        2 => (&part::H2, 650.0),
        3 => (&part::H3, 600.0),
        4 => (&part::H4, 600.0),
        5 => (&part::H5, 600.0),
        _ => (&part::H6, 600.0),
    };
    let mut heading = render_inlines(inlines, base_weight, cfg)
        .style(&heading_part.style())
        .style(&cfg.styles.heading)
        .name(format!("markdown:h{level}"))
        .accessibility_role(Role::Heading);
    if level == 1 {
        let mut wrap = column().gap(6).min_width(0).child(heading).child(rect().style(&part::H1_LINE.style()));
        if !is_first {
            wrap = wrap.style(&part::HEADING_TOP.style());
        }
        return wrap;
    }
    if !is_first {
        heading = heading.style(&part::HEADING_TOP.style());
    }
    heading
}

fn render_paragraph(inlines: &[Inline], cfg: &Config) -> Element {
    // 独占一段的图片按块级图幅呈现（可选配说明文字）
    if let [Inline::Image { alt, url }] = inlines {
        return render_block_image(alt, url, cfg);
    }
    render_inlines(inlines, 400.0, cfg).style(&part::PARAGRAPH.style()).style(&cfg.styles.paragraph).name("markdown:paragraph")
}

fn render_block_image(alt: &str, url: &str, cfg: &Config) -> Element {
    let label = if alt.is_empty() { url } else { alt };
    if let Some(source) = cfg.image.as_ref().and_then(|resolve| resolve(url)) {
        let mut figure = column()
            .style(&part::IMAGE_FIGURE.style())
            .child(image(source).style(&part::IMAGE.style()).style(&cfg.styles.image).fit(ImageFit::Contain).accessibility_name(label.to_owned()));
        if !alt.is_empty() {
            figure = figure.child(text(alt.to_owned()).style(&part::IMAGE_CAPTION.style()));
        }
        return figure;
    }
    let fallback_label = label.to_owned();
    let chip = row()
        .style(&part::IMAGE_FALLBACK.style())
        .style(&cfg.styles.image)
        .name("markdown:image_fallback")
        .accessibility_name(move || crate::texts::with_kit_texts(|t| t.format_image_fallback(&fallback_label)))
        .child(glyphs::image(14.0))
        .child(text(label.to_owned()));
    row().child(chip)
}

fn render_inline_image(alt: &str, url: &str, cfg: &Config) -> Element {
    let label = if alt.is_empty() { url } else { alt };
    if let Some(source) = cfg.image.as_ref().and_then(|resolve| resolve(url)) {
        return image(source)
            .style(&part::INLINE_IMAGE.style())
            .style(&cfg.styles.image)
            .fit(ImageFit::Contain)
            .inline_align(InlineAlign::Center)
            .accessibility_name(label.to_owned());
    }
    let fallback_label = label.to_owned();
    row()
        .style(&part::IMAGE_FALLBACK.style())
        .style(&cfg.styles.image)
        .inline_align(InlineAlign::Center)
        .accessibility_name(move || crate::texts::with_kit_texts(|t| t.format_image_fallback(&fallback_label)))
        .child(glyphs::image(12.0))
        .child(text(label.to_owned()))
}

fn render_code_block(lang: &str, code: &str, cfg: &Config) -> Element {
    let mut box_el = column().style(&part::CODE_BOX.style()).style(&cfg.styles.code_box).name("markdown:code");

    if cfg.code_header && (!lang.is_empty() || cfg.copy_button) {
        let mut header = row().style(&part::CODE_HEADER.style()).style(&cfg.styles.code_header);
        header = if lang.is_empty() {
            header.child(rect().grow(1))
        } else {
            header.child(text(lang.to_owned()).style(&part::CODE_LANG.style()).style(&cfg.styles.code_lang).name("markdown:code_lang"))
        };

        if cfg.copy_button {
            let copied = signal(false);
            let serial = signal(0u64);
            let payload = code.to_owned();
            let on_copy = cfg.on_copy.clone();
            let copy_states = States::new().selected(move || copied.get());
            let copy_btn = row()
                .style_with(&part::CODE_COPY.style(), &copy_states)
                .style_with(&cfg.styles.code_copy, &copy_states)
                .name("markdown:copy")
                .focusable(true)
                .accessibility_role(Role::Button)
                .accessibility_name(|| crate::texts::with_kit_texts(|t| t.copy_code.clone()))
                .child_keyed(
                    move || copied.get(),
                    |done| {
                        if done {
                            row()
                                .gap(4)
                                .align(Align::Center)
                                .child(glyphs::check_small(12.0))
                                .child(text(|| crate::texts::with_kit_texts(|t| t.copied.clone())).name("markdown:copy_label"))
                        } else {
                            row()
                                .gap(4)
                                .align(Align::Center)
                                .child(glyphs::copy(12.0))
                                .child(text(|| crate::texts::with_kit_texts(|t| t.copy.clone())).name("markdown:copy_label"))
                        }
                    },
                )
                .on_click(move || {
                    let _ = clipboard::write_text(payload.clone());
                    if let Some(cb) = &on_copy {
                        cb(&payload);
                    }
                    let next = serial.get_untracked().wrapping_add(1);
                    serial.set(next);
                    copied.set(true);
                    after(Duration::from_millis(1500), move || {
                        if serial.get_untracked() == next {
                            copied.set(false);
                        }
                    });
                });
            header = header.child(copy_btn);
        }

        box_el = box_el.child(header).child(rect().style(&part::CODE_DIVIDER.style()));
    }

    let body = column()
        .style(&part::CODE_BODY.style())
        .style(&cfg.styles.code_body)
        .shrink(0)
        .child(render_code_content(lang, code, &cfg.styles.code_text, cfg.syntax));
    box_el.child(scroll_x(body))
}

/// 有部位的词元种类（普通文字没有），下标和 [`syntax_index`] 一一对应
const SYNTAX_COUNT: usize = 17;

/// 每种词元对应的公开部位
const SYNTAX_PARTS: [&Part; SYNTAX_COUNT] = [
    &part::SYNTAX_COMMENT,
    &part::SYNTAX_DOC_COMMENT,
    &part::SYNTAX_KEYWORD,
    &part::SYNTAX_CONTROL_KEYWORD,
    &part::SYNTAX_TYPE,
    &part::SYNTAX_FUNCTION,
    &part::SYNTAX_STRING,
    &part::SYNTAX_NUMBER,
    &part::SYNTAX_PROPERTY,
    &part::SYNTAX_MACRO,
    &part::SYNTAX_CONSTANT,
    &part::SYNTAX_OPERATOR,
    &part::SYNTAX_PUNCTUATION,
    &part::SYNTAX_HEADING,
    &part::SYNTAX_SECTION,
    &part::SYNTAX_ADDED,
    &part::SYNTAX_REMOVED,
];

/// 词元在 [`SYNTAX_PARTS`] 里的下标：普通文字和以后新加、还没有部位的种类没有
fn syntax_index(kind: TokenKind) -> Option<usize> {
    Some(match kind {
        TokenKind::Comment => 0,
        TokenKind::DocComment => 1,
        TokenKind::Keyword => 2,
        TokenKind::ControlKeyword => 3,
        TokenKind::Type => 4,
        TokenKind::Function => 5,
        TokenKind::String => 6,
        TokenKind::Number => 7,
        TokenKind::Property => 8,
        TokenKind::Macro => 9,
        TokenKind::Constant => 10,
        TokenKind::Operator => 11,
        TokenKind::Punctuation => 12,
        TokenKind::Heading => 13,
        TokenKind::Section => 14,
        TokenKind::Added => 15,
        TokenKind::Removed => 16,
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq)]
struct ResolvedSyntax {
    color: Color,
    weight: f32,
}

impl Default for ResolvedSyntax {
    fn default() -> Self {
        Self { color: Color::BLACK, weight: 400.0 }
    }
}

/// 轻量只读探针：把 `SYNTAX_*` 部位样式求值成实际的文字色和字重，不发射任何绘制图元
struct SyntaxProbe {
    out: Rc<Cell<ResolvedSyntax>>,
}

impl ElementKind for SyntaxProbe {
    fn name(&self) -> &'static str {
        "kit.markdown.syntax_probe"
    }

    fn measure(&mut self, _cx: &mut MeasureContext, _known: [Option<f32>; 2], _available: [AvailableSpace; 2]) -> [f32; 2] {
        [1.0, 1.0]
    }

    fn restyle(&mut self, cx: &StyleContext) -> Dirty {
        let mut cur = self.out.get();
        cur.weight = cx.font_weight();
        self.out.set(cur);
        Dirty::PAINT
    }

    fn paint(&mut self, cx: &mut PaintContext) {
        if let Fill::Color(color) = *cx.color() {
            let mut cur = self.out.get();
            cur.color = color;
            self.out.set(cur);
        }
    }
}

struct NoopWindow;

impl HostWindow for NoopWindow {
    fn scale_factor(&self) -> f32 {
        1.0
    }
    fn submit(&self, _now: f64, _frame: Option<RenderFrame>) {}
    fn set_ime(&self, _ime: Option<ImeRequest>) {}
    fn set_cursor(&self, _cursor: Cursor) {}
    fn accessibility(&self, _update: TreeUpdate) {}
    fn begin_drag_out(&self, request: DragOutRequest) {
        request.result.set(Some(false));
    }
    fn focus_changed(&self, _focused: bool) {}
}

fn probe_syntax_styles(base: &Style, styles: &[Style; SYNTAX_COUNT]) -> [ResolvedSyntax; SYNTAX_COUNT] {
    untracked(|| {
        let slots: [Rc<Cell<ResolvedSyntax>>; SYNTAX_COUNT] = std::array::from_fn(|_| Rc::new(Cell::new(ResolvedSyntax::default())));
        let scope = Scope::new();
        let tree = WindowTree::new([12.0, 1.0]);
        scope.run(|| {
            let mut root = row().style(base);
            for (slot, style) in slots.iter().zip(styles.iter()) {
                root = root.child(Element::from_kind(SyntaxProbe { out: Rc::clone(slot) }).style(style));
            }
            tree.mount(root);
        });
        let host = WindowHost::new(tree, NoopWindow);
        host.frame(0.0);
        scope.dispose();
        std::array::from_fn(|i| slots[i].get())
    })
}

fn render_code_content(lang: &str, code: &str, code_text_style: &Style, resolved: Option<Memo<[ResolvedSyntax; SYNTAX_COUNT]>>) -> Element {
    let plain = || text(code.to_owned()).style(&part::CODE_TEXT.style()).style(code_text_style).name("markdown:code_text").shrink(0);
    let Some(resolved) = resolved else { return plain(); };
    let tokens = highlight::highlight(Language::from_fence(lang), code);
    if tokens.is_empty() || matches!(tokens.as_slice(), [tok] if tok.kind == TokenKind::Plain) {
        return plain();
    }
    let mut rt = rich_text().style(&part::CODE_TEXT.style()).style(code_text_style).name("markdown:code_text").shrink(0);
    for tok in tokens {
        let slice = code[tok.range].to_owned();
        rt = rt.span(styled_code_span(slice, tok.kind, resolved));
    }
    rt
}

fn styled_code_span(slice: String, kind: TokenKind, resolved: Memo<[ResolvedSyntax; SYNTAX_COUNT]>) -> Span {
    let seg = span(slice);
    let Some(idx) = syntax_index(kind) else {
        return seg;
    };
    let seg = seg.color(move || resolved.get()[idx].color).font_weight(move || resolved.get()[idx].weight);
    if !aureole::theme::is_unstyled() && SyntaxTheme::light().style_for(kind).italic { seg.italic(true) } else { seg }
}

fn render_blockquote(blocks: &[Block], list_depth: usize, cfg: &Config) -> Element {
    let body = column()
        .style(&part::QUOTE_BODY.style())
        .children(blocks.iter().enumerate().map(|(i, b)| render_block(b, i == 0, list_depth, cfg)));
    row().style(&part::QUOTE.style()).style(&cfg.styles.quote).name("markdown:quote").child(rect().style(&part::QUOTE_BAR.style())).child(body)
}

fn render_list(ordered: bool, start: u64, items: &[ListItem], list_depth: usize, cfg: &Config) -> Element {
    column().style(&part::LIST.style()).style(&cfg.styles.list).accessibility_role(Role::List).children(items.iter().enumerate().map(|(idx, item)| {
        let marker = if let Some(done) = item.checked {
            let mut box_el = row()
                .style_with(&part::TASK_BOX.style(), &States::new().selected(done))
                .name("markdown:task")
                .accessibility_name(move || crate::texts::with_kit_texts(|t| if done { t.step_done.clone() } else { t.task_incomplete.clone() }));
            if done {
                box_el = box_el.child(glyphs::task_check().style(&part::TASK_MARK.style()).name("markdown:task_mark"));
            }
            box_el
        } else if ordered {
            text(format!("{}.", start + idx as u64)).style(&part::ORDER.style())
        } else {
            let dot = match list_depth {
                0 => rect().size(5.0, 5.0).radius(2.5).background(tone(|p| p.muted)),
                1 => rect().size(5.0, 5.0).radius(2.5).border(1.2, tone(|p| p.muted)),
                _ => rect().size(4.5, 4.5).radius(1.0).background(tone(|p| p.muted)),
            };
            row().style(&part::BULLET.style()).child(dot)
        };

        let content = column()
            .style(&part::LIST_CONTENT.style())
            .children(item.blocks.iter().enumerate().map(|(i, b)| render_block(b, i == 0, list_depth + 1, cfg)));

        row().style(&part::LIST_ITEM.style()).accessibility_role(Role::ListItem).child(marker).child(content)
    }))
}

fn render_table(alignments: &[TableAlign], header: &[Vec<Inline>], rows: &[Vec<Vec<Inline>>], cfg: &Config) -> Element {
    if alignments.is_empty() {
        return rect();
    }
    let cols = alignments.len() as u16;
    let mut table_grid = grid().columns(Tracks::repeat(cols, Track::min_max(0, fr(1)))).style(&part::TABLE_GRID.style());

    for (col, cell) in header.iter().enumerate() {
        let align = table_align(alignments[col]);
        let mut box_el = column().style(&part::TABLE_HEAD.style()).text_align(align);
        if !cell.is_empty() {
            box_el = box_el.child(render_inlines(cell, 600.0, cfg).text_align(align));
        }
        table_grid = table_grid.child(box_el);
    }

    for r in rows {
        for (col, &al) in alignments.iter().enumerate() {
            let align = table_align(al);
            let mut box_el = column().style(&part::TABLE_CELL.style()).text_align(align);
            if let Some(cell) = r.get(col)
                && !cell.is_empty()
            {
                box_el = box_el.child(render_inlines(cell, 400.0, cfg).text_align(align));
            }
            table_grid = table_grid.child(box_el);
        }
    }

    column().style(&part::TABLE.style()).style(&cfg.styles.table).name("markdown:table").child(table_grid)
}

fn table_align(align: TableAlign) -> TextAlign {
    match align {
        TableAlign::Left => TextAlign::Start,
        TableAlign::Center => TextAlign::Center,
        TableAlign::Right => TextAlign::End,
    }
}

/// 递归拍平行内样式时的上下文
#[derive(Clone)]
struct InlineFormat {
    bold: bool,
    italic: bool,
    strikethrough: bool,
    link: Option<String>,
    base_weight: f32,
}

fn render_inlines(inlines: &[Inline], base_weight: f32, cfg: &Config) -> Element {
    let mut rt = rich_text();
    let mut has_links = false;
    let mut last_char: Option<char> = None;
    let fmt = InlineFormat { bold: false, italic: false, strikethrough: false, link: None, base_weight };

    push_inlines(&mut rt, inlines, &fmt, cfg, &mut has_links, &mut last_char);

    if has_links {
        let on_link = cfg.on_link.clone();
        rt = rt.on_link_click(move |url: String| {
            if let Some(cb) = &on_link {
                cb(&url);
            } else if is_safe_url(&url) {
                let _ = open_url(&url);
            }
        });
    }
    rt
}

fn push_inlines(rt: &mut Element, inlines: &[Inline], fmt: &InlineFormat, cfg: &Config, has_links: &mut bool, last_char: &mut Option<char>) {
    for (idx, inline) in inlines.iter().enumerate() {
        match inline {
            Inline::Text(s) => {
                if !s.is_empty() {
                    *last_char = s.chars().next_back();
                    let seg = apply_format(span(s.clone()), fmt, has_links);
                    *rt = std::mem::take(rt).span(seg);
                }
            }
            Inline::SoftBreak => {
                // 中日韩文字之间软换行不塞多余英文空格，拉丁词之间保留空格
                let next_char = first_char_of_slice(&inlines[idx + 1..]);
                let skip_space = last_char.is_some_and(is_cjk) && next_char.is_some_and(is_cjk);
                if !skip_space {
                    *last_char = Some(' ');
                    let seg = apply_format(span(" "), fmt, has_links);
                    *rt = std::mem::take(rt).span(seg);
                }
            }
            Inline::HardBreak => {
                *last_char = Some('\n');
                let seg = apply_format(span("\n"), fmt, has_links);
                *rt = std::mem::take(rt).span(seg);
            }
            Inline::Code(code) => {
                *last_char = code.chars().next_back();
                let seg = apply_format(span(code.clone()).code(true), fmt, has_links);
                *rt = std::mem::take(rt).span(seg);
            }
            Inline::Strong(children) => {
                let mut child_fmt = fmt.clone();
                child_fmt.bold = true;
                push_inlines(rt, children, &child_fmt, cfg, has_links, last_char);
            }
            Inline::Emphasis(children) => {
                let mut child_fmt = fmt.clone();
                child_fmt.italic = true;
                push_inlines(rt, children, &child_fmt, cfg, has_links, last_char);
            }
            Inline::Strikethrough(children) => {
                let mut child_fmt = fmt.clone();
                child_fmt.strikethrough = true;
                push_inlines(rt, children, &child_fmt, cfg, has_links, last_char);
            }
            Inline::Link { text: children, url } => {
                let mut child_fmt = fmt.clone();
                child_fmt.link = Some(url.clone());
                push_inlines(rt, children, &child_fmt, cfg, has_links, last_char);
            }
            Inline::Image { alt, url } => {
                *last_char = None;
                *rt = std::mem::take(rt).inline(render_inline_image(alt, url, cfg));
            }
        }
    }
}

fn apply_format(mut seg: Span, fmt: &InlineFormat, has_links: &mut bool) -> Span {
    if fmt.bold {
        let weight = if fmt.base_weight >= 600.0 { 750.0 } else { 600.0 };
        seg = seg.font_weight(weight);
    }
    if fmt.italic {
        seg = seg.italic(true);
    }
    if fmt.strikethrough {
        seg = seg.strikethrough(true);
    }
    if let Some(url) = &fmt.link {
        *has_links = true;
        seg = seg.link(url.clone());
    }
    seg
}

fn first_char_of_slice(inlines: &[Inline]) -> Option<char> {
    for item in inlines {
        match item {
            Inline::Text(s) | Inline::Code(s) => {
                if let Some(ch) = s.chars().next() {
                    return Some(ch);
                }
            }
            Inline::Strong(c) | Inline::Emphasis(c) | Inline::Strikethrough(c) | Inline::Link { text: c, .. } => {
                if let Some(ch) = first_char_of_slice(c) {
                    return Some(ch);
                }
            }
            Inline::SoftBreak | Inline::HardBreak | Inline::Image { .. } => return None,
        }
    }
    None
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F // CJK 标点
        | 0x3040..=0x30FF // 假名
        | 0x3400..=0x4DBF // 扩展 A
        | 0x4E00..=0x9FFF // 常用汉字
        | 0xAC00..=0xD7AF // 谚文
        | 0xF900..=0xFAFF // 兼容汉字
        | 0xFF00..=0xFFEF // 全角符号
    )
}

/// 默认直接交给系统打开的安全协议，防止 Markdown 里的异常协议被意外执行
fn is_safe_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
}
