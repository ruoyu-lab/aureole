//! 不同容器共用的码流信息。包括 AAC 解码配置和精确跳转时的视频帧引用判断。

pub(crate) mod video;

use crate::info::Codec;

/// MPEG-4 Audio 采样率索引，MP4、Matroska、ADTS 共用。
pub(crate) const AAC_RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

pub(crate) fn aac_config(object: u8, index: u8, layout: u8) -> [u8; 2] {
    (u16::from(object) << 11 | u16::from(index) << 7 | u16::from(layout) << 3).to_be_bytes()
}

/// `data` 是长度前缀的一帧（MP4 里的样子，每个 NAL 前面 `nal_length_size` 个字节是长度）：
/// 里面的画面数据都标着"别的帧不参考"时为真。看不懂、不认识的编码一律当作要参考（不扔）
pub(crate) fn is_disposable(codec: Codec, nal_length_size: u8, mut data: &[u8]) -> bool {
    let n = usize::from(nal_length_size);
    if !(1..=4).contains(&n) || !matches!(codec, Codec::H264 | Codec::Hevc) {
        return false;
    }
    let mut saw_picture = false;
    while !data.is_empty() {
        let Some(&header) = video::nal(&mut data, n).and_then(|unit| unit.first()) else { return false };
        match codec {
            // H.264：类型 1–5 是画面数据，nal_ref_idc（第 5、6 位）为零就是不被参考
            Codec::H264 => {
                let kind = header & 0x1f;
                if (1..=5).contains(&kind) {
                    if header & 0x60 != 0 {
                        return false;
                    }
                    saw_picture = true;
                }
            }
            // HEVC：类型 0–31 是画面数据，其中 0–14 的偶数是"子层不参考"的（TRAIL_N、TSA_N、STSA_N、RADL_N、RASL_N……）
            _ => {
                let kind = (header >> 1) & 0x3f;
                if kind < 32 {
                    if kind > 14 || kind % 2 == 1 {
                        return false;
                    }
                    saw_picture = true;
                }
            }
        }
    }
    saw_picture
}
