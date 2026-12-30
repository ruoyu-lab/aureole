//! 跨线程只传可访问树的增量、插入点和当前选中的明文。密码不出窗口。
use super::*;
use aureole_core::accessibility::accesskit::{Action, NodeId, Role, TreeId, Toggled};
use serde_json::json;

/// 单次粘贴文本上限（4 MiB），防止异常剪贴板输入耗尽内存。
const MAX_PASTE_BYTES: usize = 4 * 1024 * 1024;

thread_local! {
    static WEB_CLIPBOARD: RefCell<Option<String>> = const { RefCell::new(None) };
    static WEB_COPIED: RefCell<Option<String>> = const { RefCell::new(None) };
}

struct WebSystem;

impl aureole_core::host::SystemBackend for WebSystem {
    fn appearance(&self) -> Appearance {
        Appearance::Light
    }

    fn is_motion_reduced(&self) -> bool {
        false
    }

    fn accent_color(&self) -> Option<Color> {
        None
    }

    fn open_url(&self, _: &str) -> bool {
        false
    }

    fn read_clipboard(&self) -> Option<String> {
        WEB_CLIPBOARD.with(|c| c.borrow().clone())
    }

    fn write_clipboard(&self, text: String) -> bool {
        WEB_CLIPBOARD.with(|c| *c.borrow_mut() = Some(text.clone()));
        WEB_COPIED.with(|c| *c.borrow_mut() = Some(text));
        true
    }
}

pub(super) fn install_clipboard_backend() {
    aureole_core::host::set_system_backend(WebSystem);
}

#[derive(Default)]
pub(super) struct Bridge {
    pub active: Cell<bool>,
    pub ime: Cell<Option<ImeRequest>>,
    pub selection: RefCell<String>,
    pub dirty: Cell<bool>,
    pub reset: Cell<bool>,
    pub updates: RefCell<Vec<TreeUpdate>>,
}

impl Bridge {
    pub fn selection(&self, state: Option<&TextInputState>) {
        let selected = state.and_then(|s| s.text.get(s.selection.clone())).unwrap_or_default();
        let mut current = self.selection.borrow_mut();
        if *current != selected {
            *current = selected.to_owned();
            self.dirty.set(true);
        }
    }

    fn take(&self) -> Option<String> {
        let mut updates = self.updates.borrow_mut();
        if updates.is_empty() && !self.dirty.replace(false) && !self.reset.get() {
            return None;
        }
        self.dirty.set(false);
        let ime = self.ime.get().map(|r| {
            let mode = match r.purpose {
                ImePurpose::Password => "password",
                ImePurpose::Email => "email",
                ImePurpose::Number => "decimal",
                ImePurpose::Phone => "tel",
                ImePurpose::Search => "search",
                ImePurpose::Url => "url",
                _ => "text",
            };
            json!({"mode":mode, "x":r.area.x, "y":r.area.y, "height":r.area.height})
        });
        let mut nodes = Vec::new();
        let mut root = None;
        let mut focus = None;
        for update in updates.drain(..) {
            if let Some(tree) = update.tree {
                root = Some(tree.root.0.to_string());
            }
            focus = Some(update.focus.0.to_string());
            for (id,node) in update.nodes {
                let checked = node.toggled().map(|v| match v {
                    Toggled::True => "true", Toggled::False => "false", Toggled::Mixed => "mixed",
                });
                nodes.push(json!({
                    "id":id.0.to_string(),
                    "role":format!("{:?}", node.role()),
                    "label":node.label(), "description":node.description(),
                    "value":if node.role() == Role::PasswordInput { None } else { node.value() },
                    "children":node.children().iter().map(|id| id.0.to_string()).collect::<Vec<_>>(),
                    "disabled":node.is_disabled(), "hidden":node.is_hidden(),
                    "checked":checked,"selected":node.is_selected(),"expanded":node.is_expanded(),
                    "active":node.active_descendant().map(|id| id.0.to_string()),
                    "rowCount":node.row_count(), "columnCount":node.column_count(),
                    "rowIndex":node.row_index().map(|i| i.saturating_add(1)),
                    "columnIndex":node.column_index().map(|i| i.saturating_add(1)),
                    "sort":node.sort_direction().map(|v| format!("{v:?}").to_ascii_lowercase()),
                    "number":node.numeric_value(), "min":node.min_numeric_value(), "max":node.max_numeric_value(),
                    "click":node.supports_action(Action::Click),"focusable":node.supports_action(Action::Focus),
                    "live":node.live().map(|v| format!("{v:?}"))
                }));
            }
        }
        let selected = self.selection.borrow();
        let selection = if self.ime.get().is_some_and(|r| r.purpose != ImePurpose::Password) { selected.as_str() } else { "" };
        Some(json!({"root":root,"focus":focus,"nodes":nodes,"ime":ime,"selection":selection,
            "reset":self.reset.replace(false)}).to_string())
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen)]
impl WebWindow {
    /// 挂载文档宿主时获取完整树。离屏窗口无需开启。
    pub fn attach_dom(&self) {
        let bridge = &self.host.window().bridge;
        if bridge.active.replace(true) {
            self.host.tree().deactivate_accessibility();
        }
        bridge.updates.borrow_mut().clear();
        bridge.updates.borrow_mut().push(self.host.tree().activate_accessibility());
    }

    /// 取出一次待处理的宿主更新。不变帧不分配或传输消息。
    pub fn take_dom_update(&self) -> Option<String> {
        self.host.window().bridge.take()
    }

    /// 传递无障碍操作。标识按十进制字符串传送，避免浮点数丢失高位。
    pub fn accessibility_action(&self, target: &str, action: &str) -> bool {
        let Ok(id) = target.parse::<u64>() else { return false };
        let action = match action {
            "focus" => Action::Focus,
            "click" => Action::Click,
            "increment" => Action::Increment,
            "decrement" => Action::Decrement,
            _ => return false,
        };
        self.host.tree().perform_accessibility_action(ActionRequest {
            action, target_tree: TreeId::ROOT, target_node: NodeId(id), data: None,
        });
        true
    }

    /// 更新输入法的预编辑串。取消时清空，预编辑不写入应用值。
    pub fn preedit(&self, text: String) {
        if self.host.window().bridge.ime.get().is_some_and(|r| r.purpose != ImePurpose::Password) {
            let end = text.len();
            self.input(InputKind::Ime(Ime::Preedit(text, Some((end, end)))));
        }
    }

    /// 系统确认剪贴板写入后再删除。异步传输期间选区变化则不删除。
    pub fn cut(&self, selected: &str) -> bool {
        let bridge = &self.host.window().bridge;
        if selected.is_empty() || !bridge.ime.get().is_some_and(|r| r.purpose != ImePurpose::Password)
            || selected != bridge.selection.borrow().as_str() {
            return false;
        }
        self.input(InputKind::KeyDown(KeyInput::new(Key::Named(NamedKey::Backspace), Modifiers::empty())))
    }

    /// 触发当前焦点控件的复制（如表格选区、可选中文本），同步返回写入剪贴板的明文。
    pub fn copy(&self) -> String {
        if self.host.window().bridge.ime.get().is_some_and(|r| r.purpose == ImePurpose::Password) {
            return String::new();
        }
        WEB_COPIED.with(|c| *c.borrow_mut() = None);
        let primary = aureole_core::conventions().primary_modifier;
        self.input(InputKind::KeyDown(KeyInput::new(Key::Character("c".into()), primary)));
        self.input(InputKind::KeyUp(KeyInput::new(Key::Character("c".into()), primary)));
        WEB_COPIED.with(|c| c.borrow_mut().take()).unwrap_or_default()
    }

    /// 将宿主剪贴板纯文本交给当前焦点控件的粘贴处理器（如可编辑表格矩阵粘贴）。
    pub fn paste(&self, text: String) -> bool {
        if text.is_empty() || text.len() > MAX_PASTE_BYTES {
            return false;
        }
        WEB_CLIPBOARD.with(|c| *c.borrow_mut() = Some(text));
        let primary = aureole_core::conventions().primary_modifier;
        let handled = self.input(InputKind::KeyDown(KeyInput::new(Key::Character("v".into()), primary)));
        self.input(InputKind::KeyUp(KeyInput::new(Key::Character("v".into()), primary)));
        handled
    }
}
