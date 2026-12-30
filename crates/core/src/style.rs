//! 样式对象：一组元素属性（布局、绘制、文字、过渡），可以带"在某个状态下"的值（悬停、按下、焦点、禁用，
//! 控件的部位还有选中、勾选、打开）。定义一次，到处用：放进函数、自己的结构体，用 `+` 合起来，
//! `.style(&s)` 用到任何元素上，基础控件的每个部位也收样式对象（见 `aureole-controls`）。
//!
//! 用到元素上就是按顺序调用对应的链式方法：静态值还是静态值，绑定还是绑定；只有在某个状态下有值的属性
//! 才多一个绑定（读状态，选出当前的值）。没有状态的样式对象不记任何状态，每帧也没有额外的开销。

use std::any::Any;
use std::cell::Cell;
use std::ops::Add;
use std::rc::Rc;

use animation::Curve;
use reactive::{Memo, Signal, signal};
use scene::Color;
use aureole_inline::InlineVec;

use crate::element::Element;
use crate::gradient::Fill;
use crate::layout::Length;
use crate::property::registry::{Eval, FromPropValue, PropKey, PropId, PropSet, PropType, Props, Slot, Stored, eval, split};
use crate::property::{IntoProp, Prop, Property};

thread_local! {
    // 只在解析部位的默认工厂内开启，用户的覆盖、嵌套部位的语义层和焦点始终允许绘制。
    static STRUCTURE_ONLY: Cell<bool> = const { Cell::new(false) };
}

/// 跳过默认装饰必须发生在写入属性之前，否则派生部位会先覆盖继承的显式样式再把它删掉。
pub(crate) fn building_structure<T>(enabled: bool, build: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) { STRUCTURE_ONLY.set(self.0); }
    }
    let _restore = Restore(STRUCTURE_ONLY.replace(enabled));
    build()
}

fn decoration(id: PropId) -> bool {
    matches!(id,
        PropId::BACKGROUND | PropId::COLOR | PropId::BORDER_COLOR | PropId::BORDER_WIDTH |
        PropId::RADIUS | PropId::RADIUS_TOP_LEFT | PropId::RADIUS_TOP_RIGHT |
        PropId::RADIUS_BOTTOM_RIGHT | PropId::RADIUS_BOTTOM_LEFT | PropId::SHADOW |
        PropId::BACKDROP_BLUR | PropId::BACKDROP_SATURATION)
}

/// 元素用上的一个样式对象：样式、状态、`style_when` 的条件
pub(crate) type AppliedStyle = (Style, States, Option<Memo<bool>>);

/// 元素用上的样式对象，按用的顺序（一个以内不分配）
pub(crate) type AppliedStyles = InlineVec<AppliedStyle, 1>;

// ---- 状态 ----

/// 样式对象按哪种状态换值。几个状态同时成立时，**排在后面的优先**：
/// 悬停 < 焦点 < 按下 < 选中 < 勾选 < 打开 < 禁用。
/// 嵌套写的（同时满足几个状态，比如"勾选并且悬停"）先比其中最靠后的那个，一样时再比下一个，所以
/// "勾选并且悬停"优先于只写了"勾选"的，"勾选并且按下"又优先于"勾选并且悬停"。禁用时不算悬停和按下。
/// 这是一个样式对象里的；后面再用的样式对象写了"勾选"时，前面的"勾选并且悬停"让给它（见 [`Style::extend`]）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum State {
    /// 指针在上面（含子元素）
    Hovered,
    /// 显示焦点的时候：用键盘（Tab、方向键）得到焦点、画焦点环时；输入框只要有焦点就算（插入点在里面）
    Focused,
    /// 指针按着
    Pressed,
    /// 选中（下拉列表里当前的值）
    Selected,
    /// 勾选、打开（复选框、开关、单选的一项）
    Checked,
    /// 展开（下拉框打开着）
    Open,
    /// 禁用
    Disabled,
}

impl State {
    /// 全部状态，按优先级从低到高
    pub const ALL: [State; 7] =
        [State::Hovered, State::Focused, State::Pressed, State::Selected, State::Checked, State::Open, State::Disabled];

    /// 状态在掩码里的位：位越高优先级越高，所以掩码按数值比较就是按优先级比较
    pub(crate) const fn bit(self) -> u16 {
        1 << self as u16
    }
}

/// 悬停的位
pub const HOVERED: u16 = State::Hovered.bit();
pub(crate) const FOCUSED: u16 = State::Focused.bit();
/// 按下的位
pub const PRESSED: u16 = State::Pressed.bit();
pub(crate) const DISABLED: u16 = State::Disabled.bit();
/// 元素自己能记的状态：悬停、焦点、按下、禁用
pub const TRACKABLE: u16 = HOVERED | FOCUSED | PRESSED | DISABLED;
/// 交互的反馈：悬停、焦点、按下。它们是某种样子上的变化，不是另一种样子（[`Style::extend`] 按它让）
const FEEDBACK: u16 = HOVERED | FOCUSED | PRESSED;

// 层叠和只读样式报告共用同一个状态覆盖判定。
pub(crate) fn replaced_by(old: u16, mask: u16) -> bool {
    old & mask == mask && old & !mask & !FEEDBACK == 0
}

/// 样式对象按哪些状态切换：每种状态一个响应式的读取（信号、派生值、闭包），或者固定的 `true` / `false`。
/// 克隆只加引用计数。
///
/// 用 [`Element::style_with`] 交给样式对象；这里没给的悬停、焦点、按下、禁用由元素自己记。
/// 自己做的列表行、标签这类有"选中"的东西用它：
///
/// ```
/// # use aureole::prelude::*;
/// let picked = signal(false);
/// let row_style = Style::new()
///     .padding_x(8)
///     .hovered(|s| s.background(Color::hex(0xf0f2f5)))
///     .selected(|s| s.background(Color::hex(0xe7effd)).color(Color::hex(0x2563eb)));
/// row().style_with(&row_style, &States::new().selected(picked)).child(text("收件箱"));
/// ```
#[derive(Clone, Default)]
pub struct States(Option<Rc<StatesInner>>);

#[derive(Clone, Default)]
struct StatesInner {
    /// 元素或控件记下的悬停、焦点、按下、禁用，`from_bits` 里的状态读它
    bits: Option<Signal<u16>>,
    from_bits: u16,
    /// 给出了的状态（包括固定为假的）
    provided: u16,
    /// 一直成立的
    always: u16,
    /// 一般只有悬停、按下、焦点、勾选这几个：放在里面，建状态、给每个部位复制一份时不另外分配
    readers: InlineVec<Reader, 4>,
    /// `style_when` 的条件，第 `i` 个是条件位 `1 << i`。一个条件一个派生值，用它的各个属性都读这一个
    conditions: InlineVec<Memo<bool>, 1>,
}

/// `style_when` 的条件位：一个元素上第几次 `style_when` 就是第几位
type Conds = u32;

/// 一层什么时候生效：`mask` 里的状态都成立，`when` 里的条件都成立，`unless` 里的条件都不成立。
/// 没用 `style_when` 时两个条件都是 0，就是按状态的掩码
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Gate {
    mask: u16,
    when: Conds,
    unless: Conds,
}

impl Gate {
    /// 只看状态
    const fn of(mask: u16) -> Self {
        Self { mask, when: 0, unless: 0 }
    }

    /// 要求成立的条件又要求不成立：永远不会生效
    const fn dead(self) -> bool {
        self.when & self.unless != 0
    }

    fn holds(self, now: u16, on: Conds) -> bool {
        now & self.mask == self.mask && on & self.when == self.when && on & self.unless == 0
    }
}

/// 一种状态的读取函数：状态的位，什么时候成立
type Reader = (u16, Rc<dyn Fn() -> bool>);

impl States {
    /// 空的：所有状态都由元素自己记
    pub fn new() -> Self {
        Self(None)
    }

    fn inner(&mut self) -> &mut StatesInner {
        Rc::make_mut(self.0.get_or_insert_with(Default::default))
    }

    /// 某个状态什么时候成立：`true` / `false`、信号、派生值、闭包
    pub fn when(mut self, state: State, value: impl IntoProp<bool>) -> Self {
        let bit = state.bit();
        let inner = self.inner();
        inner.from_bits &= !bit;
        inner.always &= !bit;
        inner.readers.retain(|(b, _)| *b != bit);
        inner.provided |= bit;
        match value.into_prop() {
            Prop::Static(true) => inner.always |= bit,
            Prop::Static(false) => {}
            Prop::Dynamic(f) => inner.readers.push((bit, Rc::from(f))),
        }
        self
    }

    /// 悬停
    pub fn hovered(self, value: impl IntoProp<bool>) -> Self {
        self.when(State::Hovered, value)
    }

    /// 显示焦点
    pub fn focused(self, value: impl IntoProp<bool>) -> Self {
        self.when(State::Focused, value)
    }

    /// 按下
    pub fn pressed(self, value: impl IntoProp<bool>) -> Self {
        self.when(State::Pressed, value)
    }

    /// 选中
    pub fn selected(self, value: impl IntoProp<bool>) -> Self {
        self.when(State::Selected, value)
    }

    /// 勾选、打开
    pub fn checked(self, value: impl IntoProp<bool>) -> Self {
        self.when(State::Checked, value)
    }

    /// 展开
    pub fn open(self, value: impl IntoProp<bool>) -> Self {
        self.when(State::Open, value)
    }

    /// 禁用
    pub fn disabled(self, value: impl IntoProp<bool>) -> Self {
        self.when(State::Disabled, value)
    }

    /// 某个状态此刻是否成立（响应式）；没给出的是 `false`
    pub fn contains(&self, state: State) -> bool {
        self.current(state.bit()) != 0
    }

    /// 悬停、焦点、按下、禁用里 `mask` 的这几种读这个信号里的位，覆盖前面给的
    pub(crate) fn with_bits(mut self, bits: Signal<u16>, mask: u16) -> Self {
        let inner = self.inner();
        // 已经有另一个信号（很少见）：原来从它读、这次不由新信号接管的状态改成读取函数
        if let Some(old) = inner.bits.take().filter(|old| *old != bits) {
            for state in State::ALL {
                let bit = state.bit();
                if inner.from_bits & bit != 0 && mask & bit == 0 {
                    inner.readers.push((bit, Rc::new(move || old.get() & bit != 0)));
                }
            }
            inner.from_bits &= mask;
        }
        inner.bits = Some(bits);
        inner.from_bits |= mask;
        inner.provided |= mask;
        inner.always &= !mask;
        inner.readers.retain(|(b, _)| *b & mask == 0);
        self
    }

    /// 加一个 `style_when` 的条件，返回它的条件位
    fn with_condition(mut self, on: Memo<bool>) -> (Self, Conds) {
        let conditions = &mut self.inner().conditions;
        let index = conditions.len();
        assert!(index < Conds::BITS as usize, "一个元素上最多用 {} 次 `style_when`", Conds::BITS);
        conditions.push(on);
        (self, 1 << index)
    }

    /// 此刻成立的条件（只读 `needed` 里的，响应式）
    fn conditions(&self, needed: Conds) -> Conds {
        let Some(s) = &self.0 else { return 0 };
        s.conditions.iter().enumerate().fold(0, |on, (i, c)| if needed & (1 << i) != 0 && c.get() { on | 1 << i } else { on })
    }

    /// 两组状态合起来：`top` 给出了的盖过这里的。条件只在这里加（`top` 是使用的人给的 `States`，没有条件）
    pub(crate) fn overlay(&self, top: &States) -> States {
        let Some(t) = &top.0 else { return self.clone() };
        debug_assert!(t.conditions.is_empty(), "条件只加在元素记下的状态上");
        if self.0.is_none() {
            return top.clone();
        }
        let mut out = self.clone();
        if let Some(bits) = t.bits {
            out = out.with_bits(bits, t.from_bits);
        }
        let inner = out.inner();
        let given = t.provided & !t.from_bits;
        inner.from_bits &= !given;
        inner.always = (inner.always & !given) | t.always;
        inner.readers.retain(|(b, _)| *b & given == 0);
        inner.readers.extend(t.readers.iter().cloned());
        inner.provided |= t.provided;
        out
    }

    /// 给出了的状态
    fn provided(&self) -> u16 {
        self.0.as_ref().map_or(0, |s| s.provided)
    }

    pub(crate) fn provided_bits(&self) -> u16 {
        self.provided()
    }

    pub(crate) fn with_own_bits(self, bits: Signal<u16>, mask: u16) -> Self {
        self.with_bits(bits, mask)
    }

    pub(crate) fn with_cond_memo(self, on: Memo<bool>) -> (Self, u32) {
        self.with_condition(on)
    }

    /// 可能成立的状态
    fn live(&self) -> u16 {
        self.0.as_ref().map_or(0, |s| s.always | s.from_bits | s.readers.iter().fold(0, |m, (b, _)| m | b))
    }

    fn always(&self) -> u16 {
        self.0.as_ref().map_or(0, |s| s.always)
    }

    /// 此刻成立的状态（只读 `needed` 里的，响应式）。悬停、按下在禁用时不算
    pub(crate) fn current(&self, needed: u16) -> u16 {
        let Some(s) = &self.0 else { return 0 };
        let feedback = needed & (HOVERED | PRESSED) != 0;
        let needed = if feedback { needed | (DISABLED & s.provided) } else { needed };
        let mut now = s.always & needed;
        let mut blocked = false;
        if let Some(bits) = s.bits {
            let wanted = needed & s.from_bits;
            if wanted != 0 || (feedback && s.from_bits & (HOVERED | PRESSED) != 0) {
                let raw = bits.get();
                now |= raw & wanted;
                // 记下的悬停、按下：元素禁用时都不算（不管样式用不用禁用状态）
                blocked = feedback && raw & DISABLED != 0;
            }
        }
        for (bit, read) in &s.readers {
            if needed & bit != 0 && read() {
                now |= bit;
            }
        }
        if blocked || now & DISABLED != 0 { now & !(HOVERED | PRESSED) } else { now }
    }
}

// ---- 按平时的底色算出来的悬停、按下 ----

/// 悬停时底色变深（深色的底变浅）多少
const HOVER_SHIFT: f32 = 0.08;
/// 按下时
const PRESSED_SHIFT: f32 = 0.16;

/// 按平时的底色算悬停、按下时的：浅一些的颜色往黑里调，很深的颜色往白里调，透明度不变。
/// 全透明的底、渐变算不出来（`None`），绑定的底色算成一个跟着它变的绑定
fn derived_background(base: &Value, shift: f32) -> Option<Value> {
    match base {
        Value::Static(_) => {
            let mut fill: Option<Fill> = None;
            base.eval(PropId::BACKGROUND, &mut fill);
            shifted(fill?, shift).map(|f| Value::Static(f.store()))
        }
        Value::Dynamic(f) => {
            let f = f.clone();
            let derived = move || {
                let mut fill: Option<Fill> = None;
                f.eval(&mut fill);
                let fill = fill.unwrap_or(Fill::Color(Color::TRANSPARENT));
                shifted(fill.clone(), shift).unwrap_or(fill)
            };
            Some(Value::Dynamic(Rc::new(derived)))
        }
    }
}

/// 纯色按亮度往黑或白里调 `shift`；全透明、渐变不调
fn shifted(fill: Fill, shift: f32) -> Option<Fill> {
    let Fill::Color(c) = fill else { return None };
    let [r, g, b, a] = c.0;
    if a == 0 {
        return None;
    }
    let [lr, lg, lb, _] = c.to_linear();
    let luminance = 0.2126 * lr + 0.7152 * lg + 0.0722 * lb;
    let target = if luminance > 0.06 { 0.0 } else { 255.0 };
    // 往白里调得少一点：深色的底上同样的量显得更跳
    let amount = if luminance > 0.06 { shift } else { shift * 0.75 };
    let mix = |v: u8| (f32::from(v) + (target - f32::from(v)) * amount).round().clamp(0.0, 255.0) as u8;
    Some(Fill::Color(Color([mix(r), mix(g), mix(b), a])))
}

// ---- 属性值 ----

/// 样式对象里一个属性的值：静态值，或者共用的读取函数（一个样式对象用到几个元素上，每个元素都用这一个闭包，不再分配）
#[derive(Clone)]
enum Value {
    Static(Stored),
    Dynamic(Rc<dyn Eval>),
}

impl Value {
    fn from_slot(slot: Slot) -> Self {
        match slot {
            Slot::Static(s) => Self::Static(s),
            Slot::Bound(f) => Self::Dynamic(Rc::from(f)),
            Slot::Shared(f) => Self::Dynamic(f),
        }
    }

    /// 设到元素上：静态值复制一份，绑定共用闭包
    fn slot(&self) -> Slot {
        match self {
            Self::Static(s) => Slot::Static(s.clone()),
            Self::Dynamic(f) => Slot::Shared(f.clone()),
        }
    }

    /// 求值，写进 `out`（`Option<属性的类型>`）
    #[inline]
    fn eval(&self, id: PropId, out: &mut dyn Any) {
        match self {
            Self::Static(s) => (id.metadata().put)(s, out),
            Self::Dynamic(f) => f.eval(out),
        }
    }
}

/// 一个属性和它的值（用注册表的键，不另写属性清单）
#[derive(Clone)]
struct Decl {
    id: PropId,
    value: Value,
}

/// 有状态的属性：一个绑定，读状态（和 `style_when` 的条件），选出第一个成立的层的值，都不成立时是平时的值
struct Layered {
    id: PropId,
    base: Value,
    layers: Box<[(Gate, Value)]>,
    states: States,
    needed: u16,
    /// 要读的条件；没用 `style_when` 时是 0，不读
    conds: Conds,
}

impl Eval for Layered {
    fn eval(&self, out: &mut dyn Any) {
        let now = self.states.current(self.needed);
        let on = if self.conds != 0 { self.states.conditions(self.conds) } else { 0 };
        for (gate, value) in self.layers.iter() {
            if gate.holds(now, on) {
                return value.eval(self.id, out);
            }
        }
        self.base.eval(self.id, out)
    }
}

/// 有状态的属性设到元素上：平时的值是样式对象给的，没给时是元素上原来的，元素上也没有时是注册表里的默认值。
/// 返回用的平时的值和建出来的绑定的身份
fn combine(id: PropId, base: Option<&Decl>, layers: &[(Gate, &Decl)], el: &mut Element, states: &States, inline: bool) -> (Decl, Option<*const ()>) {
    let base = match base {
        Some(d) => d.value.clone(),
        None => match el.props.take(id) {
            Some(entry) => Value::from_slot(entry.slot),
            None => Value::Static((id.metadata().default_stored)()),
        },
    };
    let layers: Box<[(Gate, Value)]> = layers.iter().map(|(g, d)| (*g, d.value.clone())).collect();
    let slot = bind_layers(id, base.clone(), layers, states);
    let identity = slot.identity();
    el.props.put(id, slot, !inline);
    (Decl { id, value: base }, identity)
}

/// 按状态选值的绑定。最高优先级的那层一直成立时就是那一层的值
fn bind_layers(id: PropId, base: Value, layers: Box<[(Gate, Value)]>, states: &States) -> Slot {
    let always = states.always();
    if let Some((gate, value)) = layers.first()
        && gate.mask & !always == 0
        && gate.when == 0
        && gate.unless == 0
    {
        return value.slot();
    }
    let needed = layers.iter().fold(0, |m, (gate, _)| m | gate.mask);
    let conds = layers.iter().fold(0, |m, (gate, _)| m | gate.when | gate.unless);
    Slot::Bound(Box::new(Layered { id, base, layers, states: states.clone(), needed, conds }))
}

/// 元素上这个属性此刻还是 `identity` 那个绑定（上一个样式对象建的，没被后面的链式方法换掉）
fn holds(el: &Element, id: PropId, identity: *const ()) -> bool {
    el.props.get(id).and_then(|e| e.slot.identity()) == Some(identity)
}

// ---- 样式对象 ----

/// 样式对象：一组元素属性，可以带"在某个状态下"的值。定义一次，到处用；克隆只加引用计数。
///
/// - 能放进去的：布局（尺寸、内边距、外边距、间距、方向、对齐、伸缩）、绘制（背景和渐变、边框和渐变边框、圆角、投影、
///   透明度、滤镜、平移缩放旋转）、文字（字号、字重、行高、颜色、字距、对齐、下划线……，照常继承）、指针形状、过渡
///   （`.transition(..)`）；其他元素方法用 [`Style::chain`]。值和元素的链式方法一样：静态值、信号、派生值、闭包。
/// - 状态：`.hovered(|s| ..)`、`.pressed(..)`、`.focused(..)`、`.disabled(..)`，控件的部位还有 `.checked(..)`、
///   `.selected(..)`、`.open(..)`；可以嵌套（`.checked(|s| s.hovered(..))` 是"勾选并且悬停"）。
///   同时成立时谁优先见 [`State`]。状态一变属性立即换成新值；元素（或样式对象）声明了过渡（`.transition(..)`）时按过渡变过去。
/// - 合起来：`a + &b`（或 `a.extend(&b)`）按属性、按状态逐个合：`b` 在某个状态下设了的值，盖过 `a` 在这个状态、
///   以及这个状态再加上悬停、焦点、按下时的值（`b` 写了"勾选"，`a` 的"勾选并且悬停"也让给它；`b` 只写了平时的值，
///   `a` 悬停、按下时的也让掉）；`a` 在勾选、选中、展开、禁用这些别的样子下的值留着。`a` 不变。
/// - 用到元素上：[`Element::style`]，见那里的先后规则。
///
/// 只在某个状态下设、平时没设的属性，平时用元素上原来的值；元素上也没有时用默认值
/// （文字颜色、字号这些继承的属性也是默认值，不是继承来的，要继承时平时的值也设上）。
///
/// ```
/// # use aureole::prelude::*;
/// fn chip() -> Style {
///     Style::new()
///         .padding_x(10)
///         .height(28)
///         .radius(14)
///         .background(Color::WHITE)
///         .border(1, Color::hex(0xc4cad2))
///         .hovered(|s| s.background(Color::hex(0xf0f2f5)))
///         .pressed(|s| s.background(Color::hex(0xe3e7ec)))
/// }
/// let chip = chip();
/// let active = chip.clone() + &Style::new().color(Color::hex(0x2563eb)).border_color(Color::hex(0x2563eb));
/// row().gap(8).child(text("全部").style(&active)).child(text("未读").style(&chip));
/// ```
#[derive(Clone, Default)]
pub struct Style(Option<Rc<Inner>>);

/// 声明式样式或视图元素在一份源文件快照里的位置。
#[cfg(feature = "inspect")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyleOrigin {
    /// 源文件路径。
    pub file: Rc<str>,
    /// 属性名，空字符串标记元素本身。
    pub property: String,
    /// 属性值的 UTF-8 字节范围，末端不含。
    pub range: [usize; 2],
    /// 从 1 开始的行号。
    pub line: u32,
    /// 从 1 开始的字符列。
    pub column: u32,
    /// 文件快照标识。
    pub stamp: u64,
    /// 是否为可直接替换的声明值。
    pub writable: bool,
    /// 直接写在元素上的属性，组合值需要用引号包围。
    pub attribute: bool,
}

#[cfg(feature = "inspect")]
pub(crate) type SourceMap = Rc<dyn Fn() -> Vec<StyleOrigin>>;

#[derive(Clone, Default)]
struct Inner {
    #[cfg(feature = "inspect")]
    sources: Option<SourceMap>,
    /// 在源码哪一行建的：`Style::new()` 的那一行；`a + &b` 是 `a` 的
    #[cfg(feature = "inspect")]
    origin: Option<&'static std::panic::Location<'static>>,
    /// 来自 [`crate::theme::Part::style`] 的部位全名（如 `"slider.thumb"`、`"button"`），供样式表 `::part` 自动标注
    part_name: Option<&'static str>,
    /// 平时的值，每种属性一个
    base: Vec<Decl>,
    /// 各状态（掩码）下的值，按状态的优先级从高到低排；`style_when` 合进来的层还带着条件
    layers: Vec<Layer>,
    animations: Vec<(Property, Curve)>,
    extras: Vec<Rc<dyn Fn(Element) -> Element>>,
}

#[derive(Clone)]
struct Layer {
    gate: Gate,
    decls: Vec<Decl>,
    /// 只在这个状态会出现的元素上声明的过渡
    animations: Vec<(Property, Curve)>,
}

/// 同一种属性后设的换掉先设的
fn put(decls: &mut Vec<Decl>, decl: Decl) {
    let id = decl.id;
    match decls.iter_mut().find(|d| d.id == id) {
        Some(existing) => *existing = decl,
        None => decls.push(decl),
    }
}

fn put_animation(animations: &mut Vec<(Property, Curve)>, property: Property, curve: Curve) {
    match animations.iter_mut().find(|(p, _)| *p == property) {
        Some(existing) => existing.1 = curve,
        None => animations.push((property, curve)),
    }
}

/// 状态的名字，和 [`State::ALL`] 一一对应
#[cfg(feature = "inspect")]
const STATE_NAMES: [&str; 7] = ["hovered", "focused", "pressed", "selected", "checked", "open", "disabled"];

/// 开发工具读到的样式对象里的一个值：属性、状态的掩码（平时是 0）、静态值（跟着信号的是 `None`）
#[cfg(feature = "inspect")]
pub(crate) type InspectedDecl = (PropId, u16, Option<crate::property::registry::AnyValue>);

/// 用到元素上之后，有状态的一种属性：平时的值、各状态下的值、建出来的绑定的身份
#[derive(Clone)]
struct Applied {
    key: PropId,
    base: Decl,
    layers: Vec<(Gate, Decl)>,
    id: *const (),
}

/// 元素上记着的：样式对象建的有状态的属性，和用的状态。后面再用样式对象时和它们按状态合起来
#[derive(Clone)]
pub(crate) struct StyleMemo {
    applied: Vec<Applied>,
    states: States,
}

impl Style {
    /// 空的样式对象。开着开发工具（`inspect` 特性）时记下这是源码哪一行建的
    #[track_caller]
    pub fn new() -> Self {
        #[cfg(feature = "inspect")]
        return Self(Some(Rc::new(Inner { origin: Some(std::panic::Location::caller()), ..Inner::default() })));
        #[cfg(not(feature = "inspect"))]
        Self(None)
    }

    /// 开发工具读：建它的那一行，和它设的每个值（属性、状态的掩码，静态值；跟着信号的是 `None`），平时的在前
    #[cfg(feature = "inspect")]
    pub(crate) fn inspect(&self) -> (Option<&'static std::panic::Location<'static>>, Vec<InspectedDecl>) {
        let Some(inner) = &self.0 else { return (None, Vec::new()) };
        let value = |id: PropId, v: &Value| match v {
            Value::Static(stored) => (id.metadata().stored_value)(stored),
            Value::Dynamic(_) => None,
        };
        let mut out: Vec<InspectedDecl> = inner.base.iter().map(|d| (d.id, 0, value(d.id, &d.value))).collect();
        // 状态按优先级从低到高列（存的时候是从高到低）
        for layer in inner.layers.iter().rev() {
            out.extend(layer.decls.iter().map(|d| (d.id, layer.gate.mask, value(d.id, &d.value))));
        }
        (inner.origin, out)
    }

    /// 开发工具读：它写的过渡（平时的和各状态里的，同一个属性后写的算数），属性和曲线
    #[cfg(feature = "inspect")]
    pub(crate) fn inspect_transitions(&self) -> Vec<(PropId, Curve)> {
        let Some(inner) = &self.0 else { return Vec::new() };
        let mut out: Vec<(PropId, Curve)> = Vec::new();
        for &(property, curve) in inner.animations.iter().chain(inner.layers.iter().flat_map(|l| l.animations.iter())) {
            let id = property.id();
            match out.iter_mut().find(|(p, _)| *p == id) {
                Some(existing) => existing.1 = curve,
                None => out.push((id, curve)),
            }
        }
        out
    }

    /// 开发工具读：这个属性平时（不看状态、不看条件）的静态值；没设、跟着信号时是 `None`
    #[cfg(feature = "inspect")]
    pub(crate) fn plain_value(&self, prop: PropId) -> Option<crate::property::registry::AnyValue> {
        let inner = self.0.as_ref()?;
        match &inner.base.iter().find(|d| d.id == prop)?.value {
            Value::Static(stored) => (prop.metadata().stored_value)(stored),
            Value::Dynamic(_) => None,
        }
    }

    /// 状态的掩码写成名字（`hovered`、`checked+hovered`）
    #[cfg(feature = "inspect")]
    pub(crate) fn state_names(mask: u16) -> String {
        State::ALL.iter().zip(STATE_NAMES).filter(|(s, _)| mask & s.bit() != 0).map(|(_, n)| n).collect::<Vec<_>>().join("+")
    }

    /// 名字读回掩码（[`Style::state_names`] 反过来；空的是平时，`0`）；有不认识的名字时是 `None`
    #[cfg(feature = "inspect")]
    pub(crate) fn state_mask(names: &str) -> Option<u16> {
        names.split('+').filter(|n| !n.is_empty()).try_fold(0, |mask, name| {
            let i = STATE_NAMES.iter().position(|n| *n == name.trim())?;
            Some(mask | State::ALL[i].bit())
        })
    }

    /// 这个属性在哪些状态下有值（掩码，按优先级从高到低；平时的值不算）
    #[cfg(feature = "inspect")]
    pub(crate) fn state_layers(&self, prop: PropId) -> Vec<u16> {
        let Some(inner) = &self.0 else { return Vec::new() };
        inner.layers.iter().filter(|l| l.decls.iter().any(|d| d.id == prop)).map(|l| l.gate.mask).collect()
    }

    /// 什么都没设
    pub fn is_empty(&self) -> bool {
        self.0.as_ref().is_none_or(|s| s.base.is_empty() && s.layers.is_empty() && s.animations.is_empty() && s.extras.is_empty())
    }

    /// 按属性谓词拆分样式对象：返回 `(保留的部分, 抽出的部分)`。
    /// 供浮层滚动封装把排布属性（内边距、间距、对齐、方向、网格）移交给内层滚动容器，避免样式表挂载时在外层重复叠算。
    pub(crate) fn partition_props(&self, moved: impl Fn(PropId) -> bool) -> (Self, Self) {
        let Some(inner) = &self.0 else { return (Self(None), Self(None)) };
        let has_moved = inner.base.iter().any(|d| moved(d.id))
            || inner.animations.iter().any(|(p, _)| moved(p.id()))
            || inner.layers.iter().any(|l| l.decls.iter().any(|d| moved(d.id)) || l.animations.iter().any(|(p, _)| moved(p.id())));
        if !has_moved {
            return (self.clone(), Self(None));
        }
        let mut kept = Inner {
            #[cfg(feature = "inspect")]
            sources: inner.sources.clone(),
            #[cfg(feature = "inspect")]
            origin: inner.origin,
            part_name: inner.part_name,
            base: Vec::new(),
            layers: Vec::new(),
            animations: Vec::new(),
            extras: inner.extras.clone(),
        };
        let mut extracted = Inner {
            #[cfg(feature = "inspect")]
            sources: inner.sources.clone(),
            #[cfg(feature = "inspect")]
            origin: inner.origin,
            part_name: None,
            base: Vec::new(),
            layers: Vec::new(),
            animations: Vec::new(),
            extras: Vec::new(),
        };
        for decl in &inner.base {
            if moved(decl.id) {
                extracted.base.push(decl.clone());
            } else {
                kept.base.push(decl.clone());
            }
        }
        for &(prop, curve) in &inner.animations {
            if moved(prop.id()) {
                extracted.animations.push((prop, curve));
            } else {
                kept.animations.push((prop, curve));
            }
        }
        for layer in &inner.layers {
            let (mut k_decls, mut e_decls) = (Vec::new(), Vec::new());
            for decl in &layer.decls {
                if moved(decl.id) {
                    e_decls.push(decl.clone());
                } else {
                    k_decls.push(decl.clone());
                }
            }
            let (mut k_anims, mut e_anims) = (Vec::new(), Vec::new());
            for &(prop, curve) in &layer.animations {
                if moved(prop.id()) {
                    e_anims.push((prop, curve));
                } else {
                    k_anims.push((prop, curve));
                }
            }
            if !k_decls.is_empty() || !k_anims.is_empty() {
                kept.layers.push(Layer { gate: layer.gate, decls: k_decls, animations: k_anims });
            }
            if !e_decls.is_empty() || !e_anims.is_empty() {
                extracted.layers.push(Layer { gate: layer.gate, decls: e_decls, animations: e_anims });
            }
        }
        let wrap = |s: Inner| {
            if s.base.is_empty() && s.layers.is_empty() && s.animations.is_empty() && s.extras.is_empty() {
                Self(None)
            } else {
                Self(Some(Rc::new(s)))
            }
        };
        (wrap(kept), wrap(extracted))
    }

    /// 给调试器提供声明范围。只在查看该节点时读取。
    #[cfg(feature = "inspect")]
    pub fn with_source_map(mut self, read: impl Fn() -> Vec<StyleOrigin> + 'static) -> Self {
        self.inner().sources = Some(Rc::new(read));
        self
    }

    #[cfg(feature = "inspect")]
    pub(crate) fn source_map(&self) -> Option<SourceMap> {
        self.0.as_ref()?.sources.clone()
    }

    fn inner(&mut self) -> &mut Inner {
        let inner = Rc::make_mut(self.0.get_or_insert_with(Default::default));
        inner.part_name = None;
        inner
    }

    fn put_slot(&mut self, id: PropId, slot: Slot) {
        if STRUCTURE_ONLY.get() && decoration(id) { return; }
        let base = &mut self.inner().base;
        id.assign(slot, |id, slot| put(base, Decl { id, value: Value::from_slot(slot) }));
    }

    fn decl(mut self, id: PropId, slot: Slot) -> Self {
        self.put_slot(id, slot);
        self
    }

    /// 按键设一个属性：`Style::new().set(property::OPACITY, 0.5)`，和 `.opacity(0.5)` 一样（属性的方法就是调用它），
    /// 能转换的和链式方法一样转换（[`FromPropValue`]）
    pub fn set<T: FromPropValue<V>, V: 'static>(self, key: PropKey<T>, value: impl IntoProp<V>) -> Self {
        self.decl(key.id(), value.into_slot(T::from_prop_value))
    }

    /// 按属性编号与文字值解析并设置静态值（与 [`PropMetadata::parse`](crate::property::PropMetadata::parse) 同源，供 `.aurs` 样式表与调试工具共用）
    pub fn set_parsed(self, id: PropId, text: &str) -> Result<Self, crate::property::registry::ParseError> {
        let stored = (id.metadata().parse_stored)(text)?;
        Ok(self.decl(id, Slot::Static(stored)))
    }

    /// 其他元素方法：用到元素上时调用（在属性之后）。只能放在平时的值里，不能放进状态
    ///
    /// ```
    /// # use aureole::prelude::*;
    /// let caption = Style::new().font_size(12).chain(|el| el.max_lines(1).tabular_numbers(true));
    /// ```
    pub fn chain(mut self, f: impl Fn(Element) -> Element + 'static) -> Self {
        self.inner().extras.push(Rc::new(f));
        self
    }

    // ---- 状态 ----

    /// 在某个状态下的值：`f` 收到一个空的样式对象，在里面设这个状态下的属性，也可以再嵌套状态
    pub fn when(mut self, state: State, f: impl FnOnce(Style) -> Style) -> Self {
        let nested = if state == State::Focused && STRUCTURE_ONLY.get() {
            building_structure(false, || f(Style::new()))
        } else {
            f(Style::new())
        };
        if let Some(nested) = nested.0 {
            debug_assert!(nested.extras.is_empty(), "状态里只能放属性和过渡，不能放 `.chain(..)`");
            let inner = self.inner();
            let bit = state.bit();
            inner.merge_layer(Gate::of(bit), &nested.base, &nested.animations);
            for layer in &nested.layers {
                inner.merge_layer(Gate { mask: bit | layer.gate.mask, ..layer.gate }, &layer.decls, &layer.animations);
            }
        }
        self
    }

    /// 悬停时（禁用时不算）
    pub fn hovered(self, f: impl FnOnce(Style) -> Style) -> Self {
        self.when(State::Hovered, f)
    }

    /// 显示焦点时：用键盘得到焦点（画焦点环的时候）；输入框有焦点就算
    pub fn focused(self, f: impl FnOnce(Style) -> Style) -> Self {
        self.when(State::Focused, f)
    }

    /// 按下时（禁用时不算）
    pub fn pressed(self, f: impl FnOnce(Style) -> Style) -> Self {
        self.when(State::Pressed, f)
    }

    /// 选中时（控件的部位：下拉列表里当前的那一项；自己的元素用 [`Element::style_with`] 给出选中状态）
    pub fn selected(self, f: impl FnOnce(Style) -> Style) -> Self {
        self.when(State::Selected, f)
    }

    /// 勾选、打开时（复选框、开关、单选的一项）
    pub fn checked(self, f: impl FnOnce(Style) -> Style) -> Self {
        self.when(State::Checked, f)
    }

    /// 展开时（下拉框打开着）
    pub fn open(self, f: impl FnOnce(Style) -> Style) -> Self {
        self.when(State::Open, f)
    }

    /// 禁用时
    pub fn disabled(self, f: impl FnOnce(Style) -> Style) -> Self {
        self.when(State::Disabled, f)
    }

    // ---- 合起来 ----

    /// 标注部位名，供样式表定位；无装饰模式下即使没有属性也要保留标记。
    pub(crate) fn with_part_name(mut self, name: &'static str) -> Self {
        self.inner().part_name = Some(name);
        self
    }

    /// 是否直接来自主题部位（[`crate::theme::Part::style`]，含外观对部位的改写），在样式表层叠中排在样式表规则之下
    pub(crate) fn is_part(&self) -> bool {
        self.0.as_ref().is_some_and(|s| s.part_name.is_some())
    }

    /// 合进 `other`：按属性、按状态逐个合。`other` 在某个状态下（平时也算）设了的属性，这里同一个状态、
    /// 以及这个状态再加上悬停、焦点、按下的组合下的值都让给它：`other` 写了"勾选"，这里的"勾选并且悬停"不再生效；
    /// `other` 只写了平时的值，这里悬停、按下时的值也让掉。勾选、选中、展开、禁用是别的样子，这里写了的留着。
    /// 过渡和 `.chain(..)` 接在后面
    pub fn extend(mut self, other: &Style) -> Self {
        let Some(other_inner) = &other.0 else { return self };
        if other.is_empty() {
            return self;
        }
        if self.is_empty() {
            self.0 = Some(other_inner.clone());
            return self;
        }
        let inner = self.inner();
        inner.merge(other_inner, 0);
        self
    }

    fn has_layers(&self) -> bool {
        self.0.as_ref().is_some_and(|s| !s.layers.is_empty())
    }

    /// 纯静态声明无需持有响应式作用域。额外的构建闭包可能登记资源，仍交给作用域管理。
    pub(crate) fn is_static_declaration(&self) -> bool {
        self.0.as_ref().is_none_or(|s| {
            s.layers.is_empty() && s.extras.is_empty() && s.animations.is_empty()
                && s.base.iter().all(|d| matches!(d.value, Value::Static(_)))
        })
    }

    /// 设了的属性（平时的值和各状态下的）
    pub(crate) fn touches(&self, id: PropId) -> bool {
        self.0.as_ref().is_some_and(|s| s.base.iter().any(|d| d.id == id) || s.layers.iter().any(|l| l.decls.iter().any(|d| d.id == id)))
    }

    /// 将本样式对象的所有声明附加指定状态位掩码（用于样式表选择器如 `.btn:hover`）
    pub(crate) fn with_state_mask(&self, mask: u16) -> Style {
        let Some(inner) = &self.0 else { return Style::default() };
        if mask == 0 {
            return self.clone();
        }
        let mut out = Inner::default();
        #[cfg(feature = "inspect")]
        { out.sources = inner.sources.clone(); }
        if !inner.base.is_empty() || !inner.animations.is_empty() {
            out.merge_layer(Gate::of(mask), &inner.base, &inner.animations);
        }
        for layer in &inner.layers {
            let mut gate = layer.gate;
            gate.mask |= mask;
            out.merge_layer(gate, &layer.decls, &layer.animations);
        }
        Style(Some(Rc::new(out)))
    }

    // 调试快照只需要属性和当前参与层叠的状态，不读取动态属性的值。
    pub(crate) fn active_declarations(&self, bits: u16, mut visit: impl FnMut(PropId, u16)) {
        let Some(inner) = &self.0 else { return };
        for d in &inner.base { visit(d.id, 0); }
        for layer in &inner.layers {
            if layer.gate.holds(bits, 0) {
                for d in &layer.decls { visit(d.id, layer.gate.mask); }
            }
        }
    }

    /// 本样式对象在所有状态层中使用到的状态位掩码之并
    pub(crate) fn used_states(&self) -> u16 {
        self.0.as_ref().map_or(0, |inner| inner.used())
    }

    /// 以指定条件位将 `other` 合并进来（用于祖先状态依赖的选择器如 `.card:hover > .title`）
    pub(crate) fn extend_with_cond(mut self, other: &Style, cond: u32) -> Style {
        let Some(other) = &other.0 else { return self };
        self.inner().merge(other, cond);
        self
    }

    /// 在给定 `states` 下解析出本样式对象要写入节点的属性槽与过渡动画列表（供样式表层叠绑定）
    pub(crate) fn resolve_for_node(&self, states: &States) -> (Props, Vec<(PropId, Curve)>) {
        let Some(inner) = &self.0 else { return (Props::default(), Vec::new()) };
        let mut scratch = Element::default();
        if inner.layers.is_empty() {
            scratch = self.apply_plain(scratch);
        } else {
            let mut applied = Vec::new();
            scratch = inner.apply_layers(scratch, states, &mut applied, &[]);
        }
        (scratch.props, scratch.animations)
    }

    /// 没有状态：设上平时的值
    fn apply_plain(&self, mut el: Element) -> Element {
        let Some(inner) = &self.0 else { return el };
        for decl in &inner.base {
            el.props.put(decl.id, decl.value.slot(), true);
        }
        inner.finish(el)
    }
}

impl Inner {
    /// 合进 `other`，见 [`Style::extend`]。
    ///
    /// `cond` 不是 0 时是 `style_when`：`other` 只在这个条件成立时算数。它平时的值成了带着条件的一层
    /// （排在所有状态的层后面，仍然盖过平时的值），各层也带上条件；让给它的值不去掉，改成条件不成立时才生效。
    /// 所以条件成立时和 `extend` 的结果一样，不成立时和没合进来一样
    fn merge(&mut self, other: &Inner, cond: Conds) {
        for decl in &other.base {
            // 这里悬停、按下时换底色，后面只换了平时的底色：配着旧底色的反馈让掉，换成按新底色算出来的（后面自己写了的再盖过它）
            let derived = if decl.id == PropId::BACKGROUND { self.feedback_gates(decl.id) } else { InlineVec::new() };
            self.yield_layers(decl.id, 0, cond);
            for gate in derived {
                if let Some(value) = derived_background(&decl.value, if gate.mask == PRESSED { PRESSED_SHIFT } else { HOVER_SHIFT }) {
                    self.merge_layer(Gate { when: gate.when | cond, ..gate }, &[Decl { id: decl.id, value }], &[]);
                }
            }
        }
        for layer in &other.layers {
            for decl in &layer.decls {
                self.yield_layers(decl.id, layer.gate.mask, cond);
            }
        }
        if cond == 0 {
            for decl in &other.base {
                put(&mut self.base, decl.clone());
            }
        } else {
            self.merge_layer(Gate { when: cond, ..Gate::of(0) }, &other.base, &[]);
        }
        for layer in &other.layers {
            self.merge_layer(Gate { when: layer.gate.when | cond, ..layer.gate }, &layer.decls, &layer.animations);
        }
        for &(property, curve) in &other.animations {
            put_animation(&mut self.animations, property, curve);
        }
        debug_assert!(cond == 0 || other.extras.is_empty(), "`style_when` 的样式对象里不能放 `.chain(..)`");
        if cond == 0 {
            self.extras.extend(other.extras.iter().cloned());
        }
    }

    /// 用到的状态
    fn used(&self) -> u16 {
        self.layers.iter().fold(0, |m, l| m | l.gate.mask)
    }

    /// 平时的样子上只有悬停、按下（可以带焦点）的层里设了 `id` 的：按它们的悬停、按下各补一层算出来的底色，
    /// 补的层带着原来那层的条件
    fn feedback_gates(&self, id: PropId) -> InlineVec<Gate, 2> {
        let mut gates = InlineVec::new();
        for l in self.layers.iter().filter(|l| l.gate.mask & !FEEDBACK == 0 && l.decls.iter().any(|d| d.id == id)) {
            for mask in [HOVERED, PRESSED].into_iter().filter(|m| l.gate.mask & m != 0) {
                let gate = Gate { mask, ..l.gate };
                if !gates.contains(&gate) {
                    gates.push(gate);
                }
            }
        }
        gates
    }

    /// 后面的样式对象在 `mask` 这个状态下设了 `id`：这里这个状态、和它再加上悬停、焦点、按下的组合下的 `id` 去掉
    /// （空了的层也去掉）。多出勾选、选中、展开、禁用的组合是别的样子，留着。
    /// `cond` 不是 0 时（`style_when`）不去掉，挪到"这个条件不成立时"的层里
    fn yield_layers(&mut self, id: PropId, mask: u16, cond: Conds) {
        let mut moved: InlineVec<(Gate, Decl), 2> = InlineVec::new();
        for layer in &mut self.layers {
            if replaced_by(layer.gate.mask, mask)
                && let Some(i) = layer.decls.iter().position(|d| d.id == id)
            {
                let decl = layer.decls.remove(i);
                let gate = Gate { unless: layer.gate.unless | cond, ..layer.gate };
                // 这个条件下补出来的（按新底色算的悬停）被同一个样式对象自己写的盖过：直接去掉
                if cond != 0 && !gate.dead() {
                    moved.push((gate, decl));
                }
            }
        }
        self.layers.retain(|l| !l.decls.is_empty() || !l.animations.is_empty());
        for (gate, decl) in moved {
            self.merge_layer(gate, &[decl], &[]);
        }
    }

    fn merge_layer(&mut self, gate: Gate, decls: &[Decl], animations: &[(Property, Curve)]) {
        // 空的层（只用来嵌套的外层）不记：不然元素会白记一个用不到的状态
        if decls.is_empty() && animations.is_empty() {
            return;
        }
        let index = match self.layers.iter().position(|l| l.gate == gate) {
            Some(i) => i,
            None => {
                // 按状态的掩码从大到小排。掩码一样、条件不同的几层，同一个属性至多一层生效（后合进来的让前面的带上
                // "条件不成立时"），谁排前面都一样
                let i = self.layers.iter().position(|l| l.gate.mask <= gate.mask).unwrap_or(self.layers.len());
                self.layers.insert(i, Layer { gate, decls: Vec::new(), animations: Vec::new() });
                i
            }
        };
        let layer = &mut self.layers[index];
        for decl in decls {
            put(&mut layer.decls, decl.clone());
        }
        for &(property, curve) in animations {
            put_animation(&mut layer.animations, property, curve);
        }
    }

    /// 过渡和 `.chain(..)`
    fn finish(&self, mut el: Element) -> Element {
        for &(property, curve) in &self.animations {
            el = el.transition(property, curve);
        }
        for f in &self.extras {
            el = f(el);
        }
        el
    }

    /// 有状态的样式：只看可能成立的状态（不会出现的状态不建绑定），有状态的属性各一个绑定，其余照常设。
    /// 返回建了绑定的属性
    fn apply_layers(&self, mut el: Element, states: &States, applied: &mut Vec<Applied>, replaced: &[Decl]) -> Element {
        let live = states.live();
        let layers = || self.layers.iter().filter(move |l| l.gate.mask & !live == 0);
        let mut keyed = PropSet::EMPTY;
        for layer in layers() {
            for decl in &layer.decls {
                keyed.insert(decl.id);
            }
        }
        for decl in &self.base {
            if !keyed.contains(decl.id) {
                el.props.put(decl.id, decl.value.slot(), true);
            }
        }
        if !keyed.is_empty() {
            // 按属性在平时的值里出现的顺序，再是只在状态里出现的
            let mut keys: Vec<PropId> = self.base.iter().map(|d| d.id).filter(|k| keyed.contains(*k)).collect();
            for layer in layers() {
                for decl in &layer.decls {
                    if !keys.contains(&decl.id) {
                        keys.push(decl.id);
                    }
                }
            }
            let mut picked: Vec<(Gate, &Decl)> = Vec::new();
            for key in keys {
                picked.clear();
                picked.extend(layers().filter_map(|l| l.decls.iter().find(|d| d.id == key).map(|d| (l.gate, d))));
                let base = self.base.iter().find(|d| d.id == key);
                // 只有无条件声明才替换行内基值。条件和状态层沿用它时，挂载阶段
                // 必须保留整个绑定，避免样式表重算时丢掉原来的行内值。
                let inline = el.props.get(key).is_some_and(|e| !e.span) && !replaced.iter().any(|d| d.id == key);
                let (base, id) = combine(key, base, &picked, &mut el, states, inline);
                if let Some(id) = id {
                    let layers = picked.iter().map(|(g, d)| (*g, (*d).clone())).collect();
                    applied.push(Applied { key, base, layers, id });
                }
            }
        }
        for layer in layers() {
            for &(property, curve) in &layer.animations {
                el = el.transition(property, curve);
            }
        }
        self.finish(el)
    }
}

impl StyleMemo {
    /// 后面又用了一个样式对象：上次建的绑定还在元素上、这次又设了的属性，取出上次的值（平时的和各层的），
    /// 按状态合进这次的样式对象；被链式方法换掉了的不再记；这次没碰的留着。返回取出的、记下的状态、留着的
    fn split(self, el: &Element, style: &Style) -> (Inner, States, Vec<Applied>) {
        let mut prev = Inner::default();
        let mut kept = Vec::new();
        for a in self.applied {
            if !holds(el, a.key, a.id) {
                continue;
            }
            if style.touches(a.key) {
                put(&mut prev.base, a.base);
                for (gate, decl) in a.layers {
                    prev.merge_layer(gate, &[decl], &[]);
                }
            } else {
                kept.push(a);
            }
        }
        (prev, self.states, kept)
    }
}

impl Add<&Style> for Style {
    type Output = Style;

    /// 同 [`Style::extend`]
    fn add(self, other: &Style) -> Style {
        self.extend(other)
    }
}

impl Add<Style> for Style {
    type Output = Style;

    /// 同 [`Style::extend`]
    fn add(self, other: Style) -> Style {
        self.extend(&other)
    }
}

// ---- 简写 ----
// 属性本身的方法（`background`、`padding`……）由属性表（`tree/property_table.rs`）生成，和元素上的同名方法设的是同一个属性

impl Style {
    /// 宽和高
    pub fn size<W: Into<Length> + 'static, H: Into<Length> + 'static>(self, width: impl IntoProp<W>, height: impl IntoProp<H>) -> Self {
        self.width(width).height(height)
    }

    crate::layout::layout_methods!(put_slot);

    /// 缩放和旋转的中心，同 [`Element::transform_origin`]。
    pub fn transform_origin(self, x: impl IntoProp<f32>, y: impl IntoProp<f32>) -> Self {
        self.transform_origin_x(x).transform_origin_y(y)
    }

    /// 兄弟元素之间的叠放次序，同 [`Element::stack_order`]。
    pub fn stack_order(self, order: impl crate::IntoStackOrder) -> Self {
        self.set(crate::property::STACK_ORDER, order.into_stack_order())
    }

    /// 同时指定着色器和参数，同 [`Element::shader`]。
    pub fn shader(self, shader: &crate::Shader, params: impl IntoProp<[f32; 4]>) -> Self {
        self.set(crate::property::SHADER, shader.clone()).shader_params(params)
    }

    /// 图片在内容区中的对齐位置，同 [`Element::image_position`]。
    pub fn image_position(self, x: impl IntoProp<f32>, y: impl IntoProp<f32>) -> Self {
        self.image_position_x(x).image_position_y(y)
    }

    /// 路径描边的起止比例，同 [`Element::stroke_range`]。
    pub fn stroke_range(self, start: impl IntoProp<f32>, end: impl IntoProp<f32>) -> Self {
        self.stroke_start(start).stroke_end(end)
    }

    /// 分别设置四个角的圆角半径（顺序：左上、右上、右下、左下），同 [`Element::radii`]
    pub fn radii(
        self,
        top_left: impl IntoProp<f32>,
        top_right: impl IntoProp<f32>,
        bottom_right: impl IntoProp<f32>,
        bottom_left: impl IntoProp<f32>,
    ) -> Self {
        self.radius_top_left(top_left)
            .radius_top_right(top_right)
            .radius_bottom_right(bottom_right)
            .radius_bottom_left(bottom_left)
    }

    /// 边框：宽度和颜色（纯色或渐变）
    pub fn border<T: Into<Fill> + 'static>(self, width: impl IntoProp<f32>, color: impl IntoProp<T>) -> Self {
        self.border_width(width).border_color(color)
    }

    /// 平移，逻辑像素
    pub fn translation(self, x: impl IntoProp<f32>, y: impl IntoProp<f32>) -> Self {
        self.translation_x(x).translation_y(y)
    }

    // ---- 过渡 ----

    /// 属性变化时按曲线过渡，同 [`Element::transition`]：状态之间切换时按它变过去。写在状态里的只在这个状态会出现的元素上声明
    ///
    /// ```
    /// # use aureole::prelude::*;
    /// let soft = Style::new()
    ///     .background(Color::WHITE)
    ///     .transition(Property::Background, Tween::new(ms(120)).ease_out())
    ///     .hovered(|s| s.background(Color::hex(0xf0f2f5)));
    /// ```
    pub fn transition(mut self, property: Property, curve: impl Into<Curve>) -> Self {
        let curve = curve.into();
        let animations = &mut self.inner().animations;
        for &id in property.id().targets() {
            put_animation(animations, Property::from_id(id).expect("过渡目标可动画"), curve);
        }
        self
    }
}

// ---- 用到元素上 ----

/// 元素自己记的状态：一个信号存着悬停、焦点、按下、禁用，`tracked` 是已经装了处理器的
#[derive(Clone, Copy)]
pub(crate) struct OwnStates {
    pub bits: Signal<u16>,
    pub tracked: u16,
}

impl Element {
    /// 用样式对象：按顺序设上它里面的属性，有状态的属性各建一个绑定。状态（悬停、焦点、按下、禁用）由元素自己记：
    /// 只在样式对象用到时才记，和自己加的 `on_hover`、`on_press` 同时生效。
    ///
    /// 和其他链式方法一样**后调用的算数**，一种属性一种属性地看：
    /// - 链式方法（`.background(..)`）设的值在所有状态下都是它：换掉前面样式对象给这个属性的平时的值和各状态下的值；
    /// - 样式对象设的值按状态合（同 [`Style::extend`]）：它给了某个状态下的值（平时也算；链式方法设的也算平时的值），
    ///   就换掉前面在这个状态、以及这个状态再加上悬停、焦点、按下时的值；前面在勾选、选中、展开、禁用这些别的样子下的值留着。
    ///   所以 `.style(&a).style(&b)` 和 `.style(&(a + &b))` 一样；
    /// - 基础控件默认的样子也是这样先用上的样式对象，后面的样式对象、链式方法照这两条盖过它。
    ///
    /// 状态同时成立时谁优先见 [`State`]。
    ///
    /// ```
    /// # use aureole::prelude::*;
    /// let card = Style::new()
    ///     .padding(16)
    ///     .radius(8)
    ///     .background(Color::WHITE)
    ///     .border(1, Color::hex(0xd9dde3))
    ///     .hovered(|s| s.border_color(Color::hex(0x98a1ac)));
    /// column().style(&card).child(text("卡片")).on_click(|| println!("点了"));
    /// column().style(&card).background(Color::hex(0xf6f7f9));   // 这一张换个底色，悬停照样变描边
    /// ```
    /// 可以直接绑定样式信号或闭包。切换样式时保留节点，移除的属性回到下一层。
    pub fn style(mut self, style: impl IntoProp<Style>) -> Self {
        match style.into_prop() {
            Prop::Static(style) => self.style_with(&style, &States::new()),
            Prop::Dynamic(read) => {
                let sheet = self.sheet.get_or_insert_with(Default::default);
                let index = self.applied_styles.len() + sheet.bound_styles.len();
                sheet.bound_styles.push((index, read));
                self
            }
        }
    }

    /// 按给出的状态用样式对象：自己的元素有"选中""勾选""展开"时交给它（见 [`States`]）。
    /// `states` 里没给的悬停、焦点、按下、禁用由元素自己记；先后规则同 [`Element::style`]
    pub fn style_with(self, style: &Style, states: &States) -> Self {
        self.apply_style(style, states, None)
    }

    /// 条件成立时才用这个样式对象：`condition` 是 `true` / `false`、信号、派生值、闭包。
    ///
    /// - 条件不成立时就像没有它：属性是前面的样式对象、链式方法给的值。
    /// - 条件成立时就在它所在的位置上用，规则和 [`Element::style`] 完全一样：后调用的算数，按属性、按状态合；
    ///   它里面的状态（`.hovered(..)` 这些）照常生效，后面的样式对象、链式方法照样盖过它。
    /// - 条件一变只换属性的值，元素不重建：声明了过渡的属性照常按过渡变过去。
    /// - 每次 `style_when` 一个读条件的派生值，它设的属性各是一个按状态和条件选值的绑定（和有状态的属性一样）；
    ///   不用它的元素没有任何额外开销。
    /// - 里面不能放 `.chain(..)`（不是属性，开关不了；调试构建里断言）。它的过渡（`.transition(..)`）直接声明在元素上。
    ///
    /// ```
    /// # use aureole::prelude::*;
    /// #[derive(Clone, Copy, PartialEq)]
    /// enum Page { List, Tree }
    /// let current = signal(Page::List);
    /// let tab = Style::new().padding_x(12).height(28).radius(6).hovered(|s| s.background(Color::hex(0xf0f2f5)));
    /// let tab_active = Style::new().background(Color::hex(0xe7effd)).color(Color::hex(0x2563eb));
    /// row().style(&tab).style_when(move || current.get() == Page::Tree, &tab_active).child(text("树"));
    /// ```
    pub fn style_when(self, condition: impl IntoProp<bool>, style: &Style) -> Self {
        if style.0.is_none() {
            return self;
        }
        match condition.into_prop() {
            Prop::Static(true) => self.style(style),
            Prop::Static(false) => self,
            Prop::Dynamic(f) => self.apply_style(style, &States::new(), Some(reactive::memo(f))),
        }
    }

    /// 用样式对象；`on` 是 `style_when` 的条件
    fn apply_style(mut self, style: &Style, states: &States, on: Option<Memo<bool>>) -> Self {
        let Some(other) = &style.0 else { return self };
        let external_states = states;
        // 自动标注主题部位名（如 `"slider.thumb"` -> `::thumb`；`"slider"` -> 种类 `"slider"`）
        if let Some(full) = other.part_name {
            if let Some((_, tail)) = full.rsplit_once('.') {
                if self.part.is_none() {
                    self.part = Some(std::borrow::Cow::Borrowed(tail));
                }
            } else if self.tag.is_none() || matches!(self.tag, Some("row" | "column" | "rect")) {
                self.tag = Some(full);
            }
        }
        // 开发工具：记下按什么顺序用了哪些样式对象
        #[cfg(feature = "inspect")]
        self.styles.push(style.clone());
        let memo = self.input.as_mut().and_then(|i| i.memo.take());
        if memo.is_none() && on.is_none() && !style.has_layers() {
            if !other.base.is_empty() || !other.animations.is_empty() {
                self.applied_styles.push((style.clone(), states.clone(), None));
            }
            return style.apply_plain(self);
        }
        let (prev, states, mut applied) = match memo {
            Some(memo) => {
                let (prev, recorded, kept) = memo.split(&self, style);
                (prev, recorded.overlay(states), kept)
            }
            None => (Inner::default(), states.clone(), Vec::new()),
        };
        let (states, cond) = match on {
            Some(on) => states.with_condition(on),
            None => (states, 0),
        };
        let inner = if cond == 0 && prev.base.is_empty() {
            other.clone()
        } else {
            let mut prev = prev;
            prev.merge(other, cond);
            Rc::new(prev)
        };
        let own = inner.used() & TRACKABLE & !states.provided();
        let (mut el, states) = if own != 0 {
            let (el, bits) = self.track_states(own);
            (el, states.with_bits(bits, own))
        } else {
            (self, states)
        };
        if !other.base.is_empty() || !other.layers.is_empty() || !other.animations.is_empty() {
            el.applied_styles.push((style.clone(), external_states.clone(), on));
        }
        let replaced = if cond == 0 { other.base.as_slice() } else { &[] };
        let mut el = inner.apply_layers(el, &states, &mut applied, replaced);
        // 记下用的状态（控件给的勾选、选中这些）：构建出来的元素上后面再用样式对象时照样有
        el.interaction().memo = Some(Box::new(StyleMemo { applied, states }));
        el
    }

    /// 让元素记下这些状态（悬停、焦点、按下；禁用在挂载时从元素的 `.disabled(..)` 来），返回存状态的信号
    pub(crate) fn track_states(self, mask: u16) -> (Element, Signal<u16>) {
        let bits = self.input.as_ref().and_then(|i| i.states).map_or_else(|| signal(0u16), |own| own.bits);
        (self.track_into(bits, mask), bits)
    }

    /// 让元素把这些状态记进 `bits`（控件建好的信号）。元素已经在记的不再装处理器
    pub(crate) fn track_into(mut self, bits: Signal<u16>, mask: u16) -> Element {
        let tracked = match self.input.as_ref().and_then(|i| i.states) {
            Some(own) if own.bits == bits => own.tracked,
            _ => 0,
        };
        let new = mask & !tracked;
        self.interaction().states = Some(OwnStates { bits, tracked: tracked | mask });
        // 只写不读：元素卸载、作用域释放之后才到的处理器（浮层关上时失去焦点）写一个已释放的信号什么都不做
        let set = move |bit: u16, on: bool| bits.update(|b| if on { *b |= bit } else { *b &= !bit });
        if new & HOVERED != 0 {
            self = self.on_hover(move |inside| set(HOVERED, inside));
        }
        if new & PRESSED != 0 {
            self = self.on_press(move |down| set(PRESSED, down));
        }
        if new & FOCUSED != 0 {
            // 输入框有焦点就显示焦点（插入点在里面），别的元素只在用键盘得到焦点时
            if self.kind::<crate::editor::EditorBlock>().is_some() {
                self = self.on_focus(move |focused| set(FOCUSED, focused));
            } else {
                self = self.on_keyboard_focus(move |focused| set(FOCUSED, focused));
            }
        }
        self
    }

    /// 不用真的把指针移上去、按下去，就让元素显示某个状态时的样子：设计工具用它看悬停、按下、焦点、禁用各是什么样。
    /// 只换样子（样式对象、样式表里这个状态的值），点得到、收得到按键这些照旧；返回 `None` 时回到真实的状态。
    /// 勾选、选中、展开由数据决定，在这里给了也没有作用，改数据就行。
    ///
    /// ```
    /// # use aureole::prelude::*;
    /// let look = signal(Some(State::Hovered));
    /// let style = Style::new().background(Color::WHITE).hovered(|s| s.background(Color::BLACK));
    /// let card = rect().size(80, 40).style(&style).show_state(move || look.get());
    /// # let _ = card;
    /// ```
    pub fn show_state(mut self, state: impl Fn() -> Option<State> + 'static) -> Self {
        self.interaction().shown_state = Some(Box::new(state));
        self
    }
}

/// 挂载时：元素禁用写进它记状态的信号（在属性绑定之前，绑定第一次读到的就是对的）
pub(crate) fn wire_disabled(states: OwnStates, props: &mut Props) {
    let bits = states.bits;
    let write = move |on: bool| {
        let current = bits.get_untracked();
        let next = if on { current | DISABLED } else { current & !DISABLED };
        if next != current {
            bits.set(next);
        }
    };
    let Some(entry) = props.take(PropId::DISABLED) else { return };
    let slot = match entry.slot {
        Slot::Static(stored) => {
            if let Some(d) = bool::peek(&stored) {
                write(d);
            }
            Slot::Static(stored)
        }
        Slot::Bound(f) => wire(Rc::from(f), write),
        Slot::Shared(f) => wire(f, write),
    };
    props.put(PropId::DISABLED, slot, entry.span);
}

/// 禁用是绑定：一个副作用写状态，元素上的属性共用同一个闭包
fn wire(f: Rc<dyn Eval>, write: impl Fn(bool) + 'static) -> Slot {
    let g = f.clone();
    reactive::Effect::new(move || {
        if let Some(d) = eval::<bool>(&*g) {
            write(d);
        }
    });
    Slot::Shared(f)
}

impl IntoProp<Style> for &Style {
    fn into_prop(self) -> Prop<Style> { Prop::Static(self.clone()) }
}
