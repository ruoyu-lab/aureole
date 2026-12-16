//! 第二层扩展接口：解码器。按编码登记，解封装、同步、上屏仍用引擎的。
//!
//! 找解码器的顺序：应用登记的（后登记的先试）→ 框架自己写的（不收专利费的格式：PCM、FLAC）→ 系统的硬件解码。
//! 某个工厂返回"放不了这种编码"（比如只认某些档次）时接着试下一个。

pub(crate) mod flac;
mod pcm;

use std::sync::{Arc, Mutex, PoisonError};

use crate::error::MediaError;
use crate::frame::{AudioBuffer, VideoFrame};
use crate::info::{AudioTrackInfo, Codec, VideoTrackInfo};
use crate::packet::Packet;

/// 画面解码器
pub trait VideoDecoder: Send {
    /// 当前后端，硬件加速状态不明时保留未知。此方法应当只读缓存的状态。
    fn info(&self) -> crate::DecoderInfo {
        crate::DecoderInfo { name: std::any::type_name::<Self>(), hardware_accelerated: None }
    }

    /// 解一个包；解出来的帧（零个或几个；有 B 帧时按解码顺序，引擎按显示时间重排）交给 `out`
    fn decode(&mut self, packet: &Packet, out: &mut dyn FnMut(VideoFrame)) -> Result<(), MediaError>;

    /// 解一个只给后面的帧当参考、自己不显示的包（精确跳转时目标以前的帧）：能省掉这一帧的输出就省掉。
    /// 之前的包解出来的帧照常交给 `out`。默认照常解（引擎会扔掉目标以前的帧）
    fn decode_hidden(&mut self, packet: &Packet, out: &mut dyn FnMut(VideoFrame)) -> Result<(), MediaError> {
        self.decode(packet, out)
    }

    /// 读完了：把还压在解码器里的帧都交出来
    fn drain(&mut self, out: &mut dyn FnMut(VideoFrame)) -> Result<(), MediaError>;

    /// 跳转以后：扔掉压着的帧，下一个包是关键帧
    fn reset(&mut self);
}

/// 声音解码器
pub trait AudioDecoder: Send {
    /// 当前后端，硬件加速状态不明时保留未知。此方法应当只读缓存的状态。
    fn info(&self) -> crate::DecoderInfo {
        crate::DecoderInfo { name: std::any::type_name::<Self>(), hardware_accelerated: None }
    }

    /// 解一个包；解出来的声音交给 `out`（时间按包的显示时间算）
    fn decode(&mut self, packet: &Packet, out: &mut dyn FnMut(AudioBuffer)) -> Result<(), MediaError>;

    /// 读完了：把还压着的交出来
    fn drain(&mut self, out: &mut dyn FnMut(AudioBuffer)) -> Result<(), MediaError>;

    /// 跳转以后：清掉压着的
    fn reset(&mut self);
}

type VideoFactory = Arc<dyn Fn(&VideoTrackInfo) -> Result<Box<dyn VideoDecoder>, MediaError> + Send + Sync>;
type AudioFactory = Arc<dyn Fn(&AudioTrackInfo) -> Result<Box<dyn AudioDecoder>, MediaError> + Send + Sync>;

/// 应用登记的解码器（进程里共用一份）
struct Registry {
    video: Vec<(Codec, VideoFactory)>,
    audio: Vec<(Codec, AudioFactory)>,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry { video: Vec::new(), audio: Vec::new() });

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 给 `codec` 登记一个画面解码器：优先于系统的。之后打开的文件生效
///
/// ```no_run
/// # use aureole_media::*;
/// struct MyAv1;
/// impl VideoDecoder for MyAv1 {
///     fn decode(&mut self, _: &Packet, _: &mut dyn FnMut(VideoFrame)) -> Result<(), MediaError> { Ok(()) }
///     fn drain(&mut self, _: &mut dyn FnMut(VideoFrame)) -> Result<(), MediaError> { Ok(()) }
///     fn reset(&mut self) {}
/// }
/// register_video_decoder(Codec::Av1, |_track| Ok(Box::new(MyAv1)));
/// ```
pub fn register_video_decoder(codec: Codec, factory: impl Fn(&VideoTrackInfo) -> Result<Box<dyn VideoDecoder>, MediaError> + Send + Sync + 'static) {
    registry().video.push((codec, Arc::new(factory)));
}

/// 给 `codec` 登记一个声音解码器：优先于框架自带的和系统的。之后打开的文件生效
pub fn register_audio_decoder(codec: Codec, factory: impl Fn(&AudioTrackInfo) -> Result<Box<dyn AudioDecoder>, MediaError> + Send + Sync + 'static) {
    registry().audio.push((codec, Arc::new(factory)));
}

/// 一个候选的结果：成功、或者出了别的错就到此为止；"放不了这种编码"就记下原因，接着试下一个
fn settle<T>(result: Result<T, MediaError>, last: &mut MediaError) -> Option<Result<T, MediaError>> {
    match result {
        Err(e @ MediaError::UnsupportedCodec { .. }) => {
            *last = e;
            None
        }
        other => Some(other),
    }
}

/// 给画面轨道找解码器
pub(crate) fn video_decoder(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>, MediaError> {
    let registered: Vec<VideoFactory> = registry().video.iter().rev().filter(|(c, _)| *c == track.codec).map(|(_, f)| f.clone()).collect();
    let mut last = MediaError::unsupported(track.codec, "没有这种编码的解码器");
    for factory in registered {
        if let Some(done) = settle(factory(track), &mut last) {
            return done;
        }
    }
    if let Some(done) = settle(crate::platform::video_decoder(track), &mut last) {
        return done;
    }
    Err(last)
}

/// 给声音轨道找解码器
pub(crate) fn audio_decoder(track: &AudioTrackInfo) -> Result<Box<dyn AudioDecoder>, MediaError> {
    let registered: Vec<AudioFactory> = registry().audio.iter().rev().filter(|(c, _)| *c == track.codec).map(|(_, f)| f.clone()).collect();
    let mut last = MediaError::unsupported(track.codec, "没有这种编码的解码器");
    for factory in registered {
        if let Some(done) = settle(factory(track), &mut last) {
            return done;
        }
    }
    if let Some(done) = settle(pcm::decoder(track), &mut last) {
        return done;
    }
    if let Some(done) = settle(flac::decoder(track), &mut last) {
        return done;
    }
    if let Some(done) = settle(crate::platform::audio_decoder(track), &mut last) {
        return done;
    }
    Err(last)
}
