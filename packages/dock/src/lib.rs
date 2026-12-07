//! Aureole 的工作台停靠布局包：面向 IDE、交易终端、监控台与创意工具的完整多面板停靠系统。
//!
//! 全部建在门面 `aureole` 与官方组件包 `aureole-kit` 的公开接口上，零第三方运行时依赖：
//!
//! - **纯数据与纯函数内核**（[`model`]、[`ops`]、[`constraints`]、[`geometry`]、[`solver`]、[`workspaces`]、[`codec`]）：
//!   分割树、浮动组、弹出窗口组与面板表全是可比较的纯数据，支持离线预排布局、多工作区切换与零依赖 JSON 持久化；
//! - **无头交互层**（[`interaction`] 与 [`Dock`] 的公开宿主/手势方法）：
//!   拖放会话状态机、跨窗落点命中、标签滑行换位、拖出成窗、分隔条拖动、浮动窗八向缩放、快捷键分发与默认菜单全部不依赖 [`DockView`]，
//!   默认视图与自定义工作台界面共享同一套交互内核；
//! - **响应式控制器与细粒度保活**（[`Dock`]、[`PanelHandle`]、[`GroupHandle`]）：
//!   在 [`RenderMode::Always`] 下采用扁平槽位挂载，面板在跨组拖动、拆分、浮动与停靠回主网格时**不销毁、不重建**，
//!   输入框光标、滚动位置与内部状态全程保留；
//! - **三层定制开箱即用视图**（[`DockView`] 与 [`parts`]）：
//!   支持通过 [`parts`] 全局换肤、通过 [`DockView`] 实例级 `*_style(&Style)` 与插槽局部定制，或基于 [`interaction`] 完全自绘界面。
//!
//! ```no_run
//! use aureole::prelude::*;
//! use aureole_dock::prelude::*;
//!
//! let dock = Dock::new(DockOptions::new());
//! dock.add_panel(PanelState::new("editor", "code", "main.rs"), None);
//! dock.add_panel(
//!     PanelState::new("term", "terminal", "终端").keeps_size(true).min_height(120.0),
//!     Some(DockPlacement::beside_panel("editor", DockSide::Bottom).share(0.28)),
//! );
//!
//! let view = dock_view(dock, |panel| {
//!     column().padding(12).child(text(move || format!("面板：{}", panel.title())))
//! });
//! ```

#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

pub mod codec;
pub mod constraints;
mod controller;
mod drag;
pub mod geometry;
pub mod history;
pub mod interaction;
mod menus;
pub mod model;
pub mod options;
pub mod ops;
pub mod parts;
pub mod solver;
mod view;
pub mod workspaces;

pub use codec::{
    CodecError, layout_from_json, layout_from_json_with, layout_to_json, layout_to_json_pretty, param_from_json, param_to_json,
    param_to_json_pretty, workspaces_from_json, workspaces_to_json,
};
pub use constraints::{DockInsets, DockLimits};
pub use controller::{Dock, DockListener, GroupHandle, PanelHandle};
pub use drag::DockDragSourceExt;
pub use history::History;
pub use interaction::{DockKeyAction, DragCarrier, DragSnapshot, DragSubject, DropTarget, ResizeEdge, Surface};
pub use model::{
    DockPlacement, DockRect, DockSide, DockSize, FloatingGroup, GroupLocation, GroupNode, LAYOUT_VERSION, LayoutNode, LayoutState,
    PanelPatch, PanelRelation, PanelState, ParamValue, PopoutWindow, RenderMode, SplitDirection, SplitNode, new_id,
};
pub use options::{
    DockKeys, DockMenuContext, DockOptions, DockTexts, DoubleClickAction, DragOptions, DropContext, FloatingOptions, GroupActionsVisibility,
    GroupButton, PanelMove, SingleTabHeader, TabCloseMode, TabPosition, TabStyle,
};
pub use solver::{GridSolution, SolvedGroup, SolvedSash, SolvedSplit};
pub use view::{DockView, dock_view};
pub use workspaces::{Workspace, Workspaces};

/// 常用工作台停靠类型一次导入（与 `aureole::prelude::*`、`aureole_kit::prelude::*` 无重名冲突）。
pub mod prelude {
    pub use crate::{
        Dock, DockDragSourceExt, DockInsets, DockKeyAction, DockKeys, DockLimits, DockListener, DockMenuContext, DockOptions, DockPlacement,
        DockRect, DockSide, DockSize, DockTexts, DockView, DoubleClickAction, DragCarrier, DragOptions, DragSnapshot, DragSubject, DropContext,
        DropTarget, FloatingGroup, FloatingOptions, GroupActionsVisibility, GroupButton, GroupHandle, GroupLocation, GroupNode, LayoutNode,
        LayoutState, PanelHandle, PanelMove, PanelPatch, PanelRelation, PanelState, ParamValue, PopoutWindow, RenderMode, ResizeEdge,
        SingleTabHeader, SplitDirection, SplitNode, Surface, TabCloseMode, TabPosition, TabStyle, Workspace, Workspaces, dock_view,
    };
}
