//! 零依赖纯矢量 SVG 导出器：将任意已求解图表导出为无限清晰、可直接嵌入报告或保存为 `.svg` 文件的标准矢量文档。

use std::fmt::Write as _;

use aureole::Color;

use crate::curve::{expand_step_points, monotone_cubic_segments};
use crate::data::{AxisOptions, CurveStyle, MarkArea, MarkAxis, MarkLine, PieSlice, Series, SeriesKind, YAxisSlot};
use crate::layout::{CartesianLayout, PieLayout, ResolvedScale};
use crate::parts::ChartPalette;

/// 轻量标准 SVG 构建器，供内置图型与开发者自定义图型共同复用。
#[derive(Clone, Debug)]
pub struct SvgBuilder {
    buf: String,
}

impl SvgBuilder {
    /// 创建指定画布尺寸的 SVG 构建器（自动填充可选底色）。
    pub fn new(width: f32, height: f32, background: Option<Color>) -> Self {
        let w = width.max(1.0);
        let h = height.max(1.0);
        let mut buf = String::with_capacity(4096);
        let _ = writeln!(
            buf,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.1}\" height=\"{h:.1}\" viewBox=\"0 0 {w:.1} {h:.1}\">"
        );
        if let Some(bg) = background {
            let (hex, a) = color_hex_alpha(bg);
            let _ = writeln!(buf, "  <rect width=\"{w:.1}\" height=\"{h:.1}\" fill=\"{hex}\" fill-opacity=\"{a:.3}\"/>");
        }
        Self { buf }
    }

    /// 输出直线。
    pub fn line(&mut self, p0: [f32; 2], p1: [f32; 2], width: f32, color: Color, dash: Option<[f32; 2]>) {
        let (hex, a) = color_hex_alpha(color);
        let dash_attr = match dash {
            Some([on, off]) => format!(" stroke-dasharray=\"{on:.1},{off:.1}\""),
            None => String::new(),
        };
        let _ = writeln!(
            self.buf,
            "  <line x1=\"{:.2}\" y1=\"{:.2}\" x2=\"{:.2}\" y2=\"{:.2}\" stroke=\"{hex}\" stroke-opacity=\"{a:.3}\" stroke-width=\"{width:.2}\" stroke-linecap=\"round\"{dash_attr}/>",
            p0[0], p0[1], p1[0], p1[1]
        );
    }

    /// 输出填充矩形（支持统一圆角）。
    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let (hex, a) = color_hex_alpha(color);
        let rx = if r > 0.1 { format!(" rx=\"{r:.2}\"") } else { String::new() };
        let _ = writeln!(
            self.buf,
            "  <rect x=\"{x:.2}\" y=\"{y:.2}\" width=\"{w:.2}\" height=\"{h:.2}\"{rx} fill=\"{hex}\" fill-opacity=\"{a:.3}\"/>"
        );
    }

    /// 输出填充圆形。
    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: Color) {
        if r <= 0.0 {
            return;
        }
        let (hex, a) = color_hex_alpha(color);
        let _ = writeln!(
            self.buf,
            "  <circle cx=\"{cx:.2}\" cy=\"{cy:.2}\" r=\"{r:.2}\" fill=\"{hex}\" fill-opacity=\"{a:.3}\"/>"
        );
    }

    /// 输出描边圆形。
    pub fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, width: f32, color: Color) {
        if r <= 0.0 {
            return;
        }
        let (hex, a) = color_hex_alpha(color);
        let _ = writeln!(
            self.buf,
            "  <circle cx=\"{cx:.2}\" cy=\"{cy:.2}\" r=\"{r:.2}\" fill=\"none\" stroke=\"{hex}\" stroke-opacity=\"{a:.3}\" stroke-width=\"{width:.2}\"/>"
        );
    }

    /// 输出开放折线或闭合多边形。
    pub fn polyline(&mut self, pts: &[[f32; 2]], width: f32, color: Color, dash: Option<[f32; 2]>, closed: bool) {
        if pts.len() < 2 {
            return;
        }
        let (hex, a) = color_hex_alpha(color);
        let mut d = String::new();
        for (i, p) in pts.iter().enumerate() {
            let cmd = if i == 0 { 'M' } else { 'L' };
            let _ = write!(d, "{cmd}{:.2},{:.2} ", p[0], p[1]);
        }
        if closed {
            d.push('Z');
        }
        let dash_attr = match dash {
            Some([on, off]) => format!(" stroke-dasharray=\"{on:.1},{off:.1}\""),
            None => String::new(),
        };
        let _ = writeln!(
            self.buf,
            "  <path d=\"{d}\" fill=\"none\" stroke=\"{hex}\" stroke-opacity=\"{a:.3}\" stroke-width=\"{width:.2}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"{dash_attr}/>"
        );
    }

    /// 输出原始路径 `d`（支持同时填充和/或描边）。
    pub fn path(&mut self, d: &str, fill: Option<Color>, stroke: Option<(Color, f32, Option<[f32; 2]>)>) {
        if d.is_empty() {
            return;
        }
        let fill_attr = match fill {
            Some(c) => {
                let (hex, a) = color_hex_alpha(c);
                format!("fill=\"{hex}\" fill-opacity=\"{a:.3}\"")
            }
            None => "fill=\"none\"".to_owned(),
        };
        let stroke_attr = match stroke {
            Some((c, w, dash)) => {
                let (hex, a) = color_hex_alpha(c);
                let da = match dash {
                    Some([on, off]) => format!(" stroke-dasharray=\"{on:.1},{off:.1}\""),
                    None => String::new(),
                };
                format!(" stroke=\"{hex}\" stroke-opacity=\"{a:.3}\" stroke-width=\"{w:.2}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"{da}")
            }
            None => String::new(),
        };
        let _ = writeln!(self.buf, "  <path d=\"{d}\" {fill_attr}{stroke_attr}/>");
    }

    /// 输出填充/描边多边形。
    pub fn polygon(&mut self, pts: &[[f32; 2]], fill: Option<Color>, stroke: Option<(Color, f32)>) {
        if pts.len() < 3 {
            return;
        }
        let mut d = String::with_capacity(pts.len() * 14 + 2);
        for (i, p) in pts.iter().enumerate() {
            let cmd = if i == 0 { 'M' } else { 'L' };
            let _ = write!(d, "{cmd}{:.2},{:.2} ", p[0], p[1]);
        }
        d.push('Z');
        let st = stroke.map(|(c, w)| (c, w, None));
        self.path(&d, fill, st);
    }

    /// 输出旋转文本（`angle_deg` 为顺时针旋转角度）。
    pub fn text_rotated(
        &mut self,
        x: f32,
        y: f32,
        angle_deg: f32,
        content: &str,
        size: f32,
        weight: u16,
        color: Color,
        anchor: &str,
    ) {
        let (hex, a) = color_hex_alpha(color);
        let escaped = escape_xml(content);
        let _ = writeln!(
            self.buf,
            "  <text x=\"{x:.2}\" y=\"{y:.2}\" transform=\"rotate({angle_deg:.2} {x:.2} {y:.2})\" font-size=\"{size:.1}\" font-weight=\"{weight}\" font-family=\"system-ui, -apple-system, sans-serif\" fill=\"{hex}\" fill-opacity=\"{a:.3}\" text-anchor=\"{anchor}\" dominant-baseline=\"central\">{escaped}</text>"
        );
    }

    /// 输出文本（`anchor` 为 `"start"` / `"middle"` / `"end"`）。
    pub fn text(&mut self, x: f32, y: f32, content: &str, size: f32, weight: u16, color: Color, anchor: &str) {
        let (hex, a) = color_hex_alpha(color);
        let escaped = escape_xml(content);
        let _ = writeln!(
            self.buf,
            "  <text x=\"{x:.2}\" y=\"{y:.2}\" font-size=\"{size:.1}\" font-weight=\"{weight}\" font-family=\"system-ui, -apple-system, sans-serif\" fill=\"{hex}\" fill-opacity=\"{a:.3}\" text-anchor=\"{anchor}\" dominant-baseline=\"central\">{escaped}</text>"
        );
    }

    /// 结束并返回完整 SVG 文档字符串。
    pub fn finish(mut self) -> String {
        self.buf.push_str("</svg>\n");
        self.buf
    }
}

/// 将直角坐标系图表快照导出为矢量 SVG 文档。
pub fn export_cartesian_svg(
    layout: &CartesianLayout,
    series: &[Series],
    visible: &[bool],
    x_axis: &AxisOptions,
    y_left: &AxisOptions,
    y_right: Option<&AxisOptions>,
    mark_lines: &[MarkLine],
    mark_areas: &[MarkArea],
    pal: &ChartPalette,
) -> String {
    let [w, h] = layout.canvas_size;
    let plot = layout.plot;
    let mut svg = SvgBuilder::new(w, h, Some(pal.surface));

    // 1. 网格与纵横坐标刻度
    let show_y_grid = if layout.horizontal { x_axis.show_grid } else { y_left.show_grid };
    let show_y_labels = if layout.horizontal { x_axis.visible } else { y_left.visible };
    for tick in &layout.y_left_ticks {
        let y = layout.y_left_scale.map(tick.value);
        if y < plot.y - 1.0 || y > plot.bottom() + 1.0 {
            continue;
        }
        if show_y_grid && !layout.horizontal {
            svg.line([plot.x, y], [plot.right(), y], 1.0, pal.grid, None);
        }
        if show_y_labels {
            svg.text(plot.x - 8.0, y, &tick.label, pal.tick_font_size, 400, pal.label, "end");
        }
    }

    if let Some(yr_scale) = &layout.y_right_scale
        && y_right.is_none_or(|c| c.visible)
    {
        for tick in &layout.y_right_ticks {
            let y = yr_scale.map(tick.value);
            if y >= plot.y - 1.0 && y <= plot.bottom() + 1.0 {
                svg.text(plot.right() + 8.0, y, &tick.label, pal.tick_font_size, 400, pal.label, "start");
            }
        }
    }

    let show_x_grid = if layout.horizontal { y_left.show_grid } else { x_axis.show_grid };
    let show_x_labels = if layout.horizontal { y_left.visible } else { x_axis.visible };
    let step = layout.x_label_step.max(1);
    for (idx, tick) in layout.x_ticks.iter().enumerate() {
        let x = layout.x_scale.map(tick.value);
        if x < plot.x - 1.0 || x > plot.right() + 1.0 {
            continue;
        }
        if show_x_grid {
            svg.line([x, plot.y], [x, plot.bottom()], 1.0, pal.grid, None);
        }
        if show_x_labels && (idx % step == 0 || (idx + 1 == layout.x_ticks.len() && idx % step > step / 2)) {
            svg.text(x, plot.bottom() + 14.0, &tick.label, pal.tick_font_size, 400, pal.label, "middle");
        }
    }

    if if layout.horizontal { y_left.show_line } else { x_axis.show_line } {
        svg.line([plot.x, plot.bottom()], [plot.right(), plot.bottom()], 1.0, pal.axis, None);
    }

    // 2. 警戒区间
    for area in mark_areas {
        let col = area.color.unwrap_or_else(|| pal.mark.with_alpha(0.11));
        match area.axis {
            MarkAxis::Y(slot) => {
                let sc = match slot {
                    YAxisSlot::Left => &layout.y_left_scale,
                    YAxisSlot::Right => layout.y_right_scale.as_ref().unwrap_or(&layout.y_left_scale),
                };
                let y0 = sc.map(area.start).clamp(plot.y, plot.bottom());
                let y1 = sc.map(area.end).clamp(plot.y, plot.bottom());
                svg.fill_rect(plot.x, y0.min(y1), plot.width, (y1 - y0).abs(), 0.0, col);
            }
            MarkAxis::X => {
                let x0 = layout.x_scale.map(area.start - layout.category_offset as f64).clamp(plot.x, plot.right());
                let x1 = layout.x_scale.map(area.end - layout.category_offset as f64).clamp(plot.x, plot.right());
                svg.fill_rect(x0.min(x1), plot.y, (x1 - x0).abs(), plot.height, 0.0, col);
            }
        }
    }

    // 3. 系列图形（柱状、K 线、箱线、面积/折线、散点）
    let band_w = match if layout.horizontal { &layout.y_left_scale } else { &layout.x_scale } {
        ResolvedScale::Band(b) => b.band_width(),
        _ => (plot.width / 16.0).clamp(6.0, 28.0),
    };
    let bar_count = series.iter().enumerate().filter(|(i, s)| visible.get(*i).copied().unwrap_or(true) && s.kind == SeriesKind::Bar).count();
    let mut bar_seen = 0usize;

    for (si, s) in series.iter().enumerate() {
        if !visible.get(si).copied().unwrap_or(true) {
            continue;
        }
        let col = s.color.unwrap_or_else(|| pal.color_at(si));
        match s.kind {
            SeriesKind::Bar => {
                let slots = bar_count.max(1);
                let gap = if slots > 1 { 3.0 } else { 0.0 };
                let bw = ((band_w - gap * (slots - 1) as f32) / slots as f32).min(s.bar_max_width.unwrap_or(44.0)).max(2.0);
                let total_w = bw * slots as f32 + gap * (slots - 1) as f32;
                let offset = -total_w * 0.5 + (bar_seen as f32) * (bw + gap);
                bar_seen += 1;
                let spans = &layout.stacked[si];
                for (pi, p) in s.points.iter().enumerate() {
                    if !p.is_valid() {
                        continue;
                    }
                    let sp = spans[pi];
                    if layout.horizontal {
                        let y = layout.y_left_scale.map(p.x - layout.category_offset as f64) + offset;
                        let x0 = layout.x_scale.map(sp.base);
                        let x1 = layout.x_scale.map(sp.top);
                        svg.fill_rect(x0.min(x1), y, (x1 - x0).abs(), bw, pal.bar_radius.min(bw * 0.4), col);
                    } else {
                        let x = layout.map_data(p.x, 0.0, s.y_axis)[0] + offset;
                        let y0 = layout.map_data(p.x, sp.base, s.y_axis)[1];
                        let y1 = layout.map_data(p.x, sp.top, s.y_axis)[1];
                        svg.fill_rect(x, y0.min(y1), bw, (y1 - y0).abs(), pal.bar_radius.min(bw * 0.4), col);
                    }
                }
            }
            SeriesKind::Candlestick => {
                let step_w = match &layout.x_scale {
                    ResolvedScale::Band(b) => b.step().abs(),
                    _ => band_w,
                };
                let gap = (step_w * 0.24).max(2.0);
                let bw = (step_w - gap).max(step_w * 0.55).clamp(2.5, s.bar_max_width.unwrap_or(28.0));
                let bull = s.bull_color.unwrap_or(pal.bull);
                let bear = s.bear_color.unwrap_or(pal.bear);
                for c in &s.ohlc {
                    if !c.is_valid() {
                        continue;
                    }
                    let x = layout.map_data(c.x, 0.0, s.y_axis)[0];
                    if x < plot.x - bw || x > plot.right() + bw {
                        continue;
                    }
                    let y_hi = layout.map_data(c.x, c.high, s.y_axis)[1];
                    let y_lo = layout.map_data(c.x, c.low, s.y_axis)[1];
                    let y_o = layout.map_data(c.x, c.open, s.y_axis)[1];
                    let y_c = layout.map_data(c.x, c.close, s.y_axis)[1];
                    let cc = if c.is_bull() { bull } else { bear };
                    svg.line([x, y_hi], [x, y_lo], 1.25, cc, None);
                    svg.fill_rect(x - bw * 0.5, y_o.min(y_c), bw, (y_c - y_o).abs().max(1.5), 1.0, cc);
                }
            }
            SeriesKind::BoxPlot => {
                let bw = (band_w * 0.52).clamp(8.0, 32.0);
                for bp in &s.boxplots {
                    if !bp.is_valid() {
                        continue;
                    }
                    let x = layout.map_data(bp.x, 0.0, s.y_axis)[0];
                    let y_min = layout.map_data(bp.x, bp.min, s.y_axis)[1];
                    let y_q1 = layout.map_data(bp.x, bp.q1, s.y_axis)[1];
                    let y_med = layout.map_data(bp.x, bp.median, s.y_axis)[1];
                    let y_q3 = layout.map_data(bp.x, bp.q3, s.y_axis)[1];
                    let y_max = layout.map_data(bp.x, bp.max, s.y_axis)[1];
                    svg.line([x, y_max], [x, y_q3], 1.4, col, None);
                    svg.line([x, y_q1], [x, y_min], 1.4, col, None);
                    svg.line([x - bw * 0.3, y_max], [x + bw * 0.3, y_max], 1.4, col, None);
                    svg.line([x - bw * 0.3, y_min], [x + bw * 0.3, y_min], 1.4, col, None);
                    svg.fill_rect(x - bw * 0.5, y_q3.min(y_q1), bw, (y_q1 - y_q3).abs().max(1.0), 2.0, col.with_alpha(0.26));
                    svg.line([x - bw * 0.5, y_med], [x + bw * 0.5, y_med], 2.2, col, None);
                    for &out in &bp.outliers {
                        if out.is_finite() {
                            let yo = layout.map_data(bp.x, out, s.y_axis)[1];
                            svg.fill_circle(x, yo, 3.0, col);
                        }
                    }
                }
            }
            SeriesKind::Line | SeriesKind::Area => {
                let baseline_y = layout.baseline_px(s.y_axis);
                let is_stacked = s.stack.group_name().is_some();
                let spans = &layout.stacked[si];
                let mut seg_top: Vec<[f32; 2]> = Vec::new();
                let mut seg_bot: Vec<[f32; 2]> = Vec::new();
                let flush = |svg: &mut SvgBuilder, top: &[[f32; 2]], bot: &[[f32; 2]]| {
                    if top.len() < 2 {
                        return;
                    }
                    if s.kind == SeriesKind::Area {
                        let d = area_svg_d(top, bot, s.curve);
                        svg.path(&d, Some(col.with_alpha(s.area_opacity * 0.7)), None);
                    }
                    let d = line_svg_d(top, s.curve);
                    svg.path(&d, None, Some((col, s.line_width, s.dash)));
                };
                for (pi, p) in s.points.iter().enumerate() {
                    let sp = spans[pi];
                    if !p.is_valid() || !sp.top.is_finite() {
                        flush(&mut svg, &seg_top, &seg_bot);
                        seg_top.clear();
                        seg_bot.clear();
                        continue;
                    }
                    let tp = layout.map_data(p.x, sp.top, s.y_axis);
                    let bp = if is_stacked { layout.map_data(p.x, sp.base, s.y_axis) } else { [tp[0], baseline_y] };
                    seg_top.push(tp);
                    seg_bot.push(bp);
                }
                flush(&mut svg, &seg_top, &seg_bot);
            }
            SeriesKind::Scatter => {
                for p in &s.points {
                    if !p.is_valid() {
                        continue;
                    }
                    let pt = layout.map_data(p.x, p.y, s.y_axis);
                    let r = p.size.unwrap_or(s.point_radius).clamp(2.0, 28.0);
                    svg.fill_circle(pt[0], pt[1], r, col.with_alpha(0.82));
                }
            }
        }
    }

    // 4. 参考线
    for ml in mark_lines {
        let col = ml.color.unwrap_or(pal.mark);
        let dash = if ml.dashed { Some([4.0, 3.0]) } else { None };
        match ml.axis {
            MarkAxis::Y(slot) => {
                let sc = match slot {
                    YAxisSlot::Left => &layout.y_left_scale,
                    YAxisSlot::Right => layout.y_right_scale.as_ref().unwrap_or(&layout.y_left_scale),
                };
                let y = sc.map(ml.value);
                if y >= plot.y && y <= plot.bottom() {
                    svg.line([plot.x, y], [plot.right(), y], 1.25, col, dash);
                    if let Some(lbl) = &ml.label {
                        svg.text(plot.right() - 4.0, y - 8.0, lbl, pal.tick_font_size, 500, col, "end");
                    }
                }
            }
            MarkAxis::X => {
                let x = layout.x_scale.map(ml.value - layout.category_offset as f64);
                if x >= plot.x && x <= plot.right() {
                    svg.line([x, plot.y], [x, plot.bottom()], 1.25, col, dash);
                }
            }
        }
    }

    svg.finish()
}

/// 将饼图 / 环形图快照导出为矢量 SVG 文档。
pub fn export_pie_svg(size: [f32; 2], layout: &PieLayout, slices: &[PieSlice], pal: &ChartPalette) -> String {
    let mut svg = SvgBuilder::new(size[0], size[1], Some(pal.surface));
    let [cx, cy] = layout.center;

    for sec in &layout.sectors {
        let s = &slices[sec.index];
        let col = s.color.unwrap_or_else(|| pal.color_at(sec.index));
        if sec.show_label {
            let line_end_x = if sec.on_right { sec.label_pos[0] - 5.0 } else { sec.label_pos[0] + 5.0 };
            svg.polyline(&[sec.anchor, sec.elbow, [line_end_x, sec.label_pos[1]]], 1.2, col.with_alpha(0.5), None, false);
        }
    }

    for sec in &layout.sectors {
        let s = &slices[sec.index];
        let col = s.color.unwrap_or_else(|| pal.color_at(sec.index));
        let d = sector_svg_d(cx, cy, layout.inner_radius, layout.outer_radius, sec.start_angle, sec.end_angle);
        svg.path(&d, Some(col), None);
    }

    for sec in &layout.sectors {
        if !sec.show_label {
            continue;
        }
        let s = &slices[sec.index];
        let lbl = format!("{} {:.1}%", s.name, sec.ratio * 100.0);
        svg.text(
            sec.label_pos[0],
            sec.label_pos[1],
            &lbl,
            pal.tick_font_size,
            400,
            pal.label,
            if sec.on_right { "start" } else { "end" },
        );
    }
    svg.finish()
}

pub(crate) fn sector_svg_d(cx: f32, cy: f32, r_in: f32, r_out: f32, a0: f32, a1: f32) -> String {
    let sweep = a1 - a0;
    if sweep <= 1e-4 || r_out <= 0.5 {
        return String::new();
    }
    let pt = |r: f32, a: f32| (cx + r * a.cos(), cy + r * a.sin());
    let large = if sweep > std::f32::consts::PI { 1 } else { 0 };
    let (ox0, oy0) = pt(r_out, a0);
    let (ox1, oy1) = pt(r_out, a1);
    if r_in <= 0.5 {
        format!("M{cx:.2},{cy:.2} L{ox0:.2},{oy0:.2} A{r_out:.2},{r_out:.2} 0 {large} 1 {ox1:.2},{oy1:.2} Z")
    } else {
        let (ix1, iy1) = pt(r_in, a1);
        let (ix0, iy0) = pt(r_in, a0);
        format!(
            "M{ox0:.2},{oy0:.2} A{r_out:.2},{r_out:.2} 0 {large} 1 {ox1:.2},{oy1:.2} L{ix1:.2},{iy1:.2} A{r_in:.2},{r_in:.2} 0 {large} 0 {ix0:.2},{iy0:.2} Z"
        )
    }
}

fn line_svg_d(pts: &[[f32; 2]], curve: CurveStyle) -> String {
    if pts.is_empty() {
        return String::new();
    }
    let mut d = String::new();
    match curve {
        CurveStyle::Smooth => {
            let _ = write!(d, "M{:.2},{:.2}", pts[0][0], pts[0][1]);
            for (c1, c2, p1) in monotone_cubic_segments(pts) {
                let _ = write!(d, " C{:.2},{:.2} {:.2},{:.2} {:.2},{:.2}", c1[0], c1[1], c2[0], c2[1], p1[0], p1[1]);
            }
        }
        CurveStyle::Linear => {
            for (i, p) in pts.iter().enumerate() {
                let cmd = if i == 0 { 'M' } else { 'L' };
                let _ = write!(d, "{cmd}{:.2},{:.2} ", p[0], p[1]);
            }
        }
        CurveStyle::StepBefore | CurveStyle::StepAfter | CurveStyle::StepMiddle => {
            for (i, p) in expand_step_points(pts, curve).iter().enumerate() {
                let cmd = if i == 0 { 'M' } else { 'L' };
                let _ = write!(d, "{cmd}{:.2},{:.2} ", p[0], p[1]);
            }
        }
    }
    d
}

fn area_svg_d(top: &[[f32; 2]], bot: &[[f32; 2]], curve: CurveStyle) -> String {
    let mut d = line_svg_d(top, curve);
    if let Some(last) = bot.last() {
        let _ = write!(d, " L{:.2},{:.2}", last[0], last[1]);
    }
    for p in bot.iter().rev().skip(1) {
        let _ = write!(d, " L{:.2},{:.2}", p[0], p[1]);
    }
    d.push_str(" Z");
    d
}

fn color_hex_alpha(c: Color) -> (String, f32) {
    (format!("#{:02x}{:02x}{:02x}", c.0[0], c.0[1], c.0[2]), f32::from(c.0[3]) / 255.0)
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}
