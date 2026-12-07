//! 图表排版与坐标求解引擎：
//! - 直角坐标系排版（[`CartesianLayout`]）：自动推导单/双 Y 轴、类目/数值/时间/对数比例尺、智能防重叠刻度步长与四边留白；
//! - 饼图 / 环形图排版（[`PieLayout`]）：扇区角度、占比与左右双列防碰撞外部引导线布局。

use std::f32::consts::{FRAC_PI_2, TAU};

use crate::data::{AxisOptions, AxisKind, PieSlice, Series, SeriesKind, StackedSpan, YAxisSlot, compute_stacked_spans};
use crate::scale::{AxisTick, BandScale, LinearScale, LogScale, TimeScale, format_compact_number, format_timestamp};

/// 绘图区在画布中的逻辑像素矩形。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlotRect {
    /// 左边 X 坐标。
    pub x: f32,
    /// 顶边 Y 坐标。
    pub y: f32,
    /// 绘图区宽度。
    pub width: f32,
    /// 绘图区高度。
    pub height: f32,
}

impl PlotRect {
    /// 右边 X 坐标。
    #[inline]
    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    /// 底边 Y 坐标。
    #[inline]
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    /// 判断局部坐标点是否落在绘图区内部。
    #[inline]
    pub fn contains(&self, p: [f32; 2]) -> bool {
        p[0] >= self.x && p[0] <= self.right() && p[1] >= self.y && p[1] <= self.bottom()
    }
}

/// 已求解的横轴或纵轴比例尺抽象，供自定义叠加层与无头交互直接换算坐标。
#[derive(Clone, Debug, PartialEq)]
pub enum ResolvedScale {
    /// 线性数值比例尺。
    Linear(LinearScale),
    /// 时间比例尺（Unix 秒）。
    Time(TimeScale),
    /// 对数比例尺。
    Log(LogScale),
    /// 离散类目带状比例尺。
    Band(BandScale),
}

impl ResolvedScale {
    /// 数据值映射到像素坐标（类目轴接收类目序号 `0.0, 1.0, ...` 并映射到类目带中心）。
    #[inline]
    pub fn map(&self, value: f64) -> f32 {
        match self {
            Self::Linear(s) => s.map(value),
            Self::Time(s) => s.map(value),
            Self::Log(s) => s.map(value),
            Self::Band(s) => {
                if s.count == 0 {
                    s.range.0
                } else {
                    // 按步距线性外推：缩放视口外的类目自然映射到绘图区之外并被裁剪，避免堆叠在首尾两根上
                    s.band_center(0) + s.step() * (value as f32)
                }
            }
        }
    }

    /// 像素坐标反算回数据值。
    #[inline]
    pub fn invert(&self, px: f32) -> f64 {
        match self {
            Self::Linear(s) => s.invert(px),
            Self::Time(s) => s.invert(px),
            Self::Log(s) => s.invert(px),
            Self::Band(s) => s.nearest_index(px).unwrap_or(0) as f64,
        }
    }

    /// 当前比例尺可见的数据区间 `(min, max)`。
    pub fn domain(&self) -> (f64, f64) {
        match self {
            Self::Linear(s) => s.domain,
            Self::Time(s) => s.domain,
            Self::Log(s) => s.domain,
            Self::Band(s) => (0.0, s.count.saturating_sub(1) as f64),
        }
    }
}

/// 直角坐标系图表的完整排版解（公开给第 3 层自定义叠加绘制与交互命中）。
#[derive(Clone, Debug)]
pub struct CartesianLayout {
    /// 整个画布的逻辑像素宽高。
    pub canvas_size: [f32; 2],
    /// 绘图区矩形（扣除四边坐标轴与标题留白后）。
    pub plot: PlotRect,
    /// 是否为横向条形模式（类目在 Y 轴、数值在 X 轴）。
    pub horizontal: bool,
    /// 原始完整横轴数据范围（未缩放前的 `[0..1]` 基准）。
    pub full_x_domain: (f64, f64),
    /// 当前可视横轴比例尺（含缩放与平移）。
    pub x_scale: ResolvedScale,
    /// 主纵轴比例尺（左侧）。
    pub y_left_scale: ResolvedScale,
    /// 次纵轴比例尺（右侧，仅当有系列绑定右轴或右轴显式配置时存在）。
    pub y_right_scale: Option<ResolvedScale>,
    /// 横轴刻度列表。
    pub x_ticks: Vec<AxisTick>,
    /// 主纵轴刻度列表。
    pub y_left_ticks: Vec<AxisTick>,
    /// 次纵轴刻度列表。
    pub y_right_ticks: Vec<AxisTick>,
    /// 横轴刻度文字防重叠抽稀步长（`1` 表示全显示，`2` 表示隔一个显示一个）。
    pub x_label_step: usize,
    /// 预先算好的各系列堆叠区间表。
    pub stacked: Vec<Vec<StackedSpan>>,
    /// 若横轴为类目轴，保存当前可见起始类目索引偏移（供缩放类目轴使用）。
    pub category_offset: usize,
}

impl CartesianLayout {
    /// 将数据坐标 `(x, y)` 按指定纵轴映射到画布局部像素位置 `[px, py]`。
    #[inline]
    pub fn map_data(&self, x: f64, y: f64, y_axis: YAxisSlot) -> [f32; 2] {
        if self.horizontal {
            // 横向条形：数据 x 是类目序号（映射到纵轴 Band），数据 y 是数值（映射到横轴 Linear）
            let px = self.x_scale.map(y);
            let py = self.y_left_scale.map(x - self.category_offset as f64);
            [px, py]
        } else {
            let px = match &self.x_scale {
                ResolvedScale::Band(_) => self.x_scale.map(x - self.category_offset as f64),
                _ => self.x_scale.map(x),
            };
            let py = match y_axis {
                YAxisSlot::Left => self.y_left_scale.map(y),
                YAxisSlot::Right => self.y_right_scale.as_ref().unwrap_or(&self.y_left_scale).map(y),
            };
            [px, py]
        }
    }

    /// 获取给定纵轴的零基线像素位置（钳制在绘图区内，供柱图与面积图使用）。
    #[inline]
    pub fn baseline_px(&self, y_axis: YAxisSlot) -> f32 {
        if self.horizontal {
            self.x_scale.map(0.0).clamp(self.plot.x, self.plot.right())
        } else {
            let scale = match y_axis {
                YAxisSlot::Left => &self.y_left_scale,
                YAxisSlot::Right => self.y_right_scale.as_ref().unwrap_or(&self.y_left_scale),
            };
            scale.map(0.0).clamp(self.plot.y, self.plot.bottom())
        }
    }

    /// 根据画布局部像素位置反算对应的主轴数据坐标（横向模式为类目序号，纵向模式为 X 值）。
    #[inline]
    pub fn invert_primary(&self, pos: [f32; 2]) -> f64 {
        if self.horizontal {
            self.y_left_scale.invert(pos[1]) + self.category_offset as f64
        } else {
            match &self.x_scale {
                ResolvedScale::Band(_) => self.x_scale.invert(pos[0]) + self.category_offset as f64,
                _ => self.x_scale.invert(pos[0]),
            }
        }
    }

    /// 格式化横轴（或类目轴）读数，用于 Tooltip 标题。
    pub fn format_primary_value(&self, value: f64, x_axis: &AxisOptions) -> String {
        if let Some(fmt) = &x_axis.formatter {
            return fmt(value);
        }
        match &x_axis.kind {
            AxisKind::Category(labels) => {
                let idx = value.round().clamp(0.0, labels.len().saturating_sub(1) as f64) as usize;
                labels.get(idx).cloned().unwrap_or_else(|| format!("#{}", idx + 1))
            }
            AxisKind::Time => {
                let (lo, hi) = self.x_scale.domain();
                format_timestamp(value, (hi - lo).abs().max(1.0))
            }
            AxisKind::Number | AxisKind::Log => format_compact_number(value),
        }
    }
}

/// 求解直角坐标系布局、比例尺、刻度与防重叠抽稀步长。
/// `measure_text` 传入文本宽度估算或真实 `Canvas::text_metrics` 回调，保证不同字号与 CJK 字符精准留白。
pub fn solve_cartesian(
    canvas_size: [f32; 2],
    series: &[Series],
    visible: &[bool],
    x_axis: &AxisOptions,
    y_left: &AxisOptions,
    y_right: Option<&AxisOptions>,
    horizontal: bool,
    zoom: [f64; 2],
    tick_font_size: f32,
    measure_width: impl Fn(&str) -> f32,
) -> CartesianLayout {
    let [w, h] = [canvas_size[0].max(80.0), canvas_size[1].max(60.0)];
    let stacked = compute_stacked_spans(series, visible);
    let has_bar = series.iter().enumerate().any(|(i, s)| visible.get(i).copied().unwrap_or(true) && s.kind == SeriesKind::Bar);
    let has_wide_band = series.iter().enumerate().any(|(i, s)| {
        visible.get(i).copied().unwrap_or(true)
            && matches!(s.kind, SeriesKind::Bar | SeriesKind::Candlestick | SeriesKind::BoxPlot)
    });
    let has_right = y_right.is_some()
        || series
            .iter()
            .enumerate()
            .any(|(i, s)| visible.get(i).copied().unwrap_or(true) && s.y_axis == YAxisSlot::Right);

    let zoom_lo = zoom[0].clamp(0.0, 0.99);
    let zoom_hi = zoom[1].clamp((zoom_lo + 0.01).min(1.0), 1.0);

    // 1. 推导原始 X 范围（类目数或连续 X 极值）
    let (full_x_min, full_x_max, cat_labels) = resolve_x_domain(series, x_axis);
    let full_x_domain = (full_x_min, full_x_max);

    // 应用缩放窗口到 X（横向模式下缩放作用于类目或数值，这里统一作用于主索引轴）
    let (vis_x_lo, vis_x_hi, cat_offset, vis_cats) = if let Some(labels) = &cat_labels {
        let total = labels.len();
        if total == 0 {
            (0.0, 1.0, 0, Vec::new())
        } else {
            let start = ((zoom_lo * total as f64).floor() as usize).min(total.saturating_sub(1));
            let end = ((zoom_hi * total as f64).ceil() as usize).clamp(start + 1, total);
            (start as f64, (end.saturating_sub(1)) as f64, start, labels[start..end].to_vec())
        }
    } else {
        let span = (full_x_max - full_x_min).max(1e-9);
        (full_x_min + span * zoom_lo, full_x_min + span * zoom_hi, 0, Vec::new())
    };

    // 2. 推导左右 Y 轴数据范围（只看可见系列且位于当前 X 可见窗口内的点，让缩放时 Y 轴自动聚焦！）
    let (yl_min, yl_max) = resolve_y_domain(series, visible, &stacked, YAxisSlot::Left, y_left, has_bar, vis_x_lo, vis_x_hi);
    let yr_domain = if has_right && !horizontal {
        let cfg = y_right.cloned().unwrap_or_else(|| AxisOptions::number().show_grid(false));
        Some((resolve_y_domain(series, visible, &stacked, YAxisSlot::Right, &cfg, has_bar, vis_x_lo, vis_x_hi), cfg))
    } else {
        None
    };

    // 3. 预生成 Y 刻度用于测量左边距 / 右边距（精准容纳最长数字标签与轴标题）
    let pre_yl_scale = build_numeric_scale((yl_min, yl_max), (100.0, 0.0), y_left, has_bar);
    let pre_yl_ticks = build_axis_ticks(&pre_yl_scale, y_left, &[]);
    let pre_yr_ticks = yr_domain.as_ref().map(|(dom, cfg)| {
        let sc = build_numeric_scale(*dom, (100.0, 0.0), cfg, has_bar);
        build_axis_ticks(&sc, cfg, &[])
    });

    let has_y_title = !horizontal && (y_left.title.is_some() || yr_domain.as_ref().is_some_and(|(_, c)| c.title.is_some()));
    let top_pad = if has_y_title { (tick_font_size + 18.0).max(28.0) } else { 12.0 };
    let bottom_pad = if horizontal {
        if x_axis.visible { tick_font_size + 18.0 + if x_axis.title.is_some() { 18.0 } else { 0.0 } } else { 10.0 }
    } else if x_axis.visible {
        tick_font_size + 16.0 + if x_axis.title.is_some() { 18.0 } else { 0.0 }
    } else {
        10.0
    };

    let left_pad = if horizontal {
        if x_axis.visible {
            let max_w = vis_cats.iter().map(|s| measure_width(s)).fold(24.0_f32, f32::max);
            (max_w + 14.0).clamp(36.0, (w * 0.34).max(48.0))
        } else {
            12.0
        }
    } else if y_left.visible {
        let max_w = pre_yl_ticks.iter().map(|t| measure_width(&t.label)).fold(22.0_f32, f32::max);
        (max_w + 14.0).clamp(36.0, (w * 0.28).max(48.0))
    } else {
        12.0
    };

    let right_pad = if let (Some(ticks), Some((_, cfg))) = (&pre_yr_ticks, &yr_domain) {
        if cfg.visible {
            let max_w = ticks.iter().map(|t| measure_width(&t.label)).fold(22.0_f32, f32::max);
            (max_w + 14.0).clamp(36.0, (w * 0.25).max(48.0))
        } else {
            14.0
        }
    } else {
        14.0
    };

    let plot = PlotRect {
        x: left_pad,
        y: top_pad,
        width: (w - left_pad - right_pad).max(32.0),
        height: (h - top_pad - bottom_pad).max(32.0),
    };

    // 4. 在真实绘图区尺寸上生成最终比例尺与刻度
    let (x_scale, y_left_scale, y_right_scale, x_ticks, y_left_ticks, y_right_ticks) = if horizontal {
        let val_scale = build_numeric_scale((yl_min, yl_max), (plot.x, plot.right()), y_left, has_bar);
        let cat_count = vis_cats.len().max(1);
        let cat_scale = ResolvedScale::Band(BandScale::new(cat_count, (plot.y, plot.bottom()), 0.26, 0.16));
        let xt = build_axis_ticks(&val_scale, y_left, &[]);
        let yt = vis_cats
            .iter()
            .enumerate()
            .map(|(i, label)| AxisTick { value: i as f64, label: label.clone() })
            .collect();
        (val_scale, cat_scale, None, xt, yt, Vec::new())
    } else {
        let xs = match &x_axis.kind {
            AxisKind::Category(_) => {
                let count = vis_cats.len().max(1);
                let (pi, po) = if has_wide_band { (0.26, 0.18) } else { (0.0, 0.5) };
                ResolvedScale::Band(BandScale::new(count, (plot.x, plot.right()), pi, po))
            }
            AxisKind::Time => ResolvedScale::Time(TimeScale::new((vis_x_lo, vis_x_hi), (plot.x, plot.right()))),
            AxisKind::Log => ResolvedScale::Log(LogScale::new((vis_x_lo, vis_x_hi), (plot.x, plot.right()), 10.0)),
            AxisKind::Number => ResolvedScale::Linear(LinearScale::new((vis_x_lo, vis_x_hi), (plot.x, plot.right()))),
        };
        let yls = build_numeric_scale((yl_min, yl_max), (plot.bottom(), plot.y), y_left, has_bar);
        let yrs = yr_domain
            .as_ref()
            .map(|(dom, cfg)| build_numeric_scale(*dom, (plot.bottom(), plot.y), cfg, has_bar));

        let xt = build_axis_ticks(&xs, x_axis, &vis_cats);
        let ylt = build_axis_ticks(&yls, y_left, &[]);
        let yrt = match (&yrs, &yr_domain) {
            (Some(s), Some((_, cfg))) => build_axis_ticks(s, cfg, &[]),
            _ => Vec::new(),
        };
        (xs, yls, yrs, xt, ylt, yrt)
    };

    // 5. 计算横轴刻度文字防重叠抽稀步长
    let x_label_step = compute_label_step(&x_ticks, plot.width, &measure_width);

    CartesianLayout {
        canvas_size: [w, h],
        plot,
        horizontal,
        full_x_domain,
        x_scale,
        y_left_scale,
        y_right_scale,
        x_ticks,
        y_left_ticks,
        y_right_ticks,
        x_label_step,
        stacked,
        category_offset: cat_offset,
    }
}

fn resolve_x_domain(series: &[Series], x_axis: &AxisOptions) -> (f64, f64, Option<Vec<String>>) {
    if let AxisKind::Category(labels) = &x_axis.kind {
        let max_len = labels.len().max(series.iter().map(Series::item_count).max().unwrap_or(0));
        let full_labels: Vec<String> = if labels.len() >= max_len {
            labels.clone()
        } else {
            (0..max_len).map(|i| labels.get(i).cloned().unwrap_or_else(|| format!("{}", i + 1))).collect()
        };
        return (0.0, full_labels.len().saturating_sub(1) as f64, Some(full_labels));
    }

    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for s in series {
        for p in &s.points {
            if p.x.is_finite() {
                lo = lo.min(p.x);
                hi = hi.max(p.x);
            }
        }
        for c in &s.ohlc {
            if c.x.is_finite() {
                lo = lo.min(c.x);
                hi = hi.max(c.x);
            }
        }
        for b in &s.boxplots {
            if b.x.is_finite() {
                lo = lo.min(b.x);
                hi = hi.max(b.x);
            }
        }
    }
    if !lo.is_finite() || !hi.is_finite() {
        lo = 0.0;
        hi = 1.0;
    }
    if let Some(m) = x_axis.min {
        lo = m;
    }
    if let Some(m) = x_axis.max {
        hi = m;
    }
    (lo, hi, None)
}

fn resolve_y_domain(
    series: &[Series],
    visible: &[bool],
    stacked: &[Vec<StackedSpan>],
    slot: YAxisSlot,
    cfg: &AxisOptions,
    has_bar: bool,
    vis_x_lo: f64,
    vis_x_hi: f64,
) -> (f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    let mut is_percent = false;

    for (si, s) in series.iter().enumerate() {
        if !visible.get(si).copied().unwrap_or(true) || s.y_axis != slot {
            continue;
        }
        if s.stack.is_percent() {
            is_percent = true;
        }
        match s.kind {
            SeriesKind::Candlestick => {
                for c in &s.ohlc {
                    if !c.is_valid() || c.x < vis_x_lo - 1e-9 || c.x > vis_x_hi + 1e-9 {
                        continue;
                    }
                    lo = lo.min(c.low);
                    hi = hi.max(c.high);
                }
            }
            SeriesKind::BoxPlot => {
                for b in &s.boxplots {
                    if !b.is_valid() || b.x < vis_x_lo - 1e-9 || b.x > vis_x_hi + 1e-9 {
                        continue;
                    }
                    lo = lo.min(b.min);
                    hi = hi.max(b.max);
                    for &out in &b.outliers {
                        if out.is_finite() {
                            lo = lo.min(out);
                            hi = hi.max(out);
                        }
                    }
                }
            }
            _ => {
                let spans = &stacked[si];
                for (pi, p) in s.points.iter().enumerate() {
                    if !p.is_valid() {
                        continue;
                    }
                    if p.x < vis_x_lo - 1e-9 || p.x > vis_x_hi + 1e-9 {
                        continue;
                    }
                    let sp = spans[pi];
                    if sp.top.is_finite() {
                        if !matches!(s.stack, crate::data::StackMode::None) || matches!(s.kind, SeriesKind::Bar | SeriesKind::Area) {
                            lo = lo.min(sp.base).min(sp.top);
                            hi = hi.max(sp.base).max(sp.top);
                        } else {
                            lo = lo.min(sp.top);
                            hi = hi.max(sp.top);
                        }
                    }
                }
            }
        }
    }

    if is_percent && lo.is_finite() {
        lo = lo.min(0.0);
        hi = hi.max(100.0);
    }
    if !lo.is_finite() || !hi.is_finite() {
        lo = 0.0;
        hi = 100.0;
    }
    if cfg.include_zero || has_bar {
        lo = lo.min(0.0);
        hi = hi.max(0.0);
    }
    if let Some(m) = cfg.min {
        lo = m;
    }
    if let Some(m) = cfg.max {
        hi = m;
    }
    (lo, hi)
}

fn build_numeric_scale(domain: (f64, f64), range: (f32, f32), cfg: &AxisOptions, has_bar: bool) -> ResolvedScale {
    match cfg.kind {
        AxisKind::Log => ResolvedScale::Log(LogScale::new(domain, range, 10.0)),
        AxisKind::Time => ResolvedScale::Time(TimeScale::new(domain, range)),
        AxisKind::Number | AxisKind::Category(_) => {
            let base = LinearScale::new(domain, range);
            if cfg.min.is_some() && cfg.max.is_some() {
                ResolvedScale::Linear(base)
            } else {
                let mut nice = base.nice(cfg.tick_count, cfg.include_zero || has_bar);
                if let Some(m) = cfg.min {
                    nice.domain.0 = m;
                }
                if let Some(m) = cfg.max {
                    nice.domain.1 = m;
                }
                ResolvedScale::Linear(nice)
            }
        }
    }
}

fn build_axis_ticks(scale: &ResolvedScale, cfg: &AxisOptions, vis_cats: &[String]) -> Vec<AxisTick> {
    let mut ticks = match scale {
        ResolvedScale::Linear(s) => s.ticks(cfg.tick_count),
        ResolvedScale::Time(s) => s.ticks(cfg.tick_count),
        ResolvedScale::Log(s) => s.ticks(),
        ResolvedScale::Band(_) => vis_cats
            .iter()
            .enumerate()
            .map(|(i, label)| AxisTick { value: i as f64, label: label.clone() })
            .collect(),
    };
    if let Some(fmt) = &cfg.formatter {
        for t in &mut ticks {
            t.label = fmt(t.value);
        }
    }
    ticks
}

/// 根据最长标签真实像素宽度与可用轴宽，计算避免刻度文字相互覆盖的最小步长。
fn compute_label_step(ticks: &[AxisTick], available_width: f32, measure_width: &impl Fn(&str) -> f32) -> usize {
    if ticks.len() <= 2 || available_width <= 1.0 {
        return 1;
    }
    let max_label_w = ticks.iter().map(|t| measure_width(&t.label)).fold(16.0_f32, f32::max);
    let slot_w = max_label_w + 14.0;
    let max_labels = (available_width / slot_w).floor().max(2.0) as usize;
    if ticks.len() <= max_labels {
        1
    } else {
        ticks.len().div_ceil(max_labels).max(1)
    }
}

// ── 饼图 / 环形图排版与引导线防撞避让 ──────────────────────────────────────

/// 饼/环形图单个扇区的几何与标注布局解。
#[derive(Clone, Debug, PartialEq)]
pub struct PieSectorLayout {
    /// 对应原始切片索引。
    pub index: usize,
    /// 起始弧度（`-PI/2` 为正上方 12 点钟，顺时针递增）。
    pub start_angle: f32,
    /// 结束弧度。
    pub end_angle: f32,
    /// 扇区中线弧度。
    pub mid_angle: f32,
    /// 占比（`0.0..=1.0`）。
    pub ratio: f32,
    /// 引导线起点（外圆边缘）。
    pub anchor: [f32; 2],
    /// 引导线拐点（向外延伸后）。
    pub elbow: [f32; 2],
    /// 标签文字终点坐标（右侧标签左对齐、左侧标签右对齐）。
    pub label_pos: [f32; 2],
    /// 标签位于圆心右侧（`true`）还是左侧（`false`）。
    pub on_right: bool,
    /// 是否显示外部标签（极小画布或占比过小时可隐藏）。
    pub show_label: bool,
}

/// 饼图 / 环形图完整布局解。
#[derive(Clone, Debug, PartialEq)]
pub struct PieLayout {
    /// 圆心坐标 `[cx, cy]`。
    pub center: [f32; 2],
    /// 外半径。
    pub outer_radius: f32,
    /// 内半径（实心饼图为 `0.0`，环形图 > 0）。
    pub inner_radius: f32,
    /// 所有可见切片的数值总和。
    pub total: f64,
    /// 各可见扇区布局。
    pub sectors: Vec<PieSectorLayout>,
}

/// 求解饼图 / 环形图几何与左右双列防碰撞引导线布局。
pub fn solve_pie(
    canvas_size: [f32; 2],
    slices: &[PieSlice],
    visible: &[bool],
    inner_ratio: f32,
    pad_angle: f32,
    show_labels: bool,
    label_height: f32,
) -> PieLayout {
    let [w, h] = [canvas_size[0].max(60.0), canvas_size[1].max(60.0)];
    let cx = w * 0.5;
    let cy = h * 0.5;

    let labels_on = show_labels && w >= 260.0;
    let label_margin = if labels_on { (w * 0.25).clamp(72.0, 148.0) } else { 14.0 };
    let avail_w = (w - label_margin * 2.0).max(40.0);
    // 开启外部引导线时为上下极区预留充足呼吸高度，让 12 点 / 6 点方向的小扇区有自然向外伸展的空间
    let avail_h = if labels_on { (h - 60.0).max(40.0) } else { (h - 28.0).max(40.0) };
    let outer_radius = (avail_w.min(avail_h) * 0.5).max(16.0);
    let inner_radius = outer_radius * inner_ratio.clamp(0.0, 0.88);
    let radial_gap = (outer_radius * 0.16).clamp(13.0, 18.0);
    let elbow_r = outer_radius + radial_gap;
    let horiz_min = (outer_radius * 0.15).clamp(12.0, 20.0);

    let active: Vec<(usize, f64)> = slices
        .iter()
        .enumerate()
        .filter(|(i, s)| visible.get(*i).copied().unwrap_or(true) && s.value.is_finite() && s.value > 0.0)
        .map(|(i, s)| (i, s.value))
        .collect();
    let total: f64 = active.iter().map(|(_, v)| *v).sum();

    if total <= 1e-12 || active.is_empty() {
        return PieLayout { center: [cx, cy], outer_radius, inner_radius, total: 0.0, sectors: Vec::new() };
    }

    let gap = if active.len() > 1 { pad_angle.clamp(0.0, 0.08) } else { 0.0 };
    let mut cursor = -FRAC_PI_2;
    let mut sectors = Vec::with_capacity(active.len());

    for (index, val) in active {
        let ratio = (val / total) as f32;
        let raw_sweep = ratio * TAU;
        let half_gap = (gap * 0.5).min(raw_sweep * 0.35);
        let start_angle = cursor + half_gap;
        let end_angle = (cursor + raw_sweep - half_gap).max(start_angle + 0.002);
        let mid_angle = (start_angle + end_angle) * 0.5;
        cursor += raw_sweep;

        let (sin_m, cos_m) = mid_angle.sin_cos();
        let on_right = cos_m >= 0.0;
        let anchor = [cx + outer_radius * cos_m, cy + outer_radius * sin_m];
        let elbow = [cx + elbow_r * cos_m, cy + elbow_r * sin_m];
        let label_x = if on_right { (cx + elbow_r + horiz_min).min(w - 8.0) } else { (cx - elbow_r - horiz_min).max(8.0) };
        let show = labels_on && ratio >= 0.025;

        sectors.push(PieSectorLayout {
            index,
            start_angle,
            end_angle,
            mid_angle,
            ratio,
            anchor,
            elbow,
            label_pos: [label_x, elbow[1]],
            on_right,
            show_label: show,
        });
    }

    // 对左右两侧的引导线标签分别做双向居中碰撞避让，并重算严格位于外清距圆与切线外侧的拐点坐标
    let min_gap = (label_height + 3.0).max(15.0);
    let min_y = 10.0;
    let max_y = (h - 10.0).max(min_y + min_gap);
    relax_side_labels(&mut sectors, true, cx, cy, outer_radius, elbow_r, min_gap, min_y, max_y);
    relax_side_labels(&mut sectors, false, cx, cy, outer_radius, elbow_r, min_gap, min_y, max_y);

    PieLayout { center: [cx, cy], outer_radius, inner_radius, total, sectors }
}

fn relax_side_labels(
    sectors: &mut [PieSectorLayout],
    right: bool,
    cx: f32,
    cy: f32,
    outer_radius: f32,
    elbow_r: f32,
    min_gap: f32,
    min_y: f32,
    max_y: f32,
) {
    let mut indices: Vec<usize> = sectors
        .iter()
        .enumerate()
        .filter(|(_, s)| s.show_label && s.on_right == right)
        .map(|(i, _)| i)
        .collect();
    if indices.is_empty() {
        return;
    }
    indices.sort_by(|&a, &b| sectors[a].label_pos[1].total_cmp(&sectors[b].label_pos[1]));

    // 双向簇居中避让（Pool-Adjacent-Violators）：拥挤标签同时向顶底留白对称散开，不再把顶部小扇区硬压回饼内
    struct Cluster {
        start: usize,
        count: usize,
        sum_y: f32,
        center: f32,
    }
    impl Cluster {
        fn top(&self, gap: f32) -> f32 {
            self.center - ((self.count.saturating_sub(1)) as f32) * 0.5 * gap
        }
        fn bottom(&self, gap: f32) -> f32 {
            self.center + ((self.count.saturating_sub(1)) as f32) * 0.5 * gap
        }
        fn clamp(&mut self, gap: f32, lo: f32, hi: f32) {
            let half = ((self.count.saturating_sub(1)) as f32) * 0.5 * gap;
            let min_c = lo + half;
            let max_c = hi - half;
            if min_c <= max_c {
                self.center = self.center.clamp(min_c, max_c);
            } else {
                self.center = (lo + hi) * 0.5;
            }
        }
    }

    let mut stack: Vec<Cluster> = Vec::with_capacity(indices.len());
    for (k, &si) in indices.iter().enumerate() {
        let ty = sectors[si].label_pos[1].clamp(min_y, max_y);
        let mut cur = Cluster { start: k, count: 1, sum_y: ty, center: ty };
        while let Some(prev) = stack.last() {
            if cur.top(min_gap) < prev.bottom(min_gap) + min_gap - 0.01 {
                let prev = stack.pop().unwrap();
                let count = prev.count + cur.count;
                let sum_y = prev.sum_y + cur.sum_y;
                cur = Cluster { start: prev.start, count, sum_y, center: sum_y / (count as f32) };
                cur.clamp(min_gap, min_y, max_y);
            } else {
                break;
            }
        }
        stack.push(cur);
    }

    let mut ys = vec![0.0_f32; indices.len()];
    for cl in stack {
        let top = cl.top(min_gap);
        for j in 0..cl.count {
            ys[cl.start + j] = (top + (j as f32) * min_gap).clamp(min_y, max_y);
        }
    }

    // 根据避让后的最终 Y，将拐点严格约束在外清距圆（elbow_r）与切线外侧半平面外，彻底杜绝引导线折回切入扇区
    let r_tan = outer_radius + (elbow_r - outer_radius) * 0.6;
    for (k, &si) in indices.iter().enumerate() {
        let y = ys[k];
        let dy = y - cy;
        let (sin_m, cos_m) = sectors[si].mid_angle.sin_cos();
        let label_x = sectors[si].label_pos[0];

        let dx_circ = if dy.abs() < elbow_r { (elbow_r * elbow_r - dy * dy).sqrt() } else { 0.0 };
        let nat_x = cx + elbow_r * cos_m;

        let elbow_x = if right {
            let mut ex = nat_x.max(cx + dx_circ);
            if cos_m > 0.18 {
                let tan_dx = ((r_tan - dy * sin_m) / cos_m).max(0.0);
                ex = ex.max(cx + tan_dx);
            }
            ex.min(label_x - 8.0)
        } else {
            let mut ex = nat_x.min(cx - dx_circ);
            if cos_m < -0.18 {
                let tan_dx = ((r_tan - dy * sin_m) / cos_m).min(0.0);
                ex = ex.min(cx + tan_dx);
            }
            ex.max(label_x + 8.0)
        };

        sectors[si].label_pos[1] = y;
        sectors[si].elbow = [elbow_x, y];
    }
}
