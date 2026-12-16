//! 换行和测量只依赖字体、画面尺寸和排版参数。位置、颜色、淡入淡出和高亮由绘制阶段处理。
use super::*;
use unicode_segmentation::UnicodeSegmentation;

#[derive(PartialEq)]
pub(super) struct Font {
    family: Option<Arc<str>>,
    pub size: f32,
    weight: f32,
    italic: bool,
    spacing: f32,
    pub scale: [f32; 2],
}

impl Font {
    pub fn new(s: &SubtitleStyle, height: f32, factor: f32) -> Self {
        let size = s.size.unwrap_or_else(|| (height * 0.045).clamp(13.0, 34.0));
        Self {
            family: s.family.clone(),
            size: (size * factor).clamp(1.0, 512.0),
            weight: s.weight.unwrap_or(400.0).clamp(1.0, 1000.0),
            italic: s.italic.unwrap_or(false),
            spacing: s.spacing.unwrap_or(0.0).clamp(-128.0, 512.0),
            scale: s.scale.unwrap_or([1.0; 2]).map(|s| s.clamp(0.01, 32.0)),
        }
    }

    fn text(&self, ratio: f32) -> CanvasTextStyle {
        let mut style = CanvasTextStyle::new(self.size * ratio)
            .font_weight(self.weight)
            .italic(self.italic)
            .letter_spacing(self.spacing * ratio)
            .align(Align::Start, Align::Baseline);
        if let Some(name) = &self.family {
            style = style.font_family(name);
        }
        style
    }
}

pub(super) struct Fragment {
    pub run: usize,
    pub text: String,
    pub style: CanvasTextStyle,
    pub at: [f32; 2],
    pub size: [f32; 2],
    pub baseline: f32,
    pub ruby: Option<(CanvasTextStyle, f32)>,
    pub span: [f32; 2],
}

pub(super) struct Plan {
    pub parts: Vec<Fragment>,
    pub size: [f32; 2],
    pub line: f32,
}

// 指数探测再二分。窄窗口里的长行不会反复测量整段剩余文本。
fn fit(cx: &Canvas, text: &str, font: &CanvasTextStyle, available: f32) -> usize {
    // 多数对白只需测量一次，直接命中后绘制继续复用画布的排版结果。
    if text.len() <= 256 && cx.text_metrics(text, font).is_some_and(|m| m.width <= available) {
        return text.len();
    }
    let mut ends = text.grapheme_indices(true).map(|(i, g)| i + g.len());
    let mut bounds = Vec::new();
    let mut good = 0;
    loop {
        bounds.extend(ends.by_ref().take(good.max(4)));
        let n = bounds.len();
        let end = bounds[n - 1];
        if cx.text_metrics(&text[..end], font).is_some_and(|m| m.width > available) {
            break;
        }
        if end == text.len() {
            return end;
        }
        good = n;
    }
    let rest = bounds[good..].partition_point(|&end| cx.text_metrics(&text[..end], font).is_some_and(|m| m.width <= available));
    let count = good + rest;
    if count == 0 {
        return 0;
    }
    bounds[..count].iter().rev().copied().find(|&i| text[..i].ends_with(char::is_whitespace)).unwrap_or(bounds[count - 1])
}

#[derive(Default)]
struct Line {
    first: usize,
    advance: f32,
    above: f32,
    below: f32,
}

impl Plan {
    pub fn new(cx: &Canvas, runs: &[SubtitleRun], fonts: &[Font], placement: &SubtitlePlacement, limit: f32, plain: bool) -> Self {
        let vertical = placement.vertical.is_some();
        let mut plan = Self { parts: Vec::new(), size: [0.0; 2], line: 0.0 };
        let mut lines = Vec::new();
        let mut line = Line::default();
        for (index, (run, font)) in runs.iter().zip(fonts).enumerate() {
            let style = font.text(1.0);
            let [sx, sy] = font.scale;
            let first = plan.parts.len();
            let mut total = 0.0;
            for (i, mut text) in run.text.split('\n').enumerate() {
                if lines.len() >= 4096 || plan.parts.len() >= 4096 {
                    break;
                }
                if i > 0 {
                    plan.finish(&mut lines, &mut line, font.size);
                }
                while !text.is_empty() && plan.parts.len() < 4096 {
                    let available = limit - line.advance;
                    let one = || text.graphemes(true).next().unwrap().len();
                    let end = if vertical {
                        one()
                    } else if placement.wrap {
                        fit(cx, text, &style, available / sx)
                    } else {
                        text.len()
                    };
                    if end == 0 && line.advance > 0.0 {
                        plan.finish(&mut lines, &mut line, font.size);
                        continue;
                    }
                    let (part, rest) = text.split_at(if end == 0 { one() } else { end });
                    let Some(m) = cx.text_metrics(part, &style) else { break };
                    let ruby = run.ruby.as_ref().filter(|_| !plain && plan.parts.len() == first).and_then(|r| {
                        let small = font.text(0.5);
                        let width = cx.text_metrics(r, &small)?.width;
                        Some((small, width))
                    });
                    let above = if ruby.is_some() { font.size * 0.6 } else { 0.0 };
                    let width = m.width.max(ruby.as_ref().map_or(0.0, |r| r.1));
                    let advance = if vertical { m.height * sy } else { width * sx };
                    if placement.wrap && line.advance > 0.0 && advance > available + 0.01 {
                        plan.finish(&mut lines, &mut line, font.size);
                        continue;
                    }
                    let (ascent, descent) = if vertical {
                        (width * sx / 2.0, width * sx / 2.0)
                    } else {
                        ((m.baseline + above) * sy, (m.height - m.baseline) * sy)
                    };
                    line.above = line.above.max(ascent);
                    line.below = line.below.max(descent);
                    plan.parts.push(Fragment {
                        run: index,
                        text: part.to_owned(),
                        style: style.clone(),
                        ruby,
                        at: [line.advance + (width - m.width) * sx / 2.0, -ascent + above * sy],
                        size: [m.width, m.height],
                        baseline: m.baseline,
                        span: [total, advance],
                    });
                    line.advance += advance;
                    total += advance;
                    text = rest;
                    if !vertical && !rest.is_empty() {
                        plan.finish(&mut lines, &mut line, font.size);
                        text = text.trim_start();
                    }
                }
            }
            for part in &mut plan.parts[first..] {
                part.span = part.span.map(|n| n / total.max(0.001));
            }
        }
        if line.first < plan.parts.len() {
            plan.finish(&mut lines, &mut line, 0.0);
        }
        let mut cross = 0.0;
        for (i, line) in lines.iter().enumerate() {
            let end = lines.get(i + 1).map_or(plan.parts.len(), |l| l.first);
            let start = (plan.size[0] - line.advance) * placement.align;
            for part in &mut plan.parts[line.first..end] {
                let [x, y] = part.at;
                part.at = if let Some(rl) = placement.vertical {
                    let left = if rl { plan.size[1] - cross - line.above - line.below } else { cross };
                    [left + line.above + y, start + x]
                } else {
                    [start + x, cross + line.above + y]
                };
            }
            cross += line.above + line.below;
        }
        if vertical {
            plan.size.swap(0, 1);
        }
        plan
    }

    fn finish(&mut self, lines: &mut Vec<Line>, line: &mut Line, empty_height: f32) {
        if line.first == self.parts.len() {
            line.above = empty_height;
        }
        let height = line.above + line.below;
        self.line = self.line.max(height);
        self.size[0] = self.size[0].max(line.advance);
        self.size[1] += height;
        lines.push(std::mem::replace(line, Line { first: self.parts.len(), ..Default::default() }));
    }
}
