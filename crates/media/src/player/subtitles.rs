//! 字幕轨道和偏好属于播放器，画面、外屏和自定义界面可同时读取。
use std::cell::RefCell;
use std::path::Path;
use std::sync::PoisonError;

use super::Player;
use crate::{
    MediaError, MediaTime, SubtitleCue, SubtitleDocument, SubtitlePreferences, SubtitleSlot, SubtitleTrack, parse_subtitles, read_subtitles,
};
use reactive::{Signal, signal};

/// 打开时尚不知道内嵌轨道数，按来源单独编号。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    Embedded(usize),
    External(usize),
}

pub(super) struct Subtitles {
    external: RefCell<Vec<SubtitleDocument>>,
    revision: Signal<u64>,
    pub(super) cues: Signal<u64>,
    selected: Signal<[Option<Selection>; 2]>,
    preferences: [Signal<SubtitlePreferences>; 2],
}

impl Subtitles {
    pub(super) fn new() -> Self {
        Self {
            external: RefCell::new(Vec::new()),
            revision: signal(0),
            cues: signal(0),
            selected: signal([None; 2]),
            preferences: std::array::from_fn(|_| signal(SubtitlePreferences::default())),
        }
    }

    pub(super) fn clear(&self) {
        self.selected.set([None; 2]);
        self.external.borrow_mut().clear();
        self.revision.update(|n| *n += 1);
    }

    fn select(&self, slot: SubtitleSlot, next: Option<Selection>) {
        let mut selected = self.selected.get_untracked();
        let i = slot as usize;
        if next.is_some() && selected[1 - i] == next {
            selected[1 - i] = None;
        }
        selected[i] = next;
        self.selected.set_if_changed(selected);
    }
}

impl Player {
    /// 可选轨道，内嵌在前，外挂在后。
    pub fn subtitle_tracks(&self) -> Vec<SubtitleTrack> {
        let subs = &self.inner.subtitles;
        subs.revision.get();
        let mut tracks = self.inner.info.with(|i| i.as_ref().map(|i| i.subtitles.clone()).unwrap_or_default());
        tracks.extend(subs.external.borrow().iter().map(|d| d.track.clone()));
        tracks
    }

    /// 选择主字幕或副字幕。传入空值关闭该位置，选中另一位置的轨道会把它移到这里。越界序号不改变选择。
    pub fn set_subtitle_track(&self, slot: SubtitleSlot, track: Option<usize>) {
        let subs = &self.inner.subtitles;
        let embedded = self.inner.info.with_untracked(|i| i.as_ref().map_or(0, |i| i.subtitles.len()));
        let selected = match track {
            None => None,
            Some(i) if i < embedded => Some(Selection::Embedded(i)),
            Some(i) if i - embedded < subs.external.borrow().len() => Some(Selection::External(i - embedded)),
            Some(_) => return,
        };
        subs.select(slot, selected);
    }

    /// 所选轨道在 [`Self::subtitle_tracks`] 中的序号。
    pub fn subtitle_track(&self, slot: SubtitleSlot) -> Option<usize> {
        self.inner.subtitles.selected.get()[slot as usize].map(|track| match track {
            Selection::Embedded(i) => i,
            Selection::External(i) => self.inner.info.with(|info| info.as_ref().map_or(0, |info| info.subtitles.len())) + i,
        })
    }

    /// 添加解析好的外挂字幕并选中，可在后台调用 [`parse_subtitles`] 后交回主线程。
    pub fn add_subtitle_track(&self, slot: SubtitleSlot, mut doc: SubtitleDocument) {
        doc.track.external = true;
        self.attach_subtitles(slot, vec![doc]);
    }

    fn attach_subtitles(&self, slot: SubtitleSlot, docs: Vec<SubtitleDocument>) {
        let subs = &self.inner.subtitles;
        let first = subs.external.borrow().len();
        subs.external.borrow_mut().extend(docs);
        subs.revision.update(|n| *n += 1);
        subs.select(slot, Some(Selection::External(first)));
    }

    /// 添加并显示字幕文件内容。可传字符串或 SUP 字节。
    pub fn add_subtitles(&self, slot: SubtitleSlot, name: Option<String>, bytes: impl AsRef<[u8]>) -> Result<(), MediaError> {
        let mut doc = parse_subtitles(bytes)?;
        doc.track.name = name;
        self.add_subtitle_track(slot, doc);
        Ok(())
    }

    /// 同步读取外挂字幕。DVD 字幕选同名 idx 和 sub 中的任意一个，加载全部语言并选中第一条。
    pub fn load_subtitles(&self, slot: SubtitleSlot, path: impl AsRef<Path>) -> Result<(), MediaError> {
        self.attach_subtitles(slot, read_subtitles(path.as_ref())?);
        Ok(())
    }

    pub(crate) async fn pick_subtitles(&self, slot: SubtitleSlot) -> Result<(), MediaError> {
        let generation = self.inner.generation.get();
        let file = aureole_core::FileDialog::new().title("打开字幕").file_filter("字幕", crate::SUBTITLE_EXTENSIONS).pick_file().await;
        if let Some(path) = file {
            let Ok(docs) = aureole_core::spawn_blocking(move || read_subtitles(&path)).await else { return Ok(()) };
            let docs = docs?;
            if self.inner.generation.get() == generation {
                self.attach_subtitles(slot, docs);
            }
        }
        Ok(())
    }

    /// 当前字幕偏好。
    pub fn subtitle_preferences(&self, slot: SubtitleSlot) -> SubtitlePreferences {
        self.inner.subtitles.preferences[slot as usize].get()
    }

    /// 更新样式、位置和延迟，暂停时也立即刷新。
    pub fn set_subtitle_preferences(&self, slot: SubtitleSlot, mut preferences: SubtitlePreferences) {
        preferences.font_scale = if preferences.font_scale.is_finite() { preferences.font_scale.clamp(0.1, 10.0) } else { 1.0 };
        preferences.offset = preferences.offset.map(|v| if v.is_finite() { v } else { 0.0 });
        self.inner.subtitles.preferences[slot as usize].set_if_changed(preferences);
    }

    /// 只改变时间偏移。正值表示字幕晚于画面显示。
    pub fn set_subtitle_delay(&self, slot: SubtitleSlot, delay: MediaTime) {
        self.inner.subtitles.preferences[slot as usize].update(|p| p.delay = delay);
    }

    /// 该位置此刻的字幕时间，已扣除用户延迟。
    pub fn subtitle_time(&self, slot: SubtitleSlot) -> MediaTime {
        MediaTime::from(self.position()) - self.inner.subtitles.preferences[slot as usize].with(|p| p.delay)
    }

    /// 当前可见的结构化字幕，保留重叠、样式与位图。
    pub fn active_subtitles(&self, slot: SubtitleSlot) -> Vec<SubtitleCue> {
        let subs = &self.inner.subtitles;
        let Some(selection) = subs.selected.get()[slot as usize] else { return Vec::new() };
        let time = self.subtitle_time(slot);
        match selection {
            Selection::Embedded(i) => {
                subs.cues.get();
                let shared = self.inner.current.lock().unwrap_or_else(PoisonError::into_inner).clone();
                shared.map_or_else(Vec::new, |s| s.subtitles_at(i, time))
            }
            Selection::External(i) => subs.external.borrow().get(i).map_or_else(Vec::new, |d| d.index.at(time)),
        }
    }

    /// 主、副字幕的纯文字，重叠时按时间顺序分行。位图请用 [`Self::active_subtitles`]。
    pub fn subtitle(&self) -> Option<String> {
        let lines: Vec<_> = [SubtitleSlot::Primary, SubtitleSlot::Secondary]
            .into_iter()
            .flat_map(|slot| self.active_subtitles(slot))
            .filter_map(|cue| cue.plain_text())
            .filter(|s| !s.is_empty())
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}
