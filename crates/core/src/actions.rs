//! 可复用的应用动作和窗口键位映射。输入目标先处理按键，其次是键位表，最后是普通快捷键。

use crate::host::{WindowId, current_window_id};
use crate::interaction::{Chord, folded_key, primary};
use crate::tree::NodeId;
use crate::{Key, KeyEvent, Modifiers, NamedKey};
use reactive::{Scope, Signal, batch, on_cleanup, signal, untracked};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

/// 共享稳定标识、标题、可用性和处理器。复制动作不会重复登记快捷键。
#[derive(Clone)]
pub struct Action(Rc<Definition>);

struct Definition {
    id: String,
    label: String,
    enabled: Rc<dyn Fn() -> bool>,
    handler: Rc<dyn Fn()>,
    owner: Option<Scope>,
    live: Cell<bool>,
    _registration: Option<reactive::CleanupRegistration>,
}

impl Action {
    /// 创建动作。标识独立于本地化后的标题，如 `file.save`。
    pub fn new<R>(id: impl Into<String>, label: impl Into<String>, handler: impl Fn() -> R + 'static) -> Self {
        Self::when(id, label, || true, handler)
    }

    /// 可用条件可以读取信号。执行前总会再次检查，创建它的作用域释放后失效。
    pub fn when<R>(
        id: impl Into<String>,
        label: impl Into<String>,
        enabled: impl Fn() -> bool + 'static,
        handler: impl Fn() -> R + 'static,
    ) -> Self {
        let inner = Rc::new_cyclic(|weak: &Weak<Definition>| {
            let weak = weak.clone();
            let registration = reactive::CleanupRegistration::new(move || {
                if let Some(action) = weak.upgrade() { action.live.set(false); }
            });
            Definition {
                id: id.into(), label: label.into(), enabled: Rc::new(enabled), handler: Rc::new(move || drop(handler())),
                owner: Scope::current(), live: Cell::new(true), _registration: registration,
            }
        });
        Self(inner)
    }

    /// 持久化键位配置使用的标识。
    pub fn id(&self) -> &str {
        &self.0.id
    }

    /// 菜单、按钮和命令面板共用的标题。
    pub fn label(&self) -> &str {
        &self.0.label
    }

    /// 读取当前可用性，订阅条件依赖的信号。
    pub fn is_enabled(&self) -> bool {
        self.0.live.get() && (self.0.enabled)()
    }

    /// 在创建动作的作用域里批量执行。禁用时返回假。
    pub fn run(&self) -> bool {
        if !untracked(|| self.is_enabled()) {
            return false;
        }
        let run = || batch(|| (self.0.handler)());
        if let Some(owner) = self.0.owner {
            owner.run(run)
        } else {
            run()
        }
        true
    }
}

/// 一条用户键位配置。空上下文对该键位表覆盖的整个窗口生效。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyBinding {
    /// 动作标识。
    pub action: String,
    /// 组合键，支持用空格分隔两段，如 `Ctrl+K Ctrl+C`。
    pub keys: String,
    /// 上下文名。
    pub context: String,
}

impl KeyBinding {
    /// 绑定窗口级动作。
    pub fn new(action: impl Into<String>, keys: impl Into<String>) -> Self {
        Self { action: action.into(), keys: keys.into(), context: String::new() }
    }

    /// 只在指定上下文成立时生效。
    pub fn in_context(mut self, name: impl Into<String>) -> Self {
        self.context = name.into();
        self
    }
}

/// 键位配置错误。行号从零开始。
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeymapError {
    /// 动作标识为空或重复。
    ActionId(String),
    /// 未登记动作。
    UnknownAction(String),
    /// 未登记上下文。
    UnknownContext(String),
    /// 无法解析按键。
    InvalidKeys(usize),
    /// 同一上下文的键位重复，或单键与两段键的第一段冲突。
    Conflict(usize, usize),
}

impl std::fmt::Display for KeymapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "键位配置错误 {self:?}")
    }
}

impl std::error::Error for KeymapError {}

type Stroke = (Key, Modifiers);
type Context = Rc<dyn Fn() -> bool>;

struct Entry {
    line: usize,
    second: Option<Stroke>,
    when: Option<Context>,
    action: Action,
}

#[derive(Default)]
struct Bindings {
    primary: Modifiers,
    rows: Vec<KeyBinding>,
    by_first: HashMap<Stroke, Vec<Entry>>,
}

struct Pending {
    first: Stroke,
    window: Option<WindowId>,
    focus: Option<NodeId>,
    at: Duration,
    context: String,
}

struct Map {
    window: Option<WindowId>,
    active: Cell<bool>,
    actions: HashMap<String, Action>,
    contexts: RefCell<HashMap<String, Context>>,
    bindings: RefCell<Rc<Bindings>>,
    changed: Option<Signal<()>>,
    pending: RefCell<Option<Pending>>,
}

thread_local! {
    static MAPS: RefCell<Vec<Weak<Map>>> = const { RefCell::new(Vec::new()) };
}

/// 窗口级动作表。可整批替换用户键位，失败时保留上一份。后注册的表优先。
#[derive(Clone)]
pub struct Keymap(Rc<Map>);

impl Keymap {
    /// 在当前窗口登记，窗口外创建的表适用于所有窗口。在作用域内跟随作用域释放，
    /// 在作用域外需要保留句柄。
    pub fn new(actions: impl IntoIterator<Item = Action>) -> Result<Self, KeymapError> {
        let mut index = HashMap::new();
        for action in actions {
            let id = action.id().to_owned();
            if id.trim().is_empty() || index.insert(id.clone(), action).is_some() {
                return Err(KeymapError::ActionId(id));
            }
        }
        let map = Rc::new(Map {
            window: current_window_id(),
            active: Cell::new(true),
            actions: index,
            contexts: RefCell::default(),
            bindings: RefCell::default(),
            changed: Scope::current().map(|_| signal(())),
            pending: RefCell::default(),
        });
        MAPS.with(|maps| {
            let mut maps = maps.borrow_mut();
            maps.retain(|m| m.strong_count() != 0);
            maps.push(Rc::downgrade(&map));
        });
        if Scope::current().is_some() {
            let owned = map.clone();
            on_cleanup(move || {
                owned.active.set(false);
                let _ = MAPS.try_with(|maps| maps.borrow_mut().retain(|m| m.as_ptr() != Rc::as_ptr(&owned)));
            });
        }
        Ok(Self(map))
    }

    /// 定义一个动态上下文，如 `move || editor.is_focused()`。在装载键位前调用。
    pub fn context(&self, name: impl Into<String>, active: impl Fn() -> bool + 'static) {
        let name = name.into();
        let replacing = self.0.contexts.borrow_mut().insert(name, Rc::new(active)).is_some();
        if replacing {
            let rows = untracked(|| self.bindings());
            if let Err(error) = self.set_bindings(rows) {
                tracing::warn!(%error);
            }
        }
    }

    /// 按标识查找动作。
    pub fn action(&self, id: &str) -> Option<Action> {
        self.0.active.get().then(|| self.0.actions.get(id).cloned()).flatten()
    }

    /// 不经过键位，按标识执行动作。
    pub fn run(&self, id: &str) -> bool {
        self.action(id).is_some_and(|a| a.run())
    }

    /// 导出当前配置。在作用域内建立的键位表还会订阅后续替换。
    pub fn bindings(&self) -> Vec<KeyBinding> {
        if !self.0.active.get() {
            return Vec::new();
        }
        if let Some(changed) = self.0.changed {
            changed.get();
        }
        self.0.bindings.borrow().rows.clone()
    }

    /// 原子替换键位。命中多个上下文时，最后一条可用的上下文绑定优先于窗口绑定。
    pub fn set_bindings(&self, rows: impl IntoIterator<Item = KeyBinding>) -> Result<(), KeymapError> {
        let mut table = Bindings { primary: primary(), ..Default::default() };
        for (line, binding) in rows.into_iter().enumerate() {
            let action = self.action(&binding.action).ok_or_else(|| KeymapError::UnknownAction(binding.action.clone()))?;
            let when = if binding.context.is_empty() {
                None
            } else {
                Some(
                    self.0
                        .contexts
                        .borrow()
                        .get(&binding.context)
                        .cloned()
                        .ok_or_else(|| KeymapError::UnknownContext(binding.context.clone()))?,
                )
            };
            let mut parts = binding.keys.split_whitespace();
            let parse = |s| Chord::parse(s).map(|c| c.resolve()).ok_or(KeymapError::InvalidKeys(line));
            let first = parse(parts.next().ok_or(KeymapError::InvalidKeys(line))?)?;
            let second = parts.next().map(parse).transpose()?;
            if parts.next().is_some() {
                return Err(KeymapError::InvalidKeys(line));
            }
            let entries = table.by_first.entry(first).or_default();
            for other in entries.iter() {
                if table.rows[other.line].context == binding.context
                    && (second.is_none() || other.second.is_none() || second == other.second)
                {
                    return Err(KeymapError::Conflict(other.line, line));
                }
            }
            entries.push(Entry { line, second, when, action });
            table.rows.push(binding);
        }
        self.0.pending.borrow_mut().take();
        self.0.bindings.replace(Rc::new(table));
        if let Some(changed) = self.0.changed {
            changed.set(());
        }
        Ok(())
    }
}

fn stroke(key: &Key, modifiers: Modifiers) -> Stroke {
    let key = match key {
        Key::Character(c) if c.as_str() == " " => Key::Named(NamedKey::Space),
        Key::Character(c) => Key::Character(folded_key(c)),
        _ => key.clone(),
    };
    (key, modifiers & (Modifiers::SHIFT | Modifiers::CONTROL | Modifiers::ALT | Modifiers::SUPER))
}

pub(crate) fn interrupt_sequence() {
    MAPS.with(|maps| {
        for map in maps.borrow().iter().filter_map(Weak::upgrade) {
            map.pending.borrow_mut().take();
        }
    });
}

pub(crate) fn dispatch(event: &KeyEvent, focus: Option<NodeId>) -> bool {
    let window = current_window_id();
    // 先放开登记表借用，动作内可以换键、关窗口或创建另一张表。
    let maps = MAPS.with(|maps| {
        maps.borrow()
            .iter()
            .rev()
            .filter_map(Weak::upgrade)
            .filter(|m| m.active.get() && (m.window.is_none() || m.window == window))
            .collect::<aureole_inline::InlineVec<_, 2>>()
    });
    if maps.is_empty() || matches!(event.key, Key::Named(NamedKey::Control | NamedKey::Alt | NamedKey::Shift | NamedKey::Super)) {
        return false;
    }
    let key = stroke(&event.key, event.modifiers);
    let base = if event.key == event.base { key.clone() } else { stroke(&event.base, event.modifiers) };
    let mut matched = false;
    for map in maps {
        let pending = map.pending.borrow_mut().take();
        if matched || event.composing || !map.active.get() {
            continue;
        }
        let mut table = map.bindings.borrow().clone();
        // 视图可能在宿主设置平台惯例之前建立。主修饰键改变时重新解析用户写的 CmdOrCtrl。
        if table.primary != primary() {
            let keys = Keymap(map.clone());
            if keys.set_bindings(table.rows.clone()).is_err() {
                continue;
            }
            table = map.bindings.borrow().clone();
        }
        let enabled = |entry: &Entry| entry.when.as_ref().is_none_or(|f| f()) && entry.action.is_enabled();
        if let Some(p) =
            pending.filter(|p| p.focus == focus && p.window == window && event.time.saturating_sub(p.at) <= Duration::from_millis(1000))
        {
            if event.is("Escape") {
                matched = true;
                continue;
            }
            if event.repeated && (key == p.first || base == p.first) {
                map.pending.replace(Some(p));
                matched = true;
                continue;
            }
            if let Some(entry) = table.by_first.get(&p.first).and_then(|entries| {
                entries.iter().rev().find(|e| {
                    table.rows[e.line].context == p.context && e.second.as_ref().is_some_and(|s| s == &key || s == &base) && enabled(e)
                })
            }) {
                matched = entry.action.run();
                continue;
            }
        }
        for first in std::iter::once(&key).chain((key != base).then_some(&base)) {
            let Some(entries) = table.by_first.get(first) else { continue };
            let Some(entry) = entries
                .iter()
                .rev()
                .filter(|e| e.when.is_some())
                .chain(entries.iter().rev().filter(|e| e.when.is_none()))
                .find(|e| enabled(e))
            else {
                continue;
            };
            if entry.second.is_some() {
                map.pending.replace(Some(Pending {
                    first: first.clone(),
                    window,
                    focus,
                    at: event.time,
                    context: table.rows[entry.line].context.clone(),
                }));
                matched = true;
            } else {
                matched = entry.action.run();
            }
            break;
        }
    }
    matched
}
