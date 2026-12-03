//! 提示横幅：页面顶上的一条，说一件要知道、但不用马上处理的事（有新版本、断网了、快到期了），可以带按钮，可以关掉。
//! 一闪而过的反馈用 [`crate::toast`]，要用户马上决定的用 [`crate::confirm`]。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::palette;

use crate::parts::banner as part;
use crate::{SharedText, Tone, glyphs};

/// 提示横幅，[`banner`] 建。放在 [`crate::Page::banner`] 里就贴着页面顶上、不跟着滚，也可以当一块内容放在任何地方
pub struct Banner {
    title: SharedText,
    note: Option<SharedText>,
    tone: Tone,
    actions: Vec<(String, Rc<dyn Fn()>)>,
    open: Option<Signal<bool>>,
}

/// 说 `title` 的一条，默认是一般的消息（[`Tone::Accent`]）
pub fn banner<S: Into<String> + 'static>(title: impl IntoProp<S>) -> Banner {
    Banner { title: crate::shared_text(title), note: None, tone: Tone::Accent, actions: Vec::new(), open: None }
}

impl Banner {
    /// 后面的补充，次要文字
    pub fn note<S: Into<String> + 'static>(mut self, note: impl IntoProp<S>) -> Self {
        self.note = Some(crate::shared_text(note));
        self
    }

    /// 是哪一类消息：定颜色和图标。警告、危险的会被辅助技术马上念出来
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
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

    /// 建成元素
    pub fn build(self) -> Element {
        self.build_in(Style::new())
    }

    /// 外面再套一层 `frame`（页面顶上的留白），横幅关掉时一起收起
    pub(crate) fn build_in(self, frame: Style) -> Element {
        let open = self.open;
        let shown = move || open.is_none_or(|open| open.get());
        column().child_when(shown, move || column().style(&frame).child(self.bar()))
    }

    fn bar(&self) -> Element {
        let tone = self.tone;
        let role = if matches!(tone, Tone::Warning | Tone::Danger) { Role::Alert } else { Role::Status };
        let icon = match tone {
            Tone::Neutral | Tone::Accent => glyphs::info(16.0),
            Tone::Success => glyphs::done(16.0),
            Tone::Warning => glyphs::warning(16.0),
            Tone::Danger => glyphs::error(16.0),
        };
        let title = self.title.clone();
        let mut texts = row().style(&part::TEXTS.style()).child(text(move || title()).style(&part::TITLE.style()));
        if let Some(note) = self.note.clone() {
            texts = texts.child(text(move || note()).style(&part::NOTE.style()));
        }
        let mut bar = row()
            .style(&part::ROOT.style())
            .name("banner")
            .accessibility_role(role)
            .background(move || tone.soft(&palette()).0)
            .child(row().style(&part::ICON.style()).color(move || tone.soft(&palette()).1).child(icon))
            .child(texts);
        for (label, on_click) in &self.actions {
            let on_click = on_click.clone();
            bar = bar.child(button(label.clone()).name(format!("banner:{label}")).on_click(move || on_click()));
        }
        match self.open {
            Some(open) => bar.child(crate::icon_button(glyphs::close(14.0), "关闭").name("banner:close").on_click(move || open.set(false))),
            None => bar,
        }
    }
}

impl View for Banner {
    fn into_element(self) -> Element {
        self.build()
    }
}
