//! 复合样式值中的动态主题引用。预先解析令牌名，主题改变时由核心属性解析器重新求值。
use std::fmt::Write;
use std::ops::Range;

use aureole_core::property::{FromPropValue, PropId, PropKey, PropType};
use aureole_core::theme::{self, Metrics, Palette};
use aureole_core::{Element, Fill, Filter, FocusRing, Length, Shadows, Stroke, Style};
use scene::Color;

use crate::sheet::{metric_picker, palette_picker};

enum Token {
    ColorVar(Box<str>, ColorDefault),
    MetricVar(Box<str>, MetricDefault),
    Color(fn(&Palette) -> Color),
    Metric(fn(&Metrics) -> f32),
}

enum ColorDefault {
    Fixed(Color),
    Palette(fn(&Palette) -> Color),
}
enum MetricDefault {
    Fixed(f32),
    Metric(fn(&Metrics) -> f32),
}

impl ColorDefault {
    fn get(&self, palette: &Palette) -> Color {
        match self {
            Self::Fixed(c) => *c,
            Self::Palette(f) => f(palette),
        }
    }
}
impl MetricDefault {
    fn get(&self, metrics: &Metrics) -> f32 {
        match self {
            Self::Fixed(n) => *n,
            Self::Metric(f) => f(metrics),
        }
    }
}

fn variable(name: &str, raw: &str) -> Result<Token, String> {
    if let Some(key) = raw.strip_prefix('$') {
        if let Some(pick) = palette_picker(key) {
            return Ok(Token::ColorVar(name.into(), ColorDefault::Palette(pick)));
        }
        if let Some(pick) = metric_picker(key) {
            return Ok(Token::MetricVar(name.into(), MetricDefault::Metric(pick)));
        }
    }
    if let Ok(v) = raw.strip_suffix("px").unwrap_or(raw).parse::<f32>()
        && v.is_finite()
    {
        return Ok(Token::MetricVar(name.into(), MetricDefault::Fixed(v)));
    }
    Color::parse(raw)
        .map(|v| Token::ColorVar(name.into(), ColorDefault::Fixed(v)))
        .map_err(|_| format!("设计变量 --{name} 的备用值无效"))
}

fn color_reader(name: Box<str>, default: ColorDefault) -> impl Fn() -> Color {
    move || {
        theme::theme()
            .token_value::<Color>(&name)
            .unwrap_or_else(|| default.get(&theme::palette()))
    }
}

fn metric_reader(name: Box<str>, default: MetricDefault) -> impl Fn() -> f32 {
    move || {
        let theme = theme::theme();
        theme.token_value::<f32>(&name)
            .filter(|v| v.is_finite())
            .unwrap_or_else(|| default.get(&theme.current_metrics()))
    }
}

pub(crate) struct Template {
    id: PropId,
    text: Box<str>,
    parts: Vec<(Range<usize>, Token)>,
}

pub(crate) trait Target: Sized {
    fn bind<T: FromPropValue<T>>(self, key: PropKey<T>, value: impl Fn() -> T + 'static) -> Self;
}

impl Target for Style {
    fn bind<T: FromPropValue<T>>(self, key: PropKey<T>, value: impl Fn() -> T + 'static) -> Self {
        self.set(key, value)
    }
}

impl Target for Element {
    fn bind<T: FromPropValue<T>>(self, key: PropKey<T>, value: impl Fn() -> T + 'static) -> Self {
        self.set(key, value)
    }
}

impl Template {
    fn render(&self, current: Option<&theme::Theme>) -> String {
        let mut out = String::with_capacity(self.text.len() + 16);
        let mut start = 0;
        let palette = std::cell::LazyCell::new(|| {
            current.map_or(Palette::LIGHT, |t| t.palette(aureole_core::appearance()))
        });
        let metrics =
            std::cell::LazyCell::new(|| current.map_or(Metrics::DEFAULT, |t| t.current_metrics()));
        for (range, token) in &self.parts {
            out.push_str(&self.text[start..range.start]);
            match token {
                Token::Color(_) | Token::ColorVar(..) => {
                    let color = match token {
                        Token::Color(pick) => pick(&palette),
                        Token::ColorVar(name, default) => current
                            .and_then(|t| t.token_value(name))
                            .unwrap_or_else(|| default.get(&palette)),
                        _ => unreachable!(),
                    };
                    let [r, g, b, a] = color.0;
                    write!(out, "#{r:02x}{g:02x}{b:02x}{a:02x}").unwrap();
                }
                Token::Metric(pick) => write!(out, "{}", pick(&metrics)).unwrap(),
                Token::MetricVar(name, default) => {
                    let v = current
                        .and_then(|t| t.token_value::<f32>(name))
                        .filter(|v| v.is_finite())
                        .unwrap_or_else(|| default.get(&metrics));
                    write!(out, "{v}").unwrap();
                }
            }
            start = range.end;
        }
        out.push_str(&self.text[start..]);
        out
    }

    /// 先按默认主题验证复合值，拒绝错误声明时不消费原来的元素。
    pub(crate) fn prepare(id: PropId, text: &str) -> Result<Option<Self>, String> {
        if (!text.contains('$') && !text.contains("var(")) || id.key::<String>().is_some() {
            return Ok(None);
        }
        let mut parts = Vec::new();
        let vars = markup_syntax::values::variables(text)?;
        let mut fallback_ranges = vars.iter().peekable();
        for (range, name) in markup_syntax::values::tokens(text) {
            while fallback_ranges
                .next_if(|v| v.range.end <= range.start)
                .is_some()
            {}
            if fallback_ranges
                .peek()
                .is_some_and(|v| v.range.contains(&range.start))
            {
                continue;
            }

            let token = if let Some(pick) = palette_picker(name) {
                Token::Color(pick)
            } else if let Some(pick) = metric_picker(name) {
                Token::Metric(pick)
            } else {
                return Err(format!("未知主题令牌 `${name}`"));
            };
            parts.push((range, token));
        }
        if !vars.is_empty() {
            for var in vars {
                parts.push((var.range, variable(var.name, var.fallback)?));
            }
            parts.sort_unstable_by_key(|(span, _)| span.start);
        }
        if parts.is_empty() {
            return Ok(None);
        }
        if !matches!(
            id,
            PropId::SHADOW | PropId::FOCUS_RING | PropId::STROKE | PropId::FILTER
        ) && id.key::<Fill>().is_none()
            && id.key::<Length>().is_none()
            && id.key::<Color>().is_none()
            && id.key::<f32>().is_none()
        {
            return Err(format!("属性 `{}` 不支持复合主题值", id.name()));
        }
        let template = Self {
            id,
            text: text.into(),
            parts,
        };
        let sample = template.render(None);
        id.metadata()
            .parse(&sample)
            .map_err(|err| format!("`{}` 无法解析 `{text}`，{err}", id.name()))?;
        Ok(Some(template))
    }

    fn read<T: PropType>(&self, key: PropKey<T>) -> T {
        let raw = self.render(Some(&theme::theme()));
        T::parse(&raw).unwrap_or_else(|error| {
            tracing::warn!(prop = key.id().name(), %error, "主题值无法解析");
            key.default_value()
        })
    }

    /// 片段不建立独立元素，只能设置纯色和单项数值。
    pub(crate) fn apply_span(self, span: aureole_core::Span) -> aureole_core::Span {
        if self.parts.len() != 1 || self.parts[0].0.len() != self.text.len() {
            return span;
        }
        let token = self.parts.into_iter().next().unwrap().1;
        match (self.id, token) {
            (PropId::COLOR, Token::Color(pick)) => span.color(theme::tone(pick)),
            (PropId::COLOR, Token::ColorVar(name, default)) => span.color(color_reader(name, default)),
            (PropId::FONT_SIZE, Token::Metric(pick)) => span.font_size(move || pick(&theme::theme().current_metrics())),
            (PropId::FONT_SIZE, Token::MetricVar(name, default)) => span.font_size(metric_reader(name, default)),
            (PropId::FONT_WEIGHT, Token::Metric(pick)) => span.font_weight(move || pick(&theme::theme().current_metrics())),
            (PropId::FONT_WEIGHT, Token::MetricVar(name, default)) => span.font_weight(metric_reader(name, default)),
            _ => span,
        }
    }

    pub(crate) fn apply<S: Target>(self, target: S) -> S {
        // 单个变量直接绑定注册类型，避免每次换值时分配、拼接和解析中间字符串。
        if self.parts.len() == 1 && self.parts[0].0.len() == self.text.len() {
            let id = self.id;
            match &self.parts[0].1 {
                Token::ColorVar(..)
                    if id.key::<Fill>().is_some() || id.key::<Color>().is_some() =>
                {
                    let (_, Token::ColorVar(name, default)) =
                        self.parts.into_iter().next().unwrap()
                    else {
                        unreachable!()
                    };
                    let get = color_reader(name, default);
                    if let Some(k) = id.key::<Color>() {
                        return target.bind(k, get);
                    }
                    return target.bind(id.key::<Fill>().unwrap(), move || Fill::Color(get()));
                }
                Token::MetricVar(..)
                    if id.key::<f32>().is_some() || id.key::<Length>().is_some() =>
                {
                    let (_, Token::MetricVar(name, default)) =
                        self.parts.into_iter().next().unwrap()
                    else {
                        unreachable!()
                    };
                    let get = metric_reader(name, default);
                    if let Some(k) = id.key::<f32>() {
                        return target.bind(k, get);
                    }
                    return target.bind(id.key::<Length>().unwrap(), move || Length::Px(get()));
                }
                _ => {}
            }
        }
        macro_rules! bind {
            ($($ty:ty),*) => {$(
                if let Some(key) = self.id.key::<$ty>() {
                    return target.bind(key, move || self.read(key));
                }
            )*};
        }
        bind!(Fill, Shadows, Length, Color, f32, Filter, FocusRing, Stroke);
        unreachable!("已检查复合主题值的注册类型")
    }
}
