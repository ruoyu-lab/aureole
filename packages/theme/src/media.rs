//! 播放器（`aureole::media` 的画面元素自带的控件）在 [`Look`] 下：进度条、音量条换成外观的强调色。
//! 设置菜单、音量弹出层的圆角播放器自己按外观的面板圆角推，跟着圆角档变，这里不用管。

use aureole::media::parts as media;
use aureole::prelude::*;
use aureole::theme::tone;

use crate::Look;

pub(crate) fn apply(theme: Theme, _look: Look) -> Theme {
    theme
        .part(&media::SEEK_FILL, |s| s.background(tone(|p| p.accent)))
        .part(&media::SEEK_THUMB, |s| s.background(tone(|p| p.accent)))
        .part(&media::VOLUME_FILL, |s| s.background(tone(|p| p.accent)))
        .part(&media::VOLUME_THUMB, |s| s.background(tone(|p| p.accent)))
}
