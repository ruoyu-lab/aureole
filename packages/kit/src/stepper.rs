//! 步骤条：指示多步流程的当前进度（横向或 `.vertical()` 纵向），支持已完成/当前/待进行/出错状态，以及点击已走过的步骤回退。
//!
//! 只负责步骤指示与导航，每一步的表单校验和「上一步 / 下一步」按钮直接配合 [`crate::form`] 与 [`crate::actions`] 拼出来。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::{IntoProp, Prop};

use crate::glyphs;
use crate::parts::stepper as part;

/// 单步的显示状态
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StepStatus {
    /// 尚未到达
    Pending,
    /// 当前正在进行
    Active,
    /// 已完成（圆圈内显示对勾）
    Done,
    /// 出错（危险色提示）
    Error,
}

impl IntoProp<StepStatus> for StepStatus {
    fn into_prop(self) -> Prop<StepStatus> {
        Prop::Static(self)
    }
}

/// 步骤条里的一步，[`step`] 建（也可直接传 `&str` / `String` 给 [`Stepper::step`]）
pub struct Step {
    title: crate::SharedText,
    note: Option<crate::SharedText>,
    error: Rc<dyn Fn() -> bool>,
    status: Option<Rc<dyn Fn() -> StepStatus>>,
}

/// 标题是 `title` 的一步
pub fn step<S: Into<String> + 'static>(title: impl IntoProp<S>) -> Step {
    Step { title: crate::shared_text(title), note: None, error: Rc::new(|| false), status: None }
}

impl From<&'static str> for Step {
    fn from(title: &'static str) -> Self {
        step(title)
    }
}

impl From<String> for Step {
    fn from(title: String) -> Self {
        step(title)
    }
}

impl Step {
    /// 标题下面的补充说明（次要文字）
    pub fn note<S: Into<String> + 'static>(mut self, note: impl IntoProp<S>) -> Self {
        self.note = Some(crate::shared_text(note));
        self
    }

    /// 这一步是否出错（为 `true` 时显示危险色标记与文字，优先级高于默认的进行中/已完成推导）
    pub fn error(mut self, error: impl IntoProp<bool>) -> Self {
        self.error = shared_prop(error.into_prop());
        self
    }

    /// 手动指定这一步的状态（不设时按当前步索引与 `.error(..)` 自动推导）
    pub fn status(mut self, status: impl IntoProp<StepStatus>) -> Self {
        self.status = Some(shared_prop(status.into_prop()));
        self
    }

    fn resolve(&self, index: usize, current: Signal<usize>) -> Rc<dyn Fn() -> StepStatus> {
        if let Some(custom) = &self.status {
            return custom.clone();
        }
        let error = self.error.clone();
        Rc::new(move || {
            if error() {
                StepStatus::Error
            } else {
                match index.cmp(&current.get()) {
                    std::cmp::Ordering::Less => StepStatus::Done,
                    std::cmp::Ordering::Equal => StepStatus::Active,
                    std::cmp::Ordering::Greater => StepStatus::Pending,
                }
            }
        })
    }
}

/// 单步的只读信息，传给 [`Stepper::step_view`]
#[derive(Clone)]
pub struct StepInfo {
    index: usize,
    title: crate::SharedText,
    note: Option<crate::SharedText>,
}

impl StepInfo {
    /// 这一步的序号（从 0 起）
    pub fn index(&self) -> usize {
        self.index
    }

    /// 这一步的标题文字，响应式
    pub fn title(&self) -> String {
        (self.title)()
    }

    /// 这一步的补充说明，响应式；未设时为 `None`
    pub fn note(&self) -> Option<String> {
        self.note.as_ref().map(|n| n())
    }
}

type StepViewFn = Rc<dyn Fn(&StepInfo, StepStatus) -> Element>;
type StepperCustomView = Box<dyn FnOnce(StepperState) -> Element>;

struct StepperShared {
    infos: Vec<StepInfo>,
    resolved: Vec<Rc<dyn Fn() -> StepStatus>>,
    direction: Direction,
    interactive: bool,
    allow_jump: bool,
    on_change: Option<Rc<dyn Fn(usize)>>,
}

/// 步骤条的无头状态（`Copy`）：持有当前步骤、每步实时状态推导、跳转策略与键盘导航逻辑；
/// 默认步骤条界面也只调用这里的公开方法。通过 [`Stepper::view`] 完全替换默认界面时可直接驱动交互
#[derive(Clone, Copy)]
pub struct StepperState {
    current: Signal<usize>,
    shared: crate::Stored<StepperShared>,
}

impl StepperState {
    /// 当前所在步骤序号（从 0 起），响应式
    pub fn current(self) -> usize {
        self.current.get()
    }

    /// 全部步骤只读信息（按顺序）
    pub fn steps(self) -> Vec<StepInfo> {
        self.shared.get().infos.clone()
    }

    /// 总步骤数
    pub fn len(self) -> usize {
        self.shared.get().infos.len()
    }

    /// 是否没有步骤
    pub fn is_empty(self) -> bool {
        self.shared.get().infos.is_empty()
    }

    /// 排布方向（横向或纵向）
    pub fn direction(self) -> Direction {
        self.shared.get().direction
    }

    /// 是否允许点击与键盘切换步骤
    pub fn is_interactive(self) -> bool {
        self.shared.get().interactive
    }

    /// 是否允许跳过当前步直接切到后续步骤
    pub fn allows_jump(self) -> bool {
        self.shared.get().allow_jump
    }

    /// 第 `index` 步此刻的状态，响应式；越界返回 [`StepStatus::Pending`]
    pub fn status_of(self, index: usize) -> StepStatus {
        let shared = self.shared.get();
        shared.resolved.get(index).map_or(StepStatus::Pending, |f| f())
    }

    /// 第 `index` 步此刻是否可被点击切换，响应式
    pub fn can_select(self, index: usize) -> bool {
        let shared = self.shared.get();
        if !shared.interactive || index >= shared.infos.len() {
            return false;
        }
        let cur = self.current.get();
        (shared.allow_jump && index != cur) || index < cur
    }

    /// 第 `index` 步此刻是否允许获得键盘焦点，响应式
    pub fn can_focus(self, index: usize) -> bool {
        let shared = self.shared.get();
        if !shared.interactive || index >= shared.infos.len() {
            return false;
        }
        shared.allow_jump || index <= self.current.get()
    }

    /// 切到第 `index` 步（受 `interactive` 与 `allow_jump` 约束）；实际改变时更新信号并触发 `on_change`
    pub fn select(self, index: usize) {
        let shared = self.shared.get();
        if !shared.interactive || index >= shared.infos.len() {
            return;
        }
        let cur = self.current.get_untracked();
        if index == cur || (!shared.allow_jump && index > cur) {
            return;
        }
        self.current.set(index);
        if let Some(cb) = &shared.on_change {
            cb(index);
        }
    }

    /// 按步长切换步骤（遵守 `allow_jump` 上界）；实际切换时返回 `true`
    pub fn step(self, delta: isize) -> bool {
        let shared = self.shared.get();
        let total = shared.infos.len();
        if !shared.interactive || total == 0 {
            return false;
        }
        let cur = self.current.get_untracked();
        let max_target = if shared.allow_jump { total.saturating_sub(1) } else { cur.min(total.saturating_sub(1)) } as isize;
        let next = (cur as isize + delta).clamp(0, max_target) as usize;
        drop(shared);
        if next != cur {
            self.select(next);
            true
        } else {
            false
        }
    }

    /// 处理方向键导航（横向响应左右、纵向响应上下）；消费按键时返回 `true`
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        if !self.is_interactive() || self.is_empty() {
            return false;
        }
        let vertical = matches!(self.direction(), Direction::Column);
        let delta: isize = match (vertical, e.is("ArrowLeft"), e.is("ArrowRight"), e.is("ArrowUp"), e.is("ArrowDown")) {
            (false, true, _, _, _) | (true, _, _, true, _) => -1,
            (false, _, true, _, _) | (true, _, _, _, true) => 1,
            _ => return false,
        };
        self.step(delta)
    }
}

/// 步骤条，[`stepper`] 建
pub struct Stepper {
    current: Signal<usize>,
    steps: Vec<Step>,
    direction: Direction,
    interactive: bool,
    allow_jump: bool,
    on_change: Option<Rc<dyn Fn(usize)>>,
    step_style: Style,
    dot_style: Style,
    connector_style: Style,
    title_style: Style,
    note_style: Style,
    step_view: Option<StepViewFn>,
    view: Option<StepperCustomView>,
    after: crate::ElementCalls,
}

/// 当前步骤绑定到 `current`（从 0 起；等于总步数时全部步骤显示为已完成）。
///
/// 默认横向排布，点已走过的步骤可以回退；调用 `.vertical()` 切为纵向，`.allow_jump(true)` 允许跳到任意一步。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// let current = signal(1usize);
/// stepper(current)
///     .step("选择数据源")
///     .step(step("配置同步").note("校验凭证"))
///     .step("完成");
/// ```
pub fn stepper(current: Signal<usize>) -> Stepper {
    Stepper {
        current,
        steps: Vec::new(),
        direction: Direction::Row,
        interactive: true,
        allow_jump: false,
        on_change: None,
        step_style: Style::new(),
        dot_style: Style::new(),
        connector_style: Style::new(),
        title_style: Style::new(),
        note_style: Style::new(),
        step_view: None,
        view: None,
        after: Vec::new(),
    }
}

impl Stepper {
    /// 加一步（可直接传 `"标题"`，或用 [`step`]`("标题").note(..).error(..)` 定制）
    pub fn step(mut self, step: impl Into<Step>) -> Self {
        self.steps.push(step.into());
        self
    }

    /// 纵向排列（默认横向）
    pub fn vertical(mut self) -> Self {
        self.direction = Direction::Column;
        self
    }

    /// 排布方向（`Direction::Row` 横向，`Direction::Column` 纵向）
    pub fn direction(mut self, direction: Direction) -> Self {
        self.direction = direction;
        self
    }

    /// 是否允许点击和方向键切换步骤（默认 `true`；设为 `false` 时只作进度展示）
    pub fn interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }

    /// 是否允许点击跳到尚未到达的后续步骤（默认 `false`，只允许点已完成步骤回退）
    pub fn allow_jump(mut self, allow: bool) -> Self {
        self.allow_jump = allow;
        self
    }

    /// 用户点击或按方向键切到某一步时调用（代码里直接改 `current` 信号时不触发）
    pub fn on_change(mut self, handler: impl Fn(usize) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    /// 覆写单步外框容器样式
    pub fn step_style(mut self, style: &Style) -> Self {
        self.step_style = self.step_style.extend(style);
        self
    }

    /// 覆写单步圆圈徽标样式
    pub fn dot_style(mut self, style: &Style) -> Self {
        self.dot_style = self.dot_style.extend(style);
        self
    }

    /// 覆写步骤间连接线样式（支持 `selected` 表示该步已完成）
    pub fn connector_style(mut self, style: &Style) -> Self {
        self.connector_style = self.connector_style.extend(style);
        self
    }

    /// 覆写步骤标题文字样式
    pub fn title_style(mut self, style: &Style) -> Self {
        self.title_style = self.title_style.extend(style);
        self
    }

    /// 覆写步骤补充说明文字样式
    pub fn note_style(mut self, style: &Style) -> Self {
        self.note_style = self.note_style.extend(style);
        self
    }

    /// 自定义每一步的内容（替代默认的圆圈与标题/说明组合，外层点击、方向键导航、无障碍与步骤间连接线仍保留）。
    /// 参数 `info` 是单步信息，`status` 是该步此刻状态
    pub fn step_view<V: View>(mut self, view: impl Fn(&StepInfo, StepStatus) -> V + 'static) -> Self {
        self.step_view = Some(Rc::new(move |info, status| view(info, status).into_element()));
        self
    }

    /// 完全替换默认界面：当前步推导、错误覆盖、跳转限制与键盘导航逻辑保留在 [`StepperState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(StepperState) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`
    pub fn build(self) -> Element {
        let Stepper { current, steps, direction, interactive, allow_jump, on_change, step_style, dot_style, connector_style, title_style, note_style, step_view, view, after } = self;
        let resolved: Vec<Rc<dyn Fn() -> StepStatus>> = steps.iter().enumerate().map(|(i, s)| s.resolve(i, current)).collect();
        let infos: Vec<StepInfo> = steps.into_iter().enumerate().map(|(i, s)| StepInfo { index: i, title: s.title, note: s.note }).collect();
        let state = StepperState { current, shared: crate::Stored::new(StepperShared { infos, resolved, direction, interactive, allow_jump, on_change }) };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }

        let all_steps = state.steps();
        let total = state.len();
        let vertical = matches!(state.direction(), Direction::Column);
        let m = aureole::theme::metrics();
        let badge_size = part::badge_size(&m);
        let mark_size = part::mark_size(&m);
        let conn_min_h = part::connector_min_height(&m);
        let conn_min_w = part::connector_min_width(&m);
        let conn_gap_x = part::connector_gap_x(&m);
        let vert_gap = part::vertical_step_gap(&m);

        let make_badge = move |index: usize| {
            row()
                .style_when(move || state.status_of(index) == StepStatus::Pending, &part::BADGE_PENDING.style())
                .style_when(move || state.status_of(index) == StepStatus::Active, &part::BADGE_ACTIVE.style())
                .style_when(move || state.status_of(index) == StepStatus::Done, &part::BADGE_DONE.style())
                .style_when(move || state.status_of(index) == StepStatus::Error, &part::BADGE_ERROR.style())
                .style(&part::BADGE.style())
                .style(&dot_style)
                .name(format!("step:badge:{index}"))
                .transition(Property::Background, crate::motion::fade(140))
                .transition(Property::BorderColor, crate::motion::fade(140))
                .child_keyed(move || state.status_of(index), move |st| match st {
                    StepStatus::Done => glyphs::task_check().size(mark_size, mark_size).shrink(0),
                    StepStatus::Error => glyphs::close(mark_size).shrink(0),
                    StepStatus::Active | StepStatus::Pending => text(format!("{}", index + 1)).tabular_numbers(true),
                })
        };

        let make_text = move |info: &StepInfo| {
            let index = info.index();
            let title_info = info.clone();
            let mut col = column().gap(2).min_width(0).child(
                row().min_height(badge_size).align(Align::Center).child(
                    text(move || title_info.title())
                        .style_when(move || state.status_of(index) == StepStatus::Pending, &part::TITLE_PENDING.style())
                        .style_when(move || state.status_of(index) == StepStatus::Active, &part::TITLE_ACTIVE.style())
                        .style_when(move || state.status_of(index) == StepStatus::Done, &part::TITLE_DONE.style())
                        .style_when(move || state.status_of(index) == StepStatus::Error, &part::TITLE_ERROR.style())
                        .style(&part::TITLE.style())
                        .style(&title_style),
                ),
            );
            if info.note().is_some() {
                let note_info = info.clone();
                col = col.child(text(move || note_info.note().unwrap_or_default()).style(&part::NOTE.style()).style(&note_style));
            }
            col
        };

        let make_item = |info: &StepInfo, body: Element| {
            let index = info.index();
            let a11y_info = info.clone();
            let mut item = body
                .name(format!("step:{index}"))
                .accessibility_role(if state.is_interactive() { Role::Button } else { Role::ListItem })
                .accessibility_name(move || {
                    let status = state.status_of(index);
                    let title = a11y_info.title();
                    crate::texts::with_kit_texts(|t| {
                        let st = match status {
                            StepStatus::Done => t.step_done.as_str(),
                            StepStatus::Active => t.step_active.as_str(),
                            StepStatus::Error => t.step_error.as_str(),
                            StepStatus::Pending => t.step_pending.as_str(),
                        };
                        t.format_step(index + 1, &title, st)
                    })
                });
            if state.is_interactive() {
                item = item
                    .focusable(move || state.can_focus(index))
                    .cursor(move || if state.can_select(index) { Cursor::Pointer } else { Cursor::Default })
                    .on_click(move || state.select(index));
            }
            item
        };

        let container = if vertical {
            let mut list = column().style(&part::ROOT.style()).accessibility_role(Role::Navigation);
            for info in &all_steps {
                let i = info.index();
                let is_last = i + 1 == total;
                let step_row = if let Some(render) = step_view.clone() {
                    let info_view = info.clone();
                    row().style(&part::ITEM.style()).style(&step_style).align(Align::Stretch).child_keyed(move || state.status_of(i), move |st| render(&info_view, st))
                } else {
                    let badge = make_badge(i);
                    let mut gutter = column().width(badge_size).shrink(0).align(Align::Center).child(badge);
                    if !is_last {
                        let line_states = States::new().selected(move || state.status_of(i) == StepStatus::Done);
                        gutter = gutter.child(
                            rect()
                                .style_with(&part::CONNECTOR.style(), &line_states)
                                .style_with(&connector_style, &line_states)
                                .width(1.5)
                                .grow(1)
                                .min_height(conn_min_h)
                                .margin_top(4)
                                .margin_bottom(4)
                                .transition(Property::Background, crate::motion::fade(160)),
                        );
                    }
                    let content = column()
                        .grow(1)
                        .min_width(0)
                        .padding_bottom(if is_last { 0.0 } else { vert_gap })
                        .child(make_text(info));
                    row().style(&part::ITEM.style()).style(&step_style).align(Align::Stretch).child(gutter).child(content)
                };
                list = list.child(make_item(info, step_row));
            }
            list
        } else {
            let mut bar = row().style(&part::ROOT.style()).align(Align::Start).accessibility_role(Role::Navigation);
            for info in &all_steps {
                let i = info.index();
                let is_last = i + 1 == total;
                let step_box = if let Some(render) = step_view.clone() {
                    let info_view = info.clone();
                    row().style(&part::ITEM.style()).style(&step_style).shrink(0).align(Align::Start).child_keyed(move || state.status_of(i), move |st| render(&info_view, st))
                } else {
                    row()
                        .style(&part::ITEM.style())
                        .style(&step_style)
                        .shrink(0)
                        .align(Align::Start)
                        .child(make_badge(i))
                        .child(make_text(info))
                };
                bar = bar.child(make_item(info, step_box));
                if !is_last {
                    let line_states = States::new().selected(move || state.status_of(i) == StepStatus::Done);
                    bar = bar.child(
                        rect()
                            .style_with(&part::CONNECTOR.style(), &line_states)
                            .style_with(&connector_style, &line_states)
                            .name(format!("step:connector:{i}"))
                            .height(1.5)
                            .grow(1)
                            .min_width(conn_min_w)
                            .margin_top((badge_size - 1.5) * 0.5)
                            .margin_left(conn_gap_x)
                            .margin_right(conn_gap_x)
                            .transition(Property::Background, crate::motion::fade(160)),
                    );
                }
            }
            bar
        };

        let el = if state.is_interactive() && !state.is_empty() {
            container.on_key_down(move |e: &KeyEvent| {
                if state.handle_key(e) {
                    e.stop_propagation();
                }
            })
        } else {
            container
        };

        crate::apply_after(el, after)
    }
}

impl View for Stepper {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Stepper);

fn shared_prop<T: Copy + 'static>(prop: Prop<T>) -> Rc<dyn Fn() -> T> {
    match prop {
        Prop::Static(v) => Rc::new(move || v),
        Prop::Dynamic(f) => Rc::from(f),
    }
}
