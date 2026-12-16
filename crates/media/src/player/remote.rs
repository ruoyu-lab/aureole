//! 系统按钮只安装一次。处理时读取当前条目和应用回调，换项或编辑队列不会捕获过时的动作。

use std::rc::Rc;
use std::time::Duration;
use super::{PlaybackState, Player};
use crate::system::{NowPlaying, NowPlayingInfo, RemoteCommand, RemoteHandlers};

impl Player {
    fn metadata(&self) -> Option<NowPlaying> {
        let queue = self.inner.queue.borrow();
        let fallback = self.inner.now_playing.borrow();
        let Some(mut item) = queue.current().and_then(|item| item.now_playing.clone()) else {
            return fallback.clone();
        };
        if let Some(default) = fallback.as_ref() {
            if item.on_next.is_none() { item.on_next.clone_from(&default.on_next); }
            if item.on_previous.is_none() { item.on_previous.clone_from(&default.on_previous); }
        }
        Some(item)
    }

    fn remote_command(&self, cmd: RemoteCommand) -> bool {
        match cmd {
            RemoteCommand::Play => self.play(),
            RemoteCommand::Pause | RemoteCommand::Stop => self.pause(),
            RemoteCommand::Toggle => self.toggle(),
            RemoteCommand::SeekTo(secs) => {
                let Ok(at) = Duration::try_from_secs_f64(secs) else { return false };
                self.seek(at);
            }
            RemoteCommand::Next | RemoteCommand::Previous => {
                let forward = cmd == RemoteCommand::Next;
                let action = self.metadata().and_then(|info| if forward { info.on_next } else { info.on_previous });
                if let Some(f) = action { f(); }
                else if forward { return self.next(); }
                else { return self.previous(); }
            }
        }
        true
    }

    fn system_info(&self) -> Option<NowPlayingInfo> {
        let info = self.metadata()?;
        let inner = &self.inner;
        let queue = inner.queue.borrow();
        Some(NowPlayingInfo {
            next: info.on_next.is_some() || queue.adjacent(true).is_some(),
            previous: info.on_previous.is_some() || queue.adjacent(false).is_some(),
            title: info.title,
            artist: info.artist,
            album: info.album,
            duration: inner.info.with_untracked(|i| i.as_ref().and_then(|i| i.duration)).map(|d| d.as_secs_f64()),
            position: inner.position.get_untracked().as_secs_f64(),
            playing: inner.state.get_untracked() == PlaybackState::Playing && !inner.buffering.get_untracked(),
            rate: inner.rate.get_untracked(),
        })
    }

    pub(super) fn refresh_now_playing(&self) {
        self.sync_now_playing(false);
    }

    pub(super) fn sync_now_playing(&self, claim: bool) {
        let system = self.inner.system.borrow();
        let owns = system.owns_now_playing();
        if !owns && !claim { return; }
        let Some(info) = self.system_info() else {
            system.release();
            return;
        };
        if !owns {
            let weak = Rc::downgrade(&self.inner);
            system.claim(RemoteHandlers {
                handle: Rc::new(move |cmd| {
                    weak.upgrade().is_some_and(|inner| Player { inner }.remote_command(cmd))
                }),
            });
        }
        system.update(&info);
    }
}
