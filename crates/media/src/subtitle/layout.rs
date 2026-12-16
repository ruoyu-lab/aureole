//! 每个画面只缓存可见字幕。先避让再按图层顺序绘制。
mod paint;
mod position;
mod shape;
mod timeline;

use super::*;
use aureole_core::{Align, Canvas, CanvasTextStyle, Color, deg};
use position::{Flow, Position};
use shape::{Font, Plan};
use std::sync::Arc;

/// 当前可见的单轨内容。
pub struct SubtitleLayer<'a> {
    /// 可见条目。位图由图像元素单独显示。
    pub cues: &'a [SubtitleCue],
    /// 扣除该轨道延迟后的媒体时间。
    pub time: MediaTime,
    /// 轨道偏好。
    pub preferences: &'a SubtitlePreferences,
}

/// 可跨帧复用的画布文字排版器。每个画面各持有一个实例。
#[derive(Default)]
pub struct SubtitleLayout {
    entries: Vec<Entry>,
    order: Vec<usize>,
    viewport: [f32; 3],
}

struct Entry {
    text: Arc<SubtitleText>,
    plain: bool,
    placement: SubtitlePlacement,
    styles: Vec<SubtitleStyle>,
    fonts: Vec<Font>,
    plan: Plan,
    elapsed: MediaTime,
    position: Position,
}

impl Entry {
    fn new(cx: &Canvas, text: &Arc<SubtitleText>, prefs: &SubtitlePreferences, elapsed: MediaTime) -> Self {
        let plain = prefs.plain;
        let placement = if plain { SubtitlePlacement::default() } else { text.placement.clone() };
        let [w, h] = cx.size();
        let unit = placement.canvas.map_or(1.0, |c| h / c[1].max(1.0));
        let styles: Vec<_> = text.runs.iter().map(|r| timeline::style(r, elapsed, unit, prefs)).collect();
        let fonts: Vec<_> = styles.iter().map(|s| Font::new(s, h, prefs.font_scale)).collect();
        let [left, right, _] = placement.margins;
        let width = placement.region.as_ref().map_or(placement.width, |r| r.width);
        let available = if placement.vertical.is_some() {
            h * width
        } else {
            w * (width - (left + right) / placement.canvas.unwrap_or([1.0; 2])[0].max(1.0))
        };
        let plan = Plan::new(cx, &text.runs, &fonts, &placement, available.max(1.0), plain);
        Self { text: text.clone(), plain, placement, styles, fonts, plan, elapsed, position: Position::default() }
    }

    fn update(&mut self, cx: &Canvas, prefs: &SubtitlePreferences, elapsed: MediaTime) {
        let height = cx.size()[1];
        let unit = self.placement.canvas.map_or(1.0, |c| height / c[1].max(1.0));
        for (i, run) in self.text.runs.iter().enumerate() {
            let style = timeline::style(run, elapsed, unit, prefs);
            if self.fonts[i] != Font::new(&style, height, prefs.font_scale) {
                *self = Self::new(cx, &self.text, prefs, elapsed);
                return;
            }
            self.styles[i] = style;
        }
        self.elapsed = elapsed;
    }
}

impl SubtitleLayout {
    /// 将多轨文字画入整个画布，数组靠前的轨道优先占用自动位置。
    /// 需要提供文字测量的画布，如 `canvas` 或 `Drawing::record_in`。
    pub fn draw(&mut self, cx: &mut Canvas, layers: &[SubtitleLayer<'_>]) {
        let [w, h] = cx.size();
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let viewport = [w, h, cx.pixel()];
        if viewport != self.viewport {
            self.entries.clear();
            self.viewport = viewport;
        }
        let mut flow = Flow::default();
        self.order.clear();
        for layer in layers {
            let prefs = layer.preferences;
            for cue in layer.cues {
                let SubtitleContent::Text(text) = &cue.content else { continue };
                if text.runs.is_empty() {
                    continue;
                }
                let elapsed = layer.time - cue.start;
                let i = self.order.len();
                if i == self.entries.len() {
                    self.entries.push(Entry::new(cx, text, prefs, elapsed));
                } else {
                    let entry = &mut self.entries[i];
                    if !Arc::ptr_eq(text, &entry.text) || prefs.plain != entry.plain {
                        *entry = Entry::new(cx, text, prefs, elapsed);
                    } else {
                        entry.update(cx, prefs, elapsed);
                    }
                }
                self.order.push(i);
                self.entries[i].position = flow.place(&self.entries[i], [w, h], prefs.offset);
            }
        }
        self.entries.truncate(self.order.len());
        flow.scroll(&mut self.entries);
        self.order.sort_by_key(|&i| self.entries[i].text.layer);
        for &i in &self.order {
            let entry = &self.entries[i];
            paint::paint(cx, entry, &entry.position, entry.elapsed);
        }
    }
}
