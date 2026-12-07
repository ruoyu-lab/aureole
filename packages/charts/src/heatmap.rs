//! 热力图视图（[`HeatmapChart`]）：二维矩阵感知均匀 Oklab 色阶映射、自动明度对比度数值标注、
//! 交互式连续色阶图例条（VisualMap）、双层零重绘悬停、120Hz 左→右波浪入场与矢量 SVG 导出。

use std::cell::RefCell;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{
    Canvas, CanvasTextStyle, ClickEvent, Cursor, ElementMethods, Gradient, Key, KeyEvent, NamedKey, PointerEvent,
    Rect, Role, View, canvas, deg, memo, signal,
};

use crate::anim::{MountIntro, ease_out_quart, stagger_by_ratio};
use crate::color_scale::ColorScale;
use crate::export::SvgBuilder;
use crate::layout::PlotRect;
use crate::parts::{self, ChartPalette};
use crate::scale::{format_compact_number, format_precise_number};
use crate::state::{ChartHover, ChartHoverItem, HeatmapState};
use crate::tooltip::{TooltipViewFn, build_tooltip_layer};

/// 热力图自定义画布叠加层回调（第 3 层扩展接口）。
pub type HeatmapOverlayDrawFn = Rc<dyn Fn(&mut Canvas, &HeatmapLayout)>;

type HeatmapSource = Rc<dyn Fn() -> Vec<HeatmapCell>>;

/// 热力图单个矩阵单元数据。
#[derive(Clone, Debug, PartialEq)]
pub struct HeatmapCell {
    /// 列序号（`0..cols`，从左到右）。
    pub col: usize,
    /// 行序号（`0..rows`，从上到下）。
    pub row: usize,
    /// 单元数值（`f64::NAN` 表示空缺不绘制）。
    pub value: f64,
    /// 可选单元说明文本。
    pub label: Option<String>,
}

impl HeatmapCell {
    /// 创建热力图单元 `(col, row, value)`。
    pub const fn new(col: usize, row: usize, value: f64) -> Self {
        Self { col, row, value, label: None }
    }

    /// 附带自定义标注。
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// 数值是否有限有效。
    #[inline]
    pub fn is_valid(&self) -> bool {
        self.value.is_finite()
    }
}

/// 可转换为热力图单元数据源的类型。
pub trait IntoHeatmapSource {
    /// 转换为内部统一数据源闭包。
    fn into_heatmap_source(self) -> HeatmapSource;
}

impl IntoHeatmapSource for Vec<HeatmapCell> {
    fn into_heatmap_source(self) -> HeatmapSource {
        let rc = Rc::new(self);
        Rc::new(move || (*rc).clone())
    }
}

impl<F: Fn() -> Vec<HeatmapCell> + 'static> IntoHeatmapSource for F {
    fn into_heatmap_source(self) -> HeatmapSource {
        Rc::new(self)
    }
}

/// 已求解的单个热力图单元矩形。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeatmapCellRect {
    /// 列序号。
    pub col: usize,
    /// 行序号。
    pub row: usize,
    /// 单元左上角 X。
    pub x: f32,
    /// 单元左上角 Y。
    pub y: f32,
    /// 单元宽度。
    pub width: f32,
    /// 单元高度。
    pub height: f32,
    /// 单元原始数值。
    pub value: f64,
}

/// 热力图完整排版解（公开给第 3 层叠加绘制与命中计算）。
#[derive(Clone, Debug, PartialEq)]
pub struct HeatmapLayout {
    /// 画布宽高。
    pub canvas_size: [f32; 2],
    /// 矩阵绘图区矩形。
    pub plot: PlotRect,
    /// 总列数。
    pub cols: usize,
    /// 总行数。
    pub rows: usize,
    /// 单个单元逻辑宽度。
    pub cell_w: f32,
    /// 单个单元逻辑高度。
    pub cell_h: f32,
    /// 单元缝隙（逻辑像素）。
    pub gap: f32,
    /// 自动推导或显式指定的值域 `(min, max)`。
    pub domain: (f64, f64),
    /// 所有有效单元的几何矩形列表。
    pub cells: Vec<HeatmapCellRect>,
}

impl HeatmapLayout {
    /// 命中检测：返回指针坐标所落入的有效矩阵单元 `(col, row)`。
    pub fn hit_test(&self, pt: [f32; 2]) -> Option<(usize, usize)> {
        self.cells
            .iter()
            .find(|c| pt[0] >= c.x && pt[0] <= c.x + c.width && pt[1] >= c.y && pt[1] <= c.y + c.height)
            .map(|c| (c.col, c.row))
    }
}

/// 求解热力图网格几何、自动值域与行列边距。
pub fn solve_heatmap(
    canvas_size: [f32; 2],
    cells: &[HeatmapCell],
    x_labels: &[String],
    y_labels: &[String],
    gap: f32,
    domain_override: Option<(f64, f64)>,
    tick_font_size: f32,
    measure_width: impl Fn(&str) -> f32,
) -> HeatmapLayout {
    let [w, h] = [canvas_size[0].max(80.0), canvas_size[1].max(60.0)];
    let cols = x_labels.len().max(cells.iter().map(|c| c.col + 1).max().unwrap_or(1)).max(1);
    let rows = y_labels.len().max(cells.iter().map(|c| c.row + 1).max().unwrap_or(1)).max(1);

    let left_pad = if y_labels.is_empty() {
        12.0
    } else {
        let max_w = y_labels.iter().map(|s| measure_width(s)).fold(22.0_f32, f32::max);
        (max_w + 14.0).clamp(32.0, (w * 0.28).max(48.0))
    };
    let bottom_pad = if x_labels.is_empty() { 10.0 } else { tick_font_size + 16.0 };
    let top_pad = 8.0_f32;
    let right_pad = 10.0_f32;

    let plot = PlotRect {
        x: left_pad,
        y: top_pad,
        width: (w - left_pad - right_pad).max(32.0),
        height: (h - top_pad - bottom_pad).max(32.0),
    };

    let g = gap.clamp(0.0, 8.0);
    let cell_w = ((plot.width - g * (cols.saturating_sub(1) as f32)) / (cols as f32)).max(2.0);
    let cell_h = ((plot.height - g * (rows.saturating_sub(1) as f32)) / (rows as f32)).max(2.0);

    let domain = match domain_override {
        Some((lo, hi)) if lo.is_finite() && hi.is_finite() && hi > lo => (lo, hi),
        _ => {
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for c in cells {
                if c.is_valid() {
                    lo = lo.min(c.value);
                    hi = hi.max(c.value);
                }
            }
            if !lo.is_finite() || !hi.is_finite() {
                (0.0, 100.0)
            } else if (hi - lo).abs() < 1e-12 {
                (lo, lo + 1.0)
            } else {
                (lo, hi)
            }
        }
    };

    let mut rects = Vec::with_capacity(cells.len());
    for c in cells {
        if !c.is_valid() || c.col >= cols || c.row >= rows {
            continue;
        }
        let x = plot.x + (c.col as f32) * (cell_w + g);
        let y = plot.y + (c.row as f32) * (cell_h + g);
        rects.push(HeatmapCellRect { col: c.col, row: c.row, x, y, width: cell_w, height: cell_h, value: c.value });
    }

    HeatmapLayout { canvas_size: [w, h], plot, cols, rows, cell_w, cell_h, gap: g, domain, cells: rects }
}

/// 创建热力图构建器（接收 [`HeatmapCell`] 数据源）。
pub fn heatmap_chart(cells: impl IntoHeatmapSource) -> HeatmapChart {
    HeatmapChart::new(cells)
}

struct HeatmapSnapshot {
    layout: HeatmapLayout,
    cells: Vec<HeatmapCell>,
    color_scale: ColorScale,
    palette: ChartPalette,
}

/// 热力图构建器（实现 [`View`] 与 [`ElementMethods`]，支持三层定制与交互式连续色阶图例条）。
pub struct HeatmapChart {
    source: HeatmapSource,
    title: Option<String>,
    subtitle: Option<String>,
    x_labels: Vec<String>,
    y_labels: Vec<String>,
    color_scale: Option<ColorScale>,
    domain: Option<(f64, f64)>,
    cell_gap: f32,
    cell_radius: Option<f32>,
    show_values: bool,
    show_visual_map: bool,
    unit: String,
    interactive: bool,
    animated: bool,
    state: Option<HeatmapState>,
    empty_text: String,
    tooltip_view: Option<TooltipViewFn>,
    overlay_draw: Option<HeatmapOverlayDrawFn>,
    root_style: Style,
    tooltip_style: Style,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

impl HeatmapChart {
    /// 创建热力图构建器。
    pub fn new(cells: impl IntoHeatmapSource) -> Self {
        Self {
            source: cells.into_heatmap_source(),
            title: None,
            subtitle: None,
            x_labels: Vec::new(),
            y_labels: Vec::new(),
            color_scale: None,
            domain: None,
            cell_gap: 3.0,
            cell_radius: None,
            show_values: false,
            show_visual_map: true,
            unit: String::new(),
            interactive: true,
            animated: true,
            state: None,
            empty_text: "暂无热力数据".to_owned(),
            tooltip_view: None,
            overlay_draw: None,
            root_style: Style::new(),
            tooltip_style: Style::new(),
            after: Vec::new(),
        }
    }

    /// 从二维行优先矩阵快速创建热力图（外层为行 `0..rows`，内层为列 `0..cols`）。
    pub fn from_matrix(rows: impl IntoIterator<Item = impl IntoIterator<Item = f64>>) -> Self {
        let mut cells = Vec::new();
        for (r, row_iter) in rows.into_iter().enumerate() {
            for (c, val) in row_iter.into_iter().enumerate() {
                cells.push(HeatmapCell::new(c, r, val));
            }
        }
        Self::new(cells)
    }

    /// 设置主标题。
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// 设置副标题。
    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// 设置底部列标签列表。
    pub fn x_labels<S: Into<String>>(mut self, labels: impl IntoIterator<Item = S>) -> Self {
        self.x_labels = labels.into_iter().map(Into::into).collect();
        self
    }

    /// 设置左侧行标签列表。
    pub fn y_labels<S: Into<String>>(mut self, labels: impl IntoIterator<Item = S>) -> Self {
        self.y_labels = labels.into_iter().map(Into::into).collect();
        self
    }

    /// 指定连续映射色阶（`None` 时自动使用跟随当前主题的 [`ColorScale::from_theme`]）。
    pub fn color_scale(mut self, scale: ColorScale) -> Self {
        self.color_scale = Some(scale);
        self
    }

    /// 显式锁定色阶映射值域 `(min, max)`。
    pub fn domain(mut self, min: f64, max: f64) -> Self {
        self.domain = Some((min, max));
        self
    }

    /// 设置单元格之间的逻辑像素缝隙（默认 `3.0`）。
    pub fn cell_gap(mut self, gap: f32) -> Self {
        self.cell_gap = gap.clamp(0.0, 10.0);
        self
    }

    /// 显式设置单元格圆角（`None` 时自动随主题圆弧联动）。
    pub fn cell_radius(mut self, radius: f32) -> Self {
        self.cell_radius = Some(radius.max(0.0));
        self
    }

    /// 是否在每个单元格中心直接显示高对比度数值文字（默认关闭）。
    pub fn show_values(mut self, show: bool) -> Self {
        self.show_values = show;
        self
    }

    /// 是否显示底部交互式连续色阶图例条（默认开启）。
    pub fn show_visual_map(mut self, show: bool) -> Self {
        self.show_visual_map = show;
        self
    }

    /// 设置数值单位后缀（用于 Tooltip 与色阶端点展示）。
    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = unit.into();
        self
    }

    /// 开关悬停、点击与键盘遍历交互。
    pub fn interactive(mut self, enabled: bool) -> Self {
        self.interactive = enabled;
        self
    }

    /// 开关左→右波浪入场动效。
    pub fn animated(mut self, animated: bool) -> Self {
        self.animated = animated;
        self
    }

    /// 传入外部无头交互状态 [`HeatmapState`]。
    pub fn state(mut self, state: HeatmapState) -> Self {
        self.state = Some(state);
        self
    }

    /// 自定义悬停浮卡内容插槽。
    pub fn tooltip_view(mut self, view: impl Fn(&ChartHover) -> Element + 'static) -> Self {
        self.tooltip_view = Some(Rc::new(view));
        self
    }

    /// 自定义画布叠加绘制钩子（第 3 层扩展）。
    pub fn overlay_draw(mut self, draw: impl Fn(&mut Canvas, &HeatmapLayout) + 'static) -> Self {
        self.overlay_draw = Some(Rc::new(draw));
        self
    }

    /// 局部覆盖根容器样式。
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = self.root_style.extend(style);
        self
    }

    /// 局部覆盖悬停浮卡样式。
    pub fn tooltip_style(mut self, style: &Style) -> Self {
        self.tooltip_style = self.tooltip_style.extend(style);
        self
    }

    /// 构建最终 [`Element`]。
    pub fn build(self) -> Element {
        let state = self.state.unwrap_or_default();
        let intro = MountIntro::new(self.animated, 620);
        let snapshot: Rc<RefCell<Option<HeatmapSnapshot>>> = Rc::new(RefCell::new(None));
        let stage_bounds = signal(Rect::default());
        let x_labels = Rc::new(self.x_labels);
        let y_labels = Rc::new(self.y_labels);
        let unit = Rc::new(self.unit);

        let color_scale_ov = self.color_scale;
        let domain_ov = self.domain;
        let cell_gap = self.cell_gap;
        let cell_radius_ov = self.cell_radius;
        let show_values = self.show_values;
        let interactive = self.interactive;
        let animated = self.animated;

        // 1. 底层热力矩阵画布（不订阅 hovered，指针扫过矩阵时底层 0 重绘）
        let data_canvas = {
            let source = Rc::clone(&self.source);
            let xl = Rc::clone(&x_labels);
            let yl = Rc::clone(&y_labels);
            let cs_ov = color_scale_ov.clone();
            let snap_write = Rc::clone(&snapshot);
            let intro_draw = intro.clone();
            let overlay_draw = self.overlay_draw;
            canvas(move |cx| {
                let size = cx.size();
                if size[0] < 32.0 || size[1] < 32.0 {
                    return;
                }
                let cells = source();
                let raw_intro = intro_draw.raw();
                let hi_ratio = state.highlight_ratio();
                let pal = ChartPalette::from_theme();
                let cs = cs_ov.clone().unwrap_or_else(ColorScale::from_theme);

                let tick_st = CanvasTextStyle::new(pal.tick_font_size).color(pal.label).tabular_numbers(true);
                let layout = solve_heatmap(
                    size,
                    &cells,
                    &xl,
                    &yl,
                    cell_gap,
                    domain_ov,
                    pal.tick_font_size,
                    |s| cx.text_metrics(s, &tick_st).map_or_else(|| (s.chars().count() as f32) * pal.tick_font_size * 0.6, |m| m.width),
                );
                let cr = cell_radius_ov.unwrap_or_else(|| (pal.bar_radius * 0.75).min(layout.cell_w.min(layout.cell_h) * 0.35));

                // 左侧 Y 轴行标签
                let y_st = CanvasTextStyle::new(pal.tick_font_size).color(pal.label).align(Align::End, Align::Center);
                for (r, lbl) in yl.iter().enumerate() {
                    if r >= layout.rows {
                        break;
                    }
                    let cy = layout.plot.y + (r as f32) * (layout.cell_h + layout.gap) + layout.cell_h * 0.5;
                    cx.text(layout.plot.x - 8.0, cy, lbl.as_str(), &y_st);
                }

                // 底部 X 轴列标签（自动按宽度防重叠抽稀）
                let x_st = CanvasTextStyle::new(pal.tick_font_size).color(pal.label).align(Align::Center, Align::Start);
                let max_xl_w = xl.iter().map(|s| cx.text_metrics(s, &x_st).map_or(20.0, |m| m.width)).fold(16.0_f32, f32::max);
                let x_step = (((max_xl_w + 10.0) / (layout.cell_w + layout.gap).max(1.0)).ceil() as usize).max(1);
                for (c, lbl) in xl.iter().enumerate() {
                    if c >= layout.cols || (c % x_step != 0 && c + 1 != xl.len()) {
                        continue;
                    }
                    let cx_pos = layout.plot.x + (c as f32) * (layout.cell_w + layout.gap) + layout.cell_w * 0.5;
                    cx.text(cx_pos, layout.plot.bottom() + 6.0, lbl.as_str(), &x_st);
                }

                // 绘制全部热力单元格（自左向右按列波浪入场）
                let span = (layout.domain.1 - layout.domain.0).abs().max(1e-12);
                let val_font = (pal.tick_font_size - 1.0).clamp(9.0, 12.0);
                for rect_c in &layout.cells {
                    let col_ratio = if layout.cols <= 1 { 0.0 } else { (rect_c.col as f32) / ((layout.cols - 1) as f32) };
                    let t = ease_out_quart(stagger_by_ratio(raw_intro, col_ratio, 0.42));
                    if t <= 0.01 {
                        continue;
                    }
                    let norm = ((rect_c.value - layout.domain.0) / span).clamp(0.0, 1.0) as f32;
                    let mut fill = cs.sample(norm);
                    if let Some(hr) = hi_ratio
                        && (norm - hr).abs() > 0.16
                    {
                        fill = fill.with_alpha(0.22);
                    }
                    let sw = rect_c.width * (0.65 + 0.35 * t);
                    let sh = rect_c.height * (0.65 + 0.35 * t);
                    let sx = rect_c.x + (rect_c.width - sw) * 0.5;
                    let sy = rect_c.y + (rect_c.height - sh) * 0.5;
                    if cr > 0.25 {
                        cx.fill_round_rect(sx, sy, sw, sh, cr, fill.with_alpha(t));
                    } else {
                        cx.fill_rect(sx, sy, sw, sh, fill.with_alpha(t));
                    }

                    if show_values && t > 0.7 && rect_c.width >= 26.0 && rect_c.height >= 18.0 {
                        let txt_col = ColorScale::contrast_text(fill).with_alpha(((t - 0.7) / 0.3).clamp(0.0, 1.0));
                        let vst = CanvasTextStyle::new(val_font)
                            .color(txt_col)
                            .font_weight(500.0)
                            .tabular_numbers(true)
                            .align(Align::Center, Align::Center);
                        cx.text(rect_c.x + rect_c.width * 0.5, rect_c.y + rect_c.height * 0.5, format_compact_number(rect_c.value), &vst);
                    }
                }

                if let Some(custom) = &overlay_draw {
                    custom(cx, &layout);
                }

                *snap_write.borrow_mut() = Some(HeatmapSnapshot { layout, cells, color_scale: cs, palette: pal });
            })
            .name("charts:heatmap-canvas")
            .position(px(0.0), px(0.0))
            .full_size(true)
        };

        // 2. 顶层轻量覆盖画布（悬停 / 选中单元锐利高亮框，底层 0 重绘）
        let snap_ov = Rc::clone(&snapshot);
        let overlay_canvas = canvas(move |cx| {
            if !interactive {
                return;
            }
            let hovered = state.hovered();
            let selected = state.selected();
            if hovered.is_none() && selected.is_none() {
                return;
            }
            let guard = snap_ov.borrow();
            let Some(snap) = guard.as_ref() else {
                return;
            };
            let draw_ring = |cx: &mut Canvas, target: (usize, usize), width: f32, col: Color| {
                if let Some(rc) = snap.layout.cells.iter().find(|c| (c.col, c.row) == target) {
                    cx.stroke_rect(rc.x, rc.y, rc.width, rc.height, width, col);
                }
            };
            if let Some(sel) = selected {
                draw_ring(cx, sel, 2.0, snap.palette.color_at(0));
            }
            if let Some(hov) = hovered {
                draw_ring(cx, hov, 2.0, snap.palette.text);
            }
        })
        .name("charts:heatmap-overlay")
        .position(px(0.0), px(0.0))
        .full_size(true)
        .stack_order(10);

        // 3. 原生无边框浮卡
        let snap_tip = Rc::clone(&snapshot);
        let xl_tip = Rc::clone(&x_labels);
        let yl_tip = Rc::clone(&y_labels);
        let unit_tip = Rc::clone(&unit);
        let tooltip_layer = build_tooltip_layer(
            move || {
                if !interactive {
                    return None;
                }
                let (c, r) = state.hovered()?;
                let guard = snap_tip.borrow();
                let snap = guard.as_ref()?;
                let rc = snap.layout.cells.iter().find(|x| x.col == c && x.row == r)?;
                let cell = snap.cells.iter().find(|x| x.col == c && x.row == r);
                let col_name = xl_tip.get(c).cloned().unwrap_or_else(|| format!("列 {}", c + 1));
                let row_name = yl_tip.get(r).cloned().unwrap_or_else(|| format!("行 {}", r + 1));
                let swatch = snap.color_scale.sample_value(rc.value, snap.layout.domain);
                let fmt = if unit_tip.is_empty() {
                    format_precise_number(rc.value)
                } else {
                    format!("{}{}", format_precise_number(rc.value), unit_tip.as_str())
                };
                Some(ChartHover {
                    title: format!("{row_name} · {col_name}"),
                    x_value: c as f64,
                    anchor: [rc.x + rc.width * 0.5, rc.y + rc.height * 0.5],
                    items: vec![ChartHoverItem {
                        series_index: 0,
                        name: "数值".to_owned(),
                        color: swatch,
                        value: rc.value,
                        formatted_value: fmt,
                        point: [rc.x + rc.width * 0.5, rc.y + rc.height * 0.5],
                        point_label: cell.and_then(|x| x.label.clone()),
                    }],
                })
            },
            move || {
                let r = stage_bounds.get();
                [r.width, r.height]
            },
            self.tooltip_style,
            self.tooltip_view,
            animated,
        );

        // 登记 SVG 导出
        {
            let snap_exp = Rc::clone(&snapshot);
            let xl_exp = Rc::clone(&x_labels);
            let yl_exp = Rc::clone(&y_labels);
            state.set_exporter(Rc::new(move || {
                let guard = snap_exp.borrow();
                match guard.as_ref() {
                    Some(snap) => export_heatmap_svg(&snap.layout, &xl_exp, &yl_exp, &snap.color_scale, &snap.palette),
                    None => String::new(),
                }
            }));
        }

        let has_data = {
            let src = Rc::clone(&self.source);
            memo(move || src().iter().any(HeatmapCell::is_valid))
        };
        let empty_text = self.empty_text;
        let empty_layer = rect()
            .position(px(0.0), px(0.0))
            .full_size(true)
            .stack_order(15)
            .child_when(move || !has_data.get(), move || {
                row().name("charts:heatmap-empty").style(&parts::EMPTY.style()).full_size(true).child(text(empty_text.clone()))
            });

        let snap_move = Rc::clone(&snapshot);
        let snap_click = Rc::clone(&snapshot);
        let snap_key = Rc::clone(&snapshot);
        let intro_mount = intro;
        let a11y_title = self.title.clone().unwrap_or_else(|| "热力图".to_owned());

        let stage = rect()
            .name("charts:heatmap-stage")
            .grow(1)
            .min_width(140)
            .min_height(120)
            .report_bounds(stage_bounds)
            .on_mount(move || intro_mount.start())
            .focusable(interactive)
            .accessibility_role(Role::Region)
            .accessibility_name(a11y_title)
            .cursor(move || if interactive && state.hovered().is_some() { Cursor::Pointer } else { Cursor::Default })
            .on_pointer_move(move |e: &PointerEvent| {
                if !interactive {
                    return;
                }
                let hit = snap_move.borrow().as_ref().and_then(|s| hit_test_heatmap(&s.layout, e.position));
                state.set_hovered(hit);
            })
            .on_pointer_leave(move |_: &PointerEvent| {
                state.set_hovered(None);
            })
            .on_click(move |e: &ClickEvent| {
                if !interactive {
                    return;
                }
                if let Some(cell) = snap_click.borrow().as_ref().and_then(|s| hit_test_heatmap(&s.layout, e.position)) {
                    state.toggle_selected(cell);
                }
            })
            .on_key_down(move |e: &KeyEvent| {
                if !interactive {
                    return;
                }
                let guard = snap_key.borrow();
                let Some(snap) = guard.as_ref() else {
                    return;
                };
                let (cols, rows) = (snap.layout.cols, snap.layout.rows);
                let (c, r) = state.hovered().unwrap_or((0, 0));
                match &e.key {
                    Key::Named(NamedKey::ArrowRight) => {
                        state.set_hovered(Some(((c + 1).min(cols - 1), r)));
                        e.stop_propagation();
                    }
                    Key::Named(NamedKey::ArrowLeft) => {
                        state.set_hovered(Some((c.saturating_sub(1), r)));
                        e.stop_propagation();
                    }
                    Key::Named(NamedKey::ArrowDown) => {
                        state.set_hovered(Some((c, (r + 1).min(rows - 1))));
                        e.stop_propagation();
                    }
                    Key::Named(NamedKey::ArrowUp) => {
                        state.set_hovered(Some((c, r.saturating_sub(1))));
                        e.stop_propagation();
                    }
                    Key::Named(NamedKey::Enter | NamedKey::Space) => {
                        state.toggle_selected((c, r));
                        e.stop_propagation();
                    }
                    Key::Named(NamedKey::Escape) => {
                        state.set_hovered(None);
                        e.stop_propagation();
                    }
                    _ => {}
                }
            })
            .child(data_canvas)
            .child(overlay_canvas)
            .child(tooltip_layer)
            .child(empty_layer);

        // 4. 底部交互式连续色阶图例条（悬停色带即高亮同档位数值区间）
        let visual_map_row = if self.show_visual_map {
            let src_vm = Rc::clone(&self.source);
            let cs_vm = color_scale_ov;
            let unit_lo = Rc::clone(&unit);
            let unit_hi = Rc::clone(&unit);
            let domain_memo = memo(move || {
                if let Some((lo, hi)) = domain_ov {
                    return (lo.to_bits(), hi.to_bits());
                }
                let mut lo = f64::INFINITY;
                let mut hi = f64::NEG_INFINITY;
                for c in src_vm() {
                    if c.is_valid() {
                        lo = lo.min(c.value);
                        hi = hi.max(c.value);
                    }
                }
                if !lo.is_finite() || !hi.is_finite() {
                    (0.0_f64.to_bits(), 100.0_f64.to_bits())
                } else {
                    (lo.to_bits(), hi.to_bits())
                }
            });
            let bar_bounds = signal(Rect::default());
            let bar_canvas = canvas(move |cx| {
                let [w, h] = cx.size();
                if w < 16.0 || h < 4.0 {
                    return;
                }
                let cs = cs_vm.clone().unwrap_or_else(ColorScale::from_theme);
                let stops: Vec<(f32, Color)> = (0..=8).map(|i| {
                    let t = (i as f32) / 8.0;
                    (t, cs.sample(t))
                }).collect();
                let grad = Gradient::linear(deg(90), stops);
                cx.fill_round_rect(0.0, 0.0, w, h, h * 0.5, grad);
                if let Some(hr) = state.highlight_ratio() {
                    let x = hr * w;
                    let pal = ChartPalette::from_theme();
                    cx.fill_circle(x.clamp(h * 0.5, w - h * 0.5), h * 0.5, h * 0.45, pal.surface);
                }
            })
            .position(px(0.0), px(0.0))
            .full_size(true);

            let bar = rect()
                .name("charts:visual-map-bar")
                .size(148, 10)
                .report_bounds(bar_bounds)
                .cursor(if interactive { Cursor::Pointer } else { Cursor::Default })
                .on_pointer_move(move |e: &PointerEvent| {
                    if !interactive {
                        return;
                    }
                    let w = bar_bounds.get_untracked().width.max(1.0);
                    state.set_highlight_ratio(Some((e.position[0] / w).clamp(0.0, 1.0)));
                })
                .on_pointer_leave(move |_: &PointerEvent| {
                    state.set_highlight_ratio(None);
                })
                .child(bar_canvas);

            Some(
                row()
                    .name("charts:visual-map")
                    .style(&parts::VISUAL_MAP.style())
                    .justify(Justify::End)
                    .width(pct(100))
                    .child(text(move || {
                        let lo = f64::from_bits(domain_memo.get().0);
                        format!("{}{}", format_compact_number(lo), unit_lo.as_str())
                    }))
                    .child(bar)
                    .child(text(move || {
                        let hi = f64::from_bits(domain_memo.get().1);
                        format!("{}{}", format_compact_number(hi), unit_hi.as_str())
                    })),
            )
        } else {
            None
        };

        let mut root = column().name("charts:heatmap-root").style(&parts::ROOT.style()).style(&self.root_style);
        if self.title.is_some() || self.subtitle.is_some() {
            let mut hdr = column().style(&parts::HEADER.style());
            if let Some(t) = self.title {
                hdr = hdr.child(text(t).style(&parts::TITLE.style()));
            }
            if let Some(sub) = self.subtitle {
                hdr = hdr.child(text(sub).style(&parts::SUBTITLE.style()));
            }
            root = root.child(hdr);
        }
        root = root.child(stage);
        if let Some(vm) = visual_map_row {
            root = root.child(vm);
        }
        self.after.into_iter().fold(root, |el, f| f(el))
    }
}

impl ElementMethods for HeatmapChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for HeatmapChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

fn hit_test_heatmap(layout: &HeatmapLayout, pt: [f32; 2]) -> Option<(usize, usize)> {
    if !layout.plot.contains(pt) {
        return None;
    }
    let step_x = (layout.cell_w + layout.gap).max(1.0);
    let step_y = (layout.cell_h + layout.gap).max(1.0);
    let col = ((pt[0] - layout.plot.x) / step_x).floor() as usize;
    let row = ((pt[1] - layout.plot.y) / step_y).floor() as usize;
    if col < layout.cols && row < layout.rows && layout.cells.iter().any(|c| c.col == col && c.row == row) {
        Some((col, row))
    } else {
        None
    }
}

/// 将热力图导出为标准矢量 SVG 文档。
pub fn export_heatmap_svg(
    layout: &HeatmapLayout,
    x_labels: &[String],
    y_labels: &[String],
    cs: &ColorScale,
    pal: &ChartPalette,
) -> String {
    let mut svg = SvgBuilder::new(layout.canvas_size[0], layout.canvas_size[1], Some(pal.surface));
    for (r, lbl) in y_labels.iter().enumerate() {
        if r >= layout.rows {
            break;
        }
        let cy = layout.plot.y + (r as f32) * (layout.cell_h + layout.gap) + layout.cell_h * 0.5;
        svg.text(layout.plot.x - 8.0, cy, lbl, pal.tick_font_size, 400, pal.label, "end");
    }
    for (c, lbl) in x_labels.iter().enumerate() {
        if c >= layout.cols {
            break;
        }
        let cx = layout.plot.x + (c as f32) * (layout.cell_w + layout.gap) + layout.cell_w * 0.5;
        svg.text(cx, layout.plot.bottom() + 14.0, lbl, pal.tick_font_size, 400, pal.label, "middle");
    }
    let cr = (pal.bar_radius * 0.75).min(layout.cell_w.min(layout.cell_h) * 0.35);
    for rc in &layout.cells {
        let col = cs.sample_value(rc.value, layout.domain);
        svg.fill_rect(rc.x, rc.y, rc.width, rc.height, cr, col);
    }
    svg.finish()
}
