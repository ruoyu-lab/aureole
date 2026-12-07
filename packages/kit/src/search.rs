//! 模糊匹配：命令面板用。按空格拆开，每一段都要对上；先找连着的，再找按顺序出现的。

/// 模糊匹配结果：得分越高越靠前，`marks` 是命中字符在 `label` 中的字符下标
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// 匹配得分（前缀与连续词匹配更高，别名匹配次之）
    pub score: i32,
    /// `label` 中命中的字符下标列表（升序且已去重，便于高亮渲染）
    pub marks: Vec<usize>,
}

/// `query` 里的每一段在 `label` 里，或者在 `hints`（别名、分组）里。名字对上的比别名对上的靠前；空的总是对得上
pub fn matches(query: &str, label: &str, hints: &[&str]) -> Option<Hit> {
    let label = lower(label);
    let mut all = Hit { score: 0, marks: Vec::new() };
    for word in query.split_whitespace() {
        let word = lower(word);
        match find(&word, &label) {
            Some(hit) => {
                all.score += hit.score;
                all.marks.extend(hit.marks);
            }
            // 别名里对上：分数低一截，名字上不标
            None => all.score += hints.iter().filter_map(|hint| find(&word, &lower(hint))).map(|hit| hit.score / 4).max()?,
        }
    }
    all.marks.sort_unstable();
    all.marks.dedup();
    Some(all)
}

/// 一个字一个字地变小写（和原来的字一一对应）
fn lower(s: &str) -> Vec<char> {
    s.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

fn find(word: &[char], text: &[char]) -> Option<Hit> {
    // 连着的：开头最好，一个词的开头其次
    let starts = || (0..(text.len() + 1).saturating_sub(word.len())).filter(|at| text[*at..].starts_with(word));
    if let Some(at) = starts().find(|at| is_word_start(text, *at)).or_else(|| starts().next()) {
        let score = if at == 0 { 1000 } else if is_word_start(text, at) { 800 } else { 600 };
        return Some(Hit { score: score - text.len().min(100) as i32, marks: (at..at + word.len()).collect() });
    }
    // 按顺序出现的：越紧越好
    let mut marks = Vec::with_capacity(word.len());
    let mut from = 0;
    for c in word {
        let at = from + text[from..].iter().position(|t| t == c)?;
        marks.push(at);
        from = at + 1;
    }
    let spread = marks.last()? - marks[0] + 1 - word.len();
    Some(Hit { score: 300 - (spread.min(200) as i32), marks })
}

/// 第 `at` 个字是不是一个词的开头
fn is_word_start(text: &[char], at: usize) -> bool {
    at == 0 || !text[at - 1].is_alphanumeric()
}
