//! 读屏：内核的无障碍树（页面里的标题、段落、链接、按钮、输入框……）交给框架的无障碍树。
//!
//! 辅助技术打开时（框架第一次问网页视图的无障碍节点）才让内核打开它的无障碍（`set_accessibility_state`），
//! 没开读屏的运行没有开销。内核把树的变化交给离屏的回调（[`PageAccessibility`]），这里转成自己的结构
//! （[`Ax`]，CEF 的值不出它的线程）投递到主线程，并进主线程上的一棵树（[`AxTree`]）；网页视图的元素按文档顺序
//! 把有意义的节点当成虚拟子节点交给框架，读屏软件按顺序读：有语义的（标题、链接、按钮、输入框、图片……）整个算一项，
//! 不再往里展开（不然同一段字念两遍），别处的文字一段一项。读屏软件点了哪一项，在它的中心给页面点一下。
//!
//! 内核给的格式：`{"updates": [{"nodes": [{"id", "role", "attributes": {"name", "value", ...}, "location": {"x", "y",
//! "width", "height"}, "offset_container_id", "child_ids", "state"}], "node_id_to_clear", "root_id"}]}`；位置是物理像素、
//! 相对偏移容器，容器带着自己的滚动偏移（`scrollX`、`scrollY`）。位置单独变时是
//! `[{"id", "new_location": {"bounds": {...}, "offset_container_id"}}]`。

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use accesskit::{Action, ActionData, Node, Role, Toggled};
use aureole_core::kinds::{AccessibilityAction, AccessibilityContext, AccessibilityProvider, Handled, TargetContext};
use cef::rc::Rc as _;
use cef::sys::cef_value_type_t;
use cef::{
    AccessibilityHandler, CefString, CefStringList, ImplAccessibilityHandler, ImplDictionaryValue, ImplListValue, ImplValue, Value, ValueType,
    WrapAccessibilityHandler, wrap_accessibility_handler,
};

use crate::kind::WebViewKind;
use crate::state::{Page, Shared};

/// CEF 的值转成的自己的结构（能跨线程）
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Ax {
    Null,
    Bool(bool),
    Int(i64),
    Double(f64),
    Str(String),
    List(Vec<Ax>),
    Dict(Vec<(String, Ax)>),
}

impl Ax {
    fn get(&self, key: &str) -> Option<&Ax> {
        match self {
            Ax::Dict(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn bool(&self) -> Option<bool> {
        match self {
            Ax::Bool(v) => Some(*v),
            Ax::Int(v) => Some(*v != 0),
            Ax::Str(s) => match s.as_str() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }

    fn int(&self) -> Option<i64> {
        match self {
            Ax::Int(v) => Some(*v),
            Ax::Double(v) => Some(*v as i64),
            _ => None,
        }
    }

    fn f64(&self) -> Option<f64> {
        match self {
            Ax::Int(v) => Some(*v as f64),
            Ax::Double(v) if v.is_finite() => Some(*v),
            _ => None,
        }
    }

    fn float(&self) -> Option<f32> {
        match self {
            Ax::Int(v) => Some(*v as f32),
            Ax::Double(v) => Some(*v as f32),
            _ => None,
        }
    }

    fn str(&self) -> Option<&str> {
        match self {
            Ax::Str(s) => Some(s),
            _ => None,
        }
    }

    fn list(&self) -> &[Ax] {
        match self {
            Ax::List(items) => items,
            _ => &[],
        }
    }
}

/// CEF 的值转成 [`Ax`]
fn convert(value: &Value) -> Ax {
    let kind = value.get_type();
    if kind == ValueType::from(cef_value_type_t::VTYPE_BOOL) {
        Ax::Bool(value.bool() != 0)
    } else if kind == ValueType::from(cef_value_type_t::VTYPE_INT) {
        Ax::Int(i64::from(value.int()))
    } else if kind == ValueType::from(cef_value_type_t::VTYPE_DOUBLE) {
        Ax::Double(value.double())
    } else if kind == ValueType::from(cef_value_type_t::VTYPE_STRING) {
        Ax::Str(CefString::from(&value.string()).to_string())
    } else if kind == ValueType::from(cef_value_type_t::VTYPE_LIST) {
        let Some(list) = value.list() else { return Ax::Null };
        Ax::List((0..list.size()).filter_map(|i| list.value(i)).map(|v| convert(&v)).collect())
    } else if kind == ValueType::from(cef_value_type_t::VTYPE_DICTIONARY) {
        let Some(dict) = value.dictionary() else { return Ax::Null };
        let mut keys = CefStringList::new();
        dict.keys(Some(&mut keys));
        Ax::Dict(
            keys.into_iter()
                .filter_map(|key| {
                    let value = dict.value(Some(&CefString::from(key.as_str())))?;
                    Some((key, convert(&value)))
                })
                .collect(),
        )
    } else {
        Ax::Null
    }
}

/// 页面的一个无障碍节点
#[derive(Clone, Debug, Default, PartialEq)]
struct AxNode {
    role: String,
    name: String,
    value: String,
    description: String,
    placeholder: String,
    /// 标题的级别
    level: Option<usize>,
    /// 被忽略的、看不见的（不读）
    hidden: bool,
    /// 勾选 / 开关三态
    checked: Option<Toggled>,
    /// 是否禁用
    disabled: bool,
    /// 是否展开 / 折叠
    expanded: Option<bool>,
    /// 是否选中
    selected: Option<bool>,
    /// 是否只读
    readonly: bool,
    /// 是否必填
    required: bool,
    /// 是否多行输入
    multiline: bool,
    /// 范围控件当前值与上下界
    numeric: Option<f64>,
    min_numeric: Option<f64>,
    max_numeric: Option<f64>,
    /// 相对偏移容器的位置和大小，物理像素：x、y、宽、高
    location: [f32; 4],
    /// 偏移容器（0 是没有）
    container: i64,
    /// 自己的滚动偏移（是容器时减掉）
    scroll: [f32; 2],
    children: Vec<i64>,
}

/// 从 CEF 节点属性与状态列表解析勾选三态
fn parse_checked(attr: Option<&Ax>, states: &[&str]) -> Option<Toggled> {
    if let Some(val) = attr {
        match val {
            Ax::Int(1) => return Some(Toggled::False),
            Ax::Int(2) => return Some(Toggled::True),
            Ax::Int(3) => return Some(Toggled::Mixed),
            Ax::Bool(true) => return Some(Toggled::True),
            Ax::Bool(false) => return Some(Toggled::False),
            Ax::Str(s) => match s.as_str() {
                "false" => return Some(Toggled::False),
                "true" => return Some(Toggled::True),
                "mixed" => return Some(Toggled::Mixed),
                _ => {}
            },
            _ => {}
        }
    }
    if states.contains(&"mixed") {
        Some(Toggled::Mixed)
    } else if states.contains(&"checked") {
        Some(Toggled::True)
    } else {
        None
    }
}

impl AxNode {
    fn parse(node: &Ax) -> Option<(i64, Self)> {
        let id = node.get("id")?.int()?;
        let attributes = node.get("attributes");
        let attribute = |key: &str| attributes.and_then(|a| a.get(key));
        let text = |key: &str| attribute(key).and_then(Ax::str).unwrap_or_default().to_owned();
        let location = node.get("location").map(bounds).unwrap_or_default();
        let states: Vec<&str> = node.get("state").map(Ax::list).unwrap_or_default().iter().filter_map(Ax::str).collect();
        let restriction = attribute("restriction");
        let disabled = states.contains(&"disabled")
            || matches!(restriction, Some(Ax::Int(3)))
            || matches!(restriction, Some(Ax::Str(s)) if s == "disabled");
        let readonly = states.contains(&"readOnly")
            || matches!(restriction, Some(Ax::Int(1)))
            || matches!(restriction, Some(Ax::Str(s)) if s == "readOnly");
        let expanded = if states.contains(&"expanded") {
            Some(true)
        } else if states.contains(&"collapsed") {
            Some(false)
        } else {
            attribute("expanded").and_then(Ax::bool)
        };
        let selected = attribute("selected").and_then(Ax::bool).or_else(|| states.contains(&"selected").then_some(true));
        Some((
            id,
            Self {
                role: node.get("role").and_then(Ax::str).unwrap_or_default().to_owned(),
                name: text("name"),
                value: text("value"),
                description: text("description"),
                placeholder: text("placeholder"),
                level: attribute("hierarchicalLevel").and_then(Ax::int).and_then(|l| usize::try_from(l).ok()),
                hidden: states.iter().any(|s| matches!(*s, "ignored" | "invisible")),
                checked: parse_checked(attribute("checkedState"), &states),
                disabled,
                expanded,
                selected,
                readonly,
                required: states.contains(&"required"),
                multiline: states.contains(&"multiline"),
                numeric: attribute("valueForRange").and_then(Ax::f64),
                min_numeric: attribute("minValueForRange").and_then(Ax::f64),
                max_numeric: attribute("maxValueForRange").and_then(Ax::f64),
                location,
                container: node.get("offset_container_id").and_then(Ax::int).unwrap_or(0),
                scroll: [attribute("scrollX").and_then(Ax::float).unwrap_or(0.0), attribute("scrollY").and_then(Ax::float).unwrap_or(0.0)],
                children: node.get("child_ids").map(Ax::list).unwrap_or_default().iter().filter_map(Ax::int).collect(),
            },
        ))
    }
}

/// `{"x", "y", "width", "height"}`
fn bounds(value: &Ax) -> [f32; 4] {
    let get = |key: &str| value.get(key).and_then(Ax::float).unwrap_or(0.0);
    [get("x"), get("y"), get("width"), get("height")]
}

/// 主线程上的页面无障碍树
#[derive(Default)]
pub(crate) struct AxTree {
    nodes: HashMap<i64, AxNode>,
    root: Option<i64>,
}

impl AxTree {
    /// 并进内核交来的树的变化
    fn apply(&mut self, change: &Ax) {
        for update in change.get("updates").map(Ax::list).unwrap_or_default() {
            if let Some(clear) = update.get("node_id_to_clear").and_then(Ax::int).filter(|&id| id != 0) {
                let children = self.nodes.get(&clear).map(|n| n.children.clone()).unwrap_or_default();
                for child in children {
                    self.remove(child);
                }
            }
            if let Some(root) = update.get("root_id").and_then(Ax::int).filter(|&id| id != 0) {
                self.root = Some(root);
            }
            for node in update.get("nodes").map(Ax::list).unwrap_or_default() {
                if let Some((id, node)) = AxNode::parse(node) {
                    if node.role == "rootWebArea" && self.root.is_none() {
                        self.root = Some(id);
                    }
                    self.nodes.insert(id, node);
                }
            }
        }
        self.prune();
    }

    /// 只是位置变了
    fn move_nodes(&mut self, change: &Ax) {
        for item in change.list() {
            let (Some(id), Some(location)) = (item.get("id").and_then(Ax::int), item.get("new_location")) else { continue };
            if let Some(node) = self.nodes.get_mut(&id) {
                node.location = location.get("bounds").map(bounds).unwrap_or(node.location);
                node.container = location.get("offset_container_id").and_then(Ax::int).unwrap_or(node.container);
            }
        }
    }

    fn remove(&mut self, id: i64) {
        if let Some(node) = self.nodes.remove(&id) {
            for child in node.children {
                self.remove(child);
            }
        }
    }

    /// 从根走不到的节点（父节点不再列出它们）去掉
    fn prune(&mut self) {
        let Some(root) = self.root else { return };
        let mut reachable = std::collections::HashSet::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if reachable.insert(id)
                && let Some(node) = self.nodes.get(&id)
            {
                stack.extend(node.children.iter().copied());
            }
        }
        self.nodes.retain(|id, _| reachable.contains(id));
    }

    /// 节点在页面里的位置（物理像素：左、上、宽、高）：沿偏移容器加上去，减掉容器的滚动
    fn absolute(&self, id: i64) -> [f32; 4] {
        let Some(node) = self.nodes.get(&id) else { return [0.0; 4] };
        let [mut x, mut y, width, height] = node.location;
        let mut container = node.container;
        // 防环：最多走这么多层
        for _ in 0..64 {
            let Some(parent) = self.nodes.get(&container).filter(|_| container != 0) else { break };
            x += parent.location[0] - parent.scroll[0];
            y += parent.location[1] - parent.scroll[1];
            container = parent.container;
        }
        [x, y, width, height]
    }

    /// 投影出保留真实父子层级的语义子树（透明展开无语义包装容器，语义原子控件不再重复展开内部纯文字）
    fn projected(&self) -> Vec<ProjectedItem> {
        let mut out = Vec::new();
        if let Some(root) = self.root {
            let children = self.nodes.get(&root).map(|n| n.children.clone()).unwrap_or_default();
            for child in children {
                self.collect_tree(child, &mut out, 0);
            }
        }
        out
    }

    fn collect_tree(&self, id: i64, out: &mut Vec<ProjectedItem>, depth: usize) {
        let Some(node) = self.nodes.get(&id) else { return };
        if depth > 256 || node.hidden {
            return;
        }
        if let Some(role) = leaf_role_of(node) {
            out.push(ProjectedItem { id, role, children: Vec::new() });
            return;
        }
        if node.role == "staticText" && !node.name.trim().is_empty() {
            out.push(ProjectedItem { id, role: Role::Label, children: Vec::new() });
            return;
        }
        if let Some(role) = container_role_of(node) {
            let mut kids = Vec::new();
            for &child in &node.children {
                self.collect_tree(child, &mut kids, depth + 1);
            }
            if !kids.is_empty() || !node.name.trim().is_empty() || !node.value.trim().is_empty() {
                out.push(ProjectedItem { id, role, children: kids });
            }
            return;
        }
        // 无语义包装容器（如 genericContainer / paragraph）：将其有意义的后代提升到当前层级
        for &child in &node.children {
            self.collect_tree(child, out, depth + 1);
        }
    }
}

/// 投影后的层级无障碍节点
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProjectedItem {
    id: i64,
    role: Role,
    children: Vec<ProjectedItem>,
}

/// 语义原子控件角色：整个节点算一项，不再展开内部纯文字，避免读屏重复播报
fn leaf_role_of(node: &AxNode) -> Option<Role> {
    Some(match node.role.as_str() {
        "heading" => Role::Heading,
        "link" => Role::Link,
        "button" => Role::Button,
        "textField" => {
            if node.multiline {
                Role::MultilineTextInput
            } else {
                Role::TextInput
            }
        }
        "textFieldWithComboBox" => Role::EditableComboBox,
        "searchBox" => Role::SearchInput,
        "checkBox" => Role::CheckBox,
        "radioButton" => Role::RadioButton,
        "switch" => Role::Switch,
        "comboBoxSelect" | "popUpButton" | "comboBoxMenuButton" => Role::ComboBox,
        "image" => Role::Image,
        "slider" => Role::Slider,
        "spinButton" => Role::SpinButton,
        "listBoxOption" => Role::ListBoxOption,
        "menuItem" => Role::MenuItem,
        "menuItemCheckBox" => Role::MenuItemCheckBox,
        "menuItemRadio" => Role::MenuItemRadio,
        "tab" => Role::Tab,
        "progressIndicator" => Role::ProgressIndicator,
        _ => return None,
    })
}

/// 有语义的结构容器 / 地标角色：保留层级以便读屏按地标、列表、表格、对话框、树导航
fn container_role_of(node: &AxNode) -> Option<Role> {
    Some(match node.role.as_str() {
        "navigation" => Role::Navigation,
        "main" => Role::Main,
        "banner" => Role::Banner,
        "contentInfo" => Role::ContentInfo,
        "complementary" => Role::Complementary,
        "region" if !node.name.trim().is_empty() => Role::Region,
        "search" => Role::Search,
        "form" => Role::Form,
        "dialog" => Role::Dialog,
        "alertDialog" => Role::AlertDialog,
        "list" => Role::List,
        "listItem" => Role::ListItem,
        "listBox" => Role::ListBox,
        "table" => Role::Table,
        "grid" => Role::Grid,
        "treeGrid" => Role::TreeGrid,
        "row" => Role::Row,
        "cell" | "gridCell" => Role::Cell,
        "columnHeader" => Role::ColumnHeader,
        "rowHeader" => Role::RowHeader,
        "tabList" => Role::TabList,
        "tabPanel" => Role::TabPanel,
        "menu" => Role::Menu,
        "menuBar" => Role::MenuBar,
        "toolbar" => Role::Toolbar,
        "tree" => Role::Tree,
        "treeItem" => Role::TreeItem,
        "radioGroup" => Role::RadioGroup,
        "group" if !node.name.trim().is_empty() => Role::Group,
        "article" => Role::Article,
        _ => return None,
    })
}

fn is_text_input_role(role: Role) -> bool {
    matches!(role, Role::TextInput | Role::MultilineTextInput | Role::SearchInput | Role::EditableComboBox | Role::SpinButton)
}

fn is_interactive_leaf(role: Role) -> bool {
    role != Role::Label && role != Role::Image && role != Role::ProgressIndicator
}

/// 由 `AxNode` 构建 `accesskit::Node`（含角色、文案、完整状态、数值范围、子节点挂接与允许动作）
fn build_accesskit_node(node: &AxNode, role: Role, rect: [f32; 4], child_ids: Vec<accesskit::NodeId>) -> Node {
    let mut out = Node::new(role);
    if !node.name.is_empty() {
        out.set_label(node.name.as_str());
        // 文字节点念的是值
        if role == Role::Label {
            out.set_value(node.name.as_str());
        }
    }
    if !node.value.is_empty() {
        out.set_value(node.value.as_str());
    }
    if !node.description.is_empty() {
        out.set_description(node.description.as_str());
    }
    if !node.placeholder.is_empty() {
        out.set_placeholder(node.placeholder.as_str());
    }
    if let Some(level) = node.level {
        out.set_level(level);
    }
    if let Some(checked) = node.checked {
        out.set_toggled(checked);
    }
    if node.disabled {
        out.set_disabled();
    }
    if let Some(expanded) = node.expanded {
        out.set_expanded(expanded);
    }
    if let Some(selected) = node.selected {
        out.set_selected(selected);
    }
    if node.readonly {
        out.set_read_only();
    }
    if node.required {
        out.set_required();
    }
    if let Some(v) = node.numeric {
        out.set_numeric_value(v);
    }
    if let Some(min) = node.min_numeric {
        out.set_min_numeric_value(min);
    }
    if let Some(max) = node.max_numeric {
        out.set_max_numeric_value(max);
    }
    if !child_ids.is_empty() {
        out.set_children(child_ids);
    }
    out.set_bounds(accesskit::Rect::new(rect[0] as f64, rect[1] as f64, rect[2] as f64, rect[3] as f64));
    if !node.disabled {
        out.add_action(Action::ScrollIntoView);
        let is_leaf = leaf_role_of(node).is_some();
        if is_leaf && is_interactive_leaf(role) {
            out.add_action(Action::Click);
            out.add_action(Action::Focus);
            if is_text_input_role(role) && !node.readonly {
                out.add_action(Action::SetValue);
            }
        }
    }
    out
}

/// 计算把目标矩形 `[x, y, width, height]`（逻辑像素）滚入 `[0, 0, vw, vh]` 视口所需的滚轮增量（正为向上/向左）
fn scroll_into_view_delta(rect: [f32; 4], viewport: [f32; 2]) -> [i32; 2] {
    let [x, y, w, h] = rect;
    let [vw, vh] = viewport;
    let dy = if y < 0.0 {
        (-y).ceil() as i32
    } else if vh > 0.0 && y + h > vh {
        -(y + h - vh).ceil() as i32
    } else {
        0
    };
    let dx = if x < 0.0 {
        (-x).ceil() as i32
    } else if vw > 0.0 && x + w > vw {
        -(x + w - vw).ceil() as i32
    } else {
        0
    };
    [dx, dy]
}

fn hash_node_state(node: &AxNode, role: Role, rect: [f32; 4], child_keys: &[u32]) -> u64 {
    let mut hasher = DefaultHasher::new();
    (role as u8, &node.name, &node.value, &node.description, &node.placeholder, node.level, node.checked.map(|c| c as u8), node.disabled).hash(&mut hasher);
    (node.expanded, node.selected, node.readonly, node.required, node.multiline, node.numeric.map(f64::to_bits), node.min_numeric.map(f64::to_bits), node.max_numeric.map(f64::to_bits)).hash(&mut hasher);
    (rect.map(f32::to_bits), child_keys).hash(&mut hasher);
    hasher.finish()
}

fn emit_projected(tree: &AxTree, item: &ProjectedItem, cx: &mut AccessibilityContext, scale: f32, origin: aureole_core::Rect, is_direct_child: bool) {
    let Some(node) = tree.nodes.get(&item.id) else { return };
    let Ok(raw_key) = u32::try_from(item.id) else { return };
    let key = raw_key & 0x7FFF_FFFF;
    let mut child_keys = Vec::with_capacity(item.children.len());
    for child in &item.children {
        if let Ok(ck) = u32::try_from(child.id) {
            child_keys.push(ck & 0x7FFF_FFFF);
        }
        emit_projected(tree, child, cx, scale, origin, false);
    }
    let [x, y, width, height] = tree.absolute(item.id);
    let rect = [origin.x + x / scale, origin.y + y / scale, origin.x + (x + width) / scale, origin.y + (y + height) / scale];
    let stamp = hash_node_state(node, item.role, rect, &child_keys);
    let child_ids: Vec<accesskit::NodeId> = child_keys.iter().map(|&ck| cx.child_id(ck)).collect();
    let role = item.role;
    if is_direct_child {
        cx.push_child(key, stamp, || build_accesskit_node(node, role, rect, child_ids));
    } else {
        cx.push_descendant(key, stamp, || build_accesskit_node(node, role, rect, child_ids));
    }
}

wrap_accessibility_handler! {
    struct PageAccessibility {
        page: Arc<Page>,
    }

    impl AccessibilityHandler {
        fn on_accessibility_tree_change(&self, value: Option<&mut Value>) {
            let Some(value) = value else { return };
            let change = convert(value);
            self.page.on_main(move |shared| {
                shared.ax_tree.borrow_mut().apply(&change);
                shared.ax_version.update(|v| *v = v.wrapping_add(1));
            });
        }

        fn on_accessibility_location_change(&self, value: Option<&mut Value>) {
            let Some(value) = value else { return };
            let change = convert(value);
            self.page.on_main(move |shared| {
                shared.ax_tree.borrow_mut().move_nodes(&change);
                shared.ax_version.update(|v| *v = v.wrapping_add(1));
            });
        }
    }
}

/// 给离屏绘制的回调：内核的无障碍树的变化
pub(crate) fn handler(page: &Arc<Page>) -> AccessibilityHandler {
    PageAccessibility::new(page.clone())
}

/// 辅助技术来问了：让内核打开它的无障碍（每个网页一次）
fn enable(shared: &Shared) {
    if shared.accessibility.replace(true) {
        return;
    }
    // 网页还没打开时，建好时再开（`created`）
    let host = shared.browser.borrow().as_ref().and_then(cef::ImplBrowser::host);
    if let Some(host) = host {
        turn_on(&host);
    }
}

/// 网页建好了：辅助技术来问过的话，让新的网页也打开无障碍
pub(crate) fn created(shared: &Shared, host: &cef::BrowserHost) {
    if shared.accessibility.get() {
        turn_on(host);
    }
}

fn turn_on(host: &cef::BrowserHost) {
    tracing::debug!("辅助技术打开了：让内核打开网页的无障碍");
    cef::ImplBrowserHost::set_accessibility_state(host, cef::State::from(cef::sys::cef_state_t::STATE_ENABLED));
}

impl AccessibilityProvider for WebViewKind {
    fn role(&self) -> Option<Role> {
        Some(Role::Document)
    }

    fn write_node(&self, node: &mut Node, _cx: &AccessibilityContext) {
        enable(&self.shared);
        let title = self.shared.title.get_untracked();
        if !title.is_empty() {
            node.set_label(title.as_str());
        }
    }

    fn virtual_children(&self, cx: &mut AccessibilityContext) {
        let tree = self.shared.ax_tree.borrow();
        let scale = self.shared.page.geometry().scale;
        let scale = if scale > 0.0 { scale } else { 1.0 };
        let origin = cx.content_rect();
        for item in tree.projected() {
            emit_projected(&tree, &item, cx, scale, origin, true);
        }
    }

    /// 辅助技术动作分发：支持点击、无副作用聚焦、输入框整段设值与滚入视口；禁用项直接拒绝
    fn action(&mut self, action: &AccessibilityAction, _cx: &mut TargetContext) -> Handled {
        let Some(key) = action.child else { return Handled::No };
        let (center, rect_logical, role, disabled, readonly) = {
            let tree = self.shared.ax_tree.borrow();
            let Some(node) = tree.nodes.get(&i64::from(key)) else { return Handled::No };
            let [x, y, width, height] = tree.absolute(i64::from(key));
            let scale = self.shared.page.geometry().scale;
            let scale = if scale > 0.0 { scale } else { 1.0 };
            let rect = [x / scale, y / scale, width / scale, height / scale];
            let center = [rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0];
            let role = leaf_role_of(node).or_else(|| container_role_of(node)).unwrap_or(Role::Label);
            (center, rect, role, node.disabled, node.readonly)
        };
        if disabled {
            return Handled::No;
        }
        match action.action {
            Action::Click => {
                crate::input::click_at(&self.shared, center);
                Handled::Yes
            }
            Action::Focus => {
                crate::input::focus_at(&self.shared, center);
                // 返回 Handled::No 让元素树一并将宿主键盘焦点切给网页视图
                Handled::No
            }
            Action::SetValue => {
                if !is_text_input_role(role) || readonly {
                    return Handled::No;
                }
                let Some(ActionData::Value(value)) = action.data else { return Handled::No };
                crate::input::set_value_at(&self.shared, center, value);
                Handled::Yes
            }
            Action::ScrollIntoView => {
                let viewport = self.shared.page.geometry().size;
                let delta = scroll_into_view_delta(rect_logical, viewport);
                let anchor = [viewport[0] / 2.0, viewport[1] / 2.0];
                crate::input::scroll_by(&self.shared, anchor, delta);
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
}
