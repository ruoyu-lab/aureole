//! 折叠面板：点标题展开、收起一段内容，箭头跟着转。

use aureole::Prop;
use aureole::prelude::*;

use crate::parts::collapsible as part;

/// 折叠面板，[`collapsible`] 建
pub struct Collapsible {
    title: Prop<String>,
    note: Option<Prop<String>>,
    open: Option<Signal<bool>>,
    content: Option<std::rc::Rc<dyn Fn() -> Element>>,
}

/// 标题是 `title` 的折叠面板，默认收着
pub fn collapsible<S: Into<String> + 'static>(title: impl IntoProp<S>) -> Collapsible {
    Collapsible { title: crate::text_prop(title), note: None, open: None, content: None }
}

impl Collapsible {
    /// 标题右边的说明（收着时也看得到：几项、摘要）
    pub fn note<S: Into<String> + 'static>(mut self, note: impl IntoProp<S>) -> Self {
        self.note = Some(crate::text_prop(note));
        self
    }

    /// 展开绑定到 `open`（代码里改它就展开、收起）
    pub fn open(mut self, open: Signal<bool>) -> Self {
        self.open = Some(open);
        self
    }

    /// 里面的内容：每次展开时调用、建一次，收起时连同里面的绑定、信号一起释放（要留住的值放在外面）
    pub fn content<V: View>(mut self, view: impl Fn() -> V + 'static) -> Self {
        self.content = Some(std::rc::Rc::new(move || view().into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Collapsible { title, note, open, content } = self;
        let open = open.unwrap_or_else(|| signal(false));
        let mut header = row()
            .style(&part::HEADER.style())
            .name("collapsible:header")
            .focusable(true)
            .accessibility_role(Role::Button)
            .on_click(move || open.update(|o| *o = !*o))
            .child(
                row()
                    .style(&part::CHEVRON.style())
                    .rotation(move || deg(if open.get() { 90.0 } else { 0.0 }))
                    .transition(Property::Rotation, crate::motion::fade(160))
                    .child(crate::glyphs::chevron_right(12.0)),
            )
            .child(text(title).style(&part::TITLE.style()));
        if let Some(note) = note {
            header = header.child(text(note).style(&part::NOTE.style()));
        }
        // 内容每次展开时建一次，淡入一点点
        let content = content.unwrap_or_else(|| std::rc::Rc::new(column));
        let body = move || crate::motion::enter(column().style(&part::BODY.style()).child(content()), -4.0, 1.0, 160);
        column().style(&part::ROOT.style()).child(header).child_when(move || open.get(), body)
    }
}

impl View for Collapsible {
    fn into_element(self) -> Element {
        self.build()
    }
}
