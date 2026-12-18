//! Linux，都走会话总线（D-Bus）：
//!
//! - 屏幕常亮：门户的 `Inhibit`（不让空闲、不让挂起），关掉时关它给的请求；没有门户时用屏保接口的 `Inhibit`。
//!   连会话总线会阻塞，所以在一个后台线程上按顺序做，调用方马上返回
//! - 应用图标上的数字：发启动器条目的 `Update` 信号（`application://<可执行文件名>.desktop`，打包工具装的 .desktop 用这个名字），
//!   程序坞、任务栏的扩展认它
//! - 安全存储：Secret Service（GNOME 密钥环、KWallet）。按属性"应用的标识 + 键"找；密钥环锁着时系统弹出解锁的窗口，
//!   最多等两分钟；没有密钥环服务（没有桌面会话）时是不支持
//! - 开机自启：`~/.config/autostart/<可执行文件名>.desktop`（XDG 的自动启动，GNOME、KDE 等都认），AppImage 记它自己的路径

use std::collections::HashMap;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as MessageType;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use crate::PlatformError;
use crate::system::linux::bus;

// ---------- 后台线程 ----------

enum Job {
    KeepAwake(bool),
    Badge(u32),
}

/// 在后台线程上按顺序做（连会话总线、调用都会阻塞）
fn post(job: Job) -> bool {
    static WORKER: OnceLock<Option<Mutex<Sender<Job>>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (sender, receiver) = channel::<Job>();
        let spawned = std::thread::Builder::new().name("aureole-device".into()).spawn(move || {
            let mut inhibit: Option<Inhibit> = None;
            for job in receiver {
                let Some(bus) = bus() else { continue };
                match job {
                    Job::KeepAwake(true) if inhibit.is_none() => inhibit = Inhibit::start(bus),
                    Job::KeepAwake(false) => {
                        if let Some(held) = inhibit.take() {
                            held.stop(bus);
                        }
                    }
                    Job::KeepAwake(true) => {}
                    Job::Badge(count) => send_badge(bus, count),
                }
            }
        });
        spawned.ok().map(|_| Mutex::new(sender))
    });
    match worker {
        Some(sender) => sender.lock().unwrap_or_else(|e| e.into_inner()).send(job).is_ok(),
        None => false,
    }
}

// ---------- 屏幕常亮 ----------

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

enum Inhibit {
    /// 门户给的请求，关掉它就恢复
    Portal(OwnedObjectPath),
    /// 屏保接口给的号
    ScreenSaver(u32),
}

impl Inhibit {
    fn start(bus: &Connection) -> Option<Self> {
        // 4：不让挂起，8：不让空闲（屏幕变暗、锁屏）
        let options: HashMap<&str, Value> = HashMap::from([("reason", Value::from("应用要求屏幕保持亮着"))]);
        let portal = bus.call_method(Some(PORTAL), PORTAL_PATH, Some("org.freedesktop.portal.Inhibit"), "Inhibit", &("", 4u32 | 8u32, options));
        if let Ok(reply) = portal
            && let Ok(handle) = reply.body().deserialize::<OwnedObjectPath>()
        {
            return Some(Self::Portal(handle));
        }
        let name = super::app_identity();
        let screensaver = bus.call_method(
            Some("org.freedesktop.ScreenSaver"),
            "/org/freedesktop/ScreenSaver",
            Some("org.freedesktop.ScreenSaver"),
            "Inhibit",
            &(name.as_str(), "应用要求屏幕保持亮着"),
        );
        match screensaver.and_then(|reply| reply.body().deserialize::<u32>()) {
            Ok(cookie) => Some(Self::ScreenSaver(cookie)),
            Err(error) => {
                tracing::warn!("屏幕常亮：门户和屏保接口都用不了：{error}");
                None
            }
        }
    }

    fn stop(self, bus: &Connection) {
        let _ = match self {
            Self::Portal(handle) => bus.call_method(Some(PORTAL), handle.as_str(), Some("org.freedesktop.portal.Request"), "Close", &()),
            Self::ScreenSaver(cookie) => {
                bus.call_method(Some("org.freedesktop.ScreenSaver"), "/org/freedesktop/ScreenSaver", Some("org.freedesktop.ScreenSaver"), "UnInhibit", &(cookie,))
            }
        };
    }
}

pub(super) fn set_keep_awake(on: bool) -> bool {
    post(Job::KeepAwake(on))
}

// ---------- 启动器上的数字 ----------

pub(super) fn set_badge(count: u32) -> bool {
    post(Job::Badge(count))
}

fn send_badge(bus: &Connection, count: u32) {
    let uri = format!("application://{}.desktop", desktop_name());
    let properties: HashMap<&str, Value> = HashMap::from([("count", Value::from(i64::from(count))), ("count-visible", Value::from(count > 0))]);
    if let Err(error) = bus.emit_signal(None::<&str>, "/org/aureole/launcher", "com.canonical.Unity.LauncherEntry", "Update", &(uri, properties)) {
        tracing::warn!("应用图标上的数字：发不出信号：{error}");
    }
}

/// .desktop 的名字：可执行文件名（和窗口的类名、打包工具装的一样）
pub(crate) fn desktop_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.file_stem().map(|stem| stem.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "aureole".to_owned())
}

// ---------- 开机自启 ----------

/// 自动启动的 .desktop 文件
fn autostart_path() -> Option<std::path::PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| std::path::Path::new(&home).join(".config")))?;
    Some(config.join("autostart").join(format!("{}.desktop", desktop_name())))
}

/// .desktop 的 `Exec` 里一个参数的写法：带空格、引号这些时用双引号括起来，里面的 `"`、`` ` ``、`$`、`\` 前面加 `\`；
/// 字符串值自己的转义在引号的规则之前，所以反斜杠再翻一倍，`%` 写成 `%%`
fn exec_argument(argument: &str) -> String {
    if !argument.is_empty() && argument.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+,:@".contains(c)) {
        return argument.to_owned();
    }
    let mut quoted = String::from("\"");
    for c in argument.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted.replace('\\', r"\\").replace('%', "%%")
}

pub(super) fn set_launch_at_login(on: bool) -> Result<(), PlatformError> {
    let path = autostart_path().ok_or_else(|| PlatformError::System("不知道用户的配置目录".into()))?;
    if !on {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(failed(&format!("删不了 {}", path.display()), e)),
            _ => Ok(()),
        };
    }
    let program = super::launch_program()?;
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName={}\nExec={}\nX-GNOME-Autostart-enabled=true\n",
        desktop_name(),
        exec_argument(&program.to_string_lossy())
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| failed(&format!("建不了 {}", parent.display()), e))?;
    }
    std::fs::write(&path, entry).map_err(|e| failed(&format!("写不了 {}", path.display()), e))
}

pub(super) fn launches_at_login() -> bool {
    let Some(text) = autostart_path().and_then(|path| std::fs::read_to_string(path).ok()) else { return false };
    !text.lines().map(str::trim).any(|line| line == "Hidden=true" || line == "X-GNOME-Autostart-enabled=false")
}

// ---------- Secret Service ----------

const SECRETS: &str = "org.freedesktop.secrets";
const SECRETS_PATH: &str = "/org/freedesktop/secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const ITEM: &str = "org.freedesktop.Secret.Item";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
/// 等用户在解锁窗口里输密码最多这么久
const PROMPT_WAIT: Duration = Duration::from_secs(120);

/// 密钥环里的一条秘密：会话、参数、内容、类型
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

fn failed(what: &str, error: impl std::fmt::Display) -> PlatformError {
    PlatformError::System(format!("{what}：{error}").into())
}

fn secrets_bus() -> Result<&'static Connection, PlatformError> {
    bus().ok_or_else(|| PlatformError::Unsupported("没有会话总线（没有桌面会话），用不了密钥环".into()))
}

fn attributes<'a>(service: &'a str, key: &'a str) -> HashMap<&'a str, &'a str> {
    HashMap::from([("application", service), ("aureole-key", key), ("xdg:schema", "org.aureole.Secret")])
}

/// 不加密的会话（同一台机器上经会话总线传，和别的程序一样）
fn open_session(bus: &Connection) -> Result<OwnedObjectPath, PlatformError> {
    let reply = bus.call_method(Some(SECRETS), SECRETS_PATH, Some(SERVICE), "OpenSession", &("plain", Value::from(""))).map_err(|error| match error {
        zbus::Error::MethodError(name, _, _) if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown" => {
            PlatformError::Unsupported("没有密钥环服务（Secret Service）".into())
        }
        error => failed("连密钥环", error),
    })?;
    let (_output, session) = reply.body().deserialize::<(OwnedValue, OwnedObjectPath)>().map_err(|error| failed("连密钥环", error))?;
    Ok(session)
}

/// 找这个应用的这一条：没锁的、锁着的
fn search(bus: &Connection, service: &str, key: &str) -> Result<Vec<OwnedObjectPath>, PlatformError> {
    let reply = bus.call_method(Some(SECRETS), SECRETS_PATH, Some(SERVICE), "SearchItems", &(attributes(service, key),)).map_err(|error| failed("找密钥环里的条目", error))?;
    let (mut unlocked, locked) = reply.body().deserialize::<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>)>().map_err(|error| failed("找密钥环里的条目", error))?;
    if !locked.is_empty() {
        unlocked.extend(unlock(bus, locked)?);
    }
    Ok(unlocked)
}

/// 解锁（要用户输密码时等解锁窗口），返回解开了的
fn unlock(bus: &Connection, objects: Vec<OwnedObjectPath>) -> Result<Vec<OwnedObjectPath>, PlatformError> {
    let reply = bus.call_method(Some(SECRETS), SECRETS_PATH, Some(SERVICE), "Unlock", &(objects,)).map_err(|error| failed("解锁密钥环", error))?;
    let (unlocked, prompt) = reply.body().deserialize::<(Vec<OwnedObjectPath>, OwnedObjectPath)>().map_err(|error| failed("解锁密钥环", error))?;
    if prompt.as_str() == "/" {
        return Ok(unlocked);
    }
    let result = run_prompt(bus, &prompt)?;
    Ok(Vec::<OwnedObjectPath>::try_from(result).unwrap_or_default())
}

/// 弹出系统的窗口（解锁、确认），等用户做完；用户取消时是拒绝
fn run_prompt(bus: &Connection, prompt: &OwnedObjectPath) -> Result<OwnedValue, PlatformError> {
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface(PROMPT)
        .and_then(|rule| rule.member("Completed"))
        .and_then(|rule| rule.path(prompt.as_str()))
        .map(|rule| rule.build())
        .map_err(|error| failed("等密钥环的窗口", error))?;
    let signals = MessageIterator::for_match_rule(rule, bus, Some(4)).map_err(|error| failed("等密钥环的窗口", error))?;
    bus.call_method(Some(SECRETS), prompt.as_str(), Some(PROMPT), "Prompt", &("",)).map_err(|error| failed("弹出密钥环的窗口", error))?;
    // 信号在别的线程上等，好设个上限（用户一直不理时不至于永远卡住）
    let (sender, receiver) = channel();
    let _ = std::thread::Builder::new().name("aureole-secret-prompt".into()).spawn(move || {
        for message in signals.flatten() {
            if let Ok(completed) = message.body().deserialize::<(bool, OwnedValue)>() {
                let _ = sender.send(completed);
                return;
            }
        }
    });
    match receiver.recv_timeout(PROMPT_WAIT) {
        Ok((false, result)) => Ok(result),
        Ok((true, _)) => Err(PlatformError::Denied("用户取消了密钥环的窗口".into())),
        Err(_) => Err(PlatformError::Denied("密钥环的窗口一直没有回应".into())),
    }
}

pub(super) fn read_secret(service: &str, key: &str) -> Result<Option<Vec<u8>>, PlatformError> {
    let bus = secrets_bus()?;
    let session = open_session(bus)?;
    let Some(item) = search(bus, service, key)?.into_iter().next() else { return Ok(None) };
    let reply = bus.call_method(Some(SECRETS), item.as_str(), Some(ITEM), "GetSecret", &(&session,)).map_err(|error| failed("读密钥环", error))?;
    let (_, _, value, _) = reply.body().deserialize::<Secret>().map_err(|error| failed("读密钥环", error))?;
    Ok(Some(value))
}

pub(super) fn write_secret(service: &str, key: &str, value: &[u8]) -> Result<(), PlatformError> {
    let bus = secrets_bus()?;
    let session = open_session(bus)?;
    let reply = bus.call_method(Some(SECRETS), SECRETS_PATH, Some(SERVICE), "ReadAlias", &("default",)).map_err(|error| failed("找默认的密钥环", error))?;
    let collection = reply.body().deserialize::<OwnedObjectPath>().map_err(|error| failed("找默认的密钥环", error))?;
    if collection.as_str() == "/" {
        return Err(PlatformError::Unsupported("没有默认的密钥环".into()));
    }
    unlock(bus, vec![collection.clone()])?;
    let label = format!("{service} {key}");
    let attributes: HashMap<String, String> = attributes(service, key).into_iter().map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
    let properties: HashMap<&str, Value> = HashMap::from([
        ("org.freedesktop.Secret.Item.Label", Value::from(label)),
        ("org.freedesktop.Secret.Item.Attributes", Value::from(attributes)),
    ]);
    let secret = (ObjectPath::from(&session), Vec::<u8>::new(), value.to_vec(), "application/octet-stream");
    let reply = bus.call_method(Some(SECRETS), collection.as_str(), Some(COLLECTION), "CreateItem", &(properties, secret, true)).map_err(|error| failed("写密钥环", error))?;
    let (item, prompt) = reply.body().deserialize::<(OwnedObjectPath, OwnedObjectPath)>().map_err(|error| failed("写密钥环", error))?;
    if item.as_str() == "/" && prompt.as_str() != "/" {
        run_prompt(bus, &prompt)?;
    }
    Ok(())
}

pub(super) fn delete_secret(service: &str, key: &str) -> Result<(), PlatformError> {
    let bus = secrets_bus()?;
    for item in search(bus, service, key)? {
        let reply = bus.call_method(Some(SECRETS), item.as_str(), Some(ITEM), "Delete", &()).map_err(|error| failed("删密钥环里的一条", error))?;
        let prompt = reply.body().deserialize::<OwnedObjectPath>().map_err(|error| failed("删密钥环里的一条", error))?;
        if prompt.as_str() != "/" {
            run_prompt(bus, &prompt)?;
        }
    }
    Ok(())
}
