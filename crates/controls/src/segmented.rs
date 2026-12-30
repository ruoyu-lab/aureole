//! 分段控件：几个选项排成一条，选中的那段垫着一块底，整条一个焦点，方向键切换。逻辑和单选组一样（[`RadioState`]）。

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use reactive::Signal;

use super::parts;
use super::radio::{RadioShared, RadioState};
use super::{Changes, Flag, Press, Stored, caption, on_activate, on_key, part, reader, share};
use aureole_core::{
    ChangeSource, Curve, Direction, Element, FieldValue, FocusHandle, IntoChangeHandler, IntoProp, KeyEvent, Prop, Role, State, Style, View, rect, row,
};

/// 分段控件的构建器；[`segmented`] 是简写。
///
/// ```no_run
/// # use aureole::prelude::*;
/// #[derive(Clone, Copy, PartialEq)]
/// enum View { List, Grid, Map }
/// let view = signal(View::List);
/// Segmented::new(view).option(View::List, "列表").option(View::Grid, "网格").option(View::Map, "地图");
/// // 选中的底块换项时滑过去；每段都按同一基准分配宽度
/// segmented(view, [(View::List, "列表"), (View::Grid, "网格")]).sliding(true).width(240).item_style(&Style::new().basis(0));
/// ```
///
/// 部位：整条（`.style`，浅灰的底、四周留 2 的空）、每一段（[`Segmented::item_style`]，按文字取自然宽度，余宽均分）、
/// 垫在选中那段下面的底块（[`Segmented::indicator_style`]，白底细线框，铺满那一段）。
/// 状态：每一段有自己的悬停、按下，整条的焦点、禁用，勾选是"这一段是选中的"。
///
/// 键盘：整条是一个焦点（Tab 走到整条），← → ↑ ↓ 切换（到头绕回来）。
/// 对辅助技术和单选组一样：单选组，每段是带勾选状态的单选按钮（名字是选项的文字）。
pub struct Segmented<V: 'static> {
    selected: Signal<V>,
    options: Vec<(V, Prop<String>)>,
    disabled: Option<Prop<bool>>,
    focus: Option<FocusHandle>,
    changes: Changes<V>,
    view: Option<Box<dyn FnOnce(RadioState<V>) -> Element>>,
    style: Style,
    item: Style,
    indicator: Style,
    /// 底块滑过去：`Some(None)` 用共享元素默认的曲线
    sliding: Option<Option<Curve>>,
    /// 元素的方法，建好元素时用上
    after: crate::ElementCalls,
}

element_methods!([V: Clone + PartialEq + 'static] Segmented<V>);

/// 每个分段控件的底块一个共享元素的标签，几个分段控件的底块不会飞到彼此那里
static NEXT_TAG: AtomicU64 = AtomicU64::new(0);

impl<V: Clone + PartialEq + 'static> Segmented<V> {
    /// 绑定到 `selected` 的分段控件，用 [`Self::option`] 加选项
    pub fn new(selected: Signal<V>) -> Self {
        Self {
            after: Default::default(),
            selected,
            options: Vec::new(),
            disabled: None,
            focus: None,
            changes: Changes::default(),
            view: None,
            style: Style::new(),
            item: Style::new(),
            indicator: Style::new(),
            sliding: None,
        }
    }

    /// 加一段：值和显示的文字
    pub fn option<S: Into<String> + 'static>(mut self, value: V, label: impl IntoProp<S>) -> Self {
        self.options.push((value, label.into_prop().map(S::into)));
        self
    }

    /// 禁用：整条变淡，不能切换，Tab 跳过
    pub fn disabled(mut self, disabled: impl IntoProp<bool>) -> Self {
        self.disabled = Some(disabled.into_prop());
        self
    }

    /// 用句柄控制整条的焦点；[`super::Label::target`] 用同一个句柄时点标签就让整条获得焦点
    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus = Some(handle);
        self
    }

    /// 选中的底块换段时从原来的位置滑过去（共享元素的飞行：临界阻尼的弹簧，响应 0.4 秒，不回弹；
    /// 系统打开了"减少动态效果"时直接到位）。默认不滑，马上换。底块的位置和大小跟着每段实际的布局走，不用自己算
    pub fn sliding(mut self, sliding: bool) -> Self {
        self.sliding = sliding.then_some(None);
        self
    }

    /// 底块滑过去用这条曲线（同时打开滑动）
    pub fn sliding_with(mut self, curve: impl Into<Curve>) -> Self {
        self.sliding = Some(Some(curve.into()));
        self
    }

    /// 用户换了选项（点击、方向键、辅助技术），参数是新的值。代码里改绑定的信号时不调用
    pub fn on_change<M>(mut self, handler: impl IntoChangeHandler<V, M>) -> Self {
        self.changes.on_change(handler);
        self
    }

    /// 换选项完成：每次换都是完成的，和 [`Segmented::on_change`] 同时调用
    pub fn on_commit<M>(mut self, handler: impl IntoChangeHandler<V, M>) -> Self {
        self.changes.on_commit(handler);
        self
    }

    /// 完全重做界面：逻辑和单选组一样在 [`RadioState`] 上，绑定的信号、`on_change`、`on_commit`、禁用都照常工作。
    /// 样式对象的那些方法这时不起作用，角色、键盘、焦点也要自己写
    pub fn view<C: View>(mut self, view: impl FnOnce(RadioState<V>) -> C + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 改整条的样子（底色、圆角、留的空、段之间的间距）
    pub fn style(mut self, style: &Style) -> Self {
        self.style = self.style.extend(style);
        self
    }

    /// 改每一段的样子：勾选状态是"这一段是选中的"。`.grow(1)` 让各段平分整条的宽度
    pub fn item_style(mut self, style: &Style) -> Self {
        self.item = self.item.extend(style);
        self
    }

    /// 改垫在选中那段下面的底块的样子
    pub fn indicator_style(mut self, style: &Style) -> Self {
        self.indicator = self.indicator.extend(style);
        self
    }

    fn construct(self) -> Element {
        let Segmented { selected, options, disabled, focus, mut changes, view, style, item, indicator, sliding, after: _ } = self;
        let disabled = Flag::new(disabled);
        let values: Rc<Vec<V>> = Rc::new(options.iter().map(|(v, _)| v.clone()).collect());
        let (options, texts): (Vec<_>, Vec<_>) = options
            .into_iter()
            .map(|(v, label)| {
                let (label, text) = share(label);
                ((v, label), reader(text))
            })
            .unzip();
        let field = {
            let (values, texts) = (values.clone(), texts.clone());
            changes.report(move |v: &V| {
                let index = values.iter().position(|o| o == v).unwrap_or(0);
                FieldValue::Choice { index, text: texts.get(index).map(|text| text()).unwrap_or_default() }
            })
        };
        let state = RadioState::new(selected, disabled, Direction::Row, focus, Stored::new(RadioShared::new(values, texts, changes)));
        if let Some(view) = view {
            return view(state).field_handle(field);
        }
        let press = Press::new();
        let bar_states = disabled.state(press.states(), State::Disabled);
        let mut bar = disabled.apply(press.attach(row()).accessibility_role(Role::RadioGroup).field_handle(field));
        if let Some(handle) = focus {
            bar = bar.focus_handle(handle);
        }
        bar = part(bar, &parts::segmented::ROOT.style(), &style, &bar_states);
        let tag = format!("segmented-{}", NEXT_TAG.fetch_add(1, Ordering::Relaxed));
        for (index, (_, label)) in options.into_iter().enumerate() {
            let is = move || state.is_selected(index);
            let own = Press::new();
            let states = disabled.state(own.pointer_states(), State::Disabled).checked(is);
            // 底块只挂在选中的那段里：换段时旧的卸载、新的挂上，同一个标签就从旧的位置飞过来
            let block = {
                let (default, custom, tag) = (parts::segmented::INDICATOR.style(), indicator.clone(), tag.clone());
                move || {
                    let el = part(rect().inset(0), &default, &custom, &aureole_core::States::new());
                    match sliding {
                        Some(Some(curve)) => el.shared_with(tag.clone(), curve),
                        Some(None) => el.shared(tag.clone()),
                        None => el,
                    }
                }
            };
            let (shown, name) = share(label);
            let segment = own.attach_pointer(row()).accessibility_role(Role::RadioButton).accessibility_name(name).accessibility_checked(is);
            let segment = on_activate(part(segment, &parts::segmented::ITEM.style(), &item, &states), move |source: ChangeSource| state.choose(index, source));
            bar = bar.child(segment.child_when(is, block).child(caption(shown)));
        }
        on_key(bar, move |e: &KeyEvent| state.handle_key(e))
    }
}

impl<V: Clone + PartialEq + 'static> View for Segmented<V> {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 分段控件的简写：`segmented(view, [(View::List, "列表"), (View::Grid, "网格")])`
pub fn segmented<V: Clone + PartialEq + 'static, L: Into<String>>(selected: Signal<V>, options: impl IntoIterator<Item = (V, L)>) -> Segmented<V> {
    options.into_iter().fold(Segmented::new(selected), |s, (v, l)| s.option(v, l.into()))
}
