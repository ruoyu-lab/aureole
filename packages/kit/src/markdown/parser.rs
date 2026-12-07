//! 零依赖 Markdown 解析器：支持常见块级与行内语法，对未闭合的围栏和行内标记宽容处理（适合流式输出与实时预览）。

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

/// 递归解析的最大嵌套深度，防止极端输入栈溢出
const MAX_DEPTH: usize = 16;

/// 解析后的块级节点
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Block {
    /// 标题（1～6 级）
    Heading {
        /// 标题级别（1～6）
        level: u8,
        /// 标题内的行内节点
        inlines: Vec<Inline>,
    },
    /// 普通段落
    Paragraph(Vec<Inline>),
    /// 围栏代码块（未闭合时到文末自动收口，适配流式输出）
    Code {
        /// 围栏声明的语言标记（可能为空）
        lang: String,
        /// 代码正文
        code: String,
    },
    /// 引用块（可嵌套任意块级元素）
    Quote(Vec<Block>),
    /// 有序或无序列表（支持任务列表和嵌套）
    List {
        /// 是否为有序列表
        ordered: bool,
        /// 有序列表起始编号
        start: u64,
        /// 列表条目
        items: Vec<ListItem>,
    },
    /// 管道表格（支持左、中、右对齐）
    Table {
        /// 各列对齐方式
        alignments: Vec<TableAlign>,
        /// 表头单元格
        header: Vec<Vec<Inline>>,
        /// 表体各行单元格
        rows: Vec<Vec<Vec<Inline>>>,
    },
    /// 分割线
    ThematicBreak,
}

/// 列表里的一项
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ListItem {
    /// 任务列表的勾选状态（`None` 表示普通列表项）
    pub checked: Option<bool>,
    /// 项内的块级内容（一段文字、子列表、代码块等）
    pub blocks: Vec<Block>,
}

/// 表格列的对齐方式
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TableAlign {
    /// 左对齐
    Left,
    /// 居中对齐
    Center,
    /// 右对齐
    Right,
}

/// 解析后的行内节点
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Inline {
    /// 纯文字
    Text(String),
    /// 段落内普通换行
    SoftBreak,
    /// 硬换行（行末两个以上空格或反斜杠）
    HardBreak,
    /// 行内代码
    Code(String),
    /// 加粗
    Strong(Vec<Inline>),
    /// 斜体
    Emphasis(Vec<Inline>),
    /// 删除线
    Strikethrough(Vec<Inline>),
    /// 链接
    Link {
        /// 链接显示内容
        text: Vec<Inline>,
        /// 目标链接地址
        url: String,
    },
    /// 图片
    Image {
        /// 替代文本说明
        alt: String,
        /// 图片地址
        url: String,
    },
}

/// 带内容哈希缓存的顶层块：复用的前缀块比较与散列均为 O(1)
#[derive(Clone, Debug)]
pub(crate) struct CachedBlock {
    pub block: Rc<Block>,
    pub hash: u64,
}

impl CachedBlock {
    pub fn new(block: Block) -> Self {
        let mut h = DefaultHasher::new();
        block.hash(&mut h);
        Self { block: Rc::new(block), hash: h.finish() }
    }
}

impl PartialEq for CachedBlock {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.block, &other.block) || (self.hash == other.hash && *self.block == *other.block)
    }
}

impl Eq for CachedBlock {}

impl Hash for CachedBlock {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash.hash(state);
    }
}

/// 顶层块及其在归一化源串（仅 `\n`）中的起始字节偏移
struct TopBlock {
    cached: CachedBlock,
    start_byte: usize,
}

/// 流式/实时编辑用的增量顶层块解析缓存：
/// 当新源码与上次源码共享稳定前缀（分界块之后至少有两行已完整闭合）时，
/// 复用已闭合的前缀 `Rc<Block>` 及其哈希，仅增量解析分界点之后的尾部内容。
#[derive(Default)]
pub(crate) struct IncrementalDoc {
    prev_src: String,
    blocks: Vec<TopBlock>,
}

impl IncrementalDoc {
    /// 增量更新并返回全部顶层块及本次复用的前缀块数量；结果与全量 [`parse`] 严格等价
    pub fn update(&mut self, input: &str) -> (Vec<CachedBlock>, usize) {
        let new_src = normalize_newlines(input);
        if self.prev_src == new_src && !self.blocks.is_empty() {
            let reused = self.blocks.len();
            return (self.blocks.iter().map(|b| b.cached.clone()).collect(), reused);
        }
        let common = common_prefix_bytes(&self.prev_src, &new_src);
        let mut keep = 0usize;
        let mut cut = 0usize;
        // 块解析器最多向前看 2 行（列表跨空行前瞻与段落检测两行表格头）：
        // 若分界块起始位置之后在未变动前缀里已有至少 2 个 `\n`，则之前所有块必定与全量解析完全一致
        for (idx, top) in self.blocks.iter().enumerate() {
            if idx == 0 {
                continue;
            }
            if top.start_byte <= common && has_at_least_two_newlines(&self.prev_src.as_bytes()[top.start_byte..common]) {
                keep = idx;
                cut = top.start_byte;
            } else {
                break;
            }
        }

        let tail = parse_top_blocks(&new_src[cut..]);
        self.blocks.truncate(keep);
        self.blocks.extend(tail.into_iter().map(|(rel, block)| TopBlock { cached: CachedBlock::new(block), start_byte: cut + rel }));
        self.prev_src = new_src;
        (self.blocks.iter().map(|b| b.cached.clone()).collect(), keep)
    }
}

fn normalize_newlines(input: &str) -> String {
    if input.contains('\r') {
        input.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        input.to_owned()
    }
}

fn common_prefix_bytes(a: &str, b: &str) -> usize {
    a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count()
}

fn has_at_least_two_newlines(bytes: &[u8]) -> bool {
    let mut count = 0usize;
    for &b in bytes {
        if b == b'\n' {
            count += 1;
            if count >= 2 {
                return true;
            }
        }
    }
    false
}

fn parse_top_blocks(src: &str) -> Vec<(usize, Block)> {
    let mut lines = Vec::new();
    let mut offsets = Vec::new();
    let mut offset = 0usize;
    for line in src.split('\n') {
        lines.push(line);
        offsets.push(offset);
        offset += line.len() + 1;
    }
    let mut out = Vec::new();
    parse_blocks_at(&lines, Some(&offsets), 0, &mut out);
    out
}

/// 把 Markdown 源码解析成块列表
pub fn parse(input: &str) -> Vec<Block> {
    let normalized;
    let src = if input.contains('\r') {
        normalized = input.replace("\r\n", "\n").replace('\r', "\n");
        normalized.as_str()
    } else {
        input
    };
    let lines: Vec<&str> = src.split('\n').collect();
    parse_blocks(&lines, 0)
}

fn parse_blocks(lines: &[&str], depth: usize) -> Vec<Block> {
    let mut out = Vec::new();
    parse_blocks_at(lines, None, depth, &mut out);
    out.into_iter().map(|(_, b)| b).collect()
}

fn parse_blocks_at(lines: &[&str], offsets: Option<&[usize]>, depth: usize, blocks: &mut Vec<(usize, Block)>) {
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        if is_blank(line) {
            i += 1;
            continue;
        }
        let start = offsets.map_or(0, |o| o[i]);

        // 1. 围栏代码块（``` 或 ~~~）
        if let Some((fence_char, fence_len, indent, lang)) = parse_fence_open(line) {
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() {
                if is_fence_close(lines[i], fence_char, fence_len) {
                    i += 1;
                    break;
                }
                code_lines.push(strip_indent_spaces(lines[i], indent));
                i += 1;
            }
            blocks.push((start, Block::Code { lang, code: code_lines.join("\n") }));
            continue;
        }

        // 2. ATX 标题（# ～ ######）
        if let Some((level, content)) = parse_atx_heading(line) {
            blocks.push((start, Block::Heading { level, inlines: parse_inlines(content, depth) }));
            i += 1;
            continue;
        }

        // 3. 分割线（先于无序列表判断，避免 * * * 或 - - - 被当成列表）
        if is_thematic_break(line) {
            blocks.push((start, Block::ThematicBreak));
            i += 1;
            continue;
        }

        // 4. 引用块（>）
        if depth < MAX_DEPTH && is_blockquote_line(line) {
            let mut quoted = Vec::new();
            while i < lines.len() && is_blockquote_line(lines[i]) {
                quoted.push(strip_blockquote_prefix(lines[i]));
                i += 1;
            }
            blocks.push((start, Block::Quote(parse_blocks(&quoted, depth + 1))));
            continue;
        }

        // 5. 管道表格（表头行 + 分隔行）
        if i + 1 < lines.len()
            && let Some((alignments, header_cells)) = parse_table_header(lines[i], lines[i + 1])
        {
            let col_count = alignments.len();
            let header = header_cells.into_iter().map(|c| parse_inlines(c.trim(), depth)).collect();
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let row_line = lines[i];
                if is_blank(row_line) || !row_line.contains('|') || is_table_breaker(row_line) {
                    break;
                }
                let mut cells = split_table_row(row_line);
                cells.truncate(col_count);
                while cells.len() < col_count {
                    cells.push(String::new());
                }
                rows.push(cells.into_iter().map(|c| parse_inlines(c.trim(), depth)).collect());
                i += 1;
            }
            blocks.push((start, Block::Table { alignments, header, rows }));
            continue;
        }

        // 6. 有序 / 无序 / 任务列表
        if depth < MAX_DEPTH
            && let Some(first_marker) = parse_list_marker(line)
        {
            let ordered = first_marker.ordered;
            let start_num = first_marker.number;
            let delim = first_marker.delim;
            let mut items = Vec::new();

            while i < lines.len() {
                // 允许项之间夹空行（松散列表），只要空行后面仍是同类型列表项
                let mut probe = i;
                while probe < lines.len() && is_blank(lines[probe]) {
                    probe += 1;
                }
                if probe >= lines.len() {
                    break;
                }
                let Some(marker) = parse_list_marker(lines[probe]) else {
                    break;
                };
                if marker.ordered != ordered || (ordered && marker.delim != delim) || is_thematic_break(lines[probe]) {
                    break;
                }
                i = probe;

                let (checked, first_rest) = strip_task_prefix(marker.rest);
                let mut item_lines: Vec<&str> = vec![first_rest];
                let content_indent = marker.content_indent;
                i += 1;

                while i < lines.len() {
                    let next = lines[i];
                    if is_blank(next) {
                        // 向前看空行后是否仍有属于这一项的缩进内容
                        let mut look = i;
                        while look < lines.len() && is_blank(lines[look]) {
                            look += 1;
                        }
                        if look < lines.len() && leading_indent(lines[look]) >= content_indent {
                            while i < look {
                                item_lines.push("");
                                i += 1;
                            }
                            continue;
                        }
                        break;
                    }
                    if leading_indent(next) >= content_indent {
                        item_lines.push(strip_indent_columns(next, content_indent));
                        i += 1;
                    } else if !starts_any_block(lines, i) && !item_lines.last().is_some_and(|l| is_blank(l)) {
                        // 段落懒续行
                        item_lines.push(next.trim_start());
                        i += 1;
                    } else {
                        break;
                    }
                }

                let item_blocks = parse_blocks(&item_lines, depth + 1);
                items.push(ListItem { checked, blocks: item_blocks });
            }

            blocks.push((start, Block::List { ordered, start: start_num, items }));
            continue;
        }

        // 7. 段落：合并连续普通行，直到遇到空行或新的块级标记
        let mut para_lines = Vec::new();
        while i < lines.len() {
            let cur = lines[i];
            if is_blank(cur) {
                break;
            }
            if !para_lines.is_empty() && starts_any_block(lines, i) {
                break;
            }
            para_lines.push(cur);
            i += 1;
        }
        blocks.push((start, Block::Paragraph(parse_paragraph_lines(&para_lines, depth))));
    }
}

fn parse_paragraph_lines(lines: &[&str], depth: usize) -> Vec<Inline> {
    let mut out = Vec::new();
    for (idx, &raw) in lines.iter().enumerate() {
        let is_last = idx + 1 == lines.len();
        let trimmed_start = raw.trim_start();
        let (content, hard_break) = if !is_last {
            if let Some(without_slash) = trimmed_start.strip_suffix('\\') {
                // 确认不是转义的反斜杠（偶数个反斜杠不构成硬换行）
                let trailing_slashes = without_slash.bytes().rev().take_while(|&b| b == b'\\').count();
                if trailing_slashes % 2 == 0 {
                    (without_slash, true)
                } else {
                    (trimmed_start.trim_end(), false)
                }
            } else if trimmed_start.ends_with("  ") {
                (trimmed_start.trim_end(), true)
            } else {
                (trimmed_start.trim_end(), false)
            }
        } else {
            (trimmed_start.trim_end(), false)
        };

        out.extend(parse_inlines(content, depth));
        if !is_last {
            out.push(if hard_break { Inline::HardBreak } else { Inline::SoftBreak });
        }
    }
    merge_text_inlines(out)
}

fn starts_any_block(lines: &[&str], i: usize) -> bool {
    let line = lines[i];
    parse_fence_open(line).is_some()
        || parse_atx_heading(line).is_some()
        || is_thematic_break(line)
        || is_blockquote_line(line)
        || parse_list_marker(line).is_some()
        || (i + 1 < lines.len() && parse_table_header(line, lines[i + 1]).is_some())
}

fn is_table_breaker(line: &str) -> bool {
    parse_fence_open(line).is_some() || parse_atx_heading(line).is_some() || is_thematic_break(line) || is_blockquote_line(line)
}

fn is_blank(line: &str) -> bool {
    line.bytes().all(|b| matches!(b, b' ' | b'\t'))
}

fn leading_spaces_up_to_3(line: &str) -> Option<(usize, &str)> {
    let spaces = line.bytes().take_while(|&b| b == b' ').count();
    (spaces <= 3).then_some((spaces, &line[spaces..]))
}

fn leading_indent(line: &str) -> usize {
    let mut cols = 0;
    for b in line.bytes() {
        match b {
            b' ' => cols += 1,
            b'\t' => cols += 4 - (cols % 4),
            _ => break,
        }
    }
    cols
}

fn strip_indent_spaces(line: &str, max_spaces: usize) -> &str {
    let mut eaten = 0;
    let bytes = line.as_bytes();
    while eaten < max_spaces && eaten < bytes.len() && bytes[eaten] == b' ' {
        eaten += 1;
    }
    &line[eaten..]
}

fn strip_indent_columns(line: &str, max_cols: usize) -> &str {
    let mut cols = 0;
    let mut byte_idx = 0;
    for b in line.bytes() {
        if cols >= max_cols {
            break;
        }
        match b {
            b' ' => {
                cols += 1;
                byte_idx += 1;
            }
            b'\t' => {
                cols += 4 - (cols % 4);
                byte_idx += 1;
            }
            _ => break,
        }
    }
    &line[byte_idx..]
}

fn parse_fence_open(line: &str) -> Option<(u8, usize, usize, String)> {
    let (indent, rest) = leading_spaces_up_to_3(line)?;
    let first = *rest.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let len = rest.bytes().take_while(|&b| b == first).count();
    if len < 3 {
        return None;
    }
    let info = rest[len..].trim();
    // 反引号围栏的信息串不能再出现反引号（避免把单行 ```code``` 当成围栏）
    if first == b'`' && info.contains('`') {
        return None;
    }
    let lang = info.split(|c: char| c.is_whitespace() || c == ',').next().unwrap_or("").to_owned();
    Some((first, len, indent, lang))
}

fn is_fence_close(line: &str, fence_char: u8, min_len: usize) -> bool {
    let Some((_, rest)) = leading_spaces_up_to_3(line) else {
        return false;
    };
    let count = rest.bytes().take_while(|&b| b == fence_char).count();
    count >= min_len && rest[count..].bytes().all(|b| matches!(b, b' ' | b'\t'))
}

fn parse_atx_heading(line: &str) -> Option<(u8, &str)> {
    let (_, rest) = leading_spaces_up_to_3(line)?;
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &rest[hashes..];
    if !after.is_empty() && !after.starts_with(' ') && !after.starts_with('\t') {
        return None;
    }
    let mut content = after.trim();
    // 去掉末尾可选的封闭 # 序列（要求前面有空白，或整段全是 #）
    let without_hashes = content.trim_end_matches('#');
    if without_hashes.len() < content.len() && (without_hashes.is_empty() || without_hashes.ends_with(' ') || without_hashes.ends_with('\t')) {
        content = without_hashes.trim_end();
    }
    Some((hashes as u8, content))
}

fn is_thematic_break(line: &str) -> bool {
    let Some((_, rest)) = leading_spaces_up_to_3(line) else {
        return false;
    };
    let mut marker = None;
    let mut count = 0usize;
    for b in rest.bytes() {
        match b {
            b'-' | b'*' | b'_' => {
                if let Some(m) = marker {
                    if m != b {
                        return false;
                    }
                } else {
                    marker = Some(b);
                }
                count += 1;
            }
            b' ' | b'\t' => {}
            _ => return false,
        }
    }
    count >= 3
}

fn is_blockquote_line(line: &str) -> bool {
    leading_spaces_up_to_3(line).is_some_and(|(_, rest)| rest.starts_with('>'))
}

fn strip_blockquote_prefix(line: &str) -> &str {
    let (_, rest) = leading_spaces_up_to_3(line).unwrap_or((0, line));
    let after = rest.strip_prefix('>').unwrap_or(rest);
    after.strip_prefix(' ').unwrap_or(after)
}

struct ListMarker<'a> {
    ordered: bool,
    number: u64,
    delim: u8,
    content_indent: usize,
    rest: &'a str,
}

fn parse_list_marker(line: &str) -> Option<ListMarker<'_>> {
    let (indent, rest) = leading_spaces_up_to_3(line)?;
    let bytes = rest.as_bytes();
    let first = *bytes.first()?;

    if matches!(first, b'-' | b'*' | b'+') {
        let after = &rest[1..];
        if after.is_empty() {
            return Some(ListMarker { ordered: false, number: 0, delim: first, content_indent: indent + 2, rest: "" });
        }
        if !matches!(after.as_bytes()[0], b' ' | b'\t') {
            return None;
        }
        let gap = after.bytes().take_while(|&b| b == b' ').count().clamp(1, 4);
        let consumed = if after.as_bytes()[0] == b'\t' { 1 } else { gap };
        let content_indent = indent + 1 + if after.as_bytes()[0] == b'\t' { 2 } else { gap };
        return Some(ListMarker { ordered: false, number: 0, delim: first, content_indent, rest: &after[consumed..] });
    }

    if first.is_ascii_digit() {
        let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 || digits > 9 || digits >= bytes.len() {
            return None;
        }
        let delim = bytes[digits];
        if delim != b'.' && delim != b')' {
            return None;
        }
        let number = rest[..digits].parse::<u64>().ok()?;
        let after = &rest[digits + 1..];
        if after.is_empty() {
            return Some(ListMarker { ordered: true, number, delim, content_indent: indent + digits + 2, rest: "" });
        }
        if !matches!(after.as_bytes()[0], b' ' | b'\t') {
            return None;
        }
        let gap = after.bytes().take_while(|&b| b == b' ').count().clamp(1, 4);
        let consumed = if after.as_bytes()[0] == b'\t' { 1 } else { gap };
        let content_indent = indent + digits + 1 + if after.as_bytes()[0] == b'\t' { 2 } else { gap };
        return Some(ListMarker { ordered: true, number, delim, content_indent, rest: &after[consumed..] });
    }

    None
}

fn strip_task_prefix(line: &str) -> (Option<bool>, &str) {
    let bytes = line.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'[' && bytes[2] == b']' && matches!(bytes[1], b' ' | b'x' | b'X') {
        let checked = bytes[1] != b' ';
        if bytes.len() == 3 {
            return (Some(checked), "");
        }
        if matches!(bytes[3], b' ' | b'\t') {
            return (Some(checked), &line[4..]);
        }
    }
    (None, line)
}

fn parse_table_header(header_line: &str, delim_line: &str) -> Option<(Vec<TableAlign>, Vec<String>)> {
    if !header_line.contains('|') && !delim_line.contains('|') {
        return None;
    }
    if !delim_line.contains('-') {
        return None;
    }
    let delim_cells = split_table_row(delim_line);
    if delim_cells.is_empty() {
        return None;
    }
    let mut alignments = Vec::with_capacity(delim_cells.len());
    for cell in &delim_cells {
        let t = cell.trim();
        if t.is_empty() {
            return None;
        }
        let left = t.starts_with(':');
        let right = t.ends_with(':');
        let mid = t.strip_prefix(':').unwrap_or(t);
        let mid = mid.strip_suffix(':').unwrap_or(mid);
        if mid.is_empty() || !mid.bytes().all(|b| b == b'-') {
            return None;
        }
        alignments.push(match (left, right) {
            (true, true) => TableAlign::Center,
            (false, true) => TableAlign::Right,
            _ => TableAlign::Left,
        });
    }
    let header_cells = split_table_row(header_line);
    if header_cells.len() != alignments.len() {
        return None;
    }
    Some((alignments, header_cells))
}

/// 按未转义、不在行内代码里的 `|` 拆分表格的一行，自动去掉行首行尾可选的 `|`
fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = strip_unescaped_trailing_pipe(inner);

    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut backticks = None;
    let bytes = inner.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'|' {
            cur.push('|');
            i += 2;
            continue;
        }
        if b == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            if let Some(close) = find_closing_backticks(inner, i + ticks, ticks, &mut backticks) {
                cur.push_str(&inner[i..close + ticks]);
                i = close + ticks;
                continue;
            }
            cur.push_str(&inner[i..i + ticks]);
            i += ticks;
            continue;
        }
        if b == b'|' {
            cells.push(std::mem::take(&mut cur));
            i += 1;
            continue;
        }
        let Some(ch) = inner[i..].chars().next() else { break };
        cur.push(ch);
        i += ch.len_utf8();
    }
    cells.push(cur);
    cells
}

fn strip_unescaped_trailing_pipe(s: &str) -> &str {
    let Some(before) = s.strip_suffix('|') else {
        return s;
    };
    let slashes = before.bytes().rev().take_while(|&b| b == b'\\').count();
    if slashes % 2 == 1 { s } else { before }
}

// ---- 行内解析 ----

/// 短行内代码直接线性快扫的字节上限；超出后再按需建整段反引号索引
const BACKTICK_FAST_SCAN: usize = 64;
/// 标记 `[` 在当前切片中不存在匹配 `]` 的哨兵值
const NO_BRACKET_MATCH: usize = usize::MAX;

/// 同一层 `parse_inlines` 内的行内分隔符类型（7 种固定组合）
#[derive(Clone, Copy)]
enum DelimKind {
    Tilde2 = 0,
    Star1 = 1,
    Star2 = 2,
    Star3 = 3,
    Under1 = 4,
    Under2 = 5,
    Under3 = 6,
}

impl DelimKind {
    fn ch(self) -> u8 {
        match self {
            Self::Tilde2 => b'~',
            Self::Star1 | Self::Star2 | Self::Star3 => b'*',
            Self::Under1 | Self::Under2 | Self::Under3 => b'_',
        }
    }

    fn count(self) -> usize {
        match self {
            Self::Star1 | Self::Under1 => 1,
            Self::Tilde2 | Self::Star2 | Self::Under2 => 2,
            Self::Star3 | Self::Under3 => 3,
        }
    }
}

/// 单种行内分隔符的失败路径缓存：单次未闭合零分配，第二次起惰性建位图避免重复扫尾
#[derive(Default)]
enum DelimFail {
    #[default]
    None,
    Once(usize),
    Bits(Vec<u64>),
}

/// 按反引号游程长度分桶的起始字节索引，用于把未闭合反引号查找从 O(n) 降到 O(log k)
struct BacktickIndex {
    small: [Vec<usize>; 8],
    large: HashMap<usize, Vec<usize>>,
}

impl BacktickIndex {
    fn build(bytes: &[u8]) -> Self {
        let mut small: [Vec<usize>; 8] = Default::default();
        let mut large: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                let run = bytes[i..].iter().take_while(|&&c| c == b'`').count();
                if run <= small.len() {
                    small[run - 1].push(i);
                } else {
                    large.entry(run).or_default().push(i);
                }
                i += run;
            } else {
                i += 1;
            }
        }
        Self { small, large }
    }

    fn find(&self, start: usize, ticks: usize) -> Option<usize> {
        let list = if (1..=self.small.len()).contains(&ticks) {
            &self.small[ticks - 1]
        } else {
            self.large.get(&ticks)?
        };
        let idx = list.partition_point(|&p| p < start);
        list.get(idx).copied()
    }
}

/// 单次 `parse_inlines` 调用的私有扫描缓存（递归子串各自独立，绝不跨切片共享）
#[derive(Default)]
struct InlineCache {
    backticks: Option<BacktickIndex>,
    delim_run: (u8, usize, usize),
    delim_fail: [DelimFail; 7],
    bracket_matches: HashMap<usize, usize>,
    angle_dest_fail_until: usize,
    failed_plain_dest: HashSet<usize>,
}

impl InlineCache {
    /// 获取从 `i` 开始连续 `ch` 游程的结束位置，缓存避免对长串同类符号逐字符重复扫尾
    fn delim_run_end(&mut self, bytes: &[u8], i: usize, ch: u8) -> usize {
        let (cached_ch, start, end) = self.delim_run;
        if cached_ch == ch && i >= start && i < end {
            return end;
        }
        let run = bytes[i..].iter().take_while(|&&c| c == ch).count();
        let end = i + run;
        self.delim_run = (ch, i, end);
        end
    }
}

#[inline]
fn bit_get(bits: &[u64], idx: usize) -> bool {
    bits.get(idx >> 6).is_some_and(|w| (w & (1u64 << (idx & 63))) != 0)
}

#[inline]
fn bit_set(bits: &mut [u64], idx: usize) {
    if let Some(w) = bits.get_mut(idx >> 6) {
        *w |= 1u64 << (idx & 63);
    }
}

fn parse_inlines(input: &str, depth: usize) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut cache = InlineCache::default();
    let bytes = input.as_bytes();
    let mut i = 0;

    let flush = |plain: &mut String, out: &mut Vec<Inline>| {
        if !plain.is_empty() {
            out.push(Inline::Text(std::mem::take(plain)));
        }
    };

    while i < bytes.len() {
        let b = bytes[i];

        // 1. 反斜杠转义
        if b == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next == b'\n' {
                flush(&mut plain, &mut out);
                out.push(Inline::HardBreak);
                i += 2;
                continue;
            }
            if next.is_ascii_punctuation() {
                plain.push(next as char);
                i += 2;
                continue;
            }
        }

        // 2. 行内代码（单反引号或多反引号）
        if b == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            if let Some(close) = find_closing_backticks(input, i + ticks, ticks, &mut cache.backticks) {
                flush(&mut plain, &mut out);
                let mut code = input[i + ticks..close].replace('\n', " ");
                if code.len() >= 2 && code.starts_with(' ') && code.ends_with(' ') && code.bytes().any(|c| c != b' ') {
                    code = code[1..code.len() - 1].to_owned();
                }
                out.push(Inline::Code(code));
                i = close + ticks;
                continue;
            }
            plain.push_str(&input[i..i + ticks]);
            i += ticks;
            continue;
        }

        // 3. 图片 ![alt](url)
        if b == b'!'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'['
            && depth < MAX_DEPTH
            && let Some((alt_raw, url, next_i)) = parse_bracket_link(input, i + 1, &mut cache)
        {
            flush(&mut plain, &mut out);
            out.push(Inline::Image { alt: unescape_text(alt_raw), url });
            i = next_i;
            continue;
        }

        // 4. 链接 [label](url)
        if b == b'['
            && depth < MAX_DEPTH
            && let Some((label_raw, url, next_i)) = parse_bracket_link(input, i, &mut cache)
        {
            flush(&mut plain, &mut out);
            out.push(Inline::Link { text: parse_inlines(label_raw, depth + 1), url });
            i = next_i;
            continue;
        }

        // 5. 尖括号自动链接 <https://...> / <mailto:...>
        if b == b'<'
            && let Some((display, url, next_i)) = parse_angle_autolink(input, i)
        {
            flush(&mut plain, &mut out);
            out.push(Inline::Link { text: vec![Inline::Text(display)], url });
            i = next_i;
            continue;
        }

        // 6. 裸网址自动链接 http://... / https://...
        if b == b'h'
            && can_start_bare_url(input, i)
            && let Some((url, next_i)) = parse_bare_url(input, i)
        {
            flush(&mut plain, &mut out);
            out.push(Inline::Link { text: vec![Inline::Text(url.clone())], url });
            i = next_i;
            continue;
        }

        // 7. 删除线 ~~text~~
        if b == b'~'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'~'
            && depth < MAX_DEPTH
        {
            let run_end = cache.delim_run_end(bytes, i, b'~');
            if let Some(close) = find_closing_delim(input, i + 2, run_end, DelimKind::Tilde2, &mut cache) {
                flush(&mut plain, &mut out);
                out.push(Inline::Strikethrough(parse_inlines(&input[i + 2..close], depth + 1)));
                i = close + 2;
                continue;
            }
        }

        // 8. 粗体、斜体、粗斜体（* 和 _）
        if (b == b'*' || b == b'_') && depth < MAX_DEPTH {
            let run_end = cache.delim_run_end(bytes, i, b);
            let run = run_end - i;
            let prev_alnum = i > 0 && bytes[i - 1].is_ascii_alphanumeric();
            if !(b == b'_' && prev_alnum) {
                let (k3, k2, k1) = if b == b'*' {
                    (DelimKind::Star3, DelimKind::Star2, DelimKind::Star1)
                } else {
                    (DelimKind::Under3, DelimKind::Under2, DelimKind::Under1)
                };
                if run >= 3
                    && let Some(close) = find_closing_delim(input, i + 3, run_end, k3, &mut cache)
                {
                    flush(&mut plain, &mut out);
                    let inner = parse_inlines(&input[i + 3..close], depth + 1);
                    out.push(Inline::Strong(vec![Inline::Emphasis(inner)]));
                    i = close + 3;
                    continue;
                }
                if run >= 2
                    && let Some(close) = find_closing_delim(input, i + 2, run_end, k2, &mut cache)
                {
                    flush(&mut plain, &mut out);
                    out.push(Inline::Strong(parse_inlines(&input[i + 2..close], depth + 1)));
                    i = close + 2;
                    continue;
                }
                if run == 1
                    && let Some(close) = find_closing_delim(input, i + 1, run_end, k1, &mut cache)
                {
                    flush(&mut plain, &mut out);
                    out.push(Inline::Emphasis(parse_inlines(&input[i + 1..close], depth + 1)));
                    i = close + 1;
                    continue;
                }
            }
        }

        let Some(ch) = input[i..].chars().next() else { break };
        plain.push(ch);
        i += ch.len_utf8();
    }

    flush(&mut plain, &mut out);
    merge_text_inlines(out)
}

fn find_closing_backticks(input: &str, start: usize, ticks: usize, index: &mut Option<BacktickIndex>) -> Option<usize> {
    let bytes = input.as_bytes();
    debug_assert!(start >= bytes.len() || bytes[start] != b'`');
    if let Some(idx) = index.as_ref() {
        return idx.find(start, ticks);
    }

    let fast_end = start.saturating_add(BACKTICK_FAST_SCAN).min(bytes.len());
    let mut i = start;
    while i < fast_end {
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            if run == ticks {
                return Some(i);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    if i >= bytes.len() {
        return None;
    }

    let built = index.insert(BacktickIndex::build(bytes));
    built.find(i, ticks)
}

enum DelimStep {
    Found(usize),
    Next(usize),
}

fn step_closing_delim(input: &str, i: usize, ch: u8, count: usize, backticks: &mut Option<BacktickIndex>) -> DelimStep {
    let bytes = input.as_bytes();
    let b = bytes[i];
    if b == b'\\' && i + 1 < bytes.len() {
        return DelimStep::Next(i + 2);
    }
    if b == b'`' {
        let ticks = bytes[i..].iter().take_while(|&&c| c == b'`').count();
        if let Some(close) = find_closing_backticks(input, i + ticks, ticks, backticks) {
            return DelimStep::Next(close + ticks);
        }
        return DelimStep::Next(i + ticks);
    }
    if b == ch {
        let run = bytes[i..].iter().take_while(|&&c| c == ch).count();
        let prev_ws = input[..i].chars().next_back().is_none_or(char::is_whitespace);
        let after_idx = i + run;
        let next_alnum = after_idx < bytes.len() && bytes[after_idx].is_ascii_alphanumeric();
        let can_close = !prev_ws && !(ch == b'_' && next_alnum);

        if can_close {
            if count == 3 && run >= 3 {
                return DelimStep::Found(i + run - 3);
            }
            if count == 2 && run >= 2 {
                // 例如 `**粗体 *加斜体***`：把多余的一个 `*` 留给里面的斜体
                return DelimStep::Found(i + run - 2);
            }
            if count == 1 && (run == 1 || run == 3) {
                // 例如 `*斜体 **粗体***`：把前面两个 `*` 留给里面的粗体
                return DelimStep::Found(i + run - 1);
            }
        }
        return DelimStep::Next(i + run);
    }
    DelimStep::Next(i + 1)
}

fn mark_delim_failed_path(
    input: &str,
    mut i: usize,
    stop: usize,
    ch: u8,
    count: usize,
    backticks: &mut Option<BacktickIndex>,
    bits: &mut [u64],
) {
    let len = input.len();
    while i < stop && i < len {
        if bit_get(bits, i) {
            break;
        }
        bit_set(bits, i);
        match step_closing_delim(input, i, ch, count, backticks) {
            DelimStep::Next(next) => i = next,
            DelimStep::Found(_) => break,
        }
    }
}

/// 找与起始标记成对的结束标记，跳过转义字符和行内代码；`_` 在单词内部不匹配
///
/// `first_step` 是跳过起始处紧邻的同种分隔符后的首个检查位置（保证之后每个 `b == ch` 都满足 `i > start`）
fn find_closing_delim(input: &str, start: usize, first_step: usize, kind: DelimKind, cache: &mut InlineCache) -> Option<usize> {
    let bytes = input.as_bytes();
    if start >= bytes.len() {
        return None;
    }
    // 开始标记后面不能紧跟空白
    if input[start..].chars().next().is_some_and(char::is_whitespace) {
        return None;
    }
    if first_step >= bytes.len() {
        return None;
    }

    let ch = kind.ch();
    let count = kind.count();
    let slot = kind as usize;

    if let DelimFail::Bits(bits) = &cache.delim_fail[slot]
        && bit_get(bits, first_step)
    {
        return None;
    }

    let mut i = first_step;
    let stop = loop {
        if i >= bytes.len() {
            break bytes.len();
        }
        if let DelimFail::Bits(bits) = &cache.delim_fail[slot]
            && bit_get(bits, i)
        {
            break i;
        }
        match step_closing_delim(input, i, ch, count, &mut cache.backticks) {
            DelimStep::Found(pos) => return Some(pos),
            DelimStep::Next(next) => i = next,
        }
    };

    match &mut cache.delim_fail[slot] {
        DelimFail::None => {
            cache.delim_fail[slot] = DelimFail::Once(first_step);
        }
        DelimFail::Once(prev) => {
            let prev_start = *prev;
            let mut bits = vec![0u64; bytes.len().div_ceil(64)];
            mark_delim_failed_path(input, prev_start, bytes.len(), ch, count, &mut cache.backticks, &mut bits);
            mark_delim_failed_path(input, first_step, stop, ch, count, &mut cache.backticks, &mut bits);
            cache.delim_fail[slot] = DelimFail::Bits(bits);
        }
        DelimFail::Bits(bits) => {
            mark_delim_failed_path(input, first_step, stop, ch, count, &mut cache.backticks, bits);
        }
    }
    None
}

/// 查找与 `open_bracket` 匹配的 `]`，并在扫描嵌套或未闭合方括号时缓存沿途配对结果
fn find_closing_bracket(input: &str, open_bracket: usize, cache: &mut InlineCache) -> Option<usize> {
    if let Some(&cached) = cache.bracket_matches.get(&open_bracket) {
        return (cached != NO_BRACKET_MATCH).then_some(cached);
    }

    let bytes = input.as_bytes();
    let mut i = open_bracket + 1;
    let mut nested: Vec<usize> = Vec::new();
    let mut had_nested = false;

    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'`' => {
                let ticks = bytes[i..].iter().take_while(|&&c| c == b'`').count();
                if let Some(close) = find_closing_backticks(input, i + ticks, ticks, &mut cache.backticks) {
                    i = close + ticks;
                } else {
                    i += ticks;
                }
            }
            b'[' => {
                if let Some(&cached) = cache.bracket_matches.get(&i) {
                    if cached == NO_BRACKET_MATCH {
                        cache.bracket_matches.insert(open_bracket, NO_BRACKET_MATCH);
                        for open in nested {
                            cache.bracket_matches.insert(open, NO_BRACKET_MATCH);
                        }
                        return None;
                    }
                    i = cached + 1;
                    continue;
                }
                had_nested = true;
                nested.push(i);
                i += 1;
            }
            b']' => {
                if let Some(open) = nested.pop() {
                    cache.bracket_matches.insert(open, i);
                    i += 1;
                } else {
                    if had_nested {
                        cache.bracket_matches.insert(open_bracket, i);
                    }
                    return Some(i);
                }
            }
            _ => i += 1,
        }
    }

    cache.bracket_matches.insert(open_bracket, NO_BRACKET_MATCH);
    for open in nested {
        cache.bracket_matches.insert(open, NO_BRACKET_MATCH);
    }
    None
}

/// 解析 `[label](dest "title")`，`open_bracket` 指向 `[`
fn parse_bracket_link<'a>(input: &'a str, open_bracket: usize, cache: &mut InlineCache) -> Option<(&'a str, String, usize)> {
    let bytes = input.as_bytes();
    let close_bracket = find_closing_bracket(input, open_bracket, cache)?;
    if close_bracket + 1 >= bytes.len() || bytes[close_bracket + 1] != b'(' {
        return None;
    }

    let label = &input[open_bracket + 1..close_bracket];
    let (url, end_paren) = parse_link_destination(input, close_bracket + 2, cache)?;
    Some((label, url, end_paren + 1))
}

fn record_dest_failure(
    cache: &mut InlineCache,
    len: usize,
    angle_dest_stop: Option<usize>,
    plain_dest_start: Option<usize>,
    plain_open_parens: Vec<usize>,
) {
    if let Some(stop) = angle_dest_stop {
        cache.angle_dest_fail_until = cache.angle_dest_fail_until.max(stop);
    }
    if !plain_open_parens.is_empty() {
        if let Some(start_pos) = plain_dest_start {
            cache.failed_plain_dest.insert(start_pos);
        }
        for pos in plain_open_parens {
            if pos < len {
                cache.failed_plain_dest.insert(pos);
            }
        }
    }
}

fn parse_link_destination(input: &str, start: usize, cache: &mut InlineCache) -> Option<(String, usize)> {
    let bytes = input.as_bytes();
    let mut i = start;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }

    let url_raw;
    let mut angle_dest_stop = None;
    let mut plain_dest_start = None;
    let mut plain_open_parens: Vec<usize> = Vec::new();

    if bytes[i] == b'<' {
        i += 1;
        let url_start = i;
        if url_start < cache.angle_dest_fail_until {
            return None;
        }
        while i < bytes.len() && bytes[i] != b'>' && bytes[i] != b'\n' {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
            } else {
                i += 1;
            }
        }
        if i >= bytes.len() || bytes[i] != b'>' {
            cache.angle_dest_fail_until = cache.angle_dest_fail_until.max(i);
            return None;
        }
        angle_dest_stop = Some(i);
        url_raw = &input[url_start..i];
        i += 1;
    } else {
        let url_start = i;
        if cache.failed_plain_dest.contains(&url_start) {
            return None;
        }
        plain_dest_start = Some(url_start);
        while i < bytes.len() {
            match bytes[i] {
                b'\\' if i + 1 < bytes.len() => i += 2,
                b'(' => {
                    plain_open_parens.push(i + 1);
                    i += 1;
                }
                b')' => {
                    if plain_open_parens.is_empty() {
                        break;
                    }
                    plain_open_parens.pop();
                    i += 1;
                }
                b' ' | b'\t' | b'\n' => break,
                _ => i += 1,
            }
        }
        url_raw = &input[url_start..i];
    }

    // 跳过尾部空白和可选标题 ("..." / '...')
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
        let quote = bytes[i];
        i += 1;
        while i < bytes.len() && bytes[i] != quote {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
            } else {
                i += 1;
            }
        }
        if i >= bytes.len() {
            record_dest_failure(cache, bytes.len(), angle_dest_stop, plain_dest_start, plain_open_parens);
            return None;
        }
        i += 1;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
    }

    if i >= bytes.len() || bytes[i] != b')' {
        record_dest_failure(cache, bytes.len(), angle_dest_stop, plain_dest_start, plain_open_parens);
        return None;
    }
    Some((unescape_text(url_raw), i))
}

fn parse_angle_autolink(input: &str, start: usize) -> Option<(String, String, usize)> {
    let rest = &input[start + 1..];
    let mut close = None;
    for (idx, ch) in rest.char_indices() {
        if ch == '>' {
            close = Some(idx);
            break;
        }
        if ch == '<' || ch.is_whitespace() {
            return None;
        }
    }
    let close = close?;
    let inner = &rest[..close];
    if inner.is_empty() {
        return None;
    }
    let lower = inner.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return Some((inner.to_owned(), inner.to_owned(), start + 1 + close + 1));
    }
    if let Some(addr) = inner.strip_prefix("mailto:").or_else(|| inner.strip_prefix("MAILTO:"))
        && !addr.is_empty()
    {
        return Some((addr.to_owned(), inner.to_owned(), start + 1 + close + 1));
    }
    None
}

fn can_start_bare_url(input: &str, i: usize) -> bool {
    let rest = &input[i..];
    if !rest.starts_with("https://") && !rest.starts_with("http://") {
        return false;
    }
    if i == 0 {
        return true;
    }
    let Some(prev) = input[..i].chars().next_back() else { return true };
    !prev.is_ascii_alphanumeric() && prev != '/' && prev != ':'
}

fn parse_bare_url(input: &str, start: usize) -> Option<(String, usize)> {
    let rest = &input[start..];
    let mut end = 0;
    let (mut open_parens, mut close_parens, mut open_brackets, mut close_brackets) = (0usize, 0usize, 0usize, 0usize);
    for (idx, ch) in rest.char_indices() {
        if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'') {
            break;
        }
        match ch {
            '(' => open_parens += 1,
            ')' => close_parens += 1,
            '[' => open_brackets += 1,
            ']' => close_brackets += 1,
            _ => {}
        }
        end = idx + ch.len_utf8();
    }
    let mut slice = &rest[..end];
    // 去掉紧跟在网址后面的句子标点和不配对的右括号
    while let Some(last) = slice.chars().next_back() {
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '。' | '，' | '；' | '！' | '？' | '、' | '）' | '】') {
            slice = &slice[..slice.len() - last.len_utf8()];
        } else if last == ')' && close_parens > open_parens {
            close_parens -= 1;
            slice = &slice[..slice.len() - 1];
        } else if last == ']' && close_brackets > open_brackets {
            close_brackets -= 1;
            slice = &slice[..slice.len() - 1];
        } else {
            break;
        }
    }
    let min_len = if slice.starts_with("https://") { 9 } else { 8 };
    if slice.len() < min_len {
        return None;
    }
    Some((slice.to_owned(), start + slice.len()))
}

fn unescape_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            out.push(bytes[i + 1] as char);
            i += 2;
        } else {
            let Some(ch) = input[i..].chars().next() else { break };
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn merge_text_inlines(items: Vec<Inline>) -> Vec<Inline> {
    let mut merged: Vec<Inline> = Vec::with_capacity(items.len());
    for item in items {
        if let (Some(Inline::Text(prev)), Inline::Text(next)) = (merged.last_mut(), &item) {
            prev.push_str(next);
        } else {
            merged.push(item);
        }
    }
    merged
}
