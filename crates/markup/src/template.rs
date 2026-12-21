//! 复合样式值中的动态主题引用。预先解析令牌名，主题改变时由核心属性解析器重新求值。
use std::fmt::Write;
use std::ops::Range;

use aureole_core::property::{FromPropValue, PropId, PropKey, PropType};
use aureole_core::theme::{self, Metrics, Palette};
use aureole_core::{Element, Fill, Filter, FocusRing, Length, Shadows, Stroke, Style};
use scene::Color;

use crate::sheet::{metric_picker, palette_picker};

enum Token {
    Color(fn(&Palette) -> Color),
    Metric(fn(&Metrics) -> f32),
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
    fn render(&self, palette: impl FnOnce() -> Palette, metrics: impl FnOnce() -> Metrics) -> String {
        let mut out = String::with_capacity(self.text.len() + 16);
        let mut start = 0;
        let palette = std::cell::LazyCell::new(palette);
        let metrics = std::cell::LazyCell::new(metrics);
        for (range, token) in &self.parts {
            out.push_str(&self.text[start..range.start]);
            match token {
                Token::Color(pick) => {
                    let [r, g, b, a] = pick(&palette).0;
                    write!(out, "#{r:02x}{g:02x}{b:02x}{a:02x}").unwrap();
                }
                Token::Metric(pick) => write!(out, "{}", pick(&metrics)).unwrap(),
            }
            start = range.end;
        }
        out.push_str(&self.text[start..]);
        out
    }

    /// 先按默认主题验证复合值，拒绝错误声明时不消费原来的元素。
    pub(crate) fn prepare(id: PropId, text: &str) -> Result<Option<Self>, String> {
        if !text.contains('$') || id.key::<String>().is_some() {
            return Ok(None);
        }
        let mut parts = Vec::new();
        for (range, name) in markup_syntax::values::tokens(text) {
            let token = if let Some(pick) = palette_picker(name) {
                Token::Color(pick)
            } else if let Some(pick) = metric_picker(name) {
                Token::Metric(pick)
            } else {
                return Err(format!("未知主题令牌 `${name}`"));
            };
            parts.push((range, token));
        }
        if parts.is_empty() {
            return Ok(None);
        }
        if !matches!(id, PropId::SHADOW | PropId::FOCUS_RING | PropId::STROKE | PropId::FILTER)
            && id.key::<Fill>().is_none() && id.key::<Length>().is_none()
            && id.key::<Color>().is_none() && id.key::<f32>().is_none()
        {
            return Err(format!("属性 `{}` 不支持复合主题值", id.name()));
        }
        let template = Self { id, text: text.into(), parts };
        let sample = template.render(|| Palette::LIGHT, || Metrics::DEFAULT);
        id.metadata().parse(&sample).map_err(|err| format!("`{}` 无法解析 `{text}`，{err}", id.name()))?;
        Ok(Some(template))
    }

    fn read<T: PropType>(&self, key: PropKey<T>) -> T {
        let raw = self.render(theme::palette, || theme::theme().current_metrics());
        T::parse(&raw).unwrap_or_else(|error| {
            tracing::warn!(prop = key.id().name(), %error, "主题值无法解析");
            key.default_value()
        })
    }

    pub(crate) fn apply<S: Target>(self, target: S) -> S {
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
