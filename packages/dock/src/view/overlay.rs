//! 浮层：拖放预览框、插入竖线、跟手浮标（每个窗口画自己的那份），以及键盘打开的标签菜单。

use std::time::Duration;

use std::rc::Rc;

use aureole::prelude::*;
use aureole::{
    Overlay, Placement, Property, Tween, is_motion_reduced, memo, ms, signal,
};
use aureole_icons as icons;

use crate::controller::Dock;
use crate::interaction::Surface;
use crate::menus::build_tab_menu;
use crate::model::DockRect;
use crate::parts;
use super::RenderSlots;

// ── 拖放预览与键盘菜单浮层 ──────────────────────────────────────────────────

pub(super) fn build_drag_overlay(dock: Dock, slots: Rc<RenderSlots>, surface: Surface) -> Overlay {
    let d_view = dock;
    Overlay::new(move || {
        let motion = if is_motion_reduced() { Duration::ZERO } else { d_view.inner.options.get_untracked().drag.motion };

        let area = {
            let d = d_view.clone();
            let here = surface.clone();
            memo(move || d.inner.drag.with(|dr| dr.as_ref().and_then(|s| s.target.preview_rect(&here))))
        };
        let marker = {
            let d = d_view.clone();
            let here = surface.clone();
            memo(move || d.inner.drag.with(|dr| dr.as_ref().and_then(|s| s.target.marker_rect(&here))))
        };
        let ghost_pos = {
            let d = d_view.clone();
            let here = surface.clone();
            memo(move || d.inner.ghost_pos.with(|g| g.as_ref().filter(|(on, _)| *on == here).map(|(_, p)| *p)))
        };
        let pending_popout = {
            let d = d_view.clone();
            let here = surface.clone();
            memo(move || d.inner.drag.with(|dr| dr.as_ref().is_some_and(|s| s.pending_popout.is_some() && s.gesture == here)))
        };

        let ghost_style = slots.styles.ghost.clone();
        let popout_hint_style = slots.styles.ghost.clone();
        let drop_preview_style = slots.styles.drop_preview.clone();
        let drop_marker_style = slots.styles.drop_marker.clone();

        let ghost_content = {
            let d = d_view.clone();
            let custom = slots.render_ghost.clone();
            move || {
                if let Some(render) = &custom {
                    let panels = d.inner.drag.with_untracked(|dr| dr.as_ref().map_or_else(Vec::new, |s| s.dragged_panels.clone()));
                    render(&panels)
                } else {
                    let d_lbl = d.clone();
                    let label = memo(move || d_lbl.inner.drag.with(|dr| dr.as_ref().map_or_else(String::new, |s| s.ghost_label())));
                    row()
                        .style(&parts::GHOST.style())
                        .style(&ghost_style)
                        .child(text(move || label.get()).max_lines(1))
                }
            }
        };
        let popout_hint_content = {
            let d = d_view.clone();
            move || {
                let d_lbl = d.clone();
                let label = memo(move || {
                    let hint = d_lbl.inner.options.with(|o| o.texts.popout.clone());
                    let panels = d_lbl.inner.drag.with(|dr| dr.as_ref().map_or_else(String::new, |s| s.ghost_label()));
                    if panels.is_empty() { hint } else { format!("{hint} · {panels}") }
                });
                row()
                    .style(&parts::GHOST.style())
                    .style(&popout_hint_style)
                    .align(Align::Center)
                    .gap(6)
                    .child(icons::external_link().size(13, 13))
                    .child(text(move || label.get()).max_lines(1))
            }
        };

        let has_area = memo(move || area.get().is_some());
        let has_marker = memo(move || marker.get().is_some());
        let has_ghost = memo(move || ghost_pos.get().is_some());

        rect()
            .size(move || px(aureole::window_size()[0]), move || px(aureole::window_size()[1]))
            .child_when(move || has_area.get(), move || drop_shape("dock:drop-preview", &parts::DROP_PREVIEW, &drop_preview_style, area, motion, true))
            .child_when(move || has_marker.get(), move || drop_shape("dock:drop-marker", &parts::DROP_MARKER, &drop_marker_style, marker, motion.min(ms(100)), false))
            .child_when(
                move || has_ghost.get() && !pending_popout.get(),
                move || {
                    // 挂上平移过渡让跟手浮标独立成合成层；位置经 without_animation 写入，120Hz 移动只更新层轨道，零重画
                    let layer_curve = Tween::new(ms(1));
                    row()
                        .name("dock:ghost")
                        .position(px(0.0), px(0.0))
                        .translation(move || ghost_pos.get().map_or(-99_999.0, |p| p[0]), move || ghost_pos.get().map_or(-99_999.0, |p| p[1]))
                        .transition(Property::TranslationX, layer_curve)
                        .transition(Property::TranslationY, layer_curve)
                        .child(ghost_content())
                },
            )
            .child_when(
                move || has_ghost.get() && pending_popout.get(),
                move || {
                    let layer_curve = Tween::new(ms(1));
                    row()
                        .name("dock:popout-hint")
                        .position(px(0.0), px(0.0))
                        .translation(move || ghost_pos.get().map_or(-99_999.0, |p| p[0]), move || ghost_pos.get().map_or(-99_999.0, |p| p[1]))
                        .transition(Property::TranslationX, layer_curve)
                        .transition(Property::TranslationY, layer_curve)
                        .child(popout_hint_content())
                },
            )
    })
    .at(|| [0.0, 0.0])
    .placement(Placement::bottom().start())
    .margin(0)
    .passthrough(true)
}

/// 停靠预览框或插入竖线：出现时直接在落点上淡入（挂载时的初始值不做动画），换落点时平滑滑过去，消失时在原处淡出。
fn drop_shape(name: &'static str, part: &'static aureole::theme::Part, custom: &Style, at: Memo<Option<DockRect>>, motion: Duration, resize: bool) -> Element {
    let last = Rc::new(std::cell::Cell::new(at.get_untracked().unwrap_or_default()));
    let geom = move || match at.get() {
        Some(r) => {
            last.set(r);
            r
        }
        None => last.get(),
    };
    let (gx, gy, gw, gh) = (geom.clone(), geom.clone(), geom.clone(), geom);
    let shown = signal(false);
    let mut el = rect()
        .name(name)
        .style(&part.style())
        .style(custom)
        .position(px(0.0), px(0.0))
        .translation(move || gx().x, move || gy().y)
        .size(move || px(gw().width), move || px(gh().height))
        .opacity(move || if shown.get() { 1.0 } else { 0.0 })
        .exit(Property::Opacity, 0.0)
        .on_mount(move || shown.set(true));
    if !motion.is_zero() {
        let slide = Tween::new(motion).ease_out();
        el = el
            .transition(Property::TranslationX, slide)
            .transition(Property::TranslationY, slide)
            .transition(Property::Opacity, Tween::new((motion / 2).max(ms(60))).ease_out());
        if resize {
            el = el.transition(Property::Width, slide).transition(Property::Height, slide);
        }
    }
    el
}

pub(super) fn build_keyboard_tab_menu_overlay(dock: Dock, slots: Rc<RenderSlots>, surface: Surface) -> Overlay {
    let d_view = dock.clone();
    let d_at = dock.clone();
    let d_dismiss = dock.clone();
    let hook = slots.menu_hook.clone();
    let surf_view = surface.clone();
    let surf_at = surface;
    Overlay::new(move || {
        let Some((surf, pid, _)) = d_view.inner.tab_menu_open.get_untracked() else {
            return column();
        };
        if surf != surf_view {
            return column();
        }
        let built = build_tab_menu(&d_view, &pid, hook.as_ref());
        if built.is_empty() {
            d_view.inner.tab_menu_open.set(None);
            return column();
        }
        let d_close = d_view.clone();
        built.into_popup(move || d_close.inner.tab_menu_open.set(None))
    })
    .at(move || {
        d_at.inner
            .tab_menu_open
            .get()
            .filter(|(s, _, _)| *s == surf_at)
            .map_or([0.0, 0.0], |(_, _, pos)| pos)
    })
    .placement(Placement::bottom().start())
    .auto_focus(true)
    .on_dismiss(move |_| d_dismiss.inner.tab_menu_open.set(None))
}
