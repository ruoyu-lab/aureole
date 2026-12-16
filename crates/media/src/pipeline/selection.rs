//! 从媒体信息选出实际可解的轨道。查询和播放用相同的顺序，打开时直接接管已建好的解码器。

use crate::decode::{AudioDecoder, VideoDecoder, audio_decoder, video_decoder};
use crate::{MediaError, MediaInfo};

/// 这台机器实际能放的内容。缺一条轨仍可以播放另一条，降级原因也随结果返回。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybackSupport {
    /// 能否解出画面
    pub video: bool,
    /// 选中的声音轨在 [`MediaInfo::audio_tracks`] 里的序号。无声音时为 `None`。
    pub audio_track: Option<usize>,
    /// 有画面但无法解码时的原因
    pub video_error: Option<MediaError>,
    /// 默认音轨无法解码的原因，即使已找到备用音轨也保留
    pub audio_error: Option<MediaError>,
}

/// 试着打开解码器，返回和播放器一样的选择。默认音轨放不了时，按文件顺序尝试其余音轨。
/// 没有任何能放的轨道才返回错误。只检查解码器能否建立，不读媒体包，也不打开声音设备。
pub fn can_play(info: &MediaInfo) -> Result<PlaybackSupport, MediaError> {
    Ok(Selection::new(info)?.support)
}

pub(super) struct Selection {
    pub(super) support: PlaybackSupport,
    pub(super) video: Option<Box<dyn VideoDecoder>>,
    pub(super) audio: Option<Box<dyn AudioDecoder>>,
}

impl Selection {
    pub(super) fn new(info: &MediaInfo) -> Result<Self, MediaError> {
        let mut support = PlaybackSupport::default();
        let video = info.video.as_ref().and_then(|track| match video_decoder(track) {
            Ok(decoder) => {
                support.video = true;
                Some(decoder)
            }
            Err(e) => {
                support.video_error = Some(e);
                None
            }
        });
        let preferred = info.audio_track.filter(|&i| i < info.audio_tracks.len());
        let order = preferred.into_iter().chain((0..info.audio_tracks.len()).filter(|&i| Some(i) != preferred));
        let mut audio = None;
        for i in order {
            match audio_decoder(&info.audio_tracks[i]) {
                Ok(decoder) => {
                    support.audio_track = Some(i);
                    audio = Some(decoder);
                    break;
                }
                Err(error) => {
                    support.audio_error.get_or_insert(error);
                }
            }
        }
        if video.is_none() && audio.is_none() {
            return Err(support.video_error.or(support.audio_error).unwrap_or(MediaError::NothingToPlay));
        }
        Ok(Self { support, video, audio })
    }
}
