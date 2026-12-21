//! 气泡面板：点按钮在旁边弹出一块带主题外观的自定义浮层卡片（筛选器、排序面板、账户名片、快速预览），
//! 点外部或按 Esc 自动关闭。和 [`crate::MenuExt`] 用法一致：`.popover(|p| ..)` 或 `.popover_with(popover(|p| ..).placement(..))`。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::Number;

use crate::parts::popover as part;

/// 开着的气泡面板句柄（`Copy`）：在里面的按钮上调用 `.close()` 即可收起
#[derive(Clone, Copy)]
pub struct PopoverHandle {
    close: StoredValue<Rc<dyn Fn()>>,
}

impl PopoverHandle {
    /// 收起气泡面板；已经关闭时什么都不做
    pub fn close(self) {
        if let Some(f) = self.close.try_with(Rc::clone) {
            f();
        }
    }
}

/// 同一触发器快速重开时，前一轮退场中的句柄只拥有那一轮的关闭权。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Closed(u64),
    Open(u64),
}

struct PopoverShared {
    content: Rc<dyn Fn(PopoverHandle) -> Element>,
    placement: Placement,
    offset: f32,
    width: Option<f32>,
    on_close: Option<Rc<dyn Fn()>>,
}

/// 气泡面板的无头状态（`Copy`）：管理开关状态、弹出定位、关闭句柄与关闭回调；
/// 默认气泡面板外框也只调用这里的公开方法。通过 [`Popover::view`] 完全替换弹出卡片外观时可直接驱动交互
#[derive(Clone, Copy)]
pub struct PopoverState {
    phase: Signal<Phase>,
    shared: crate::Stored<PopoverShared>,
}

impl PopoverState {
    /// 气泡面板此刻是否处于打开状态，响应式
    pub fn is_open(self) -> bool {
        matches!(self.phase.get(), Phase::Open(_))
    }

    /// 打开气泡面板
    pub fn open(self) {
        if let Phase::Closed(id) = self.phase.get_untracked() {
            self.phase.set(Phase::Open(id.wrapping_add(1)));
        }
    }

    /// 关闭气泡面板；实际从打开转为关闭时在作用域外触发 `on_close`
    pub fn close(self) {
        if let Phase::Open(id) = self.phase.get_untracked() {
            self.phase.set(Phase::Closed(id));
            if let Some(shared) = self.shared.try_get()
                && let Some(cb) = &shared.on_close
            {
                let cb = cb.clone();
                aureole::detached(move || cb());
            }
        }
    }

    /// 切换气泡面板的开/关状态
    pub fn toggle(self) {
        if matches!(self.phase.get_untracked(), Phase::Open(_)) {
            self.close();
        } else {
            self.open();
        }
    }

    /// 生成对应的 [`PopoverHandle`] 关闭句柄
    pub fn handle(self) -> PopoverHandle {
        let round = self.phase.get_untracked();
        PopoverHandle {
            close: stored_value(Rc::new(move || {
                if self.shared.try_get().is_some() && self.phase.get_untracked() == round {
                    self.close();
                }
            })),
        }
    }

    /// 配置的弹出位置
    pub fn placement(self) -> Placement {
        self.shared.get().placement
    }

    /// 配置的与触发元素的偏移间距（逻辑像素）
    pub fn offset(self) -> f32 {
        self.shared.get().offset
    }

    /// 配置的面板宽度（未设时为 `None`）
    pub fn width(self) -> Option<f32> {
        self.shared.get().width
    }

    /// 构建传入 [`popover`] 的内部内容元素
    pub fn content(self) -> Element {
        let handle = self.handle();
        (self.shared.get().content)(handle)
    }
}

type PopoverCustomView = Rc<dyn Fn(PopoverState) -> Element>;

/// 气泡面板配置，[`popover`] 建，传给 [`PopoverExt::popover_with`]
pub struct Popover {
    content: Rc<dyn Fn(PopoverHandle) -> Element>,
    placement: Placement,
    offset: f32,
    width: Option<f32>,
    on_close: Option<Rc<dyn Fn()>>,
    panel_style: Style,
    view: Option<PopoverCustomView>,
}

/// 建一个气泡面板配置：`content` 每次弹出时构建里面的内容，参数是关闭句柄
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// button("筛选").popover_with(
///     popover(|p| column().gap(8).child(body("筛选条件")).child(button("完成").primary().on_click(move || p.close())))
///         .width(260),
/// );
/// ```
pub fn popover<V: View>(content: impl Fn(PopoverHandle) -> V + 'static) -> Popover {
    Popover {
        content: Rc::new(move |h| content(h).into_element()),
        placement: Placement::bottom().start(),
        offset: 4.0,
        width: None,
        on_close: None,
        panel_style: Style::new(),
        view: None,
    }
}

impl Popover {
    /// 弹出位置（默认在触发元素下方左对齐）
    pub fn placement(mut self, placement: Placement) -> Self {
        self.placement = placement;
        self
    }

    /// 与触发元素之间的间距（逻辑像素，默认 4）
    pub fn offset(mut self, offset: impl Number) -> Self {
        self.offset = offset.to_f32();
        self
    }

    /// 面板宽度（逻辑像素；不设时随内容自动撑开）
    pub fn width(mut self, width: impl Number) -> Self {
        self.width = Some(width.to_f32());
        self
    }

    /// 面板关闭时调用（点外部、按 Esc、再次点触发按钮或调用 `handle.close()`）
    pub fn on_close(mut self, handler: impl Fn() + 'static) -> Self {
        self.on_close = Some(Rc::new(handler));
        self
    }

    /// 覆写弹出面板卡片外框样式
    pub fn panel_style(mut self, style: &Style) -> Self {
        self.panel_style = self.panel_style.extend(style);
        self
    }

    /// 完全替换弹出面板外框界面：开合状态、关闭句柄与 `on_close` 保留在 [`PopoverState`] 中
    pub fn view<V: View>(mut self, view: impl Fn(PopoverState) -> V + 'static) -> Self {
        self.view = Some(Rc::new(move |state| view(state).into_element()));
        self
    }
}

/// 给元素、图标按钮、列表和树的行挂气泡面板
pub trait PopoverExt: Sized {
    /// 点它弹出气泡面板（默认下方左对齐）
    fn popover<V: View>(self, content: impl Fn(PopoverHandle) -> V + 'static) -> Self;
    /// 用自定义配置（位置、间距、宽度、关闭回调）挂气泡面板
    fn popover_with(self, pop: Popover) -> Self;
}

impl PopoverExt for Element {
    fn popover<V: View>(self, content: impl Fn(PopoverHandle) -> V + 'static) -> Self {
        self.popover_with(popover(content))
    }

    fn popover_with(self, pop: Popover) -> Self {
        let Popover { content, placement, offset, width, on_close, panel_style, view } = pop;
        let state = PopoverState {
            phase: signal(Phase::Closed(0)),
            shared: crate::Stored::new(PopoverShared { content, placement, offset, width, on_close }),
        };
        let overlay = Overlay::new(move || {
            if let Some(custom) = &view {
                return custom(state);
            }
            let mut card = column()
                .style(&part::ROOT.style())
                .style(&panel_style)
                .name("popover")
                .max_width(move || (aureole::window_size()[0] - aureole::safe_area().left - aureole::safe_area().right - 16.0).max(160.0))
                .max_height(move || (aureole::window_size()[1] - aureole::safe_area().top - crate::mobile::bottom_clearance() - 24.0).max(120.0))
                .child(state.content());
            if let Some(w) = state.width() {
                card = card.width(w);
            }
            // 浮层只等待根元素的退场轨道。键盘避让留在内层，两个平移各自推进。
            let content = card
                .translation_y(move || -aureole::keyboard_inset())
                .transition(Property::TranslationY, crate::mobile::keyboard_curve());
            crate::motion::enter(column().child(content), -4.0, 1.0, 120)
        })
        .placement(state.placement())
        .offset(state.offset())
        .auto_focus(true)
        .on_dismiss(move |_| state.close());

        self.accessibility_expanded(move || state.is_open())
            .on_click(move || state.toggle())
            .overlay(move || state.is_open(), overlay)
    }
}

macro_rules! builder_popovers {
    ($($ty:ty),*) => {$(
        impl PopoverExt for $ty {
            fn popover<V: View>(self, content: impl Fn(PopoverHandle) -> V + 'static) -> Self {
                self.element(move |el| el.popover(content))
            }
            fn popover_with(self, pop: Popover) -> Self {
                self.element(move |el| el.popover_with(pop))
            }
        }
    )*};
}

builder_popovers!(crate::ListRow, crate::TreeRow, crate::IconButton);

impl PopoverExt for crate::StatusItem {
    fn popover<V: View>(self, content: impl Fn(PopoverHandle) -> V + 'static) -> Self {
        self.mark_interactive().element(move |el| el.popover(content))
    }
    fn popover_with(self, pop: Popover) -> Self {
        self.mark_interactive().element(move |el| el.popover_with(pop))
    }
}
