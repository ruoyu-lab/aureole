//! 瀑布图视图（[`WaterfallChart`]）：
//! - 支持期初（`Start`）、正负增量（`Delta`，自动套用涨跌语义色）、小计（`Subtotal`）与总计（`Total`）；
//! - 自动求解累积阶梯基线与相邻柱顶/底之间的水平虚线连接桥；
//! - 柱顶/柱底自动标注清晰增减数值（`+42` / `-18` / `156`）+ 120Hz 左→右波浪入场 + 滑行浮卡 + 矢量 SVG 导出。

use std::cell::RefCell;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::palette as theme_palette;
use aureole::{
    Canvas, CanvasTextStyle, Cursor, ElementMethods, Key, KeyEvent, NamedKey, PointerEvent, Rect, Role, Stroke, View,
    canvas, effect, memo, signal, untracked,
};

use crate::anim::{AnimLoop, MountIntro, brighten, clock_secs, ease_out_cubic, exp_approach, stagger_by_ratio};
use crate::curve::rounded_bar_path;
use crate::export::SvgBuilder;
use crate::layout::PlotRect;
use crate::parts::{self, ChartPalette};
use crate::scale::{AxisTick, BandScale, LinearScale, format_compact_number, format_precise_number};
use crate::state::{ChartHover, ChartHoverItem, WaterfallState};
use crate::tooltip::{TooltipViewFn, build_tooltip_layer};

/// 瀑布图自定义画布叠加层回调（第 3 层扩展接口）。
pub type WaterfallOverlayDrawFn = Rc<dyn Fn(&mut Canvas, &WaterfallLayout)>;

type WaterfallSource = Rc<dyn Fn() -> Vec<WaterfallItem>>;
type WaterfallClickFn = Rc<dyn Fn(usize, &WaterfallBarLayout)>;

/// 瀑布图单柱业务类别。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WaterfallKind {
    /// 期初基准柱（从 `0` 起算并建立累积基准）。
    Start,
    /// 正增 / 负减变化柱（自上一项累计终点起跳，自动套用涨跌语义色）。
    #[default]
    Delta,
    /// 中途小计柱（从 `0` 到当前累计值）。
    Subtotal,
    /// 期末总计柱（从 `0` 到最终累计值）。
    Total,
}

/// 瀑布图单项财务/拆解数据。
#[derive(Clone, Debug, PartialEq)]
pub struct WaterfallItem {
    /// 类目名称（如 `"期初营收"`、`"新增订阅"`、`"硬件折旧"`、`"净利润"`）。
    pub name: String,
    /// 数值（`Subtotal` / `Total` 若为 `NaN` 则自动采用此前累积总和）。
    pub value: f64,
    /// 业务类型。
    pub kind: WaterfallKind,
    /// 可选显式颜色（`None` 时按类型与正负自动配色）。
    pub color: Option<Color>,
    /// 可选单位后缀（如 `"万"`）。
    pub unit: String,
}

impl WaterfallItem {
    /// 创建期初基准项。
    pub fn start(name: impl Into<String>, value: f64) -> Self {
        Self { name: name.into(), value, kind: WaterfallKind::Start, color: None, unit: String::new() }
    }

    /// 创建正增或负减变动项。
    pub fn delta(name: impl Into<String>, value: f64) -> Self {
        Self { name: name.into(), value, kind: WaterfallKind::Delta, color: None, unit: String::new() }
    }

    /// 创建自动汇总当前累计值的小计项。
    pub fn subtotal(name: impl Into<String>) -> Self {
        Self { name: name.into(), value: f64::NAN, kind: WaterfallKind::Subtotal, color: None, unit: String::new() }
    }

    /// 创建显式指定数值的小计项。
    pub fn subtotal_value(name: impl Into<String>, value: f64) -> Self {
        Self { name: name.into(), value, kind: WaterfallKind::Subtotal, color: None, unit: String::new() }
    }

    /// 创建自动汇总最终累计值的总计项。
    pub fn total(name: impl Into<String>) -> Self {
        Self { name: name.into(), value: f64::NAN, kind: WaterfallKind::Total, color: None, unit: String::new() }
    }

    /// 创建显式指定数值的总计项。
    pub fn total_value(name: impl Into<String>, value: f64) -> Self {
        Self { name: name.into(), value, kind: WaterfallKind::Total, color: None, unit: String::new() }
    }

    /// 指定自定义颜色。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// 设置单位后缀。
    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = unit.into();
        self
    }
}

/// 可转换为瀑布图数据源的类型（静态集合或响应式闭包）。
pub trait IntoWaterfallSource {
    /// 转换为内部统一数据源闭包。
    fn into_waterfall_source(self) -> WaterfallSource;
}

impl IntoWaterfallSource for Vec<WaterfallItem> {
    fn into_waterfall_source(self) -> WaterfallSource {
        let rc = Rc::new(self);
        Rc::new(move || (*rc).clone())
    }
}

impl<const N: usize> IntoWaterfallSource for [WaterfallItem; N] {
    fn into_waterfall_source(self) -> WaterfallSource {
        self.to_vec().into_waterfall_source()
    }
}

impl<F: Fn() -> Vec<WaterfallItem> + 'static> IntoWaterfallSource for F {
    fn into_waterfall_source(self) -> WaterfallSource {
        Rc::new(self)
    }
}

/// 瀑布图单根已求解柱体几何与累积数值。
#[derive(Clone, Debug, PartialEq)]
pub struct WaterfallBarLayout {
    /// 序号。
    pub index: usize,
    /// 类目名称。
    pub name: String,
    /// 类别。
    pub kind: WaterfallKind,
    /// 单位后缀。
    pub unit: String,
    /// 柱体起点数据值（`Start`/`Subtotal`/`Total` 为 `0.0`，`Delta` 为前序累计值）。
    pub base_value: f64,
    /// 柱体终点数据值（累计余额）。
    pub end_value: f64,
    /// 本项自身贡献值（对 `Delta` 为增减额，对汇总项为汇总值）。
    pub display_value: f64,
    /// 渲染颜色。
    pub color: Color,
    /// 柱体左上角 X。
    pub x: f32,
    /// 柱体顶边 Y（数值较大端像素位置）。
    pub y_top: f32,
    /// 柱体底边 Y（数值较小端像素位置）。
    pub y_bottom: f32,
    /// 柱体宽度。
    pub width: f32,
    /// 起点像素 Y（动画生长基线）。
    pub base_y: f32,
    /// 终点像素 Y（供连接桥衔接下一柱）。
    pub end_y: f32,
}

impl WaterfallBarLayout {
    /// 柱体几何中心 `[cx, cy]`。
    #[inline]
    pub fn center(&self) -> [f32; 2] {
        [self.x + self.width * 0.5, (self.y_top + self.y_bottom) * 0.5]
    }
}

/// 相邻瀑布柱之间的水平虚线连接桥。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaterfallBridge {
    /// 左端点 X（前柱右边缘）。
    pub x0: f32,
    /// 右端点 X（后柱左边缘）。
    pub x1: f32,
    /// 连接桥水平 Y 坐标。
    pub y: f32,
}

/// 瀑布图完整几何布局解（无界面求解结果）。
#[derive(Clone, Debug, PartialEq)]
pub struct WaterfallLayout {
    /// 画布逻辑尺寸 `[width, height]`。
    pub canvas_size: [f32; 2],
    /// 主绘图区矩形。
    pub plot: PlotRect,
    /// 纵轴比例尺。
    pub y_scale: LinearScale,
    /// 纵轴刻度列表。
    pub y_ticks: Vec<AxisTick>,
    /// 零基准线像素 Y。
    pub zero_y: f32,
    /// 全部已求解柱体。
    pub bars: Vec<WaterfallBarLayout>,
    /// 相邻柱间的水平连接桥列表。
    pub bridges: Vec<WaterfallBridge>,
}

impl WaterfallLayout {
    /// 命中检测：按指针水平列位快速命中对应瀑布柱。
    pub fn hit_test(&self, pt: [f32; 2]) -> Option<usize> {
        let [px, py] = pt;
        if !self.plot.contains([px, py]) {
            return None;
        }
        let mut best: Option<(usize, f32)> = None;
        for bar in &self.bars {
            let cx = bar.x + bar.width * 0.5;
            let dx = (px - cx).abs();
            if dx <= bar.width * 0.72 + 8.0 && best.is_none_or(|(_, d)| dx < d) {
                best = Some((bar.index, dx));
            }
        }
        best.map(|(i, _)| i)
    }
}

/// 求解瀑布图累积阶梯基线、柱体布局与水平连接桥。
pub fn solve_waterfall(
    canvas_size: [f32; 2],
    items: &[WaterfallItem],
    unit_fallback: &str,
    pal: &ChartPalette,
) -> WaterfallLayout {
    let w = canvas_size[0].max(80.0);
    let h = canvas_size[1].max(80.0);

    // 1. 先计算所有柱的累积区间，推导出合适纵轴值域与刻度标签宽度
    let mut running = 0.0_f64;
    let mut computed: Vec<(f64, f64, f64)> = Vec::with_capacity(items.len());
    let mut lo = 0.0_f64;
    let mut hi = 0.0_f64;

    for it in items {
        let (base, end, disp) = match it.kind {
            WaterfallKind::Start => {
                let v = if it.value.is_finite() { it.value } else { 0.0 };
                running = v;
                (0.0, v, v)
            }
            WaterfallKind::Delta => {
                let d = if it.value.is_finite() { it.value } else { 0.0 };
                let b = running;
                running += d;
                (b, running, d)
            }
            WaterfallKind::Subtotal | WaterfallKind::Total => {
                let v = if it.value.is_finite() { it.value } else { running };
                running = v;
                (0.0, v, v)
            }
        };
        lo = lo.min(base).min(end);
        hi = hi.max(base).max(end);
        computed.push((base, end, disp));
    }

    if (hi - lo).abs() <= 1e-9 {
        hi = lo + 100.0;
    }
    // 预留上下 9% 空间，确保柱顶/柱底数值文字绝不碰顶或压轴且纵轴充盈饱满
    let span = hi - lo;
    let padded_hi = hi + span * 0.09;
    let padded_lo = if lo < 0.0 { lo - span * 0.09 } else { 0.0 };

    let probe_scale = LinearScale::new((padded_lo, padded_hi), (h - 32.0, 22.0)).nice(6, true);
    let y_ticks = probe_scale.ticks(6);
    let max_tick_w = y_ticks
        .iter()
        .map(|t| estimate_text_width(&t.label, pal.tick_font_size))
        .fold(28.0_f32, f32::max);

    let left_pad = (max_tick_w + 16.0).clamp(40.0, 74.0);
    let right_pad = 14.0;
    let top_pad = 22.0;
    let bottom_pad = 30.0;
    let plot = PlotRect {
        x: left_pad,
        y: top_pad,
        width: (w - left_pad - right_pad).max(40.0),
        height: (h - top_pad - bottom_pad).max(40.0),
    };

    let y_scale = LinearScale::new(probe_scale.domain, (plot.bottom(), plot.y));
    let zero_y = y_scale.map(0.0).clamp(plot.y, plot.bottom());
    let n = items.len();
    if n == 0 {
        return WaterfallLayout {
            canvas_size: [w, h],
            plot,
            y_scale,
            y_ticks,
            zero_y,
            bars: Vec::new(),
            bridges: Vec::new(),
        };
    }

    let band = BandScale::new(n, (plot.x, plot.right()), 0.30, 0.20);
    let bw = band.band_width().clamp(10.0, 56.0);
    let mut bars = Vec::with_capacity(n);

    for (i, (it, &(base, end, disp))) in items.iter().zip(computed.iter()).enumerate() {
        let cx = band.band_center(i);
        let x = cx - bw * 0.5;
        let base_y = y_scale.map(base);
        let end_y = y_scale.map(end);
        let y_top = base_y.min(end_y);
        let y_bottom = base_y.max(end_y).max(y_top + 1.5);
        let color = it.color.unwrap_or_else(|| match it.kind {
            WaterfallKind::Start | WaterfallKind::Total => pal.color_at(0),
            WaterfallKind::Subtotal => {
                let [l, a, b, al] = pal.color_at(0).to_oklab();
                Color::from_oklab([(l + 0.08).clamp(0.25, 0.84), a * 0.88, b * 0.88, al])
            }
            WaterfallKind::Delta => {
                if disp >= 0.0 {
                    pal.bull
                } else {
                    pal.bear
                }
            }
        });
        let unit = if it.unit.is_empty() { unit_fallback.to_owned() } else { it.unit.clone() };
        bars.push(WaterfallBarLayout {
            index: i,
            name: it.name.clone(),
            kind: it.kind,
            unit,
            base_value: base,
            end_value: end,
            display_value: disp,
            color,
            x,
            y_top,
            y_bottom,
            width: bw,
            base_y,
            end_y,
        });
    }

    let mut bridges = Vec::with_capacity(n.saturating_sub(1));
    for pair in bars.windows(2) {
        let prev = &pair[0];
        let next = &pair[1];
        let bridge_y = prev.end_y;
        bridges.push(WaterfallBridge { x0: prev.x + prev.width, x1: next.x, y: bridge_y });
    }

    WaterfallLayout { canvas_size: [w, h], plot, y_scale, y_ticks, zero_y, bars, bridges }
}

/// 格式化瀑布柱顶/底的增减标注字符串。
fn format_waterfall_label(bar: &WaterfallBarLayout) -> String {
    let num = format_compact_number(bar.display_value.abs());
    match bar.kind {
        WaterfallKind::Delta => {
            if bar.display_value > 0.0 {
                format!("+{num}")
            } else if bar.display_value < 0.0 {
                format!("-{num}")
            } else {
                "0".to_owned()
            }
        }
        WaterfallKind::Start | WaterfallKind::Subtotal | WaterfallKind::Total => {
            if bar.display_value < 0.0 {
                format!("-{num}")
            } else {
                num
            }
        }
    }
}

/// 将瀑布图快照导出为纯矢量 SVG 文档字符串。
pub fn export_waterfall_svg(layout: &WaterfallLayout, show_connectors: bool, pal: &ChartPalette) -> String {
    let [w, h] = layout.canvas_size;
    let mut svg = SvgBuilder::new(w, h, Some(pal.surface));
    let plot = layout.plot;

    for tick in &layout.y_ticks {
        let y = layout.y_scale.map(tick.value);
        if y >= plot.y - 1.0 && y <= plot.bottom() + 1.0 {
            svg.line([plot.x, y], [plot.right(), y], 1.0, pal.grid, None);
            svg.text(plot.x - 8.0, y, &tick.label, pal.tick_font_size, 400, pal.label, "end");
        }
    }
    svg.line([plot.x, layout.zero_y], [plot.right(), layout.zero_y], 1.0, pal.axis, None);

    if show_connectors {
        for br in &layout.bridges {
            svg.line([br.x0, br.y], [br.x1, br.y], 1.0, pal.axis, Some([3.0, 3.0]));
        }
    }

    let r = pal.bar_radius.min(5.0);
    for bar in &layout.bars {
        let bh = (bar.y_bottom - bar.y_top).max(1.5);
        svg.fill_rect(bar.x, bar.y_top, bar.width, bh, r.min(bh * 0.4), bar.color);
        let lbl = format_waterfall_label(bar);
        let is_down = bar.kind == WaterfallKind::Delta && bar.display_value < 0.0;
        let ly = if is_down { bar.y_bottom + 10.0 } else { bar.y_top - 10.0 };
        svg.text(bar.x + bar.width * 0.5, ly, &lbl, pal.tick_font_size, 600, bar.color, "middle");
        svg.text(bar.x + bar.width * 0.5, plot.bottom() + 14.0, &bar.name, pal.tick_font_size, 400, pal.label, "middle");
    }

    svg.finish()
}

/// 创建瀑布图构建器。
pub fn waterfall_chart(items: impl IntoWaterfallSource) -> WaterfallChart {
    WaterfallChart::new(items)
}

/// 瀑布图组件：用于财务利润拆解、现金流增减桥接、预算差异与阶段累计变化分析。
pub struct WaterfallChart {
    source: WaterfallSource,
    title: Option<String>,
    subtitle: Option<String>,
    unit: String,
    show_connectors: bool,
    show_values: bool,
    state: Option<WaterfallState>,
    palette: Option<ChartPalette>,
    animated: bool,
    interactive: bool,
    tooltip_view: Option<TooltipViewFn>,
    overlay_draw: Option<WaterfallOverlayDrawFn>,
    on_click: Option<WaterfallClickFn>,
    root_style: Style,
    tooltip_style: Style,
    empty_text: String,
    aria_label: Option<String>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

impl WaterfallChart {
    /// 创建瀑布图构建器。
    pub fn new(items: impl IntoWaterfallSource) -> Self {
        Self {
            source: items.into_waterfall_source(),
            title: None,
            subtitle: None,
            unit: String::new(),
            show_connectors: true,
            show_values: true,
            state: None,
            palette: None,
            animated: true,
            interactive: true,
            tooltip_view: None,
            overlay_draw: None,
            on_click: None,
            root_style: Style::new(),
            tooltip_style: Style::new(),
            empty_text: "暂无瀑布数据".to_owned(),
            aria_label: None,
            after: Vec::new(),
        }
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

    /// 设置统一默认单位后缀（如 `"万"`、`"元"`）。
    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = unit.into();
        self
    }

    /// 开关相邻柱顶/底的水平虚线连接桥（默认开启）。
    pub fn show_connectors(mut self, show: bool) -> Self {
        self.show_connectors = show;
        self
    }

    /// 开关柱顶/柱底增减数值标注（默认开启）。
    pub fn show_values(mut self, show: bool) -> Self {
        self.show_values = show;
        self
    }

    /// 绑定外部无头 [`WaterfallState`]。
    pub fn state(mut self, state: WaterfallState) -> Self {
        self.state = Some(state);
        self
    }

    /// 覆盖画布内部色板。
    pub fn palette(mut self, palette: ChartPalette) -> Self {
        self.palette = Some(palette);
        self
    }

    /// 开关 120Hz 左→右波浪入场与悬停强调动效（默认开启）。
    pub fn animated(mut self, animated: bool) -> Self {
        self.animated = animated;
        self
    }

    /// 开关指针与键盘交互（默认开启）。
    pub fn interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }

    /// 自定义悬停浮卡内容（第 2 层插槽）。
    pub fn tooltip_view<V: View + 'static>(mut self, f: impl Fn(&ChartHover) -> V + 'static) -> Self {
        self.tooltip_view = Some(Rc::new(move |h| f(h).into_element()));
        self
    }

    /// 追加自定义画布叠绘（第 3 层扩展）。
    pub fn overlay_draw(mut self, f: impl Fn(&mut Canvas, &WaterfallLayout) + 'static) -> Self {
        self.overlay_draw = Some(Rc::new(f));
        self
    }

    /// 单柱点击回调。
    pub fn on_click(mut self, f: impl Fn(usize, &WaterfallBarLayout) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }

    /// 追加根容器样式。
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = self.root_style.extend(style);
        self
    }

    /// 追加悬停浮卡外框样式。
    pub fn tooltip_style(mut self, style: &Style) -> Self {
        self.tooltip_style = self.tooltip_style.extend(style);
        self
    }

    /// 设置无障碍名称。
    pub fn aria_label(mut self, label: impl Into<String>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    /// 构建瀑布图元素树。
    pub fn build(self) -> Element {
        let WaterfallChart {
            source,
            title,
            subtitle,
            unit,
            show_connectors,
            show_values,
            state,
            palette: custom_palette,
            animated,
            interactive,
            tooltip_view,
            overlay_draw,
            on_click,
            root_style,
            tooltip_style,
            empty_text,
            aria_label,
            after,
        } = self;

        let state = state.unwrap_or_default();
        let stage_bounds = signal(Rect { x: 0.0, y: 0.0, width: 480.0, height: 260.0 });
        let pointer_pos = signal([0.0_f32, 0.0]);
        let unit_rc = Rc::new(unit);

        let pal_memo = memo(move || custom_palette.clone().unwrap_or_else(ChartPalette::from_theme));
        let items_memo = memo(move || source());
        let unit_layout = Rc::clone(&unit_rc);
        let layout_memo = memo(move || {
            let items = items_memo.get();
            let b = stage_bounds.get();
            let sz = [b.width.max(120.0), b.height.max(120.0)];
            let pal = pal_memo.get();
            solve_waterfall(sz, &items, &unit_layout, &pal)
        });

        let intro = MountIntro::new(animated, 640);
        let anim_loop = AnimLoop::new(animated);
        let anim_state = Rc::new(RefCell::new(WaterfallAnimState {
            focus_w: Vec::new(),
            any_fw: 0.0,
            last_time: clock_secs(),
        }));

        {
            let anim_loop = anim_loop.clone();
            let anim_state = Rc::clone(&anim_state);
            effect(move || {
                let n = items_memo.with(Vec::len);
                let _ = state.hovered();
                let _ = state.selected();
                {
                    let mut st = anim_state.borrow_mut();
                    st.focus_w.resize(n, 0.0);
                    if !anim_loop.is_running() {
                        st.last_time = clock_secs();
                    }
                }
                let st_step = Rc::clone(&anim_state);
                let enabled = anim_loop.is_enabled();
                anim_loop.ensure_running(move || {
                    let now = clock_secs();
                    let target = untracked(|| state.hovered().or_else(|| state.selected()));
                    let mut st = st_step.borrow_mut();
                    let dt = (now - st.last_time).clamp(0.0, 0.05) as f32;
                    st.last_time = now;
                    let mut moving = false;
                    for (i, w) in st.focus_w.iter_mut().enumerate() {
                        let tgt = if target == Some(i) { 1.0_f32 } else { 0.0_f32 };
                        if !enabled {
                            *w = tgt;
                        } else {
                            let (next, m) = exp_approach(*w, tgt, dt, 0.04, 0.002);
                            *w = next;
                            moving |= m;
                        }
                    }
                    let any_tgt = if target.is_some() { 1.0_f32 } else { 0.0_f32 };
                    if !enabled {
                        st.any_fw = any_tgt;
                    } else {
                        let (na, ma) = exp_approach(st.any_fw, any_tgt, dt, 0.04, 0.002);
                        st.any_fw = na;
                        moving |= ma;
                    }
                    moving
                });
            });
        }

        state.set_exporter(Rc::new(move || {
            untracked(|| {
                let layout = layout_memo.get();
                let pal = pal_memo.get();
                export_waterfall_svg(&layout, show_connectors, &pal)
            })
        }));

        let intro_draw = intro.clone();
        let anim_loop_draw = anim_loop.clone();
        let anim_state_draw = Rc::clone(&anim_state);
        let unit_draw = Rc::clone(&unit_rc);
        let overlay_draw_c = overlay_draw.clone();
        let wf_canvas = canvas(move |cx: &mut Canvas| {
            let _tick = anim_loop_draw.subscribe();
            let sz = cx.size();
            if sz[0] <= 2.0 || sz[1] <= 2.0 {
                return;
            }
            let items = items_memo.get();
            let pal = pal_memo.get();
            let dark = theme_palette().background.is_dark();
            let layout = solve_waterfall(sz, &items, &unit_draw, &pal);
            let plot = layout.plot;
            let px_unit = cx.pixel();

            // 1. 水平网格与 Y 轴刻度
            let grid_stroke = Stroke::new(px_unit.max(1.0));
            let y_lbl_style = CanvasTextStyle::new(pal.tick_font_size)
                .color(pal.label)
                .tabular_numbers(true)
                .align(Align::End, Align::Center);
            for tick in &layout.y_ticks {
                let y = layout.y_scale.map(tick.value);
                if y < plot.y - 1.0 || y > plot.bottom() + 1.0 {
                    continue;
                }
                cx.line([plot.x, y], [plot.right(), y], grid_stroke, pal.grid);
                cx.text(plot.x - 8.0, y, tick.label.as_str(), &y_lbl_style);
            }
            cx.line([plot.x, layout.zero_y], [plot.right(), layout.zero_y], Stroke::new(px_unit.max(1.0)), pal.axis);

            if layout.bars.is_empty() {
                return;
            }

            let raw_t = intro_draw.raw();
            let selected = state.selected();
            let anim = anim_state_draw.borrow();
            let any_fw = anim.any_fw;
            let n = layout.bars.len();

            // 2. 悬停/选中列主题自适应淡色高亮带（缩放既有透明通道，避免深浅色反白/反黑过曝）
            for (i, bar) in layout.bars.iter().enumerate() {
                let fw = anim.focus_w.get(i).copied().unwrap_or(0.0);
                if fw <= 0.01 {
                    continue;
                }
                let pad = (bar.width * 0.16).clamp(3.0, 8.0);
                // 深色模式在线性光混合下白色低透明已显亮度，适当压低系数保证通透柔和
                let band_factor = if dark { 0.85 } else { 1.65 };
                let band_col = parts::scale_alpha(pal.bar_track, band_factor * fw);
                cx.fill_round_rect(
                    bar.x - pad,
                    plot.y,
                    bar.width + pad * 2.0,
                    plot.height,
                    pal.bar_radius.min(4.0),
                    band_col,
                );
            }

            // 3. 相邻柱水平虚线连接桥
            if show_connectors && raw_t > 0.25 {
                let br_fade = ((raw_t - 0.25) / 0.55).clamp(0.0, 1.0);
                let br_stroke = Stroke::new(px_unit.max(1.0)).dash(3.0, 3.0);
                let br_col = parts::scale_alpha(pal.axis, 1.15 * br_fade);
                for (bi, br) in layout.bridges.iter().enumerate() {
                    let ratio = if n > 1 { (bi as f32) / ((n - 1) as f32) } else { 0.0 };
                    let lt = stagger_by_ratio(raw_t, ratio, 0.35);
                    if lt <= 0.05 {
                        continue;
                    }
                    let x_end = br.x0 + (br.x1 - br.x0) * ease_out_cubic(lt);
                    cx.line([br.x0, br.y], [x_end, br.y], br_stroke, br_col);
                }
            }

            // 4. 瀑布柱体（自基线向终点波浪生长）+ 增减值文字 + 底部类目
            let slot_w = (plot.width / (n.max(1) as f32)).max(24.0);
            let base_x_style = CanvasTextStyle::new(pal.tick_font_size).color(pal.label).align(Align::Center, Align::Start);
            let longest_base = layout
                .bars
                .iter()
                .map(|b| {
                    cx.text_metrics(&b.name, &base_x_style)
                        .map_or_else(|| estimate_text_width(&b.name, pal.tick_font_size), |m| m.width)
                })
                .fold(16.0_f32, f32::max);
            let (x_lbl_style, show_every) = if longest_base + 4.0 <= slot_w {
                (base_x_style, 1usize)
            } else {
                let compact_sz = (pal.tick_font_size - 1.0).max(9.5);
                let compact_style = CanvasTextStyle::new(compact_sz).color(pal.label).align(Align::Center, Align::Start);
                let longest_compact = layout
                    .bars
                    .iter()
                    .map(|b| {
                        cx.text_metrics(&b.name, &compact_style)
                            .map_or_else(|| estimate_text_width(&b.name, compact_sz), |m| m.width)
                    })
                    .fold(16.0_f32, f32::max);
                if longest_compact + 3.0 <= slot_w {
                    (compact_style, 1usize)
                } else {
                    (base_x_style, ((longest_base + 6.0) / slot_w).ceil().max(1.0) as usize)
                }
            };

            for (i, bar) in layout.bars.iter().enumerate() {
                let ratio = if n > 1 { (i as f32) / ((n - 1) as f32) } else { 0.0 };
                let local_t = ease_out_cubic(stagger_by_ratio(raw_t, ratio, 0.38));
                let fw = anim.focus_w.get(i).copied().unwrap_or(0.0);
                let dim = 1.0 - 0.52 * any_fw * (1.0 - fw);
                let alpha = (0.94 + 0.06 * fw) * dim;
                let fill_col = if fw > 0.01 { brighten(bar.color, 0.035 * fw) } else { bar.color };

                if local_t > 0.004 {
                    let cur_end = bar.base_y + (bar.end_y - bar.base_y) * local_t;
                    let top = bar.base_y.min(cur_end);
                    let bot = bar.base_y.max(cur_end);
                    let bh = (bot - top).max(1.5);
                    let r = pal.bar_radius.min(bar.width * 0.35).min(bh * 0.42);
                    let radii = match bar.kind {
                        WaterfallKind::Delta => [r, r, r, r],
                        WaterfallKind::Start | WaterfallKind::Subtotal | WaterfallKind::Total => {
                            if bar.end_value >= 0.0 {
                                [r, r, 0.0, 0.0]
                            } else {
                                [0.0, 0.0, r, r]
                            }
                        }
                    };
                    let grow_x = 1.5 * fw;
                    let bx = bar.x - grow_x;
                    let bw = bar.width + grow_x * 2.0;
                    if r > 0.5 {
                        let path = rounded_bar_path(bx, top, bw, bh, radii);
                        cx.fill_path(&path, fill_col.with_alpha(alpha));
                        if selected == Some(i) {
                            let ring = if dark { Color::rgba(255, 255, 255, 0.34) } else { Color::rgba(15, 23, 42, 0.28) };
                            cx.stroke_path(&path, Stroke::new(1.5), ring);
                        }
                    } else {
                        cx.fill_rect(bx, top, bw, bh, fill_col.with_alpha(alpha));
                        if selected == Some(i) {
                            let ring = if dark { Color::rgba(255, 255, 255, 0.34) } else { Color::rgba(15, 23, 42, 0.28) };
                            cx.stroke_rect(bx + 0.75, top + 0.75, (bw - 1.5).max(1.0), (bh - 1.5).max(1.0), 1.5, ring);
                        }
                    }

                    if show_values && local_t > 0.55 {
                        let lbl_dim = 1.0 - 0.45 * any_fw * (1.0 - fw);
                        let fade = ((local_t - 0.55) / 0.45).clamp(0.0, 1.0) * lbl_dim;
                        let val_txt = format_waterfall_label(bar);
                        let is_down = bar.kind == WaterfallKind::Delta && bar.display_value < 0.0;
                        let val_col = if matches!(bar.kind, WaterfallKind::Delta) { bar.color } else { pal.text };
                        let val_style = CanvasTextStyle::new(pal.tick_font_size)
                            .color(val_col.with_alpha(fade))
                            .font_weight(600.0)
                            .tabular_numbers(true)
                            .align(Align::Center, if is_down { Align::Start } else { Align::End });
                        let vy = if is_down { (bot + 4.0).min(plot.bottom() - 2.0) } else { (top - 4.0).max(4.0) };
                        cx.text(bar.x + bar.width * 0.5, vy, val_txt, &val_style);
                    }
                }

                if i % show_every == 0 || i + 1 == n {
                    cx.text(bar.x + bar.width * 0.5, plot.bottom() + 7.0, bar.name.as_str(), &x_lbl_style);
                }
            }

            if let Some(draw) = &overlay_draw_c {
                draw(cx, &layout);
            }
        })
        .name("charts:waterfall-canvas")
        .position(px(0.0), px(0.0))
        .full_size(true);

        let tooltip_layer = build_tooltip_layer(
            move || {
                if !interactive {
                    return None;
                }
                let idx = state.hovered()?;
                let layout = layout_memo.get();
                let bar = layout.bars.get(idx)?;
                let p = pointer_pos.get();
                let anchor = if p[0] > 0.0 || p[1] > 0.0 { p } else { bar.center() };
                let kind_lbl = match bar.kind {
                    WaterfallKind::Start => "期初基准",
                    WaterfallKind::Delta => if bar.display_value >= 0.0 { "正向增量" } else { "负向减项" },
                    WaterfallKind::Subtotal => "阶段小计",
                    WaterfallKind::Total => "期末总计",
                };
                let step_txt = match bar.kind {
                    WaterfallKind::Delta if bar.display_value > 0.0 => {
                        format!("+{}{}", format_precise_number(bar.display_value), bar.unit)
                    }
                    _ => format!("{}{}", format_precise_number(bar.display_value), bar.unit),
                };
                let mut items = vec![ChartHoverItem {
                    series_index: idx,
                    name: kind_lbl.to_owned(),
                    color: bar.color,
                    value: bar.display_value,
                    formatted_value: step_txt,
                    point: bar.center(),
                    point_label: None,
                }];
                if bar.kind == WaterfallKind::Delta {
                    items.push(ChartHoverItem {
                        series_index: idx,
                        name: "变动前累计".to_owned(),
                        color: bar.color,
                        value: bar.base_value,
                        formatted_value: format!("{}{}", format_precise_number(bar.base_value), bar.unit),
                        point: bar.center(),
                        point_label: None,
                    });
                    items.push(ChartHoverItem {
                        series_index: idx,
                        name: "变动后累计".to_owned(),
                        color: bar.color,
                        value: bar.end_value,
                        formatted_value: format!("{}{}", format_precise_number(bar.end_value), bar.unit),
                        point: bar.center(),
                        point_label: None,
                    });
                }
                Some(ChartHover {
                    title: bar.name.clone(),
                    x_value: idx as f64,
                    anchor,
                    items,
                })
            },
            move || {
                let b = stage_bounds.get();
                [b.width, b.height]
            },
            tooltip_style,
            tooltip_view,
            animated,
        );

        let has_data = memo(move || !items_memo.with(Vec::is_empty));
        let empty_layer = rect()
            .position(px(0.0), px(0.0))
            .full_size(true)
            .stack_order(15)
            .child_when(move || !has_data.get(), move || {
                row().name("charts:waterfall-empty").style(&parts::EMPTY.style()).full_size(true).child(text(empty_text.clone()))
            });

        let intro_mount = intro.clone();
        let on_click_c = on_click.clone();
        let a11y_title = aria_label.or_else(|| title.clone()).unwrap_or_else(|| "瀑布图".to_owned());

        let stage = rect()
            .name("charts:waterfall-stage")
            .grow(1)
            .min_width(200)
            .min_height(160)
            .report_bounds(stage_bounds)
            .focusable(interactive)
            .cursor(if interactive { Cursor::Pointer } else { Cursor::Default })
            .accessibility_role(Role::Region)
            .accessibility_name(a11y_title)
            .on_mount(move || intro_mount.start())
            .on_pointer_move(move |ev: &PointerEvent| {
                if !interactive {
                    return;
                }
                pointer_pos.set_if_changed(ev.position);
                let layout = layout_memo.get_untracked();
                state.set_hovered(layout.hit_test(ev.position));
            })
            .on_pointer_leave(move |_: &PointerEvent| {
                pointer_pos.set_if_changed([0.0, 0.0]);
                state.set_hovered(None);
            })
            .on_pointer_down(move |ev: &PointerEvent| {
                if !interactive {
                    return;
                }
                let layout = layout_memo.get_untracked();
                if let Some(idx) = layout.hit_test(ev.position) {
                    state.toggle_selected(idx);
                    if let Some(cb) = &on_click_c
                        && let Some(bar) = layout.bars.get(idx)
                    {
                        cb(idx, bar);
                    }
                } else {
                    state.set_selected(None);
                }
            })
            .on_key_down(move |ev: &KeyEvent| {
                if !interactive {
                    return;
                }
                let layout = layout_memo.get_untracked();
                if layout.bars.is_empty() {
                    return;
                }
                let cur = state.hovered();
                match &ev.key {
                    Key::Named(NamedKey::ArrowRight | NamedKey::ArrowDown) => {
                        let next = cur.map_or(0, |i| (i + 1) % layout.bars.len());
                        state.set_hovered(Some(next));
                        ev.stop_propagation();
                    }
                    Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowUp) => {
                        let prev = match cur {
                            Some(0) | None => layout.bars.len() - 1,
                            Some(i) => i - 1,
                        };
                        state.set_hovered(Some(prev));
                        ev.stop_propagation();
                    }
                    Key::Named(NamedKey::Enter | NamedKey::Space) => {
                        if let Some(i) = cur {
                            state.toggle_selected(i);
                            ev.stop_propagation();
                        }
                    }
                    Key::Named(NamedKey::Escape) => {
                        state.set_hovered(None);
                        state.set_selected(None);
                        ev.stop_propagation();
                    }
                    _ => {}
                }
            })
            .child(wf_canvas)
            .child(tooltip_layer)
            .child(empty_layer);

        let mut root = column().name("charts:waterfall-root").style(&parts::ROOT.style()).style(&root_style);
        if title.is_some() || subtitle.is_some() {
            let mut hdr = column().style(&parts::HEADER.style());
            if let Some(t) = title {
                hdr = hdr.child(text(t).style(&parts::TITLE.style()));
            }
            if let Some(sub) = subtitle {
                hdr = hdr.child(text(sub).style(&parts::SUBTITLE.style()));
            }
            root = root.child(hdr);
        }
        root = root.child(stage);
        after.into_iter().fold(root, |el, f| f(el))
    }
}

impl ElementMethods for WaterfallChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for WaterfallChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

struct WaterfallAnimState {
    focus_w: Vec<f32>,
    any_fw: f32,
    last_time: f64,
}

fn estimate_text_width(s: &str, font_size: f32) -> f32 {
    s.chars().map(|ch| if ch.is_ascii() { font_size * 0.56 } else { font_size * 1.0 }).sum()
}
