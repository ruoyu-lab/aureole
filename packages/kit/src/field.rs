//! 表单的一项：名字、控件、说明，填错了在下面说哪里错；[`Form`] 把几项管在一起，提交时一次标出所有的错。
//!
//! 错误什么时候出现：用户改过这一项、离开它（或者停下来一会儿）以后，以及提交的时候。一打开就全是红的、
//! 刚打第一个字就说不对，都不会发生；已经显示的错误边改边更新，改对了马上消失。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use aureole::controls::{FileValue, PickerValue};
use aureole::prelude::*;
use aureole::{Timer, on_cleanup};

use crate::SharedText;
use crate::parts::field as part;

/// 何时开始向用户显示错误。提交后所有字段都即时更新。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationTrigger {
    /// 第一次用户编辑时。
    Change,
    /// 失去焦点时。
    Blur,
    /// 编辑后停顿指定时长，或者编辑后失去焦点时。
    Idle(Duration),
    /// 只在主动校验或提交时。
    Submit,
}

impl Default for ValidationTrigger {
    fn default() -> Self {
        Self::Idle(Duration::from_secs(1))
    }
}

/// 一条字段错误。可以在错误摘要里用 [`FormIssue::focus`] 跳回对应控件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormIssue {
    /// 字段标签。
    pub label: String,
    /// 第一条不满足的规则给出的提示。
    pub message: String,
    focus: FocusHandle,
}

impl FormIssue {
    /// 把键盘焦点移回这个字段。
    pub fn focus(&self) {
        self.focus.focus();
    }
}

/// 管理已挂载字段的校验、编辑基线与提交状态。通过 [`form`] 创建。
#[derive(Clone, Copy)]
pub struct Form {
    items: Signal<Vec<Item>>,
    revealed: Signal<bool>,
    pending: Signal<Option<u64>>,
    task: Signal<Option<aureole::LocalTask>>,
    submit_error: Signal<Option<String>>,
}

#[derive(Clone)]
struct Item {
    id: u64,
    state: FieldState,
    bounds: Signal<Rect>,
    restore: Rc<dyn Fn()>,
    commit: Rc<dyn Fn()>,
}

/// 一条规则。通过时返回 None。
type Check<T> = Box<dyn Fn(&T) -> Option<String>>;

/// 创建表单。字段和控件共享同一个值，跨字段规则可直接读取其他信号。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// let email = signal(String::new());
/// let profile = form();
/// column()
///     .child(profile.field("邮箱", email).required()
///         .validate(|s| (!s.contains('@')).then_some("请填写完整邮箱"))
///         .control(text_field))
///     .child(button("保存").on_click(move || profile.submit(|| profile.commit())));
/// ```
pub fn form() -> Form {
    let form = Form {
        items: signal(Vec::new()),
        revealed: signal(false),
        pending: signal(None),
        task: signal(None),
        submit_error: signal(None),
    };
    // 也可能从表单之外的快捷键启动提交。表单先被释放时必须丢弃尚未完成的任务。
    on_cleanup(move || form.cancel_submit());
    form
}

// 异步动作随创建它的作用域取消。按钮先于表单卸载时同样要解除防重入。
struct Submission(Form, u64);

impl Drop for Submission {
    fn drop(&mut self) {
        let form = self.0;
        if untracked(|| form.pending.try_get()) == Some(Some(self.1)) {
            batch(|| {
                form.task.set(None);
                form.pending.set(None);
            });
        }
    }
}

impl Form {
    /// 创建字段。注册时的值是第一次重置的目标。
    pub fn field<T: Clone + PartialEq + 'static, S: Into<String> + 'static>(
        self,
        label: impl IntoProp<S>,
        value: Signal<T>,
    ) -> Field<T> {
        Field { form: Some(self), ..field(label, value) }
    }

    /// 所有字段是否都满足规则，独立于错误是否显示。
    pub fn is_valid(self) -> bool {
        self.items.with(|items| items.iter().all(|i| i.state.error().is_none()))
    }

    /// 当前值是否与注册或上次确认保存时的值不同。
    pub fn is_dirty(self) -> bool {
        self.items.with(|items| items.iter().any(|i| i.state.is_dirty()))
    }

    /// 按布局从上到下、从左到右返回所有错误，不触发提示或移动焦点。
    pub fn errors(self) -> Vec<FormIssue> {
        self.issues(false)
    }

    /// 按布局顺序返回已经显示的错误，适合做可点击的错误摘要。
    pub fn shown_errors(self) -> Vec<FormIssue> {
        self.issues(true)
    }

    fn issues(self, shown: bool) -> Vec<FormIssue> {
        self.items.with(|items| {
            let mut errors = items
                .iter()
                .filter_map(|item| {
                    let state = item.state;
                    let message = if shown { state.shown_error() } else { state.error() }?;
                    Some((item.bounds.get(), FormIssue { message, label: state.label(), focus: state.focus }))
                })
                .collect::<Vec<_>>();
            // 条件项挂载较晚，按注册时间选第一项会跳过它。尚未布局时保持注册顺序。
            errors.sort_by(|(a, _), (b, _)| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
            errors.into_iter().map(|(_, issue)| issue).collect()
        })
    }

    /// 立即显示错误，聚焦第一项。返回是否全部通过。
    pub fn validate(self) -> bool {
        let wrong = untracked(|| self.errors().first().map(|e| e.focus));
        self.revealed.set_if_changed(true);
        if let Some(focus) = wrong {
            focus.focus();
        }
        wrong.is_none()
    }

    /// 校验通过且没有进行中的提交时执行动作。保存成功后用 [`Form::commit`] 确认基线。
    pub fn submit(self, done: impl FnOnce()) {
        if self.pending.get_untracked().is_none() && self.validate() {
            self.submit_error.set_if_changed(None);
            done();
        }
    }

    /// 异步提交，进行中忽略重复操作。失败信息可通过 [`Form::submit_error`] 读取。
    pub fn submit_async<F: Future<Output = Result<(), String>> + 'static>(self, start: impl FnOnce() -> F) {
        self.submit(|| {
            batch(|| {
                let ticket = crate::host::next_id();
                let guard = Submission(self, ticket);
                self.pending.set(Some(ticket));
                let future = start();
                if self.pending.get_untracked() != Some(ticket) {
                    return;
                }
                let task = aureole::spawn_local(async move {
                    let result = future.await;
                    if self.pending.try_get() == Some(Some(ticket)) {
                        self.submit_error.set(result.err());
                    }
                    drop(guard);
                });
                self.task.set(Some(task));
            })
        });
    }

    /// 异步提交是否仍在进行，响应式。
    pub fn is_submitting(self) -> bool {
        self.pending.get().is_some()
    }

    /// 上次异步提交失败的信息，响应式。
    pub fn submit_error(self) -> Option<String> {
        self.submit_error.get()
    }

    /// 取消正在等待的本地提交任务。不能撤回远端已经执行的操作。
    pub fn cancel_submit(self) {
        batch(|| {
            let task = self.task.get_untracked();
            self.pending.set_if_changed(None);
            if let Some(task) = task {
                self.task.set(None);
                task.cancel();
            }
        });
    }

    /// 只清理提示、触碰状态和停顿计时，保留值和编辑基线。
    pub fn clear_validation(self) {
        batch(|| {
            self.revealed.set_if_changed(false);
            self.submit_error.set_if_changed(None);
            self.items.with_untracked(|items| {
                for item in items {
                    item.state.clear_validation();
                }
            });
        });
    }

    /// 恢复所有已注册字段的基线，取消进行中的提交并清理提示。
    pub fn reset(self) {
        batch(|| {
            self.cancel_submit();
            self.items.with_untracked(|items| {
                for item in items {
                    (item.restore)();
                }
            });
            self.clear_validation();
        });
    }

    /// 把当前值设为新的重置基线。适合在保存成功或载入新记录后调用。
    pub fn commit(self) {
        batch(|| {
            self.items.with_untracked(|items| {
                for item in items {
                    (item.commit)();
                }
            });
            self.clear_validation();
        });
    }
}

struct FieldShared {
    label: SharedText,
    note: Option<SharedText>,
    required: bool,
    error: Memo<Option<String>>,
    cancel_pause: Rc<dyn Fn()>,
    control: RefCell<Option<Control>>,
}

/// 表单项的无头状态（`Copy`）：管理规则校验、编辑停顿防抖、失焦/提交触发与关联 [`Form`] 注册；
/// 默认表单项界面也只调用这里的公开方法。通过 [`Field::view`] 完全替换默认界面时可直接驱动校验与提示展示
#[derive(Clone, Copy)]
pub struct FieldState {
    focus: FocusHandle,
    edits: Signal<u32>,
    settled: Signal<bool>,
    shown: Memo<Option<String>>,
    dirty: Memo<bool>,
    touched: Signal<bool>,
    trigger: ValidationTrigger,
    shared: crate::Stored<FieldShared>,
}

impl FieldState {
    /// 提供调试器可见的字段元数据，不读取或上报输入内容和错误文案。
    #[cfg(feature = "devtools")]
    pub fn inspection(self) -> aureole::devtools::Inspection {
        use aureole::devtools::Inspection;
        let Some(field) = self.shared.try_get() else { return Inspection::new("已卸载的表单项") };
        let yes = |b| if b { "是" } else { "否" };
        let trigger = match self.trigger {
            ValidationTrigger::Blur => "失焦".to_owned(),
            ValidationTrigger::Change => "编辑".to_owned(),
            ValidationTrigger::Idle(d) => format!("失焦或停顿 {} ms", d.as_millis()),
            ValidationTrigger::Submit => "提交".to_owned(),
        };
        let validation = if self.shown_error().is_some() {
            "错误已显示"
        } else if self.error().is_some() {
            "错误未显示"
        } else {
            "通过"
        };
        Inspection::new("表单项")
            .field("必填", yes(field.required))
            .field("校验时机", trigger)
            .field("校验", validation)
            .field("已交互", yes(self.is_touched()))
            .field("值已更改", yes(self.is_dirty()))
    }

    /// 字段名称，响应式
    pub fn label(self) -> String {
        (self.shared.get().label)()
    }

    /// 字段补充说明，响应式；未设时为 `None`
    pub fn note(self) -> Option<String> {
        self.shared.get().note.as_ref().map(|n| n())
    }

    /// 是否标记了必填
    pub fn is_required(self) -> bool {
        self.shared.get().required
    }

    /// 原始校验结果（无论是否已到显示时机），响应式
    pub fn error(self) -> Option<String> {
        self.shared.get().error.get()
    }

    /// 此刻应当展示给用户的错误（失焦/停顿或表单提交后才为 `Some`），响应式
    pub fn shown_error(self) -> Option<String> {
        self.shown.get()
    }

    /// 底部提示文字：有应显示的错误时返回错误，否则返回说明文字，都没有时返回空串，响应式
    pub fn hint(self) -> String {
        self.shown_error().or_else(|| self.note()).unwrap_or_default()
    }

    /// 当前值是否偏离编辑基线。
    pub fn is_dirty(self) -> bool {
        self.dirty.get()
    }

    /// 用户是否编辑过此项或离开过此项。
    pub fn is_touched(self) -> bool {
        self.touched.get()
    }

    /// 是否已经进入“改完过”（失焦或停顿计时到期），响应式
    pub fn is_settled(self) -> bool {
        self.settled.get()
    }

    /// 控件绑定的焦点句柄（传给自定义 `label(..).target(..)` 或控件 `.focus_handle(..)`）
    pub fn focus_handle(self) -> FocusHandle {
        self.focus
    }

    /// 标记用户编辑了一次字段值（启动或刷新停顿防抖计时）
    pub fn mark_edited(self) {
        self.touched.set_if_changed(true);
        if self.trigger == ValidationTrigger::Change {
            self.settled.set_if_changed(true);
        }
        self.edits.update(|n| *n = n.saturating_add(1));
    }

    /// 标记控件失去焦点，按字段的触发时机决定是否展示错误。
    pub fn mark_blurred(self) {
        self.touched.set_if_changed(true);
        if self.trigger == ValidationTrigger::Blur
            || matches!(self.trigger, ValidationTrigger::Idle(_)) && self.edits.get_untracked() > 0
        {
            (self.shared.get().cancel_pause)();
            self.settled.set_if_changed(true);
        }
    }

    fn clear_validation(self) {
        (self.shared.get().cancel_pause)();
        self.edits.set_if_changed(0);
        self.touched.set_if_changed(false);
        self.settled.set_if_changed(false);
    }

    /// 取出通过 [`Field::control`] 传入的控件元素（若未设或已取出则返回 `None`）
    pub fn control(self) -> Option<Element> {
        self.shared.get().control.borrow_mut().take().map(|c| c.el)
    }

    /// 取出通过 [`Field::control`] 传入的控件元素及是否占满一行的标记
    fn take_control_with_stretch(self) -> Option<Control> {
        self.shared.get().control.borrow_mut().take()
    }
}

type FieldCustomView = Box<dyn FnOnce(FieldState) -> Element>;

/// 表单的一项，[`field`]、[`Form::field`] 建
pub struct Field<T: 'static> {
    value: Signal<T>,
    trigger: ValidationTrigger,
    label: SharedText,
    note: Option<SharedText>,
    required: bool,
    checks: Vec<Check<T>>,
    form: Option<Form>,
    control: Option<Control>,
    focus: FocusHandle,
    title_style: Style,
    label_style: Style,
    required_style: Style,
    control_style: Style,
    note_style: Style,
    error_style: Style,
    view: Option<FieldCustomView>,
    after: crate::ElementCalls,
}

/// 要填的控件：建好的元素，要不要占满一行
struct Control {
    el: Element,
    stretch: bool,
}

/// 不在表单里的一项，名字是 `label`
pub fn field<T: Clone + PartialEq + 'static, S: Into<String> + 'static>(label: impl IntoProp<S>, value: Signal<T>) -> Field<T> {
    Field {
        value,
        trigger: ValidationTrigger::default(),
        label: crate::shared_text(label),
        note: None,
        required: false,
        checks: Vec::new(),
        form: None,
        control: None,
        focus: FocusHandle::new(),
        title_style: Style::new(),
        label_style: Style::new(),
        required_style: Style::new(),
        control_style: Style::new(),
        note_style: Style::new(),
        error_style: Style::new(),
        view: None,
        after: Vec::new(),
    }
}

impl<T: Clone + PartialEq + 'static> Field<T> {
    /// 控件下面的说明；有错时换成错误
    pub fn note<S: Into<String> + 'static>(mut self, note: impl IntoProp<S>) -> Self {
        self.note = Some(crate::shared_text(note));
        self
    }

    /// 非空校验始终先于自定义规则。重复调用只添加一次。
    pub fn required(mut self) -> Self
    where
        T: Fillable,
    {
        if !self.required {
            let label = self.label.clone();
            self.checks.insert(0, Box::new(move |value| (!value.is_filled()).then(|| value.missing(&label()))));
            self.required = true;
        }
        self
    }

    /// 添加规则，显示第一条不满足的说明。闭包也可读取其他字段信号。
    pub fn validate<S: Into<String>>(mut self, check: impl Fn(&T) -> Option<S> + 'static) -> Self {
        self.checks.push(Box::new(move |value| check(value).map(S::into)));
        self
    }

    /// 选择首次展示错误的时机，默认在编辑后失焦或停顿一秒。
    pub fn trigger(mut self, trigger: ValidationTrigger) -> Self {
        self.trigger = trigger;
        self
    }

    /// 使用本字段的信号构造控件，例如 `.control(text_field)` 或 `.control(|v| select(v, options))`。
    pub fn control<C: FieldControl>(mut self, build: impl FnOnce(Signal<T>) -> C) -> Self {
        self.control = Some(Control { el: build(self.value).with_focus(self.focus), stretch: C::STRETCH });
        self
    }

    /// 覆写顶部标题行容器样式
    pub fn title_style(mut self, style: &Style) -> Self {
        self.title_style = self.title_style.extend(style);
        self
    }

    /// 覆写字段标签文字样式
    pub fn label_style(mut self, style: &Style) -> Self {
        self.label_style = self.label_style.extend(style);
        self
    }

    /// 覆写必填星号样式
    pub fn required_style(mut self, style: &Style) -> Self {
        self.required_style = self.required_style.extend(style);
        self
    }

    /// 覆写输入控件包装样式（支持 `selected` 表示出错态）
    pub fn control_style(mut self, style: &Style) -> Self {
        self.control_style = self.control_style.extend(style);
        self
    }

    /// 覆写底部说明提示文字样式
    pub fn note_style(mut self, style: &Style) -> Self {
        self.note_style = self.note_style.extend(style);
        self
    }

    /// 覆写校验出错时提示文字样式
    pub fn error_style(mut self, style: &Style) -> Self {
        self.error_style = self.error_style.extend(style);
        self
    }

    /// 完全替换默认界面：规则校验、停顿防抖、失焦判定与表单联动保留在 [`FieldState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(FieldState) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Field {
            value,
            trigger,
            label,
            note,
            required,
            checks,
            form,
            control,
            focus,
            title_style,
            label_style,
            required_style,
            control_style,
            note_style,
            error_style,
            view,
            after: calls,
        } = self;
        let error = memo(move || value.with(|current| checks.iter().find_map(|check| check(current))));
        let baseline = signal(value.get_untracked());
        let dirty = memo(move || value.with(|current| baseline.with(|saved| saved != current)));

        // 改过以后离开、停下来：错误可以显示了
        let (edits, settled) = (signal(0u32), signal(false));
        let pause_timer: Rc<Cell<Option<Timer>>> = Rc::new(Cell::new(None));
        let pause_gen: Rc<Cell<u64>> = Rc::new(Cell::new(0));
        let cancel_pause: Rc<dyn Fn()> = {
            let pause_timer = pause_timer.clone();
            let pause_gen = pause_gen.clone();
            Rc::new(move || {
                pause_gen.set(pause_gen.get().wrapping_add(1));
                if let Some(timer) = pause_timer.take() {
                    timer.cancel();
                }
            })
        };
        let shown = memo(move || if settled.get() || form.is_some_and(|f| f.revealed.get()) { error.get() } else { None });
        let state = FieldState {
            focus,
            edits,
            settled,
            shown,
            dirty,
            trigger,
            touched: signal(false),
            shared: crate::Stored::new(FieldShared {
                label,
                note,
                required,
                error,
                cancel_pause: cancel_pause.clone(),
                control: RefCell::new(control),
            }),
        };
        let bounds = form.map(|form| {
            let bounds = signal(Rect::default());
            let id = crate::host::next_id();
            let restore = Rc::new(move || {
                value.set_if_changed(baseline.get_untracked());
            });
            let commit = Rc::new(move || {
                baseline.set_if_changed(value.get_untracked());
            });
            form.items.update(|items| items.push(Item { id, state, bounds, restore, commit }));
            on_cleanup(move || form.items.update(|items| items.retain(|i| i.id != id)));
            bounds
        });
        let attach = move |root: Element| {
            let root = root.on_field_change(move || state.mark_edited());
            #[cfg(feature = "devtools")]
            let root = root.inspect_with(move |_| state.inspection());
            if let Some(bounds) = bounds { root.report_bounds(bounds) } else { root }
        };
        let was_focused = Cell::new(false);
        Effect::new(move || {
            let focused = focus.is_focused();
            if was_focused.replace(focused) && !focused {
                state.mark_blurred();
            }
        });
        if let ValidationTrigger::Idle(delay) = trigger {
            Effect::new(move || {
                let count = edits.get();
                cancel_pause();
                if count > 0 && !settled.get_untracked() {
                    let expected = pause_gen.get();
                    let pause_gen = pause_gen.clone();
                    let pause_timer_done = pause_timer.clone();
                    let timer = after(delay, move || {
                        pause_timer_done.set(None);
                        if pause_gen.get() == expected && edits.get_untracked() == count {
                            settled.set(true);
                        }
                    });
                    pause_timer.set(Some(timer));
                }
            });
        }

        if let Some(custom) = view {
            return crate::apply_after(attach(custom(state)), calls);
        }

        let mut title = row().style(&part::TITLE.style()).style(&title_style).child(
            aureole::label(move || state.label()).style(&part::LABEL.style()).style(&label_style).target(state.focus_handle()),
        );
        if state.is_required() {
            title = title.child(text("*").style(&part::REQUIRED.style()).style(&required_style).accessibility_hidden(true));
        }
        let wrong = move || state.shown_error().is_some();
        let mut el = attach(column().style(&part::ROOT.style()).name("field")).child(title);
        if let Some(Control { el: control, stretch }) = state.take_control_with_stretch() {
            let mut control = control.accessibility_description(move || state.hint());
            let ctrl_states = States::new().selected(wrong);
            if stretch {
                control = control.style_with(&part::CONTROL.style(), &ctrl_states);
            }
            control = control.style_with(&control_style, &ctrl_states);
            el = el.child(control);
        }
        let error_layer = Style::new().selected(|s| s.extend(&error_style));
        let el = el.child_when(
            move || !state.hint().is_empty(),
            move || {
                let hint_states = States::new().selected(wrong);
                text(move || state.hint())
                    .style_with(&part::HINT.style(), &hint_states)
                    .style_with(&note_style, &hint_states)
                    .style_with(&error_layer, &hint_states)
                    .name("field:hint")
                    .accessibility_live(Live::Polite)
            },
        );
        crate::apply_after(el, calls)
    }
}

impl<T: Clone + PartialEq + 'static> View for Field<T> {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([T: Clone + PartialEq + 'static] Field<T>);

/// 能判断"填了没有"的值，[`Field::required`] 用：输入框的文字（只有空白不算）、`Option`、列表、勾选
pub trait Fillable: 'static {
    /// 填了没有，响应式
    fn is_filled(&self) -> bool;
    /// 没填时说什么，`label` 是这一项的名字
    fn missing(&self, label: &str) -> String;
}

impl Fillable for String {
    fn is_filled(&self) -> bool {
        !self.trim().is_empty()
    }
    fn missing(&self, label: &str) -> String {
        crate::texts::with_kit_texts(|t| t.format_required_fill(label))
    }
}

impl<T: 'static> Fillable for Option<T> {
    fn is_filled(&self) -> bool {
        self.is_some()
    }
    fn missing(&self, label: &str) -> String {
        crate::texts::with_kit_texts(|t| t.format_required_select(label))
    }
}

impl<T: 'static> Fillable for Vec<T> {
    fn is_filled(&self) -> bool {
        !self.is_empty()
    }
    fn missing(&self, label: &str) -> String {
        crate::texts::with_kit_texts(|t| t.format_required_select(label))
    }
}

impl Fillable for bool {
    fn is_filled(&self) -> bool {
        *self
    }
    fn missing(&self, label: &str) -> String {
        crate::texts::with_kit_texts(|t| t.format_required_check(label))
    }
}

/// 能当表单的一项的控件，[`Field::control`] 用。自己做的控件也能实现它
pub trait FieldControl {
    /// 要不要占满一行（输入框、下拉框要；开关、滑块不要）
    const STRETCH: bool;
    /// 接上焦点句柄，建成元素
    fn with_focus(self, focus: FocusHandle) -> Element;
}

/// 输入框，或者自己能获得焦点的元素
impl FieldControl for Element {
    const STRETCH: bool = true;
    fn with_focus(self, focus: FocusHandle) -> Element {
        self.focus_handle(focus)
    }
}

macro_rules! field_control {
    ($([$($generics:tt)*] $ty:ty => $stretch:literal;)*) => {$(
        impl<$($generics)*> FieldControl for $ty {
            const STRETCH: bool = $stretch;
            fn with_focus(self, focus: FocusHandle) -> Element {
                self.focus_handle(focus).build()
            }
        }
    )*};
}

field_control! {
    [V: Clone + PartialEq + 'static] Select<V> => true;
    [] NumberField => true;
    [V: PickerValue<Date>] DatePicker<V> => true;
    [V: PickerValue<Time>] TimePicker<V> => true;
    [V: FileValue] FilePicker<V> => true;
    [V: Clone + PartialEq + 'static] RadioGroup<V> => false;
    [V: Clone + PartialEq + 'static] Segmented<V> => false;
    [] Checkbox => false;
    [] Switch => false;
    [] Slider => false;
    [] ColorPicker => false;
}

impl<K: Clone + PartialEq + 'static> FieldControl for crate::Combobox<K> {
    const STRETCH: bool = true;
    fn with_focus(mut self, focus: FocusHandle) -> Element {
        self.focus = Some(focus);
        self.build()
    }
}

impl<K: Clone + Eq + std::hash::Hash + 'static> FieldControl for crate::MultiSelect<K> {
    const STRETCH: bool = true;
    fn with_focus(mut self, focus: FocusHandle) -> Element {
        self.focus = Some(focus);
        self.build()
    }
}

impl FieldControl for crate::TagInput {
    const STRETCH: bool = true;
    fn with_focus(mut self, focus: FocusHandle) -> Element {
        self.focus = Some(focus);
        self.build()
    }
}
