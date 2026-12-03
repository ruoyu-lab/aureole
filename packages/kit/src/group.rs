//! 设置分组、设置的一行：设置类页面的骨架。

use aureole::Prop;
use aureole::prelude::*;

use crate::parts;

/// 一组设置，[`group`] 建：标题和下面一块，块里的行之间一条细线
pub struct Group {
    title: Option<Prop<String>>,
    rows: Vec<Element>,
}

/// 标题是 `title` 的一组
pub fn group<S: Into<String> + 'static>(title: impl IntoProp<S>) -> Group {
    Group { title: Some(crate::text_prop(title)), rows: Vec::new() }
}

impl Group {
    /// 没有标题的一组
    pub fn untitled() -> Self {
        Self { title: None, rows: Vec::new() }
    }

    /// 加一行（一般是 [`setting`]，也可以是任何元素）
    pub fn row(mut self, row: impl View) -> Self {
        self.rows.push(row.into_element());
        self
    }

    /// 建成元素。一般不用调用：直接放进 `page(..).child(..)`
    pub fn build(self) -> Element {
        let mut block = column().style(&parts::group::BOX.style());
        for (i, row) in self.rows.into_iter().enumerate() {
            if i > 0 {
                block = block.child(rect().style(&parts::group::DIVIDER.style()));
            }
            block = block.child(row);
        }
        let mut el = column().style(&parts::group::ROOT.style());
        if let Some(title) = self.title {
            el = el.child(text(title).style(&parts::group::TITLE.style()).accessibility_role(Role::Heading));
        }
        el.child(block)
    }
}

impl View for Group {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 设置的一行，[`setting`] 建：左边名字（下面可以有一行说明），右边控件。
/// 控件自己没有名字时，辅助技术念这一行的名字
pub struct Setting {
    name: crate::SharedText,
    note: Option<Prop<String>>,
    controls: Vec<Element>,
    value: Option<Prop<String>>,
}

/// 名字是 `name` 的一行
pub fn setting<S: Into<String> + 'static>(name: impl IntoProp<S>) -> Setting {
    Setting { name: crate::shared_text(name), note: None, controls: Vec::new(), value: None }
}

impl Setting {
    /// 名字下面的说明（文字或者绑定，跟着变：同步进度、上次检查的时间）
    pub fn note<S: Into<String> + 'static>(mut self, note: impl IntoProp<S>) -> Self {
        self.note = Some(crate::text_prop(note));
        self
    }

    /// 右边的控件。可以加几个，按加的顺序排，间距由外观定
    pub fn control(mut self, control: impl View) -> Self {
        self.controls.push(control.into_element());
        self
    }

    /// 控件后面显示的值（滑块的 `15 px` 这类），次要文字
    pub fn value<S: Into<String> + 'static>(mut self, value: impl IntoProp<S>) -> Self {
        self.value = Some(crate::text_prop(value));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Setting { name, note, controls, value } = self;
        let spoken = name.clone();
        let mut label = column().style(&parts::setting::LABEL.style()).child(text(move || name()).style(&parts::setting::NAME.style()));
        if let Some(note) = note {
            label = label.child(text(note).style(&parts::setting::NOTE.style()));
        }
        let mut right = controls.into_iter().fold(row().style(&parts::setting::CONTROLS.style()), Element::child);
        if let Some(value) = value {
            right = right.child(text(value).style(&parts::setting::VALUE.style()));
        }
        row().style(&parts::setting::ROOT.style()).accessibility_control_name(move || spoken()).child(label).child(right)
    }
}

impl View for Setting {
    fn into_element(self) -> Element {
        self.build()
    }
}
