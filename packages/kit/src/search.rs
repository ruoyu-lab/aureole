//! 模糊匹配：命令面板用。按空格拆开，每一段都要对上；先找连着的，再找按顺序出现的。

/// 模糊匹配结果：得分越高越靠前，`marks` 是命中字符在 `label` 中的字符下标
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// 匹配得分（前缀与连续词匹配更高，别名匹配次之）
    pub score: i32,
    /// `label` 中命中的字符下标列表（升序且已去重，便于高亮渲染）
    pub marks: Vec<usize>,
}

/// 将搜索词拆分和折叠一次，逐项匹配时复用字符缓冲区。下标始终指向原文的字符。
pub struct Query {
    words: Vec<Vec<char>>,
    label: Vec<char>,
    hint: Vec<char>,
}

fn lower(c: char) -> char {
    if c.is_ascii() { c.to_ascii_lowercase() } else { c.to_lowercase().next().unwrap_or(c) }
}

impl Query {
    /// 各段都必须命中，空搜索词匹配全部。
    pub fn new(query: &str) -> Self {
        let words = query.split_whitespace().map(|word| word.chars().map(lower).collect()).collect();
        Self { words, label: Vec::new(), hint: Vec::new() }
    }

    /// 只计算排序分数，跳过高亮下标分配。
    pub fn score(&mut self, label: &str, hints: &[&str]) -> Option<i32> {
        self.evaluate(label, hints, None)
    }

    /// 计算得分及高亮下标。别名的分数较低且不参与高亮。
    pub fn hit(&mut self, label: &str, hints: &[&str]) -> Option<Hit> {
        let mut marks = Vec::new();
        let score = self.evaluate(label, hints, Some(&mut marks))?;
        marks.sort_unstable();
        marks.dedup();
        Some(Hit { score, marks })
    }

    fn evaluate(&mut self, label: &str, hints: &[&str], mut marks: Option<&mut Vec<usize>>) -> Option<i32> {
        if self.words.is_empty() { return Some(0); }
        self.label.clear();
        self.label.extend(label.chars().map(lower));
        let mut score = 0i32;
        for word in &self.words {
            let value = if let Some(found) = find(word, &self.label, marks.as_deref_mut()) {
                found
            } else {
                hints.iter().filter(|s| !s.is_empty()).filter_map(|hint| {
                    self.hint.clear();
                    self.hint.extend(hint.chars().map(lower));
                    find(word, &self.hint, None).map(|s| s / 4)
                }).max()?
            };
            score = score.saturating_add(value);
        }
        Some(score)
    }
}

fn find(word: &[char], text: &[char], mut marks: Option<&mut Vec<usize>>) -> Option<i32> {
    if word.len() > text.len() { return None; }
    // 首字不存在时连续与模糊命中都不可能。只在候选起点比较其余字符。
    let start = text.iter().position(|&c| c == word[0])?;
    let mut contiguous = None;
    for at in start..=text.len() - word.len() {
        if text[at] == word[0] && text[at + 1..at + word.len()] == word[1..] {
            if is_word_start(text, at) {
                contiguous = Some(at);
                break;
            }
            contiguous.get_or_insert(at);
        }
    }
    if let Some(at) = contiguous {
        let score = if at == 0 { 1000 } else if is_word_start(text, at) { 800 } else { 600 };
        if let Some(marks) = marks { marks.extend(at..at + word.len()); }
        return Some(score - text.len().min(100) as i32);
    }
    // 部分匹配失败后可能改由别名命中，不能留下正文下标。
    let saved = marks.as_ref().map_or(0, |v| v.len());
    let mut first = 0;
    let mut from = 0;
    for c in word {
        let Some(offset) = text[from..].iter().position(|t| t == c) else {
            if let Some(marks) = marks { marks.truncate(saved); }
            return None;
        };
        let at = from + offset;
        if from == 0 { first = at; }
        if let Some(marks) = &mut marks { marks.push(at); }
        from = at + 1;
    }
    Some(300 - (from - first - word.len()).min(200) as i32)
}

/// 第 `at` 个字是不是一个词的开头
fn is_word_start(text: &[char], at: usize) -> bool {
    at == 0 || !text[at - 1].is_alphanumeric()
}
