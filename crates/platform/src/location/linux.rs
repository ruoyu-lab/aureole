//! Linux：GeoClue2（系统总线上的 `org.freedesktop.GeoClue2`）。每个位置更新建一个客户端（`CreateClient`），
//! 设好应用的名字（桌面靠它问用户、记住授权）、精度、移动距离再开始；位置变了时客户端发 `LocationUpdated`，
//! 带着新位置对象的路径，读它的属性。
//!
//! 建、开始、停都会阻塞，在一个后台线程上按顺序做；一个监听线程收所有客户端的信号，按客户端的路径分给各自的回调。
//! 没有 GeoClue（容器、最小的系统）时是不可用；桌面的代理拒绝了（用户没允许）时是 `Denied`。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as MessageType;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use super::{Fix, LocationFailure, LocationRequest, OnFix};
use crate::PlatformError;

const GEOCLUE: &str = "org.freedesktop.GeoClue2";
const MANAGER_PATH: &str = "/org/freedesktop/GeoClue2/Manager";
const MANAGER: &str = "org.freedesktop.GeoClue2.Manager";
const CLIENT: &str = "org.freedesktop.GeoClue2.Client";
const LOCATION: &str = "org.freedesktop.GeoClue2.Location";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// GeoClue 的精度等级：街区（大概的位置）、精确
const LEVEL_NEIGHBORHOOD: u32 = 5;
const LEVEL_EXACT: u32 = 8;

struct Client {
    /// 建好以后才有
    path: Option<OwnedObjectPath>,
    on_fix: OnFix,
}

static CLIENTS: Mutex<Option<HashMap<u32, Client>>> = Mutex::new(None);
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

fn with_clients<R>(f: impl FnOnce(&mut HashMap<u32, Client>) -> R) -> R {
    f(CLIENTS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}

enum Job {
    Start(u32, LocationRequest),
    Stop(OwnedObjectPath),
}

/// 系统总线，整个进程共用一个连接；连不上时是 `None`，以后也不再试
fn system_bus() -> Option<&'static Connection> {
    static BUS: OnceLock<Option<Connection>> = OnceLock::new();
    BUS.get_or_init(|| zbus::blocking::connection::Builder::system().and_then(|b| b.method_timeout(Duration::from_secs(5)).build()).ok()).as_ref()
}

fn post(job: Job) -> bool {
    static WORKER: OnceLock<Option<Mutex<Sender<Job>>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (sender, receiver) = channel::<Job>();
        let spawned = std::thread::Builder::new().name("aureole-location".into()).spawn(move || {
            let bus = system_bus();
            if let Some(bus) = bus {
                listen(bus);
            }
            for job in receiver {
                match (job, bus) {
                    (Job::Start(id, request), Some(bus)) => {
                        if let Err(failure) = begin(bus, id, request) {
                            let on_fix = with_clients(|clients| clients.get(&id).map(|client| client.on_fix.clone()));
                            if let Some(on_fix) = on_fix {
                                on_fix(Err(failure));
                            }
                        }
                    }
                    (Job::Start(id, _), None) => {
                        let on_fix = with_clients(|clients| clients.get(&id).map(|client| client.on_fix.clone()));
                        if let Some(on_fix) = on_fix {
                            on_fix(Err(LocationFailure::Unavailable("连不上系统总线".into())));
                        }
                    }
                    (Job::Stop(path), Some(bus)) => {
                        let _ = bus.call_method(Some(GEOCLUE), path.as_str(), Some(CLIENT), "Stop", &());
                        let _ = bus.call_method(Some(GEOCLUE), MANAGER_PATH, Some(MANAGER), "DeleteClient", &(&path,));
                    }
                    (Job::Stop(_), None) => {}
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

fn set_property(bus: &Connection, path: &str, name: &str, value: Value<'_>) -> zbus::Result<()> {
    bus.call_method(Some(GEOCLUE), path, Some(PROPERTIES), "Set", &(CLIENT, name, value)).map(|_| ())
}

/// 建客户端、设好、开始
fn begin(bus: &Connection, id: u32, request: LocationRequest) -> Result<(), LocationFailure> {
    let failed = |error: zbus::Error| match error {
        zbus::Error::MethodError(name, message, _) if name.as_str().ends_with("AccessDenied") => {
            let _ = message;
            LocationFailure::Denied
        }
        zbus::Error::MethodError(name, _, _) if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown" => {
            LocationFailure::Unavailable("没有定位服务（GeoClue）".into())
        }
        error => LocationFailure::Failed(error.to_string()),
    };
    let reply = bus.call_method(Some(GEOCLUE), MANAGER_PATH, Some(MANAGER), "CreateClient", &()).map_err(failed)?;
    let path: OwnedObjectPath = reply.body().deserialize().map_err(|e| LocationFailure::Failed(e.to_string()))?;
    let alive = with_clients(|clients| match clients.get_mut(&id) {
        Some(client) => {
            client.path = Some(path.clone());
            true
        }
        None => false,
    });
    if !alive {
        // 建的时候已经停了
        let _ = bus.call_method(Some(GEOCLUE), MANAGER_PATH, Some(MANAGER), "DeleteClient", &(&path,));
        return Ok(());
    }
    let name = crate::device::desktop_name();
    set_property(bus, path.as_str(), "DesktopId", Value::from(name.as_str())).map_err(failed)?;
    let level = if request.precise { LEVEL_EXACT } else { LEVEL_NEIGHBORHOOD };
    set_property(bus, path.as_str(), "RequestedAccuracyLevel", Value::from(level)).map_err(failed)?;
    set_property(bus, path.as_str(), "DistanceThreshold", Value::from(request.distance_filter.max(0.0).round() as u32)).map_err(failed)?;
    bus.call_method(Some(GEOCLUE), path.as_str(), Some(CLIENT), "Start", &()).map_err(failed)?;
    Ok(())
}

/// 读位置对象的属性
fn read_fix(bus: &Connection, location: &OwnedObjectPath) -> Result<Fix, LocationFailure> {
    let reply = bus.call_method(Some(GEOCLUE), location.as_str(), Some(PROPERTIES), "GetAll", &(LOCATION,)).map_err(|e| LocationFailure::Failed(e.to_string()))?;
    let properties: HashMap<String, OwnedValue> = reply.body().deserialize().map_err(|e| LocationFailure::Failed(e.to_string()))?;
    let number = |name: &str| properties.get(name).and_then(|value| f64::try_from(value.clone()).ok());
    // GeoClue 用很小的负数、-1 表示不知道
    let known = |value: Option<f64>| value.filter(|v| *v >= 0.0 && v.is_finite());
    let timestamp = properties
        .get("Timestamp")
        .and_then(|value| <(u64, u64)>::try_from(value.clone()).ok())
        .map(|(seconds, micros)| seconds as f64 * 1000.0 + micros as f64 / 1000.0);
    let altitude = number("Altitude").filter(|v| *v > -1.0e300);
    let mut fix = Fix::new(number("Latitude").unwrap_or_default(), number("Longitude").unwrap_or_default(), number("Accuracy").unwrap_or_default());
    fix.altitude = altitude;
    fix.speed = known(number("Speed"));
    fix.heading = known(number("Heading"));
    if let Some(timestamp) = timestamp {
        fix.timestamp = timestamp;
    }
    Ok(fix)
}

/// 收所有客户端的 `LocationUpdated`，按客户端的路径找回调
fn listen(bus: &'static Connection) {
    let rule = MatchRule::builder().msg_type(MessageType::Signal).interface(CLIENT).and_then(|rule| rule.member("LocationUpdated")).map(|rule| rule.build());
    let signals = match rule.and_then(|rule| MessageIterator::for_match_rule(rule, bus, Some(16))) {
        Ok(signals) => signals,
        Err(error) => {
            tracing::warn!("定位：听不了 GeoClue 的信号：{error}");
            return;
        }
    };
    let _ = std::thread::Builder::new().name("aureole-location-events".into()).spawn(move || {
        for message in signals.flatten() {
            let header = message.header();
            let Some(client) = header.path().map(|path| path.as_str().to_owned()) else { continue };
            let Ok((_old, new)) = message.body().deserialize::<(OwnedObjectPath, OwnedObjectPath)>() else { continue };
            let on_fix = with_clients(|clients| clients.values().find(|c| c.path.as_ref().is_some_and(|p| p.as_str() == client)).map(|c| c.on_fix.clone()));
            if let Some(on_fix) = on_fix {
                on_fix(read_fix(bus, &new));
            }
        }
    });
}

pub(super) fn start(request: LocationRequest, on_fix: OnFix) -> Result<u32, PlatformError> {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    with_clients(|clients| clients.insert(id, Client { path: None, on_fix }));
    if !post(Job::Start(id, request)) {
        with_clients(|clients| clients.remove(&id));
        return Err(PlatformError::System("定位的线程开不出来".into()));
    }
    Ok(id)
}

pub(super) fn stop(id: u32) {
    if let Some(Client { path: Some(path), .. }) = with_clients(|clients| clients.remove(&id)) {
        post(Job::Stop(path));
    }
}
