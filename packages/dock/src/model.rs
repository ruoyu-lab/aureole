//! 工作台停靠布局的纯数据模型。
//!
//! 整棵布局由「分割树（[`LayoutNode`]）+ 浮动组（[`FloatingGroup`]）+ 弹出独立窗口组 + 面板表」组成，
//! 不含任何界面句柄，可直接比较、复制、入撤销栈以及序列化为 JSON（见 [`crate::codec`]）。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use aureole::{Number, Rect};

/// 当前布局 JSON 的格式版本，由编解码器统一读写。
pub const LAYOUT_VERSION: u32 = 2;

pub use aureole::{Direction, Side};

/// 面板内容的渲染与保活策略。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RenderMode {
    /// 打开后即挂载并保持存活，退到后台标签或跨组拖动时不销毁重建，保留输入框光标、滚动位置与内部状态。
    #[default]
    Always,
    /// 仅在可见（处于可见组的当前前景标签）时挂载，退到后台时卸载以节省资源。
    Visible,
}

/// 像素尺寸（逻辑像素）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DockSize {
    /// 宽度（逻辑像素）。
    pub width: f32,
    /// 高度（逻辑像素）。
    pub height: f32,
}

impl DockSize {
    /// 零尺寸。
    pub const ZERO: Self = Self { width: 0.0, height: 0.0 };

    /// 构造一个尺寸。
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }
}

/// 逻辑像素矩形（用于浮动窗口、弹出窗口、面板槽位与拖放命中区域）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DockRect {
    /// 左上角 X 坐标。
    pub x: f32,
    /// 左上角 Y 坐标。
    pub y: f32,
    /// 宽度。
    pub width: f32,
    /// 高度。
    pub height: f32,
}

impl DockRect {
    /// 零矩形。
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, width: 0.0, height: 0.0 };

    /// 构造一个矩形。
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self { x, y, width, height }
    }

    /// 右边界 X 坐标。
    pub fn right(self) -> f32 {
        self.x + self.width
    }

    /// 下边界 Y 坐标。
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    /// 中心点坐标。
    pub fn center(self) -> [f32; 2] {
        [self.x + self.width * 0.5, self.y + self.height * 0.5]
    }

    /// 尺寸部分。
    pub const fn size(self) -> DockSize {
        DockSize { width: self.width, height: self.height }
    }

    /// 宽或高不大于 0 时视为空矩形。
    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }
}

impl From<Rect> for DockRect {
    fn from(r: Rect) -> Self {
        Self { x: r.x, y: r.y, width: r.width, height: r.height }
    }
}

impl From<DockRect> for Rect {
    fn from(r: DockRect) -> Self {
        Self { x: r.x, y: r.y, width: r.width, height: r.height }
    }
}

/// 可无损持久化为 JSON 的通用参数值，用于面板 `params` 与工作区扩展字段。
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ParamValue {
    /// 空值。
    #[default]
    Null,
    /// 布尔值。
    Bool(bool),
    /// 数值。
    Number(f64),
    /// 字符串。
    String(String),
    /// 数组。
    Array(Vec<ParamValue>),
    /// 键值对象。
    Object(BTreeMap<String, ParamValue>),
}

impl ParamValue {
    /// 尝试读取为布尔值。
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(v) => Some(*v),
            _ => None,
        }
    }

    /// 尝试读取为浮点数。
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(v) => Some(*v),
            _ => None,
        }
    }

    /// 尝试读取为整数。
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Number(v) if v.is_finite() => Some(*v as i64),
            _ => None,
        }
    }

    /// 尝试读取为字符串切片。
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// 尝试读取为数组切片。
    pub fn as_array(&self) -> Option<&[ParamValue]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    /// 尝试读取为对象表。
    pub fn as_object(&self) -> Option<&BTreeMap<String, ParamValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    /// 若自身为对象，按键读取字段。
    pub fn get(&self, key: &str) -> Option<&ParamValue> {
        self.as_object().and_then(|map| map.get(key))
    }
}

impl From<bool> for ParamValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<i32> for ParamValue {
    fn from(v: i32) -> Self {
        Self::Number(f64::from(v))
    }
}

impl From<i64> for ParamValue {
    fn from(v: i64) -> Self {
        Self::Number(v as f64)
    }
}

impl From<u32> for ParamValue {
    fn from(v: u32) -> Self {
        Self::Number(f64::from(v))
    }
}

impl From<usize> for ParamValue {
    fn from(v: usize) -> Self {
        Self::Number(v as f64)
    }
}

impl From<f32> for ParamValue {
    fn from(v: f32) -> Self {
        Self::Number(f64::from(v))
    }
}

impl From<f64> for ParamValue {
    fn from(v: f64) -> Self {
        Self::Number(v)
    }
}

impl From<&str> for ParamValue {
    fn from(v: &str) -> Self {
        Self::String(v.to_owned())
    }
}

impl From<String> for ParamValue {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

impl From<Vec<ParamValue>> for ParamValue {
    fn from(v: Vec<ParamValue>) -> Self {
        Self::Array(v)
    }
}

impl From<BTreeMap<String, ParamValue>> for ParamValue {
    fn from(v: BTreeMap<String, ParamValue>) -> Self {
        Self::Object(v)
    }
}

/// 单个面板的数据定义。
#[derive(Clone, Debug, PartialEq)]
pub struct PanelState {
    /// 面板唯一标识。
    pub id: String,
    /// 业务渲染器类型名（由宿主在渲染回调里按它分发不同视图）。
    pub component: String,
    /// 标签栏显示的标题。
    pub title: String,
    /// 业务自定义参数（会随布局 JSON 一起持久化）。
    pub params: BTreeMap<String, ParamValue>,
    /// 是否允许用户关闭（默认 `true`）。
    pub closable: bool,
    /// 是否允许用户拖动标签换位或停靠（默认 `true`）。
    pub draggable: bool,
    /// 是否允许浮动或弹出为独立窗口（默认 `true`）。
    pub floatable: bool,
    /// 面板内容的最小宽度（逻辑像素）；为空时使用工作台默认 `min_size`。
    pub min_width: Option<f32>,
    /// 面板内容的最小高度（逻辑像素）；为空时使用工作台默认 `min_size`。
    pub min_height: Option<f32>,
    /// 面板内容的最大宽度（逻辑像素）；为空时不限制上限。
    pub max_width: Option<f32>,
    /// 面板内容的最大高度（逻辑像素）；为空时不限制上限。
    pub max_height: Option<f32>,
    /// 窗口缩放时是否尽量保持像素尺寸不变，让相邻面板吸收变化（适合侧栏、终端底栏）。
    pub keeps_size: bool,
    /// 面板自己的渲染保活模式；为空时继承工作台默认策略。
    pub render_mode: Option<RenderMode>,
}

impl PanelState {
    /// 创建一个带默认能力（可关闭、可拖动、可浮动）的面板描述。
    pub fn new(id: impl Into<String>, component: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            component: component.into(),
            title: title.into(),
            params: BTreeMap::new(),
            closable: true,
            draggable: true,
            floatable: true,
            min_width: None,
            min_height: None,
            max_width: None,
            max_height: None,
            keeps_size: false,
            render_mode: None,
        }
    }

    /// 写入一个自定义参数。
    pub fn param(mut self, key: impl Into<String>, value: impl Into<ParamValue>) -> Self {
        self.params.insert(key.into(), value.into());
        self
    }

    /// 批量写入自定义参数。
    pub fn params(mut self, entries: impl IntoIterator<Item = (String, ParamValue)>) -> Self {
        self.params.extend(entries);
        self
    }

    /// 设置是否允许关闭。
    pub fn closable(mut self, closable: bool) -> Self {
        self.closable = closable;
        self
    }

    /// 设置是否允许拖动。
    pub fn draggable(mut self, draggable: bool) -> Self {
        self.draggable = draggable;
        self
    }

    /// 设置是否允许浮动或弹出独立窗口。
    pub fn floatable(mut self, floatable: bool) -> Self {
        self.floatable = floatable;
        self
    }

    /// 设置最小内容宽度（逻辑像素）。
    pub fn min_width(mut self, px: impl Number) -> Self {
        self.min_width = Some(px.to_f32().max(0.0));
        self
    }

    /// 设置最小内容高度（逻辑像素）。
    pub fn min_height(mut self, px: impl Number) -> Self {
        self.min_height = Some(px.to_f32().max(0.0));
        self
    }

    /// 同时设置最小内容宽高（逻辑像素）。
    pub fn min_size(mut self, width: impl Number, height: impl Number) -> Self {
        self.min_width = Some(width.to_f32().max(0.0));
        self.min_height = Some(height.to_f32().max(0.0));
        self
    }

    /// 设置最大内容宽度（逻辑像素）。
    pub fn max_width(mut self, px: impl Number) -> Self {
        self.max_width = Some(px.to_f32().max(0.0));
        self
    }

    /// 设置最大内容高度（逻辑像素）。
    pub fn max_height(mut self, px: impl Number) -> Self {
        self.max_height = Some(px.to_f32().max(0.0));
        self
    }

    /// 同时设置最大内容宽高（逻辑像素）。
    pub fn max_size(mut self, width: impl Number, height: impl Number) -> Self {
        self.max_width = Some(width.to_f32().max(0.0));
        self.max_height = Some(height.to_f32().max(0.0));
        self
    }

    /// 设置工作台缩放时是否保持固定像素尺寸。
    pub fn keeps_size(mut self, keep: bool) -> Self {
        self.keeps_size = keep;
        self
    }

    /// 覆盖面板的渲染保活策略。
    pub fn render_mode(mut self, mode: RenderMode) -> Self {
        self.render_mode = Some(mode);
        self
    }

    /// 读取布尔参数。
    pub fn param_bool(&self, key: &str) -> Option<bool> {
        self.params.get(key).and_then(ParamValue::as_bool)
    }

    /// 读取字符串参数。
    pub fn param_str(&self, key: &str) -> Option<&str> {
        self.params.get(key).and_then(ParamValue::as_str)
    }

    /// 读取浮点参数。
    pub fn param_f64(&self, key: &str) -> Option<f64> {
        self.params.get(key).and_then(ParamValue::as_f64)
    }

    /// 读取整数参数。
    pub fn param_i64(&self, key: &str) -> Option<i64> {
        self.params.get(key).and_then(ParamValue::as_i64)
    }
}

/// 更新面板局部字段的补丁构建器。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PanelPatch {
    /// 新渲染器类型名。
    pub component: Option<String>,
    /// 新标题。
    pub title: Option<String>,
    /// 整表替换参数（若设置则优先生效，再叠加 `set_params` / `remove_params`）。
    pub replace_params: Option<BTreeMap<String, ParamValue>>,
    /// 增量写入的参数键值。
    pub set_params: BTreeMap<String, ParamValue>,
    /// 要移除的参数键。
    pub remove_params: Vec<String>,
    /// 新 `closable`。
    pub closable: Option<bool>,
    /// 新 `draggable`。
    pub draggable: Option<bool>,
    /// 新 `floatable`。
    pub floatable: Option<bool>,
    /// 更新 `min_width`（`Some(None)` 表示清除）。
    pub min_width: Option<Option<f32>>,
    /// 更新 `min_height`（`Some(None)` 表示清除）。
    pub min_height: Option<Option<f32>>,
    /// 更新 `max_width`（`Some(None)` 表示清除上限）。
    pub max_width: Option<Option<f32>>,
    /// 更新 `max_height`（`Some(None)` 表示清除上限）。
    pub max_height: Option<Option<f32>>,
    /// 新 `keeps_size`。
    pub keeps_size: Option<bool>,
    /// 更新 `render_mode`（`Some(None)` 表示继承默认）。
    pub render_mode: Option<Option<RenderMode>>,
}

impl PanelPatch {
    /// 创建一个空补丁。
    pub fn new() -> Self {
        Self::default()
    }

    /// 修改渲染器类型名。
    pub fn component(mut self, component: impl Into<String>) -> Self {
        self.component = Some(component.into());
        self
    }

    /// 修改标题。
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// 整表替换参数。
    pub fn replace_params(mut self, params: BTreeMap<String, ParamValue>) -> Self {
        self.replace_params = Some(params);
        self
    }

    /// 写入或覆盖单个参数。
    pub fn param(mut self, key: impl Into<String>, value: impl Into<ParamValue>) -> Self {
        self.set_params.insert(key.into(), value.into());
        self
    }

    /// 删除单个参数。
    pub fn remove_param(mut self, key: impl Into<String>) -> Self {
        self.remove_params.push(key.into());
        self
    }

    /// 修改 `closable`。
    pub fn closable(mut self, closable: bool) -> Self {
        self.closable = Some(closable);
        self
    }

    /// 修改 `draggable`。
    pub fn draggable(mut self, draggable: bool) -> Self {
        self.draggable = Some(draggable);
        self
    }

    /// 修改 `floatable`。
    pub fn floatable(mut self, floatable: bool) -> Self {
        self.floatable = Some(floatable);
        self
    }

    /// 修改 `min_width`。
    pub fn min_width(mut self, width: Option<f32>) -> Self {
        self.min_width = Some(width.map(|v| v.max(0.0)));
        self
    }

    /// 修改 `min_height`。
    pub fn min_height(mut self, height: Option<f32>) -> Self {
        self.min_height = Some(height.map(|v| v.max(0.0)));
        self
    }

    /// 修改 `max_width`（传 `None` 清除上限）。
    pub fn max_width(mut self, width: Option<f32>) -> Self {
        self.max_width = Some(width.map(|v| v.max(0.0)));
        self
    }

    /// 修改 `max_height`（传 `None` 清除上限）。
    pub fn max_height(mut self, height: Option<f32>) -> Self {
        self.max_height = Some(height.map(|v| v.max(0.0)));
        self
    }

    /// 修改 `keeps_size`。
    pub fn keeps_size(mut self, keep: bool) -> Self {
        self.keeps_size = Some(keep);
        self
    }

    /// 修改 `render_mode`。
    pub fn render_mode(mut self, mode: Option<RenderMode>) -> Self {
        self.render_mode = Some(mode);
        self
    }

    /// 把补丁应用到现有面板，返回更新后的副本。
    pub fn apply(&self, panel: &PanelState) -> PanelState {
        let mut next = panel.clone();
        if let Some(component) = &self.component {
            next.component = component.clone();
        }
        if let Some(title) = &self.title {
            next.title = title.clone();
        }
        if let Some(params) = &self.replace_params {
            next.params = params.clone();
        }
        for key in &self.remove_params {
            next.params.remove(key);
        }
        for (k, v) in &self.set_params {
            next.params.insert(k.clone(), v.clone());
        }
        if let Some(v) = self.closable {
            next.closable = v;
        }
        if let Some(v) = self.draggable {
            next.draggable = v;
        }
        if let Some(v) = self.floatable {
            next.floatable = v;
        }
        if let Some(v) = self.min_width {
            next.min_width = v;
        }
        if let Some(v) = self.min_height {
            next.min_height = v;
        }
        if let Some(v) = self.max_width {
            next.max_width = v;
        }
        if let Some(v) = self.max_height {
            next.max_height = v;
        }
        if let Some(v) = self.keeps_size {
            next.keeps_size = v;
        }
        if let Some(v) = self.render_mode {
            next.render_mode = v;
        }
        next
    }
}

/// 一组以标签页形式叠放的面板，同一时刻展示一个前景标签。
#[derive(Clone, Debug, PartialEq)]
pub struct GroupNode {
    /// 组唯一标识。
    pub id: String,
    /// 组内面板 ID 列表（按标签顺序排列）。
    pub panels: Vec<String>,
    /// 当前前景面板 ID。
    pub active: Option<String>,
    /// 是否隐藏（隐藏组保留其在分割树中的位置，空间暂借给相邻节点，恢复时回到原处）。
    pub hidden: bool,
}

/// 分割节点：按 `direction` 排列多个子节点，`sizes` 为各自占比且总和为 `1.0`。
#[derive(Clone, Debug, PartialEq)]
pub struct SplitNode {
    /// 分割节点唯一标识。
    pub id: String,
    /// 排列方向。
    pub direction: Direction,
    /// 子节点列表（规范化后至少 2 个）。
    pub children: Vec<LayoutNode>,
    /// 对应每个子节点的比例份额（规范化后总和为 `1.0`）。
    pub sizes: Vec<f32>,
}

/// 主网格分割树的节点。
#[derive(Clone, Debug, PartialEq)]
pub enum LayoutNode {
    /// 叶子：面板标签组。
    Group(GroupNode),
    /// 分支：横向或纵向分割容器。
    Split(SplitNode),
}

impl LayoutNode {
    /// 节点标识。
    pub fn id(&self) -> &str {
        match self {
            Self::Group(g) => &g.id,
            Self::Split(s) => &s.id,
        }
    }

    /// 若是组节点则返回引用。
    pub fn as_group(&self) -> Option<&GroupNode> {
        match self {
            Self::Group(g) => Some(g),
            Self::Split(_) => None,
        }
    }

    /// 若是分割节点则返回引用。
    pub fn as_split(&self) -> Option<&SplitNode> {
        match self {
            Self::Split(s) => Some(s),
            Self::Group(_) => None,
        }
    }
}

/// 浮动在主工作台上方的面板组。
#[derive(Clone, Debug, PartialEq)]
pub struct FloatingGroup {
    /// 组数据。
    pub group: GroupNode,
    /// 位置与尺寸（相对于工作台左上角）。
    pub rect: DockRect,
}

/// 独立系统窗口：和主工作台一样是一棵能自由分屏的分割树。
#[derive(Clone, Debug, PartialEq)]
pub struct PopoutWindow {
    /// 窗口唯一标识。
    pub id: String,
    /// 窗口里的分割树。
    pub root: LayoutNode,
    /// 窗口外框在屏幕上的位置与大小（逻辑像素）。
    pub rect: DockRect,
}

/// 面板组当前所在位置类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GroupLocation {
    /// 停靠在主网格分割树内。
    Grid,
    /// 浮动在主工作台上方。
    Floating,
    /// 弹出在独立系统窗口内。
    Popout,
}

/// 工作台完整布局快照。
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutState {
    /// 主网格分割树根节点；没有任何网格面板时为 `None`。
    pub root: Option<LayoutNode>,
    /// 浮动组列表，按叠放顺序排列（最后一个在最顶层）。
    pub floating: Vec<FloatingGroup>,
    /// 独立系统窗口列表。
    pub popouts: Vec<PopoutWindow>,
    /// 当前布局内全部面板的元数据表。
    pub panels: BTreeMap<String, PanelState>,
    /// 当前活动组 ID。
    pub active_group: Option<String>,
    /// 当前最大化的主网格组 ID（若有）。
    pub maximized: Option<String>,
}

impl Default for LayoutState {
    fn default() -> Self {
        Self::empty()
    }
}

impl LayoutState {
    /// 创建一个空布局。
    pub fn empty() -> Self {
        Self {
            root: None,
            floating: Vec::new(),
            popouts: Vec::new(),
            panels: BTreeMap::new(),
            active_group: None,
            maximized: None,
        }
    }

    /// 是否没有任何面板。
    pub fn is_empty(&self) -> bool {
        self.panels.is_empty()
    }
}

/// 相对于已有面板的放置关系。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelRelation {
    /// 合并到目标面板所在的同一组标签栏内。
    Within,
    /// 停靠在目标面板所在组的某一侧，拆出新组。
    Side(Side),
}

/// 面板或面板组的放置目标。
#[derive(Clone, Debug, PartialEq)]
pub enum DockPlacement {
    /// 并入指定组的标签栏；`index` 为空时追加到末尾。
    Tabs {
        /// 目标组 ID。
        group: String,
        /// 插入下标（`None` 表示追加到最后）。
        index: Option<usize>,
    },
    /// 停靠在主网格某组的一侧，拆出新组；`share` 默认 `0.5`（夹在 `0.1..=0.9`）。
    Side {
        /// 目标组 ID。
        group: String,
        /// 停靠方向。
        side: Side,
        /// 新组占目标组空间的份额。
        share: Option<f32>,
    },
    /// 沿整个工作台外边缘停靠；`share` 默认 `0.5`。
    Root {
        /// 停靠方向。
        side: Side,
        /// 新组占整个工作台空间的份额。
        share: Option<f32>,
    },
    /// 相对于另一个已知面板放置（同组标签或邻侧拆分）。
    Panel {
        /// 参照面板 ID。
        panel: String,
        /// 相对位置关系。
        relation: PanelRelation,
        /// 邻侧拆分时的空间份额。
        share: Option<f32>,
    },
    /// 沿某个独立窗口的整条边停靠（拆分整个窗口）；`share` 默认 `0.5`。
    WindowEdge {
        /// 独立窗口 ID。
        window: String,
        /// 停靠方向。
        side: Side,
        /// 新组占整个窗口空间的份额。
        share: Option<f32>,
    },
    /// 作为新的浮动窗口打开。
    Float(DockRect),
    /// 作为新的独立系统窗口弹出。
    Popout(DockRect),
}

impl DockPlacement {
    /// 放入指定组的标签末尾。
    pub fn tabs(group: impl Into<String>) -> Self {
        Self::Tabs { group: group.into(), index: None }
    }

    /// 插入指定组标签栏的指定下标。
    pub fn tabs_at(group: impl Into<String>, index: usize) -> Self {
        Self::Tabs { group: group.into(), index: Some(index) }
    }

    /// 停靠到指定组的一侧（默认平分）。
    pub fn side(group: impl Into<String>, side: Side) -> Self {
        Self::Side { group: group.into(), side, share: None }
    }

    /// 沿工作台外边缘停靠（默认平分）。
    pub fn root(side: Side) -> Self {
        Self::Root { side, share: None }
    }

    /// 沿指定独立窗口的外边缘停靠（默认平分）。
    pub fn window_edge(window: impl Into<String>, side: Side) -> Self {
        Self::WindowEdge { window: window.into(), side, share: None }
    }

    /// 放进与指定面板同一个标签组。
    pub fn within_panel(panel: impl Into<String>) -> Self {
        Self::Panel { panel: panel.into(), relation: PanelRelation::Within, share: None }
    }

    /// 停靠在指定面板所在组的一侧。
    pub fn beside_panel(panel: impl Into<String>, side: Side) -> Self {
        Self::Panel { panel: panel.into(), relation: PanelRelation::Side(side), share: None }
    }

    /// 新列/新行占目标区的比例（`0.05` 到 `0.95`）。只对拆分到组边、工作台外缘、面板旁边的落点有用，
    /// 其他落点原样返回：`DockPlacement::beside_panel("editor", Side::Bottom).share(0.28)`。
    pub fn share(mut self, share: f32) -> Self {
        let share = share.clamp(0.05, 0.95);
        match &mut self {
            Self::Side { share: s, .. } | Self::Root { share: s, .. } | Self::WindowEdge { share: s, .. } => *s = Some(share),
            Self::Panel { relation: PanelRelation::Side(_), share: s, .. } => *s = Some(share),
            _ => {}
        }
        self
    }

    /// 以浮动窗口放置。
    pub fn float(rect: DockRect) -> Self {
        Self::Float(rect)
    }

    /// 以独立系统窗口弹出。
    pub fn popout(rect: DockRect) -> Self {
        Self::Popout(rect)
    }
}

static ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// 生成进程内单调递增的唯一标识（用于新建组、分割节点和工作区）。
pub fn new_id(prefix: &str) -> String {
    let n = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{n}")
}

/// 从外面来的编号（恢复的布局）：[`new_id`] 之后不再发出同一个。
pub(crate) fn reserve_id(id: &str) {
    // 太大的不是这里发出来的，跟着跳过去会数到头
    if let Some(n) = id.rsplit_once('-').and_then(|(_, n)| n.parse::<u64>().ok()).filter(|n| *n < u64::MAX / 2) {
        ID_SEQ.fetch_max(n + 1, Ordering::Relaxed);
    }
}
