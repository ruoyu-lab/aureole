//! 原生悬停数据浮卡（Tooltip）构建器：智能左右/上下避障定位、120Hz 合成层平滑跟随、原地淡出退场与主题外观融合。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::{Property, Spring, Tween, effect, ms, signal, untracked, without_animation};

use crate::anim::motion_enabled;
use crate::parts;
use crate::state::ChartHover;

/// 自定义 Tooltip 浮卡内容渲染函数。
pub type TooltipViewFn = Rc<dyn Fn(&ChartHover) -> Element>;

/// 在画布覆盖层内构建智能避障的原生数据浮卡（不参与流式布局，零布局抖动）。
/// 开启动画时通过合成层弹簧（[`Property::TranslationX`] / [`Property::TranslationY`]）丝滑跟随光标，
/// 首次弹出就地显现、移出画布原地淡出退场，绝不发生瞬移或从角落飞入。
pub(crate) fn build_tooltip_layer(
    hover: impl Fn() -> Option<ChartHover> + Clone + 'static,
    canvas_size: impl Fn() -> [f32; 2] + Clone + 'static,
    tooltip_style: Style,
    custom_view: Option<TooltipViewFn>,
    animated: bool,
) -> Element {
    let use_anim = motion_enabled(animated);
    let shown = signal(false);
    let pos_x = signal(0.0_f32);
    let pos_y = signal(0.0_f32);
    let last_hit = signal(None::<ChartHover>);
    let content_ver = signal(0u64);

    effect(move || match hover() {
        Some(hit) => {
            let [w, ch] = canvas_size();
            let [tx, ty] = compute_tooltip_pos(&hit, w, ch);
            let was_shown = shown.get_untracked();
            if !was_shown || !use_anim {
                without_animation(|| {
                    pos_x.set_if_changed(tx);
                    pos_y.set_if_changed(ty);
                });
            } else {
                pos_x.set_if_changed(tx);
                pos_y.set_if_changed(ty);
            }
            // 仅当标题或条目读数变化时重建卡片内容，避免在同一扇区内微移鼠标时反复重建元素子树
            let content_changed = untracked(|| {
                last_hit.with(|prev| match prev {
                    Some(p) => p.title != hit.title || p.items != hit.items,
                    None => true,
                })
            });
            last_hit.set(Some(hit));
            if content_changed {
                content_ver.update(|v| *v = v.wrapping_add(1));
            }
            shown.set_if_changed(true);
        }
        None => {
            // 保持坐标与末帧内容不变，确保浮卡严格在弹出处原地退场
            shown.set_if_changed(false);
        }
    });

    let mut wrapper = rect()
        .name("charts:tooltip-layer")
        .position(px(0.0), px(0.0))
        .translation_x(move || pos_x.get())
        .translation_y(move || pos_y.get())
        .hit_test(HitTest::None)
        .stack_order(20);

    if use_anim {
        wrapper = wrapper
            .transition(Property::TranslationX, Spring::new(ms(160), 1.0))
            .transition(Property::TranslationY, Spring::new(ms(160), 1.0));
    }

    wrapper.child_when(move || shown.get(), move || {
        let custom_view = custom_view.clone();
        let tooltip_style = tooltip_style.clone();
        let content = rect().child_keyed(move || content_ver.get(), move |_| {
            let Some(hit) = last_hit.get_untracked() else {
                return rect().size(0, 0);
            };
            if let Some(custom) = &custom_view {
                return custom(&hit);
            }
            default_tooltip_card(&hit, &tooltip_style)
        });

        if use_anim {
            let entered = signal(false);
            content
                .opacity(move || if entered.get() { 1.0 } else { 0.0 })
                .scale(move || if entered.get() { 1.0 } else { 0.96 })
                .transition(Property::Opacity, Tween::new(ms(110)).ease_out())
                .transition(Property::Scale, Tween::new(ms(120)).ease_out())
                .exit_with(Property::Opacity, 0.0, Tween::new(ms(100)).ease_out())
                .exit_with(Property::Scale, 0.96, Tween::new(ms(100)).ease_out())
                .on_mount(move || entered.set_if_changed(true))
        } else {
            content
        }
    })
}

/// 根据锚点位置与画布尺寸智能左右/上下避障，计算浮卡目标左上角坐标。
fn compute_tooltip_pos(h: &ChartHover, w: f32, ch: f32) -> [f32; 2] {
    let est_w = estimate_tooltip_width(h);
    let est_h = (28.0 + (h.items.len() as f32) * 20.0).clamp(44.0, 260.0);
    let gap = 14.0;
    let x = if h.anchor[0] + gap + est_w <= w - 8.0 {
        h.anchor[0] + gap
    } else if h.anchor[0] - gap - est_w >= 8.0 {
        h.anchor[0] - gap - est_w
    } else {
        (w - est_w - 8.0).max(8.0)
    };
    let y = (h.anchor[1] - est_h * 0.5).clamp(8.0, (ch - est_h - 8.0).max(8.0));
    [x, y]
}

/// 渲染默认原生数据浮卡（头部标题 + 彩色圆点/系列名 + 右对齐数值）。
pub fn default_tooltip_card(hit: &ChartHover, extra_style: &Style) -> Element {
    let mut card = column()
        .name("charts:tooltip")
        .style(&parts::TOOLTIP.style())
        .style(extra_style)
        .min_width(124);

    if !hit.title.is_empty() {
        card = card.child(text(hit.title.clone()).style(&parts::TOOLTIP_TITLE.style()).max_lines(1));
    }

    for item in &hit.items {
        let label = match &item.point_label {
            Some(lbl) if !lbl.is_empty() => format!("{} ({lbl})", item.name),
            _ => item.name.clone(),
        };
        let row_el = row()
            .align(Align::Center)
            .justify(Justify::SpaceBetween)
            .gap(14)
            .child(
                row()
                    .align(Align::Center)
                    .gap(6)
                    .child(rect().size(8, 8).radius(4).background(item.color).shrink(0))
                    .child(text(label).style(&parts::TOOLTIP_LABEL.style()).max_lines(1)),
            )
            .child(text(item.formatted_value.clone()).style(&parts::TOOLTIP_VALUE.style()).max_lines(1));
        card = card.child(row_el);
    }
    card
}

fn estimate_tooltip_width(hit: &ChartHover) -> f32 {
    let title_chars = hit.title.chars().count();
    let max_row_chars = hit
        .items
        .iter()
        .map(|it| it.name.chars().count() + it.formatted_value.chars().count() + 4)
        .max()
        .unwrap_or(10);
    let chars = title_chars.max(max_row_chars);
    ((chars as f32) * 7.8 + 46.0).clamp(132.0, 260.0)
}
