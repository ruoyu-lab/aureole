//! 和系统打交道的播放状态："正在播放"（控制中心、锁屏、媒体键）、播放期间防休眠。
//!
//! 同一时刻只有一个播放句柄占着"正在播放"：最近开始放、并且给了 [`NowPlaying`] 的那个。
//! 具体怎么调系统在 `platform` 里；这里只有和平台无关的类型和"谁占着"的规则。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

/// 系统枚举出的声音输出端点。标识只在当前设备连接期间有效，名字可能重复。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    pub(crate) id: String,
    pub(crate) name: String,
}

impl AudioDevice {
    /// 当前系统分配的设备标识
    pub fn id(&self) -> &str { &self.id }

    /// 用于菜单显示的设备名
    pub fn name(&self) -> &str { &self.name }
}

/// 查询可单独指定给播放器的输出设备。系统默认输出始终用 `None` 表示，不占一个条目。
/// macOS 和 Windows 列出当前可用的输出端点，其余平台通过系统选路，返回空列表。
pub fn audio_devices() -> Result<Vec<AudioDevice>, crate::MediaError> {
    crate::platform::audio_devices()
}

/// 系统"正在播放"里显示的信息，以及"上一首/下一首"按钮做什么（默认跟随队列）
#[derive(Clone, Default)]
pub struct NowPlaying {
    pub(crate) title: Option<String>,
    pub(crate) artist: Option<String>,
    pub(crate) album: Option<String>,
    pub(crate) on_next: Option<Rc<dyn Fn()>>,
    pub(crate) on_previous: Option<Rc<dyn Fn()>>,
}

impl NowPlaying {
    /// 标题
    pub fn new(title: impl Into<String>) -> Self {
        Self { title: Some(title.into()), ..Self::default() }
    }

    /// 艺术家
    pub fn artist(mut self, artist: impl Into<String>) -> Self {
        self.artist = Some(artist.into());
        self
    }

    /// 专辑
    pub fn album(mut self, album: impl Into<String>) -> Self {
        self.album = Some(album.into());
        self
    }

    /// 按了"下一首"（耳机、键盘的媒体键、控制中心）
    pub fn on_next(mut self, f: impl Fn() + 'static) -> Self {
        self.on_next = Some(Rc::new(f));
        self
    }

    /// 按了"上一首"
    pub fn on_previous(mut self, f: impl Fn() + 'static) -> Self {
        self.on_previous = Some(Rc::new(f));
        self
    }
}

impl fmt::Debug for NowPlaying {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NowPlaying")
            .field("title", &self.title)
            .field("artist", &self.artist)
            .field("album", &self.album)
            .field("on_next", &self.on_next.is_some())
            .field("on_previous", &self.on_previous.is_some())
            .finish()
    }
}

/// 系统交来的按钮（只有有系统集成的平台用得到）
#[cfg_attr(not(any(target_vendor = "apple", windows, target_os = "linux")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RemoteCommand {
    Play,
    Pause,
    /// 播放暂停二合一的键（macOS、iOS、Linux 有；Windows 的媒体键分开报播放、暂停）
    #[cfg_attr(windows, allow(dead_code))]
    Toggle,
    Stop,
    Next,
    Previous,
    /// 拖了控制中心的进度条（秒）
    SeekTo(f64),
}

/// 按钮交给谁处理（返回处理了没有）
#[cfg_attr(not(any(target_vendor = "apple", windows, target_os = "linux")), allow(dead_code))]
pub(crate) struct RemoteHandlers {
    pub(crate) handle: Rc<dyn Fn(RemoteCommand) -> bool>,
}

/// 交给系统显示的
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct NowPlayingInfo {
    pub(crate) next: bool,
    pub(crate) previous: bool,
    pub(crate) title: Option<String>,
    pub(crate) artist: Option<String>,
    pub(crate) album: Option<String>,
    /// 秒
    pub(crate) duration: Option<f64>,
    /// 秒
    pub(crate) position: f64,
    pub(crate) playing: bool,
    pub(crate) rate: f64,
}

thread_local! {
    /// 现在占着"正在播放"的句柄编号和接管对象
    static OWNER: RefCell<Option<(u64, crate::platform::NowPlayingCenter)>> = const { RefCell::new(None) };
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
}

/// 每个播放句柄一个：占"正在播放"、拿防休眠
pub(crate) struct SystemSession {
    id: u64,
    keep_awake: Option<crate::platform::KeepAwake>,
}

impl SystemSession {
    pub(crate) fn new() -> Self {
        let id = NEXT_ID.with(|n| {
            let id = n.get();
            n.set(id + 1);
            id
        });
        Self { id, keep_awake: None }
    }

    /// 编号（进程里唯一，播放句柄也用它）
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// 播放状态变了：开始放就拿防休眠，停下就放掉
    pub(crate) fn set_playing(&mut self, playing: bool, video: bool) {
        if playing && self.keep_awake.is_none() {
            self.keep_awake = crate::platform::KeepAwake::new(video);
        } else if !playing {
            self.keep_awake = None;
        }
    }

    /// 占住"正在播放"（别的句柄占着就抢过来）
    pub(crate) fn claim(&self, handlers: RemoteHandlers) {
        if self.owns_now_playing() {
            return;
        }
        // 先放掉旧的（撤掉它的按钮；在借用外面丢），再装新的
        OWNER.with(|o| o.borrow_mut().take());
        let center = crate::platform::NowPlayingCenter::install(handlers);
        OWNER.with(|o| *o.borrow_mut() = center.map(|center| (self.id, center)));
    }

    /// 占着的话更新显示的信息
    pub(crate) fn update(&self, info: &NowPlayingInfo) {
        OWNER.with(|o| {
            if let Some((current, center)) = &*o.borrow()
                && *current == self.id
            {
                center.update(info);
            }
        });
    }

    /// 不占了（放完、停下、换了文件、句柄丢掉）
    pub(crate) fn release(&self) {
        // 取出来，出了借用再丢（丢的时候撤按钮，系统可能同步回调过来）
        let _old = OWNER.with(|o| {
            let mut owner = o.borrow_mut();
            if owner.as_ref().is_some_and(|(current, _)| *current == self.id) { owner.take() } else { None }
        });
    }

    pub(crate) fn owns_now_playing(&self) -> bool {
        OWNER.with(|o| o.borrow().as_ref().is_some_and(|(current, _)| *current == self.id))
    }
}

impl Drop for SystemSession {
    fn drop(&mut self) {
        self.release();
    }
}
