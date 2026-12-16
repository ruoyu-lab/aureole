//! 设置分组、设置的一行：设置类页面的骨架。

use aureole::Prop;
use aureole::prelude::*;

use crate::parts;

/// 一组设置，[`group`] 建：标题和下面一块，块里的行之间一条细线
pub struct Group {
    title: Option<Prop<String>>,
    rows: Vec<Element>,
    title_style: Style,
    box_style: Style,
    row_style: Style,
    divider_style: Style,
    after: crate::ElementCalls,
}

/// 标题是 `title` 的一组
pub fn group<S: Into<String> + 'static>(title: impl IntoProp<S>) -> Group {
    Group {
        title: Some(crate::text_prop(title)),
        rows: Vec::new(),
        title_style: Style::new(),
        box_style: Style::new(),
        row_style: Style::new(),
        divider_style: Style::new(),
        after: Vec::new(),
    }
}

impl Group {
    /// 没有标题的一组
    pub fn untitled() -> Self {
        Self { title: None, rows: Vec::new(), title_style: Style::new(), box_style: Style::new(), row_style: Style::new(), divider_style: Style::new(), after: Vec::new() }
    }

    /// 加一行（一般是 [`setting`]，也可以是表单项或任何元素，组会自动提供对称上下留白）
    pub fn row(mut self, row: impl View) -> Self {
        self.rows.push(row.into_element());
        self
    }

    /// 覆写分组标题样式
    pub fn title_style(mut self, style: &Style) -> Self {
        self.title_style = self.title_style.extend(style);
        self
    }

    /// 覆写分组外框容器样式
    pub fn box_style(mut self, style: &Style) -> Self {
        self.box_style = self.box_style.extend(style);
        self
    }

    /// 覆写组内行容器样式（如调整每行上下留白）
    pub fn row_style(mut self, style: &Style) -> Self {
        self.row_style = self.row_style.extend(style);
        self
    }

    /// 覆写行间分隔线样式
    pub fn divider_style(mut self, style: &Style) -> Self {
        self.divider_style = self.divider_style.extend(style);
        self
    }

    /// 建成元素。一般不用调用：直接放进 `page(..).child(..)`
    pub fn build(self) -> Element {
        let Group { title, rows, title_style, box_style, row_style, divider_style, after } = self;
        let mut block = column().style(&parts::group::BOX.style()).style(&box_style);
        for (i, row) in rows.into_iter().enumerate() {
            if i > 0 {
                block = block.child(rect().style(&parts::group::DIVIDER.style()).style(&divider_style));
            }
            block = block.child(column().style(&parts::group::ROW.style()).style(&row_style).child(row));
        }
        let mut el = column().style(&parts::group::ROOT.style());
        if let Some(title) = title {
            el = el.child(text(title).style(&parts::group::TITLE.style()).style(&title_style).accessibility_role(Role::Heading));
        }
        crate::apply_after(el.child(block), after)
    }
}

impl View for Group {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Group);

/// 设置的一行，[`setting`] 建：左边名字（下面可以有一行说明），右边控件。
/// 控件自己没有名字时，辅助技术念这一行的名字
pub struct Setting {
    name: crate::SharedText,
    note: Option<Prop<String>>,
    controls: Vec<Element>,
    value: Option<Prop<String>>,
    label_style: Style,
    name_style: Style,
    note_style: Style,
    controls_style: Style,
    value_style: Style,
    after: crate::ElementCalls,
}

/// 名字是 `name` 的一行
pub fn setting<S: Into<String> + 'static>(name: impl IntoProp<S>) -> Setting {
    Setting {
        name: crate::shared_text(name),
        note: None,
        controls: Vec::new(),
        value: None,
        label_style: Style::new(),
        name_style: Style::new(),
        note_style: Style::new(),
        controls_style: Style::new(),
        value_style: Style::new(),
        after: Vec::new(),
    }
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

    /// 覆写左侧文字区容器样式
    pub fn label_style(mut self, style: &Style) -> Self {
        self.label_style = self.label_style.extend(style);
        self
    }

    /// 覆写设置项标题文字样式
    pub fn name_style(mut self, style: &Style) -> Self {
        self.name_style = self.name_style.extend(style);
        self
    }

    /// 覆写设置项说明文字样式
    pub fn note_style(mut self, style: &Style) -> Self {
        self.note_style = self.note_style.extend(style);
        self
    }

    /// 覆写右侧控件区容器样式
    pub fn controls_style(mut self, style: &Style) -> Self {
        self.controls_style = self.controls_style.extend(style);
        self
    }

    /// 覆写控件后数值文字样式
    pub fn value_style(mut self, style: &Style) -> Self {
        self.value_style = self.value_style.extend(style);
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Setting { name, note, controls, value, label_style, name_style, note_style, controls_style, value_style, after } = self;
        let spoken = name.clone();
        let mut label = column().style(&parts::setting::LABEL.style()).style(&label_style).child(text(move || name()).style(&parts::setting::NAME.style()).style(&name_style).name("setting:name"));
        if let Some(note) = note {
            label = label.child(text(note).style(&parts::setting::NOTE.style()).style(&note_style));
        }
        let mut right = controls.into_iter().fold(row().style(&parts::setting::CONTROLS.style()).style(&controls_style), Element::child);
        if let Some(value) = value {
            right = right.child(text(value).style(&parts::setting::VALUE.style()).style(&value_style));
        }
        crate::apply_after(row().style(&parts::setting::ROOT.style()).accessibility_control_name(move || spoken()).child(label).child(right), after)
    }
}

impl View for Setting {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Setting);
