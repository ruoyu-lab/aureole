//! 开发工具读、改元素树的口子。只在 `inspect` 特性下编译，发布的应用里没有这些代码。
//!
//! - 挂载时记下每个元素是哪一类（适用哪些属性）、在源码哪一行建的、样式对象的状态存在哪（[`Inspector::note_mount`]）；
//!   动态的子元素（`each`、`child_when`、`child_keyed`）记下是哪一种、写在哪一行。
//! - 事件分发时记下路径、阶段、执行了的每个处理器和它登记的那一行、谁停止了传播（`trace.rs`）。
//! - 属性动画开始时记下起点、终点、曲线和开始的时刻，放完的留一些（`motion.rs`）。
//! - 每帧分段的耗时、为什么布局、布局量了几个元素（`frames.rs`）。
//! - 工具指认元素时画的框和小标签画在显示列表的最后，点选时的命中只看看得见的（`highlight.rs`）。
//! - 现场改属性用覆盖层（`tree/sources.rs`）：信号变了也不会盖回去，还原时回到绑定此刻的值。
//!
//! 元素按 [`TreeInspector`] 给的编号认：节点卸载以后这个编号就失效了，不会认错。

mod changes;
mod frames;
mod highlight;
mod motion;
mod repaints;
mod trace;
mod transitions;

use std::collections::HashMap;
use std::panic::Location;

use animation::Curve;
use reactive::Effect;
use arena::Table;

pub use frames::{FramePhases, LayoutCause, LayoutReason};
pub use repaints::{PaintCause, PaintReason};
pub use changes::{CauseStep, CauseWrite, ChangeCause, InspectedChange};
pub use highlight::{HighlightBox, HighlightStyle, HighlightTag, Highlights, LayoutPart, Sides};
pub(crate) use frames::FrameTimes;
pub(in crate::tree) use frames::{Causes, Why};
pub(in crate::tree) use motion::sample_now;
pub use motion::{AnimationCurve, InspectedAnimation};
pub use transitions::{InspectedStyleTransition, InspectedTransition};
pub use trace::{EventCategory, TraceStop, TracedEvent, TracedHandler, TracedNode, TracedStep};
pub(in crate::tree) use trace::Trace;

use super::{ChildSlot, NodeId, Tree, TreeRef};
use crate::geometry::Rect;
use crate::handlers::EventType;
use crate::host::WindowTree;
use crate::property::registry::{AnyValue, KindMask, PropId, PropType, ValueSource};
use crate::style::{OwnStates, State, Style};

/// 能强制的状态和它们的名字（样式对象读的、元素自己记的那几种）
const STATES: [(State, &str); 4] = [(State::Hovered, "hovered"), (State::Pressed, "pressed"), (State::Focused, "focused"), (State::Disabled, "disabled")];

/// 源码里的一个位置
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceLine {
    /// 文件（编译时的路径：工作区里的是相对路径，依赖里的是绝对路径）
    pub file: &'static str,
    /// 行
    pub line: u32,
    /// 列
    pub column: u32,
}

impl SourceLine {
    fn of(location: &'static Location<'static>) -> Self {
        Self { file: location.file(), line: location.line(), column: location.column() }
    }
}

/// 路径在框架自己的 crate 里：发布到 crates.io 的是 `aureole-*/src`，工作区里是 `crates/<名字>/src`
pub fn is_framework_source(file: &str) -> bool {
    const CRATES: [&str; 13] = ["aureole", "core", "reactive", "runtime", "render", "platform", "controls", "testing", "devtools", "animation", "scene", "webview", "bundle"];
    let file = file.replace('\\', "/");
    if file.contains("/aureole-") || file.starts_with("aureole-") {
        return true;
    }
    CRATES.iter().any(|name| file.starts_with(&format!("crates/{name}/src/")) || file.contains(&format!("/crates/{name}/src/")))
}

/// 元素上一些一眼要看到的状态
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NodeFlags {
    /// 有焦点
    pub focused: bool,
    /// 指针在上面
    pub hovered: bool,
    /// 正在动画
    pub animating: bool,
    /// 有处理器
    pub listening: bool,
    /// 有开发工具改过的属性
    pub edited: bool,
    /// 正在退场
    pub exiting: bool,
    /// 是合成层
    pub composited: bool,
    /// 裁掉超出的部分
    pub clipped: bool,
    /// 禁用（自己或祖先）
    pub disabled: bool,
}

/// 动态的一组子元素：元素树里显示成一行 `each · 12 行`，子元素在它下面
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupInfo {
    /// 哪一种：`each`、`child_when`、`child_keyed`
    pub kind: &'static str,
    /// 现在有几个
    pub count: usize,
}

/// 元素树里的一行
#[derive(Clone, Debug, PartialEq)]
pub struct InspectedNode {
    /// 编号；动态的一组那一行是 0（不是元素，不能选中）
    pub id: u64,
    /// 深度，根元素是 0
    pub depth: usize,
    /// 种类名
    pub kind: &'static str,
    /// 起的名字
    pub name: Option<String>,
    /// 简短的说明：文字的内容、图片的来源
    pub summary: Option<String>,
    /// 无障碍的角色（`Button`、`CheckBox`……）：基础控件都有，看得出它是什么控件
    pub role: Option<String>,
    /// 子元素个数
    pub child_count: usize,
    /// 建它的源码位置（动态的一组是写 `each` 的那一行）
    pub location: Option<SourceLine>,
    /// 动态的一组那一行才有
    pub group: Option<GroupInfo>,
    /// 状态
    pub flags: NodeFlags,
    /// 是合成层时：为什么成层（`声明了 rotation 动画`、`半透明`……）
    pub layer: Option<String>,
    /// 最近一秒里它引起了几次整份重建、被补了几次（记着重画的原因时才有）
    pub repaints: [u16; 2],
}

/// 一个属性此刻的样子
#[derive(Clone, Debug, PartialEq)]
pub struct InspectedProp {
    /// 属性名（也是链式方法的名字）
    pub name: &'static str,
    /// 值写成文字（[`crate::property::PropMetadata::parse`] 读得回来的写法）
    pub value: String,
    /// 值的类型（写在属性表里的样子）
    pub value_type: &'static str,
    /// 值从哪来
    pub source: ValueSource,
    /// 有对应的链式方法（复制成代码时只写这些）
    pub has_method: bool,
    /// 能现场改（遮罩、布局位置不能）
    pub editable: bool,
    /// 能写的全部值（对齐、方向、开关这些只有几个固定写法的）；别的是空的
    pub choices: &'static [&'static str],
    /// 继承来的：从哪个祖先（编号）
    pub inherited_from: Option<u64>,
    /// 能继承的属性：最近的设了它的祖先（编号）和那里的值。元素自己设了、盖掉了它时也有（开发工具划掉显示）
    pub inherited: Option<(u64, String)>,
    /// 元素在代码里设了它（链式方法、绑定；样式对象的不算）
    pub in_code: bool,
    /// 开发工具删掉了它：删掉前元素上的值
    pub removed: Option<String>,
}

/// 开发工具给元素在某个状态下设的值（样式对象在这个状态下写没写这个属性都算）
#[derive(Clone, Debug, PartialEq)]
pub struct InspectedStateEdit {
    /// 属性名
    pub name: &'static str,
    /// 状态（`hovered`、`checked+hovered`）
    pub state: String,
    /// 值写成文字
    pub value: String,
}

/// 元素用了的一个样式对象
#[derive(Clone, Debug, PartialEq)]
pub struct InspectedStyle {
    /// 建它的那一行（`Style::new()`）；不知道时是 `None`
    pub location: Option<SourceLine>,
    /// 它设的值：平时的在前，各状态的在后
    pub declarations: Vec<InspectedDeclaration>,
    /// 它写的过渡
    pub transitions: Vec<InspectedStyleTransition>,
}

/// 样式对象里的一个值
#[derive(Clone, Debug, PartialEq)]
pub struct InspectedDeclaration {
    /// 属性名
    pub name: &'static str,
    /// 在什么状态下（`hovered`、`checked+hovered`）；平时的是空的
    pub state: String,
    /// 值写成文字；跟着信号的是 `None`
    pub value: Option<String>,
    /// 被后面的样式对象、链式方法、开发工具改的值盖掉了
    pub overridden: bool,
    /// 开发工具在这个元素上把它改成的值（只改这个元素、这个状态下的）
    pub edited: Option<String>,
}

/// 一个能强制的状态
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectedState {
    /// `hovered`、`pressed`、`focused`、`disabled`
    pub name: &'static str,
    /// 此刻是不是
    pub active: bool,
    /// 样式对象用到了它：强制才有效果
    pub tracked: bool,
    /// 正在强制
    pub forced: bool,
}

/// 元素上登记的一个处理器
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectedHandler {
    /// 事件的名字（`click`、`key_down`……）
    pub event: &'static str,
    /// 捕获阶段的
    pub capture: bool,
    /// 框架内置的（控件自己的行为）
    pub builtin: bool,
    /// 登记它的那一行
    pub location: SourceLine,
}

/// 布局页的局部几何。只采集指定范围的直接子节点，不读取文本、输入值或控件绑定。
#[derive(Clone, Debug, PartialEq)]
pub struct InspectedLayout {
    /// 最近一次实际放置是否使用了简化规则。
    pub simplified: bool,
    /// 未叠加变换和滚动的布局宽高。
    pub size: [f32; 2],
    /// 窗口逻辑尺寸。
    pub viewport: [f32; 2],
    /// 窗口像素倍率。
    pub scale: f32,
    /// 当前排布模式。
    pub mode: &'static str,
    /// 本节点声明的查询容器。
    pub container: Option<String>,
    /// 最近的查询容器祖先及其尺寸。
    pub ancestor: Option<(u64, String, [f32; 2])>,
    /// 父节点下的子项总数、此次采样起点。
    pub total: usize,
    /// 此次采样的起点。
    pub start: usize,
    /// 子项编号及相对于本节点的 x、y、宽、高。
    pub children: Vec<(u64, [f32; 4])>,
}

/// 一个元素此刻的详细信息
#[derive(Clone, Debug, PartialEq)]
pub struct InspectedElement {
    /// 当前节点及选择器匹配的声明式源码候选。
    pub sources: Vec<crate::StyleOrigin>,
    /// 编号
    pub id: u64,
    /// 种类名
    pub kind: &'static str,
    /// 起的名字
    pub name: Option<String>,
    /// 简短的说明
    pub summary: Option<String>,
    /// 无障碍的角色
    pub role: Option<String>,
    /// 建它的源码位置
    pub location: Option<SourceLine>,
    /// 从根到它的父元素：编号和显示的名字
    pub path: Vec<(u64, String)>,
    /// 窗口里的位置和大小（逻辑像素）
    pub bounds: Rect,
    /// 外边距：上、右、下、左
    pub margin: [f32; 4],
    /// 边框：上、右、下、左
    pub border: [f32; 4],
    /// 内边距：上、右、下、左
    pub padding: [f32; 4],
    /// 状态
    pub flags: NodeFlags,
    /// 能强制的状态
    pub states: Vec<InspectedState>,
    /// 适用于这个元素的属性，按属性表的顺序
    pub props: Vec<InspectedProp>,
    /// 登记了的处理器
    pub handlers: Vec<InspectedHandler>,
    /// 这个元素上的属性动画
    pub animations: Vec<InspectedAnimation>,
    /// 按顺序用了的样式对象
    pub styles: Vec<InspectedStyle>,
    /// 声明的过渡（此刻用的曲线，从哪来的）
    pub transitions: Vec<InspectedTransition>,
    /// 开发工具给元素在各状态下设的值，全部的：样式对象在这个状态下也写了的，同时也在 [`InspectedDeclaration::edited`]
    pub state_edits: Vec<InspectedStateEdit>,
}

/// 挂载时记下的
#[derive(Clone, Copy)]
struct Record {
    mask: KindMask,
    location: &'static Location<'static>,
    states: Option<OwnStates>,
    /// 强制着的状态位和保持它们的副作用
    forced: u16,
}

/// 动态的一组子元素是哪一种、写在哪一行
#[derive(Clone, Copy)]
struct Group {
    kind: &'static str,
    location: &'static Location<'static>,
}

/// 元素树上开发工具用的状态
#[derive(Default)]
pub(super) struct Inspector {
    records: Table<NodeId, Record>,
    groups: HashMap<(NodeId, usize), Group>,
    highlight: highlight::Painter,
    /// 每个元素按顺序用了的样式对象
    styles: Table<NodeId, Vec<Style>>,
    /// 强制状态的副作用：信号被交互改掉时再把强制的位写回去
    keepers: HashMap<NodeId, Effect>,
    /// 有按状态改的值、强制过状态的元素：状态一变按此刻的状态重新选值的副作用
    watchers: HashMap<NodeId, Effect>,
    pub(super) trace: trace::Log,
    /// 开发工具改过的过渡
    transitions: transitions::Edits,
    pub(super) motion: motion::Log,
    pub(super) frames: frames::Log,
    /// 最近重画过的元素（元素树里标热点）
    heat: repaints::Heat,
    /// 工具要元素树里的热点
    heat_on: bool,
    /// 这一帧引起布局的元素（重画的原因是重新布局时，闪的是它们）
    layout_nodes: Vec<NodeId>,
    /// 属性为什么变了
    pub(in crate::tree) changes: changes::Log,
}

impl Inspector {
    /// 挂载一个元素：记下它是哪一类、在哪一行建的、状态存在哪
    pub(super) fn note_mount(&mut self, id: NodeId, mask: KindMask, location: &'static Location<'static>, states: Option<OwnStates>, styles: Vec<Style>) {
        self.records.insert(id, Record { mask, location, states, forced: 0 });
        if !styles.is_empty() {
            self.styles.insert(id, styles);
        }
    }

    /// 卸载了的节点：动态的一组、强制状态的副作用一起去掉（编号已经失效，元素树的快照里不会再出现）
    pub(super) fn forget(&mut self, alive: impl Fn(NodeId) -> bool) {
        self.groups.retain(|(id, _), _| alive(*id));
        let gone: Vec<NodeId> = self.keepers.keys().chain(self.watchers.keys()).copied().filter(|&id| !alive(id)).collect();
        for id in gone {
            for effect in [self.keepers.remove(&id), self.watchers.remove(&id)].into_iter().flatten() {
                effect.dispose();
            }
        }
    }
}

pub(crate) fn raw(id: NodeId) -> u64 {
    id.raw()
}

fn node_id(id: u64) -> NodeId {
    NodeId::from_raw(id)
}

/// 事件种类的名字（蛇形，和处理器的方法同名，去掉 `on_`）
pub(super) fn event_name(kind: EventType) -> &'static str {
    match kind {
        EventType::PointerDown => "pointer_down",
        EventType::PointerUp => "pointer_up",
        EventType::PointerMove => "pointer_move",
        EventType::Click => "click",
        EventType::SecondaryClick => "secondary_click",
        EventType::DoubleClick => "double_click",
        EventType::MiddleClick => "middle_click",
        EventType::KeyDown => "key_down",
        EventType::KeyUp => "key_up",
        EventType::Wheel => "wheel",
        EventType::Drag => "drag",
        EventType::Pinch => "pinch",
        EventType::Rotate => "rotate",
        EventType::FieldChange => "field_change",
        EventType::PointerCancel => "pointer_cancel",
        EventType::PointerEnter => "pointer_enter",
        EventType::PointerLeave => "pointer_leave",
        EventType::Hover => "hover",
        EventType::Press => "press",
        EventType::Focus => "focus",
        EventType::KeyboardFocus => "keyboard_focus",
        EventType::DragEnter => "drag_enter",
        EventType::DragOver => "drag_over",
        EventType::DragLeave => "drag_leave",
        EventType::Drop => "drop",
        EventType::DragOutEnd => "drag_out_end",
        EventType::FileHover => "file_hover",
        EventType::FileDrop => "file_drop",
        EventType::ExternalDragOver => "external_drag_over",
        EventType::ExternalDragLeave => "external_drag_leave",
        EventType::ExternalDrop => "external_drop",
        EventType::Submit => "submit",
        EventType::Change => "change",
        EventType::Commit => "commit",
        EventType::TextInsert => "text_insert",
        EventType::LinkClick => "link_click",
        EventType::ValueRequest => "value_request",
        EventType::Scroll => "scroll",
    }
}

impl Tree {
    /// 元素此刻的状态位（悬停、按下……；强制的也在里面）；没记状态时是 0
    fn state_bits(&self, id: NodeId) -> u16 {
        self.inspector.records.get(id).and_then(|r| r.states).map_or(0, |s| reactive::untracked(|| s.bits.try_get().unwrap_or(0)))
    }

    /// 样式对象按状态选出的值写进节点之前（`hold_back`）：此刻落在改过的那一层时换成改过的值；记下样式对象给的值
    pub(super) fn state_edit<T: PropType>(&mut self, id: NodeId, prop: PropId, value: T) -> T {
        if !self.state_overrides.contains_key(&(id, prop)) {
            return value;
        }
        let bits = self.state_bits(id);
        let Some(edits) = self.state_overrides.get_mut(&(id, prop)) else { return value };
        let picked = edits.pick(bits).map(|(m, v)| (m, v.get::<T>().cloned()));
        edits.shown = picked.as_ref().map(|(m, _)| *m);
        edits.latest = Some(AnyValue::new(value.clone()));
        picked.and_then(|(_, v)| v).unwrap_or(value)
    }

    /// 开发工具要按状态换值、强制状态的元素：样式对象没记的悬停、按下、焦点现补上记状态的处理器（禁用读此刻的），
    /// 存状态的信号也是这时建的。只在开着开发工具时发生，处理器跟着元素卸载
    fn track_for_tools(&mut self, id: NodeId) -> Option<OwnStates> {
        use crate::handlers::Handler;
        let wanted = State::Hovered.bit() | State::Pressed.bit() | State::Focused.bit() | State::Disabled.bit();
        let record = self.inspector.records.get(id)?;
        let (bits, tracked) = match record.states {
            Some(own) if own.tracked & wanted == wanted => return Some(own),
            Some(own) => (own.bits, own.tracked),
            None => {
                let initial = self.actual_states(id, 0);
                (reactive::detached(|| reactive::signal(initial)), 0)
            }
        };
        let set = move |bit: u16, on: bool| bits.update(|b| if on { *b |= bit } else { *b &= !bit });
        let new = wanted & !tracked;
        if new & State::Hovered.bit() != 0 {
            self.nodes.add_handler(id, EventType::Hover, Handler::Flag(std::rc::Rc::new(move |inside| set(State::Hovered.bit(), inside))));
        }
        if new & State::Pressed.bit() != 0 {
            self.nodes.add_handler(id, EventType::Press, Handler::Flag(std::rc::Rc::new(move |down| set(State::Pressed.bit(), down))));
        }
        if new & State::Focused.bit() != 0 {
            // 输入框有焦点就算，别的元素只算键盘给的焦点（和样式对象一样）
            let editor = self.nodes.element_kind(id).is_some_and(|k| k.kind_mask().intersects(KindMask::EDITOR));
            let kind = if editor { EventType::Focus } else { EventType::KeyboardFocus };
            self.nodes.add_handler(id, kind, Handler::Flag(std::rc::Rc::new(move |focused| set(State::Focused.bit(), focused))));
        }
        let own = OwnStates { bits, tracked: tracked | wanted };
        self.inspector.records.get_mut(id)?.states = Some(own);
        Some(own)
    }

    /// 元素的状态变了（开发工具挂的副作用）：改过的值按此刻的状态重新选，换了层才写，照元素声明的过渡变过去。
    /// 样式对象按状态绑定的属性也在这里写一遍（它们的绑定不一定读这个状态），和绑定算出来的一样
    fn refresh_state_edits(&mut self, id: NodeId, bits: u16) {
        let props: Vec<PropId> = self.state_overrides.keys().filter(|(n, _)| *n == id).map(|(_, p)| *p).collect();
        for prop in props {
            let Some(edits) = self.state_overrides.get_mut(&(id, prop)) else { continue };
            let picked = edits.pick(bits).map(|(m, v)| (m, v.clone()));
            let shown = picked.as_ref().map(|(m, _)| *m);
            if shown == edits.shown {
                continue;
            }
            edits.shown = shown;
            // 没有对得上的状态值：回到样式对象、代码给的；元素自己没有这个属性的值时清掉（回到继承、默认的）
            let value = picked.map(|(_, v)| v).or_else(|| edits.latest.clone());
            self.put_state_value(id, prop, value, false);
        }
    }

    /// 换上状态下的值，或者回到底下的（`None`：元素自己没有这个属性的值，清掉，回到继承、默认的）。
    /// 元素上现场改着（覆盖层）时只换覆盖层底下的；`instantly` 时不做过渡
    fn put_state_value(&mut self, id: NodeId, prop: PropId, value: Option<AnyValue>, instantly: bool) {
        let meta = prop.metadata();
        if let Some(base) = self.overrides.get_mut(&(id, prop)) {
            *base = value;
            return;
        }
        let put = |t: &mut Self| match &value {
            Some(value) => {
                let _ = (meta.write)(t, id, value);
            }
            None => (meta.reset)(t, id),
        };
        if instantly { super::anim::instantly(|| put(self)) } else { put(self) }
    }

    /// 开发工具给这个属性的某个状态下的值此刻正用着
    pub(in crate::tree) fn state_value_shown(&self, id: NodeId, prop: PropId) -> bool {
        self.state_overrides.get(&(id, prop)).is_some_and(|e| e.shown.is_some())
    }

    /// 改样式对象在某个状态（掩码，平时是 0）下给的值；`None` 撤掉。此刻用的值变了时马上写（不做动画）
    fn set_state_override(&mut self, id: NodeId, prop: PropId, mask: u16, value: Option<AnyValue>) -> bool {
        let meta = prop.metadata();
        if !self.nodes.contains_key(id) || value.as_ref().is_some_and(|v| !meta.accepts(v)) {
            return false;
        }
        // 状态下的值：元素没记这个状态时现补上（样式对象没用到悬停、按下的元素也能改）
        if value.is_some() && mask != 0 {
            self.track_for_tools(id);
        }
        let bits = self.state_bits(id);
        if value.is_some() && !self.state_overrides.contains_key(&(id, prop)) {
            // 样式对象给这个属性写了值的状态：后用的样式对象优先，同一个里按优先级
            let mut layers: Vec<u16> = Vec::new();
            for style in self.inspector.styles.get(id).into_iter().flatten().rev() {
                for mask in style.state_layers(prop) {
                    if !layers.contains(&mask) {
                        layers.push(mask);
                    }
                }
            }
            // 此刻样式对象给的值：元素上覆盖着时是覆盖底下的
            let latest = match self.overrides.get(&(id, prop)) {
                Some(base) => base.clone(),
                None => (meta.read)(self, id),
            };
            self.state_overrides.insert((id, prop), super::sources::StateEdits { layers, values: Vec::new(), latest, shown: None });
        }
        let Some(edits) = self.state_overrides.get_mut(&(id, prop)) else { return false };
        let before = edits.pick(bits).map(|(m, _)| m);
        if !edits.layers.contains(&mask) {
            // 样式对象在这个状态下没写这个属性：放在同样多状态的那几层前面（多的优先）
            let at = edits.layers.iter().position(|m| m.count_ones() <= mask.count_ones()).unwrap_or(edits.layers.len());
            edits.layers.insert(at, mask);
        }
        if !edits.layers.contains(&0) {
            edits.layers.push(0);
        }
        edits.values.retain(|(m, _)| *m != mask);
        let removing = value.is_none();
        if let Some(value) = value {
            edits.values.push((mask, value));
        }
        let after = edits.pick(bits).map(|(m, v)| (m, v.clone()));
        edits.shown = after.as_ref().map(|(m, _)| *m);
        let latest = edits.latest.clone();
        if edits.values.is_empty() {
            self.state_overrides.remove(&(id, prop));
        }
        // 换上改的值；撤掉此刻用着的那一层时回到底下的（元素自己没有值的清掉）
        let write = match (&after, before) {
            (Some((m, v)), b) if !removing || b != Some(*m) => Some(Some(v.clone())),
            (None, Some(_)) => Some(latest),
            _ => None,
        };
        if let Some(value) = write {
            self.put_state_value(id, prop, value, true);
        }
        true
    }

    /// 挂载一个元素以后、绑定属性之前（`tree/mount.rs`）
    pub(super) fn note_mount(&mut self, id: NodeId, mask: KindMask, location: &'static Location<'static>, states: Option<OwnStates>, styles: Vec<Style>) {
        self.inspector.note_mount(id, mask, location, states, styles);
    }

    /// 动态的一组子元素挂好了：记下是哪一种、写在哪一行（`dynamic.rs`）
    pub(crate) fn note_group(&mut self, parent: NodeId, slot: usize, kind: &'static str, location: &'static Location<'static>) {
        self.inspector.groups.insert((parent, slot), Group { kind, location });
    }

    /// 元素树里显示的名字：起了名字用名字，没有时是种类名，文字带上内容的开头
    pub(super) fn inspect_label(&self, id: NodeId) -> String {
        if self.nodes.get(id).is_none() {
            return "（已卸载）".to_owned();
        }
        if let Some(name) = self.nodes.name(id) {
            return format!("#{name}");
        }
        let overlays: Vec<NodeId> = self.overlays.hosts().collect();
        let node = self.describe(id, 0, &Default::default(), &overlays);
        match node.summary {
            Some(summary) => format!("{} {}", node.kind, quote(&summary, 24)),
            None => node.kind.to_owned(),
        }
    }

    /// 窗口里标签上的名字：基础控件按角色叫（`button`、`checkbox`），带上它里面第一段文字；起了名字的带上名字。
    /// 和建它的那一行
    pub(super) fn inspect_tag(&self, id: NodeId) -> (String, Option<SourceLine>) {
        let location = self.inspector.records.get(id).map(|r| SourceLine::of(r.location));
        let overlays: Vec<NodeId> = self.overlays.hosts().collect();
        let node = self.describe(id, 0, &Default::default(), &overlays);
        let role = self.role_of(id);
        let kind = role.as_deref().and_then(control_name).unwrap_or(node.kind);
        let text = node.summary.or_else(|| {
            // 控件自己没有文字：用它里面第一段（按钮上的字）
            role.as_ref()?;
            let mut stack = self.nodes.get(id)?.children.clone();
            stack.reverse();
            while let Some(child) = stack.pop() {
                let described = self.describe(child, 0, &Default::default(), &overlays);
                if described.kind == "text"
                    && let Some(summary) = described.summary
                {
                    return Some(summary);
                }
                if let Some(n) = self.nodes.get(child) {
                    stack.extend(n.children.iter().rev().copied());
                }
            }
            None
        });
        let label = match (self.nodes.name(id), text) {
            (Some(name), _) => format!("{kind} #{name}"),
            (None, Some(text)) => format!("{kind} {}", quote(&text, 24)),
            (None, None) => kind.to_owned(),
        };
        (label, location)
    }

    fn role_of(&self, id: NodeId) -> Option<String> {
        self.accessibility.props.get(id).and_then(|p| p.role).map(|role| format!("{role:?}"))
    }

    fn flags_of(&self, id: NodeId) -> NodeFlags {
        let Some(node) = self.nodes.get(id) else { return NodeFlags::default() };
        NodeFlags {
            focused: self.router.focused() == Some(id),
            hovered: self.router.hovered().contains(&id),
            animating: node.animations.iter().any(|slot| slot.queued),
            listening: self.nodes.cold(id).is_some_and(|c| c.handlers.mask() != 0),
            edited: !self.overrides.is_empty() && self.overrides.keys().any(|(n, _)| *n == id),
            exiting: node.exiting,
            composited: node.layer,
            clipped: node.paint.clip,
            disabled: node.input.as_ref().is_some_and(|i| i.disabled),
        }
    }

    /// 元素树的快照：根元素，然后是开着的浮层。动态的一组子元素前面多一行
    fn inspect_nodes(&self) -> Vec<InspectedNode> {
        let groups = std::collections::HashSet::new();
        let overlays: Vec<NodeId> = self.overlays.hosts().collect();
        let heat = self.inspector.heat.counts(self.anim.host());
        let mut out = Vec::with_capacity(self.nodes.len());
        let mut stack: Vec<Row> = self.nodes.roots().iter().chain(&overlays).rev().map(|&id| Row::Node(id, 0)).collect();
        while let Some(row) = stack.pop() {
            let (id, depth) = match row {
                Row::Group(group, count, depth) => {
                    out.push(InspectedNode {
                        id: 0,
                        depth,
                        kind: group.kind,
                        name: None,
                        summary: None,
                        role: None,
                        child_count: count,
                        location: Some(SourceLine::of(group.location)),
                        group: Some(GroupInfo { kind: group.kind, count }),
                        flags: NodeFlags::default(),
                        layer: None,
                        repaints: [0; 2],
                    });
                    continue;
                }
                Row::Node(id, depth) => (id, depth),
            };
            let Some(node) = self.nodes.get(id) else { continue };
            let described = self.describe(id, depth, &groups, &overlays);
            out.push(InspectedNode {
                id: raw(id),
                depth,
                kind: described.kind,
                name: described.name,
                summary: described.summary,
                role: self.role_of(id),
                child_count: node.children.len(),
                location: self.inspector.records.get(id).map(|r| SourceLine::of(r.location)),
                group: None,
                flags: self.flags_of(id),
                layer: self.layer_reason(id),
                repaints: heat.get(&id).copied().unwrap_or_default(),
            });
            // 子元素按位置展开：动态的一组前面多一行，组里的子元素深一层
            let mut rows = Vec::new();
            let slots = self.nodes.cold(id).map_or(&[][..], |c| &c.slots[..]);
            let mut listed = 0;
            for (index, slot) in slots.iter().enumerate() {
                match slot {
                    ChildSlot::Static(child) => {
                        rows.push(Row::Node(*child, depth + 1));
                        listed += 1;
                    }
                    ChildSlot::Dynamic(children) => match self.inspector.groups.get(&(id, index)) {
                        Some(group) => {
                            rows.push(Row::Group(*group, children.len(), depth + 1));
                            rows.extend(children.iter().map(|&c| Row::Node(c, depth + 2)));
                            listed += children.len();
                        }
                        None => {
                            rows.extend(children.iter().map(|&c| Row::Node(c, depth + 1)));
                            listed += children.len();
                        }
                    },
                }
            }
            // 没按位置放的子元素（滚动视口的托架、富文本里的行内元素……）照节点树的顺序
            if listed != node.children.len() {
                rows = node.children.iter().map(|&c| Row::Node(c, depth + 1)).collect();
            }
            stack.extend(rows.into_iter().rev());
        }
        out
    }

    fn inspect_prop(&self, id: NodeId, prop: PropId) -> Option<InspectedProp> {
        let meta = prop.metadata();
        let source = self.prop_source(id, prop)?;
        // 能继承的：最近的设了它的祖先，元素自己设了也找（被盖掉的继承值也列出来）
        let ancestor = if meta.inherited {
            let mut ancestors = std::iter::successors(self.nodes.get(id).and_then(|n| n.parent), |&p| self.nodes.get(p)?.parent);
            ancestors.find_map(|p| (meta.read)(self, p).map(|v| (p, v)))
        } else {
            None
        };
        let mut inherited_from = None;
        let value = match (meta.read)(self, id) {
            Some(value) => value,
            None if meta.inherited => match &ancestor {
                Some((p, v)) => {
                    inherited_from = Some(raw(*p));
                    v.clone()
                }
                None => meta.default_value(),
            },
            // 读不出来的（写进别处的：遮罩、网格轨道）不列出来
            None => return None,
        };
        let removed = if self.removed_props.contains(&(id, prop)) { self.overrides.get(&(id, prop)).and_then(|base| base.as_ref()).and_then(|v| meta.format(v)) } else { None };
        Some(InspectedProp {
            name: meta.name,
            value: meta.format(&value)?,
            value_type: meta.value_type,
            source,
            has_method: meta.has_method,
            editable: !matches!(prop, PropId::MASK | PropId::LAYOUT_POSITION),
            choices: meta.choices(),
            inherited_from,
            inherited: ancestor.and_then(|(p, v)| Some((raw(p), meta.format(&v)?))),
            in_code: self.nodes.cold(id).is_some_and(|c| c.sources.contains(prop)),
            removed,
        })
    }

    /// 元素用了的样式对象，和其中每个值有没有被盖掉：链式方法、开发工具改的值盖过所有样式对象（这个属性的来源不是样式对象），
    /// 后面的样式对象平时的值盖过前面在各状态下的，同一个状态的盖过同一个状态的
    fn inspect_styles(&self, id: NodeId, props: &[InspectedProp]) -> Vec<InspectedStyle> {
        let Some(styles) = self.inspector.styles.get(id) else { return Vec::new() };
        let read: Vec<_> = styles.iter().map(Style::inspect).collect();
        read.iter()
            .enumerate()
            .map(|(i, (origin, decls))| {
                let declarations = decls
                    .iter()
                    .map(|(prop, mask, value)| {
                        let meta = prop.metadata();
                        let shown = props.iter().find(|p| p.name == meta.name);
                        // 开发工具删掉了元素上的值：样式对象的又露出来
                        let by_element = shown.is_some_and(|p| matches!(p.source, ValueSource::Static | ValueSource::Bound | ValueSource::Override) && p.removed.is_none());
                        let by_later = read[i + 1..].iter().any(|(_, later)| later.iter().any(|(p, m, _)| p == prop && (*m == 0 || m == mask)));
                        let edited = self.state_overrides.get(&(id, *prop)).and_then(|e| e.values.iter().find(|(m, _)| m == mask)).and_then(|(_, v)| meta.format(v));
                        InspectedDeclaration {
                            name: meta.name,
                            state: Style::state_names(*mask),
                            value: value.as_ref().and_then(|v| meta.format(v)),
                            overridden: by_element || by_later,
                            edited,
                        }
                    })
                    .collect();
                InspectedStyle { location: origin.map(SourceLine::of), declarations, transitions: Vec::new() }
            })
            .collect()
    }

    fn inspect_element(&self, id: NodeId) -> Option<InspectedElement> {
        let node = self.nodes.get(id)?;
        let record = self.inspector.records.get(id);
        let mask = record.map_or(KindMask::ANY, |r| r.mask);
        let overlays: Vec<NodeId> = self.overlays.hosts().collect();
        let described = self.describe(id, 0, &Default::default(), &overlays);
        let layout = self.layout.try_get(node.layout)?;
        let edges = |r: crate::layout_types::Rect<f32>| [r.top, r.right, r.bottom, r.left];
        let mut path: Vec<(u64, String)> = std::iter::successors(self.logical_parent(id), |&p| self.logical_parent(p)).map(|p| (raw(p), self.inspect_label(p))).collect();
        path.reverse();
        // 调试器显示最终绑定的边与轴，避免混合值被误报为一个整体值。
        let props: Vec<InspectedProp> = PropId::all()
            .filter(|prop| prop.targets().len() == 1 && prop.metadata().applies_to.intersects(mask))
            .filter_map(|prop| self.inspect_prop(id, prop))
            .collect();
        let mut styles = self.inspect_styles(id, &props);
        let (transitions, style_transitions) = self.inspect_transitions(id);
        for (style, list) in styles.iter_mut().zip(style_transitions) {
            style.transitions = list;
        }
        let state_edits = self.inspect_state_edits(id);
        let states = record.map_or_else(Vec::new, |r| self.inspect_states(id, r));
        let handlers = self
            .nodes
            .cold(id)
            .map(|cold| {
                cold.handlers
                    .all()
                    .filter_map(|e| Some(InspectedHandler { event: event_name(e.kind), capture: e.capture, builtin: e.builtin, location: SourceLine::of(e.origin.location()?) }))
                    .collect()
            })
            .unwrap_or_default();
        let sources = self.nodes.cold(id).and_then(|c| c.sheet.as_deref()).into_iter()
            .flat_map(|s| &s.sources).flat_map(|read| reactive::untracked(&**read)).take(512).collect();
        Some(InspectedElement {
            sources,
            id: raw(id),
            kind: described.kind,
            name: described.name,
            summary: described.summary,
            role: self.role_of(id),
            location: record.map(|r| SourceLine::of(r.location)),
            path,
            bounds: self.screen_rect(id).unwrap_or(node.bounds),
            margin: edges(layout.margin),
            border: edges(crate::layout_types::Rect::ZERO),
            padding: edges(layout.padding),
            flags: self.flags_of(id),
            states,
            props,
            handlers,
            animations: self.inspect_animations(Some(id)),
            styles,
            transitions,
            state_edits,
        })
    }

    /// 开发工具给元素在各状态下设的、样式对象里没有的值：按状态、属性表的顺序
    fn inspect_state_edits(&self, id: NodeId) -> Vec<InspectedStateEdit> {
        if self.state_overrides.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<(u16, PropId, InspectedStateEdit)> = self
            .state_overrides
            .iter()
            .filter(|((n, _), _)| *n == id)
            .flat_map(|((_, prop), edits)| {
                edits.values.iter().filter(|(mask, _)| *mask != 0).filter_map(|(mask, value)| {
                    let meta = prop.metadata();
                    Some((*mask, *prop, InspectedStateEdit { name: meta.name, state: Style::state_names(*mask), value: meta.format(value)? }))
                })
            })
            .collect();
        out.sort_by_key(|(mask, prop, _)| (*mask, *prop));
        out.into_iter().map(|(_, _, edit)| edit).collect()
    }

    fn inspect_states(&self, id: NodeId, record: &Record) -> Vec<InspectedState> {
        let own = record.states;
        let bits = own.map_or(0, |s| reactive::untracked(|| s.bits.try_get().unwrap_or(0)));
        STATES
            .iter()
            .map(|&(state, name)| {
                let bit = state.bit();
                let active = match state {
                    State::Hovered => self.router.hovered().contains(&id),
                    State::Focused => self.router.focused() == Some(id),
                    State::Disabled => self.disabled(id),
                    _ => bits & bit != 0 && record.forced & bit == 0,
                };
                InspectedState { name, active, tracked: own.is_some_and(|s| s.tracked & bit != 0), forced: record.forced & bit != 0 }
            })
            .collect()
    }

    /// 交互此刻真实的状态位（强制撤掉时写回它们）
    fn actual_states(&self, id: NodeId, bits: u16) -> u16 {
        let mut actual = bits & State::Pressed.bit();
        if self.router.hovered().contains(&id) {
            actual |= State::Hovered.bit();
        }
        if self.router.focused() == Some(id) && self.is_focus_ring_visible() {
            actual |= State::Focused.bit();
        }
        if self.disabled(id) {
            actual |= State::Disabled.bit();
        }
        actual
    }
}

enum Row {
    Node(NodeId, usize),
    Group(Group, usize, usize),
}

/// 文字太长时截短，加上引号
/// 基础控件的无障碍角色换成写代码时的名字
fn control_name(role: &str) -> Option<&'static str> {
    Some(match role {
        "Button" => "button",
        "CheckBox" => "checkbox",
        "Switch" => "switch",
        "Slider" => "slider",
        "RadioButton" => "radio",
        "ComboBox" => "select",
        "ProgressIndicator" => "progress",
        "Tab" => "tab",
        "Link" => "link",
        _ => return None,
    })
}

fn quote(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or_default();
    let mut short: String = line.chars().take(max).collect();
    if short.chars().count() < text.chars().count() {
        short.push('…');
    }
    format!("\u{201c}{short}\u{201d}")
}

/// 信号的值是框架的类型（颜色、长度、填充、投影、滤镜、角度……）时，开发工具按属性的写法显示、改它们
pub fn register_value_formats() {
    use crate::property::registry::PropType;
    fn show<T: PropType>(value: &dyn std::any::Any, _pretty: bool) -> Option<String> {
        let value = value.downcast_ref::<T>()?;
        let mut out = String::new();
        value.format(&mut out);
        Some(out)
    }
    fn parse<T: PropType>(text: &str) -> Result<std::rc::Rc<dyn std::any::Any>, String> {
        T::parse(text).map(|v| std::rc::Rc::new(v) as std::rc::Rc<dyn std::any::Any>).map_err(|e| e.to_string())
    }
    macro_rules! register {
        ($($ty:ty),*) => {
            $(reactive::inspect::register_value::<$ty>(show::<$ty>, Some(parse::<$ty>));)*
        };
    }
    register!(crate::Color, crate::Length, crate::Fill, crate::Shadows, crate::visual_effects::Filter, scene::Angle, crate::Direction, crate::Align, crate::Justify);
    reactive::inspect::register_value::<crate::Gradient>(
        |value, _| {
            let mut out = String::new();
            value.downcast_ref::<crate::Gradient>()?.write_text(&mut out);
            Some(out)
        },
        Some(|text| crate::Gradient::read_text(text).map(|g| std::rc::Rc::new(g) as std::rc::Rc<dyn std::any::Any>)),
    );
}

/// 开发工具读、改元素树的窄接口：只有 `aureole-devtools` 用。不稳定，不属于公开 API
#[doc(hidden)]
#[derive(Clone)]
pub struct TreeInspector(TreeRef);

#[doc(hidden)]
impl TreeInspector {
    /// 读这棵树
    pub fn new(tree: &WindowTree) -> Self {
        Self(tree.0.clone())
    }

    /// 元素树的快照
    pub fn nodes(&self) -> Vec<InspectedNode> {
        let mut t = self.0.borrow_mut();
        // 顺便丢掉卸载了的节点上的记录
        let alive: std::collections::HashSet<NodeId> = t.nodes.keys().collect();
        t.inspector.forget(|id| alive.contains(&id));
        t.inspect_nodes()
    }

    /// 窗口的缩放
    pub fn scale(&self) -> f32 {
        self.0.borrow().scale()
    }

    /// 一个元素的详细信息；元素已经卸载时是 `None`
    pub fn element(&self, id: u64) -> Option<InspectedElement> {
        self.0.borrow().inspect_element(node_id(id))
    }

    /// 获取选中节点的布局图。使用已有布局结果，不请求新帧，最多返回 64 个子项。
    pub fn layout_map(&self, id: u64, start: usize) -> Option<InspectedLayout> {
        use crate::layout_types::{Display, FlexDirection, FlexWrap};
        const LIMIT: usize = 64;
        let tree = self.0.borrow();
        let id = node_id(id);
        let node = tree.nodes.get(id)?;
        let layout = tree.layout.try_get(node.layout)?;
        let style = tree.layout.style(node.layout);
        let mode = match style.display {
            Display::Grid => "grid",
            Display::None => "none",
            Display::Flex => match (style.flex_direction, style.flex_wrap) {
                (FlexDirection::Row, FlexWrap::Wrap) => "row wrap",
                (FlexDirection::Column, FlexWrap::Wrap) => "column wrap",
                (FlexDirection::Row, _) => "row",
                (FlexDirection::Column, _) => "column",
            },
        };
        let name = |key| tree.nodes.cold(key)?.sheet.as_deref()?.container_name().map(|s| s.chars().take(128).collect());
        let ancestor = std::iter::successors(tree.logical_parent(id), |&p| tree.logical_parent(p)).find_map(|key| {
            let name = name(key)?;
            let size = tree.layout.try_get(tree.nodes.get(key)?.layout)?.size;
            Some((raw(key), name, [size.width, size.height]))
        });
        let total = node.children.len();
        let start = start.min(total.saturating_sub(1)) / LIMIT * LIMIT;
        let children = node.children.iter().skip(start).take(LIMIT).filter_map(|&child| {
            let b = tree.layout.try_get(tree.nodes.get(child)?.layout)?;
            Some((raw(child), [b.location.x, b.location.y, b.size.width, b.size.height]))
        }).collect();
        Some(InspectedLayout {
            simplified: tree.layout.simplified(node.layout),
            size: [layout.size.width, layout.size.height],
            viewport: tree.viewport(), scale: tree.scale(), mode,
            container: name(id), ancestor, total, start, children,
        })
    }

    /// 取当前元素上的局部点。沿用指针事件的变换、偏移和滚动换算。
    pub fn local_point(&self, id: u64, window: [f32; 2]) -> Option<[f32; 2]> {
        let tree = self.0.borrow();
        let id = node_id(id);
        tree.nodes.get(id)?;
        Some(tree.local_point(id, window))
    }

    /// 只为正在检查的元素查询附加信息。调用宿主代码前放开树的借用。
    pub fn inspection(&self, id: u64, local: Option<[f32; 2]>) -> Option<crate::Inspection> {
        let provider = self.0.borrow().nodes.cold(node_id(id))?.inspection.clone()?;
        Some(reactive::untracked(|| provider(local)))
    }

    /// 元素显示的名字（元素树里那样）；不在这棵树里时是 `None`
    pub fn label(&self, id: u64) -> Option<String> {
        let t = self.0.borrow();
        let id = node_id(id);
        t.nodes.contains_key(id).then(|| t.inspect_label(id))
    }

    /// 这个编号的元素还在
    pub fn contains(&self, id: u64) -> bool {
        self.0.borrow().nodes.contains_key(node_id(id))
    }

    /// 窗口坐标（逻辑像素）下最深的看得见的元素
    pub fn hit(&self, x: f32, y: f32) -> Option<u64> {
        self.0.borrow().inspect_hit([x, y]).map(raw)
    }

    /// 现场改一个属性：按文字解析，用覆盖层盖上（信号变了也不会盖回去）
    pub fn set_property(&self, id: u64, name: &str, text: &str) -> Result<(), String> {
        let id = node_id(id);
        let prop = PropId::from_name(name).ok_or_else(|| format!("没有属性 {name}"))?;
        let value: AnyValue = prop.metadata().parse(text).map_err(|e| format!("{name} 读不懂“{text}”：{e}"))?;
        let mut t = self.0.borrow_mut();
        if !t.nodes.contains_key(id) {
            return Err("元素已经卸载了".to_owned());
        }
        for &prop in prop.targets() {
            if !t.override_prop(id, prop, Some(value.clone())) {
                return Err(format!("{name} 不能现场改"));
            }
            t.removed_props.remove(&(id, prop));
        }
        Ok(())
    }

    /// 删掉元素上的一个属性：元素回到没写它的样子——样式对象平时给了它的用最后那个样式对象的值，不然能继承的跟着祖先、
    /// 别的回到默认值。用覆盖层做，[`Self::restore_property`] 回到原来的
    pub fn remove_property(&self, id: u64, name: &str) -> Result<(), String> {
        let id = node_id(id);
        let prop = PropId::from_name(name).ok_or_else(|| format!("没有属性 {name}"))?;
        let mut t = self.0.borrow_mut();
        if !t.nodes.contains_key(id) {
            return Err("元素已经卸载了".to_owned());
        }
        for &prop in prop.targets() {
            let fallback = t.inspector.styles.get(id).and_then(|styles| styles.iter().rev().find_map(|s| s.plain_value(prop)));
            let done = match fallback {
                Some(value) => t.override_prop(id, prop, Some(value.clone())),
                None => t.unset_prop(id, prop),
            };
            if !done {
                return Err(format!("{name} 不能删掉"));
            }
            t.removed_props.insert((id, prop));
        }
        Ok(())
    }

    /// 元素的状态一变就按此刻的状态重新选开发工具改过的值（一个元素挂一个副作用，跟着元素卸载）
    fn watch_states(&self, id: NodeId) {
        let bits = {
            let t = self.0.borrow();
            if t.inspector.watchers.contains_key(&id) {
                return;
            }
            match t.inspector.records.get(id).and_then(|r| r.states) {
                Some(own) => own.bits,
                None => return,
            }
        };
        let tree = std::rc::Rc::downgrade(&self.0);
        let watcher = reactive::detached(|| {
            Effect::new(move || {
                let Some(bits) = bits.try_get() else { return };
                if let Some(tree) = tree.upgrade() {
                    tree.borrow_mut().refresh_state_edits(id, bits);
                }
            })
        });
        self.0.borrow_mut().inspector.watchers.insert(id, watcher);
    }

    /// 还原现场改过的属性：回到绑定此刻的值
    pub fn restore_property(&self, id: u64, name: &str) {
        let Some(prop) = PropId::from_name(name) else { return };
        for &prop in prop.targets() {
            self.0.borrow_mut().override_prop(node_id(id), prop, None);
        }
    }

    /// 现场改样式对象在一个状态下给这个元素的值（`state` 是 `hovered`、`checked+hovered` 这样的名字，空的是平时的值）：
    /// 只在元素处在那个状态（并且没有更优先的状态）时用改过的值，别的状态照旧；元素上直接改的值照样盖过它
    pub fn set_style_property(&self, id: u64, name: &str, state: &str, text: &str) -> Result<(), String> {
        let id = node_id(id);
        let prop = PropId::from_name(name).ok_or_else(|| format!("没有属性 {name}"))?;
        let mask = Style::state_mask(state).ok_or_else(|| format!("没有状态 {state}"))?;
        let value: AnyValue = prop.metadata().parse(text).map_err(|e| format!("{name} 读不懂“{text}”：{e}"))?;
        let mut t = self.0.borrow_mut();
        if !t.nodes.contains_key(id) {
            return Err("元素已经卸载了".to_owned());
        }
        for &prop in prop.targets() {
            if matches!(prop, PropId::MASK | PropId::LAYOUT_POSITION) || !t.set_state_override(id, prop, mask, Some(value.clone())) {
                return Err(format!("{name} 不能现场改"));
            }
        }
        drop(t);
        self.watch_states(id);
        Ok(())
    }

    /// 撤掉 [`TreeInspector::set_style_property`] 改的值（`state` 是 `None` 时这个属性各状态下改的都撤掉）
    pub fn restore_style_property(&self, id: u64, name: &str, state: Option<&str>) {
        let (id, Some(prop)) = (node_id(id), PropId::from_name(name)) else { return };
        let mut t = self.0.borrow_mut();
        for &prop in prop.targets() {
            let masks: Vec<u16> = match state {
                Some(state) => Style::state_mask(state).into_iter().collect(),
                None => t.state_overrides.get(&(id, prop)).map(|e| e.values.iter().map(|(m, _)| *m).collect()).unwrap_or_default(),
            };
            for mask in masks {
                t.set_state_override(id, prop, mask, None);
            }
        }
    }

    /// 还原所有现场改过的属性（工具断开时），各状态下改的也撤掉
    pub fn restore_all(&self) {
        let edited: Vec<(NodeId, PropId, u16)> =
            self.0.borrow().state_overrides.iter().flat_map(|((id, prop), e)| e.values.iter().map(|(m, _)| (*id, *prop, *m)).collect::<Vec<_>>()).collect();
        let mut t = self.0.borrow_mut();
        for (id, prop, mask) in edited {
            t.set_state_override(id, prop, mask, None);
        }
        let edited: Vec<(NodeId, PropId)> = t.overrides.keys().copied().collect();
        for (id, prop) in edited {
            t.override_prop(id, prop, None);
        }
        t.restore_transitions();
    }

    /// 换掉（或者加上）元素上一条过渡的曲线（只在应用里临时生效，[`Self::restore_transition`]、[`Self::restore_all`] 还原）
    pub fn set_transition(&self, id: u64, name: &str, curve: Curve) -> Result<(), String> {
        let prop = PropId::from_name(name).ok_or_else(|| format!("没有属性 {name}"))?;
        if prop.metadata().animation.is_none() && prop != PropId::LAYOUT_POSITION {
            return Err(format!("{name} 不能做动画"));
        }
        for &prop in prop.targets() {
            if !self.0.borrow_mut().set_transition(node_id(id), prop, Some(curve)) {
                return Err("元素已经卸载了".to_owned());
            }
        }
        Ok(())
    }

    /// 撤掉开发工具对这条过渡的改动：换回原来的曲线，加的撤掉
    pub fn restore_transition(&self, id: u64, name: &str) {
        if let Some(prop) = PropId::from_name(name) {
            for &part in prop.targets() {
                self.0.borrow_mut().set_transition(node_id(id), part, None);
            }
        }
    }

    /// 在窗口里画这些框（空的是什么都不画）。不在这棵树里的元素跳过
    pub fn set_highlights(&self, highlights: Highlights) {
        self.0.borrow_mut().set_highlights(highlights);
    }

    /// 框着的元素挪了时重画（一帧结束时调用）
    pub fn refresh_highlights(&self) {
        self.0.borrow_mut().refresh_highlights();
    }

    /// 标签上元素的名字（`button “添加”`、`#list`、`row`）和建它的那一行；不在这棵树里时是 `None`
    pub fn tag(&self, id: u64) -> Option<(String, Option<SourceLine>)> {
        let t = self.0.borrow();
        let id = node_id(id);
        t.nodes.contains_key(id).then(|| t.inspect_tag(id))
    }

    /// 强制元素的状态（按名字，空的是不再强制）：只改样式对象、开发工具按状态改的值读到的状态，不改行为。
    /// 元素没记这个状态时现补上（样式对象没用到状态的元素也能强制，看开发工具在那个状态下改的值）
    pub fn force_states(&self, id: u64, states: &[String]) -> Result<(), String> {
        let id = node_id(id);
        let wanted = STATES.iter().filter(|(_, name)| states.iter().any(|s| s == name)).fold(0, |bits, (state, _)| bits | state.bit());
        if wanted != 0 {
            if self.0.borrow_mut().track_for_tools(id).is_none() {
                return Err("元素已经卸载了".to_owned());
            }
            self.watch_states(id);
        }
        let (own, previous, actual) = {
            let mut t = self.0.borrow_mut();
            let record = t.inspector.records.get_mut(id).ok_or("元素已经卸载了")?;
            let Some(own) = record.states else { return Ok(()) };
            let previous = std::mem::replace(&mut record.forced, wanted & own.tracked);
            let current = reactive::untracked(|| own.bits.try_get().unwrap_or(0));
            let actual = t.actual_states(id, current);
            if let Some(effect) = t.inspector.keepers.remove(&id) {
                effect.dispose();
            }
            (own, previous, actual)
        };
        let forced = wanted & own.tracked;
        let bits = own.bits;
        // 撤掉的位回到交互此刻真实的样子，强制的位写上；之后交互改了信号（指针离开）时副作用再写回去
        let released = previous & !forced;
        bits.update(|b| *b = (*b & !released) | (actual & released) | forced);
        if forced != 0 {
            let keeper = reactive::detached(|| {
                Effect::new(move || {
                    if let Some(b) = bits.try_get()
                        && b & forced != forced
                    {
                        bits.set(b | forced);
                    }
                })
            });
            self.0.borrow_mut().inspector.keepers.insert(id, keeper);
        }
        Ok(())
    }

    /// 撤掉所有强制的状态（工具断开时）
    pub fn release_states(&self) {
        let forced: Vec<u64> = self.0.borrow().inspector.records.iter().filter(|(_, r)| r.forced != 0).map(|(id, _)| raw(id)).collect();
        for id in forced {
            let _ = self.force_states(id, &[]);
        }
    }

    /// 开始、停止记事件
    pub fn set_tracing(&self, on: bool) {
        self.0.borrow().inspector.trace.set_on(on);
    }

    /// 取走记下的事件
    pub fn take_events(&self) -> Vec<TracedEvent> {
        let t = self.0.borrow();
        t.inspector.trace.take(&t)
    }

    /// 开始、停止记帧
    pub fn set_frame_recording(&self, on: bool) {
        let mut t = self.0.borrow_mut();
        t.inspector.frames.set_on(on);
        t.refresh_noting();
    }

    /// 开始、停止记最近一秒里谁在重画（元素树里标热点）
    pub fn set_heat_recording(&self, on: bool) {
        let mut t = self.0.borrow_mut();
        t.inspector.heat_on = on;
        t.refresh_noting();
    }

    /// 开始、停止记属性为什么变了
    pub fn set_change_recording(&self, on: bool) {
        self.0.borrow_mut().inspector.changes.set_on(on);
    }

    /// 元素最近的变化，最新的在前面；每个属性最多 `per_property` 次
    pub fn changes_of(&self, node: u64, per_property: usize) -> Vec<InspectedChange> {
        self.0.borrow().inspector.changes.of(node, per_property)
    }

    /// 第 `seq` 次写信号引起的属性变化（时间线上点一次写：谁跟着变了）
    pub fn changes_by_write(&self, seq: u64) -> Vec<InspectedChange> {
        self.0.borrow().inspector.changes.by_write(seq)
    }

    /// 应用里元素用到的纯色（底色、文字、边框的颜色，写成 `#rrggbb`；全透明的不算），用得多的在前面，最多 `limit` 个
    pub fn colors_in_use(&self, limit: usize) -> Vec<String> {
        let t = self.0.borrow();
        let mut counts: Vec<(String, usize)> = Vec::new();
        for id in t.nodes.keys() {
            for prop in [PropId::BACKGROUND, PropId::COLOR, PropId::BORDER_COLOR] {
                let meta = prop.metadata();
                let Some(text) = (meta.read)(&t, id).and_then(|v| meta.format(&v)).filter(|v| v.starts_with('#') && !(v.len() == 9 && v.ends_with("00"))) else { continue };
                match counts.iter_mut().find(|(c, _)| *c == text) {
                    Some((_, n)) => *n += 1,
                    None => counts.push((text, 1)),
                }
            }
        }
        counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        counts.into_iter().take(limit).map(|(c, _)| c).collect()
    }

    /// 取走记下的帧（主线程的分段）
    pub fn take_frames(&self) -> Vec<FramePhases> {
        self.0.borrow_mut().inspector.frames.take()
    }

    /// 正在动和最近放完的动画（`node` 给了时只看这个元素上的）
    pub fn animations(&self, node: Option<u64>) -> Vec<InspectedAnimation> {
        self.0.borrow().inspect_animations(node.map(node_id))
    }

    /// 动画此刻的时间（秒，按动画时钟）
    pub fn animation_time(&self) -> f64 {
        self.0.borrow().anim.now()
    }

    /// 一段动画按它的曲线算出来的值：从开始到停下取 `samples` 个点，每个点是 (时刻, 第一个分量的值)
    pub fn animation_curve(&self, seq: u64, samples: usize) -> Option<AnimationCurve> {
        self.0.borrow().animation_curve(seq, samples)
    }

    /// 从头再放一遍这段动画；`curve` 给了时先换成这条曲线（弹簧的响应时间、阻尼比，补间的时长）
    pub fn replay_animation(&self, seq: u64, curve: Option<animation::Curve>) -> Result<(), String> {
        self.0.borrow_mut().replay_animation(seq, curve)
    }
}
