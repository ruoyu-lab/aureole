//! AudioToolbox 解声音：AAC（含 HE-AAC）、MP3、ALAC、Opus。解成交错的 32 位浮点，声道数照原样（引擎再混成立体声）。
//!
//! 一个包一个包地喂：转换器要输入时，回调把当前这个包交给它；包用完了回一个"暂时没有"，转换器就把解好的交出来。

use std::ffi::c_void;
use std::ptr::{self, NonNull};

use objc2_audio_toolbox::{
    AudioConverterDispose, AudioConverterFillComplexBuffer, AudioConverterNew, AudioConverterRef, AudioConverterReset, AudioConverterSetProperty,
    AudioFormatGetProperty, AudioFormatInfo, kAudioConverterDecompressionMagicCookie, kAudioFormatProperty_FormatInfo, kAudioFormatProperty_FormatList,
};
use objc2_core_audio_types::{
    AudioBuffer as SysBuffer, AudioBufferList, AudioFormatListItem, AudioStreamBasicDescription, AudioStreamPacketDescription, kAudioFormatAppleLossless,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked, kAudioFormatLinearPCM, kAudioFormatMPEG4AAC, kAudioFormatMPEGLayer3, kAudioFormatOpus,
};

use super::{four_cc, status_text};
use crate::decode::AudioDecoder;
use crate::error::MediaError;
use crate::frame::AudioBuffer;
use crate::info::{AudioTrackInfo, Codec};
use crate::packet::Packet;
use crate::time::MediaTime;

/// 输入回调说"这次没有了"（不是错，只是等下一个包）
const NO_INPUT_YET: i32 = four_cc(b"wait") as i32;
/// 一次最多取多少帧
const CHUNK_FRAMES: usize = 4096;

/// 交给输入回调的：当前要喂的包
struct Feed {
    data: *const u8,
    len: u32,
    channels: u32,
    /// 还没交出去
    pending: bool,
    /// 读完了：告诉转换器没有输入了，把压着的交出来
    end: bool,
    desc: AudioStreamPacketDescription,
}

/// 系统的转换器，丢掉时释放
struct Converter(AudioConverterRef);

impl Drop for Converter {
    fn drop(&mut self) {
        // SAFETY: 转换器由 AudioConverterNew 建，只释放这一次
        unsafe { AudioConverterDispose(self.0) };
    }
}

pub(crate) struct AcDecoder {
    converter: Converter,
    feed: Box<Feed>,
    sample_rate: u32,
    channels: u16,
    /// 解出来的第一帧对应的时间（跳转以后按第一个包重新定）和从那以后交出去了多少帧
    base: Option<MediaTime>,
    frames_out: u64,
    buffer: Vec<f32>,
}

// SAFETY: 转换器和 `feed` 里的裸指针只在拿着解码器的线程上用（`feed.data` 只在一次解码调用里指向包的数据）
unsafe impl Send for AcDecoder {}

pub(crate) fn decoder(track: &AudioTrackInfo) -> Result<Box<dyn AudioDecoder>, MediaError> {
    let (format_id, cookie) = match track.codec {
        Codec::Aac if !track.config.is_empty() => (kAudioFormatMPEG4AAC, Some(esds_cookie(&track.config))),
        Codec::Alac if !track.config.is_empty() => (kAudioFormatAppleLossless, Some(track.config.to_vec())),
        Codec::Mp3 => (kAudioFormatMPEGLayer3, None),
        Codec::Opus if !track.config.is_empty() => (kAudioFormatOpus, Some(opus_head(&track.config))),
        Codec::Aac | Codec::Alac | Codec::Opus => return Err(MediaError::invalid(format!("{} 缺少解码器配置", track.codec))),
        _ => return Err(MediaError::unsupported(track.codec, "系统的声音解码不支持这种编码")),
    };
    let source = source_format(format_id, cookie.as_deref(), track)?;
    let channels = u16::try_from(source.mChannelsPerFrame).ok().filter(|c| *c > 0).unwrap_or(track.channels.max(1));
    let sample_rate = source.mSampleRate as u32;
    if sample_rate == 0 {
        return Err(MediaError::invalid(format!("{} 的采样率不对", track.codec)));
    }
    let bytes_per_frame = 4 * u32::from(channels);
    let target = AudioStreamBasicDescription {
        mSampleRate: source.mSampleRate,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: bytes_per_frame,
        mFramesPerPacket: 1,
        mBytesPerFrame: bytes_per_frame,
        mChannelsPerFrame: u32::from(channels),
        mBitsPerChannel: 32,
        mReserved: 0,
    };
    let mut raw: AudioConverterRef = ptr::null_mut();
    // SAFETY: 两个格式描述都在栈上、有效；输出指针指向本地变量
    let status = unsafe { AudioConverterNew(NonNull::from(&source), NonNull::from(&target), NonNull::from(&mut raw)) };
    if status != 0 || raw.is_null() {
        return Err(MediaError::unsupported(track.codec, format!("系统的声音解码器打不开：{}", status_text(status))));
    }
    let converter = Converter(raw);
    if let Some(cookie) = &cookie {
        // SAFETY: 转换器有效；数据有 `cookie.len()` 字节，系统在这一句里复制走
        let status = unsafe { AudioConverterSetProperty(converter.0, kAudioConverterDecompressionMagicCookie, cookie.len() as u32, NonNull::from(&cookie[0]).cast()) };
        if status != 0 {
            return Err(MediaError::invalid(format!("{} 的解码器配置不对：{}", track.codec, status_text(status))));
        }
    }
    let feed = Box::new(Feed {
        data: ptr::null(),
        len: 0,
        channels: source.mChannelsPerFrame,
        pending: false,
        end: false,
        desc: AudioStreamPacketDescription { mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: 0 },
    });
    let buffer = vec![0.0; CHUNK_FRAMES * usize::from(channels)];
    Ok(Box::new(AcDecoder { converter, feed, sample_rate, channels, base: None, frames_out: 0, buffer }))
}

/// 源格式：有配置的问系统（HE-AAC 这种分层的取最高的一层），MP3 按轨道信息填
fn source_format(format_id: u32, cookie: Option<&[u8]>, track: &AudioTrackInfo) -> Result<AudioStreamBasicDescription, MediaError> {
    let mut asbd = AudioStreamBasicDescription {
        // Opus 一律按 48 kHz 解
        mSampleRate: if format_id == kAudioFormatOpus { 48000.0 } else { f64::from(track.sample_rate) },
        mFormatID: format_id,
        mFormatFlags: 0,
        mBytesPerPacket: 0,
        // MP3 按版本每包 1152 或 576 帧；Opus 一个包常见 20 毫秒（配置里没写，按这个给系统）
        mFramesPerPacket: if format_id == kAudioFormatMPEGLayer3 {
            if track.sample_rate >= 32000 { 1152 } else { 576 }
        } else if format_id == kAudioFormatOpus {
            960
        } else {
            0
        },
        mBytesPerFrame: 0,
        mChannelsPerFrame: u32::from(track.channels),
        mBitsPerChannel: 0,
        mReserved: 0,
    };
    let Some(cookie) = cookie else { return Ok(asbd) };
    let Some(cookie_ptr) = NonNull::new(cookie.as_ptr().cast_mut()) else { return Ok(asbd) };
    let info = AudioFormatInfo { mASBD: asbd, mMagicCookie: cookie_ptr.cast(), mMagicCookieSize: cookie.len() as u32 };
    let mut list = [AudioFormatListItem { mASBD: asbd, mChannelLayoutTag: 0 }; 4];
    let mut size = size_of_val(&list) as u32;
    // SAFETY: 说明符是栈上的 AudioFormatInfo（配置数据活过这一句）；输出写进栈上的数组，`size` 是它的字节数
    let status = unsafe {
        AudioFormatGetProperty(kAudioFormatProperty_FormatList, size_of::<AudioFormatInfo>() as u32, ptr::from_ref(&info).cast(), &mut size, list.as_mut_ptr().cast())
    };
    if status == 0 && size as usize >= size_of::<AudioFormatListItem>() {
        // 第一项是质量最高的一层（HE-AAC 的扩展采样率、声道）
        return Ok(list[0].mASBD);
    }
    let mut size = size_of::<AudioStreamBasicDescription>() as u32;
    // SAFETY: 说明符是配置数据本身；输出写进栈上的格式描述
    let status = unsafe { AudioFormatGetProperty(kAudioFormatProperty_FormatInfo, cookie.len() as u32, cookie.as_ptr().cast(), &mut size, ptr::from_mut(&mut asbd).cast()) };
    if status != 0 {
        return Err(MediaError::invalid(format!("{} 的解码器配置不对：{}", track.codec, status_text(status))));
    }
    Ok(asbd)
}

/// Opus 的配置给系统时用 OpusHead 的写法（Matroska 的 CodecPrivate 就是它）；MP4 的 `dOps` 是大端、没有开头的标记，换过来
fn opus_head(config: &[u8]) -> Vec<u8> {
    if config.starts_with(b"OpusHead") || config.len() < 11 {
        return config.to_vec();
    }
    let mut head = b"OpusHead".to_vec();
    head.push(1);
    head.push(config[1]);
    head.extend(u16::from_be_bytes([config[2], config[3]]).to_le_bytes());
    head.extend(u32::from_be_bytes([config[4], config[5], config[6], config[7]]).to_le_bytes());
    head.extend(i16::from_be_bytes([config[8], config[9]]).to_le_bytes());
    head.extend_from_slice(&config[10..]);
    head
}

/// 系统要的 AAC 配置是 MP4 的 ES 描述符的样子：把 AudioSpecificConfig 包进去
fn esds_cookie(asc: &[u8]) -> Vec<u8> {
    fn descriptor(tag: u8, body: &[u8], out: &mut Vec<u8>) {
        out.push(tag);
        // 长度用四个字节的可扩展写法（每字节七位）
        let len = body.len() as u32;
        out.extend([0x80 | ((len >> 21) & 0x7f) as u8, 0x80 | ((len >> 14) & 0x7f) as u8, 0x80 | ((len >> 7) & 0x7f) as u8, (len & 0x7f) as u8]);
        out.extend_from_slice(body);
    }
    let mut specific = Vec::new();
    descriptor(0x05, asc, &mut specific);
    // 解码器配置：对象类型 0x40（MPEG-4 音频），流类型 5（音频）<< 2 | 1，缓冲大小和码率填零
    let mut config = vec![0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    config.extend(specific);
    let mut es = vec![0, 0, 0]; // ES_ID、标志
    descriptor(0x04, &config, &mut es);
    descriptor(0x06, &[0x02], &mut es);
    let mut out = Vec::new();
    descriptor(0x03, &es, &mut out);
    out
}

/// 转换器要输入时调用：交出当前的包，或者说"暂时没有"/"读完了"
unsafe extern "C-unwind" fn feed_input(
    _converter: AudioConverterRef,
    packets: NonNull<u32>,
    data: NonNull<AudioBufferList>,
    descriptions: *mut *mut AudioStreamPacketDescription,
    user: *mut c_void,
) -> i32 {
    // SAFETY: `user` 是解码器的 `Feed`，在 FillComplexBuffer 调用期间独占
    let feed = unsafe { &mut *user.cast::<Feed>() };
    // SAFETY: 系统给的输出参数在回调期间有效
    unsafe {
        if !feed.pending {
            *packets.as_ptr() = 0;
            // 读完了回零（转换器把压着的交出来），否则回"暂时没有"
            return if feed.end { 0 } else { NO_INPUT_YET };
        }
        feed.pending = false;
        let list = data.as_ptr();
        (*list).mNumberBuffers = 1;
        (*list).mBuffers[0] = SysBuffer { mNumberChannels: feed.channels, mDataByteSize: feed.len, mData: feed.data.cast_mut().cast() };
        *packets.as_ptr() = 1;
        if !descriptions.is_null() {
            feed.desc = AudioStreamPacketDescription { mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: feed.len };
            *descriptions = &raw mut feed.desc;
        }
    }
    0
}

impl AcDecoder {
    /// 把转换器能交的都取出来
    fn pull(&mut self, out: &mut dyn FnMut(AudioBuffer)) -> Result<(), MediaError> {
        let channels = usize::from(self.channels);
        loop {
            let mut frames = CHUNK_FRAMES as u32;
            let mut list = AudioBufferList {
                mNumberBuffers: 1,
                mBuffers: [SysBuffer { mNumberChannels: u32::from(self.channels), mDataByteSize: (self.buffer.len() * 4) as u32, mData: self.buffer.as_mut_ptr().cast() }],
            };
            let user = ptr::from_mut::<Feed>(&mut self.feed).cast();
            // SAFETY: 转换器有效；输出缓冲有 CHUNK_FRAMES 帧；`feed` 在这一句里只由回调用
            let status = unsafe { AudioConverterFillComplexBuffer(self.converter.0, Some(feed_input), user, NonNull::from(&mut frames), NonNull::from(&mut list), ptr::null_mut()) };
            if status != 0 && status != NO_INPUT_YET {
                return Err(MediaError::decode(format!("声音解码出错：{}", status_text(status))));
            }
            let got = frames as usize;
            if got > 0 {
                let time = self.base.unwrap_or(MediaTime::ZERO) + MediaTime::from_rational(self.frames_out.min(i64::MAX as u64) as i64, self.sample_rate);
                self.frames_out += got as u64;
                out(AudioBuffer::new(time, self.sample_rate, self.channels, self.buffer[..got * channels].to_vec())?);
            }
            // 取满了可能还有；没取满（输入用完了）就到此为止
            if got < CHUNK_FRAMES {
                return Ok(());
            }
        }
    }
}

impl AudioDecoder for AcDecoder {
    fn info(&self) -> crate::DecoderInfo {
        crate::DecoderInfo { name: "AudioToolbox", hardware_accelerated: None }
    }

    fn decode(&mut self, packet: &Packet, out: &mut dyn FnMut(AudioBuffer)) -> Result<(), MediaError> {
        if packet.data.is_empty() {
            return Ok(());
        }
        // 跳转以后的第一个包定下时间，之后按解出来的帧数往后数（解码器有延迟也对得上）
        self.base.get_or_insert(packet.pts);
        self.feed.data = packet.data.as_ptr();
        self.feed.len = packet.data.len() as u32;
        self.feed.pending = true;
        let result = self.pull(out);
        // 包的数据只借到这里
        self.feed.pending = false;
        self.feed.data = ptr::null();
        result
    }

    fn drain(&mut self, out: &mut dyn FnMut(AudioBuffer)) -> Result<(), MediaError> {
        self.feed.end = true;
        let result = self.pull(out);
        self.reset();
        result
    }

    fn reset(&mut self) {
        // SAFETY: 转换器有效
        unsafe { AudioConverterReset(self.converter.0) };
        self.feed.pending = false;
        self.feed.end = false;
        self.feed.data = ptr::null();
        self.base = None;
        self.frames_out = 0;
    }
}
