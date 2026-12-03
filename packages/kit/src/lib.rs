//! Aureole 的组件包：一行样式都不用写，就能搭出设置、工具、笔记这类应用。
//!
//! 基础控件（按钮、输入框、下拉……）在框架里；这里是搭应用的骨架和常用的交互：
//!
//! | 组件 | 写法 |
//! |---|---|
//! | 应用外壳：侧栏（能藏起来）+ 内容区 | [`shell`]`(选中).item(..).section(..).footer(..).content(\|页\| ..)` |
//! | 窗口顶上单独的标题栏（不要它就是一体的） | `shell(..).top_bar(`[`top_bar`]`("标题").leading(..).trailing(..))` |
//! | 页面：标题、说明、右上角的动作、滚动的内容、底部的动作条 | [`page`]`("外观").note(..).action(..).child(..).actions(..)` |
//! | 设置分组、设置的一行 | [`group`]`("常规").row(`[`setting`]`("语言").note(..).control(..))` |
//! | 底部的动作：确认、取消按平台的顺序摆 | [`actions`]`().extra(..).confirm("保存", ..).cancel("取消", ..)` |
//! | 按钮的变体 | `button("保存").primary()`、`.danger()`、`.danger_primary()`（[`ButtonVariant`]） |
//! | 列表、列表的一行、空状态 | [`list`]`(条目, 键, \|条目\| `[`list_row`]`(..))`、`.empty(\|\| `[`empty`]`(..))` |
//! | 标签页 | [`tabs`]`(选中).tab(值, "名字")` |
//! | 对话框、轻提示 | [`confirm`]`(..).danger("清除").on_confirm(..).show()`、[`prompt`]`(..)`、[`toast`]`("已保存")` |
//! | 文字角色 | [`title`]、[`heading`]、[`body`]、[`muted`]、[`caption`] |
//! | 工具栏、图标按钮、搜索框 | [`toolbar`]`().child(`[`icon_button`]`(图标, "刷新")).separator().spacer().child(`[`search_field`]`(文字))` |
//! | 头像、徽标、标签 | [`avatar`]`("梨茶")`、[`badge`]`("3")`、[`tag`]`("已完成").tone(`[`Tone::Success`]`)` |
//! | 折叠面板 | [`collapsible`]`("高级").note(..).content(\|\| ..)` |
//! | 分页 | [`pagination`]`(当前页, \|\| 总页数)` |
//! | 加载中 | [`spinner`]、[`loading`]`("正在加载")`、[`skeleton`]、[`skeleton_text`]`(3)` |
//! | 提示横幅 | [`page`]`(..).banner(`[`banner`]`("有新版本").action("更新", ..).open(信号))` |
//! | 表单：必填、规则、提交时标出所有的错 | `let f = `[`form`]`(); f.field("邮箱").required(值).error(\|\| ..).control(..)`、`f.submit(\|\| ..)` |
//! | 侧边抽屉 | [`drawer`]`("编辑资料").content(\|d\| `[`panel`]`().child(..).actions(..)).show()` |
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

mod actions;
mod banner;
mod button;
mod check_list;
mod chord;
mod collapsible;
mod cursor;
mod dialog;
mod drawer;
mod field;
mod glyphs;
mod group;
mod host;
mod list;
mod loading;
mod menu;
mod motion;
mod page;
mod pagination;
mod palette;
pub mod parts;
mod search;
mod shell;
mod sortable;
mod status;
mod tabs;
mod text;
mod toast;
mod toolbar;
mod top_bar;
mod tree;
mod window;

pub use aureole_icons as icons;

pub use actions::{Actions, actions};
pub use banner::{Banner, banner};
pub use button::ButtonVariant;
pub use check_list::{CheckList, SelectionBar, check_list, selection_bar};
pub use collapsible::{Collapsible, collapsible};
pub use dialog::{Confirm, Prompt, confirm, prompt};
pub use drawer::{Drawer, DrawerHandle, Panel, drawer, panel};
pub use field::{Field, FieldControl, Fillable, Form, field, form};
pub use group::{Group, Setting, group, setting};
pub use host::host;
pub use list::{Empty, List, ListRow, empty, list, list_row};
pub use loading::{loading, skeleton, skeleton_text, spinner};
pub use menu::{Menu, MenuExt, menu};
pub use page::{Page, page};
pub use pagination::{Pagination, pagination};
pub use palette::{Command, command, commands, open_commands, recent_commands};
pub use shell::{Shell, shell};
pub use sortable::{Sortable, sortable};
pub use status::{Avatar, Badge, Tag, Tone, avatar, badge, tag};
pub use tabs::{Tabs, tabs};
pub use text::{body, caption, heading, muted, title};
pub use toast::toast;
pub use toolbar::{IconButton, SearchField, Toolbar, icon_button, icon_toggle, search_field, toolbar};
pub use top_bar::{TopBar, TopBarItem, top_bar};
pub use tree::{Children, Tree, TreeRow, tree, tree_row};
pub use window::shell_window;

/// 组件包一次导入（和 `aureole::prelude` 一起用）
pub mod prelude {
    pub use super::{
        Actions, Avatar, Badge, Banner, ButtonVariant, CheckList, Children, Collapsible, Command, Confirm, Drawer, DrawerHandle, Empty, Field, Form, Group, IconButton, List, ListRow, Menu,
        MenuExt, Page, Pagination, Panel, Prompt, SearchField, SelectionBar, Setting, Shell, Sortable, Tabs, Tag, Tone, Toolbar, TopBar, Tree, TreeRow, actions, avatar, badge, banner, body,
        caption, check_list, collapsible, command, commands, confirm, drawer, empty, field, form, group, heading, host, icon_button, icon_toggle, icons, list, list_row, loading, menu, muted,
        open_commands, page, pagination, panel, prompt, search_field, selection_bar, setting, shell, shell_window, skeleton, skeleton_text, sortable, spinner, tabs, tag, title, toast, toolbar, top_bar, tree,
        tree_row,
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

/// 能反复读的文字：放进会重建的内容、几个地方都要读它时用
pub(crate) type SharedText = std::rc::Rc<dyn Fn() -> String>;

/// 文字或者绑定换成能反复读的
pub(crate) fn shared_text<S: Into<String> + 'static>(value: impl aureole::IntoProp<S>) -> SharedText {
    match text_prop(value) {
        aureole::Prop::Static(s) => std::rc::Rc::new(move || s.clone()),
        aureole::Prop::Dynamic(f) => std::rc::Rc::from(f),
    }
}
