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

/// 改了以后停多久就算"改完了"：一直没离开这一项也会看到错误
const PAUSE: Duration = Duration::from_millis(1000);

/// 一个表单：记着里面有哪些项。和信号一样是 `Copy` 的，[`form`] 建
#[derive(Clone, Copy)]
pub struct Form {
    items: Signal<Vec<Item>>,
    submitted: Signal<bool>,
}

#[derive(Clone)]
struct Item {
    id: u64,
    error: Check,
    focus: FocusHandle,
    edits: Signal<u32>,
    settled: Signal<bool>,
    cancel_pause: Rc<dyn Fn()>,
}

/// 一条规则：不对的时候返回说什么
type Check = Rc<dyn Fn() -> Option<String>>;

/// 空的表单：里面的项用 [`Form::field`] 建，提交用 [`Form::submit`]
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// let (name, email) = (signal(String::new()), signal(String::new()));
/// let form = form();
/// column()
///     .child(form.field("名字").required(name).control(text_field(name)))
///     .child(form.field("邮箱").required(email).error(move || (!email.with(|e| e.contains('@'))).then_some("邮箱里要有 @")).control(text_field(email)))
///     .child(actions().confirm("保存", move || form.submit(|| toast("已保存"))));
/// ```
pub fn form() -> Form {
    Form { items: signal(Vec::new()), submitted: signal(false) }
}

impl Form {
    /// 表单里的一项，名字是 `label`
    pub fn field<S: Into<String> + 'static>(self, label: impl IntoProp<S>) -> Field {
        Field { form: Some(self), ..field(label) }
    }

    /// 是不是每一项都对，响应式（不管错误显示出来没有）
    pub fn is_valid(self) -> bool {
        self.items.with(|items| items.iter().all(|i| (i.error)().is_none()))
    }

    /// 提交：每一项都对就执行 `done`；有错的全部标出来，焦点放到第一个错的上
    pub fn submit(self, done: impl FnOnce()) {
        let wrong = self.items.with_untracked(|items| items.iter().find(|i| untracked(|| (i.error)()).is_some()).map(|i| i.focus));
        self.submitted.set(wrong.is_some());
        match wrong {
            Some(focus) => focus.focus(),
            None => done(),
        }
    }

    /// 不再显示错误（清空了重新填、换了一条来编辑时）
    pub fn reset(self) {
        batch(|| {
            self.submitted.set(false);
            self.items.with_untracked(|items| {
                for item in items {
                    (item.cancel_pause)();
                    item.edits.set(0);
                    item.settled.set(false);
                }
            });
        });
    }
}

struct FieldShared {
    label: SharedText,
    note: Option<SharedText>,
    required: bool,
    error: Check,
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
    shared: crate::Stored<FieldShared>,
}

impl FieldState {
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
        (self.shared.get().error)()
    }

    /// 此刻应当展示给用户的错误（失焦/停顿或表单提交后才为 `Some`），响应式
    pub fn shown_error(self) -> Option<String> {
        self.shown.get()
    }

    /// 底部提示文字：有应显示的错误时返回错误，否则返回说明文字，都没有时返回空串，响应式
    pub fn hint(self) -> String {
        self.shown_error().or_else(|| self.note()).unwrap_or_default()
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
        self.edits.update(|n| *n += 1);
    }

    /// 标记控件失去焦点：若此前已编辑过，则立刻允许显示校验错误
    pub fn mark_blurred(self) {
        if self.edits.get_untracked() > 0 {
            self.settled.set(true);
        }
    }

    /// 取出通过 [`Field::control`] 传入的控件元素（若未设或已取出则返回 `None`）
    pub fn control(self) -> Option<Element> {
        self.shared.get().control.borrow_mut().take().map(|c| c.el)
    }

    /// 取出通过 [`Field::control`] 传入的控件元素及是否占满一行的标记
    fn take_control_with_stretch(self) -> Option<Control> {
        self.shared.get().control.borrow_mut().take()
    }

    /// 把外层容器接入 `on_field_change` 监听，使内部控件改值时自动调用 [`FieldState::mark_edited`]
    pub fn attach_root(self, el: Element) -> Element {
        el.on_field_change(move || self.mark_edited())
    }
}

type FieldCustomView = Box<dyn FnOnce(FieldState) -> Element>;

/// 表单的一项，[`field`]、[`Form::field`] 建
pub struct Field {
    label: SharedText,
    note: Option<SharedText>,
    required: bool,
    checks: Vec<Check>,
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
pub fn field<S: Into<String> + 'static>(label: impl IntoProp<S>) -> Field {
    Field {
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

impl Field {
    /// 控件下面的说明；有错时换成错误
    pub fn note<S: Into<String> + 'static>(mut self, note: impl IntoProp<S>) -> Self {
        self.note = Some(crate::shared_text(note));
        self
    }

    /// 必填：名字后面一个星号，`value` 空着（没打字、没选、没勾）时是错的
    pub fn required(mut self, value: impl Fillable) -> Self {
        let label = self.label.clone();
        self.required = true;
        self.checks.push(Rc::new(move || (!value.is_filled()).then(|| value.missing(&label()))));
        self
    }

    /// 一条规则：不对时返回要说的话（哪里不对、怎么改），对时返回 `None`。可以加几条，显示第一条不对的
    pub fn error<S: Into<String>>(mut self, check: impl Fn() -> Option<S> + 'static) -> Self {
        self.checks.push(Rc::new(move || check().map(S::into)));
        self
    }

    /// 要填的控件：输入框（[`text_field`]、[`text_area`]）和基础控件。点名字作用到它，辅助技术用名字念它
    pub fn control<C: FieldControl>(mut self, control: C) -> Self {
        self.control = Some(Control { el: control.with_focus(self.focus), stretch: C::STRETCH });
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
        let Field { label, note, required, checks, form, control, focus, title_style, label_style, required_style, control_style, note_style, error_style, view, after: calls } = self;
        let error: Check = Rc::new(move || checks.iter().find_map(|check| check()));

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
        if let Some(form) = form {
            register(form, error.clone(), focus, edits, settled, cancel_pause.clone());
        }
        let shown = {
            let error = error.clone();
            memo(move || if settled.get() || form.is_some_and(|f| f.submitted.get()) { error() } else { None })
        };
        let state = FieldState {
            focus,
            edits,
            settled,
            shown,
            shared: crate::Stored::new(FieldShared { label, note, required, error, control: RefCell::new(control) }),
        };
        let was_focused = Cell::new(false);
        Effect::new(move || {
            let focused = focus.is_focused();
            if was_focused.replace(focused) && !focused {
                state.mark_blurred();
            }
        });
        Effect::new(move || {
            let count = edits.get();
            cancel_pause();
            if count > 0 && !settled.get_untracked() {
                let expected = pause_gen.get();
                let pause_gen = pause_gen.clone();
                let pause_timer_done = pause_timer.clone();
                let timer = after(PAUSE, move || {
                    pause_timer_done.set(None);
                    if pause_gen.get() == expected && edits.get_untracked() == count {
                        settled.set(true);
                    }
                });
                pause_timer.set(Some(timer));
            }
        });

        if let Some(custom) = view {
            return crate::apply_after(custom(state), calls);
        }

        let mut title = row()
            .style(&part::TITLE.style())
            .style(&title_style)
            .child(aureole::label(move || state.label()).style(&part::LABEL.style()).style(&label_style).target(state.focus_handle()));
        if state.is_required() {
            title = title.child(text("*").style(&part::REQUIRED.style()).style(&required_style).accessibility_hidden(true));
        }
        let wrong = move || state.shown_error().is_some();
        let mut el = state.attach_root(column().style(&part::ROOT.style()).name("field")).child(title);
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
        let el = el.child_when(move || !state.hint().is_empty(), move || {
            let hint_states = States::new().selected(wrong);
            text(move || state.hint())
                .style_with(&part::HINT.style(), &hint_states)
                .style_with(&note_style, &hint_states)
                .style_with(&error_layer, &hint_states)
                .name("field:hint")
                .accessibility_live(Live::Polite)
        });
        crate::apply_after(el, calls)
    }
}

impl View for Field {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Field);

/// 记进表单，卸载时去掉
fn register(form: Form, error: Check, focus: FocusHandle, edits: Signal<u32>, settled: Signal<bool>, cancel_pause: Rc<dyn Fn()>) {
    let id = crate::host::next_id();
    form.items.update(|items| items.push(Item { id, error, focus, edits, settled, cancel_pause }));
    on_cleanup(move || form.items.update(|items| items.retain(|i| i.id != id)));
}

/// 能判断"填了没有"的值，[`Field::required`] 用：输入框的文字（只有空白不算）、`Option`、列表、勾选
pub trait Fillable: 'static {
    /// 填了没有，响应式
    fn is_filled(&self) -> bool;
    /// 没填时说什么，`label` 是这一项的名字
    fn missing(&self, label: &str) -> String;
}

impl Fillable for Signal<String> {
    fn is_filled(&self) -> bool {
        self.with(|s| !s.trim().is_empty())
    }
    fn missing(&self, label: &str) -> String {
        crate::texts::with_kit_texts(|t| t.format_required_fill(label))
    }
}

impl<T: 'static> Fillable for Signal<Option<T>> {
    fn is_filled(&self) -> bool {
        self.with(Option::is_some)
    }
    fn missing(&self, label: &str) -> String {
        crate::texts::with_kit_texts(|t| t.format_required_select(label))
    }
}

impl<T: 'static> Fillable for Signal<Vec<T>> {
    fn is_filled(&self) -> bool {
        self.with(|v| !v.is_empty())
    }
    fn missing(&self, label: &str) -> String {
        crate::texts::with_kit_texts(|t| t.format_required_select(label))
    }
}

impl Fillable for Signal<bool> {
    fn is_filled(&self) -> bool {
        self.get()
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
