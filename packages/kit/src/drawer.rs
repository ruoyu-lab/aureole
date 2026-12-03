//! 侧边抽屉：从窗口右边滑进来，看一条的详情、改几样东西，不离开现在这一页。从任何地方 `.show()` 就滑出来；
//! 按 Esc、点外面、点叉、用返回的句柄都能关。一个窗口同时只有一个：再打开一个时换掉现在的。
//!
//! 要用户马上决定的用对话框（[`crate::confirm`]）；抽屉开着时也能弹对话框，盖在抽屉上面。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::window_size;

use crate::Actions;
use crate::host::{close_drawer, next_id, open_drawer};
use crate::parts::drawer as part;

/// 抽屉，[`drawer`] 建
pub struct Drawer {
    title: String,
    note: Option<String>,
    width: f32,
    content: Rc<dyn Fn(DrawerHandle) -> Panel>,
    on_close: Rc<dyn Fn()>,
}

/// 开着的抽屉：在里面的按钮、外面的代码里关掉它
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawerHandle(u64);

impl DrawerHandle {
    /// 关掉；已经关了的不做任何事
    pub fn close(self) {
        close_drawer(self.0);
    }
}

/// 抽屉里的内容，[`panel`] 建：一块一块竖着排，间距由外观定，底部可以有动作条
#[derive(Default)]
pub struct Panel {
    children: Vec<Element>,
    actions: Option<Actions>,
}

/// 空的内容，放进 [`Drawer::content`]
pub fn panel() -> Panel {
    Panel::default()
}

impl Panel {
    /// 加一块（表单的一项、分组、列表、任何元素）
    pub fn child(mut self, view: impl View) -> Self {
        self.children.push(view.into_element());
        self
    }

    /// 底部的动作条，不跟着内容滚
    pub fn actions(mut self, actions: Actions) -> Self {
        self.actions = Some(actions);
        self
    }
}

/// 标题是 `title` 的抽屉，宽 400
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// drawer("编辑资料")
///     .content(|d| {
///         let (name, form) = (signal(String::from("梨茶")), form());
///         let save = move || {
///             println!("{}", name.get_untracked());
///             d.close();
///         };
///         panel().child(form.field("名字").required(name).control(text_field(name))).actions(actions().confirm("保存", move || form.submit(save)))
///     })
///     .show();
/// ```
pub fn drawer(title: impl Into<String>) -> Drawer {
    Drawer { title: title.into(), note: None, width: 400.0, content: Rc::new(|_| panel()), on_close: Rc::new(|| {}) }
}

impl Drawer {
    /// 标题下面的说明
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// 宽度，逻辑像素；窗口比它窄时占满窗口
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// 里面的内容（[`panel`]），比窗口高时滚动；参数是这个抽屉的句柄。滑出来时建一次，关掉时连同里面的信号一起释放：
    /// 正在改的值建在这里面，不要建在外面的处理器里（那是归点开它的元素所有的，那一页换掉就没了）
    pub fn content(mut self, content: impl Fn(DrawerHandle) -> Panel + 'static) -> Self {
        self.content = Rc::new(content);
        self
    }

    /// 关掉了：怎么关的都调用（叉、Esc、点外面、句柄、换成了别的抽屉）
    pub fn on_close(mut self, handler: impl Fn() + 'static) -> Self {
        self.on_close = Rc::new(handler);
        self
    }

    /// 滑出来（在调用它的窗口里）
    pub fn show(self) -> DrawerHandle {
        let Drawer { title, note, width, content, on_close } = self;
        let handle = DrawerHandle(next_id());
        let view = Rc::new(move || {
            let mut texts = column().gap(2).grow(1).min_width(0).child(text(title.clone()).style(&part::TITLE.style()).accessibility_role(Role::Heading));
            if let Some(note) = &note {
                texts = texts.child(text(note.clone()).style(&part::NOTE.style()));
            }
            let header = row().style(&part::HEADER.style()).child(texts).child(crate::icon_button(crate::glyphs::close(16.0), "关闭").name("drawer:close").on_click(move || handle.close()));
            let Panel { children, actions } = content(handle);
            let body = children.into_iter().fold(column().style(&part::BODY.style()), Element::child);
            let mut el = column()
                .style(&part::ROOT.style())
                .name("drawer")
                .size(move || width.min(window_size()[0]), move || window_size()[1])
                .accessibility_role(Role::Dialog)
                .accessibility_name(title.clone())
                .child(header)
                .child(scroll_y(body).grow(1).min_height(0));
            if let Some(actions) = actions {
                el = el.child(actions.build_with(&part::ACTIONS.style()));
            }
            crate::motion::slide_in(el, width + 24.0)
        });
        open_drawer(handle.0, view, on_close);
        handle
    }
}
