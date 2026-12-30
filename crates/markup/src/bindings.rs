//! 运行期视图绑定表：向 `.aur` 调试期热重载解释器提供响应式信号、只读字段、列表记录与事件动作。
//!
//! 所有的 [`Signal`] 均由 `.rs` 持有，热重载 `.aur` 或 `.aurs` 时只替换视图描述，
//! 绑定表里的信号句柄保持原样，确保状态零丢失。

use std::any::{Any, type_name};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use aureole_core::property::PropId;
use aureole_core::{
    Date, Element, FocusHandle, Length, Placement, Property,
    StyleSheet, Time, View,
};
use reactive::{Memo, Signal};
use scene::Color;

use crate::hot::PageScope;

/// `.aur` 表达式在运行期求值得到的动态值。
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    /// 空值
    None,
    /// 字符串
    Str(String),
    /// 整数
    Int(i64),
    /// 浮点数
    Float(f64),
    /// 布尔值
    Bool(bool),
    /// 颜色
    Color(Color),
    /// 长度
    Length(Length),
    /// 列表（供 `for` / `<for>` 迭代）
    List(Vec<Val>),
    /// 具名字段记录（供 `item.title`、`item.id` 等成员访问）
    Record(Vec<(String, Val)>),
}

impl Val {
    /// 转为显示文字（用于字符串插值 `"{expr}"` 与 `text(...)`）。
    pub fn to_display_string(&self) -> String {
        match self {
            Self::None => String::new(),
            Self::Str(s) => s.clone(),
            Self::Int(n) => n.to_string(),
            Self::Float(f) => {
                if (f.fract()).abs() < 1e-6 {
                    format!("{f:.0}")
                } else {
                    format!("{f}")
                }
            }
            Self::Bool(b) => b.to_string(),
            Self::Color(c) => format!("{c:?}"),
            Self::Length(l) => format!("{l:?}"),
            Self::List(v) => format!("[{} 项]", v.len()),
            Self::Record(_) => "[记录]".to_owned(),
        }
    }

    /// 转为布尔真值。
    pub fn as_bool(&self) -> bool {
        match self {
            Self::Bool(b) => *b,
            Self::Int(n) => *n != 0,
            Self::Float(f) => *f != 0.0,
            Self::Str(s) => !s.is_empty(),
            Self::List(v) => !v.is_empty(),
            Self::None => false,
            _ => true,
        }
    }

    /// 尝试读取为 `f64`。
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(f) => Some(*f),
            Self::Int(n) => Some(*n as f64),
            Self::Length(Length::Px(p)) => Some(f64::from(*p)),
            _ => None,
        }
    }

    /// 尝试读取为 `f32`。
    pub fn as_f32(&self) -> Option<f32> {
        self.as_f64().map(|v| v as f32)
    }

    /// 尝试读取为 `i64`。
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            Self::Float(f) => Some(*f as i64),
            _ => None,
        }
    }

    /// 尝试读取为 [`Length`]。
    pub fn as_length(&self) -> Option<Length> {
        match self {
            Self::Length(l) => Some(*l),
            Self::Int(n) => Some(Length::Px(*n as f32)),
            Self::Float(f) => Some(Length::Px(*f as f32)),
            Self::Str(s) => PropId::WIDTH
                .metadata()
                .parse(s)
                .ok()
                .and_then(|v| v.get::<Length>().copied()),
            _ => None,
        }
    }

    /// 尝试读取为 [`Color`]。
    pub fn as_color(&self) -> Option<Color> {
        match self {
            Self::Color(c) => Some(*c),
            Self::Str(s) => PropId::TINT
                .metadata()
                .parse(s)
                .ok()
                .and_then(|v| v.get::<Color>().copied()),
            _ => None,
        }
    }

    /// 访问记录字段或内置属性（如 `.len`、`.is_empty`）。
    pub fn field(&self, name: &str) -> Val {
        match self {
            Self::Record(fields) => fields
                .iter()
                .find(|(k, _)| k == name)
                .map_or(Val::None, |(_, v)| v.clone()),
            Self::List(items) => match name {
                "len" => Val::Int(items.len() as i64),
                "is_empty" => Val::Bool(items.is_empty()),
                _ => Val::None,
            },
            Self::Str(s) => match name {
                "len" => Val::Int(s.chars().count() as i64),
                "is_empty" => Val::Bool(s.is_empty()),
                _ => Val::None,
            },
            _ => Val::None,
        }
    }
}

impl From<String> for Val {
    fn from(v: String) -> Self {
        Self::Str(v)
    }
}
impl From<&str> for Val {
    fn from(v: &str) -> Self {
        Self::Str(v.to_owned())
    }
}
impl From<bool> for Val {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}
impl From<i32> for Val {
    fn from(v: i32) -> Self {
        Self::Int(i64::from(v))
    }
}
impl From<i64> for Val {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}
impl From<usize> for Val {
    fn from(v: usize) -> Self {
        Self::Int(v as i64)
    }
}
impl From<f32> for Val {
    fn from(v: f32) -> Self {
        Self::Float(f64::from(v))
    }
}
impl From<f64> for Val {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}
impl From<Color> for Val {
    fn from(v: Color) -> Self {
        Self::Color(v)
    }
}
impl From<Length> for Val {
    fn from(v: Length) -> Self {
        Self::Length(v)
    }
}
impl<T: Into<Val>> From<Vec<T>> for Val {
    fn from(v: Vec<T>) -> Self {
        Self::List(v.into_iter().map(Into::into).collect())
    }
}
impl<A: Into<Val>, B: Into<Val>> From<(A, B)> for Val {
    fn from((a, b): (A, B)) -> Self {
        Self::List(vec![a.into(), b.into()])
    }
}
impl<T: Into<Val>> From<Option<T>> for Val {
    fn from(v: Option<T>) -> Self {
        match v {
            Some(inner) => inner.into(),
            None => Self::None,
        }
    }
}
impl From<Date> for Val {
    fn from(v: Date) -> Self {
        Self::Str(v.to_string())
    }
}
impl From<Time> for Val {
    fn from(v: Time) -> Self {
        Self::Str(v.to_string())
    }
}
impl From<PathBuf> for Val {
    fn from(v: PathBuf) -> Self {
        Self::Str(v.display().to_string())
    }
}

/// 动作回调类型别名。
pub type ActionFn = Rc<dyn Fn(&[Val])>;

/// 仅在派发期间借用原生事件。
#[derive(Clone)]
pub struct EventHandler {
    event: std::any::TypeId,
    pub(crate) invoke: EventFn,
}
type EventFn = Rc<dyn Fn(&dyn Any)>;

macro_rules! event_types {
    ($($ty:ident => [$($name:ident),+]),+ $(,)?) => {
        impl EventHandler {
            pub(crate) fn accepts(&self, name: &str) -> bool {
                match name {
                    $($(stringify!($name))|+ => self.event == std::any::TypeId::of::<aureole_core::$ty>(),)+
                    _ => false,
                }
            }
        }
    };
}
markup_syntax::native_events!(event_types);

/// 视图插槽回调类型别名：由 `.rs` 侧构造任意 `impl View`（包括第三方组件、泛型表格、图表、停靠布局），
/// 经 `slot(...)` / `<slot of={...} />` 零适配嵌入 `.aur` 并参与热重载。
pub type SlotFn = Rc<dyn Fn() -> Element>;

/// 开放自定义组件工厂类型：供官方包或第三方组件接入调试期热重载。
pub type ComponentFactory = Rc<dyn Fn(ComponentProps) -> Element>;
type Factories = HashMap<String, (Option<usize>, ComponentFactory)>;

// 限于视图的 UI 线程，不把句柄放进可展开、可遍历的 Val。
#[derive(Clone)]
pub(crate) struct NativeValue {
    value: Rc<dyn Any>,
    ty: &'static str,
}

/// 原生组件需要的具名属性无法按指定的 Rust 类型读取。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedPropError {
    /// 调用方的属性名。
    pub name: String,
    /// 工厂请求的 Rust 类型。
    pub expected: &'static str,
    /// 实际绑定的 Rust 类型；非直接绑定或没有原生值时为 None。
    pub actual: Option<&'static str>,
}

impl std::fmt::Display for TypedPropError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "属性 {} 需要 {}，", self.name, self.expected)?;
        match self.actual {
            Some(ty) => write!(f, "实际绑定为 {ty}"),
            None => f.write_str("请直接引用已登记的原生绑定"),
        }
    }
}

impl std::error::Error for TypedPropError {}

/// 传给开放自定义组件工厂的属性、事件与子元素上下文。
/// 工厂在构建时读取的布局属性和事件由工厂处理，未读取的通用属性和事件由解释器应用到根元素。
pub struct ComponentProps {
    args: Vec<Val>,
    attrs: HashMap<String, Rc<dyn Fn() -> Val>>,
    events: HashMap<String, ActionFn>,
    children: Vec<Element>,
    pub(crate) native: HashMap<String, NativeValue>,
    pub(crate) consumed: Rc<RefCell<HashSet<String>>>,
}

impl ComponentProps {
    /// 创建组件调用上下文。
    pub fn new(
        args: Vec<Val>,
        attrs: HashMap<String, Rc<dyn Fn() -> Val>>,
        events: HashMap<String, ActionFn>,
        children: Vec<Element>,
    ) -> Self {
        Self { args, attrs, events, children, native: HashMap::new(), consumed: Rc::default() }
    }

    /// 位置参数列表。
    pub fn args(&self) -> &[Val] {
        &self.args
    }

    /// 读取第 `index` 个位置参数。
    pub fn arg(&self, index: usize) -> Option<&Val> {
        self.args.get(index)
    }

    /// 借用直接绑定的原生值，不复制数据、不提前读取信号。未声明属性时返回 Ok(None)。
    /// 可用 `props.typed::<Signal<T>>("data")?.copied()` 保留信号身份，在绘制或响应式闭包里再读取。
    /// 需要标量表达式时仍使用 [Self::reader]。
    pub fn typed<T: 'static>(&self, name: &str) -> Result<Option<&T>, TypedPropError> {
        if !self.attrs.contains_key(name) {
            return Ok(None);
        }
        let native = self.native.get(name);
        let value = native.and_then(|v| v.value.downcast_ref::<T>()).ok_or_else(|| TypedPropError {
            name: name.to_owned(),
            expected: type_name::<T>(),
            actual: native.map(|v| v.ty),
        })?;
        self.consumed.borrow_mut().insert(name.to_owned());
        Ok(Some(value))
    }

    /// 按名字读取具名属性的当前值（在响应式闭包内调用会建立信号依赖）。
    pub fn val(&self, name: &str) -> Option<Val> {
        self.reader(name).map(|f| f())
    }

    /// 取出具名属性的响应式读取闭包。
    pub fn reader(&self, name: &str) -> Option<Rc<dyn Fn() -> Val>> {
        let read = self.attrs.get(name)?;
        self.consumed.borrow_mut().insert(name.to_owned());
        Some(read.clone())
    }

    /// 按名字读取字符串属性。
    pub fn str(&self, name: &str) -> Option<String> {
        self.val(name).map(|v| v.to_display_string())
    }

    /// 按名字读取布尔属性。
    pub fn bool(&self, name: &str) -> Option<bool> {
        self.val(name).map(|v| v.as_bool())
    }

    /// 按名字读取 `f32` 属性。
    pub fn f32(&self, name: &str) -> Option<f32> {
        self.val(name).and_then(|v| v.as_f32())
    }

    /// 按名字读取 `i64` 属性。
    pub fn i64(&self, name: &str) -> Option<i64> {
        self.val(name).and_then(|v| v.as_i64())
    }

    /// 按名字读取颜色属性。
    pub fn color(&self, name: &str) -> Option<Color> {
        self.val(name).and_then(|v| v.as_color())
    }

    /// 按名字读取长度属性。
    pub fn length(&self, name: &str) -> Option<Length> {
        self.val(name).and_then(|v| v.as_length())
    }

    /// 取出具名事件处理器（如 `"on_click"`）。
    pub fn event(&self, name: &str) -> Option<ActionFn> {
        let event = self.events.get(name)?;
        self.consumed.borrow_mut().insert(name.to_owned());
        Some(event.clone())
    }

    /// 取出全部子元素。
    pub fn take_children(&mut self) -> Vec<Element> {
        std::mem::take(&mut self.children)
    }

    /// 消费上下文并取出子元素。
    pub fn into_children(self) -> Vec<Element> {
        self.children
    }
}

/// 绑定表中的单个条目。
#[derive(Clone)]
pub enum Binding {
    /// 静态值
    Value(Val),
    /// 响应式读取器
    Dynamic(Rc<dyn Fn() -> Val>),
    /// 双向字符串信号（供 `text_field`、`text_area`）
    StringSignal(Signal<String>),
    /// 双向布尔信号（供 `checkbox`、`switch`）
    BoolSignal(Signal<bool>),
    /// 双向浮点信号（供 `slider`）
    F32Signal(Signal<f32>),
    /// 双向双精度信号（供 `number_field`）
    F64Signal(Signal<f64>),
    /// 保留真实键类型的双向选项绑定。
    Choice(ChoiceBinding),
    /// 双向颜色信号（供 `color_picker`）
    ColorSignal(Signal<Color>),
    /// 双向日期信号（供 `date_picker`、`calendar`）
    DateSignal(Signal<Date>),
    /// 双向可选日期信号（供可清除 `date_picker`、`calendar`）
    OptDateSignal(Signal<Option<Date>>),
    /// 双向时间信号（供 `time_picker`）
    TimeSignal(Signal<Time>),
    /// 双向可选时间信号（供可清除 `time_picker`）
    OptTimeSignal(Signal<Option<Time>>),
    /// 双向单文件路径信号（供 `file_picker`）
    PathSignal(Signal<Option<PathBuf>>),
    /// 双向多文件路径信号（供 `file_picker`）
    PathsSignal(Signal<Vec<PathBuf>>),
    /// 焦点句柄（供 `focus_handle` 与 `label` 的 `target`）
    Focus(FocusHandle),
    /// 视图插槽（供 `slot(...)` / `<slot of={...} />` 嵌入任意第三方或泛型视图）
    Slot(SlotFn),
    /// 事件动作处理器（接收已求值的参数切片）
    Action(ActionFn),
    /// 在派发期借用原始事件，保留停止传播、指针捕获等能力。
    Event(EventHandler),
}

impl Binding {
    /// 读取当前值（若为信号或派生闭包，会在响应式上下文中建立依赖订阅）。
    pub fn read(&self) -> Val {
        match self {
            Self::Value(v) => v.clone(),
            Self::Dynamic(f) => f(),
            Self::StringSignal(s) => Val::Str(s.get()),
            Self::BoolSignal(s) => Val::Bool(s.get()),
            Self::F32Signal(s) => Val::Float(f64::from(s.get())),
            Self::F64Signal(s) => Val::Float(s.get()),
            Self::Choice(choice) => (choice.read)(),
            Self::ColorSignal(s) => Val::Color(s.get()),
            Self::DateSignal(s) => Val::Str(s.get().to_string()),
            Self::OptDateSignal(s) => s.get().map_or(Val::None, |d| Val::Str(d.to_string())),
            Self::TimeSignal(s) => Val::Str(s.get().to_string()),
            Self::OptTimeSignal(s) => s.get().map_or(Val::None, |t| Val::Str(t.to_string())),
            Self::PathSignal(s) => s.get().map_or(Val::None, |p| Val::Str(p.display().to_string())),
            Self::PathsSignal(s) => Val::List(s.get().into_iter().map(|p| Val::Str(p.display().to_string())).collect()),
            Self::Focus(_) | Self::Slot(_) | Self::Action(_) | Self::Event(_) => Val::None,
        }
    }

    /// 是否需要动态订阅求值。
    pub fn is_reactive(&self) -> bool {
        !matches!(self, Self::Value(_) | Self::Focus(_) | Self::Slot(_) | Self::Action(_) | Self::Event(_))
    }
}

/// 把 Rust 信号、派生值、字面量等转为 [`Binding`]。
pub trait IntoBinding {
    /// 转为运行期绑定条目。
    fn into_binding(self) -> Binding;
}

impl IntoBinding for Binding {
    fn into_binding(self) -> Binding {
        self
    }
}

impl IntoBinding for Val {
    fn into_binding(self) -> Binding {
        Binding::Value(self)
    }
}

impl IntoBinding for Signal<String> {
    fn into_binding(self) -> Binding {
        Binding::StringSignal(self)
    }
}

impl IntoBinding for Signal<bool> {
    fn into_binding(self) -> Binding {
        Binding::BoolSignal(self)
    }
}

impl IntoBinding for Signal<f32> {
    fn into_binding(self) -> Binding {
        Binding::F32Signal(self)
    }
}

impl IntoBinding for Signal<f64> {
    fn into_binding(self) -> Binding {
        Binding::F64Signal(self)
    }
}

/// 可直接用于选择控件的键。无载荷枚举通过 `#[derive(aureole::ViewData)]` 自动实现。
pub trait ViewChoice: FromVal + Into<Val> + Clone + PartialEq + 'static {}

impl ViewChoice for usize {}

type ChoiceRenderer = dyn Fn(&markup_syntax::ElementIr, &ViewBindings) -> Element;

/// 热重载选择控件使用的类型化构造器，持有原始信号。
#[derive(Clone)]
pub struct ChoiceBinding {
    read: Rc<dyn Fn() -> Val>,
    pub(crate) render: Rc<ChoiceRenderer>,
    pub(crate) accepts: fn(&Val) -> bool,
    pub(crate) key_type: &'static str,
}

impl<T: ViewChoice> IntoBinding for Signal<T> {
    fn into_binding(self) -> Binding {
        Binding::Choice(ChoiceBinding {
            read: Rc::new(move || self.get().into()),
            render: Rc::new(move |el, bindings| crate::runtime::build_choice(self, el, bindings)),
            accepts: |v| T::from_val(v).is_some(),
            key_type: type_name::<T>(),
        })
    }
}

impl IntoBinding for Signal<Color> {
    fn into_binding(self) -> Binding {
        Binding::ColorSignal(self)
    }
}

impl IntoBinding for Signal<Date> {
    fn into_binding(self) -> Binding {
        Binding::DateSignal(self)
    }
}

impl IntoBinding for Signal<Option<Date>> {
    fn into_binding(self) -> Binding {
        Binding::OptDateSignal(self)
    }
}

impl IntoBinding for Signal<Time> {
    fn into_binding(self) -> Binding {
        Binding::TimeSignal(self)
    }
}

impl IntoBinding for Signal<Option<Time>> {
    fn into_binding(self) -> Binding {
        Binding::OptTimeSignal(self)
    }
}

impl IntoBinding for Signal<Option<PathBuf>> {
    fn into_binding(self) -> Binding {
        Binding::PathSignal(self)
    }
}

impl IntoBinding for FocusHandle {
    fn into_binding(self) -> Binding {
        Binding::Focus(self)
    }
}

macro_rules! impl_signal_binding {
    ($($ty:ty),* $(,)?) => {
        $(
            impl IntoBinding for Signal<$ty> {
                fn into_binding(self) -> Binding {
                    Binding::Dynamic(Rc::new(move || Val::from(self.get())))
                }
            }
            impl IntoBinding for Memo<$ty> {
                fn into_binding(self) -> Binding {
                    Binding::Dynamic(Rc::new(move || Val::from(self.get())))
                }
            }
        )*
    };
}

impl_signal_binding!(i32, i64, Length);

impl IntoBinding for Memo<usize> {
    fn into_binding(self) -> Binding {
        Binding::Dynamic(Rc::new(move || Val::from(self.get())))
    }
}
impl IntoBinding for Memo<Color> {
    fn into_binding(self) -> Binding {
        Binding::Dynamic(Rc::new(move || Val::from(self.get())))
    }
}

impl IntoBinding for Memo<String> {
    fn into_binding(self) -> Binding {
        Binding::Dynamic(Rc::new(move || Val::Str(self.get())))
    }
}
impl IntoBinding for Memo<bool> {
    fn into_binding(self) -> Binding {
        Binding::Dynamic(Rc::new(move || Val::Bool(self.get())))
    }
}
impl IntoBinding for Memo<f32> {
    fn into_binding(self) -> Binding {
        Binding::Dynamic(Rc::new(move || Val::Float(f64::from(self.get()))))
    }
}
impl IntoBinding for Memo<f64> {
    fn into_binding(self) -> Binding {
        Binding::Dynamic(Rc::new(move || Val::Float(self.get())))
    }
}

impl<T: Into<Val> + Clone + 'static> IntoBinding for Signal<Vec<T>> {
    fn into_binding(self) -> Binding {
        Binding::Dynamic(Rc::new(move || Val::from(self.get())))
    }
}

impl<T: Into<Val> + Clone + PartialEq + 'static> IntoBinding for Memo<Vec<T>> {
    fn into_binding(self) -> Binding {
        Binding::Dynamic(Rc::new(move || Val::from(self.get())))
    }
}

macro_rules! impl_static_binding {
    ($($ty:ty),* $(,)?) => {
        $(
            impl IntoBinding for $ty {
                fn into_binding(self) -> Binding {
                    Binding::Value(Val::from(self))
                }
            }
        )*
    };
}

impl_static_binding!(String, &'static str, bool, i32, i64, usize, f32, f64, Color, Length);

/// 区分无参动作闭包（`Fn()`）与响应式取值闭包（`Fn() -> T`）的返回类型特征。
pub trait ClosureReturn: Sized + 'static {
    /// 将闭包转换为 [`Binding`]。
    fn into_closure_binding(f: impl Fn() -> Self + 'static) -> Binding;
}

impl ClosureReturn for () {
    fn into_closure_binding(f: impl Fn() + 'static) -> Binding {
        Binding::Action(Rc::new(move |_| f()))
    }
}

impl ClosureReturn for Element {
    fn into_closure_binding(f: impl Fn() -> Self + 'static) -> Binding {
        Binding::Slot(Rc::new(f))
    }
}

macro_rules! impl_closure_val {
    ($($ty:ty),* $(,)?) => {
        $(
            impl ClosureReturn for $ty {
                fn into_closure_binding(f: impl Fn() -> Self + 'static) -> Binding {
                    Binding::Dynamic(Rc::new(move || Val::from(f())))
                }
            }
        )*
    };
}

impl_closure_val!(String, &'static str, bool, i32, i64, usize, f32, f64, Color, Length, Val);

impl<T: Into<Val> + 'static> ClosureReturn for Vec<T> {
    fn into_closure_binding(f: impl Fn() -> Self + 'static) -> Binding {
        Binding::Dynamic(Rc::new(move || Val::from(f())))
    }
}

impl<F, R> IntoBinding for F
where
    F: Fn() -> R + 'static,
    R: ClosureReturn,
{
    fn into_binding(self) -> Binding {
        R::into_closure_binding(self)
    }
}

/// 供过程宏按自动解引用优先级安全探测字段或闭包是否可接入 [`ViewBindings`]（不可绑定的内部辅助字段自动跳过）。
#[doc(hidden)]
pub struct BindProbe<T>(pub std::cell::Cell<Option<T>>);

impl<T> BindProbe<T> {
    /// 包装待探测的值。
    pub fn new(value: T) -> Self {
        Self(std::cell::Cell::new(Some(value)))
    }
}

/// 兜底：既不可绑定为值也不可作为视图插槽的内部字段返回 `None`。
#[doc(hidden)]
pub trait BindProbeFallback {
    /// 探测失败。
    fn probe_bind(&self) -> Option<Binding> {
        None
    }
}

impl<T> BindProbeFallback for BindProbe<T> {}

/// 第二优先级：任何返回 `impl View` 的无参闭包（如 `|| table(...)`、`|| line_chart(...)`）自动作为视图插槽 `Binding::Slot` 绑定。
#[doc(hidden)]
pub trait BindProbeSlot {
    /// 探测为视图插槽。
    fn probe_bind(&self) -> Option<Binding>;
}

impl<F, V> BindProbeSlot for &BindProbe<F>
where
    F: Fn() -> V + 'static,
    V: View,
{
    fn probe_bind(&self) -> Option<Binding> {
        let f = self.0.take()?;
        Some(Binding::Slot(Rc::new(move || f().into_element())))
    }
}

/// 最高优先级：已实现 [`IntoBinding`] 的信号、值、动作闭包与 `Fn() -> Val` 派生闭包直接绑定。
#[doc(hidden)]
pub trait BindProbeHit {
    /// 探测命中。
    fn probe_bind(&self) -> Option<Binding>;
}

impl<T: IntoBinding> BindProbeHit for &&BindProbe<T> {
    fn probe_bind(&self) -> Option<Binding> {
        self.0.take().map(IntoBinding::into_binding)
    }
}

/// 供编译期静态展开统一读取信号、派生值、闭包或普通字段值（零动态装箱）。
#[doc(hidden)]
pub trait ReadPropValue {
    /// 读取得到的具体值类型。
    type Output;
    /// 读取当前值（若为 `Signal`/`Memo` 会建立响应式订阅）。
    fn read_view_val(&self) -> Self::Output;
}

impl<T: Clone + 'static> ReadPropValue for Signal<T> {
    type Output = T;
    #[inline]
    fn read_view_val(&self) -> T {
        self.get()
    }
}

impl<T: Clone + PartialEq + 'static> ReadPropValue for Memo<T> {
    type Output = T;
    #[inline]
    fn read_view_val(&self) -> T {
        self.get()
    }
}

macro_rules! impl_read_plain {
    ($($ty:ty),* $(,)?) => {
        $(
            impl ReadPropValue for $ty {
                type Output = $ty;
                #[inline]
                fn read_view_val(&self) -> $ty {
                    self.clone()
                }
            }
        )*
    };
}

impl_read_plain!(String, &'static str, bool, i32, i64, usize, f32, f64, Color, Length, FocusHandle, Date, Time, PathBuf);

impl<T: Clone> ReadPropValue for Option<T> {
    type Output = Option<T>;
    #[inline]
    fn read_view_val(&self) -> Option<T> {
        self.clone()
    }
}

impl<T: Clone> ReadPropValue for Vec<T> {
    type Output = Vec<T>;
    #[inline]
    fn read_view_val(&self) -> Vec<T> {
        self.clone()
    }
}

impl<F, R> ReadPropValue for F
where
    F: Fn() -> R,
    R: ClosureReturn,
{
    type Output = R;
    #[inline]
    fn read_view_val(&self) -> R {
        (self)()
    }
}

impl<T: ReadPropValue> ReadPropValue for Rc<T> {
    type Output = T::Output;
    #[inline]
    fn read_view_val(&self) -> T::Output {
        (**self).read_view_val()
    }
}

/// 供编译期展开导入的 `.aur` 子组件包装任意可克隆静态/局部变量值（支持自定义结构体等非基础类型）。
#[doc(hidden)]
#[derive(Clone)]
pub struct PropVal<T>(pub T);

impl<T: Clone> ReadPropValue for PropVal<T> {
    type Output = T;
    #[inline]
    fn read_view_val(&self) -> T {
        self.0.clone()
    }
}

/// 供编译期展开导入的 `.aur` 子组件包装任意动态求值闭包（支持响应式表达式与任意返回类型）。
#[doc(hidden)]
pub struct PropFn<F>(pub F);

impl<F, R> ReadPropValue for PropFn<F>
where
    F: Fn() -> R,
{
    type Output = R;
    #[inline]
    fn read_view_val(&self) -> R {
        (self.0)()
    }
}

/// 仅在视图重建的一次挂载期间移交焦点。相同名字换绑到另一份数据时不抢焦点。
#[derive(Clone, PartialEq, Eq)]
struct EditorKey {
    name: String,
    value: Signal<String>,
}

#[derive(Default)]
struct Editors {
    focused: Option<EditorKey>,
    restore: Option<EditorKey>,
}

type InspectSource = Rc<dyn Fn(&str, usize, usize)>;

/// 一份视图的运行期绑定表（克隆廉价，内部共享）。
#[derive(Clone, Default)]
pub struct ViewBindings {
    entries: Rc<HashMap<String, Binding>>,
    native: Rc<HashMap<String, NativeValue>>,
    components: Rc<Factories>,
    page: Option<PageScope>,
    inspect: Option<InspectSource>,
    source_map: Option<crate::SourceMap>,
    editors: Option<Rc<RefCell<Editors>>>,
    locals: Vec<(String, Val)>,
}

impl ViewBindings {
    /// 空绑定表。
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn for_preview(mut self) -> Self {
        self.editors = Some(Rc::default());
        self
    }

    pub(crate) fn prepare_remount(&self) {
        if let Some(editors) = &self.editors {
            let mut editors = editors.borrow_mut();
            editors.restore = editors.focused.clone();
        }
    }

    pub(crate) fn finish_remount(&self) {
        if let Some(editors) = &self.editors {
            editors.borrow_mut().restore = None;
        }
    }

    pub(crate) fn track_editor(&self, el: Element, name: &str, value: Signal<String>, handle: Option<FocusHandle>) -> Element {
        let Some(editors) = self.editors.clone() else { return el };
        let key = EditorKey { name: name.to_owned(), value };
        let mut el = el;
        if editors.borrow().restore.as_ref() == Some(&key) {
            editors.borrow_mut().restore = None;
            let handle = handle.unwrap_or_default();
            el = el.focus_handle(handle).on_mount(move || handle.focus());
        }
        el.on_focus(move |on| {
            let mut state = editors.borrow_mut();
            if on {
                state.focused = Some(key.clone());
            } else if state.focused.as_ref() == Some(&key) {
                state.focused = None;
            }
        })
    }

    /// 按原始 Rust 类型绑定视图局部的值或信号句柄，供 [ComponentProps::typed] 读取。
    /// 只传递标识符，不对原生值求表达式或序列化。绑定表释放后随之丢弃。
    pub fn bind_typed<T: 'static>(self, name: impl Into<String>, value: T) -> Self {
        self.__bind_field(name.into(), value, None)
    }

    /// 宏生成的视图同时保留原生句柄和可用的标量读取器。
    #[doc(hidden)]
    pub fn __bind_field<T: 'static>(mut self, name: String, value: T, scalar: Option<Binding>) -> Self {
        let native = NativeValue { value: Rc::new(value), ty: type_name::<T>() };
        Rc::make_mut(&mut self.native).insert(name.clone(), native);
        Rc::make_mut(&mut self.entries).insert(name, scalar.unwrap_or(Binding::Value(Val::None)));
        self
    }

    pub(crate) fn native(&self, name: &str) -> Option<NativeValue> {
        if self.locals.iter().any(|(key, _)| key == name) {
            return None;
        }
        self.native.get(name).cloned()
    }

    pub(crate) fn forward_native(&mut self, name: String, value: NativeValue) {
        Rc::make_mut(&mut self.native).insert(name, value);
    }

    fn insert(&mut self, name: String, binding: Binding) {
        if self.native.contains_key(&name) {
            Rc::make_mut(&mut self.native).remove(&name);
        }
        Rc::make_mut(&mut self.entries).insert(name, binding);
    }

    /// 绑定一个信号、派生值或静态值。
    pub fn bind(mut self, name: impl Into<String>, value: impl IntoBinding) -> Self {
        self.insert(name.into(), value.into_binding());
        self
    }

    /// 绑定一个响应式派生闭包。
    pub fn bind_fn<V: Into<Val>>(mut self, name: impl Into<String>, f: impl Fn() -> V + 'static) -> Self {
        self.insert(name.into(), Binding::Dynamic(Rc::new(move || f().into())));
        self
    }

    /// 绑定一个无参事件回调（如 `on_click: save`）。
    pub fn bind_action(mut self, name: impl Into<String>, f: impl Fn() + 'static) -> Self {
        self.insert(name.into(), Binding::Action(Rc::new(move |_| f())));
        self
    }

    /// 绑定一个带参数切片的事件回调（如 `on_click: remove(item.id)` 或 `on_change: set_text`）。
    pub fn bind_action_args(mut self, name: impl Into<String>, f: impl Fn(&[Val]) + 'static) -> Self {
        self.insert(name.into(), Binding::Action(Rc::new(f)));
        self
    }

    /// 在声明式预览中跟踪按下的元素。按从外到内的顺序报告源文件和 UTF-8 字节范围。
    pub fn on_source(mut self, inspect: impl Fn(&str, usize, usize) + 'static) -> Self {
        self.inspect = Some(Rc::new(inspect));
        self
    }

    /// 把预览里每个声明的元素登记到 `map`：编辑器从光标找到控件、从屏幕上的一点找到声明。
    pub fn source_map(mut self, map: crate::SourceMap) -> Self {
        self.source_map = Some(map);
        self
    }

    pub(crate) fn track_source(&self, el: Element, locate: impl Fn() -> Option<markup_syntax::Span> + 'static) -> Element {
        let Some(page) = &self.page else { return el };
        let locate = Rc::new(locate);
        let el = match self.source_map {
            Some(map) => map.track(el, page.path.clone(), { let locate = locate.clone(); move || locate() }),
            None => el,
        };
        let Some(inspect) = self.inspect.clone() else { return el };
        let path = page.path.clone();
        el.on_pointer_down_capture(move |_: &aureole_core::PointerEvent| {
            if let Some(span) = locate() { inspect(&path, span.start, span.end); }
        })
    }

    /// 绑定一个视图插槽（供 `slot(name)` / `<slot of={name} />` 嵌入任意 `impl View`）。
    pub fn bind_slot<V: View>(mut self, name: impl Into<String>, f: impl Fn() -> V + 'static) -> Self {
        self.insert(name.into(), Binding::Slot(Rc::new(move || f().into_element())));
        self
    }

    /// 为当前视图及它导入的子组件登记原生构造器。名称与导入的 Rust 路径精确匹配。
    pub fn component(mut self, name: impl Into<String>, factory: impl Fn(ComponentProps) -> Element + 'static) -> Self {
        Rc::make_mut(&mut self.components).insert(name.into(), (None, Rc::new(factory)));
        self
    }

    /// 宏为编译期已知的组件登记参数个数，保存视图时可提前发现签名变化。
    #[doc(hidden)]
    pub fn __component(mut self, name: &str, count: usize, factory: impl Fn(ComponentProps) -> Element + 'static) -> Self {
        Rc::make_mut(&mut self.components).insert(name.into(), (Some(count), Rc::new(factory)));
        self
    }

    pub(crate) fn factory(&self, path: &str) -> Option<&(Option<usize>, ComponentFactory)> {
        self.components.get(path)
    }

    pub(crate) fn component_path(&self, name: &str) -> String {
        self.page.as_ref().and_then(|p| p.alias(name)).unwrap_or_else(|| name.to_owned())
    }

    pub(crate) fn with_page(mut self, page: PageScope) -> Self {
        self.page = Some(page);
        self
    }

    pub(crate) fn fork_for_child(&self, page: PageScope) -> Self {
        Self {
            components: self.components.clone(),
            page: Some(page),
            inspect: self.inspect.clone(),
            source_map: self.source_map,
            editors: self.editors.clone(),
            ..Self::default()
        }
    }

    pub(crate) fn active_sheet(&self) -> Option<Signal<StyleSheet>> { self.page.as_ref().map(|p| p.sheet) }

    pub(crate) fn lookup_aur_component(&self, name: &str) -> Option<PageScope> {
        self.page.as_ref()?.child(name)
    }

    /// 派生带循环局部变量的绑定视图（如 `for item in items` 的 `item`）。
    pub fn with_local(&self, name: impl Into<String>, val: Val) -> Self {
        let mut next = self.clone();
        next.locals.push((name.into(), val));
        next
    }

    /// 按名字查找值或信号绑定（先查局部作用域，再查顶层表）。
    pub fn get(&self, name: &str) -> Option<Binding> {
        for (k, v) in self.locals.iter().rev() {
            if k == name {
                return Some(Binding::Value(v.clone()));
            }
        }
        self.entries.get(name).cloned()
    }

    /// 注册原生事件处理器。类型与同名 Rust 元素方法的参数一致。
    pub fn bind_event<E: 'static>(mut self, name: impl Into<String>, f: impl Fn(&E) + 'static) -> Self {
        let name = name.into();
        let handler = EventHandler {
            event: std::any::TypeId::of::<E>(),
            invoke: Rc::new(move |event| {
                if let Some(event) = event.downcast_ref::<E>() {
                    f(event);
                } else {
                    tracing::warn!(expected = type_name::<E>(), "事件类型与 Rust 声明不一致");
                }
            }),
        };
        self.insert(name, Binding::Event(handler));
        self
    }

    /// 调用具名动作。
    pub fn invoke(&self, name: &str, args: &[Val]) {
        if let Some(Binding::Action(f)) = self.entries.get(name) {
            f(args);
        } else {
            tracing::warn!(action = name, "`.aur` 视图调用了未注册的事件处理器");
        }
    }
}

/// 为 `#[aureole::view]` 配置视图实例专属的热重载绑定。
/// 在字段及 `#[aureole::view_methods]` 完成登记后调用，可用 [ViewBindings::component] 追加本地工厂。
pub trait ViewMethodsBridge: Clone + 'static {
    /// 把结构体的方法注册进绑定表（默认无操作）。
    fn register_view_methods(&self, bindings: ViewBindings) -> ViewBindings {
        bindings
    }
}

/// 从 `Val` 转换回常见 Rust 参数类型（供 `#[aureole::view_methods]` 转发带参方法）。
pub trait FromVal: Sized {
    /// 尝试从动态值转换。
    fn from_val(v: &Val) -> Option<Self>;
}

impl FromVal for String {
    fn from_val(v: &Val) -> Option<Self> {
        Some(v.to_display_string())
    }
}
impl FromVal for bool {
    fn from_val(v: &Val) -> Option<Self> {
        Some(v.as_bool())
    }
}
impl FromVal for i64 {
    fn from_val(v: &Val) -> Option<Self> {
        v.as_i64()
    }
}
impl FromVal for i32 {
    fn from_val(v: &Val) -> Option<Self> {
        v.as_i64().map(|n| n as i32)
    }
}
impl FromVal for usize {
    fn from_val(v: &Val) -> Option<Self> {
        v.as_i64().and_then(|n| usize::try_from(n).ok())
    }
}
impl FromVal for f32 {
    fn from_val(v: &Val) -> Option<Self> {
        v.as_f32()
    }
}
impl FromVal for f64 {
    fn from_val(v: &Val) -> Option<Self> {
        v.as_f64()
    }
}
impl FromVal for Val {
    fn from_val(v: &Val) -> Option<Self> {
        Some(v.clone())
    }
}
impl FromVal for Color {
    fn from_val(v: &Val) -> Option<Self> {
        v.as_color()
    }
}

/// 按名称解析浮层摆放位置（如 `"bottom_start"`、`"top"`、`"right_end"`）。
pub fn parse_placement(name: &str) -> Option<Placement> {
    Some(match name.trim() {
        "top" => Placement::top(),
        "top_start" => Placement::top().start(),
        "top_end" => Placement::top().end(),
        "bottom" => Placement::bottom(),
        "bottom_start" => Placement::bottom().start(),
        "bottom_end" => Placement::bottom().end(),
        "left" => Placement::left(),
        "left_start" => Placement::left().start(),
        "left_end" => Placement::left().end(),
        "right" => Placement::right(),
        "right_start" => Placement::right().start(),
        "right_end" => Placement::right().end(),
        _ => return None,
    })
}

/// 解析视图元素的过渡声明，供静态编译和热重载共用。
pub fn apply_transition_spec(mut el: Element, raw: &str) -> Element {
    for seg in markup_syntax::values::motion_segments(raw) {
        let parts = markup_syntax::values::split_value_items(seg);
        if let Some((name, args)) = parts.split_first()
            && let Some(prop) = Property::from_name(name)
            && let Ok(curve) = crate::sheet::parse_curve(args)
        {
            el = el.transition(prop, curve);
        } else {
            tracing::warn!("无法应用过渡声明 `{seg}`");
        }
    }
    el
}

/// 解析 `.aur` 元素的 `exit` 退场动画声明并挂到元素上（支持多条逗号分隔与可选缓动曲线，如 `"opacity 0 120ms ease_out, scale 0.96"`）。
pub fn apply_exit_spec(mut el: Element, raw: &str) -> Element {
    for seg in markup_syntax::values::motion_segments(raw) {
        let item = markup_syntax::values::exit_segment(seg).and_then(|(name, raw, curve)| {
            let prop = Property::from_name(name).ok_or_else(|| format!("无效属性 {name}"))?;
            let value = crate::sheet::frame_value(prop.id(), raw)?;
            Ok((prop, value, curve.map(crate::sheet::compile_curve)))
        });
        match item {
            Ok((prop, value, Some(curve))) => el = el.exit_with(prop, value, curve),
            Ok((prop, value, None)) => el = el.exit(prop, value),
            Err(problem) => tracing::warn!("无法应用退场声明 `{seg}`，{problem}"),
        }
    }
    el
}

/// 供 `.aur` 静态代码生成构建 `Select`，允许键类型自动经 `Into<V>` 转换（如 `&str` → `String`）。
pub fn build_select<V, K, L>(sig: Signal<V>, opts: impl IntoIterator<Item = (K, L)>) -> controls::Select<V>
where
    V: Clone + PartialEq + 'static,
    K: Into<V>,
    L: Into<String>,
{
    opts.into_iter().fold(controls::Select::new(sig), |s, (k, l)| s.option(k.into(), l.into()))
}

/// 供 `.aur` 静态代码生成构建 `Segmented`，允许键类型自动经 `Into<V>` 转换。
pub fn build_segmented<V, K, L>(sig: Signal<V>, opts: impl IntoIterator<Item = (K, L)>) -> controls::Segmented<V>
where
    V: Clone + PartialEq + 'static,
    K: Into<V>,
    L: Into<String>,
{
    opts.into_iter().fold(controls::Segmented::new(sig), |s, (k, l)| s.option(k.into(), l.into()))
}

/// 供 `.aur` 静态代码生成构建 `RadioGroup`，允许键类型自动经 `Into<V>` 转换。
pub fn build_radio_group<V, K, L>(sig: Signal<V>, opts: impl IntoIterator<Item = (K, L)>) -> controls::RadioGroup<V>
where
    V: Clone + PartialEq + 'static,
    K: Into<V>,
    L: Into<String>,
{
    opts.into_iter().fold(controls::RadioGroup::new(sig), |s, (k, l)| s.option(k.into(), l.into()))
}
