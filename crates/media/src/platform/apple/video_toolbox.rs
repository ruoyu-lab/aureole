//! VideoToolbox 硬件解码：H.264、HEVC（新芯片上还有 AV1、VP9）。
//!
//! 格式描述把文件里的解码器配置（`avcC`、`hvcC`、`av1C`、`vpcC`）原样交给系统，几种编码一个写法；
//! 异步解码：交给硬件就返回，解好的帧由系统的回调放进来，下次调用时交出去（硬件一直有活干，跳转时从关键帧解到目标快得多；
//! 读完时 `drain` 等它全部解完）。解出来的帧是 IOSurface 底的像素缓冲，上屏时直接包成纹理，不复制。

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::{Mutex, PoisonError};

use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime, CMTimeFlags, CMVideoFormatDescriptionCreate,
    kCMBlockBufferAssureMemoryNowFlag,
};
use objc2_core_video::{CVImageBuffer, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey};
use objc2_video_toolbox::{VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord, VTDecompressionSession};

use super::{PixelBuffer, four_cc, status_text};
use crate::decode::VideoDecoder;
use crate::error::MediaError;
use crate::frame::VideoFrame;
use crate::info::{Codec, ColorInfo, VideoTrackInfo};
use crate::packet::Packet;
use crate::time::MediaTime;

/// 解出来、还没交出去的
#[derive(Default)]
struct Output {
    frames: Vec<(PixelBuffer, MediaTime)>,
    /// 解某一帧时系统报的错
    error: Option<i32>,
}

pub(crate) struct VtDecoder {
    session: CFRetained<VTDecompressionSession>,
    format: CFRetained<CMFormatDescription>,
    /// 系统的回调往这里放（地址要稳定：交给系统的是它的指针）
    output: Box<Mutex<Output>>,
    color: ColorInfo,
    height: u32,
    hardware: Option<bool>,
}

// SAFETY: 会话、格式描述是线程安全的引用计数对象；解码器只在引擎线程上用
unsafe impl Send for VtDecoder {}

/// 文件里的样本描述名和解码器配置盒子的名字
fn codec_names(codec: Codec) -> Option<(&'static [u8; 4], &'static str)> {
    match codec {
        Codec::H264 => Some((b"avc1", "avcC")),
        Codec::Hevc => Some((b"hvc1", "hvcC")),
        Codec::Av1 => Some((b"av01", "av1C")),
        Codec::Vp9 => Some((b"vp09", "vpcC")),
        _ => None,
    }
}

pub(crate) fn decoder(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>, MediaError> {
    let (codec_type, atom) = codec_names(track.codec).ok_or_else(|| MediaError::unsupported(track.codec, "系统的硬件解码不支持这种编码"))?;
    if track.config.is_empty() {
        return Err(MediaError::invalid(format!("{} 缺少解码器配置", track.codec)));
    }
    if track.codec == Codec::Vp9 {
        register_vp9();
    }
    let format = format_description(four_cc(codec_type), atom, track)?;
    let output = Box::new(Mutex::new(Output::default()));
    let record = VTDecompressionOutputCallbackRecord {
        decompressionOutputCallback: Some(on_frame),
        decompressionOutputRefCon: ptr::from_ref::<Mutex<Output>>(&output).cast_mut().cast(),
    };
    // 要 IOSurface 底的、Metal 能用的两平面 YUV（直接包成纹理）。像素格式要说清楚：不说的话新芯片上系统给压缩过的格式，
    // 那种只有系统自己的显示路径认得；按源的位深要 8 位或 10 位，范围按文件说的
    let format_code = match (track.bit_depth() > 8, track.color.full_range) {
        (false, false) => b"420v",
        (false, true) => b"420f",
        (true, false) => b"x420",
        (true, true) => b"xf20",
    };
    let pixel_format = CFNumber::new_i32(four_cc(format_code) as i32);
    let keys: [&CFString; 3] = [
        // SAFETY: 系统的常量字符串
        unsafe { kCVPixelBufferIOSurfacePropertiesKey },
        // SAFETY: 同上
        unsafe { kCVPixelBufferMetalCompatibilityKey },
        // SAFETY: 同上
        unsafe { kCVPixelBufferPixelFormatTypeKey },
    ];
    let empty = CFDictionary::<CFString, CFType>::empty();
    let values: [&CFType; 3] = [&empty, CFBoolean::new(true), &pixel_format];
    let attributes = CFDictionary::from_slices(&keys, &values);

    let mut session: *mut VTDecompressionSession = ptr::null_mut();
    // SAFETY: 格式描述、属性都是有效的 CF 对象；回调记录在这一句里用完（系统复制一份）；refcon 指向的 `output` 和解码器活得一样长
    let status = unsafe { VTDecompressionSession::create(None, &format, None, Some(attributes.as_opaque()), &record, NonNull::from(&mut session)) };
    let session = NonNull::new(session).filter(|_| status == 0).ok_or_else(|| {
        MediaError::unsupported(track.codec, format!("系统的硬件解码器打不开：{}", status_text(status)))
    })?;
    // SAFETY: 创建函数交出来的对象带一个引用，归我们
    let session = unsafe { CFRetained::from_raw(session) };
    let hardware = hardware_accelerated(&session);
    Ok(Box::new(VtDecoder { hardware, session, format, output, color: track.color, height: track.height }))
}

/// 在创建会话时查询一次。系统没有给出这个属性时保留未知状态。
fn hardware_accelerated(session: &VTDecompressionSession) -> Option<bool> {
    use objc2_video_toolbox::{VTSessionCopyProperty, kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder};
    let mut value: *mut CFType = ptr::null_mut();
    // SAFETY: session 是有效的 VTSession，Copy 返回的属性引用归调用者持有。
    let status = unsafe {
        VTSessionCopyProperty(session, kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder, None, ptr::from_mut(&mut value).cast())
    };
    if status != 0 { return None; }
    // SAFETY: 成功返回的非空对象按 Copy 规则接管。检查类型后才按布尔值读取。
    let value = unsafe { CFRetained::from_raw(NonNull::new(value)?) };
    value.downcast_ref::<CFBoolean>().map(CFBoolean::value)
}

/// VP9 的硬件解码器是"补充的"：用之前要先登记一次（系统没有就什么都不做，之后建会话时报不支持）
fn register_vp9() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: 只是告诉系统加载 VP9 解码器，参数是类型码
    ONCE.call_once(|| unsafe { objc2_video_toolbox::VTRegisterSupplementalVideoDecoderIfAvailable(four_cc(b"vp09")) });
}

/// 按文件里的解码器配置建格式描述
fn format_description(codec_type: u32, atom: &str, track: &VideoTrackInfo) -> Result<CFRetained<CMFormatDescription>, MediaError> {
    let config = CFData::from_bytes(&track.config);
    let atom_key = CFString::from_str(atom);
    let atoms = CFDictionary::<CFString, CFType>::from_slices(&[&atom_key], &[&config]);
    let extensions = super::color::extensions(&atoms, track.color.resolved(track.height));
    let mut out: *const CMFormatDescription = ptr::null();
    let (w, h) = (i32::try_from(track.width).unwrap_or(i32::MAX), i32::try_from(track.height).unwrap_or(i32::MAX));
    // SAFETY: 扩展字典是有效的 CF 对象；输出指针指向本地变量
    let status = unsafe { CMVideoFormatDescriptionCreate(None, codec_type, w, h, Some(extensions.as_opaque()), NonNull::from(&mut out)) };
    let out = NonNull::new(out.cast_mut()).filter(|_| status == 0).ok_or_else(|| MediaError::invalid(format!("{} 的解码器配置不对：{}", track.codec, status_text(status))))?;
    // SAFETY: 创建函数交出来的对象带一个引用，归我们
    Ok(unsafe { CFRetained::from_raw(out) })
}

/// 系统解完一帧时调用（在系统的线程上）
unsafe extern "C-unwind" fn on_frame(refcon: *mut c_void, _frame: *mut c_void, status: i32, flags: VTDecodeInfoFlags, image: *mut CVImageBuffer, pts: CMTime, _duration: CMTime) {
    // SAFETY: refcon 是创建会话时交的 `Mutex<Output>` 的地址，它和会话活得一样长
    let output = unsafe { &*refcon.cast::<Mutex<Output>>() };
    let mut out = output.lock().unwrap_or_else(PoisonError::into_inner);
    if status != 0 {
        out.error = Some(status);
        return;
    }
    if flags.contains(VTDecodeInfoFlags::FrameDropped) {
        return;
    }
    let Some(image) = NonNull::new(image) else { return };
    // SAFETY: 系统交来的图像缓冲在回调期间有效；加一个引用以后归我们
    let buffer = unsafe { CFRetained::retain(image) };
    let time = if pts.flags.contains(CMTimeFlags::Valid) && pts.timescale > 0 {
        MediaTime::from_rational(pts.value, pts.timescale as u32)
    } else {
        MediaTime::ZERO
    };
    out.frames.push((PixelBuffer(buffer), time));
}

pub(super) fn cm_time(t: MediaTime) -> CMTime {
    // SAFETY: 只是填一个值类型
    unsafe { CMTime::new(t.as_nanos(), 1_000_000_000) }
}

impl VtDecoder {
    /// 把一个包交给硬件（异步：交了就返回，解好的帧由回调放进 `output`）
    fn submit(&mut self, packet: &Packet, flags: VTDecodeFrameFlags) -> Result<(), MediaError> {
        let len = packet.data.len();
        if len == 0 {
            return Ok(());
        }
        // 数据复制进系统的块缓冲（异步解码：系统在返回以后还要用，不能借包的内存）
        let mut block: *mut CMBlockBuffer = ptr::null_mut();
        // SAFETY: 让系统按长度分配内存（memory_block 为空），输出指针指向本地变量
        let status = unsafe {
            CMBlockBuffer::create_with_memory_block(None, ptr::null_mut(), len, None, ptr::null(), 0, len, kCMBlockBufferAssureMemoryNowFlag, NonNull::from(&mut block))
        };
        let block = NonNull::new(block).filter(|_| status == 0).ok_or_else(|| MediaError::decode(format!("分配不了块缓冲：{}", status_text(status))))?;
        // SAFETY: 创建函数交出来的对象带一个引用，归我们
        let block = unsafe { CFRetained::from_raw(block) };
        // SAFETY: 源数据有 `len` 字节，块缓冲刚按这个长度分配好
        let status = unsafe { CMBlockBuffer::replace_data_bytes(NonNull::from(&packet.data[0]).cast(), &block, 0, len) };
        if status != 0 {
            return Err(MediaError::decode(format!("复制不进块缓冲：{}", status_text(status))));
        }
        let timing = CMSampleTimingInfo { duration: cm_time(packet.duration), presentationTimeStamp: cm_time(packet.pts), decodeTimeStamp: cm_time(packet.dts) };
        let mut sample: *mut CMSampleBuffer = ptr::null_mut();
        // SAFETY: 块缓冲、格式描述有效；时间、大小数组各一个元素，在这一句里用完
        let status = unsafe { CMSampleBuffer::create_ready(None, Some(&block), Some(&self.format), 1, 1, &timing, 1, &len, NonNull::from(&mut sample)) };
        let sample = NonNull::new(sample).filter(|_| status == 0).ok_or_else(|| MediaError::decode(format!("建不了样本缓冲：{}", status_text(status))))?;
        // SAFETY: 创建函数交出来的对象带一个引用，归我们
        let sample = unsafe { CFRetained::from_raw(sample) };
        let mut info = VTDecodeInfoFlags(0);
        // SAFETY: 样本缓冲由系统再持有一份；回调用的 `output` 和会话活得一样长；info 指向本地变量
        let status = unsafe { self.session.decode_frame(&sample, flags, ptr::null_mut(), &mut info) };
        if status != 0 {
            return Err(MediaError::decode(format!("硬件解码出错：{}", status_text(status))));
        }
        Ok(())
    }

    /// 把回调放进来的帧交出去
    fn collect(&mut self, out: &mut dyn FnMut(VideoFrame)) -> Result<(), MediaError> {
        let (frames, error) = {
            let mut o = self.output.lock().unwrap_or_else(PoisonError::into_inner);
            (std::mem::take(&mut o.frames), o.error.take())
        };
        for (buffer, time) in frames {
            let layout = buffer.layout().ok_or_else(|| MediaError::decode(format!("系统解出来的像素格式不认识：{buffer:?}")))?;
            let color = ColorInfo { full_range: layout.full_range, ..self.color }.resolved(self.height);
            out(VideoFrame::native(time, buffer, color));
        }
        match error {
            // 坏了的一帧：报出来，引擎会停下
            Some(status) => Err(MediaError::decode(format!("硬件解码出错：{}", status_text(status)))),
            None => Ok(()),
        }
    }
}

impl VideoDecoder for VtDecoder {
    fn info(&self) -> crate::DecoderInfo {
        crate::DecoderInfo { name: "VideoToolbox", hardware_accelerated: self.hardware }
    }

    fn decode(&mut self, packet: &Packet, out: &mut dyn FnMut(VideoFrame)) -> Result<(), MediaError> {
        self.submit(packet, VTDecodeFrameFlags::Frame_EnableAsynchronousDecompression)?;
        self.collect(out)
    }

    fn decode_hidden(&mut self, packet: &Packet, out: &mut dyn FnMut(VideoFrame)) -> Result<(), MediaError> {
        // 只解码当参考、不出像素缓冲（不分配、不写出这一帧）
        self.submit(packet, VTDecodeFrameFlags::Frame_EnableAsynchronousDecompression | VTDecodeFrameFlags::Frame_DoNotOutputFrame)?;
        self.collect(out)
    }

    fn drain(&mut self, out: &mut dyn FnMut(VideoFrame)) -> Result<(), MediaError> {
        // SAFETY: 会话有效
        unsafe {
            self.session.finish_delayed_frames();
            self.session.wait_for_asynchronous_frames();
        }
        self.collect(out)
    }

    fn reset(&mut self) {
        // SAFETY: 会话有效
        unsafe { self.session.wait_for_asynchronous_frames() };
        let mut o = self.output.lock().unwrap_or_else(PoisonError::into_inner);
        o.frames.clear();
        o.error = None;
    }
}

impl Drop for VtDecoder {
    fn drop(&mut self) {
        // 先让系统停下、不再调回调，再放掉回调用的 `output`
        // SAFETY: 会话有效
        unsafe {
            self.session.wait_for_asynchronous_frames();
            self.session.invalidate();
        }
    }
}
