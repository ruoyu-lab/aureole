//! 解封装：从文件里按顺序读出压缩的包，跳转时把读的位置挪到关键帧。
//!
//! 不同容器实现同一个 [`Demuxer`]，按文件头认格式。独立音频文件可共用 `audio` 的单轨适配器。

pub(crate) mod audio;
pub(crate) mod mkv;
pub(crate) mod mp4;
#[cfg(feature = "network")]
pub(crate) mod ts;

use std::sync::Arc;

use crate::error::MediaError;
use crate::info::MediaInfo;
use crate::io::ByteSource;
use crate::packet::{Packet, TrackKind};
use crate::time::MediaTime;

/// 读出来的一个包和它属于哪条轨道
#[derive(Debug)]
pub(crate) struct DemuxedPacket {
    pub(crate) track: TrackKind,
    pub(crate) packet: Packet,
}

/// 一种容器的读法
pub(crate) trait Demuxer: Send {
    /// 把缓存的字节范围映射回媒体时间，按需建立一次。
    #[cfg(feature = "network")]
    fn timeline(&self) -> Option<crate::network::Timeline> { None }

    /// 当前独立分段第一帧的显示时间。用于将容器内部时间戳映射到清单时间。
    #[cfg(feature = "network")]
    fn origin(&self) -> MediaTime { MediaTime::ZERO }

    /// 文件里有什么
    fn info(&self) -> &MediaInfo;

    /// 下一个包（两条轨道按解码时间交替）；读完了是 `None`
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, MediaError>;

    /// 画面轨道挪到显示时间不晚于 `target` 的关键帧（目标在第一个关键帧之前时挪到第一个）。
    /// 返回这个关键帧的显示时间；没有画面轨道时是 `None`
    fn seek_video(&mut self, target: MediaTime) -> Option<MediaTime>;

    /// 显示时间不晚于 `target` 的关键帧的显示时间（只查，不挪）；没有画面轨道时是 `None`
    fn video_keyframe_before(&self, target: MediaTime) -> Option<MediaTime>;

    /// 声音轨道挪到 `target` 附近，按编码需要提前预读。多出来的由引擎按时间扔掉
    fn seek_audio(&mut self, target: MediaTime) -> Result<(), MediaError>;

    /// 不读这条轨道了（它放不了：没有解码器）
    fn disable(&mut self, track: TrackKind);

    /// 改放第 `index` 条声音轨（`info().audio_tracks` 里的位置）：之后交出的声音包是它的，`info()` 的 `audio_track` 跟着变。
    /// 新那条从哪读由接下来的 [`Self::seek_audio`] 定（调用的地方马上会调）
    fn select_audio(&mut self, index: usize) -> Result<(), MediaError> {
        if self.info().audio_track == Some(index) {
            return Ok(());
        }
        Err(MediaError::invalid("这个文件只有一条声音轨"))
    }
}

/// 认格式、打开
pub(crate) fn open(source: Arc<dyn ByteSource>) -> Result<Box<dyn Demuxer>, MediaError> {
    let mut head = [0u8; 12];
    let n = source.len().min(head.len() as u64) as usize;
    source.read_exact_at(0, &mut head[..n])?;
    if mp4::probe(&head[..n]) {
        return Ok(Box::new(mp4::Mp4Demuxer::open(source)?));
    }
    if mkv::probe(&head[..n]) {
        return Ok(Box::new(mkv::MkvDemuxer::open(source)?));
    }
    audio::open(source, &head[..n])
}
