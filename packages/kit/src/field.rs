//! 表单的一项：名字、控件、说明，填错了在下面说哪里错；[`Form`] 把几项管在一起，提交时一次标出所有的错。
//!
//! 错误什么时候出现：用户改过这一项、离开它（或者停下来一会儿）以后，以及提交的时候。一打开就全是红的、
//! 刚打第一个字就说不对，都不会发生；已经显示的错误边改边更新，改对了马上消失。

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use aureole::controls::{FileValue, PickerValue};
use aureole::on_cleanup;
use aureole::prelude::*;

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
        self.submitted.set(false);
    }
}

/// 表单的一项，[`field`]、[`Form::field`] 建
pub struct Field {
    label: SharedText,
    note: Option<SharedText>,
    required: bool,
    checks: Vec<Check>,
    form: Option<Form>,
    control: Option<Control>,
    focus: FocusHandle,
}

/// 要填的控件：建好的元素，要不要占满一行
struct Control {
    el: Element,
    stretch: bool,
}

/// 不在表单里的一项，名字是 `label`
pub fn field<S: Into<String> + 'static>(label: impl IntoProp<S>) -> Field {
    Field { label: crate::shared_text(label), note: None, required: false, checks: Vec::new(), form: None, control: None, focus: FocusHandle::new() }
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

    /// 建成元素
    pub fn build(self) -> Element {
        let Field { label, note, required, checks, form, control, focus } = self;
        let error: Check = Rc::new(move || checks.iter().find_map(|check| check()));
        if let Some(form) = form {
            register(form, error.clone(), focus);
        }

        // 改过以后离开、停下来：错误可以显示了
        let (edits, settled) = (signal(0u32), signal(false));
        let was_focused = Cell::new(false);
        Effect::new(move || {
            let focused = focus.is_focused();
            if was_focused.replace(focused) && !focused && edits.get_untracked() > 0 {
                settled.set(true);
            }
        });
        Effect::new(move || {
            if edits.get() > 0 && !settled.get_untracked() {
                after(PAUSE, move || settled.set(true));
            }
        });
        let shown = memo(move || if settled.get() || form.is_some_and(|f| f.submitted.get()) { error() } else { None });

        let mut title = row().style(&part::TITLE.style()).child(aureole::label(move || label()).style(&part::LABEL.style()).target(focus));
        if required {
            title = title.child(text("*").style(&part::REQUIRED.style()).accessibility_hidden(true));
        }
        let hint = move || shown.get().or_else(|| note.as_ref().map(|note| note())).unwrap_or_default();
        let hint = Rc::new(hint);
        let described = hint.clone();
        let wrong = move || shown.with(Option::is_some);
        let mut el = column().style(&part::ROOT.style()).name("field").on_field_change(move || edits.update(|n| *n += 1)).child(title);
        if let Some(Control { el: control, stretch }) = control {
            let mut control = control.accessibility_description(move || described());
            if stretch {
                control = control.style_with(&part::CONTROL.style(), &States::new().selected(wrong));
            }
            el = el.child(control);
        }
        let has_hint = {
            let hint = hint.clone();
            move || !hint().is_empty()
        };
        el.child_when(has_hint, move || {
            let hint = hint.clone();
            text(move || hint()).style_with(&part::HINT.style(), &States::new().selected(wrong)).name("field:hint").accessibility_live(Live::Polite)
        })
    }
}

impl View for Field {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 记进表单，卸载时去掉
fn register(form: Form, error: Check, focus: FocusHandle) {
    let id = crate::host::next_id();
    form.items.update(|items| items.push(Item { id, error, focus }));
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
        format!("请填写{label}")
    }
}

impl<T: 'static> Fillable for Signal<Option<T>> {
    fn is_filled(&self) -> bool {
        self.with(Option::is_some)
    }
    fn missing(&self, label: &str) -> String {
        format!("请选择{label}")
    }
}

impl<T: 'static> Fillable for Signal<Vec<T>> {
    fn is_filled(&self) -> bool {
        self.with(|v| !v.is_empty())
    }
    fn missing(&self, label: &str) -> String {
        format!("请选择{label}")
    }
}

impl Fillable for Signal<bool> {
    fn is_filled(&self) -> bool {
        self.get()
    }
    fn missing(&self, label: &str) -> String {
        format!("请勾选{label}")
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
