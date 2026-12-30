//! Aureole 的组件包：一行样式都不用写，就能搭出设置、工具、笔记这类应用。
//!
//! 基础控件（按钮、输入框、下拉……）在框架里；这里是搭应用的骨架和常用的交互：
//!
//! | 组件 | 写法 |
//! |---|---|
//! | 应用外壳：侧栏（能藏起来、拖边改宽）+ 内容区 | [`shell`]`(选中).item(..).section(..).footer(..).content(\|页\| ..)` |
//! | 窗口顶上的标题栏与可复用窗口三键（单独一条或 `.integrated(true)` 一体，`.icon(..)` 放图标；均可独立构建） | `shell(..).top_bar(`[`top_bar`]`("标题").integrated(true).leading(..).trailing(..))`、[`window_controls`]`()` |
//! | 窗口底部的状态栏（放分支、同步状态、编码等） | `shell(..).status_bar(`[`status_bar`]`().leading(`[`status_item`]`("已同步").dot(`[`Tone::Success`]`)))` |
//! | 面包屑路径导航（超长自动折叠为 `…` 菜单） | [`breadcrumb`]`().items(["工作区", "项目", "src"], \|i\| ..)` |
//! | 可拖动分栏（左右或 `.direction(Direction::Column)` 上下，支持嵌套多栏） | [`split`]`(左栏, 右栏).initial(280).min(180)` |
//! | 页面：标题、说明、右上角的动作、滚动的内容、底部的动作条 | [`page`]`("外观").note(..).action(..).child(..).actions(..)` |
//! | 设置分组、设置的一行 | [`group`]`("常规").row(`[`setting`]`("语言").note(..).control(..))` |
//! | 底部的动作：确认、取消按平台的顺序摆 | [`actions`]`().extra(..).confirm("保存", ..).cancel("取消", ..)` |
//! | 按钮的变体 | `button("保存").primary()`、`.danger()`、`.danger_primary()`（[`ButtonVariant`]） |
//! | 列表、列表的一行、空状态（`.virtualized(true)` 开虚拟滚动） | [`list`]`(条目, 键, \|条目\| `[`list_row`]`(..))`、`.empty(\|\| `[`empty`]`(..))` |
//! | 标签页（支持 `.tab_view(..)` 自定义标签） | [`tabs`]`(选中).tab(值, "名字")` |
//! | 步骤条（横向或 `.direction(Direction::Column)` 纵向，支持出错态与回退） | [`stepper`]`(当前步).step("连接").step(`[`step`]`("配置").note(..))` |
//! | 对话框、自定义模态框、富轻提示 | [`confirm`]`(..).show()`、[`prompt`]`(..).show()`、[`dialog`]`("导出").content(\|d\| `[`sheet`]`()..).show()`、[`toast`]`("已保存")`、[`Toast`]`::success(..).action(..).show()` |
//! | 可搜索组合框、多选下拉与标签输入 | [`combobox`]`(选中, 选项)`、[`multi_select`]`(已选, 选项)`、[`tag_input`]`(标签信号)` |
//! | 贴底虚拟消息流与自适应多行输入栏 | [`message_feed`]`(消息, 键, \|m\| ..)`、[`composer`]`(草稿).streaming(信号).on_submit(..)` |
//! | 气泡面板（锚点自定义卡片） | `button("筛选").popover(\|p\| ..)`、`.popover_with(`[`popover`]`(\|p\| ..).width(260))`（[`PopoverExt`]） |
//! | 快捷键胶囊与快捷键录入框 | [`kbd`]`("CmdOrCtrl+K")`、[`shortcut_field`]`(信号)` |
//! | 文字角色 | [`title`]、[`heading`]、[`body`]、[`muted`]、[`caption`] |
//! | Markdown 视图与独立代码块（零依赖，支持流式增量更新与代码复制） | [`markdown`](fn@markdown)`(源码).on_link_click(\|url\| ..)`、[`code_block`]`("json", 内容)` |
//! | 工具栏、图标按钮、搜索框 | [`toolbar`]`().child(`[`icon_button`]`(图标, "刷新")).separator().spacer().child(`[`search_field`]`(文字))` |
//! | 头像、徽标、标签、数字滚动 | [`avatar`]`("梨茶")`、[`badge`]`("3")`、[`tag`]`("已完成").tone(`[`Tone::Success`]`)`、[`rolling_number`]`(\|\| format!("{:.1}", n.get()))` |
//! | 折叠面板 | [`collapsible`]`("高级").note(..).content(\|\| ..)` |
//! | 分页 | [`pagination`]`(当前页, \|\| 总页数)` |
//! | 加载中 | [`spinner`]、[`loading`]`("正在加载")`、[`skeleton`]、[`skeleton_text`]`(3)` |
//! | 提示横幅 | [`page`]`(..).banner(`[`banner`]`("有新版本").action("更新", ..).open(信号))` |
//! | 表单：必填、规则、提交时标出所有的错 | `let f = `[`form`]`(); f.field("邮箱", 值).required().validate(\|v\| ..).control(text_field)`、`f.submit(\|\| ..)` |
//! | 侧边抽屉 | [`drawer`]`("编辑资料").content(\|d\| `[`sheet`]`().child(..).actions(..)).show()` |
//! | 多选列表、批量动作 | [`check_list`]`(条目, 键, 选中, \|条目\| `[`list_row`]`(..))`、`page(..).selection(`[`selection_bar`]`(选中).danger("删除", ..))` |
//! | 拖动排序的列表 | [`sortable`]`(信号, 键, \|条目\| `[`list_row`]`(..)).on_reorder(..)` |
//! | 树（下级可以现取） | [`tree`]`(最上层, 键, \|条目\| `[`tree_row`]`(..)).children(\|条目\| ..).selected(信号)` |
//! | 命令面板（⌘K） | [`commands`]`(\|\| vec![`[`command`]`("新建笔记", ..).shortcut("CmdOrCtrl+N")])` |
//! | 图标（图标包 `aureole-icons`，两千多个） | [`icons`]`::bell()`、`icon_button(icons::refresh_cw(), "刷新")`、[`icon_toggle`]`(icons::star(), "收藏", 信号)` |
//! | 菜单 | `button("更多").menu(`[`menu`]`().item(..).separator().danger(..))`、`.context_menu(\|\| menu()..)`（[`MenuExt`]） |
//!
//! ```no_run
//! use aureole::prelude::*;
//! use aureole_kit::prelude::*;
//!
//! #[derive(Clone, Copy, PartialEq)]
//! enum Page { General, About }
//!
//! let current = signal(Page::General);
//! let launch = signal(true);
//! App::new(move || {
//!     shell(current)
//!         .item(Page::General, "常规", icons::settings())
//!         .item(Page::About, "关于", icons::info())
//!         .content(move |p| match p {
//!             Page::General => page("常规").child(group("行为").row(setting("开机时启动").control(switch(launch)))).build(),
//!             Page::About => page("关于").child(body("一个安静的应用。")).build(),
//!         })
//! })
//! .run();
//! ```
//!
//! - **样子全在外观里**：组件的每一块是一个部位（[`parts`]），默认的样子按外观的尺寸建、颜色读调色板。
//!   装外观包（`aureole_theme::Look`）组件跟着换；要改某一块就在外观里改部位，或者在组件上用元素的方法。
//! - **动效**：侧栏滑进滑出、标签换了下面那条滑过去、换页淡入、对话框弹出、轻提示上下滑。系统打开"减少动态效果"时都不动。
//!   基础控件没有内置动画，组件包有：它们是应用的结构，动起来更容易看懂发生了什么。
//! - **只用框架的公开接口**写成：第三方的组件包能做到的，这里一样不多。
//! - 对话框、轻提示显示在应用外壳里；不用外壳时，把根元素包进 [`host`]。

/// 给构建器加上元素的方法（[`aureole::prelude::ElementMethods`]），建好元素时按调用顺序叠上去。
/// 构建器需要 `after: crate::ElementCalls` 字段；根样式有特殊处理（如外框绑定内部焦点态）的组件可自定义固有 `style(&Style)` 覆写默认实现
macro_rules! element_methods {
    ([$($generics:tt)*] $ty:ty $(where $($where:tt)*)?) => {
        impl<$($generics)*> aureole::prelude::ElementMethods for $ty $(where $($where)*)? {
            fn element(mut self, f: impl FnOnce(aureole::Element) -> aureole::Element + 'static) -> Self {
                self.after.push(Box::new(f));
                self
            }
        }
    };
}

mod actions;
mod banner;
mod breadcrumb;
mod button;
mod check_list;
pub mod chord;
mod collapsible;
mod combobox;
mod composer;
mod cursor;
mod dialog;
mod drawer;
mod field;
mod glyphs;
mod group;
mod host;
mod list;
mod loading;
pub mod markdown;
mod menu;
mod message_feed;
mod mobile;
mod motion;
mod page;
mod pagination;
mod palette;
pub mod parts;
mod popover;
mod rolling_number;
pub mod search;
mod shell;
mod shortcut;
mod sortable;
mod split;
mod status;
mod status_bar;
mod stepper;
mod tabs;
mod tag_input;
mod text;
mod texts;
mod toast;
mod toolbar;
mod top_bar;
mod tree;
mod window;

pub use aureole_icons as icons;

pub use actions::{Actions, actions};
pub use banner::{Banner, BannerState, banner};
pub use breadcrumb::{Breadcrumb, BreadcrumbItem, BreadcrumbState, breadcrumb};
pub use button::ButtonVariant;
pub use check_list::{CheckList, CheckListState, SelectionBar, check_list, selection_bar};
pub use collapsible::{Collapsible, CollapsibleState, collapsible};
pub use combobox::{Combobox, ComboboxState, MultiSelect, MultiSelectState, SelectOption, combobox, multi_select};
pub use composer::{Composer, ComposerState, composer};
pub use dialog::{Confirm, Dialog, DialogHandle, Prompt, confirm, dialog, prompt};
pub use drawer::{Drawer, DrawerHandle, Sheet, drawer, sheet};
pub use field::{Field, FieldControl, FieldState, Fillable, Form, FormIssue, ValidationTrigger, field, form};
pub use group::{Group, Setting, group, setting};
pub use host::host;
pub use list::{Empty, List, ListRow, empty, list, list_row};
pub use loading::{loading, skeleton, skeleton_text, spinner};
pub use markdown::{CodeBlock, Markdown, code_block, markdown};
pub use menu::{Menu, MenuEntryKind, MenuExt, MenuItem, MenuState, menu, menu_item};
pub use message_feed::{MessageFeed, MessageFeedState, message_feed};
pub use page::{Page, page};
pub use pagination::{Pagination, PaginationState, pagination};
pub use palette::{Command, CommandMatch, CommandPaletteState, command, command_palette_view, commands, open_commands, recent_commands};
pub use popover::{Popover, PopoverExt, PopoverHandle, PopoverState, popover};
pub use rolling_number::{RollingNumber, rolling_number};
pub use shell::{Shell, ShellEntry, ShellState, shell};
pub use shortcut::{ShortcutField, ShortcutState, kbd, shortcut_field};
pub use sortable::{Sortable, sortable};
pub use split::{Split, SplitBackButton, SplitPane, SplitPrimary, SplitState, split, split_back_button};
pub use status::{Avatar, Badge, Tag, Tone, avatar, badge, tag};
pub use status_bar::{StatusBar, StatusItem, status_bar, status_item};
pub use stepper::{Step, StepInfo, StepStatus, Stepper, StepperState, step, stepper};
pub use tabs::{TabItem, Tabs, TabsState, tabs};
pub use tag_input::{TagInput, TagInputState, tag_input};
pub use text::{body, caption, heading, muted, title};
pub use texts::{KitTexts, kit_texts, set_kit_texts};
pub use toast::{Toast, ToastHandle, ToastPosition, ToastState, set_toast_position, toast, toast_position, toast_view};
pub use toolbar::{IconButton, SearchField, SearchState, Toolbar, icon_button, icon_toggle, search_field, toolbar};
pub use top_bar::{TopBar, TopBarItem, top_bar};
pub use tree::{Children, Tree, TreeNode, TreeRow, TreeState, tree, tree_row};
pub use window::{WindowControls, needs_window_controls, shell_window, window_controls};

/// 组件包一次导入（和 `aureole::prelude` 一起用）
pub mod prelude {
    pub use super::{
        Actions, Avatar, Badge, Banner, BannerState, Breadcrumb, BreadcrumbItem, BreadcrumbState, ButtonVariant, CheckList, CheckListState, Children, CodeBlock, Collapsible, CollapsibleState,
        Combobox, ComboboxState, Command, CommandMatch, CommandPaletteState, Composer, ComposerState, Confirm, Dialog, DialogHandle, Drawer, DrawerHandle, Empty, Field, FieldState, Form, FormIssue, ValidationTrigger, Group,
        IconButton, KitTexts, List, ListRow, Markdown, Menu, MenuEntryKind, MenuExt, MenuItem, MenuState, MessageFeed, MessageFeedState, MultiSelect, MultiSelectState, Page, Pagination,
        PaginationState, Popover, PopoverExt, PopoverHandle, PopoverState, Prompt, RollingNumber, SearchField, SearchState, SelectOption, SelectionBar, Setting, Sheet, Shell, ShellEntry, ShellState, ShortcutField,
        ShortcutState, Sortable, Split, SplitBackButton, SplitPane, SplitPrimary, SplitState, StatusBar, StatusItem, Step, StepInfo, StepStatus, Stepper, StepperState, TabItem, Tabs, TabsState, Tag, TagInput, TagInputState,
        Toast, ToastHandle, ToastPosition, ToastState, Tone, Toolbar, TopBar, Tree, TreeNode, TreeRow, TreeState, WindowControls, actions, avatar, badge, banner, body, breadcrumb, caption, check_list, code_block,
        collapsible, combobox, command, command_palette_view, commands, composer, confirm, dialog, drawer, empty, field, form, group, heading, host, icon_button, icon_toggle, icons, kbd, kit_texts,
        list, list_row, loading, markdown, menu, menu_item, message_feed, multi_select, muted, needs_window_controls, open_commands, page, pagination, popover, prompt, rolling_number,
        search_field, selection_bar, set_kit_texts, set_toast_position, setting, sheet, shell, shell_window, shortcut_field, skeleton, skeleton_text, sortable, spinner, split, split_back_button, status_bar, status_item, step, stepper,
        tabs, tag, tag_input, title, toast, toast_position, toast_view, toolbar, top_bar, tree, tree_row, window_controls,
    };
}

/// 文字或者绑定换成 `Prop<String>`
pub(crate) fn text_prop<S: Into<String> + 'static>(value: impl aureole::IntoProp<S>) -> aureole::Prop<String> {
    match value.into_prop() {
        aureole::Prop::Static(s) => aureole::Prop::Static(s.into()),
        aureole::Prop::Dynamic(f) => aureole::Prop::Dynamic(Box::new(move || f().into())),
    }
}

/// 记下来的元素方法，建好元素时按调用的顺序用上
pub(crate) type ElementCalls = Vec<Box<dyn FnOnce(aureole::Element) -> aureole::Element>>;

/// 把构建器记下来的元素方法按调用顺序叠到元素上
pub(crate) fn apply_after(el: aureole::Element, after: ElementCalls) -> aureole::Element {
    after.into_iter().fold(el, |el, f| f(el))
}

/// 能反复读的文字：放进会重建的内容、几个地方都要读它时用
pub(crate) type SharedText = std::rc::Rc<dyn Fn() -> String>;

/// 文字或者绑定换成能反复读的
pub(crate) fn shared_text<S: Into<String> + 'static>(value: impl aureole::IntoProp<S>) -> SharedText {
    match text_prop(value) {
        aureole::Prop::Static(s) => std::rc::Rc::new(move || s.clone()),
        aureole::Prop::Dynamic(f) => std::rc::Rc::from(f),
    }
}

/// 放在无头状态里的共享数据句柄（`Copy`，闭包捕获无需反复 `.clone()`；回调运行时不占借用）
pub(crate) struct Stored<T: 'static>(aureole::StoredValue<std::rc::Rc<T>>);

impl<T: 'static> Clone for Stored<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: 'static> Copy for Stored<T> {}

impl<T: 'static> Stored<T> {
    pub fn new(value: T) -> Self {
        Self(aureole::stored_value(std::rc::Rc::new(value)))
    }

    pub fn get(self) -> std::rc::Rc<T> {
        self.0.with(std::rc::Rc::clone)
    }

    pub fn try_get(self) -> Option<std::rc::Rc<T>> {
        self.0.try_with(std::rc::Rc::clone)
    }
}

/// 菜单、命令面板和标签条共用。缺少焦点时，向上从末项开始，向下从首项开始。
fn cycle_index(current: Option<usize>, delta: isize, len: usize) -> usize {
    debug_assert!(len > 0);
    let at = current.unwrap_or(if delta > 0 { len - 1 } else { 0 });
    (at + delta.rem_euclid(len as isize) as usize) % len
}
