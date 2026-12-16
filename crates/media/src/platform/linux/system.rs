//! Linux 的系统集成，都走会话总线：
//! - "正在播放"和媒体键：MPRIS（桌面的媒体浮窗、锁屏、键盘和耳机的媒体键都认它）。在总线上登记
//!   `org.mpris.MediaPlayer2.<程序名>.instance<进程号>`，答别人来读的状态，按钮投回主线程交给播放器；
//! - 防休眠：放视频时不让屏幕变暗、不睡，只放声音时只是不睡。按桌面依次试：GNOME 的会话管理器（`org.gnome.SessionManager`）、
//!   通用的屏保和电源管理接口（`org.freedesktop.ScreenSaver`、`org.freedesktop.PowerManagement`，KDE 等），最后是桌面门户
//!   （GNOME 的门户对没有应用编号的程序不登记，所以排在后面）。登记跟着总线连接走，连接一直拿着，放掉时撤掉。
//!
//! 连总线、登记名字要等回答，都放在后台线程上做，不卡主线程。

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use aureole_core::MainThreadSender;
use zbus::blocking::Connection;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use crate::system::{NowPlayingInfo, RemoteCommand, RemoteHandlers};

const PATH: &str = "/org/mpris/MediaPlayer2";
const TRACK: &str = "/org/aureole/track/1";

/// 会话总线（第一次用时连；连不上时没有系统集成）
fn session_bus() -> Option<Connection> {
    zbus::blocking::connection::Builder::session().and_then(|b| b.method_timeout(Duration::from_secs(2)).build()).ok()
}

/// 程序名：MPRIS 的名字和显示的名字（只留字母、数字、下划线）
fn program_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "aureole".into())
}

// ---------- 防休眠 ----------

/// 拿到的防休眠（连接拉着：总线上的登记跟着连接走）
enum Held {
    Gnome(Connection, u32),
    ScreenSaver(Connection, u32),
    PowerManagement(Connection, u32),
    Portal(Connection, OwnedObjectPath),
}

impl Held {
    fn release(self) {
        let _ = match self {
            Self::Gnome(bus, cookie) => bus.call_method(Some("org.gnome.SessionManager"), "/org/gnome/SessionManager", Some("org.gnome.SessionManager"), "Uninhibit", &cookie),
            Self::ScreenSaver(bus, cookie) => {
                bus.call_method(Some("org.freedesktop.ScreenSaver"), "/org/freedesktop/ScreenSaver", Some("org.freedesktop.ScreenSaver"), "UnInhibit", &cookie)
            }
            Self::PowerManagement(bus, cookie) => bus.call_method(
                Some("org.freedesktop.PowerManagement"),
                "/org/freedesktop/PowerManagement/Inhibit",
                Some("org.freedesktop.PowerManagement.Inhibit"),
                "UnInhibit",
                &cookie,
            ),
            Self::Portal(bus, handle) => bus.call_method(Some("org.freedesktop.portal.Desktop"), handle.as_str(), Some("org.freedesktop.portal.Request"), "Close", &()),
        };
    }
}

#[derive(Default)]
struct KeepState {
    held: Option<Held>,
    /// 已经放掉了：后台线程拿到以后马上放
    released: bool,
}

/// 播放期间拿着：放视频时屏幕和电脑都不睡，只放声音时只让电脑不睡
pub(crate) struct KeepAwake {
    state: Arc<Mutex<KeepState>>,
}

impl KeepAwake {
    pub(crate) fn new(video: bool) -> Option<Self> {
        let state = Arc::new(Mutex::new(KeepState::default()));
        let shared = state.clone();
        std::thread::Builder::new()
            .name("aureole-media-inhibit".into())
            .spawn(move || {
                let Some(held) = inhibit(video) else { return };
                let mut s = shared.lock().unwrap_or_else(PoisonError::into_inner);
                if s.released {
                    drop(s);
                    held.release();
                } else {
                    s.held = Some(held);
                }
            })
            .ok()?;
        Some(Self { state })
    }
}

/// 按桌面依次试，拿到一个就行
fn inhibit(video: bool) -> Option<Held> {
    let bus = session_bus()?;
    let reason = if video { "正在放视频" } else { "正在放声音" };
    let cookie = |reply: zbus::Result<zbus::Message>| reply.ok().and_then(|m| m.body().deserialize::<u32>().ok());
    // GNOME：4 不睡，8 不当成空闲（屏幕不变暗、不锁）
    let flags: u32 = if video { 4 | 8 } else { 4 };
    let gnome = bus.call_method(Some("org.gnome.SessionManager"), "/org/gnome/SessionManager", Some("org.gnome.SessionManager"), "Inhibit", &(program_name(), 0u32, reason, flags));
    if let Some(c) = cookie(gnome) {
        return Some(Held::Gnome(bus, c));
    }
    if video {
        let saver = bus.call_method(Some("org.freedesktop.ScreenSaver"), "/org/freedesktop/ScreenSaver", Some("org.freedesktop.ScreenSaver"), "Inhibit", &(program_name(), reason));
        if let Some(c) = cookie(saver) {
            return Some(Held::ScreenSaver(bus, c));
        }
    } else {
        let power = bus.call_method(
            Some("org.freedesktop.PowerManagement"),
            "/org/freedesktop/PowerManagement/Inhibit",
            Some("org.freedesktop.PowerManagement.Inhibit"),
            "Inhibit",
            &(program_name(), reason),
        );
        if let Some(c) = cookie(power) {
            return Some(Held::PowerManagement(bus, c));
        }
    }
    let options: HashMap<&str, Value<'_>> = HashMap::from([("reason", Value::from(reason))]);
    let handle = bus
        .call_method(Some("org.freedesktop.portal.Desktop"), "/org/freedesktop/portal/desktop", Some("org.freedesktop.portal.Inhibit"), "Inhibit", &("", flags, options))
        .ok()?
        .body()
        .deserialize::<OwnedObjectPath>()
        .ok()?;
    Some(Held::Portal(bus, handle))
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        s.released = true;
        if let Some(held) = s.held.take() {
            drop(s);
            // 放掉也要等回答：后台做
            let _ = std::thread::Builder::new().name("aureole-media-inhibit".into()).spawn(move || held.release());
        }
    }
}

// ---------- MPRIS ----------

thread_local! {
    /// 按钮交给谁（主线程上）：总线线程上来的调用投回主线程以后在这里找
    static HANDLERS: RefCell<Option<RemoteHandlers>> = const { RefCell::new(None) };
}

/// 在主线程上处理系统交来的按钮
fn deliver(cmd: RemoteCommand) {
    // 回调可以关闭或切换播放器，先释放 HANDLERS 的借用。
    if let Some(handle) = HANDLERS.with_borrow(|h| h.as_ref().map(|h| h.handle.clone())) {
        handle(cmd);
    }
}

/// 别人来读的状态（总线线程读、后台线程写）
#[derive(Clone, Default)]
struct State {
    info: NowPlayingInfo,
    /// `info.position` 是什么时候的（在放时读位置要往后推算）
    at: Option<Instant>,
}

impl State {
    /// 此刻的位置（微秒）
    fn position_us(&self) -> i64 {
        let mut secs = self.info.position;
        if self.info.playing
            && let Some(at) = self.at
        {
            secs += at.elapsed().as_secs_f64() * self.info.rate;
        }
        if let Some(d) = self.info.duration {
            secs = secs.min(d);
        }
        (secs.max(0.0) * 1e6) as i64
    }

    fn status(&self) -> &'static str {
        if self.info.playing { "Playing" } else { "Paused" }
    }

    fn metadata(&self) -> HashMap<String, OwnedValue> {
        let mut m = HashMap::new();
        let mut put = |k: &str, v: Value<'_>| {
            if let Ok(v) = v.try_into() {
                m.insert(k.to_owned(), v);
            }
        };
        put("mpris:trackid", Value::from(ObjectPath::from_static_str_unchecked(TRACK)));
        if let Some(d) = self.info.duration {
            put("mpris:length", Value::from((d * 1e6) as i64));
        }
        if let Some(t) = &self.info.title {
            put("xesam:title", Value::from(t.as_str()));
        }
        if let Some(a) = &self.info.artist {
            put("xesam:artist", Value::from(vec![a.as_str()]));
        }
        if let Some(a) = &self.info.album {
            put("xesam:album", Value::from(a.as_str()));
        }
        m
    }
}

type Shared = Arc<Mutex<State>>;

fn read(state: &Shared) -> State {
    state.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// `org.mpris.MediaPlayer2`：程序本身
struct Root {
    identity: String,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {}
    fn quit(&self) {}
    #[zbus(property)]
    fn can_quit(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn can_raise(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn identity(&self) -> String {
        self.identity.clone()
    }
    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }
    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

/// `org.mpris.MediaPlayer2.Player`：播放控制
struct Player {
    state: Shared,
    sender: MainThreadSender,
}

impl Player {
    fn send(&self, cmd: RemoteCommand) {
        self.sender.send(move || deliver(cmd));
    }
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    fn play(&self) {
        self.send(RemoteCommand::Play);
    }
    fn pause(&self) {
        self.send(RemoteCommand::Pause);
    }
    fn play_pause(&self) {
        self.send(RemoteCommand::Toggle);
    }
    fn stop(&self) {
        self.send(RemoteCommand::Stop);
    }
    fn next(&self) {
        self.send(RemoteCommand::Next);
    }
    fn previous(&self) {
        self.send(RemoteCommand::Previous);
    }
    /// 往前、往后挪 `offset` 微秒
    fn seek(&self, offset: i64) {
        let at = (read(&self.state).position_us() + offset).max(0);
        self.send(RemoteCommand::SeekTo(at as f64 / 1e6));
    }
    /// 跳到 `position` 微秒（曲目编号不对时不理）
    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        if track_id.as_str() == TRACK && position >= 0 {
            self.send(RemoteCommand::SeekTo(position as f64 / 1e6));
        }
    }
    fn open_uri(&self, _uri: &str) {}

    #[zbus(property)]
    fn playback_status(&self) -> String {
        read(&self.state).status().into()
    }
    #[zbus(property)]
    fn rate(&self) -> f64 {
        read(&self.state).info.rate
    }
    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        0.25
    }
    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        4.0
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        read(&self.state).metadata()
    }
    #[zbus(property)]
    fn position(&self) -> i64 {
        read(&self.state).position_us()
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        read(&self.state).info.next
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        read(&self.state).info.previous
    }
    #[zbus(property)]
    fn can_play(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_pause(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        read(&self.state).info.duration.is_some()
    }
    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
}

enum Message {
    Update(NowPlayingInfo),
    Stop,
}

/// 接管了"正在播放"：后台线程拿着总线连接；丢掉时撤掉名字
pub(crate) struct NowPlayingCenter {
    to_worker: Sender<Message>,
}

impl NowPlayingCenter {
    pub(crate) fn install(handlers: RemoteHandlers) -> Option<Self> {
        let state = Arc::new(Mutex::new(State::default()));
        HANDLERS.with_borrow_mut(|h| *h = Some(handlers));
        let sender = aureole_core::main_thread_sender();
        let (to_worker, inbox) = channel();
        std::thread::Builder::new()
            .name("aureole-media-mpris".into())
            .spawn(move || {
                let name = program_name();
                let bus_name = format!("org.mpris.MediaPlayer2.{}.instance{}", name.replace(|c: char| !c.is_ascii_alphanumeric() && c != '_', "_"), std::process::id());
                let bus = zbus::blocking::connection::Builder::session()
                    .and_then(|b| b.name(bus_name))
                    .and_then(|b| b.serve_at(PATH, Root { identity: name }))
                    .and_then(|b| b.serve_at(PATH, Player { state: state.clone(), sender }))
                    .and_then(|b| b.build());
                let bus = match bus {
                    Ok(bus) => bus,
                    Err(e) => {
                        tracing::debug!("连不上会话总线，没有\"正在播放\"：{e}");
                        return;
                    }
                };
                while let Ok(Message::Update(info)) = inbox.recv() {
                    update(&bus, &state, info);
                }
                // 丢掉连接：名字和对象跟着没了
            })
            .ok()?;
        Some(Self { to_worker })
    }

    pub(crate) fn update(&self, info: &NowPlayingInfo) {
        let _ = self.to_worker.send(Message::Update(info.clone()));
    }
}

impl Drop for NowPlayingCenter {
    fn drop(&mut self) {
        let _ = self.to_worker.send(Message::Stop);
        HANDLERS.with_borrow_mut(|h| *h = None);
    }
}

/// 记下新状态，告诉总线上的人哪些变了；位置跳了（不是按速度走过去的）时发 `Seeked`
fn update(bus: &Connection, state: &Shared, info: NowPlayingInfo) {
    let (old, new) = {
        let mut s = state.lock().unwrap_or_else(PoisonError::into_inner);
        let old = s.clone();
        s.info = info;
        s.at = Some(Instant::now());
        (old, s.clone())
    };
    let mut changed: HashMap<&str, Value<'_>> = HashMap::new();
    if old.status() != new.status() || old.at.is_none() {
        changed.insert("PlaybackStatus", Value::from(new.status()));
    }
    if old.info.rate != new.info.rate || old.at.is_none() {
        changed.insert("Rate", Value::from(new.info.rate));
    }
    if (old.info.title.clone(), old.info.artist.clone(), old.info.album.clone(), old.info.duration) != (new.info.title.clone(), new.info.artist.clone(), new.info.album.clone(), new.info.duration) || old.at.is_none() {
        changed.insert("Metadata", Value::from(new.metadata()));
        changed.insert("CanSeek", Value::from(new.info.duration.is_some()));
    }
    if old.info.next != new.info.next { changed.insert("CanGoNext", Value::from(new.info.next)); }
    if old.info.previous != new.info.previous { changed.insert("CanGoPrevious", Value::from(new.info.previous)); }
    if !changed.is_empty() {
        let _ = bus.emit_signal(None::<&str>, PATH, "org.freedesktop.DBus.Properties", "PropertiesChanged", &("org.mpris.MediaPlayer2.Player", changed, Vec::<&str>::new()));
    }
    if old.at.is_some() && (old.position_us() - new.position_us()).abs() > 1_000_000 {
        let _ = bus.emit_signal(None::<&str>, PATH, "org.mpris.MediaPlayer2.Player", "Seeked", &new.position_us());
    }
}
