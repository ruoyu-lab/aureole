//! 工作台的设置（[`DockOptions`] 及其中的 [`DragOptions`]、[`FloatingOptions`]、[`DockTexts`]、[`DockKeys`]），以及事件与回调收到的上下文类型。

use std::time::Duration;

use aureole::{Key, KeyEvent, Modifiers, NamedKey, Number, conventions, ms};

use crate::constraints::{DockInsets, DockLimits};
use crate::geometry::{EDGE_SHARE, ROOT_RIM, TEAR_OUT};
use crate::model::{DockPlacement, GroupLocation, LayoutState, PanelState, RenderMode};

/// 组标题栏内置按钮类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GroupButton {
    /// 标签列表下拉菜单按钮（默认仅在标签超出可显示宽度时出现）。
    Overflow,
    /// 最大化 / 还原主网格组按钮。
    Maximize,
    /// 浮动 / 停靠回主网格切换按钮。
    Float,
}

/// 组标题栏右侧操作区（自定义动作与内置按钮）的显隐策略。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GroupActionsVisibility {
    /// 自动按需显示（默认）：仅在鼠标悬停该组标题栏或该组是当前活动组时柔和显现，非活动组保持干净。
    #[default]
    Auto,
    /// 仅悬停显示：只有鼠标移到该组标题栏上时才显现，平时界面极致干净。
    OnHover,
    /// 始终显示在每个面板组右上角。
    Always,
    /// 隐藏所有内置组按钮（相关操作仍可通过右键菜单触发）。
    Hidden,
}

/// 标签关闭按钮的位置。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TabCloseMode {
    /// 放在标签末尾（默认）。
    #[default]
    End,
    /// 放在标签开头。
    Start,
    /// 不渲染内置关闭按钮（由自定义 `tab_view` 决定）。
    None,
}

/// 竖向标签栏默认宽度（逻辑像素）。
pub(crate) const DEFAULT_VERTICAL_TAB_WIDTH: f32 = 140.0;

/// 标签栏放在内容区的哪一侧。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TabPosition {
    /// 顶部（默认）。
    #[default]
    Top,
    /// 底部。
    Bottom,
    /// 左侧竖向标签栏。
    Left,
    /// 右侧竖向标签栏。
    Right,
}

impl TabPosition {
    /// 是否为左侧或右侧竖向标签栏。
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// 组标题栏中标签页的视觉形态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TabStyle {
    /// 轻量胶囊浮片（默认，配合浮岛卡片最通透）：活动标签呈柔和圆角底块，无多余竖分隔线与顶条。
    #[default]
    Pill,
    /// 极简下划线：无框无竖分隔线，仅在活动标签边缘画一条精致主题色指示条。
    Underline,
    /// 柔和连接式：活动标签与面板内容区连成一体，带顶部/底部指示条与标签分隔线。
    Attached,
    /// 弧角曲面式：柔和底槽上，活动标签带顶圆角与外翻凹弧角与面板内容无缝融合，相邻非活动标签间以短细竖线轻隔。
    Curved,
}

/// 主网格内仅含单个标签的组是否显示标题栏。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SingleTabHeader {
    /// 始终显示标题栏（默认）。
    #[default]
    Show,
    /// 仅有一个面板时隐藏标题栏，让内容占满整格。
    Hide,
}

/// 双击组标题栏空白处的行为。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DoubleClickAction {
    /// 最大化 / 还原主网格组；浮动与弹出组则停靠回主网格（默认）。
    #[default]
    Maximize,
    /// 浮动主网格组；浮动与弹出组则停靠回主网格。
    Float,
    /// 不响应双击。
    None,
}

/// 聚焦标签时可响应的键盘动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DockKeyAction {
    /// 切换到下一个标签。
    Next,
    /// 切换到上一个标签。
    Previous,
    /// 切换到第一个标签。
    First,
    /// 切换到最后一个标签。
    Last,
    /// 向左移动当前标签。
    MoveLeft,
    /// 向右移动当前标签。
    MoveRight,
    /// 激活当前焦点标签。
    Activate,
    /// 关闭当前焦点标签。
    Close,
    /// 打开当前焦点标签的上下文菜单。
    Menu,
}

/// 标签快捷键配置（写法如 `"ArrowRight"`、`"Ctrl+Shift+ArrowLeft"`、`"Mod+W"`；空列表表示关闭该动作）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockKeys {
    /// 切换到下一个标签。
    pub next: Vec<String>,
    /// 切换到上一个标签。
    pub previous: Vec<String>,
    /// 切换到第一个标签。
    pub first: Vec<String>,
    /// 切换到最后一个标签。
    pub last: Vec<String>,
    /// 向左移动标签。
    pub move_left: Vec<String>,
    /// 向右移动标签。
    pub move_right: Vec<String>,
    /// 激活标签。
    pub activate: Vec<String>,
    /// 关闭标签。
    pub close: Vec<String>,
    /// 打开右键菜单。
    pub menu: Vec<String>,
}

impl Default for DockKeys {
    fn default() -> Self {
        Self {
            next: vec!["ArrowRight".into()],
            previous: vec!["ArrowLeft".into()],
            first: vec!["Home".into()],
            last: vec!["End".into()],
            move_left: vec!["Ctrl+Shift+ArrowLeft".into()],
            move_right: vec!["Ctrl+Shift+ArrowRight".into()],
            activate: vec!["Enter".into(), "Space".into()],
            close: vec!["Delete".into()],
            menu: vec!["ContextMenu".into(), "Shift+F10".into()],
        }
    }
}

impl DockKeys {
    /// 匹配键盘事件对应的标签动作。
    pub fn action_of(&self, event: &KeyEvent) -> Option<DockKeyAction> {
        let apple = conventions().primary_modifier == Modifiers::SUPER;
        let table: [(DockKeyAction, &[String]); 9] = [
            (DockKeyAction::MoveLeft, &self.move_left),
            (DockKeyAction::MoveRight, &self.move_right),
            (DockKeyAction::Next, &self.next),
            (DockKeyAction::Previous, &self.previous),
            (DockKeyAction::First, &self.first),
            (DockKeyAction::Last, &self.last),
            (DockKeyAction::Activate, &self.activate),
            (DockKeyAction::Close, &self.close),
            (DockKeyAction::Menu, &self.menu),
        ];
        for (action, bindings) in table {
            if bindings.iter().any(|spec| matches_key(event, spec, apple)) {
                return Some(action);
            }
        }
        None
    }
}

/// 判断一次键盘事件是否命中快捷键字符串（如 `"Ctrl+Shift+ArrowLeft"`、`"Mod+W"`）。
fn matches_key(event: &KeyEvent, spec: &str, apple: bool) -> bool {
    let mut parts: Vec<&str> = spec.split('+').collect();
    let Some(key_name) = parts.pop().filter(|s| !s.is_empty()) else {
        return false;
    };
    let mut want_ctrl = false;
    let mut want_shift = false;
    let mut want_alt = false;
    let mut want_meta = false;
    for raw in parts {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => want_ctrl = true,
            "shift" => want_shift = true,
            "alt" | "option" => want_alt = true,
            "meta" | "super" | "cmd" | "command" => want_meta = true,
            "mod" | "cmdorctrl" => {
                if apple {
                    want_meta = true;
                } else {
                    want_ctrl = true;
                }
            }
            _ => return false,
        }
    }

    if event.modifiers.has_control() != want_ctrl
        || event.modifiers.has_shift() != want_shift
        || event.modifiers.has_alt() != want_alt
        || event.modifiers.has_super() != want_meta
    {
        return false;
    }

    match &event.key {
        Key::Character(ch) => {
            if key_name.eq_ignore_ascii_case("Space") {
                ch == " "
            } else {
                ch.eq_ignore_ascii_case(key_name)
            }
        }
        Key::Named(named) => matches!(
            (key_name, named),
            ("ArrowRight", NamedKey::ArrowRight)
                | ("ArrowLeft", NamedKey::ArrowLeft)
                | ("ArrowUp", NamedKey::ArrowUp)
                | ("ArrowDown", NamedKey::ArrowDown)
                | ("Home", NamedKey::Home)
                | ("End", NamedKey::End)
                | ("Enter", NamedKey::Enter)
                | ("Space", NamedKey::Space)
                | ("Delete", NamedKey::Delete)
                | ("Backspace", NamedKey::Backspace)
                | ("Escape", NamedKey::Escape)
                | ("Tab", NamedKey::Tab)
                | ("ContextMenu", NamedKey::ContextMenu)
                | ("F10", NamedKey::F10)
        ),
        _ => false,
    }
}

/// 拖拽的手感与动效。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragOptions {
    /// 标签拉离本组标签栏多少像素后脱离标签栏（默认 `28.0`）。
    pub tear_out: f32,
    /// 停靠到组一侧时边缘区域占组的比例（默认 `0.25`）。
    pub edge: f32,
    /// 贴着整个工作台外缘多少像素内整边停靠（默认 `16.0`）。
    pub rim: f32,
    /// 拖出整个主窗口多少像素后变成跟手的独立系统窗口（默认 `24.0`；回到窗口里即收回）。
    pub popout_margin: f32,
    /// 拖放预览框与插入竖线移动的过渡时长（默认 `ms(120)`；`Duration::ZERO` 关闭动画）。
    pub motion: Duration,
}

impl Default for DragOptions {
    fn default() -> Self {
        Self { tear_out: TEAR_OUT, edge: EDGE_SHARE, rim: ROOT_RIM, popout_margin: 24.0, motion: ms(120) }
    }
}

impl DragOptions {
    /// 默认手感。
    pub fn new() -> Self {
        Self::default()
    }

    /// 拉离标签栏多少像素后脱离标签栏。
    pub fn tear_out(mut self, px: impl Number) -> Self {
        self.tear_out = px.to_f32().max(0.0);
        self
    }

    /// 停靠到组一侧时边缘区域占组的比例（`0.05` 到 `0.5`）。
    pub fn edge(mut self, share: f32) -> Self {
        self.edge = share.clamp(0.05, 0.5);
        self
    }

    /// 贴着工作台外缘多少像素内整边停靠。
    pub fn rim(mut self, px: impl Number) -> Self {
        self.rim = px.to_f32().max(0.0);
        self
    }

    /// 拖出整个主窗口多少像素后变成独立系统窗口。
    pub fn popout_margin(mut self, px: impl Number) -> Self {
        self.popout_margin = px.to_f32().max(0.0);
        self
    }

    /// 预览框与插入竖线的过渡时长（`Duration::ZERO` 关闭动画）。
    pub fn motion(mut self, motion: Duration) -> Self {
        self.motion = motion;
        self
    }
}

/// 浮动窗口的尺寸与外框。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FloatingOptions {
    /// 从网格浮出时的默认最大宽度（默认 `420.0`）。
    pub width: f32,
    /// 从网格浮出时的默认最大高度（默认 `360.0`）。
    pub height: f32,
    /// 浮动窗口允许缩到的最小宽度（默认 `180.0`）。
    pub min_width: f32,
    /// 浮动窗口允许缩到的最小高度（默认 `120.0`）。
    pub min_height: f32,
    /// 是否画外边框（默认 `false`：只用圆角与柔和阴影；`true` 加一圈细描边）。
    pub bordered: bool,
    /// 开启外边框时的描边宽度（逻辑像素，默认 `1.0`）。
    pub border_width: f32,
}

impl Default for FloatingOptions {
    fn default() -> Self {
        Self { width: 420.0, height: 360.0, min_width: 180.0, min_height: 120.0, bordered: false, border_width: 1.0 }
    }
}

impl FloatingOptions {
    /// 创建默认浮动窗口设置（无外边框、柔和阴影）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置浮出时的默认最大宽高。
    pub fn size(mut self, width: impl Number, height: impl Number) -> Self {
        self.width = width.to_f32().max(self.min_width);
        self.height = height.to_f32().max(self.min_height);
        self
    }

    /// 设置浮动窗口允许缩到的最小宽高。
    pub fn min_size(mut self, min_width: impl Number, min_height: impl Number) -> Self {
        self.min_width = min_width.to_f32().max(120.0);
        self.min_height = min_height.to_f32().max(80.0);
        self
    }

    /// 是否画外边框（默认不画，只靠阴影区分层次）。
    pub fn bordered(mut self, bordered: bool) -> Self {
        self.bordered = bordered;
        self
    }

    /// 外边框宽度（大于 0 时同时打开外边框）。
    pub fn border_width(mut self, width: impl Number) -> Self {
        let width = width.to_f32();
        self.bordered = width > 0.0;
        self.border_width = width.max(0.0);
        self
    }
}

/// 工作台界面上的文字（菜单项、按钮提示、空状态），内置 [`DockTexts::chinese`]（默认）与 [`DockTexts::english`]。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockTexts {
    /// 关闭当前标签。
    pub close: String,
    /// 关闭同组其他标签。
    pub close_others: String,
    /// 关闭右侧标签。
    pub close_right: String,
    /// 关闭同组全部标签。
    pub close_all: String,
    /// 关闭整组。
    pub close_group: String,
    /// 浮动。
    pub float: String,
    /// 停靠回主网格。
    pub dock: String,
    /// 弹出到独立窗口。
    pub popout: String,
    /// 最大化。
    pub maximize: String,
    /// 还原。
    pub restore: String,
    /// 隐藏组。
    pub hide: String,
    /// 向右拆分。
    pub split_right: String,
    /// 向下拆分。
    pub split_down: String,
    /// 全部标签下拉菜单提示。
    pub more_tabs: String,
    /// 空工作台默认提示文案。
    pub empty_text: String,
    /// 独立弹出系统窗口无活跃面板标题时的默认窗口标题。
    pub popout_window_title: String,
}

impl Default for DockTexts {
    fn default() -> Self {
        Self::chinese()
    }
}

impl DockTexts {
    /// 简体中文（默认）。
    pub fn chinese() -> Self {
        Self {
            close: "关闭".into(),
            close_others: "关闭其他".into(),
            close_right: "关闭右侧".into(),
            close_all: "全部关闭".into(),
            close_group: "关闭整组".into(),
            float: "浮动".into(),
            dock: "停靠回主区".into(),
            popout: "在新窗口中打开".into(),
            maximize: "最大化".into(),
            restore: "还原".into(),
            hide: "隐藏面板组".into(),
            split_right: "向右拆分".into(),
            split_down: "向下拆分".into(),
            more_tabs: "全部标签".into(),
            empty_text: "工作台为空，拖入或打开面板以开始".into(),
            popout_window_title: "工作台窗口".into(),
        }
    }

    /// 英文。
    pub fn english() -> Self {
        Self {
            close: "Close".into(),
            close_others: "Close others".into(),
            close_right: "Close to the right".into(),
            close_all: "Close all".into(),
            close_group: "Close group".into(),
            float: "Float".into(),
            dock: "Dock".into(),
            popout: "Open in new window".into(),
            maximize: "Maximize".into(),
            restore: "Restore".into(),
            hide: "Hide".into(),
            split_right: "Split right".into(),
            split_down: "Split down".into(),
            more_tabs: "More tabs".into(),
            empty_text: "Workbench is empty".into(),
            popout_window_title: "Workspace Window".into(),
        }
    }
}

/// 创建 [`Dock`](crate::Dock) 控制器时的配置项（全部支持链式覆盖）。
#[derive(Clone, Debug, PartialEq)]
pub struct DockOptions {
    /// 尺寸与结构间距约束。
    pub limits: DockLimits,
    /// 停靠新列/行时的首选像素宽/高（最多占目标区一半，默认 `300.0`）。
    pub dock_size: f32,
    /// 面板默认渲染保活策略（默认 [`RenderMode::Always`]）。
    pub render_mode: RenderMode,
    /// 标签栏位置（默认 [`TabPosition::Top`]）。
    pub tab_position: TabPosition,
    /// 竖向标签栏（[`TabPosition::Left`] / [`TabPosition::Right`]）的宽度（逻辑像素，默认 `140.0`）。
    pub vertical_tab_width: f32,
    /// 标签页视觉形态（默认 [`TabStyle::Pill`]，胶囊浮片）。
    pub tab_style: TabStyle,
    /// 网格与独立窗口内面板组卡片圆角（逻辑像素，`None` 时自动跟随当前主题的面板圆角 `metrics.panel_radius`；设 `Some(0.0)` 为直角平铺）。
    pub group_radius: Option<f32>,
    /// 面板组卡片外描边宽度（逻辑像素，默认 `0.0` 不画描边；需显式线框时可设为 `1.0`）。
    pub group_border_width: f32,
    /// 标签关闭按钮位置（默认 [`TabCloseMode::End`]）。
    pub tab_close: TabCloseMode,
    /// 单标签主网格组是否隐藏标题栏（默认 [`SingleTabHeader::Show`]）。
    pub single_tab_header: SingleTabHeader,
    /// 组标题栏内置按钮列表与顺序（默认 `[Overflow, Maximize, Float]`）。
    pub group_buttons: Vec<GroupButton>,
    /// 组标题栏右侧操作区的显隐策略（默认 [`GroupActionsVisibility::Auto`]：悬停或活动组才显现）。
    pub group_actions_visibility: GroupActionsVisibility,
    /// 标签列表下拉按钮 `▾` 是否常驻（默认 `false`：只在标签超出标签栏宽度时出现）。
    pub overflow_pinned: bool,
    /// 是否允许弹出独立系统窗口（默认 `true`）。
    pub allows_popouts: bool,
    /// 是否锁定全局布局（默认 `false`；锁定后屏蔽拖拽、缩放、关闭与拆分等结构变更，仅保留标签切换与面板内容交互）。
    pub locked: bool,
    /// 双击标题栏的行为（默认 [`DoubleClickAction::Maximize`]）。
    pub double_click: DoubleClickAction,
    /// 最大可撤销步数（默认 `50`，`0` 为关闭历史记录）。
    pub history_limit: usize,
    /// 拖拽的手感与动效。
    pub drag: DragOptions,
    /// 浮动窗口的尺寸与外框。
    pub floating: FloatingOptions,
    /// 界面上的文字。
    pub texts: DockTexts,
    /// 聚焦标签快捷键映射。
    pub keys: DockKeys,
}

impl Default for DockOptions {
    fn default() -> Self {
        Self {
            limits: DockLimits::default(),
            dock_size: 300.0,
            render_mode: RenderMode::Always,
            tab_position: TabPosition::Top,
            vertical_tab_width: DEFAULT_VERTICAL_TAB_WIDTH,
            tab_style: TabStyle::Pill,
            group_radius: None,
            group_border_width: 0.0,
            tab_close: TabCloseMode::End,
            single_tab_header: SingleTabHeader::Show,
            group_buttons: vec![GroupButton::Overflow, GroupButton::Maximize, GroupButton::Float],
            group_actions_visibility: GroupActionsVisibility::Auto,
            overflow_pinned: false,
            allows_popouts: true,
            locked: false,
            double_click: DoubleClickAction::Maximize,
            history_limit: 50,
            drag: DragOptions::default(),
            floating: FloatingOptions::default(),
            texts: DockTexts::default(),
            keys: DockKeys::default(),
        }
    }
}

impl DockOptions {
    /// 创建默认配置（紧凑浮岛卡纸预设，等价于 [`DockOptions::islands`]）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 浮岛卡纸预设：紧凑 `2px` 呼吸缝、无描边圆角卡片（圆角随当前主题圆弧联动）与轻量胶囊标签。
    pub fn islands() -> Self {
        Self::default()
    }

    /// 极简线性预设：无外留白、`1px` 发丝线分割、直角铺满与极简下划线标签。
    pub fn hairline() -> Self {
        Self::default()
            .gap(1.0)
            .padding(0.0)
            .header_height(32.0)
            .group_radius(0.0)
            .group_border_width(0.0)
            .tab_style(TabStyle::Underline)
    }

    /// 柔和连接预设：无外留白、`1px` 细线分割与连接式标签栏。
    pub fn attached() -> Self {
        Self::default()
            .gap(1.0)
            .padding(0.0)
            .header_height(32.0)
            .group_radius(0.0)
            .group_border_width(0.0)
            .tab_style(TabStyle::Attached)
    }

    /// 设置面板默认最小宽高。
    pub fn min_size(mut self, px: impl Number) -> Self {
        self.limits.min_size = px.to_f32().max(24.0);
        self
    }

    /// 设置标签栏高度。
    pub fn header_height(mut self, px: impl Number) -> Self {
        self.limits.header_height = px.to_f32().max(22.0);
        self
    }

    /// 设置相邻组之间缝隙宽度（`1.0` 为传统细线，`2.0` 为默认浮岛呼吸缝）。
    pub fn gap(mut self, px: impl Number) -> Self {
        self.limits.gap = px.to_f32().max(0.0);
        self
    }

    /// 设置网格最外圈留白（逻辑像素，`0` 为贴边铺满）：传单个数字（如 `0` / `2.0`）时四边一致，[`DockInsets::new`] 按上、右、下、左分别给。
    pub fn padding(mut self, padding: impl Into<DockInsets>) -> Self {
        self.limits.padding = padding.into().non_negative();
        self
    }

    /// 面板组是否画成一张张分开的卡片（浮岛风格，圆角随主题或显式大于 `0`，或开启了卡片描边）：卡片之间的缝露出底色，分隔条平时不画线。
    pub fn is_separate_cards(&self) -> bool {
        self.group_radius.is_none_or(|r| r > 0.0) || self.group_border_width > 0.0
    }

    /// 解析当前面板组卡片的实际圆角（逻辑像素）：未显式指定时跟随当前主题的面板圆角 `metrics.panel_radius`，与内缩 `4px` 的胶囊标签严格同心。
    pub fn resolved_group_radius(&self, metrics: &aureole::theme::Metrics) -> f32 {
        match self.group_radius {
            Some(r) => r.max(0.0),
            None => crate::parts::theme_group_radius(metrics),
        }
    }

    /// 显式指定网格与独立窗内面板组卡片圆角（`0.0` 为直角）；默认 `None` 自动跟随主题面板圆角。
    pub fn group_radius(mut self, px: impl Number) -> Self {
        self.group_radius = Some(px.to_f32().max(0.0));
        self
    }

    /// 恢复网格与独立窗内面板组卡片圆角自动跟随当前主题的 `metrics.panel_radius`。
    pub fn group_radius_auto(mut self) -> Self {
        self.group_radius = None;
        self
    }

    /// 设置面板组卡片外描边宽度（`0.0` 为无描边）。
    pub fn group_border_width(mut self, px: impl Number) -> Self {
        self.group_border_width = px.to_f32().max(0.0);
        self
    }

    /// 设置标签页视觉形态（胶囊浮片 / 极简下划线 / 柔和连接 / 弧角曲面）。
    pub fn tab_style(mut self, style: TabStyle) -> Self {
        self.tab_style = style;
        self
    }

    /// 设置停靠新列/行时的首选像素宽/高。
    pub fn dock_size(mut self, px: impl Number) -> Self {
        self.dock_size = px.to_f32().max(60.0);
        self
    }

    /// 设置默认渲染保活策略。
    pub fn render_mode(mut self, mode: RenderMode) -> Self {
        self.render_mode = mode;
        self
    }

    /// 设置标签栏位置（上 / 下 / 左 / 右）。
    pub fn tab_position(mut self, pos: TabPosition) -> Self {
        self.tab_position = pos;
        self
    }

    /// 设置竖向标签栏宽度（逻辑像素，默认 `140.0`）。
    pub fn vertical_tab_width(mut self, px: impl Number) -> Self {
        self.vertical_tab_width = px.to_f32().max(48.0);
        self
    }

    /// 当前标签栏在其占用轴上的厚度：上/下标签栏为 `limits.header_height`，左/右竖向标签栏为 `vertical_tab_width`。
    pub fn tab_bar_extent(&self) -> f32 {
        if self.tab_position.is_vertical() { self.vertical_tab_width } else { self.limits.header_height }
    }

    /// 设置标签关闭按钮位置。
    pub fn tab_close(mut self, mode: TabCloseMode) -> Self {
        self.tab_close = mode;
        self
    }

    /// 设置单标签主网格组是否隐藏标题栏。
    pub fn single_tab_header(mut self, mode: SingleTabHeader) -> Self {
        self.single_tab_header = mode;
        self
    }

    /// 自定义组标题栏内置按钮列表。
    pub fn group_buttons(mut self, buttons: impl Into<Vec<GroupButton>>) -> Self {
        self.group_buttons = buttons.into();
        self
    }

    /// 是否允许弹出独立系统窗口。
    pub fn allows_popouts(mut self, allows: bool) -> Self {
        self.allows_popouts = allows;
        self
    }

    /// 设置是否锁定全局布局（禁止拖拽、分隔条缩放、关闭与拆分等结构变更）。
    pub fn locked(mut self, locked: bool) -> Self {
        self.locked = locked;
        self
    }

    /// 设置双击标题栏行为。
    pub fn double_click(mut self, action: DoubleClickAction) -> Self {
        self.double_click = action;
        self
    }

    /// 设置可撤销步数上限。
    pub fn history_limit(mut self, limit: usize) -> Self {
        self.history_limit = limit;
        self
    }

    /// 拖拽的手感与动效。
    pub fn drag(mut self, drag: DragOptions) -> Self {
        self.drag = drag;
        self
    }

    /// 浮动窗口的尺寸与外框。
    pub fn floating(mut self, floating: FloatingOptions) -> Self {
        self.floating = floating;
        self
    }

    /// 设置组标题栏右侧操作区显隐策略（默认 [`GroupActionsVisibility::Auto`]）。
    pub fn group_actions_visibility(mut self, visibility: GroupActionsVisibility) -> Self {
        self.group_actions_visibility = visibility;
        self
    }

    /// 标签列表下拉按钮 `▾` 是否常驻（默认只在标签超出标签栏宽度时出现）。
    pub fn overflow_pinned(mut self, pinned: bool) -> Self {
        self.overflow_pinned = pinned;
        self
    }

    /// 界面上的文字。
    pub fn texts(mut self, texts: DockTexts) -> Self {
        self.texts = texts;
        self
    }

    /// 设置快捷键映射。
    pub fn keys(mut self, keys: DockKeys) -> Self {
        self.keys = keys;
        self
    }
}

/// 面板跨组或跨位置（网格 / 浮动 / 弹出）移动事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelMove {
    /// 被移动的面板 ID。
    pub panel: String,
    /// 原所在组 ID。
    pub from_group: String,
    /// 原所在位置类型。
    pub from_location: GroupLocation,
    /// 新所在组 ID。
    pub to_group: String,
    /// 新所在位置类型。
    pub to_location: GroupLocation,
}

/// 拖放合法性校验回调（`can_drop`）收到的上下文。
#[derive(Clone, Debug)]
pub struct DropContext<'a> {
    /// 正在拖动的面板列表（单标签为 1 个，整组为组内全部，外部拖入为新建面板）。
    pub panels: &'a [PanelState],
    /// 来源组 ID；外部拖入时为 `None`。
    pub source_group: Option<&'a str>,
    /// 即将落下的目标位置。
    pub target: &'a DockPlacement,
    /// 当前布局快照。
    pub layout: &'a LayoutState,
}

/// 右键上下文菜单回调收到的触发目标上下文。
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum DockMenuContext {
    /// 在单个标签上打开菜单。
    Tab {
        /// 标签对应的面板 ID。
        panel_id: String,
        /// 标签所属组 ID。
        group_id: String,
    },
    /// 在组标题栏空白处打开菜单。
    Group {
        /// 组 ID。
        group_id: String,
    },
}
