//! Wayland：门户的全局快捷键（`org.freedesktop.portal.GlobalShortcuts`）。
//!
//! 建一个会话、把应用要的快捷键一起交给它（`BindShortcuts`），系统弹出窗口让用户确认或改键；按下时门户发 `Activated` 信号。
//! 快捷键变了（登记、取消）就关掉旧会话、建新会话重新交一遍。都在一个后台线程上按顺序做（等会话总线、等用户确认都会阻塞）。

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as MessageType;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use super::{HotKey, OnHotKey};
use crate::PlatformError;
use crate::system::linux::bus;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const REQUEST: &str = "org.freedesktop.portal.Request";
/// 等用户在确认窗口里点最多这么久
const CONFIRM_WAIT: Duration = Duration::from_secs(300);

#[derive(Default)]
struct State {
    /// 应用登记了的：编号 → 快捷键、回调
    shortcuts: BTreeMap<u32, (HotKey, OnHotKey)>,
    /// 此刻的会话
    session: Option<OwnedObjectPath>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    f(STATE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(State::default))
}

/// 门户有没有全局快捷键（问一次记下来）
pub(super) fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        bus().is_some_and(|bus| bus.call_method(Some(PORTAL), PORTAL_PATH, Some("org.freedesktop.DBus.Properties"), "Get", &(SHORTCUTS, "version")).is_ok())
    })
}

pub(super) fn register(hotkey: &HotKey, on_press: OnHotKey) -> Result<u32, PlatformError> {
    if !available() {
        return Err(PlatformError::Unsupported("门户没有全局快捷键（GNOME 48 起、KDE 有）".into()));
    }
    trigger(hotkey).ok_or_else(|| PlatformError::System(format!("门户认不出这个键位：{}", hotkey.code).into()))?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    with_state(|state| state.shortcuts.insert(id, (hotkey.clone(), on_press)));
    rebind();
    Ok(id)
}

pub(super) fn unregister(id: u32) {
    if with_state(|state| state.shortcuts.remove(&id)).is_some() {
        rebind();
    }
}

/// 快捷键在门户里的名字
fn shortcut_id(id: u32) -> String {
    format!("aureole-{id}")
}

/// 门户要的"建议的组合键"（XDG 快捷键的写法：`CTRL+SHIFT+a`，键是按键符号的名字）
fn trigger(hotkey: &HotKey) -> Option<String> {
    let code = hotkey.code.as_str();
    let key = if let Some(letter) = code.strip_prefix("Key") {
        letter.to_ascii_lowercase()
    } else if let Some(digit) = code.strip_prefix("Digit") {
        digit.to_owned()
    } else if code.len() > 1 && code.starts_with('F') && code[1..].chars().all(|c| c.is_ascii_digit()) {
        code.to_owned()
    } else {
        match code {
            "Space" => "space",
            "Enter" => "Return",
            "Escape" => "Escape",
            "Tab" => "Tab",
            "Backspace" => "BackSpace",
            "Delete" => "Delete",
            "Insert" => "Insert",
            "Home" => "Home",
            "End" => "End",
            "PageUp" => "Page_Up",
            "PageDown" => "Page_Down",
            "ArrowUp" => "Up",
            "ArrowDown" => "Down",
            "ArrowLeft" => "Left",
            "ArrowRight" => "Right",
            "Comma" => "comma",
            "Period" => "period",
            "Slash" => "slash",
            "Semicolon" => "semicolon",
            "Quote" => "apostrophe",
            "BracketLeft" => "bracketleft",
            "BracketRight" => "bracketright",
            "Backslash" => "backslash",
            "Minus" => "minus",
            "Equal" => "equal",
            "Backquote" => "grave",
            _ => return None,
        }
        .to_owned()
    };
    let mut parts = Vec::new();
    for (on, name) in [(hotkey.control, "CTRL"), (hotkey.alt, "ALT"), (hotkey.shift, "SHIFT"), (hotkey.super_key, "LOGO")] {
        if on {
            parts.push(name);
        }
    }
    parts.push(&key);
    Some(parts.join("+"))
}

// ---------- 后台线程 ----------

/// 叫后台线程按此刻的快捷键重新交给门户
fn rebind() {
    static WORKER: OnceLock<Option<Mutex<Sender<()>>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (sender, receiver) = channel::<()>();
        let spawned = std::thread::Builder::new().name("aureole-hotkeys".into()).spawn(move || {
            let Some(bus) = bus() else { return };
            listen(bus);
            while receiver.recv().is_ok() {
                // 连着来的几次合成一次
                while receiver.try_recv().is_ok() {}
                if let Err(error) = bind(bus) {
                    tracing::warn!("全局快捷键：交给门户失败：{error}");
                }
            }
        });
        spawned.ok().map(|_| Mutex::new(sender))
    });
    if let Some(sender) = worker {
        let _ = sender.lock().unwrap_or_else(|e| e.into_inner()).send(());
    }
}

/// 关掉旧会话，建新会话，交上此刻的快捷键
fn bind(bus: &'static Connection) -> Result<(), String> {
    if let Some(old) = with_state(|state| state.session.take()) {
        let _ = bus.call_method(Some(PORTAL), old.as_str(), Some("org.freedesktop.portal.Session"), "Close", &());
    }
    let list: Vec<(String, String)> =
        with_state(|state| state.shortcuts.iter().filter_map(|(id, (hotkey, _))| Some((shortcut_id(*id), trigger(hotkey)?))).collect());
    if list.is_empty() {
        return Ok(());
    }
    let token = format!("aureole{}", NEXT_ID.fetch_add(1, Ordering::Relaxed));
    let options: HashMap<&str, Value> = HashMap::from([("handle_token", Value::from(token.as_str())), ("session_handle_token", Value::from(token.as_str()))]);
    let results = request(bus, &token, |bus| bus.call_method(Some(PORTAL), PORTAL_PATH, Some(SHORTCUTS), "CreateSession", &(options,)))?;
    let session = results
        .get("session_handle")
        .and_then(|value| String::try_from(value.clone()).ok().or_else(|| OwnedObjectPath::try_from(value.clone()).ok().map(|p| p.as_str().to_owned())))
        .ok_or("门户没有给会话")?;
    let session = OwnedObjectPath::try_from(session).map_err(|e| e.to_string())?;
    with_state(|state| state.session = Some(session.clone()));
    let shortcuts: Vec<(String, HashMap<&str, Value>)> = list
        .iter()
        .map(|(id, trigger)| (id.clone(), HashMap::from([("description", Value::from(id.as_str())), ("preferred_trigger", Value::from(trigger.as_str()))])))
        .collect();
    let token = format!("aureole{}", NEXT_ID.fetch_add(1, Ordering::Relaxed));
    let options: HashMap<&str, Value> = HashMap::from([("handle_token", Value::from(token.as_str()))]);
    request(bus, &token, |bus| bus.call_method(Some(PORTAL), PORTAL_PATH, Some(SHORTCUTS), "BindShortcuts", &(ObjectPath::from(&session), shortcuts, "", options)))?;
    Ok(())
}

/// 调门户的一个方法，等它的请求对象发回结果（用户确认窗口点完以后）
fn request(bus: &Connection, token: &str, call: impl FnOnce(&Connection) -> zbus::Result<zbus::message::Message>) -> Result<HashMap<String, OwnedValue>, String> {
    let sender = bus.unique_name().map(|name| name.as_str().trim_start_matches(':').replace('.', "_")).ok_or("没有总线上的名字")?;
    let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface(REQUEST)
        .and_then(|rule| rule.member("Response"))
        .and_then(|rule| rule.path(path.as_str()))
        .map(|rule| rule.build())
        .map_err(|e| e.to_string())?;
    let responses = MessageIterator::for_match_rule(rule, bus, Some(4)).map_err(|e| e.to_string())?;
    call(bus).map_err(|e| e.to_string())?;
    let (sender, receiver) = channel();
    let _ = std::thread::Builder::new().name("aureole-portal-response".into()).spawn(move || {
        for message in responses.flatten() {
            if let Ok(response) = message.body().deserialize::<(u32, HashMap<String, OwnedValue>)>() {
                let _ = sender.send(response);
                return;
            }
        }
    });
    match receiver.recv_timeout(CONFIRM_WAIT) {
        Ok((0, results)) => Ok(results),
        Ok((1, _)) => Err("用户取消了".into()),
        Ok((code, _)) => Err(format!("门户返回 {code}")),
        Err(_) => Err("门户一直没有回应".into()),
    }
}

/// 听门户的 `Activated`：按下了哪个快捷键
fn listen(bus: &'static Connection) {
    let rule = MatchRule::builder().msg_type(MessageType::Signal).interface(SHORTCUTS).and_then(|rule| rule.member("Activated")).map(|rule| rule.build());
    let signals = match rule.and_then(|rule| MessageIterator::for_match_rule(rule, bus, Some(16))) {
        Ok(signals) => signals,
        Err(error) => {
            tracing::warn!("全局快捷键：听不了门户的信号：{error}");
            return;
        }
    };
    let _ = std::thread::Builder::new().name("aureole-hotkey-events".into()).spawn(move || {
        for message in signals.flatten() {
            let Ok((session, shortcut, _time, _options)) = message.body().deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>() else {
                continue;
            };
            let handler = with_state(|state| {
                if state.session.as_ref() != Some(&session) {
                    return None;
                }
                let id: u32 = shortcut.strip_prefix("aureole-")?.parse().ok()?;
                state.shortcuts.get(&id).map(|(_, f)| f.clone())
            });
            if let Some(handler) = handler {
                handler();
            }
        }
    });
}
