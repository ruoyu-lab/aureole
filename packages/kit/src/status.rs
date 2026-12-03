//! 头像、徽标、标签：小块的身份和状态。

use aureole::prelude::*;
use aureole::theme::{Palette, palette};

use crate::parts;

/// 状态的颜色：徽标、标签用
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    /// 中性：没有特别的意思
    #[default]
    Neutral,
    /// 强调：新的、选中的
    Accent,
    /// 成功、完成
    Success,
    /// 警告、需要注意
    Warning,
    /// 危险、失败
    Danger,
}

impl Tone {
    /// 实底的颜色：(底, 字)
    fn solid(self, p: &Palette) -> (Color, Color) {
        match self {
            Tone::Neutral => (p.muted, p.surface),
            Tone::Accent => (p.accent, p.on_accent),
            Tone::Success => (p.success, Color::WHITE),
            Tone::Warning => (p.warning, Color::WHITE),
            Tone::Danger => (p.danger, p.on_danger),
        }
    }

    /// 淡底的颜色：(底, 字)
    pub(crate) fn soft(self, p: &Palette) -> (Color, Color) {
        match self {
            // 比悬停的底深一档：放在悬停着的一行上也看得出来
            Tone::Neutral => (p.fill_pressed, p.muted),
            Tone::Accent => (p.accent_soft, p.accent_text),
            Tone::Success => (p.success_soft, p.success),
            Tone::Warning => (p.warning_soft, p.warning),
            Tone::Danger => (p.danger_soft, p.danger),
        }
    }
}

/// 徽标：实底的小胶囊，放数字、"新"这类。默认强调色，`.tone(..)` 换
pub struct Badge {
    content: aureole::Prop<String>,
    tone: Tone,
}

/// 内容是 `content` 的徽标（文字或者绑定）
pub fn badge<S: Into<String> + 'static>(content: impl IntoProp<S>) -> Badge {
    Badge { content: crate::text_prop(content), tone: Tone::Accent }
}

impl Badge {
    /// 颜色
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let tone = self.tone;
        // 字放在一行里：行能把它竖着居中，文字元素自己不会
        row().style(&parts::badge::ROOT.style()).background(move || tone.solid(&palette()).0).color(move || tone.solid(&palette()).1).child(text(self.content))
    }
}

impl View for Badge {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 标签：淡底的小块，标出状态、分类。默认中性，`.tone(..)` 换
pub struct Tag {
    content: aureole::Prop<String>,
    tone: Tone,
}

/// 内容是 `content` 的标签（文字或者绑定）
pub fn tag<S: Into<String> + 'static>(content: impl IntoProp<S>) -> Tag {
    Tag { content: crate::text_prop(content), tone: Tone::Neutral }
}

impl Tag {
    /// 颜色
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let tone = self.tone;
        row().style(&parts::tag::ROOT.style()).background(move || tone.soft(&palette()).0).color(move || tone.soft(&palette()).1).child(text(self.content))
    }
}

impl View for Tag {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 头像，[`avatar`] 建：圆形，有图片时显示图片，没有时显示名字的第一个字，底色按名字定（同一个人每次一样）
pub struct Avatar {
    name: String,
    diameter: f32,
    image: Option<Element>,
}

/// `name` 的头像，直径 32
pub fn avatar(name: impl Into<String>) -> Avatar {
    Avatar { name: name.into(), diameter: 32.0, image: None }
}

impl Avatar {
    /// 直径，逻辑像素
    pub fn diameter(mut self, diameter: f32) -> Self {
        self.diameter = diameter;
        self
    }

    /// 用一张图片（铺满圆、裁掉外面）
    pub fn image<V: Into<ImageSource> + 'static>(mut self, source: impl IntoProp<V>) -> Self {
        self.image = Some(image(source));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Avatar { name, diameter, image } = self;
        let el = row().style(&parts::avatar::ROOT.style()).size(diameter, diameter).radius(diameter / 2.0).accessibility_name(name.clone());
        if let Some(image) = image {
            return el.child(image.size(diameter, diameter));
        }
        // 名字定一个色相：浅色时淡底深字，深色时深底浅字
        let hue = name.chars().fold(0u32, |h, c| h.wrapping_mul(31).wrapping_add(c as u32)) % 360;
        let dark = || aureole::appearance() == Appearance::Dark;
        let initial: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
        el.background(move || Color::hsl(deg(hue as f32), 0.45, if dark() { 0.3 } else { 0.88 }))
            .color(move || Color::hsl(deg(hue as f32), 0.5, if dark() { 0.82 } else { 0.32 }))
            .child(text(initial).font_size(diameter * 0.42).font_weight(600.0))
    }
}

impl View for Avatar {
    fn into_element(self) -> Element {
        self.build()
    }
}
