//! 窗口顶上的标题栏：既可交给 [`crate::Shell::top_bar`]（默认顶上单独一条，也可设成 [`TopBar::integrated`] 融进侧栏和内容区最上面），
//! 也可以脱离 [`crate::Shell`] 直接作为独立元素放进任意自定义窗口布局（如工作台顶栏）。

use std::rc::Rc;

use aureole::Prop;
use aureole::prelude::*;
use aureole::title_bar_info;

use crate::{IconButton, SplitBackButton};
use crate::parts::top_bar as part;

enum TopBarSlot {
    Static(Box<Element>),
    Conditional { visible: Rc<dyn Fn() -> bool>, build: Rc<dyn Fn() -> Element> },
}

/// 顶栏子项的内部封装（允许条件显隐项在隐藏时不占间距），供 [`TopBarItem`] 内部使用
#[doc(hidden)]
pub struct TopBarEntry(TopBarSlot);

/// 独立使用时顶栏最小高度，逻辑像素
const STANDALONE_STRIP: f32 = 38.0;
/// 侧栏收起后左侧按钮与标题之间的竖线总占位（8px 左边距 + 1px 竖线）
const DIVIDER_SPACE: f32 = 9.0;

/// 顶部标题栏，[`top_bar`] 建
pub struct TopBar {
    title: Prop<String>,
    icon: Option<Element>,
    leading: Vec<TopBarSlot>,
    trailing: Vec<TopBarSlot>,
    integrated: bool,
    title_style: Style,
    icon_style: Style,
    leading_style: Style,
    trailing_style: Style,
    line_style: Style,
    after: crate::ElementCalls,
}

/// 标题是 `title` 的一条（文字或者绑定：文档名、工作区名）
pub fn top_bar<S: Into<String> + 'static>(title: impl IntoProp<S>) -> TopBar {
    TopBar {
        title: crate::text_prop(title),
        icon: None,
        leading: Vec::new(),
        trailing: Vec::new(),
        integrated: false,
        title_style: Style::new(),
        icon_style: Style::new(),
        leading_style: Style::new(),
        trailing_style: Style::new(),
        line_style: Style::new(),
        after: Vec::new(),
    }
}

impl TopBar {
    /// 是否使用一体样式：标题和右边的按钮挪到内容区顶上，左边的按钮叠在侧栏上面；收起侧栏时标题跟着滑到左边按钮的右边
    pub fn integrated(mut self, integrated: bool) -> Self {
        self.integrated = integrated;
        self
    }

    /// 标题前面的小图标（一般用 `icons::...()`）
    pub fn icon(mut self, icon: impl View) -> Self {
        self.icon = Some(icon.into_element());
        self
    }

    /// 左边的按钮（后退、前进、搜索），排在收起侧栏的按钮后面，可以加几个。图标按钮在这里自动小一号
    pub fn leading(mut self, item: impl TopBarItem) -> Self {
        self.leading.push(item.into_top_bar_entry().0);
        self
    }

    /// 右边的按钮（分享、更多），可以加几个。图标按钮在这里自动小一号
    pub fn trailing(mut self, item: impl TopBarItem) -> Self {
        self.trailing.push(item.into_top_bar_entry().0);
        self
    }

    /// 覆写标题文字样式
    pub fn title_style(mut self, style: &Style) -> Self {
        self.title_style = self.title_style.extend(style);
        self
    }

    /// 覆写标题前置图标容器样式
    pub fn icon_style(mut self, style: &Style) -> Self {
        self.icon_style = self.icon_style.extend(style);
        self
    }

    /// 覆写左侧按钮区样式
    pub fn leading_style(mut self, style: &Style) -> Self {
        self.leading_style = self.leading_style.extend(style);
        self
    }

    /// 覆写右侧按钮区样式
    pub fn trailing_style(mut self, style: &Style) -> Self {
        self.trailing_style = self.trailing_style.extend(style);
        self
    }

    /// 覆写顶栏底部分隔线样式
    pub fn line_style(mut self, style: &Style) -> Self {
        self.line_style = self.line_style.extend(style);
        self
    }

    pub(crate) fn is_integrated(&self) -> bool {
        self.integrated
    }

    pub(crate) fn custom_line_style(&self) -> Style {
        self.line_style.clone()
    }

    /// 独立建成元素：可脱离 [`crate::Shell`] 直接放进任意布局顶部，自动避让系统窗口按钮并支持无边框拖动。
    /// 一般不用调用：直接放进 `.child(..)`
    pub fn build(self) -> Element {
        let TopBar { title, icon, leading, trailing, integrated, title_style, icon_style, leading_style, trailing_style, line_style, after } = self;
        let win = current_window();
        let m = aureole::theme::metrics();
        let extra = crate::parts::shell::strip_extra(&m);
        let small = crate::parts::icon_button::small_size(&m);
        let strip = move || (title_bar_info().height - 2.0 * crate::window::controls_offset_y(win)).max(STANDALONE_STRIP) + extra;
        let has_leading = !leading.is_empty();
        let left_pad = move || {
            let base = match title_bar_info().controls {
                Some(c) => c.x + c.width + 11.0,
                None if has_leading => ((strip() - small) / 2.0).max(8.0),
                None => 0.0,
            };
            base + aureole::safe_area().left
        };
        let right_pad = move || {
            let base = if crate::window::owns_controls() { 4.0 } else { ((strip() - small) / 2.0).max(8.0) };
            base + aureole::safe_area().right
        };

        let bar_part = if integrated { &part::INTEGRATED } else { &part::ROOT };
        let line_part = if integrated { &part::INTEGRATED_LINE } else { &part::LINE };
        let mut bar = row()
            .style(&bar_part.style())
            .name("top_bar")
            .height(move || strip() + aureole::safe_area().top)
            .padding_top(move || aureole::safe_area().top)
            .window_drag_area(crate::window::is_full);
        if has_leading {
            let lead = mount_slots(row().style(&part::LEADING.style()).style(&leading_style).padding_left(left_pad), leading, None);
            bar = bar.child(lead);
        } else {
            bar = bar.child(rect().width(left_pad).shrink(0));
        }
        bar = bar
            .child(title_view(title, icon, "top_bar:title", &title_style, &icon_style))
            .child(mount_slots(row().style(&part::TRAILING.style()).style(&trailing_style).padding_right(right_pad), trailing, None))
            .child_when(crate::window::owns_controls, || crate::window::controls().height(pct(100)));
        let el = column().shrink(0).child(bar).child(rect().style(&line_part.style()).style(&line_style));
        crate::apply_after(el, after)
    }

    /// 在 [`crate::Shell`] 里建成单独一条的元素。`toggle` 是收起侧栏的按钮；侧栏在旁边时占多宽由 `side` 给，标题和内容区的左边对齐
    pub(crate) fn build_in_shell(
        self,
        toggle: Element,
        beside: impl Fn() -> bool + Copy + 'static,
        side: impl Fn() -> f32 + 'static,
        strip: impl Fn() -> f32 + Copy + 'static,
    ) -> Element {
        let TopBar { title, icon, leading, trailing, title_style, icon_style, leading_style, trailing_style, after, .. } = self;
        let used = signal(Rect::default());
        let small = crate::parts::icon_button::small_size(&aureole::theme::metrics());
        let lead = mount_slots(
            row().style(&part::LEADING.style()).style(&leading_style).padding_left(move || crate::window::lead() + aureole::safe_area().left).child(toggle),
            leading,
            None,
        );
        // 左边的按钮放不满侧栏的宽：补到内容区的左边；侧栏收起时平滑收到 9px（8px 间距 + 1px 竖线），竖线挂在占位盒内淡入淡出，避免显隐跳动
        let fill = move || {
            let target = if beside() { side() - used.get().width } else { DIVIDER_SPACE };
            target.max(0.0)
        };
        let divider_slot = row()
            .width(fill)
            .height(pct(100))
            .shrink(0)
            .clip(true)
            .align(Align::Center)
            .transition(Property::Width, crate::motion::slide())
            .child_when(move || !beside(), || {
                let shown = signal(false);
                rect()
                    .style(&part::DIVIDER.style())
                    .name("shell:divider")
                    .opacity(move || if shown.get() { 1.0 } else { 0.0 })
                    .transition(Property::Opacity, Tween::new(ms(160)).ease_out())
                    .exit(Property::Opacity, 0.0)
                    .on_mount(move || shown.set(true))
            });
        // 右边距和上边距保持相等；自绘窗口按钮平台则留 4 像素空隙，并叠加右侧安全区
        let right_pad = move || {
            let base = if crate::window::owns_controls() { 4.0 } else { ((strip() - small) / 2.0).max(0.0) };
            base + aureole::safe_area().right
        };
        let bar = row()
            .style(&part::ROOT.style())
            .name("shell:top")
            .height(move || strip() + aureole::safe_area().top)
            .padding_top(move || aureole::safe_area().top)
            .window_drag_area(crate::window::is_full)
            .child(lead.report_bounds(used))
            .child(divider_slot)
            .child(title_view(title, icon, "shell:title", &title_style, &icon_style))
            .child(mount_slots(row().style(&part::TRAILING.style()).style(&trailing_style).padding_right(right_pad), trailing, None))
            .child_when(crate::window::owns_controls, || crate::window::controls().height(pct(100)));
        crate::apply_after(bar, after)
    }

    /// 建成一体样式的两块：`（叠在窗口左上角的一组按钮, 放在内容区最上面的一行标题和右边按钮）`
    pub(crate) fn build_integrated(
        self,
        toggle: Element,
        beside: impl Fn() -> bool + Copy + 'static,
        visible: impl Fn() -> bool + Copy + 'static,
        side: impl Fn() -> f32 + Copy + 'static,
        edge_closed: Signal<Rect>,
        area_rect: Signal<Rect>,
        controls_rect: Signal<Rect>,
        strip: impl Fn() -> f32 + Copy + 'static,
    ) -> (Element, Element) {
        let TopBar { title, icon, leading, trailing, title_style, icon_style, leading_style, trailing_style, after, .. } = self;
        let used = signal(Rect::default());
        let small = crate::parts::icon_button::small_size(&aureole::theme::metrics());
        let lead_state = States::new().open(visible);
        let lead = mount_slots(
            row().style(&part::LEADING.style()).style(&leading_style).child(toggle),
            leading,
            Some((part::LEADING_ITEM.style(), lead_state)),
        )
            .position(move || px(crate::window::lead() + aureole::safe_area().left), move || px(area_rect.get().y + aureole::safe_area().top + (strip() - small) / 2.0))
            .report_bounds(used);
        // 与侧栏占位同步按同一 `slide()` 曲线过渡宽度，既消除 `area_rect` 滞后一帧引起的标题抖动，又把竖线收进占位盒内淡入淡出避免 9px 横跳
        let left_fill = move || {
            let lead_end = used.get().x + used.get().width;
            if lead_end <= 0.0 {
                return 0.0;
            }
            if beside() {
                (lead_end - side()).max(0.0)
            } else {
                (lead_end + DIVIDER_SPACE - edge_closed.get().width).max(0.0)
            }
        };
        let divider_slot = row()
            .width(left_fill)
            .height(pct(100))
            .shrink(0)
            .clip(true)
            .align(Align::Center)
            .justify(Justify::End)
            .transition(Property::Width, crate::motion::slide())
            .child_when(move || !beside() && left_fill() >= DIVIDER_SPACE, || {
                let shown = signal(false);
                rect()
                    .style(&part::DIVIDER.style())
                    .margin_left(0)
                    .name("shell:divider")
                    .opacity(move || if shown.get() { 1.0 } else { 0.0 })
                    .transition(Property::Opacity, Tween::new(ms(160)).ease_out())
                    .exit(Property::Opacity, 0.0)
                    .on_mount(move || shown.set(true))
            });
        // 自己画的窗口按钮钉在窗口右上角；内容区如果浮起来、往里缩了，按重叠宽度让开就行
        let right_reserve = move || {
            let ctrl = controls_rect.get();
            let area = area_rect.get();
            if ctrl.width > 0.0 && area.width > 0.0 {
                (area.x + area.width - ctrl.x).max(0.0)
            } else {
                0.0
            }
        };
        // 右边按钮离上边和右边等距，并让开右侧安全区
        let right_pad = move || {
            let base = if crate::window::owns_controls() { 4.0 } else { ((strip() - small) / 2.0).max(0.0) };
            base + aureole::safe_area().right
        };
        let header = row()
            .style(&part::INTEGRATED.style())
            .name("shell:top")
            .height(move || strip() + aureole::safe_area().top)
            .padding_top(move || aureole::safe_area().top)
            .window_drag_area(crate::window::is_full)
            .child(divider_slot)
            .child(title_view(title, icon, "shell:title", &title_style, &icon_style))
            .child(mount_slots(row().style(&part::TRAILING.style()).style(&trailing_style).padding_right(right_pad), trailing, None))
            .child_when(crate::window::owns_controls, move || rect().width(right_reserve).shrink(0));
        (lead, crate::apply_after(header, after))
    }
}

impl View for TopBar {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] TopBar);

fn title_view(title: Prop<String>, icon: Option<Element>, name: &'static str, title_style: &Style, icon_style: &Style) -> Element {
    match icon {
        Some(icon) => row()
            .style(&part::TITLE_ROW.style())
            .child(row().style(&part::ICON.style()).style(icon_style).child(icon))
            .child(text(title).style(&part::TITLE.style().padding_left(0).padding_right(0)).style(title_style).name(name)),
        None => text(title).style(&part::TITLE.style()).style(title_style).name(name),
    }
}

fn mount_slots(mut container: Element, slots: Vec<TopBarSlot>, item_style: Option<(Style, States)>) -> Element {
    for slot in slots {
        container = match slot {
            TopBarSlot::Static(el) => match &item_style {
                Some((style, states)) => container.child((*el).style_with(style, states)),
                None => container.child(*el),
            },
            TopBarSlot::Conditional { visible, build } => match &item_style {
                Some((style, states)) => {
                    let style = style.clone();
                    let states = states.clone();
                    container.child_when(move || visible(), move || build().style_with(&style, &states))
                }
                None => container.child_when(move || visible(), move || build()),
            },
        };
    }
    container
}

/// 能放进标题栏的：图标按钮（自动小一号）、分栏返回按钮（自动按收起态显隐）、任何元素（原样放）
pub trait TopBarItem {
    /// 建成放进标题栏的元素
    fn into_top_bar(self) -> Element;

    #[doc(hidden)]
    fn into_top_bar_entry(self) -> TopBarEntry
    where
        Self: Sized,
    {
        TopBarEntry(TopBarSlot::Static(Box::new(self.into_top_bar())))
    }
}

impl TopBarItem for IconButton {
    fn into_top_bar(self) -> Element {
        self.compact(true).build()
    }
}

impl TopBarItem for SplitBackButton {
    fn into_top_bar(self) -> Element {
        self.compact(true).build()
    }

    fn into_top_bar_entry(self) -> TopBarEntry {
        let (visible, build) = self.into_conditional(true);
        TopBarEntry(TopBarSlot::Conditional { visible, build })
    }
}

impl TopBarItem for Element {
    fn into_top_bar(self) -> Element {
        self
    }
}
