//! Media Foundation 解声音：AAC（含 HE-AAC）、MP3、ALAC；装了扩展时还有 Opus。解成交错的 32 位浮点，声道数照原样。
//! FLAC、PCM 是框架自己解的，不走这里。

use windows::Win32::Media::MediaFoundation::{
    IMFTransform, MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_SUBTYPE, MF_MT_USER_DATA, MFAudioFormat_AAC,
    MFAudioFormat_ALAC, MFAudioFormat_Float, MFAudioFormat_MP3, MFAudioFormat_Opus, MFMediaType_Audio, MFT_CATEGORY_AUDIO_DECODER,
};

use super::error_text;
use super::mf::{Output, Transform, media_type, read_sample};
use crate::decode::AudioDecoder;
use crate::error::MediaError;
use crate::frame::AudioBuffer;
use crate::info::{AudioTrackInfo, Codec};
use crate::packet::Packet;
use crate::time::MediaTime;

pub(crate) struct MfAudio {
    transform: Transform,
    sample_rate: u32,
    channels: u16,
    /// 解出来的第一帧对应的时间（跳转以后按第一个包重新定）和从那以后交出去了多少帧
    base: Option<MediaTime>,
    frames_out: u64,
}

// SAFETY: 解码器只在拿着它的那条线程（引擎线程）上用
unsafe impl Send for MfAudio {}

pub(crate) fn decoder(track: &AudioTrackInfo) -> Result<Box<dyn AudioDecoder>, MediaError> {
    let (subtype, user_data) = match track.codec {
        Codec::Aac if !track.config.is_empty() => (MFAudioFormat_AAC, Some(aac_user_data(&track.config))),
        Codec::Alac if !track.config.is_empty() => (MFAudioFormat_ALAC, Some(track.config.to_vec())),
        Codec::Opus if !track.config.is_empty() => (MFAudioFormat_Opus, Some(track.config.to_vec())),
        Codec::Mp3 => (MFAudioFormat_MP3, None),
        Codec::Aac | Codec::Alac | Codec::Opus => return Err(MediaError::invalid(format!("{} 缺少解码器配置", track.codec))),
        other => return Err(MediaError::unsupported(other, "系统的声音解码不支持这种编码")),
    };
    let mft = Transform::find(MFT_CATEGORY_AUDIO_DECODER, MFMediaType_Audio, subtype, track.codec)?;
    let input = media_type(MFMediaType_Audio, subtype)?;
    let rate = if track.codec == Codec::Opus { 48000 } else { track.sample_rate };
    // SAFETY: 设输入类型的属性，交给解码器
    unsafe {
        let _ = input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate);
        let _ = input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(track.channels.max(1)));
        if track.codec == Codec::Aac {
            // 0：不带 ADTS 头的原始 AAC（MP4、Matroska 里都是这样）
            let _ = input.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0);
        }
        if let Some(data) = &user_data {
            let _ = input.SetBlob(&MF_MT_USER_DATA, data);
        }
        mft.SetInputType(0, &input, 0).map_err(|e| MediaError::unsupported(track.codec, format!("系统的解码器不收这种输入：{}", error_text(&e))))?;
    }
    let (sample_rate, channels) = choose_float(&mft)?;
    Ok(Box::new(MfAudio { transform: Transform::start(mft)?, sample_rate, channels, base: None, frames_out: 0 }))
}

/// 在解码器给的输出格式里挑 32 位浮点，设上；返回采样率和声道数
fn choose_float(mft: &IMFTransform) -> Result<(u32, u16), MediaError> {
    for i in 0.. {
        // SAFETY: 变换器有效；列举到头时返回错误
        let Ok(t) = (unsafe { mft.GetOutputAvailableType(0, i) }) else { break };
        // SAFETY: 读类型的属性
        if unsafe { t.GetGUID(&MF_MT_SUBTYPE) }.ok() != Some(MFAudioFormat_Float) {
            continue;
        }
        // SAFETY: 设输出类型、读它的采样率和声道
        unsafe {
            mft.SetOutputType(0, &t, 0).map_err(|e| MediaError::decode(format!("设不了输出格式：{}", error_text(&e))))?;
            let rate = t.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(0);
            let channels = t.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(0) as u16;
            if rate == 0 || channels == 0 {
                return Err(MediaError::decode("系统的解码器给的输出格式不对"));
            }
            return Ok((rate, channels));
        }
    }
    Err(MediaError::decode("系统的声音解码器给不出浮点输出"))
}

/// AAC 的配置：HEAACWAVEINFO 去掉开头的 WAVEFORMATEX 那一段（12 个字节），后面接 AudioSpecificConfig
fn aac_user_data(asc: &[u8]) -> Vec<u8> {
    // 载荷类型 0（原始）、档次和级别 0xFE（没说）、结构类型 0，两个保留字段
    let mut data = vec![0, 0, 0xFE, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    data.extend_from_slice(asc);
    data
}

impl MfAudio {
    fn pull(&mut self, out: &mut dyn FnMut(AudioBuffer)) -> Result<(), MediaError> {
        loop {
            let mut changed = None;
            let output = self.transform.output(&mut |mft| {
                changed = Some(choose_float(mft)?);
                Ok(())
            })?;
            if let Some((rate, channels)) = changed {
                self.sample_rate = rate;
                self.channels = channels;
            }
            match output {
                Output::Sample(sample) => {
                    let samples: Vec<f32> = read_sample(&sample, |data, _| data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect())?;
                    let frames = samples.len() / usize::from(self.channels.max(1));
                    if frames == 0 {
                        continue;
                    }
                    let time = self.base.unwrap_or(MediaTime::ZERO) + MediaTime::from_rational(self.frames_out.min(i64::MAX as u64) as i64, self.sample_rate);
                    self.frames_out += frames as u64;
                    out(AudioBuffer::new(time, self.sample_rate, self.channels, samples)?);
                }
                Output::NeedInput => return Ok(()),
                Output::Changed => {}
            }
        }
    }
}

impl AudioDecoder for MfAudio {
    fn info(&self) -> crate::DecoderInfo {
        crate::DecoderInfo { name: "Media Foundation", hardware_accelerated: None }
    }

    fn decode(&mut self, packet: &Packet, out: &mut dyn FnMut(AudioBuffer)) -> Result<(), MediaError> {
        if packet.data.is_empty() {
            return Ok(());
        }
        // 跳转以后的第一个包定下时间，之后按解出来的帧数往后数（解码器有延迟也对得上）
        self.base.get_or_insert(packet.pts);
        if !self.transform.input(&packet.data, packet.pts, packet.duration)? {
            self.pull(out)?;
            if !self.transform.input(&packet.data, packet.pts, packet.duration)? {
                return Err(MediaError::decode("系统的声音解码器一直不收新的包"));
            }
        }
        self.pull(out)
    }

    fn drain(&mut self, out: &mut dyn FnMut(AudioBuffer)) -> Result<(), MediaError> {
        self.transform.drain();
        let result = self.pull(out);
        self.reset();
        result
    }

    fn reset(&mut self) {
        self.transform.flush();
        self.base = None;
        self.frames_out = 0;
    }
}
