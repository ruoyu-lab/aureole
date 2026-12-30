//! 直角坐标图的互动舞台：指针命中、滚轮缩放、拖拽平移与框选、双击复位、键盘无障碍导航。

use super::*;

impl ChartScene {
    /// 互动舞台（画布与浮层由调用方依次放进去）。
    pub(super) fn stage(&self, label: String, on_brush: Option<BrushFn>) -> Element {
        let Self { state, plot_bounds, dragging, .. } = *self;
        let ChartSpec { interactive, zoomable, brush_zoom, .. } = *self.spec;
        let value_text = move || match state.hover() {
            Some(h) => {
                let summary: Vec<String> = h.items.iter().map(|it| format!("{} {}", it.name, it.formatted_value)).collect();
                format!("{}：{}", h.title, summary.join("，"))
            }
            None => "使用左右方向键查看数据点".to_owned(),
        };
        let (mounted, moved, wheeled, keyed) = (self.clone(), self.clone(), self.clone(), self.clone());
        let drag = DragGesture::new(self, on_brush);
        frame::stage("charts:stage", [80.0, 120.0], plot_bounds, interactive, label)
            .on_mount(move || mounted.mount())
            .accessibility_value_text(value_text)
            .cursor(move || {
                if dragging.get() {
                    if brush_zoom { Cursor::Crosshair } else { Cursor::Grabbing }
                } else if zoomable && !brush_zoom && state.is_zoomed() {
                    Cursor::Grab
                } else if interactive {
                    Cursor::Crosshair
                } else {
                    Cursor::Default
                }
            })
            .on_pointer_move(move |e: &PointerEvent| moved.pointer_moved(e))
            .on_pointer_leave(move |_: &PointerEvent| {
                if !dragging.get_untracked() {
                    state.clear_hover();
                }
            })
            .on_wheel(move |e: &WheelEvent| wheeled.wheeled(e))
            .on_drag(move |e: &DragEvent| drag.handle(e))
            .on_double_click(move || {
                if zoomable {
                    state.reset_zoom();
                }
            })
            .on_key_down(move |e: &KeyEvent| keyed.key_down(e))
    }

    fn pointer_moved(&self, e: &PointerEvent) {
        if !self.spec.interactive || self.dragging.get_untracked() {
            return;
        }
        let state = self.state;
        let guard = self.snapshot.borrow();
        let Some(snap) = guard.as_ref() else {
            return;
        };
        if !snap.layout.plot.contains(e.position) {
            state.clear_hover();
            return;
        }
        let hit = compute_hover_at_pointer(snap, &self.spec.x_axis, e.position);
        state.set_hover(hit);
    }

    fn wheeled(&self, e: &WheelEvent) {
        if !self.spec.zoomable {
            return;
        }
        let state = self.state;
        let dy = match e.delta {
            WheelDelta::Pixels([_, y]) => y,
            WheelDelta::Lines([_, y]) => y * 24.0,
        };
        if dy.abs() < 0.01 {
            return;
        }
        let guard = self.snapshot.borrow();
        let Some(snap) = guard.as_ref() else {
            return;
        };
        if !snap.layout.plot.contains(e.position) {
            return;
        }
        let ratio = ((e.position[0] - snap.layout.plot.x) / snap.layout.plot.width.max(1.0)).clamp(0.0, 1.0);
        // 向上滚（dy < 0）放大，向下滚（dy > 0）缩小
        let factor = (1.0 + f64::from(dy.clamp(-120.0, 120.0)) * 0.0025).clamp(0.75, 1.35);
        state.zoom_around(f64::from(ratio), factor);
        e.stop_propagation();
        e.prevent_builtin(Builtin::SCROLL);
    }

    fn key_down(&self, e: &KeyEvent) {
        if !self.spec.interactive {
            return;
        }
        let state = self.state;
        let zoomable = self.spec.zoomable;
        let guard = self.snapshot.borrow();
        let Some(snap) = guard.as_ref() else {
            return;
        };
        let max_len = snap.series.iter().map(Series::item_count).max().unwrap_or(0);
        if max_len == 0 {
            return;
        }
        let go_to = |index: usize| {
            state.set_keyboard_index(Some(index));
            if let Some(x) = first_x_at_index(&snap.series, &snap.visible, index) {
                state.set_hover(compute_hover_at_x(snap, &self.spec.x_axis, x));
            }
        };
        match &e.key {
            Key::Named(NamedKey::ArrowRight) => go_to(state.keyboard_index().map_or(0, |i| (i + 1).min(max_len - 1))),
            Key::Named(NamedKey::ArrowLeft) => go_to(state.keyboard_index().map_or(max_len - 1, |i| i.saturating_sub(1))),
            Key::Named(NamedKey::Home) => go_to(0),
            Key::Named(NamedKey::End) => go_to(max_len - 1),
            Key::Named(NamedKey::Escape) => {
                state.set_keyboard_index(None);
                state.clear_hover();
            }
            Key::Character(ch) if zoomable && (ch == "+" || ch == "=") => state.zoom_around(0.5, 0.78),
            Key::Character(ch) if zoomable && ch == "-" => state.zoom_around(0.5, 1.28),
            Key::Character(ch) if zoomable && ch == "0" => state.reset_zoom(),
            _ => return,
        }
        e.stop_propagation();
    }
}

/// 在绘图区里拖拽：框选一段，或者（放大之后）平移。
struct DragGesture {
    scene: ChartScene,
    on_brush: Option<BrushFn>,
    /// 用框选而不是平移。
    use_brush: bool,
    /// 平移开始时的可见范围。
    pan_origin: Signal<[f64; 2]>,
    /// 框选起点的横坐标。
    brush_origin: Signal<f32>,
}

impl DragGesture {
    fn new(scene: &ChartScene, on_brush: Option<BrushFn>) -> Self {
        let use_brush = (scene.spec.brush_zoom || on_brush.is_some()) && !scene.spec.horizontal;
        Self { scene: scene.clone(), on_brush, use_brush, pan_origin: signal([0.0_f64, 1.0_f64]), brush_origin: signal(0.0_f32) }
    }

    fn handle(&self, e: &DragEvent) {
        let ChartSpec { zoomable, brush_zoom, .. } = *self.scene.spec;
        if (!zoomable && !brush_zoom && self.on_brush.is_none()) || e.button != MouseButton::Left {
            return;
        }
        let use_brush = self.use_brush;
        let ChartScene { state, dragging, .. } = self.scene;
        match e.phase {
            GesturePhase::Start => self.start(e),
            GesturePhase::Move => {
                if dragging.get_untracked() {
                    self.drag_to(e);
                }
            }
            GesturePhase::End => {
                if use_brush && dragging.get_untracked() {
                    self.finish_brush();
                    state.set_brush_pixels(None);
                }
                dragging.set(false);
            }
            GesturePhase::Cancel => {
                state.set_brush_pixels(None);
                dragging.set(false);
            }
        }
    }

    fn start(&self, e: &DragEvent) {
        let Self { use_brush, pan_origin, brush_origin, .. } = *self;
        let ChartScene { state, dragging, .. } = self.scene;
        if use_brush {
            let in_plot = self.scene.snapshot.borrow().as_ref().is_some_and(|s| s.layout.plot.contains(e.position));
            if in_plot {
                brush_origin.set(e.position[0]);
                state.set_brush_pixels(Some([e.position[0], e.position[0]]));
                dragging.set(true);
                state.clear_hover();
                e.claim_gesture();
            }
        } else if state.is_zoomed() {
            pan_origin.set(state.zoom_untracked());
            dragging.set(true);
            state.clear_hover();
            e.claim_gesture();
        }
    }

    fn drag_to(&self, e: &DragEvent) {
        let Self { use_brush, pan_origin, brush_origin, .. } = *self;
        let state = self.scene.state;
        if use_brush {
            let x0 = brush_origin.get_untracked();
            state.set_brush_pixels(Some([x0, e.position[0]]));
        } else {
            let plot_w = self.scene.snapshot.borrow().as_ref().map_or(200.0, |s| s.layout.plot.width.max(1.0));
            let [lo0, hi0] = pan_origin.get_untracked();
            let span = hi0 - lo0;
            let delta = -f64::from(e.translation[0] / plot_w) * span;
            let next_lo = (lo0 + delta).clamp(0.0, (1.0 - span).max(0.0));
            state.set_zoom(next_lo, next_lo + span);
        }
    }

    /// 框选结束：够宽才算数，先通知回调，再（开了框选放大时）放大到选中的范围。
    fn finish_brush(&self) {
        let state = self.scene.state;
        let Some([bx0, bx1]) = untracked(|| state.brush_pixels()) else {
            return;
        };
        let guard = self.scene.snapshot.borrow();
        let Some(snap) = guard.as_ref() else {
            return;
        };
        let plot = snap.layout.plot;
        let left = bx0.min(bx1).clamp(plot.x, plot.right());
        let right = bx0.max(bx1).clamp(plot.x, plot.right());
        if right - left < 10.0 {
            return;
        }
        if let Some(cb) = &self.on_brush {
            let dx0 = snap.layout.invert_primary([left, plot.y]);
            let dx1 = snap.layout.invert_primary([right, plot.y]);
            cb((dx0.min(dx1), dx0.max(dx1)));
        }
        if self.scene.spec.brush_zoom {
            let r0 = f64::from((left - plot.x) / plot.width.max(1.0));
            let r1 = f64::from((right - plot.x) / plot.width.max(1.0));
            let [zlo, zhi] = state.zoom_untracked();
            let zspan = zhi - zlo;
            state.set_zoom(zlo + zspan * r0, zlo + zspan * r1);
        }
    }
}
