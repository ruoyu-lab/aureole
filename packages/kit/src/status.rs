//! 头像、徽标、标签：小块的身份和状态。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::Palette;
use aureole::{Number, Prop};

use crate::parts;

/// 状态的颜色：徽标、标签、提示横幅、状态圆点用
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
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

impl aureole::IntoProp<Tone> for Tone {
    fn into_prop(self) -> aureole::Prop<Tone> {
        aureole::Prop::Static(self)
    }
}

impl Tone {
    /// 实底的颜色：(底, 字)
    pub(crate) fn solid(self, p: &Palette) -> (Color, Color) {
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

/// 徽标：实底的小胶囊，放数字、"新"这类。默认强调色，`.tone(..)` 换（支持静态值或信号/闭包）
pub struct Badge {
    content: Prop<String>,
    tone: Prop<Tone>,
    after: crate::ElementCalls,
}

/// 内容是 `content` 的徽标（文字或者绑定）
pub fn badge<S: Into<String> + 'static>(content: impl IntoProp<S>) -> Badge {
    Badge { content: crate::text_prop(content), tone: Prop::Static(Tone::Accent), after: Vec::new() }
}

impl Badge {
    /// 颜色（支持静态 [`Tone`] 或响应式信号/闭包）
    pub fn tone(mut self, tone: impl IntoProp<Tone>) -> Self {
        self.tone = tone.into_prop();
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Badge { content, tone, after } = self;
        // 字放在一行里：行能把它竖着居中，文字元素自己不会
        let el = apply_badge_tone(row(), tone).style(&parts::badge::ROOT.style()).child(text(content));
        crate::apply_after(el, after)
    }
}

fn apply_badge_tone(el: Element, tone: Prop<Tone>) -> Element {
    match tone {
        Prop::Static(t) => el.style(&parts::badge::for_tone(t).style()),
        Prop::Dynamic(f) => {
            let f: Rc<dyn Fn() -> Tone> = Rc::from(f);
            let (f0, f1, f2, f3, f4) = (f.clone(), f.clone(), f.clone(), f.clone(), f);
            el.style_when(move || f0() == Tone::Neutral, &parts::badge::NEUTRAL.style())
                .style_when(move || f1() == Tone::Accent, &parts::badge::ACCENT.style())
                .style_when(move || f2() == Tone::Success, &parts::badge::SUCCESS.style())
                .style_when(move || f3() == Tone::Warning, &parts::badge::WARNING.style())
                .style_when(move || f4() == Tone::Danger, &parts::badge::DANGER.style())
        }
    }
}

impl View for Badge {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Badge);

/// 标签：淡底的小块，标出状态、分类。默认中性，`.tone(..)` 换（支持静态值或信号/闭包）
pub struct Tag {
    content: Prop<String>,
    tone: Prop<Tone>,
    after: crate::ElementCalls,
}

/// 内容是 `content` 的标签（文字或者绑定）
pub fn tag<S: Into<String> + 'static>(content: impl IntoProp<S>) -> Tag {
    Tag { content: crate::text_prop(content), tone: Prop::Static(Tone::Neutral), after: Vec::new() }
}

impl Tag {
    /// 颜色（支持静态 [`Tone`] 或响应式信号/闭包）
    pub fn tone(mut self, tone: impl IntoProp<Tone>) -> Self {
        self.tone = tone.into_prop();
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Tag { content, tone, after } = self;
        let el = apply_tag_tone(row(), tone).style(&parts::tag::ROOT.style()).child(text(content));
        crate::apply_after(el, after)
    }
}

fn apply_tag_tone(el: Element, tone: Prop<Tone>) -> Element {
    match tone {
        Prop::Static(t) => el.style(&parts::tag::for_tone(t).style()),
        Prop::Dynamic(f) => {
            let f: Rc<dyn Fn() -> Tone> = Rc::from(f);
            let (f0, f1, f2, f3, f4) = (f.clone(), f.clone(), f.clone(), f.clone(), f);
            el.style_when(move || f0() == Tone::Neutral, &parts::tag::NEUTRAL.style())
                .style_when(move || f1() == Tone::Accent, &parts::tag::ACCENT.style())
                .style_when(move || f2() == Tone::Success, &parts::tag::SUCCESS.style())
                .style_when(move || f3() == Tone::Warning, &parts::tag::WARNING.style())
                .style_when(move || f4() == Tone::Danger, &parts::tag::DANGER.style())
        }
    }
}

impl View for Tag {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Tag);

/// 头像，[`avatar`] 建：圆形，有图片时显示图片，没有时显示名字的第一个字，底色按名字定（同一个人每次一样）
pub struct Avatar {
    name: String,
    diameter: f32,
    image: Option<Element>,
    after: crate::ElementCalls,
}

/// `name` 的头像，直径 32
pub fn avatar(name: impl Into<String>) -> Avatar {
    Avatar { name: name.into(), diameter: 32.0, image: None, after: Vec::new() }
}

impl Avatar {
    /// 直径，逻辑像素
    pub fn diameter(mut self, diameter: impl Number) -> Self {
        self.diameter = diameter.to_f32();
        self
    }

    /// 用一张图片（铺满圆、裁掉外面）
    pub fn image<V: Into<ImageSource> + 'static>(mut self, source: impl IntoProp<V>) -> Self {
        self.image = Some(image(source));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Avatar { name, diameter, image, after } = self;
        let mut el = row().size(diameter, diameter);
        if !aureole::theme::is_unstyled() {
            el = el.radius(diameter / 2.0);
            if image.is_none() {
                // 名字决定色相，显式部位和实例样式随后仍可覆盖。
                let hue = name.chars().fold(0u32, |h, c| h.wrapping_mul(31).wrapping_add(c as u32)) % 360;
                let dark = || aureole::appearance() == Appearance::Dark;
                el = el.background(move || Color::hsl(deg(hue as f32), 0.45, if dark() { 0.3 } else { 0.88 }))
                    .color(move || Color::hsl(deg(hue as f32), 0.5, if dark() { 0.82 } else { 0.32 }));
            }
        }
        let el = el.style(&parts::avatar::ROOT.style()).accessibility_role(Role::Image).accessibility_name(name.clone());
        let el = if let Some(image) = image {
            el.child(image.size(diameter, diameter))
        } else {
            let initial: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
            el.child(text(initial).font_size(diameter * 0.42).font_weight(600.0))
        };
        crate::apply_after(el, after)
    }
}

impl View for Avatar {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Avatar);
