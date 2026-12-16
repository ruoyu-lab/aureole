//! 只有换字幕才重建图像元素。静态文字画布不订阅播放时钟，控件避让只移动合成层。
use aureole_core::{Element, HitTest, ImageSource, Property, Rect, Signal, Tween, canvas, image, ms, pct, rect, safe_area};
use std::cell::RefCell;
use std::rc::Rc;

use crate::{MediaTime, Player, SubtitleContent, SubtitleCue, SubtitleLayer, SubtitleLayout, SubtitlePreferences, SubtitleSlot};

const SLOTS: [SubtitleSlot; 2] = [SubtitleSlot::Primary, SubtitleSlot::Secondary];

pub(crate) fn layer(
    player: &Player,
    size: impl Fn() -> [f32; 2] + 'static,
    bounds: Signal<Rect>,
    lifted: Rc<dyn Fn() -> bool>,
    full: bool,
) -> Element {
    let size = Rc::new(size);
    let inset = move |axis: usize| {
        let size = size.clone();
        move || {
            let b = bounds.get();
            ([b.width, b.height][axis] - size()[axis]) * 0.5
        }
    };
    let (source, player) = (player.clone(), player.clone());
    rect()
        .inset_left(inset(0))
        .inset_right(inset(0))
        .inset_top(inset(1))
        .inset_bottom(inset(1))
        .clip(true)
        .hit_test(HitTest::None)
        .child_keyed(
            move || SLOTS.map(|slot| (source.active_subtitles(slot), source.subtitle_preferences(slot).plain)),
            move |tracks| {
                if tracks.iter().all(|(cues, _)| cues.is_empty()) {
                    return rect();
                }
                let mut root = rect().inset(0).name("video-subtitle");
                let mut fixed = [Vec::new(), Vec::new()];
                let mut auto = [Vec::new(), Vec::new()];
                for (i, (cues, plain)) in tracks.iter().enumerate() {
                    for cue in cues {
                        match &cue.content {
                            SubtitleContent::Text(t) => {
                                let p = &t.placement;
                                let floating = p.position == [None; 2]
                                    && p.line.is_none()
                                    && p.region.is_none()
                                    && p.vertical.is_none()
                                    && p.anchor[1] == 1.0;
                                if *plain || floating {
                                    auto[i].push(cue.clone());
                                } else {
                                    fixed[i].push(cue.clone());
                                }
                            }
                            SubtitleContent::Bitmap(images) => {
                                for b in images.iter() {
                                    let [w, h] = b.canvas;
                                    if w == 0 || h == 0 {
                                        continue;
                                    }
                                    let Some(rgba) = b.rgba() else { continue };
                                    let (px, py) = (player.clone(), player.clone());
                                    let x = |n| pct(100.0 * n as f32 / w as f32);
                                    let y = |n| pct(100.0 * n as f32 / h as f32);
                                    root = root.child(
                                        image(ImageSource::rgba(b.size[0], b.size[1], rgba))
                                            .inset_left(x(b.origin[0]))
                                            .inset_top(y(b.origin[1]))
                                            .width(x(b.size[0]))
                                            .height(y(b.size[1]))
                                            .translation_x(move || px.subtitle_preferences(SLOTS[i]).offset[0])
                                            .translation_y(move || py.subtitle_preferences(SLOTS[i]).offset[1]),
                                    );
                                }
                            }
                        }
                    }
                }
                if fixed.iter().any(|v| !v.is_empty()) {
                    root = root.child(overlay(player.clone(), fixed).inset(0));
                }
                if auto.iter().any(|v| !v.is_empty()) {
                    let (left, right, bottom, lifted) = (inset(0), inset(0), inset(1), lifted.clone());
                    let safe = move |d: f32, s: f32| (s - d).max(0.0);
                    root = root.child(
                        overlay(player.clone(), auto)
                            .inset_left(move || safe(left(), if full { safe_area().left } else { 0.0 }))
                            .inset_right(move || safe(right(), if full { safe_area().right } else { 0.0 }))
                            .inset_top(0)
                            .inset_bottom(move || safe(bottom(), if full { safe_area().bottom } else { 0.0 }))
                            .translation_y(move || if lifted() { -48.0 } else { 0.0 })
                            .transition(Property::TranslationY, Tween::new(ms(160)).ease_out()),
                    );
                }
                root
            },
        )
}

fn overlay(player: Player, cues: [Vec<SubtitleCue>; 2]) -> Element {
    let layout = RefCell::new(SubtitleLayout::default());
    let animated = cues.each_ref().map(|list| {
        list.iter().any(|c| {
            matches!(&c.content,
        SubtitleContent::Text(t) if t.motion.is_some() || !t.opacity.is_empty() ||
        t.runs.iter().any(|r| r.karaoke.is_some() || !r.transforms.is_empty()))
        })
    });
    canvas(move |cx| {
        let preferences: [SubtitlePreferences; 2] = SLOTS.map(|slot| player.subtitle_preferences(slot));
        let layers = SLOTS.map(|slot| {
            let i = slot as usize;
            let time = if animated[i] && !preferences[i].plain { player.subtitle_time(slot) } else { MediaTime::ZERO };
            SubtitleLayer { cues: &cues[i], time, preferences: &preferences[i] }
        });
        layout.borrow_mut().draw(cx, &layers);
    })
}
