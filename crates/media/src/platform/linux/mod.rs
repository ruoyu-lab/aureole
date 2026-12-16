//! Linux 的后端：ALSA 出声（`alsa`，运行时加载）；MPRIS 的"正在播放"和媒体键、桌面门户的防休眠（`system`，走会话总线）。
//!
//! 画面的系统解码（VA-API）在下一步。Linux 没有统一的系统声音解码器，
//! 只放框架自己解的格式（PCM、FLAC）和应用登记的解码器。

pub(crate) mod alsa;
mod system;

pub(crate) use system::{KeepAwake, NowPlayingCenter};
