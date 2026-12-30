//! 直角坐标图各部分共用的句柄，以及数据画布、覆盖画布与图例。

use super::*;

/// 坐标轴、参考线等不变的选项。
pub(super) struct ChartSpec {
    pub(super) x_axis: AxisOptions,
    pub(super) y_left: AxisOptions,
    pub(super) y_right: Option<AxisOptions>,
    pub(super) mark_lines: Vec<MarkLine>,
    pub(super) mark_areas: Vec<MarkArea>,
    pub(super) series_colors: Option<Vec<Color>>,
    pub(super) horizontal: bool,
    pub(super) interactive: bool,
    pub(super) crosshair: bool,
    pub(super) zoomable: bool,
    pub(super) brush_zoom: bool,
}

/// 一张直角坐标图里各部分共用的句柄。
#[derive(Clone)]
pub(super) struct ChartScene {
    pub(super) state: ChartState,
    pub(super) source: SeriesSource,
    pub(super) spec: Rc<ChartSpec>,
    pub(super) data_loop: AnimLoop,
    pub(super) data_anim: Rc<RefCell<CartesianDataAnim>>,
    pub(super) overlay_loop: AnimLoop,
    pub(super) overlay_anim: Rc<RefCell<OverlayAnimState>>,
    /// 最近一次绘制的结果，给覆盖层、命中与导出用。
    pub(super) snapshot: Rc<RefCell<Option<SolvedSnapshot>>>,
    pub(super) plot_bounds: Signal<Rect>,
    /// 正在平移或框选。
    pub(super) dragging: Signal<bool>,
}

impl ChartScene {
    pub(super) fn new(state: ChartState, source: SeriesSource, spec: ChartSpec, animated: bool) -> Self {
        let scene = Self {
            state,
            source,
            spec: Rc::new(spec),
            data_loop: AnimLoop::new(animated),
            data_anim: Rc::default(),
            overlay_loop: AnimLoop::new(animated),
            overlay_anim: Rc::default(),
            snapshot: Rc::default(),
            plot_bounds: signal(Rect::default()),
            dragging: signal(false),
        };
        scene.watch_data();
        scene.watch_hover();
        scene
    }

    fn palette(&self) -> ChartPalette {
        ChartPalette::themed(self.spec.series_colors.as_ref())
    }

    /// 底层静态 / 数据画布（严格不订阅 hover 与 cursor_x，指针移动时 0 重绘）。
    pub(super) fn data_canvas(&self, overlay_draw: Option<OverlayDrawFn>, on_paint: Option<Rc<dyn Fn()>>) -> Element {
        let scene = self.clone();
        canvas(move |cx| {
            scene.data_loop.subscribe();
            if let Some(cb) = &on_paint {
                cb();
            }
            scene.paint_data(cx, overlay_draw.as_ref());
        })
        .name("charts:data-canvas")
        .position(px(0.0), px(0.0))
        .full_size(true)
    }

    fn paint_data(&self, cx: &mut Canvas, overlay_draw: Option<&OverlayDrawFn>) {
        let size = cx.size();
        if size[0] < 20.0 || size[1] < 20.0 {
            return;
        }
        let state = self.state;
        let ChartSpec { x_axis, y_left, y_right, mark_lines, mark_areas, horizontal, .. } = &*self.spec;
        let series = (self.source)();
        let visible = state.visibility_vec(series.len());
        let emphasized = state.emphasized_series();
        let zoom = state.zoom();
        let pal = self.palette();
        let tick_style = CanvasTextStyle::new(pal.tick_font_size).color(pal.label).tabular_numbers(true);
        let layout = solve_cartesian(
            size,
            &series,
            &visible,
            x_axis,
            y_left,
            y_right.as_ref(),
            *horizontal,
            zoom,
            pal.tick_font_size,
            |s| cx.text_metrics(s, &tick_style).map_or_else(|| (s.chars().count() as f32) * pal.tick_font_size * 0.6, |m| m.width),
        );

        // 先画网格、警戒区与参考线背景
        paint_axes_and_grid(cx, &layout, x_axis, y_left, y_right.as_ref(), &pal);
        paint_mark_areas(cx, &layout, mark_areas, &pal);

        // 绘图区内裁剪绘制各系列主图形
        let anim_st = self.data_anim.borrow();
        cx.save();
        cx.clip_rect(layout.plot.x - 1.0, layout.plot.y - 1.0, layout.plot.width + 2.0, layout.plot.height + 2.0);
        paint_bar_series(cx, &layout, &series, &visible, emphasized, &anim_st, &pal);
        paint_candlestick_series(cx, &layout, &series, &visible, emphasized, &anim_st, &pal);
        paint_boxplot_series(cx, &layout, &series, &visible, emphasized, &anim_st, &pal);
        paint_line_and_area_series(cx, &layout, &series, &visible, emphasized, &anim_st, &pal);
        paint_scatter_series(cx, &layout, &series, &visible, emphasized, &anim_st, &pal);
        paint_mark_lines(cx, &layout, mark_lines, &pal);
        if let Some(custom) = overlay_draw {
            custom(cx, &layout);
        }
        cx.restore();
        drop(anim_st);

        *self.snapshot.borrow_mut() = Some(SolvedSnapshot { layout, series, visible, palette: pal });
    }

    /// 顶层轻量交互覆盖画布（框选区、十字准星与高亮节点，与底层画布彻底隔离）。
    pub(super) fn overlay_canvas(&self) -> Element {
        let scene = self.clone();
        canvas(move |cx| scene.paint_overlay(cx))
            .name("charts:overlay-canvas")
            .position(px(0.0), px(0.0))
            .full_size(true)
            .stack_order(10)
    }

    fn paint_overlay(&self, cx: &mut Canvas) {
        self.overlay_loop.subscribe();
        let brush = self.state.brush_pixels();
        let size = cx.size();
        if size[0] < 20.0 || size[1] < 20.0 || !self.spec.interactive {
            return;
        }
        let snap_guard = self.snapshot.borrow();
        let Some(snap) = snap_guard.as_ref() else {
            return;
        };
        if let Some(brush) = brush {
            paint_brush(cx, snap, brush);
            return;
        }
        let ov = self.overlay_anim.borrow();
        if ov.cur_alpha <= 0.01 {
            return;
        }
        let Some(hit) = &ov.last_hit else {
            return;
        };
        paint_crosshair_and_highlights(
            cx,
            &snap.layout,
            hit,
            ov.cur_anchor,
            &ov.cur_points,
            ov.cur_alpha,
            &snap.palette,
            self.spec.crosshair,
        );
    }

    /// 登记矢量 SVG 导出（外部按钮通过 `state.export_svg()` 一键导出当前图表）。
    pub(super) fn register_exporter(&self) {
        let snapshot = Rc::clone(&self.snapshot);
        let spec = Rc::clone(&self.spec);
        self.state.set_exporter(Rc::new(move || {
            let guard = snapshot.borrow();
            match guard.as_ref() {
                Some(snap) => export_cartesian_svg(
                    &snap.layout,
                    &snap.series,
                    &snap.visible,
                    &spec.x_axis,
                    &spec.y_left,
                    spec.y_right.as_ref(),
                    &spec.mark_lines,
                    &spec.mark_areas,
                    &snap.palette,
                ),
                None => String::new(),
            }
        }));
    }

    pub(super) fn legend(&self, style: Style, item_style: Style) -> Element {
        let state = self.state;
        let scene = self.clone();
        let entries = move || {
            let series = (scene.source)();
            let pal = scene.palette();
            series
                .iter()
                .enumerate()
                .map(|(i, s)| LegendEntry {
                    index: i,
                    name: s.name.clone(),
                    color: s.color.unwrap_or_else(|| pal.color_at(i)),
                    visible: state.is_series_visible(i),
                })
                .collect()
        };
        build_legend(entries, style, item_style, move |idx| state.toggle_series(idx), move |idx| state.set_emphasized_series(idx))
    }
}

/// 框选拖拽的高亮区（绘制在顶层画布，底层数据 0 重绘）。
fn paint_brush(cx: &mut Canvas, snap: &SolvedSnapshot, [bx0, bx1]: [f32; 2]) {
    let plot = snap.layout.plot;
    let left = bx0.min(bx1).clamp(plot.x, plot.right());
    let right = bx0.max(bx1).clamp(plot.x, plot.right());
    let bw = right - left;
    if bw > 1.0 {
        let accent = snap.palette.color_at(0);
        cx.fill_rect(left, plot.y, bw, plot.height, accent.with_alpha(0.14));
        let edge = Stroke::new(cx.pixel().max(1.0));
        cx.line([left, plot.y], [left, plot.bottom()], edge, accent.with_alpha(0.65));
        cx.line([right, plot.y], [right, plot.bottom()], edge, accent.with_alpha(0.65));
    }
}
