//! 排版阶段的行断点和词边界迭代器：结果与 `LineSegmenter::new_for_non_complex_scripts` /
//! `WordSegmenter::new_for_non_complex_scripts` 完全一致，但不把连续 2 个以上的复杂脚本字符
//! 交给缺少模型的复杂脚本分支，避免 ICU4X 反复打出 `No segmentation model for complex script` 警告。
//!
//! 原理：ICU4X 的 `new_for_non_complex_scripts` 仅在相邻两个字符都属于 `complex_property`
//! 时才调用复杂脚本分支；在没有加载模型的情况下，该分支固定在每个同脚本子段末尾给出断点，
//! 随后规则状态机从复杂段之后重新开始。把连续复杂段切开处理后：
//! - 复杂段之前的前缀只保留该段首字符（最多单个复杂字符，绝不触发复杂分支）；
//! - 复杂段内部直接按脚本分界输出子段末尾（无堆分配、不打警告）；
//! - 复杂段之后的后缀继续交给规则状态机处理。

use icu_segmenter::iterators::{LineBreakIterator, WordBreakIterator};
use icu_segmenter::provider::{Baked, RuleBreakData};
use icu_segmenter::scaffold::Utf8;
use icu_segmenter::{LineSegmenter, WordSegmenter};

#[inline]
fn is_complex(data: &RuleBreakData<'_>, c: char) -> bool {
    if c.is_ascii() {
        return false;
    }
    data.property_table.get32(c as u32) == data.complex_property
}

#[inline]
fn is_word_complex(c: char) -> bool {
    is_complex(Baked::SINGLETON_SEGMENTER_BREAK_WORD_V1, c)
}

#[inline]
fn is_line_complex(c: char) -> bool {
    is_complex(Baked::SINGLETON_SEGMENTER_BREAK_LINE_V1, c)
}

/// 与 `icu_segmenter` 内部的复杂脚本分组一一对应，保证混合复杂脚本时的断点位置完全一致
#[derive(Clone, Copy, PartialEq, Eq)]
enum ComplexScriptKind {
    Thai,
    Lao,
    Myanmar,
    Khmer,
    ChineseOrJapanese,
    None,
}

#[inline]
fn complex_script(c: char) -> ComplexScriptKind {
    match c as u32 {
        0x0E01..=0x0E3A | 0x0E40..=0x0E4E => ComplexScriptKind::Thai,
        0x0E81
        | 0x0E82
        | 0x0E84
        | 0x0E86..=0x0E8A
        | 0x0E8C..0x0EA3
        | 0x0EA5
        | 0x0EA7..=0x0EBD
        | 0x0EC0..=0x0EC4
        | 0x0EC6
        | 0x0EC8..=0x0ECE
        | 0x0EDC..=0x0EDF => ComplexScriptKind::Lao,
        0x1000..=0x103F
        | 0x1050..=0x108F
        | 0x109A..=0x109F
        | 0xA9E0..=0xA9EF
        | 0xA9FA..=0xA9FE
        | 0xAA60..=0xAA7F => ComplexScriptKind::Myanmar,
        0x1780..=0x17D3 | 0x17D7 | 0x17DC | 0x17DD => ComplexScriptKind::Khmer,
        0x2E80..=0x2E99
        | 0x2E9B..=0x2EF3
        | 0x2F00..=0x2FD5
        | 0x3005
        | 0x3007
        | 0x3021..=0x3029
        | 0x3038..=0x303B
        | 0x3041..=0x3096
        | 0x309D..=0x309F
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xF900..=0xFA6D
        | 0xFA70..=0xFAD9
        | 0x00016FE2
        | 0x00016FE3
        | 0x00016FF0..=0x00016FF6
        | 0x0001B001..=0x0001B11F
        | 0x0001B132
        | 0x0001B150..=0x0001B152
        | 0x0001F200
        | 0x00020000..=0x0002A6DF
        | 0x0002A700..=0x0002B81D
        | 0x0002B820..=0x0002CEAD
        | 0x0002CEB0..=0x0002EBE0
        | 0x0002EBF0..=0x0002EE5D
        | 0x0002F800..=0x0002FA1D
        | 0x00030000..=0x0003134A
        | 0x00031350..=0x00033479 => ComplexScriptKind::ChineseOrJapanese,
        _ => ComplexScriptKind::None,
    }
}

/// 从 `from` 起找第一段至少 2 个连续复杂字符的范围，返回 `(段起点, 首字符字节长, 段终点)`
fn next_complex_run(text: &str, from: usize, is_complex: fn(char) -> bool) -> Option<(usize, usize, usize)> {
    let bytes = text.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        let rel = bytes[i..].iter().position(|&b| b >= 0x80)?;
        i += rel;
        let ch = text[i..].chars().next()?;
        let len = ch.len_utf8();
        if !is_complex(ch) {
            i += len;
            continue;
        }
        let run_start = i;
        let first_len = len;
        let mut count = 1usize;
        i += len;
        while i < bytes.len() {
            if bytes[i] < 0x80 {
                break;
            }
            let next = text[i..].chars().next()?;
            if !is_complex(next) {
                break;
            }
            i += next.len_utf8();
            count += 1;
        }
        if count >= 2 {
            return Some((run_start, first_len, i));
        }
    }
    None
}

/// 切开连续复杂字符段的通用断点迭代器：无连续复杂段时直接走原生迭代器
pub(super) enum SafeBreaks<'s, I> {
    Plain(I),
    Split(Box<SplitBreaks<'s, I>>),
}

pub(super) struct SplitBreaks<'s, I> {
    text: &'s str,
    base: usize,
    skip_zero: bool,
    prefix_limit: usize,
    pending_run: Option<(usize, usize)>,
    in_run: Option<(usize, usize)>,
    inner: Option<I>,
    is_complex: fn(char) -> bool,
    make_iter: fn(&'s str) -> I,
}

impl<'s, I: Iterator<Item = usize>> SafeBreaks<'s, I> {
    fn new(text: &'s str, is_complex: fn(char) -> bool, make_iter: fn(&'s str) -> I) -> Self {
        if text.is_ascii() {
            return Self::Plain(make_iter(text));
        }
        let Some((run_start, first_len, run_end)) = next_complex_run(text, 0, is_complex) else {
            return Self::Plain(make_iter(text));
        };
        // 仅把复杂段的首字符拼进前缀：最多出现单个复杂字符，不进入复杂分支，
        // 同时完整保留复杂段起点前（如左括号、ZWJ、缩写撇号）的规则上下文
        let prefix = &text[..run_start + first_len];
        Self::Split(Box::new(SplitBreaks {
            text,
            base: 0,
            skip_zero: false,
            prefix_limit: run_start,
            pending_run: Some((run_start, run_end)),
            in_run: None,
            inner: Some(make_iter(prefix)),
            is_complex,
            make_iter,
        }))
    }
}

impl<'s, I: Iterator<Item = usize>> SplitBreaks<'s, I> {
    fn start_chunk(&mut self, from: usize, skip_zero: bool) {
        self.base = from;
        self.skip_zero = skip_zero;
        if let Some((run_start, first_len, run_end)) = next_complex_run(self.text, from, self.is_complex) {
            let prefix = &self.text[from..run_start + first_len];
            self.prefix_limit = run_start;
            self.pending_run = Some((run_start, run_end));
            self.inner = Some((self.make_iter)(prefix));
        } else {
            self.prefix_limit = usize::MAX;
            self.pending_run = None;
            self.inner = Some((self.make_iter)(&self.text[from..]));
        }
    }

    fn next_break(&mut self) -> Option<usize> {
        loop {
            if let Some((cur, end)) = self.in_run {
                let slice = &self.text[cur..end];
                let mut chars = slice.char_indices();
                let (_, first) = chars.next()?;
                let kind = complex_script(first);
                let next_pos = match chars.find(|&(_, ch)| complex_script(ch) != kind) {
                    Some((offset, _)) => {
                        let pos = cur + offset;
                        self.in_run = Some((pos, end));
                        pos
                    }
                    None => {
                        self.in_run = None;
                        if end < self.text.len() {
                            self.start_chunk(end, true);
                        }
                        end
                    }
                };
                return Some(next_pos);
            }

            if let Some(inner) = self.inner.as_mut() {
                for rel in inner.by_ref() {
                    if self.skip_zero && rel == 0 {
                        self.skip_zero = false;
                        continue;
                    }
                    self.skip_zero = false;
                    let abs = self.base + rel;
                    if abs <= self.prefix_limit {
                        return Some(abs);
                    }
                    // 越过复杂段起点：丢弃前缀末尾的哨兵断点，转入复杂段本身
                    break;
                }
                self.inner = None;
                if let Some(run) = self.pending_run.take() {
                    self.in_run = Some(run);
                    continue;
                }
            }

            return None;
        }
    }
}

impl<'s, I: Iterator<Item = usize>> Iterator for SafeBreaks<'s, I> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        match self {
            Self::Plain(inner) => inner.next(),
            Self::Split(split) => split.next_break(),
        }
    }
}

pub(super) type LineBreaks<'s> = SafeBreaks<'s, LineBreakIterator<'static, 's, Utf8>>;
pub(super) type WordBreaks<'s> = SafeBreaks<'s, WordBreakIterator<'static, 's, Utf8>>;

fn make_line_iter(s: &str) -> LineBreakIterator<'static, '_, Utf8> {
    LineSegmenter::new_for_non_complex_scripts(Default::default()).segment_str(s)
}

fn make_word_iter(s: &str) -> WordBreakIterator<'static, '_, Utf8> {
    WordSegmenter::new_for_non_complex_scripts(Default::default()).segment_str(s)
}

/// 换行断点（与 `LineSegmenter::new_for_non_complex_scripts(Default::default())` 一致，不触发无模型警告）
pub(super) fn line_breaks(text: &str) -> LineBreaks<'_> {
    SafeBreaks::new(text, is_line_complex, make_line_iter)
}

/// 词边界（与 `WordSegmenter::new_for_non_complex_scripts(Default::default())` 一致，不触发无模型警告）
pub(super) fn word_breaks(text: &str) -> WordBreaks<'_> {
    SafeBreaks::new(text, is_word_complex, make_word_iter)
}
