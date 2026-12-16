//! AVC Annex B 转成与 MP4 相同的长度前缀和 avcC。和文件输入共用 SPS 解析。

use crate::{Codec, VideoTrackInfo};

#[derive(Default)]
pub(super) struct Avc {
    sps: Vec<u8>,
    pps: Vec<u8>,
}

impl Avc {
    pub fn convert(&mut self, bytes: &[u8]) -> Option<(Vec<u8>, bool)> {
        let mut data = Vec::with_capacity(bytes.len());
        let (mut picture, mut sync) = (false, false);
        let mut starts = bytes.windows(3).enumerate().filter_map(|(i, s)| (s == [0, 0, 1]).then_some(i)).peekable();
        while let Some(start) = starts.next() {
            let mut end = starts.peek().copied().unwrap_or(bytes.len());
            while end > start + 3 && bytes[end - 1] == 0 { end -= 1; }
            let nal = bytes.get(start + 3..end)?;
            if nal.is_empty() { continue; }
            match nal[0] & 31 {
                7 => { self.sps = nal.to_vec(); continue; }
                8 => { self.pps = nal.to_vec(); continue; }
                9 => continue,
                5 => { picture = true; sync = true; }
                1..=4 => picture = true,
                _ => {}
            }
            data.extend_from_slice(&u32::try_from(nal.len()).ok()?.to_be_bytes());
            data.extend_from_slice(nal);
        }
        picture.then_some((data, sync))
    }

    pub fn track(&self) -> Option<VideoTrackInfo> {
        let sps = &self.sps;
        let (width, height, color) = crate::bitstream::video::avc_sps(sps)?;
        if self.pps.is_empty() { return None; }
        let mut config = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
        config.extend_from_slice(&u16::try_from(sps.len()).ok()?.to_be_bytes());
        config.extend_from_slice(sps);
        config.push(1);
        config.extend_from_slice(&u16::try_from(self.pps.len()).ok()?.to_be_bytes());
        config.extend_from_slice(&self.pps);
        Some(VideoTrackInfo {
            codec: Codec::H264, config: config.into(), width, height, pixel_aspect: [1, 1], rotation: 0,
            frame_rate: None, color, nal_length_size: 4,
        })
    }
}
