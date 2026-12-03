//! 窗口顶上单独的一条标题栏：标题一直看得到，左边、右边能放按钮，侧栏和内容区都在它下面。
//! 交给 [`crate::Shell::top_bar`]；不要它时外壳是一体的：侧栏和内容直接顶到窗口上边。

use aureole::Prop;
use aureole::prelude::*;

use crate::IconButton;
use crate::parts::top_bar as part;

/// 顶部标题栏，[`top_bar`] 建
pub struct TopBar {
    title: Prop<String>,
    leading: Vec<Element>,
    trailing: Vec<Element>,
}

/// 标题是 `title` 的一条（文字或者绑定：文档名、工作区名）
pub fn top_bar<S: Into<String> + 'static>(title: impl IntoProp<S>) -> TopBar {
    TopBar { title: crate::text_prop(title), leading: Vec::new(), trailing: Vec::new() }
}

impl TopBar {
    /// 左边的按钮（后退、前进、搜索），排在收起侧栏的按钮后面，可以加几个。图标按钮在这里自动小一号
    pub fn leading(mut self, item: impl TopBarItem) -> Self {
        self.leading.push(item.into_top_bar());
        self
    }

    /// 右边的按钮（分享、更多），可以加几个。图标按钮在这里自动小一号
    pub fn trailing(mut self, item: impl TopBarItem) -> Self {
        self.trailing.push(item.into_top_bar());
        self
    }

    /// 建成元素。`toggle` 是收起侧栏的按钮；侧栏在旁边时占多宽由 `side` 给，标题和内容区的左边对齐
    pub(crate) fn build(self, toggle: Element, side: impl Fn() -> f32 + 'static) -> Element {
        let TopBar { title, leading, trailing } = self;
        let used = signal(Rect::default());
        let lead = leading.into_iter().fold(row().style(&part::LEADING.style()).padding_left(crate::window::lead).child(toggle), Element::child);
        // 左边的按钮放不满侧栏的宽：补到内容区的左边；侧栏藏起来时标题跟过来
        let fill = move || (side() - used.get().width).max(0.0);
        let bar = row()
            .style(&part::ROOT.style())
            .name("shell:top")
            .window_drag_area(crate::window::is_full)
            .child(lead.report_bounds(used))
            .child(rect().width(fill).shrink(0).transition(Property::Width, crate::motion::slide()))
            .child(text(title).style(&part::TITLE.style()).name("shell:title"))
            .child(trailing.into_iter().fold(row().style(&part::TRAILING.style()), Element::child));
        bar.child_when(crate::window::owns_controls, || crate::window::controls().height(pct(100)))
    }
}

/// 能放进标题栏的：图标按钮（自动小一号）、任何元素（原样放）
pub trait TopBarItem {
    /// 建成放进标题栏的元素
    fn into_top_bar(self) -> Element;
}

impl TopBarItem for IconButton {
    fn into_top_bar(self) -> Element {
        self.compact().build()
    }
}

impl TopBarItem for Element {
    fn into_top_bar(self) -> Element {
        self
    }
}
