//! 提示横幅：页面顶上的一条，说一件要知道、但不用马上处理的事（有新版本、断网了、快到期了），可以带按钮，可以关掉。
//! 一闪而过的反馈用 [`crate::toast`]，要用户马上决定的用 [`crate::confirm`]。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::Prop;

use crate::parts::banner as part;
use crate::{SharedText, Tone, glyphs};

/// 静态或动态色调读取器
#[derive(Clone)]
enum ToneSource {
    Static(Tone),
    Dynamic(Rc<dyn Fn() -> Tone>),
}

impl ToneSource {
    fn from_prop(prop: Prop<Tone>) -> Self {
        match prop {
            Prop::Static(t) => Self::Static(t),
            Prop::Dynamic(f) => Self::Dynamic(Rc::from(f)),
        }
    }

    fn read(&self) -> Tone {
        match self {
            Self::Static(t) => *t,
            Self::Dynamic(f) => f(),
        }
    }
}

struct BannerShared {
    title: SharedText,
    note: Option<SharedText>,
    tone: ToneSource,
    actions: Vec<(String, Rc<dyn Fn()>)>,
    open: Option<Signal<bool>>,
}

/// 提示横幅的无头状态（`Copy`）：持有色调、显隐、文案、动作列表以及无障碍级别推导；
/// 默认横幅界面也只调用这里的公开方法。通过 [`Banner::view`] 完全替换默认界面时可直接驱动交互
#[derive(Clone, Copy)]
pub struct BannerState {
    shared: crate::Stored<BannerShared>,
}

impl BannerState {
    /// 当前色调，响应式
    pub fn tone(self) -> Tone {
        self.shared.get().tone.read()
    }

    /// 标题文字，响应式
    pub fn title(self) -> String {
        (self.shared.get().title)()
    }

    /// 补充说明文字，响应式；未设时为 `None`
    pub fn note(self) -> Option<String> {
        self.shared.get().note.as_ref().map(|n| n())
    }

    /// 当前是否处于显示状态，响应式（未绑定 `.open(..)` 时恒为 `true`）
    pub fn is_open(self) -> bool {
        self.shared.get().open.is_none_or(|o| o.get())
    }

    /// 是否支持关闭（即是否绑定了 `.open(..)`）
    pub fn is_dismissible(self) -> bool {
        self.shared.get().open.is_some()
    }

    /// 关闭横幅（未绑定 `.open(..)` 时不做任何事）
    pub fn dismiss(self) {
        if let Some(open) = self.shared.get().open {
            open.set(false);
        }
    }

    /// 右侧动作按钮数量
    pub fn action_count(self) -> usize {
        self.shared.get().actions.len()
    }

    /// 第 `index` 个动作按钮的文字
    pub fn action_label(self, index: usize) -> Option<String> {
        self.shared.get().actions.get(index).map(|(label, _)| label.clone())
    }

    /// 触发第 `index` 个动作按钮；存在时返回 `true`
    pub fn trigger_action(self, index: usize) -> bool {
        let cb = self.shared.get().actions.get(index).map(|(_, cb)| cb.clone());
        if let Some(cb) = cb {
            cb();
            true
        } else {
            false
        }
    }

    /// 辅助技术实时播报级别（警告、危险为 [`Live::Assertive`]，其余为 [`Live::Polite`]），响应式
    pub fn live(self) -> Live {
        if matches!(self.tone(), Tone::Warning | Tone::Danger) { Live::Assertive } else { Live::Polite }
    }

    /// 辅助技术角色（警告、危险为 [`Role::Alert`]，其余为 [`Role::Status`]），响应式
    pub fn role(self) -> Role {
        if matches!(self.tone(), Tone::Warning | Tone::Danger) { Role::Alert } else { Role::Status }
    }
}

type BannerCustomView = Box<dyn FnOnce(BannerState) -> Element>;

/// 提示横幅，[`banner`] 建。放在 [`crate::Page::banner`] 里就贴着页面顶上、不跟着滚，也可以当一块内容放在任何地方
pub struct Banner {
    title: SharedText,
    note: Option<SharedText>,
    tone: ToneSource,
    actions: Vec<(String, Rc<dyn Fn()>)>,
    open: Option<Signal<bool>>,
    icon_style: Style,
    title_style: Style,
    note_style: Style,
    action_style: Style,
    close_style: Style,
    view: Option<BannerCustomView>,
    after: crate::ElementCalls,
}

/// 说 `title` 的一条，默认是一般的消息（[`Tone::Accent`]）
pub fn banner<S: Into<String> + 'static>(title: impl IntoProp<S>) -> Banner {
    Banner {
        title: crate::shared_text(title),
        note: None,
        tone: ToneSource::Static(Tone::Accent),
        actions: Vec::new(),
        open: None,
        icon_style: Style::new(),
        title_style: Style::new(),
        note_style: Style::new(),
        action_style: Style::new(),
        close_style: Style::new(),
        view: None,
        after: Vec::new(),
    }
}

impl Banner {
    /// 后面的补充，次要文字
    pub fn note<S: Into<String> + 'static>(mut self, note: impl IntoProp<S>) -> Self {
        self.note = Some(crate::shared_text(note));
        self
    }

    /// 是哪一类消息：定颜色和图标（支持静态 [`Tone`] 或响应式信号/闭包）。警告、危险的会被辅助技术马上念出来
    pub fn tone(mut self, tone: impl IntoProp<Tone>) -> Self {
        self.tone = ToneSource::from_prop(tone.into_prop());
        self
    }

    /// 右边的一个按钮（"更新""重试"），可以加几个
    pub fn action(mut self, label: impl Into<String>, on_click: impl Fn() + 'static) -> Self {
        self.actions.push((label.into(), Rc::new(on_click)));
        self
    }

    /// 能显示和关掉：`open` 是 `true` 时才显示，右边多一个叉，点它改成 `false`。要不要记住、什么时候再出来由应用定
    pub fn open(mut self, open: Signal<bool>) -> Self {
        self.open = Some(open);
        self
    }

    /// 覆写左侧状态图标容器样式
    pub fn icon_style(mut self, style: &Style) -> Self {
        self.icon_style = self.icon_style.extend(style);
        self
    }

    /// 覆写标题文字样式
    pub fn title_style(mut self, style: &Style) -> Self {
        self.title_style = self.title_style.extend(style);
        self
    }

    /// 覆写补充说明文字样式
    pub fn note_style(mut self, style: &Style) -> Self {
        self.note_style = self.note_style.extend(style);
        self
    }

    /// 覆写右侧动作按钮样式
    pub fn action_style(mut self, style: &Style) -> Self {
        self.action_style = self.action_style.extend(style);
        self
    }

    /// 覆写右侧关闭按钮样式
    pub fn close_style(mut self, style: &Style) -> Self {
        self.close_style = self.close_style.extend(style);
        self
    }

    /// 完全替换默认界面：色调、显隐、动作回调与无障碍播报级别推导保留在 [`BannerState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(BannerState) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        self.build_in(Style::new())
    }

    /// 外面再套一层 `frame`（页面顶上的留白），横幅关掉时一起收起
    pub(crate) fn build_in(self, frame: Style) -> Element {
        let Banner { title, note, tone, actions, open, icon_style, title_style, note_style, action_style, close_style, view, after } = self;
        let has_note = note.is_some();
        let state = BannerState { shared: crate::Stored::new(BannerShared { title, note, tone, actions, open }) };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }
        let el = column().child_when(move || state.is_open(), move || {
            let role = aureole::untracked(|| state.role());
            let live = aureole::untracked(|| state.live());
            let mut texts = row().style(&part::TEXTS.style()).child(text(move || state.title()).style(&part::TITLE.style()).style(&title_style));
            if has_note {
                texts = texts.child(text(move || state.note().unwrap_or_default()).style(&part::NOTE.style()).style(&note_style));
            }
            let has_trailing = state.action_count() > 0 || state.is_dismissible();
            let icon_el = row()
                .style_when(move || state.tone() == Tone::Neutral, &part::ICON_NEUTRAL.style())
                .style_when(move || state.tone() == Tone::Accent, &part::ICON_ACCENT.style())
                .style_when(move || state.tone() == Tone::Success, &part::ICON_SUCCESS.style())
                .style_when(move || state.tone() == Tone::Warning, &part::ICON_WARNING.style())
                .style_when(move || state.tone() == Tone::Danger, &part::ICON_DANGER.style())
                .style(&part::ICON.style())
                .style(&icon_style)
                .name("banner:icon")
                .child_keyed(move || state.tone(), tone_icon);
            let mut bar = row()
                .style_when(move || state.tone() == Tone::Neutral, &part::NEUTRAL.style())
                .style_when(move || state.tone() == Tone::Accent, &part::ACCENT.style())
                .style_when(move || state.tone() == Tone::Success, &part::SUCCESS.style())
                .style_when(move || state.tone() == Tone::Warning, &part::WARNING.style())
                .style_when(move || state.tone() == Tone::Danger, &part::DANGER.style())
                .style(&part::ROOT.style())
                .name("banner")
                .accessibility_role(role)
                .accessibility_live(live)
                .child(icon_el)
                .child(texts);
            if has_trailing {
                bar = bar.style(&part::TRAILING.style());
            }
            for i in 0..state.action_count() {
                if let Some(label) = state.action_label(i) {
                    bar = bar.child(button(label.clone()).name(format!("banner:{label}")).style(&part::CONTROL.style()).style(&action_style).on_click(move || {
                        state.trigger_action(i);
                    }));
                }
            }
            if state.is_dismissible() {
                bar = bar.child(
                    crate::icon_button(glyphs::close(14.0), crate::texts::with_kit_texts(|t| t.close.clone()))
                        .name("banner:close")
                        .accessibility_name(|| crate::texts::with_kit_texts(|t| t.close.clone()))
                        .tooltip(|| crate::texts::with_kit_texts(|t| t.close.clone()))
                        .style(&part::CONTROL.style())
                        .style(&close_style)
                        .on_click(move || state.dismiss()),
                );
            }
            column().style(&frame).child(bar)
        });
        crate::apply_after(el, after)
    }
}

impl View for Banner {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Banner);

fn tone_icon(tone: Tone) -> Element {
    match tone {
        Tone::Neutral | Tone::Accent => glyphs::info(16.0),
        Tone::Success => glyphs::done(16.0),
        Tone::Warning => glyphs::warning(16.0),
        Tone::Danger => glyphs::error(16.0),
    }
}
