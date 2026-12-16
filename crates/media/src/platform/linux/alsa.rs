//! ALSA 出声：运行时加载 `libasound.so.2`（没有时报不支持，不在链接时依赖），打开 `default` 设备。
//! 桌面系统上 `default` 经 ALSA 的插件接到 PipeWire（或 PulseAudio），跟着系统的默认输出走，换耳机、蓝牙不用我们管。
//!
//! 在自己的声音线程上跑：等设备有空位、按引擎的格式（交错的 32 位浮点、引擎的采样率、引擎的声道数，不一样时让 ALSA 换）写进去。
//! 被听到的时刻 = 现在 + 设备里还排着的帧（`snd_pcm_delay` 已经含了声卡和声音服务的延迟），所以 [`AudioOutput::latency`] 报零。

use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::thread::JoinHandle;

use libloading::Library;

use crate::engine::audio::{AudioOutput, AudioShared};
use crate::engine::clock::host_now;
use crate::error::MediaError;

/// 设备缓冲要多长（微秒）：50 毫秒，引擎偶尔慢一下也不断
const BUFFER_US: c_uint = 50_000;
/// 一次最多写多少帧（短一点，被听到的时刻算得准）
const CHUNK: usize = 1024;

const SND_PCM_STREAM_PLAYBACK: c_int = 0;
const SND_PCM_FORMAT_FLOAT_LE: c_int = 14;
const SND_PCM_ACCESS_RW_INTERLEAVED: c_int = 3;
const EPIPE: c_int = 32;
const ESTRPIPE: c_int = 86;

type Pcm = *mut c_void;

/// 用到的几个函数（加载以后一直留着）
struct Alsa {
    _lib: Library,
    open: unsafe extern "C" fn(*mut Pcm, *const c_char, c_int, c_int) -> c_int,
    set_params: unsafe extern "C" fn(Pcm, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int,
    avail_update: unsafe extern "C" fn(Pcm) -> c_long,
    wait: unsafe extern "C" fn(Pcm, c_int) -> c_int,
    delay: unsafe extern "C" fn(Pcm, *mut c_long) -> c_int,
    writei: unsafe extern "C" fn(Pcm, *const c_void, c_ulong) -> c_long,
    recover: unsafe extern "C" fn(Pcm, c_int, c_int) -> c_int,
    drop: unsafe extern "C" fn(Pcm) -> c_int,
    close: unsafe extern "C" fn(Pcm) -> c_int,
    strerror: unsafe extern "C" fn(c_int) -> *const c_char,
}

impl Alsa {
    fn load() -> Result<Self, String> {
        // SAFETY: 加载系统的 ALSA 库；下面按它头文件里的签名取函数
        unsafe {
            let lib = Library::new("libasound.so.2").map_err(|e| format!("没有 ALSA 库（libasound.so.2）：{e}"))?;
            macro_rules! get {
                ($name:literal) => {
                    *lib.get(concat!($name, "\0").as_bytes()).map_err(|e| format!("ALSA 库里没有 {}：{e}", $name))?
                };
            }
            Ok(Self {
                open: get!("snd_pcm_open"),
                set_params: get!("snd_pcm_set_params"),
                avail_update: get!("snd_pcm_avail_update"),
                wait: get!("snd_pcm_wait"),
                delay: get!("snd_pcm_delay"),
                writei: get!("snd_pcm_writei"),
                recover: get!("snd_pcm_recover"),
                drop: get!("snd_pcm_drop"),
                close: get!("snd_pcm_close"),
                strerror: get!("snd_strerror"),
                _lib: lib,
            })
        }
    }

    fn error(&self, code: c_int) -> String {
        // SAFETY: snd_strerror 返回静态的字符串
        unsafe { CStr::from_ptr((self.strerror)(code)) }.to_string_lossy().into_owned()
    }
}

/// 开着的输出：丢掉时叫声音线程停下、等它结束
struct Output {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AudioOutput for Output {}

impl Drop for Output {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 打开默认输出（在新的声音线程上），打开失败时返回原因
pub(crate) fn open(shared: Arc<AudioShared>) -> Result<Box<dyn AudioOutput>, MediaError> {
    let stop = Arc::new(AtomicBool::new(false));
    let (ready, opened) = channel();
    let flag = stop.clone();
    let thread = std::thread::Builder::new()
        .name("aureole-media-audio".into())
        .spawn(move || match Device::open(&shared) {
            Ok(device) => {
                let _ = ready.send(Ok(()));
                device.run(&shared, &flag);
            }
            Err(e) => {
                let _ = ready.send(Err(e));
            }
        })
        .map_err(|e| MediaError::AudioDevice(format!("开不了声音线程：{e}").into()))?;
    match opened.recv() {
        Ok(Ok(())) => Ok(Box::new(Output { stop, thread: Some(thread) })),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => Err(MediaError::AudioDevice("声音线程没打开设备就退出了".into())),
    }
}

struct Device {
    alsa: Alsa,
    pcm: Pcm,
}

impl Device {
    fn open(shared: &AudioShared) -> Result<Self, MediaError> {
        let alsa = Alsa::load().map_err(|e| MediaError::AudioDevice(e.into()))?;
        let channels = shared.ring.channels() as c_uint;
        let mut pcm: Pcm = ptr::null_mut();
        // SAFETY: 输出指针指向本地变量；设备名是静态的 C 字符串
        let code = unsafe { (alsa.open)(&mut pcm, c"default".as_ptr(), SND_PCM_STREAM_PLAYBACK, 0) };
        if code < 0 {
            return Err(MediaError::AudioDevice(format!("打不开默认的声音设备：{}", alsa.error(code)).into()));
        }
        // SAFETY: 设备刚打开；格式不一样时 ALSA 自己换采样率（第 6 个参数）
        let code = unsafe { (alsa.set_params)(pcm, SND_PCM_FORMAT_FLOAT_LE, SND_PCM_ACCESS_RW_INTERLEAVED, channels, shared.sample_rate, 1, BUFFER_US) };
        if code < 0 {
            // SAFETY: 设备打开了，关掉
            unsafe { (alsa.close)(pcm) };
            return Err(MediaError::AudioDevice(format!("声音设备不收这种格式（{channels} 声道、{} Hz 浮点）：{}", shared.sample_rate, alsa.error(code)).into()));
        }
        Ok(Self { alsa, pcm })
    }

    /// 写到停下；设备出了收不回来的错时结束（引擎照样走，只是没声音）
    fn run(self, shared: &AudioShared, stop: &AtomicBool) {
        let channels = shared.ring.channels();
        let rate = u64::from(shared.sample_rate.max(1));
        let mut buffer = vec![0f32; CHUNK * channels];
        while !stop.load(Ordering::Acquire) {
            // SAFETY: 设备有效
            let avail = unsafe { (self.alsa.avail_update)(self.pcm) };
            if avail < 0 {
                if !self.recover(avail as c_int) {
                    return;
                }
                continue;
            }
            if avail == 0 {
                // 等到有空位；最多 100 毫秒（好及时看到停下）
                // SAFETY: 同上
                unsafe { (self.alsa.wait)(self.pcm, 100) };
                continue;
            }
            let frames = (avail as usize).min(CHUNK);
            let out = &mut buffer[..frames * channels];
            // 这一块第一帧被听到的时刻：设备里还排着的放完以后
            let mut delay: c_long = 0;
            // SAFETY: 同上；输出指针指向本地变量
            let queued = if unsafe { (self.alsa.delay)(self.pcm, &mut delay) } == 0 { delay.max(0) as u64 } else { 0 };
            shared.render(out, host_now() + queued * 1_000_000_000 / rate);
            let mut written = 0;
            while written < frames && !stop.load(Ordering::Acquire) {
                // SAFETY: 缓冲里还有 `frames - written` 帧，每帧 `channels` 个浮点
                let n = unsafe { (self.alsa.writei)(self.pcm, out[written * channels..].as_ptr().cast(), (frames - written) as c_ulong) };
                if n < 0 {
                    if !self.recover(n as c_int) {
                        return;
                    }
                    continue;
                }
                written += n as usize;
            }
        }
    }

    /// 断流（引擎慢了）、系统睡过：恢复了返回真
    fn recover(&self, code: c_int) -> bool {
        if code != -EPIPE && code != -ESTRPIPE && code != -4 {
            tracing::warn!("声音设备出错，停止出声：{}", self.alsa.error(code));
            return false;
        }
        // SAFETY: 设备有效；安静地恢复
        unsafe { (self.alsa.recover)(self.pcm, code, 1) >= 0 }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: 设备是 open 里打开的，只关一次（先扔掉还没放的，马上停）
        unsafe {
            (self.alsa.drop)(self.pcm);
            (self.alsa.close)(self.pcm);
        }
    }
}
