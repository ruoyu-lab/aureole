//! 播放核心：媒体时钟（`clock`）、画面帧队列（`video`）、声音的环形缓冲和声音线程要做的事（`audio`）、
//! 变速不变调（`stretch`）、引擎线程（`session`）。和平台无关，测试里用自己定的时刻、自己驱动的声音输出就能跑。

mod bounds;
pub(crate) use bounds::Bounds;
pub(crate) mod audio;
pub(crate) mod clock;
pub(crate) mod session;
pub(crate) mod stretch;
pub(crate) mod video;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};

use self::audio::Levels;
use self::clock::Clock;
use self::session::{Command, Notify, OpenOutput, Session};
use self::video::VideoQueue;
use crate::MediaInput;
use crate::subtitle::SubtitleIndex;
use crate::time::MediaTime;

/// 怎么叫画面元素重画一次（暂停时跳转、逐帧以后）。一个播放句柄一份，换文件也不变；元素挂上来时登记
#[derive(Default)]
pub(crate) struct Redraw(Mutex<Option<Box<dyn Fn() + Send + Sync>>>);

impl Redraw {
    pub(crate) fn set(&self, redraw: Option<Box<dyn Fn() + Send + Sync>>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = redraw;
    }

    pub(crate) fn request(&self) {
        if let Some(redraw) = &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            redraw();
        }
    }
}

/// 引擎、渲染线程、主线程一起用的。一次打开一份：换文件时整份换掉，旧引擎线程还没停下也碰不到新的
pub(crate) struct Shared {
    pub(crate) clock: Arc<Clock>,
    pub(crate) video: Arc<VideoQueue>,
    pub(crate) counters: Arc<crate::statistics::Counters>,
    pub(crate) levels: Arc<Levels>,
    /// 内嵌字幕轨里已经读到的字幕（按轨道）：主线程按位置取该显示的
    pub(crate) subtitles: Mutex<Vec<SubtitleIndex>>,
    redraw: Arc<Redraw>,
}

impl Shared {
    pub(crate) fn new(levels: Arc<Levels>, redraw: Arc<Redraw>) -> Self {
        let counters = Arc::new(crate::statistics::Counters::default());
        Self { clock: Arc::new(Clock::new()), video: Arc::new(VideoQueue::new(counters.clone())), counters, levels, subtitles: Mutex::new(Vec::new()), redraw }
    }

    pub(crate) fn request_redraw(&self) {
        self.redraw.request();
    }

    pub(crate) fn subtitles_at(&self, track: usize, time: MediaTime) -> Vec<crate::SubtitleCue> {
        self.subtitles.lock().unwrap_or_else(PoisonError::into_inner).get(track).map_or_else(Vec::new, |list| list.at(time))
    }
}

/// 引擎线程的句柄：发命令；丢掉时让线程停下
pub(crate) struct Engine {
    commands: Sender<Command>,
    worker: std::thread::Thread,
    closed: Arc<AtomicBool>,
    #[cfg(feature = "network")]
    network: Option<std::sync::Weak<crate::network::Control>>,
}

/// 激活时才确定输出端和播放参数，预加载期间可以随时更改设置。
pub(crate) struct Activation {
    pub shared: Arc<Shared>,
    pub open_output: OpenOutput,
    pub notify: Notify,
    pub device: Option<crate::AudioDevice>,
    pub rate: f64,
    pub looping: bool,
}

/// 预先打开源，等待播放器交出实际的时钟、输出和事件接收端。取消时断开通道，源在原线程释放。
pub(crate) struct Prepared {
    engine: Engine,
    activate: Sender<Activation>,
}

impl Prepared {
    pub(crate) fn start(self, activation: Activation) -> Engine {
        if let Err(error) = self.activate.send(activation) {
            (error.0.notify)(session::Event::Failed(crate::MediaError::invalid("打开媒体的线程已退出")));
        }
        self.engine
    }
}

impl Engine {
    /// 立即打开和预加载用同一条路径。网络解码器记住的 consumer 线程在激活后仍是本线程。
    pub(crate) fn prepare(input: MediaInput) -> Result<Prepared, crate::MediaError> {
        let (activate, activation) = channel::<Activation>();
        let (commands, receiver) = channel();
        #[cfg(feature = "network")]
        let control = match &input {
            MediaInput::Network(n) => Some(crate::network::Control::new(&n.options)),
            _ => None,
        };
        #[cfg(feature = "network")]
        let network = control.as_ref().map(Arc::downgrade);
        let open = move || crate::pipeline::open_input(
            input,
            #[cfg(feature = "network")]
            control,
        );
        let closed = Arc::new(AtomicBool::new(false));
        let cancelled = closed.clone();
        let worker = std::thread::Builder::new().name("aureole-media".into()).spawn(move || {
            if cancelled.load(Ordering::Acquire) { return; }
            let source = open();
            let Ok(start) = activation.recv() else { return };
            if cancelled.load(Ordering::Acquire) { return; }
            match source {
                Ok(source) => Session::new(source, start, cancelled).run(&receiver),
                Err(e) => (start.notify)(session::Event::Failed(e)),
            }
        })?.thread().clone();
        let engine = Self {
            commands,
            worker,
            closed,
            #[cfg(feature = "network")]
            network,
        };
        Ok(Prepared { engine, activate })
    }

    pub(crate) fn send(&self, cmd: Command) {
        let _ = self.commands.send(cmd);
        self.worker.unpark();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // 关闭优先于积压的跳转和切轨。空闲线程由命令通道断开或 unpark 唤醒。
        self.closed.store(true, Ordering::Release);
        #[cfg(feature = "network")]
        if let Some(network) = self.network.as_ref().and_then(std::sync::Weak::upgrade) { network.close(); }
        self.worker.unpark();
    }
}
