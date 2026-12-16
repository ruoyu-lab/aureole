//! 把 VideoToolbox 的同一块像素缓冲包装为 AVKit 样本。按播放器的媒体时钟校准显示层的时间基。

use std::ptr::{self, NonNull};

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_core_foundation::{CFAllocator, CFMutableDictionary, CFRetained, CGRect, kCFBooleanTrue};
use objc2_core_media::{
    CMClock, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTimebase, CMVideoFormatDescriptionCreateForImageBuffer,
    CMVideoFormatDescriptionMatchesImageBuffer, kCMSampleAttachmentKey_DisplayImmediately, kCMTimeInvalid,
};
use objc2_quartz_core::CALayer;
use objc2_ui_kit::UIView;

use super::failure;
use crate::engine::Shared;
use crate::engine::clock::host_now;
use crate::frame::Picture;
use crate::platform::apple::{PixelBuffer, video_toolbox::cm_time};
use crate::{MediaError, MediaTime};

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C-unwind" {
    fn CMTimebaseCreateWithSourceClock(allocator: Option<&CFAllocator>, clock: &CMClock, out: NonNull<*mut CMTimebase>) -> i32;
}

pub(super) struct Frames {
    pub layer: Retained<CALayer>,
    renderer: Retained<AnyObject>,
    base: CFRetained<CMTimebase>,
    clock: CFRetained<CMClock>,
    format: Option<CFRetained<CMFormatDescription>>,
    has_frame: bool,
    rate: Option<f64>,
}

impl Frames {
    pub fn new(host: &UIView, bounds: CGRect) -> Result<Self, MediaError> {
        let class = AnyClass::get(c"AVSampleBufferDisplayLayer").ok_or_else(|| failure("系统没有样本显示层"))?;
        // SAFETY: AVSampleBufferDisplayLayer 是 CALayer 子类。创建得到的时钟和时间基持有至图层移除。
        unsafe {
            let layer: Retained<CALayer> = msg_send![class, new];
            let has_renderer: bool = msg_send![&*layer, respondsToSelector: objc2::sel!(sampleBufferRenderer)];
            if !has_renderer {
                return Err(failure("系统画中画需要 iOS 17 或更高版本"));
            }
            let clock = CMClock::host_time_clock();
            let mut raw = ptr::null_mut();
            let status = CMTimebaseCreateWithSourceClock(None, &clock, NonNull::from(&mut raw));
            let ptr = NonNull::new(raw).filter(|_| status == 0).ok_or_else(|| failure("无法创建画中画时间基"))?;
            let base = CFRetained::from_raw(ptr);
            let _: () = msg_send![&*layer, setControlTimebase: &*base];
            let renderer = msg_send![&*layer, sampleBufferRenderer];
            layer.setFrame(bounds);
            host.layer().addSublayer(&layer);
            Ok(Self { layer, renderer, base, clock, format: None, has_frame: false, rate: None })
        }
    }

    pub fn reset(&mut self) {
        // SAFETY: 渲染器由显示层持有，换源时在主线程清理排队样本。
        unsafe { let _: () = msg_send![&*self.renderer, flush]; }
        self.rate = None;
        self.has_frame = false;
        self.format = None;
    }

    /// 只在有新画面或跳转后刷新，暂停时保留最后一帧。返回是否需要使系统重新查询播放状态。
    pub fn update(&mut self, shared: &Shared, rate: f64) -> Result<bool, MediaError> {
        let now = shared.clock.time_at(host_now());
        let changed = self.rate != Some(rate);
        // SAFETY: 时间基由本对象持有。显示层与播放器在同一主机时刻重新对齐。
        unsafe {
            let time = self.base.time();
            let delta = MediaTime::from_rational(time.value, time.timescale.max(1) as u32) - now;
            let jumped = delta.as_nanos().unsigned_abs() > 50_000_000;
            if jumped || changed {
                if self.base.set_rate_and_anchor_time(rate, cm_time(now), self.clock.time()) != 0 {
                    return Err(failure("画中画时间基同步失败"));
                }
                self.rate = Some(rate);
            }
            let flush: bool = msg_send![&*self.renderer, requiresFlushToResumeDecoding];
            if jumped || flush {
                let _: () = msg_send![&*self.renderer, flush];
                self.has_frame = false;
            }
            let ready: bool = msg_send![&*self.renderer, isReadyForMoreMediaData];
            if !ready {
                return Ok(changed);
            }
        }
        let due = shared.video.take_due(now);
        let fresh = due.is_some();
        let frame = due.or_else(|| (!self.has_frame).then(|| shared.video.latest()).flatten());
        if let Some(frame) = frame {
            let result = match &frame.picture {
                Picture::Native(buffer) => self.enqueue(buffer, frame.time(), frame.duration()),
                _ => Err(failure("系统画中画需要 VideoToolbox 的像素缓冲")),
            };
            if fresh { shared.counters.submitted(result.is_ok()); }
            result?;
            self.has_frame = true;
        }
        Ok(changed)
    }

    fn enqueue(&mut self, buffer: &PixelBuffer, pts: MediaTime, duration: MediaTime) -> Result<(), MediaError> {
        // SAFETY: 样本强持有像素缓冲，渲染器入队时保留样本。两个 Create 的 +1 引用均由 CFRetained 接管。
        unsafe {
            if self.format.as_ref().is_none_or(|f| !CMVideoFormatDescriptionMatchesImageBuffer(f, &buffer.0)) {
                let mut raw = ptr::null();
                let status = CMVideoFormatDescriptionCreateForImageBuffer(None, &buffer.0, NonNull::from(&mut raw));
                let ptr = NonNull::new(raw.cast_mut()).filter(|_| status == 0).ok_or_else(|| failure("画中画帧格式不支持"))?;
                self.format = Some(CFRetained::from_raw(ptr));
            }
            let format = self.format.as_ref().ok_or_else(|| failure("没有画面格式"))?;
            let mut timing = CMSampleTimingInfo { duration: cm_time(duration), presentationTimeStamp: cm_time(pts), decodeTimeStamp: kCMTimeInvalid };
            let mut raw = ptr::null_mut();
            let status = CMSampleBuffer::create_ready_with_image_buffer(None, &buffer.0, format, NonNull::from(&mut timing), NonNull::from(&mut raw));
            let ptr = NonNull::new(raw).filter(|_| status == 0).ok_or_else(|| failure("无法包装画中画帧"))?;
            let sample = CFRetained::from_raw(ptr);
            // 取出的都是已经到点的帧。特别是暂停时重放最后一帧，不能因为它的 PTS 比时间基早而丢弃。
            if let (Some(attachments), Some(immediate)) = (sample.sample_attachments_array(true), kCFBooleanTrue) {
                let dict = attachments.value_at_index(0).cast::<CFMutableDictionary>();
                let key = ptr::from_ref(kCMSampleAttachmentKey_DisplayImmediately).cast();
                CFMutableDictionary::set_value(dict.as_ref(), key, ptr::from_ref(immediate).cast());
            }
            let _: () = msg_send![&*self.renderer, enqueueSampleBuffer: &*sample];
        }
        Ok(())
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.layer.removeFromSuperlayer();
    }
}
