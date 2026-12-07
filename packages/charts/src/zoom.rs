//! 底部缩略范围滑块（DataZoom）：内置全景微缩趋势预览，支持左/右手柄缩放、拖拽选区平移与双击复位。

use aureole::prelude::*;
use aureole::{Cursor, DragEvent, GesturePhase, Gradient, MouseButton, Rect, Stroke, canvas, deg, signal};

use crate::data::Series;
use crate::parts::{self, ChartPalette};
use crate::state::ChartState;

/// 构造交互式底部缩略范围滑块（直接驱动 [`ChartState`] 的缩放区间，并与 [`ChartSync`](crate::ChartSync) 联动）。
pub(crate) fn build_zoom_slider(
    state: ChartState,
    series_fn: impl Fn() -> Vec<Series> + Clone + 'static,
    palette_override: Option<Vec<Color>>,
    track_style: Style,
) -> Element {
    let bounds = signal(Rect::default());
    let drag_origin = signal([0.0_f64, 1.0_f64]);

    let pal_preview = palette_override.clone();
    let series_preview = series_fn.clone();
    let preview_canvas = canvas(move |cx| {
        let [w, h] = cx.size();
        if w < 16.0 || h < 8.0 {
            return;
        }
        let series = series_preview();
        let vis = state.visibility_vec(series.len());
        let mut pal = ChartPalette::from_theme();
        if let Some(custom) = &pal_preview {
            pal = pal.with_series(custom.clone());
        }
        // 取第一条有数据的可见系列画微缩轮廓（兼容折线 / 面积 / 柱状 / K 线收盘价 / 箱线中位数）
        let Some((si, s)) = series
            .iter()
            .enumerate()
            .find(|(i, s)| vis.get(*i).copied().unwrap_or(true) && s.has_valid_data())
        else {
            return;
        };

        let valid: Vec<[f64; 2]> = match s.kind {
            crate::data::SeriesKind::Candlestick => s.ohlc.iter().filter(|c| c.is_valid()).map(|c| [c.x, c.close]).collect(),
            crate::data::SeriesKind::BoxPlot => s.boxplots.iter().filter(|b| b.is_valid()).map(|b| [b.x, b.median]).collect(),
            _ => s.points.iter().filter(|p| p.is_valid()).map(|p| [p.x, p.y]).collect(),
        };
        if valid.len() < 2 {
            return;
        }
        let (mut xmin, mut xmax) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut ymin, mut ymax) = (f64::INFINITY, f64::NEG_INFINITY);
        for &[x, y] in &valid {
            xmin = xmin.min(x);
            xmax = xmax.max(x);
            ymin = ymin.min(y);
            ymax = ymax.max(y);
        }
        let xspan = (xmax - xmin).max(1e-9);
        let yspan = (ymax - ymin).max(1e-9);
        // 抽稀到最多 120 个微缩点，保持极低开销
        let step = (valid.len() / 120).max(1);
        let pts: Vec<[f32; 2]> = valid
            .iter()
            .step_by(step)
            .map(|&[x, y]| {
                let px = ((x - xmin) / xspan) as f32 * w;
                let py = (h - 4.0) - ((y - ymin) / yspan) as f32 * (h - 8.0);
                [px, py]
            })
            .collect();
        if pts.len() < 2 {
            return;
        }
        let col = s.color.unwrap_or_else(|| pal.color_at(si));
        let mut area = aureole::VectorPath::builder().move_to(pts[0][0], h);
        for p in &pts {
            area = area.line_to(p[0], p[1]);
        }
        area = area.line_to(pts[pts.len() - 1][0], h).close();
        let fill = Gradient::linear(deg(180), [(0.0, col.with_alpha(0.22)), (1.0, col.with_alpha(0.03))]);
        cx.fill_path(&area.build(), fill);
        cx.polyline(&pts, Stroke::new(1.25).round(), col.with_alpha(0.65));
    })
    .position(px(0.0), px(0.0))
    .full_size(true);

    // 选区窗口（可拖拽平移）
    let selection = rect()
        .name("charts:zoom-selection")
        .style(&parts::ZOOM_SELECTION.style())
        .position(
            move || {
                let w = bounds.get().width.max(1.0);
                px(state.zoom()[0] as f32 * w)
            },
            px(0.0),
        )
        .size(
            move || {
                let w = bounds.get().width.max(1.0);
                let [lo, hi] = state.zoom();
                px(((hi - lo) as f32 * w).max(10.0))
            },
            pct(100),
        )
        .cursor(Cursor::Grab)
        .on_drag(move |e: &DragEvent| {
            if e.button != MouseButton::Left {
                return;
            }
            match e.phase {
                GesturePhase::Start => {
                    drag_origin.set(state.zoom_untracked());
                    e.claim_gesture();
                }
                GesturePhase::Move => {
                    let w = bounds.get_untracked().width.max(1.0);
                    let [lo0, hi0] = drag_origin.get_untracked();
                    let span = hi0 - lo0;
                    let delta = f64::from(e.translation[0] / w);
                    let next_lo = (lo0 + delta).clamp(0.0, (1.0 - span).max(0.0));
                    state.set_zoom(next_lo, next_lo + span);
                }
                GesturePhase::End | GesturePhase::Cancel => {}
            }
        });

    let left_handle = rect()
        .name("charts:zoom-handle-left")
        .style(&parts::ZOOM_HANDLE.style())
        .position(
            move || {
                let w = bounds.get().width.max(1.0);
                px((state.zoom()[0] as f32 * w - 4.0).clamp(0.0, (w - 8.0).max(0.0)))
            },
            px(2.0),
        )
        .height(move || px((bounds.get().height - 4.0).max(12.0)))
        .cursor(Cursor::ColumnResize)
        .stack_order(5)
        .on_drag(move |e: &DragEvent| {
            if e.button != MouseButton::Left {
                return;
            }
            match e.phase {
                GesturePhase::Start => {
                    drag_origin.set(state.zoom_untracked());
                    e.claim_gesture();
                }
                GesturePhase::Move => {
                    let w = bounds.get_untracked().width.max(1.0);
                    let [lo0, hi0] = drag_origin.get_untracked();
                    let next_lo = (lo0 + f64::from(e.translation[0] / w)).clamp(0.0, hi0 - 0.02);
                    state.set_zoom(next_lo, hi0);
                }
                GesturePhase::End | GesturePhase::Cancel => {}
            }
        });

    let right_handle = rect()
        .name("charts:zoom-handle-right")
        .style(&parts::ZOOM_HANDLE.style())
        .position(
            move || {
                let w = bounds.get().width.max(1.0);
                px((state.zoom()[1] as f32 * w - 4.0).clamp(0.0, (w - 8.0).max(0.0)))
            },
            px(2.0),
        )
        .height(move || px((bounds.get().height - 4.0).max(12.0)))
        .cursor(Cursor::ColumnResize)
        .stack_order(5)
        .on_drag(move |e: &DragEvent| {
            if e.button != MouseButton::Left {
                return;
            }
            match e.phase {
                GesturePhase::Start => {
                    drag_origin.set(state.zoom_untracked());
                    e.claim_gesture();
                }
                GesturePhase::Move => {
                    let w = bounds.get_untracked().width.max(1.0);
                    let [lo0, hi0] = drag_origin.get_untracked();
                    let next_hi = (hi0 + f64::from(e.translation[0] / w)).clamp(lo0 + 0.02, 1.0);
                    state.set_zoom(lo0, next_hi);
                }
                GesturePhase::End | GesturePhase::Cancel => {}
            }
        });

    rect()
        .name("charts:zoom-slider")
        .style(&parts::ZOOM_TRACK.style())
        .style(&track_style)
        .width(pct(100))
        .shrink(0)
        .report_bounds(bounds)
        .on_double_click(move || state.reset_zoom())
        .child(preview_canvas)
        .child(selection)
        .child(left_handle)
        .child(right_handle)
}
