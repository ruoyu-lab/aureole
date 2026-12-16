//! Media Foundation 的变换器（解码器就是一种变换器）：画面和声音的解码共用这一套——找解码器、喂一个包、
//! 一直取到"要更多输入"为止、输出格式中途变了重新商量、跳转时清空、读完时倒出压着的。
//!
//! 用同步的变换器（输入一个、取输出，调用返回时就有结果），和 macOS 的同步解码一个用法；交给它 D3D11 设备时它在显卡上解（`d3d`）。

use std::mem::ManuallyDrop;
use std::ptr;

use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFActivate, IMFMediaBuffer, IMFMediaType, IMFSample, IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MFCreateMemoryBuffer, MFCreateSample, MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows_core::GUID;

use super::{com_ready, error_text};
use crate::error::MediaError;
use crate::info::Codec;
use crate::time::MediaTime;

/// 媒体时间换成 Media Foundation 的单位（100 纳秒）
pub(crate) fn to_hns(t: MediaTime) -> i64 {
    t.as_nanos() / 100
}

pub(crate) fn from_hns(v: i64) -> MediaTime {
    MediaTime::from_nanos(v.saturating_mul(100))
}

/// 取一次输出的结果
pub(crate) enum Output {
    /// 解出来一个（画面一帧、声音一段）
    Sample(IMFSample),
    /// 要更多输入才有输出
    NeedInput,
    /// 输出格式变了（画面大小、声道……）：重新选了输出格式，再取一次
    Changed,
}

pub(crate) struct Transform {
    pub(crate) mft: IMFTransform,
    /// 变换器自己给输出的样本（多数解码器是这样）；否则我们按它要的大小给
    provides_samples: bool,
    output_size: u32,
}

impl Transform {
    /// 找能把 `input`（大类、子类）解出来的同步解码器，建好
    pub(crate) fn find(category: GUID, major: GUID, input: GUID, codec: Codec) -> Result<IMFTransform, MediaError> {
        com_ready()?;
        let info = MFT_REGISTER_TYPE_INFO { guidMajorType: major, guidSubtype: input };
        let mut list: *mut Option<IMFActivate> = ptr::null_mut();
        let mut count = 0u32;
        // SAFETY: 输出指针指向本地变量；系统分配的数组下面用完就放
        unsafe { MFTEnumEx(category, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER, Some(&info), None, &mut list, &mut count) }
            .map_err(|e| MediaError::unsupported(codec, format!("找不到系统的解码器：{}", error_text(&e))))?;
        // 接过数组里每个对象的引用（丢掉时释放），再放掉数组本身
        let activates: Vec<Option<IMFActivate>> = (0..count as usize).map(|i| {
            // SAFETY: 数组有 `count` 个元素，每个只读出一次
            unsafe { ptr::read(list.add(i)) }
        }).collect();
        if !list.is_null() {
            // SAFETY: 数组是系统用 CoTaskMemAlloc 分配的
            unsafe { CoTaskMemFree(Some(list.cast())) };
        }
        let mut last = MediaError::unsupported(codec, "系统没有这种编码的解码器");
        for activate in activates.into_iter().flatten() {
            // SAFETY: 建解码器对象
            match unsafe { activate.ActivateObject::<IMFTransform>() } {
                Ok(mft) => return Ok(mft),
                Err(e) => last = MediaError::unsupported(codec, format!("系统的解码器建不起来：{}", error_text(&e))),
            }
        }
        Err(last)
    }

    /// 输入、输出格式都设好以后：开始
    pub(crate) fn start(mft: IMFTransform) -> Result<Self, MediaError> {
        // SAFETY: 变换器有效
        let info = unsafe { mft.GetOutputStreamInfo(0) }.map_err(|e| MediaError::decode(error_text(&e)))?;
        // SAFETY: 同上；这两条消息只是通知开始
        unsafe {
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
        Ok(Self { mft, provides_samples: info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0, output_size: info.cbSize })
    }

    /// 喂一个包；变换器满了（要先取输出）时返回 `false`
    pub(crate) fn input(&self, data: &[u8], time: MediaTime, duration: MediaTime) -> Result<bool, MediaError> {
        let sample = make_sample(data)?;
        // SAFETY: 样本有效
        unsafe {
            let _ = sample.SetSampleTime(to_hns(time));
            let _ = sample.SetSampleDuration(to_hns(duration));
        }
        // SAFETY: 变换器、样本有效
        match unsafe { self.mft.ProcessInput(0, &sample, 0) } {
            Ok(()) => Ok(true),
            Err(e) if e.code() == MF_E_NOTACCEPTING => Ok(false),
            Err(e) => Err(MediaError::decode(format!("系统的解码器不收这个包：{}", error_text(&e)))),
        }
    }

    /// 取一次输出；格式变了时用 `renegotiate` 重新选输出格式
    pub(crate) fn output(&mut self, renegotiate: &mut dyn FnMut(&IMFTransform) -> Result<(), MediaError>) -> Result<Output, MediaError> {
        let given = if self.provides_samples { None } else { Some(make_sample_of(self.output_size.max(1))?) };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(given), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
        let mut status = 0u32;
        // SAFETY: 变换器有效；输出数组一个元素，用完把里面的引用收回来
        let result = unsafe { self.mft.ProcessOutput(0, &mut buffers, &mut status) };
        let [buffer] = buffers;
        let sample = ManuallyDrop::into_inner(buffer.pSample);
        drop(ManuallyDrop::into_inner(buffer.pEvents));
        match result {
            Ok(()) => sample.map(Output::Sample).ok_or_else(|| MediaError::decode("系统的解码器没给输出")),
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Output::NeedInput),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                renegotiate(&self.mft)?;
                // SAFETY: 变换器有效
                if let Ok(info) = unsafe { self.mft.GetOutputStreamInfo(0) } {
                    self.provides_samples = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
                    self.output_size = info.cbSize;
                }
                Ok(Output::Changed)
            }
            Err(e) => Err(MediaError::decode(format!("系统的解码器出错：{}", error_text(&e)))),
        }
    }

    /// 跳转以后：扔掉压着的
    pub(crate) fn flush(&self) {
        // SAFETY: 变换器有效
        let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
    }

    /// 读完了：叫它把压着的都交出来（之后取输出直到要更多输入）
    pub(crate) fn drain(&self) {
        // SAFETY: 变换器有效
        let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) };
    }
}

/// 装着 `data` 的样本
fn make_sample(data: &[u8]) -> Result<IMFSample, MediaError> {
    let fail = |e: windows_core::Error| MediaError::decode(format!("建不了样本：{}", error_text(&e)));
    // SAFETY: 建内存缓冲、锁住复制进去、解锁；长度不超过分配的
    unsafe {
        let buffer = MFCreateMemoryBuffer(data.len().max(1) as u32).map_err(fail)?;
        let mut at: *mut u8 = ptr::null_mut();
        buffer.Lock(&mut at, None, None).map_err(fail)?;
        ptr::copy_nonoverlapping(data.as_ptr(), at, data.len());
        buffer.Unlock().map_err(fail)?;
        buffer.SetCurrentLength(data.len() as u32).map_err(fail)?;
        let sample = MFCreateSample().map_err(fail)?;
        sample.AddBuffer(&buffer).map_err(fail)?;
        Ok(sample)
    }
}

/// `size` 字节的空样本（变换器不自己给输出样本时用）
fn make_sample_of(size: u32) -> Result<IMFSample, MediaError> {
    let fail = |e: windows_core::Error| MediaError::decode(format!("建不了样本：{}", error_text(&e)));
    // SAFETY: 建内存缓冲和样本
    unsafe {
        let buffer = MFCreateMemoryBuffer(size).map_err(fail)?;
        let sample = MFCreateSample().map_err(fail)?;
        sample.AddBuffer(&buffer).map_err(fail)?;
        Ok(sample)
    }
}

/// 样本里的数据（连成一块）交给 `f` 读：二维的（画面）给行距
pub(crate) fn read_sample<R>(sample: &IMFSample, f: impl FnOnce(&[u8], Option<usize>) -> R) -> Result<R, MediaError> {
    let fail = |e: windows_core::Error| MediaError::decode(format!("读不了解出来的数据：{}", error_text(&e)));
    // SAFETY: 样本有效
    let buffer: IMFMediaBuffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(fail)?;
    // 画面优先按二维锁（拿得到真正的行距）
    if let Ok(two_d) = windows_core::Interface::cast::<IMF2DBuffer>(&buffer) {
        let (mut at, mut pitch) = (ptr::null_mut(), 0i32);
        // SAFETY: 锁住读、读完解锁；长度按当前长度算
        unsafe {
            if two_d.Lock2D(&mut at, &mut pitch).is_ok() {
                let len = buffer.GetCurrentLength().unwrap_or(0) as usize;
                let out = f(std::slice::from_raw_parts(at, len), Some(pitch.unsigned_abs() as usize));
                let _ = two_d.Unlock2D();
                return Ok(out);
            }
        }
    }
    let (mut at, mut len) = (ptr::null_mut(), 0u32);
    // SAFETY: 同上
    unsafe {
        buffer.Lock(&mut at, None, Some(&mut len)).map_err(fail)?;
        let out = f(std::slice::from_raw_parts(at, len as usize), None);
        let _ = buffer.Unlock();
        Ok(out)
    }
}

/// 设媒体类型的几个常用属性
pub(crate) fn media_type(major: GUID, subtype: GUID) -> Result<IMFMediaType, MediaError> {
    use windows::Win32::Media::MediaFoundation::{MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MFCreateMediaType};
    let fail = |e: windows_core::Error| MediaError::decode(format!("建不了媒体类型：{}", error_text(&e)));
    // SAFETY: 建类型、设两个属性
    unsafe {
        let t = MFCreateMediaType().map_err(fail)?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &major).map_err(fail)?;
        t.SetGUID(&MF_MT_SUBTYPE, &subtype).map_err(fail)?;
        Ok(t)
    }
}
