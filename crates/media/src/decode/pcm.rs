//! 框架自己的 PCM 解码：不压缩的声音换成浮点（8 位无符号，16、24、32 位有符号整数，32、64 位浮点，大端小端）

use super::AudioDecoder;
use crate::error::MediaError;
use crate::frame::AudioBuffer;
use crate::info::{AudioTrackInfo, Codec, PcmFormat};
use crate::packet::Packet;

pub(super) fn decoder(track: &AudioTrackInfo) -> Result<Box<dyn AudioDecoder>, MediaError> {
    match (track.codec, track.pcm) {
        (Codec::Pcm, Some(format)) if track.channels > 0 && track.sample_rate > 0 => {
            Ok(Box::new(PcmDecoder { format, sample_rate: track.sample_rate, channels: track.channels }))
        }
        _ => Err(MediaError::unsupported(track.codec, "不是框架认得的 PCM")),
    }
}

struct PcmDecoder {
    format: PcmFormat,
    sample_rate: u32,
    channels: u16,
}

impl AudioDecoder for PcmDecoder {
    fn info(&self) -> crate::DecoderInfo {
        crate::DecoderInfo { name: "PCM", hardware_accelerated: Some(false) }
    }

    fn decode(&mut self, packet: &Packet, out: &mut dyn FnMut(AudioBuffer)) -> Result<(), MediaError> {
        let samples = convert(&packet.data, self.format);
        let whole = samples.len() - samples.len() % usize::from(self.channels);
        let mut samples = samples;
        samples.truncate(whole);
        if !samples.is_empty() {
            out(AudioBuffer::new(packet.pts, self.sample_rate, self.channels, samples)?);
        }
        Ok(())
    }

    fn drain(&mut self, _: &mut dyn FnMut(AudioBuffer)) -> Result<(), MediaError> {
        Ok(())
    }

    fn reset(&mut self) {}
}

/// 字节换成 -1..1 的浮点样本；末尾不够一个样本的字节扔掉
pub(crate) fn convert(data: &[u8], f: PcmFormat) -> Vec<f32> {
    let width = usize::from(f.bits / 8);
    data.chunks_exact(width)
        .map(|b| {
            let mut be = [0u8; 8];
            // 统一成大端再读
            for (i, &byte) in b.iter().enumerate() {
                be[if f.little_endian { width - 1 - i } else { i }] = byte;
            }
            match (f.float, f.bits) {
                (true, 32) => f32::from_be_bytes([be[0], be[1], be[2], be[3]]),
                (true, _) => f64::from_be_bytes(be) as f32,
                (false, 8) => (f32::from(be[0]) - 128.0) / 128.0,
                (false, 16) => f32::from(i16::from_be_bytes([be[0], be[1]])) / 32768.0,
                (false, 24) => (i32::from_be_bytes([be[0], be[1], be[2], 0]) >> 8) as f32 / 8_388_608.0,
                (false, _) => i32::from_be_bytes([be[0], be[1], be[2], be[3]]) as f32 / 2_147_483_648.0,
            }
        })
        .collect()
}
