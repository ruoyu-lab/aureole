//! WASAPI 出声：共享模式、事件驱动，在自己的声音线程上跑。格式按引擎的（交错的 32 位浮点、引擎的采样率），
//! 和设备的混音格式不一样时让系统换（自动转换采样率）。
//!
//! 跟着系统的默认输出走：每秒看一眼默认设备换了没有（插上耳机、换了蓝牙），换了或者设备没了就在新的默认设备上重开。
//! 被听到的时刻 = 现在 + 设备缓冲里还排着的帧；设备自己的延迟（流延迟）由 [`AudioOutput::latency`] 报给引擎。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::channel;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient,
    IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::{SPEAKER_FRONT_LEFT, SPEAKER_FRONT_RIGHT, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::{com_ready, error_text};
use crate::engine::audio::{AudioOutput, AudioShared};
use crate::engine::clock::host_now;
use crate::error::MediaError;

/// 设备缓冲要多长（100 纳秒）：50 毫秒，引擎偶尔慢一下也不断
const BUFFER: i64 = 50 * 10_000;
/// 多久看一眼默认设备换了没有
const DEVICE_CHECK: Duration = Duration::from_secs(1);

/// 开着的输出：丢掉时叫声音线程停下、等它结束
struct Output {
    stop: Arc<AtomicBool>,
    latency_ns: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl AudioOutput for Output {
    fn connected(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    fn latency(&self) -> Duration {
        Duration::from_nanos(self.latency_ns.load(Ordering::Relaxed))
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 在新的声音线程上打开指定或默认端点，打开失败时返回原因
pub(crate) fn open(shared: Arc<AudioShared>, device: Option<&crate::AudioDevice>) -> Result<Box<dyn AudioOutput>, MediaError> {
    let target = device.map(|d| d.id.clone());
    let (stop, latency_ns) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
    let (ready, opened) = channel();
    let (flag, latency) = (stop.clone(), latency_ns.clone());
    let thread = std::thread::Builder::new()
        .name("aureole-media-audio".into())
        .spawn(move || {
            if let Err(e) = com_ready() {
                let _ = ready.send(Err(e));
                return;
            }
            let mut first = Some(ready);
            while !flag.load(Ordering::Acquire) {
                match Device::open(&shared, target.as_deref()) {
                    Ok(device) => {
                        latency.store(device.latency_ns, Ordering::Relaxed);
                        if let Some(ready) = first.take() {
                            let _ = ready.send(Ok(()));
                        }
                        // 跑到停下、设备没了或者默认设备换了；后两种在新的默认设备上重开
                        device.run(&shared, &flag, target.is_none());
                        // 指定端点失效由引擎统一回到默认，不能自行偷换其他设备。
                        if target.is_some() {
                            return;
                        }
                    }
                    Err(e) => {
                        if let Some(ready) = first.take() {
                            let _ = ready.send(Err(e));
                            return;
                        }
                        // 重开失败（正在换设备）：等一下再试
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
            }
        })
        .map_err(|e| MediaError::AudioDevice(format!("开不了声音线程：{e}").into()))?;
    match opened.recv() {
        Ok(Ok(())) => Ok(Box::new(Output { stop, latency_ns, thread: Some(thread) })),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(MediaError::AudioDevice("声音线程没打开设备就退出了".into())),
    }
}

/// 一个打开的设备
struct Device {
    enumerator: IMMDeviceEnumerator,
    id: String,
    client: IAudioClient,
    render: IAudioRenderClient,
    event: HANDLE,
    frames: u32,
    latency_ns: u64,
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: 客户端有效；事件句柄是这里建的，只关一次
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}

fn audio_error(what: &str) -> impl Fn(windows_core::Error) -> MediaError + '_ {
    move |e| MediaError::AudioDevice(format!("{what}：{}", error_text(&e)).into())
}

/// 端点 ID 和属性转换结果由 COM 任务分配器分配。
fn take_string(ptr: windows_core::PWSTR) -> String {
    // SAFETY: 两个调用方只传系统交给调用者释放的零结尾宽字符串。
    unsafe {
        let text = ptr.to_string().unwrap_or_default();
        windows::Win32::System::Com::CoTaskMemFree(Some(ptr.0.cast()));
        text
    }
}

pub(crate) fn devices() -> Result<Vec<crate::AudioDevice>, MediaError> {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::DEVICE_STATE_ACTIVE;
    use windows::Win32::System::Com::{STGM_READ, StructuredStorage::{PropVariantClear, PropVariantToStringAlloc}};

    com_ready()?;
    // SAFETY: 只枚举启用的播放端点，属性在设备断开时可能读不到，所有字符串和属性按 COM 约定释放。
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(audio_error("打不开声音设备列表"))?;
        let list = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).map_err(audio_error("无法枚举输出设备"))?;
        let count = list.GetCount().map_err(audio_error("无法读取设备数"))?;
        let mut devices = Vec::new();
        for i in 0..count {
            let Ok(device) = list.Item(i) else { continue };
            let Ok(id) = device.GetId().map(take_string) else { continue };
            let name = device.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_Device_FriendlyName)).and_then(|mut v| {
                let result = PropVariantToStringAlloc(&v).map(take_string);
                let _ = PropVariantClear(&mut v);
                result
            }).unwrap_or_else(|_| format!("声音设备 {}", i + 1));
            devices.push(crate::AudioDevice { id, name });
        }
        Ok(devices)
    }
}

/// 默认输出设备和它的编号
fn default_device(enumerator: &IMMDeviceEnumerator) -> Result<(IMMDevice, String), MediaError> {
    // SAFETY: 枚举器有效
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.map_err(audio_error("没有声音输出设备"))?;
    // SAFETY: 设备有效；编号字符串用完由系统的分配器放（转成 String 后）
    let id = unsafe { device.GetId().map(take_string) }.unwrap_or_default();
    Ok((device, id))
}

impl Device {
    fn open(shared: &AudioShared, target: Option<&str>) -> Result<Self, MediaError> {
        // SAFETY: 建设备枚举器
        let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(audio_error("打不开声音设备列表"))?;
        let (device, id) = if let Some(id) = target {
            // SAFETY: 标识从 GetId 取得，宽字符串在调用期间有效。
            let device = unsafe { enumerator.GetDevice(&windows_core::HSTRING::from(id)) }.map_err(audio_error("设备已断开"))?;
            (device, id.to_owned())
        } else {
            default_device(&enumerator)?
        };
        // SAFETY: 设备有效
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(audio_error("打不开声音输出"))?;
        let channels = shared.ring.channels() as u16;
        let block = channels * 4;
        let format = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                nChannels: channels,
                nSamplesPerSec: shared.sample_rate,
                nAvgBytesPerSec: shared.sample_rate * u32::from(block),
                nBlockAlign: block,
                wBitsPerSample: 32,
                cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
            dwChannelMask: if channels == 2 { SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT } else { 0 },
            SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
        };
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // SAFETY: 格式在栈上，系统在调用里读完；事件句柄这里建、Drop 里关
        unsafe {
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, (&raw const format).cast(), None).map_err(audio_error("声音输出初始化失败"))?;
            let render = client.GetService::<IAudioRenderClient>().map_err(audio_error("拿不到声音输出的缓冲"))?;
            let frames = client.GetBufferSize().map_err(audio_error("问不到缓冲大小"))?;
            let latency_ns = client.GetStreamLatency().map_or(0, |v| v.max(0) as u64 * 100);
            let event = CreateEventW(None, false, false, None).map_err(audio_error("建不了事件"))?;
            let device = Self { enumerator, id, client, render, event, frames, latency_ns };
            device.client.SetEventHandle(event).map_err(audio_error("设不了事件"))?;
            device.client.Start().map_err(audio_error("声音输出开不起来"))?;
            Ok(device)
        }
    }

    /// 设备要数据时给；停下、设备出错、默认设备换了时返回
    fn run(self, shared: &AudioShared, stop: &AtomicBool, follow_default: bool) {
        let channels = shared.ring.channels();
        let mut checked = Instant::now();
        while !stop.load(Ordering::Acquire) {
            // SAFETY: 事件句柄有效；最多等 100 毫秒（好及时看到停下）
            let woke = unsafe { WaitForSingleObject(self.event, 100) };
            if woke != WAIT_OBJECT_0 {
                // 设备拔掉时不一定再触发事件。
                // SAFETY: 由本线程持有客户端，查询失败就退出回调循环。
                if unsafe { self.client.GetCurrentPadding() }.is_err() {
                    return;
                }
                continue;
            }
            // SAFETY: 客户端有效
            let Ok(padding) = (unsafe { self.client.GetCurrentPadding() }) else { return };
            let free = self.frames.saturating_sub(padding);
            if free > 0 {
                // SAFETY: 向设备要 `free` 帧的缓冲，写满交回；格式是交错的浮点，`channels` 个声道
                unsafe {
                    let Ok(at) = self.render.GetBuffer(free) else { return };
                    let out = std::slice::from_raw_parts_mut(at.cast::<f32>(), free as usize * channels);
                    // 这一块第一帧被听到的时刻：设备里还排着的放完以后
                    let queued = u64::from(padding) * 1_000_000_000 / u64::from(shared.sample_rate);
                    shared.render(out, host_now() + queued);
                    if self.render.ReleaseBuffer(free, 0).is_err() {
                        return;
                    }
                }
            }
            if follow_default && checked.elapsed() >= DEVICE_CHECK {
                checked = Instant::now();
                if default_device(&self.enumerator).is_ok_and(|(_, id)| id != self.id) {
                    return;
                }
            }
        }
    }
}
