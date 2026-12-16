//! 系统的声音输出：macOS 上默认跟随系统，也可以指定一个 HAL 输出设备；
//! iOS 上是 RemoteIO，先把声音会话设成"播放"（静音键不让它没声，别的应用的声音停下），来电打断、拔掉耳机时所有播放器暂停，
//! 打断结束后重新开声音会话、接着出声。
//!
//! 声音线程是系统的实时线程：回调里只调 [`AudioShared::render`]（不加锁、不分配），
//! 再把这一块被听到的时刻从系统的主机时钟换成引擎的主机时刻。

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::time::Duration;

use objc2_audio_toolbox::{
    AURenderCallbackStruct, AudioComponentDescription, AudioComponentFindNext, AudioComponentInstanceDispose, AudioComponentInstanceNew,
    AudioOutputUnitStart, AudioOutputUnitStop, AudioUnit, AudioUnitInitialize, AudioUnitRenderActionFlags, AudioUnitSetProperty, AudioUnitUninitialize,
    kAudioUnitManufacturer_Apple, kAudioUnitProperty_SetRenderCallback, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, kAudioUnitType_Output,
};
use objc2_core_audio_types::{
    AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp, AudioTimeStampFlags, kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked, kAudioFormatLinearPCM,
};
#[cfg(target_os = "macos")]
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress, kAudioDevicePropertyLatency, kAudioDevicePropertyNominalSampleRate,
    kAudioDevicePropertySafetyOffset, kAudioDevicePropertyStreams, kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject, kAudioStreamPropertyLatency,
};

use super::{four_cc, status_text};
use crate::engine::audio::{AudioOutput, AudioShared};
use crate::engine::clock::{HostTime, host_now};
use crate::error::MediaError;

/// 开着的输出：丢掉时停下、释放
struct Output {
    #[cfg(target_os = "macos")]
    device: Option<AudioObjectID>,
    unit: AudioUnit,
    /// 交给回调的 `Arc<AudioShared>`（`Arc::into_raw` 来的）
    refcon: *const AudioShared,
}

// SAFETY: 输出单元可以在任何线程上停、释放；`refcon` 只在 Drop 里收回
unsafe impl Send for Output {}

impl Drop for Output {
    fn drop(&mut self) {
        #[cfg(target_os = "ios")]
        session::forget(self.unit);
        // SAFETY: 单元由 `open` 建好、只在这里释放；停下以后回调不会再来，才收回交给它的引用
        unsafe {
            AudioOutputUnitStop(self.unit);
            AudioUnitUninitialize(self.unit);
            AudioComponentInstanceDispose(self.unit);
            drop(Arc::from_raw(self.refcon));
        }
    }
}

#[cfg(target_os = "ios")]
impl AudioOutput for Output {
    /// 声音会话报的输出延迟加上一次缓冲的时长（换到蓝牙耳机时会话的数会变）
    fn latency(&self) -> Duration {
        session::latency()
    }
}

#[cfg(target_os = "macos")]
impl AudioOutput for Output {
    fn connected(&self) -> bool {
        self.device.is_none_or(|id| property::<u32>(id, objc2_core_audio::kAudioDevicePropertyDeviceIsAlive, kAudioObjectPropertyScopeGlobal) == Some(1))
    }

    /// 当前输出设备的延迟：设备自己的、安全余量、第一个输出流的，按设备的采样率换成时间。
    /// 默认输出跟着系统设置走（连上蓝牙耳机就换），所以每次都现问设备
    fn latency(&self) -> Duration {
        let Some(device) = self.device.or_else(|| property::<AudioObjectID>(kAudioObjectSystemObject as AudioObjectID, kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyScopeGlobal)) else {
            return Duration::ZERO;
        };
        let rate = property::<f64>(device, kAudioDevicePropertyNominalSampleRate, kAudioObjectPropertyScopeGlobal).filter(|r| *r > 0.0);
        let Some(rate) = rate else { return Duration::ZERO };
        let device_frames = property::<u32>(device, kAudioDevicePropertyLatency, kAudioObjectPropertyScopeOutput).unwrap_or(0);
        let safety = property::<u32>(device, kAudioDevicePropertySafetyOffset, kAudioObjectPropertyScopeOutput).unwrap_or(0);
        // 第一个输出流的延迟（设备的属性里只问得到流的列表）
        let stream = property::<AudioObjectID>(device, kAudioDevicePropertyStreams, kAudioObjectPropertyScopeOutput)
            .and_then(|stream| property::<u32>(stream, kAudioStreamPropertyLatency, kAudioObjectPropertyScopeGlobal))
            .unwrap_or(0);
        let frames = u64::from(device_frames) + u64::from(safety) + u64::from(stream);
        // 无线音箱可能有数秒缓存。
        Duration::from_secs_f64((frames as f64 / rate).min(10.0))
    }
}

/// 读一个系统音频对象的属性（定长的值；数组只取第一个）
#[cfg(target_os = "macos")]
fn property<T: Copy + Default>(object: AudioObjectID, selector: u32, scope: u32) -> Option<T> {
    let address = AudioObjectPropertyAddress { mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain };
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    // SAFETY: 地址、大小、输出都指向本地变量；系统最多写 `size` 个字节（数组时只写得下第一个）
    let status = unsafe { AudioObjectGetPropertyData(object, NonNull::from(&address), 0, ptr::null(), NonNull::from(&mut size), NonNull::from(&mut value).cast()) };
    (status == 0 && size as usize == size_of::<T>()).then_some(value)
}

#[cfg(target_os = "macos")]
#[path = "devices.rs"]
mod endpoints;

#[cfg(target_os = "macos")]
pub(crate) use endpoints::devices;

/// 指定设备用 HAL 输出单元，绝不修改其他应用或系统的默认设备。
pub(crate) fn open(shared: Arc<AudioShared>, requested: Option<&crate::AudioDevice>) -> Result<Box<dyn AudioOutput>, MediaError> {
    #[cfg(target_os = "macos")]
    let device = requested.map(endpoints::resolve).transpose()?;
    #[cfg(target_os = "ios")]
    session::activate().map_err(|e| MediaError::AudioDevice(e.into()))?;
    let description = AudioComponentDescription {
        componentType: kAudioUnitType_Output,
        // macOS：默认输出（'def '）；iOS：RemoteIO（'rioc'）
        componentSubType: if cfg!(target_os = "ios") { four_cc(b"rioc") } else if requested.is_some() { four_cc(b"ahal") } else { four_cc(b"def ") },
        componentManufacturer: kAudioUnitManufacturer_Apple,
        componentFlags: 0,
        componentFlagsMask: 0,
    };
    // SAFETY: 描述在栈上
    let component = unsafe { AudioComponentFindNext(ptr::null_mut(), NonNull::from(&description)) };
    if component.is_null() {
        return Err(MediaError::AudioDevice("找不到系统的声音输出".into()));
    }
    let mut unit: AudioUnit = ptr::null_mut();
    // SAFETY: 组件有效；输出指针指向本地变量
    let status = unsafe { AudioComponentInstanceNew(component, NonNull::from(&mut unit)) };
    if status != 0 || unit.is_null() {
        return Err(MediaError::AudioDevice(format!("打不开声音输出：{}", status_text(status)).into()));
    }
    // 先交出引用：之后哪一步失败，Output 的 Drop 都会收回
    let output = Output {
        unit,
        refcon: Arc::into_raw(shared.clone()),
        #[cfg(target_os = "macos")]
        device,
    };
    #[cfg(target_os = "macos")]
    if let Some(id) = device {
        endpoints::bind(unit, id)?;
    }

    let channels = shared.ring.channels() as u32;
    let format = AudioStreamBasicDescription {
        mSampleRate: f64::from(shared.sample_rate),
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: 4 * channels,
        mFramesPerPacket: 1,
        mBytesPerFrame: 4 * channels,
        mChannelsPerFrame: channels,
        mBitsPerChannel: 32,
        mReserved: 0,
    };
    let callback = AURenderCallbackStruct { inputProc: Some(render), inputProcRefCon: output.refcon.cast_mut().cast() };
    // SAFETY: 单元有效；属性数据在栈上，系统在调用里复制走
    let steps = unsafe {
        [
            ("设格式", AudioUnitSetProperty(unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 0, ptr::from_ref(&format).cast(), size_of_val(&format) as u32)),
            ("接回调", AudioUnitSetProperty(unit, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0, ptr::from_ref(&callback).cast(), size_of_val(&callback) as u32)),
        ]
    };
    for (what, status) in steps {
        if status != 0 {
            return Err(MediaError::AudioDevice(format!("声音输出{what}失败：{}", status_text(status)).into()));
        }
    }
    // SAFETY: 单元有效、配好了
    let status = unsafe { AudioUnitInitialize(unit) };
    if status != 0 {
        return Err(MediaError::AudioDevice(format!("声音输出初始化失败：{}", status_text(status)).into()));
    }
    // SAFETY: 同上
    let status = unsafe { AudioOutputUnitStart(unit) };
    if status != 0 {
        return Err(MediaError::AudioDevice(format!("声音输出开不起来：{}", status_text(status)).into()));
    }
    #[cfg(target_os = "ios")]
    session::remember(unit);
    Ok(Box::new(output))
}

/// iOS 的声音会话（AVAudioSession，用消息调用）：设成"播放"、开着；被打断、拔耳机时让播放器暂停，打断结束后重开
#[cfg(target_os = "ios")]
pub(super) mod session {
    use std::ptr::{self, NonNull};
    use std::sync::{Mutex, Once, PoisonError};
    use std::time::Duration;

    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_audio_toolbox::{AudioOutputUnitStart, AudioUnit};
    use objc2_foundation::{NSNotification, NSNotificationCenter, NSNumber, NSOperationQueue, NSString};

    #[link(name = "AVFAudio", kind = "framework")]
    unsafe extern "C" {}

    /// 开着的输出单元（打断结束后要重新开始；存地址）
    static UNITS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    fn shared() -> Option<Retained<AnyObject>> {
        let class = AnyClass::get(c"AVAudioSession")?;
        // SAFETY: 系统的单例
        unsafe { msg_send![class, sharedInstance] }
    }

    /// 设成"播放"并开着；第一次时开始听打断、换线路
    pub(in crate::platform::apple) fn activate() -> Result<(), String> {
        let session = shared().ok_or("没有声音会话")?;
        let category = NSString::from_str("AVAudioSessionCategoryPlayback");
        // SAFETY: 设类别、开会话；不要错误对象（返回值说明成没成）
        let (set, active): (bool, bool) = unsafe {
            (
                msg_send![&*session, setCategory: &*category, error: ptr::null_mut::<*mut AnyObject>()],
                msg_send![&*session, setActive: true, error: ptr::null_mut::<*mut AnyObject>()],
            )
        };
        if !set || !active {
            return Err("声音会话开不起来（别的应用占着，或者正在通话）".into());
        }
        static WATCH: Once = Once::new();
        WATCH.call_once(watch);
        Ok(())
    }

    /// 输出延迟加一次缓冲的时长
    pub(super) fn latency() -> Duration {
        let Some(session) = shared() else { return Duration::ZERO };
        // SAFETY: 两个只读的数值属性
        let (output, buffer): (f64, f64) = unsafe { (msg_send![&*session, outputLatency], msg_send![&*session, IOBufferDuration]) };
        let secs = output.max(0.0) + buffer.max(0.0);
        if secs.is_finite() { Duration::from_secs_f64(secs.min(1.0)) } else { Duration::ZERO }
    }

    pub(super) fn remember(unit: AudioUnit) {
        UNITS.lock().unwrap_or_else(PoisonError::into_inner).push(unit as usize);
    }

    pub(super) fn forget(unit: AudioUnit) {
        UNITS.lock().unwrap_or_else(PoisonError::into_inner).retain(|u| *u != unit as usize);
    }

    /// 通知里 `key` 对应的数（没有时是 `None`）
    fn number(note: &NSNotification, key: &str) -> Option<usize> {
        let info = note.userInfo()?;
        let key = NSString::from_str(key);
        // SAFETY: 字典里这几个键的值是数字
        let value: Option<Retained<NSNumber>> = unsafe { msg_send![&*info, objectForKey: &*key] };
        value.map(|v| v.unsignedIntegerValue())
    }

    /// 在主线程上听：打断开始、旧的输出设备没了（拔耳机）→ 暂停；打断结束 → 重开会话、重新开始输出（播放器还停着，等用户点播放）
    fn watch() {
        let center = NSNotificationCenter::defaultCenter();
        let queue = NSOperationQueue::mainQueue();
        let interrupted = RcBlock::new(|note: NonNull<NSNotification>| {
            // SAFETY: 系统交来的通知在回调期间有效
            let note = unsafe { note.as_ref() };
            match number(note, "AVAudioSessionInterruptionTypeKey") {
                // 开始
                Some(1) => crate::player::pause_all(),
                // 结束
                Some(0) if activate().is_ok() => {
                    for unit in UNITS.lock().unwrap_or_else(PoisonError::into_inner).iter() {
                        // SAFETY: 单元还开着（丢掉以前会从表里拿掉）
                        unsafe { AudioOutputUnitStart(*unit as AudioUnit) };
                    }
                }
                _ => {}
            }
        });
        let route = RcBlock::new(|note: NonNull<NSNotification>| {
            // SAFETY: 同上
            let note = unsafe { note.as_ref() };
            // 2：原来的输出设备没了（拔掉耳机、断开蓝牙）
            if number(note, "AVAudioSessionRouteChangeReasonKey") == Some(2) {
                crate::player::pause_all();
            }
        });
        for (name, block) in [("AVAudioSessionInterruptionNotification", interrupted), ("AVAudioSessionRouteChangeNotification", route)] {
            let name = NSString::from_str(name);
            // SAFETY: 回调在主队列（主线程）上调用；观察者一直留着（整个进程只装一次）
            let observer = unsafe { center.addObserverForName_object_queue_usingBlock(Some(&name), None, Some(&queue), &block) };
            std::mem::forget(observer);
        }
    }
}

/// 系统的主机时钟（mach 计数）换成纳秒（libc 建议这几个 mach 接口改用另一个 crate，接口本身在系统里没有废弃）
#[allow(deprecated)]
fn mach_to_nanos(ticks: u64) -> u64 {
    static TIMEBASE: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
    let (numer, denom) = *TIMEBASE.get_or_init(|| {
        let mut info = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: 输出写进本地变量
        unsafe { libc::mach_timebase_info(&mut info) };
        if info.denom == 0 { (1, 1) } else { (info.numer, info.denom) }
    });
    (u128::from(ticks) * u128::from(numer) / u128::from(denom)) as u64
}

/// 系统给的时间戳换成引擎的主机时刻：和"现在"比差多少，加到引擎的"现在"上
#[allow(deprecated)]
fn heard_at(stamp: &AudioTimeStamp) -> HostTime {
    let now = host_now();
    if !stamp.mFlags.contains(AudioTimeStampFlags::HostTimeValid) {
        return now;
    }
    // SAFETY: 只是读系统时钟
    let mach_now = mach_to_nanos(unsafe { libc::mach_absolute_time() });
    let at = mach_to_nanos(stamp.mHostTime);
    if at >= mach_now { now.saturating_add(at - mach_now) } else { now.saturating_sub(mach_now - at) }
}

/// 系统的声音线程要数据
unsafe extern "C-unwind" fn render(
    refcon: NonNull<c_void>,
    _flags: NonNull<AudioUnitRenderActionFlags>,
    stamp: NonNull<AudioTimeStamp>,
    _bus: u32,
    frames: u32,
    data: *mut AudioBufferList,
) -> i32 {
    // SAFETY: refcon 是 `open` 里交出去的 `Arc<AudioShared>`，单元停下之前一直有效
    let shared = unsafe { refcon.cast::<AudioShared>().as_ref() };
    let Some(list) = NonNull::new(data) else { return 0 };
    // SAFETY: 系统给的缓冲在回调期间有效；格式是交错的，只有一个缓冲
    let buffer = unsafe { &mut (*list.as_ptr()).mBuffers[0] };
    if buffer.mData.is_null() {
        return 0;
    }
    let len = (frames as usize * shared.ring.channels()).min(buffer.mDataByteSize as usize / 4);
    // SAFETY: 缓冲至少有 `len` 个 f32（上面按字节数限过）
    let out = unsafe { std::slice::from_raw_parts_mut(buffer.mData.cast::<f32>(), len) };
    // SAFETY: 时间戳在回调期间有效
    shared.render(out, heard_at(unsafe { stamp.as_ref() }));
    0
}
