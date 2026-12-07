//! 图表纯数据模型、坐标轴与标注配置、堆叠计算与 LTTB 大数据降采样。
//!
//! 全部数据结构均可比较与克隆，纯函数不依赖任何界面状态。

use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;

use aureole::Color;

/// 单个二维数据点（`y` 为 `f64::NAN` 时表示数据缺失，折线/面积将自动在此断开）。
#[derive(Clone, Debug, PartialEq)]
pub struct DataPoint {
    /// 横轴数值（类目轴为类目序号 `0.0, 1.0, ...`，时间轴为 Unix 秒，数值轴为原始横坐标）。
    pub x: f64,
    /// 纵轴数值（`f64::NAN` 表示缺失断点）。
    pub y: f64,
    /// 可选第三维气泡半径/大小权重（散点/气泡图使用）。
    pub size: Option<f32>,
    /// 可选自定义点名称（在 Tooltip 与无障碍读屏中优先展示）。
    pub label: Option<String>,
}

impl DataPoint {
    /// 创建普通二维数据点 `(x, y)`。
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y, size: None, label: None }
    }

    /// 创建缺失断点（仅占横轴位置、不绘制连线与柱体）。
    pub const fn gap(x: f64) -> Self {
        Self { x, y: f64::NAN, size: None, label: None }
    }

    /// 为气泡/散点指定大小权重。
    pub const fn size(mut self, size: f32) -> Self {
        self.size = Some(size);
        self
    }

    /// 为数据点附带可读名称。
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// 是否为有效可绘制数值。
    #[inline]
    pub fn is_valid(&self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

impl From<(f64, f64)> for DataPoint {
    fn from((x, y): (f64, f64)) -> Self {
        Self::new(x, y)
    }
}

impl From<(f32, f32)> for DataPoint {
    fn from((x, y): (f32, f32)) -> Self {
        Self::new(f64::from(x), f64::from(y))
    }
}

impl From<(f64, f64, f32)> for DataPoint {
    fn from((x, y, size): (f64, f64, f32)) -> Self {
        Self::new(x, y).size(size)
    }
}

/// K 线 / 蜡烛图单个周期的开高低收（OHLC）数据点。
#[derive(Clone, Debug, PartialEq)]
pub struct OhlcPoint {
    /// 横轴位置（类目序号或 Unix 秒时间戳）。
    pub x: f64,
    /// 开盘价。
    pub open: f64,
    /// 最高价。
    pub high: f64,
    /// 最低价。
    pub low: f64,
    /// 收盘价。
    pub close: f64,
    /// 可选自定义名称（用于 Tooltip 标题或标注）。
    pub label: Option<String>,
}

impl OhlcPoint {
    /// 创建单根 K 线数据点（自动校正 `high`/`low` 覆盖开收盘极值）。
    pub fn new(x: f64, open: f64, high: f64, low: f64, close: f64) -> Self {
        let hi = high.max(open).max(close);
        let lo = low.min(open).min(close);
        Self { x, open, high: hi, low: lo, close, label: None }
    }

    /// 附带可读名称。
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// 是否全部数值有限有效。
    #[inline]
    pub fn is_valid(&self) -> bool {
        self.x.is_finite() && self.open.is_finite() && self.high.is_finite() && self.low.is_finite() && self.close.is_finite()
    }

    /// 是否收涨（收盘价 >= 开盘价）。
    #[inline]
    pub fn is_bull(&self) -> bool {
        self.close >= self.open
    }
}

/// 根据 K 线收盘价计算 `period` 周期简单移动平均线（SMA），可直接交给 [`Series::line`] 与 K 线同图叠加。
pub fn moving_average(ohlc: &[OhlcPoint], period: usize) -> Vec<DataPoint> {
    let p = period.max(1);
    let mut out = Vec::with_capacity(ohlc.len());
    let mut sum = 0.0_f64;
    for (i, pt) in ohlc.iter().enumerate() {
        sum += pt.close;
        if i >= p {
            sum -= ohlc[i - p].close;
        }
        if i + 1 >= p {
            out.push(DataPoint::new(pt.x, sum / (p as f64)));
        } else {
            out.push(DataPoint::gap(pt.x));
        }
    }
    out
}

/// 箱线图单组统计分布数据（支持手动指定五数概括或用 [`BoxPlotPoint::from_samples`] 自动按 Tukey 1.5×IQR 求解）。
#[derive(Clone, Debug, PartialEq)]
pub struct BoxPlotPoint {
    /// 横轴位置（类目序号或数值）。
    pub x: f64,
    /// 下须最小值（不含离散异常值）。
    pub min: f64,
    /// 下四分位数（Q1，25%）。
    pub q1: f64,
    /// 中位数（Q2，50%）。
    pub median: f64,
    /// 上四分位数（Q3，75%）。
    pub q3: f64,
    /// 上须最大值（不含离散异常值）。
    pub max: f64,
    /// 超出 1.5×IQR 围栏的离散异常点列表。
    pub outliers: Vec<f64>,
    /// 可选自定义名称。
    pub label: Option<String>,
}

impl BoxPlotPoint {
    /// 直接用五数概括构造箱线数据点。
    pub fn new(x: f64, min: f64, q1: f64, median: f64, q3: f64, max: f64) -> Self {
        Self { x, min, q1, median, q3, max, outliers: Vec::new(), label: None }
    }

    /// 从原始样本数组自动计算 Q1 / 中位数 / Q3、Tukey 1.5×IQR 上下须与异常点。
    pub fn from_samples(x: f64, samples: &[f64]) -> Option<Self> {
        let mut sorted: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
        if sorted.is_empty() {
            return None;
        }
        sorted.sort_by(f64::total_cmp);
        let q1 = quantile_sorted(&sorted, 0.25);
        let median = quantile_sorted(&sorted, 0.50);
        let q3 = quantile_sorted(&sorted, 0.75);
        let iqr = (q3 - q1).max(0.0);
        let lo_fence = q1 - 1.5 * iqr;
        let hi_fence = q3 + 1.5 * iqr;

        let mut min_v = q1;
        let mut max_v = q3;
        let mut outliers = Vec::new();
        let mut found_in = false;
        for &v in &sorted {
            if v < lo_fence || v > hi_fence {
                outliers.push(v);
            } else if !found_in {
                min_v = v;
                max_v = v;
                found_in = true;
            } else {
                min_v = min_v.min(v);
                max_v = max_v.max(v);
            }
        }
        Some(Self { x, min: min_v, q1, median, q3, max: max_v, outliers, label: None })
    }

    /// 追加离散异常值。
    pub fn outliers(mut self, values: impl IntoIterator<Item = f64>) -> Self {
        self.outliers.extend(values.into_iter().filter(|v| v.is_finite()));
        self
    }

    /// 附带可读名称。
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// 是否全部五数有限有效。
    #[inline]
    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.min.is_finite()
            && self.q1.is_finite()
            && self.median.is_finite()
            && self.q3.is_finite()
            && self.max.is_finite()
    }
}

fn quantile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = p.clamp(0.0, 1.0) * ((sorted.len() - 1) as f64);
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let frac = pos - (lo as f64);
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

/// 折线与面积图的连接曲线形态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CurveStyle {
    /// 直线段连接（默认）。
    #[default]
    Linear,
    /// 单调三次样条平滑曲线（严格保单调，绝不产生伪波峰过冲）。
    Smooth,
    /// 阶梯折线：先竖向跳变再横向延续。
    StepBefore,
    /// 阶梯折线：先横向延续再竖向跳变。
    StepAfter,
    /// 阶梯折线：在中点处竖向跳变。
    StepMiddle,
}

/// 堆叠模式（适用于柱状/条形图与面积图）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StackMode {
    /// 不堆叠（默认）。
    #[default]
    None,
    /// 按分组名称累加堆叠（正值向上、负值向下）。
    Group(String),
    /// 按分组名称做 `0%..100%` 百分比堆叠。
    Percent(String),
}

impl StackMode {
    /// 所属堆叠分组名（不堆叠时返回 `None`）。
    pub fn group_name(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Group(g) | Self::Percent(g) => Some(g.as_str()),
        }
    }

    /// 是否为百分比堆叠。
    pub fn is_percent(&self) -> bool {
        matches!(self, Self::Percent(_))
    }
}

/// 系列绑定的纵轴槽位（支持双 Y 轴组合图表）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum YAxisSlot {
    /// 主纵轴（左侧，默认）。
    #[default]
    Left,
    /// 次纵轴（右侧）。
    Right,
}

/// 直角坐标系系列类型（同一张图表可自由混搭，例如柱状 + 折线、K 线 + 均线组合图）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SeriesKind {
    /// 折线系列。
    Line,
    /// 面积系列（折线加渐变填充）。
    Area,
    /// 柱状 / 条形系列。
    Bar,
    /// 散点 / 气泡系列。
    Scatter,
    /// 金融 K 线 / 蜡烛图系列（OHLC 开高低收）。
    Candlestick,
    /// 统计箱线图系列（五数概括 + 异常点）。
    BoxPlot,
}

/// 直角坐标系中的单个数据系列。
#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    /// 系列名称（显示在图例、Tooltip 与无障碍播报中）。
    pub name: String,
    /// 系列图型种类。
    pub kind: SeriesKind,
    /// 原始二维数据点列表（折线 / 面积 / 柱状 / 散点使用）。
    pub points: Vec<DataPoint>,
    /// K 线开高低收数据列表（[`SeriesKind::Candlestick`] 使用）。
    pub ohlc: Vec<OhlcPoint>,
    /// 箱线五数分布列表（[`SeriesKind::BoxPlot`] 使用）。
    pub boxplots: Vec<BoxPlotPoint>,
    /// 可选显式颜色；为 `None` 时自动从当前主题色板循环分配。
    pub color: Option<Color>,
    /// K 线收涨颜色（`None` 时自动取主题涨色）。
    pub bull_color: Option<Color>,
    /// K 线收跌颜色（`None` 时自动取主题跌色）。
    pub bear_color: Option<Color>,
    /// K 线收涨蜡烛是否空心描边（默认实心）。
    pub hollow_bull: bool,
    /// 折线/面积连接形态。
    pub curve: CurveStyle,
    /// 折线/描边线宽（逻辑像素）。
    pub line_width: f32,
    /// 可选虚线样式 `[实段, 空段]`。
    pub dash: Option<[f32; 2]>,
    /// 是否绘制数据节点圆点（散点图始终绘制）。
    pub show_points: bool,
    /// 数据节点默认半径（逻辑像素）。
    pub point_radius: f32,
    /// 面积填充顶部不透明度（`0.0..=1.0`，底部自动柔和渐隐）。
    pub area_opacity: f32,
    /// 堆叠模式。
    pub stack: StackMode,
    /// 绑定的纵轴槽位（左轴 / 右轴）。
    pub y_axis: YAxisSlot,
    /// 柱状/条形图是否绘制极淡背景轨。
    pub bar_track: bool,
    /// 柱状/条形图单柱最大像素宽度（`None` 时自动占满类目带比例）。
    pub bar_max_width: Option<f32>,
    /// 数值单位后缀（如 `"%"`、`"ms"`、`"元"`，在 Tooltip 中自动拼接）。
    pub unit: String,
}

impl Series {
    fn base(name: impl Into<String>, kind: SeriesKind, points: Vec<DataPoint>) -> Self {
        Self {
            name: name.into(),
            kind,
            points,
            ohlc: Vec::new(),
            boxplots: Vec::new(),
            color: None,
            bull_color: None,
            bear_color: None,
            hollow_bull: false,
            curve: CurveStyle::Linear,
            line_width: 2.0,
            dash: None,
            show_points: matches!(kind, SeriesKind::Scatter),
            point_radius: if matches!(kind, SeriesKind::Scatter) { 4.5 } else { 3.0 },
            area_opacity: 0.26,
            stack: StackMode::None,
            y_axis: YAxisSlot::Left,
            bar_track: false,
            bar_max_width: Some(44.0),
            unit: String::new(),
        }
    }

    /// 创建折线系列（传入 `(x, y)` 或 [`DataPoint`] 迭代器）。
    pub fn line<P: Into<DataPoint>>(name: impl Into<String>, points: impl IntoIterator<Item = P>) -> Self {
        Self::base(name, SeriesKind::Line, points.into_iter().map(Into::into).collect())
    }

    /// 用类目序值列表创建折线系列（横坐标自动取 `0.0, 1.0, ...`）。
    pub fn line_values(name: impl Into<String>, values: impl IntoIterator<Item = f64>) -> Self {
        let pts = values.into_iter().enumerate().map(|(i, y)| DataPoint::new(i as f64, y)).collect();
        Self::base(name, SeriesKind::Line, pts)
    }

    /// 创建面积系列（传入 `(x, y)` 或 [`DataPoint`] 迭代器）。
    pub fn area<P: Into<DataPoint>>(name: impl Into<String>, points: impl IntoIterator<Item = P>) -> Self {
        Self::base(name, SeriesKind::Area, points.into_iter().map(Into::into).collect())
    }

    /// 用类目序值列表创建面积系列。
    pub fn area_values(name: impl Into<String>, values: impl IntoIterator<Item = f64>) -> Self {
        let pts = values.into_iter().enumerate().map(|(i, y)| DataPoint::new(i as f64, y)).collect();
        Self::base(name, SeriesKind::Area, pts)
    }

    /// 用类目序值列表创建柱状 / 条形系列。
    pub fn bar(name: impl Into<String>, values: impl IntoIterator<Item = f64>) -> Self {
        let pts = values.into_iter().enumerate().map(|(i, y)| DataPoint::new(i as f64, y)).collect();
        Self::base(name, SeriesKind::Bar, pts)
    }

    /// 用显式二维点列表创建柱状 / 条形系列。
    pub fn bar_points<P: Into<DataPoint>>(name: impl Into<String>, points: impl IntoIterator<Item = P>) -> Self {
        Self::base(name, SeriesKind::Bar, points.into_iter().map(Into::into).collect())
    }

    /// 创建散点 / 气泡系列（每个点可通过 [`DataPoint::size`] 指定气泡权重）。
    pub fn scatter<P: Into<DataPoint>>(name: impl Into<String>, points: impl IntoIterator<Item = P>) -> Self {
        Self::base(name, SeriesKind::Scatter, points.into_iter().map(Into::into).collect())
    }

    /// 创建金融 K 线 / 蜡烛图系列（可直接与 [`Series::line`] 均线同图叠加）。
    pub fn candlestick(name: impl Into<String>, points: impl IntoIterator<Item = OhlcPoint>) -> Self {
        let mut s = Self::base(name, SeriesKind::Candlestick, Vec::new());
        s.ohlc = points.into_iter().collect();
        s
    }

    /// 创建统计箱线图系列（支持多组箱线并排对比及离散异常点）。
    pub fn boxplot(name: impl Into<String>, points: impl IntoIterator<Item = BoxPlotPoint>) -> Self {
        let mut s = Self::base(name, SeriesKind::BoxPlot, Vec::new());
        s.boxplots = points.into_iter().collect();
        s
    }

    /// 指定 K 线收涨颜色（覆盖主题默认涨色）。
    pub fn bull_color(mut self, color: Color) -> Self {
        self.bull_color = Some(color);
        self
    }

    /// 指定 K 线收跌颜色（覆盖主题默认跌色）。
    pub fn bear_color(mut self, color: Color) -> Self {
        self.bear_color = Some(color);
        self
    }

    /// 设置 K 线收涨蜡烛为空心描边或实心填充。
    pub fn hollow_bull(mut self, hollow: bool) -> Self {
        self.hollow_bull = hollow;
        self
    }

    /// 返回当前系列的数据点条数（统一兼容普通点、K 线与箱线）。
    #[inline]
    pub fn item_count(&self) -> usize {
        match self.kind {
            SeriesKind::Candlestick => self.ohlc.len(),
            SeriesKind::BoxPlot => self.boxplots.len(),
            _ => self.points.len(),
        }
    }

    /// 当前系列是否包含至少一条有效可绘制记录。
    pub fn has_valid_data(&self) -> bool {
        match self.kind {
            SeriesKind::Candlestick => self.ohlc.iter().any(OhlcPoint::is_valid),
            SeriesKind::BoxPlot => self.boxplots.iter().any(BoxPlotPoint::is_valid),
            _ => self.points.iter().any(DataPoint::is_valid),
        }
    }

    /// 显式指定系列颜色（覆盖主题色板）。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// 设置折线 / 面积连接曲线形态。
    pub fn curve(mut self, curve: CurveStyle) -> Self {
        self.curve = curve;
        self
    }

    /// 开启平滑单调三次样条曲线（等价于 `.curve(CurveStyle::Smooth)`）。
    pub fn smooth(mut self) -> Self {
        self.curve = CurveStyle::Smooth;
        self
    }

    /// 设置折线宽度（逻辑像素）。
    pub fn line_width(mut self, width: f32) -> Self {
        self.line_width = width.clamp(0.5, 12.0);
        self
    }

    /// 设置虚线样式 `[实段, 空段]`。
    pub fn dashed(mut self, on: f32, off: f32) -> Self {
        self.dash = Some([on.max(1.0), off.max(1.0)]);
        self
    }

    /// 控制是否常驻显示折线/面积上的数据圆点。
    pub fn show_points(mut self, show: bool) -> Self {
        self.show_points = show;
        self
    }

    /// 设置数据圆点半径。
    pub fn point_radius(mut self, radius: f32) -> Self {
        self.point_radius = radius.clamp(1.5, 24.0);
        self
    }

    /// 设置面积填充顶部不透明度（`0.0..=1.0`）。
    pub fn area_opacity(mut self, opacity: f32) -> Self {
        self.area_opacity = opacity.clamp(0.0, 1.0);
        self
    }

    /// 加入同名普通堆叠分组（支持柱状与面积图）。
    pub fn stack(mut self, group: impl Into<String>) -> Self {
        self.stack = StackMode::Group(group.into());
        self
    }

    /// 加入同名 `0%..100%` 百分比堆叠分组。
    pub fn stack_percent(mut self, group: impl Into<String>) -> Self {
        self.stack = StackMode::Percent(group.into());
        self
    }

    /// 绑定到左侧主纵轴或右侧次纵轴。
    pub fn y_axis(mut self, slot: YAxisSlot) -> Self {
        self.y_axis = slot;
        self
    }

    /// 开启柱状/条形图背景底轨。
    pub fn bar_track(mut self, show: bool) -> Self {
        self.bar_track = show;
        self
    }

    /// 限制单柱最大像素宽度（`None` 不限制）。
    pub fn bar_max_width(mut self, max_width: Option<f32>) -> Self {
        self.bar_max_width = max_width.map(|w| w.max(4.0));
        self
    }

    /// 设置数值单位后缀（在 Tooltip 与无障碍文本中展示）。
    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = unit.into();
        self
    }
}

/// 坐标轴数值类型。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum AxisKind {
    /// 连续数值轴（默认）。
    #[default]
    Number,
    /// 时间戳轴（Unix 秒，自动匹配秒/分/时/日/月/年步长）。
    Time,
    /// 对数数值轴（底数 `10`）。
    Log,
    /// 离散类目轴（带顺序类目标签）。
    Category(Vec<String>),
}

/// 坐标轴刻度文本格式化器。
pub type TickFormatter = Rc<dyn Fn(f64) -> String>;

/// 坐标轴外观与范围配置。
#[derive(Clone)]
pub struct AxisOptions {
    /// 坐标轴数据类型（数值 / 时间 / 对数 / 类目）。
    pub kind: AxisKind,
    /// 可选坐标轴标题。
    pub title: Option<String>,
    /// 是否显示轴本身（含刻度文字）。
    pub visible: bool,
    /// 是否绘制发丝网格线。
    pub show_grid: bool,
    /// 是否绘制坐标轴基线。
    pub show_line: bool,
    /// 强制下限（`None` 时自动按数据推导）。
    pub min: Option<f64>,
    /// 强制上限（`None` 时自动按数据推导）。
    pub max: Option<f64>,
    /// 自动推导范围时是否强制包含 `0.0` 基线。
    pub include_zero: bool,
    /// 目标刻度数量（排版时会按真实文字宽度自动精简防重叠）。
    pub tick_count: usize,
    /// 自定义刻度文本格式化函数。
    pub formatter: Option<TickFormatter>,
}

impl fmt::Debug for AxisOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AxisOptions")
            .field("kind", &self.kind)
            .field("title", &self.title)
            .field("visible", &self.visible)
            .field("show_grid", &self.show_grid)
            .field("show_line", &self.show_line)
            .field("min", &self.min)
            .field("max", &self.max)
            .field("include_zero", &self.include_zero)
            .field("tick_count", &self.tick_count)
            .finish()
    }
}

impl Default for AxisOptions {
    fn default() -> Self {
        Self::number()
    }
}

impl AxisOptions {
    /// 连续数值轴配置。
    pub fn number() -> Self {
        Self {
            kind: AxisKind::Number,
            title: None,
            visible: true,
            show_grid: true,
            show_line: false,
            min: None,
            max: None,
            include_zero: false,
            tick_count: 5,
            formatter: None,
        }
    }

    /// 时间轴配置（Unix 秒）。
    pub fn time() -> Self {
        Self { kind: AxisKind::Time, show_grid: false, show_line: true, tick_count: 6, ..Self::number() }
    }

    /// 对数数值轴配置。
    pub fn log() -> Self {
        Self { kind: AxisKind::Log, include_zero: false, ..Self::number() }
    }

    /// 离散类目轴配置。
    pub fn category<S: Into<String>>(labels: impl IntoIterator<Item = S>) -> Self {
        Self {
            kind: AxisKind::Category(labels.into_iter().map(Into::into).collect()),
            show_grid: false,
            show_line: true,
            tick_count: 8,
            ..Self::number()
        }
    }

    /// 设置轴标题。
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// 显隐整条坐标轴。
    pub fn visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// 显隐辅助网格线。
    pub fn show_grid(mut self, show: bool) -> Self {
        self.show_grid = show;
        self
    }

    /// 显隐坐标轴基线。
    pub fn show_line(mut self, show: bool) -> Self {
        self.show_line = show;
        self
    }

    /// 固定坐标轴最小值。
    pub fn min(mut self, min: f64) -> Self {
        self.min = Some(min);
        self
    }

    /// 固定坐标轴最大值。
    pub fn max(mut self, max: f64) -> Self {
        self.max = Some(max);
        self
    }

    /// 固定坐标轴上下限范围。
    pub fn range(mut self, min: f64, max: f64) -> Self {
        self.min = Some(min);
        self.max = Some(max);
        self
    }

    /// 自动推导范围时是否强制包含零基线。
    pub fn include_zero(mut self, include: bool) -> Self {
        self.include_zero = include;
        self
    }

    /// 设置目标刻度数量。
    pub fn tick_count(mut self, count: usize) -> Self {
        self.tick_count = count.clamp(2, 24);
        self
    }

    /// 自定义刻度标签格式化器。
    pub fn formatter(mut self, f: impl Fn(f64) -> String + 'static) -> Self {
        self.formatter = Some(Rc::new(f));
        self
    }
}

/// 坐标轴方向（用于参考线与警戒区间）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MarkAxis {
    /// 水平线 / 水平带（按 Y 轴值定位）。
    Y(YAxisSlot),
    /// 垂直线 / 垂直带（按 X 轴值定位）。
    X,
}

/// 图表上的参考线（如目标值、平均值、SLA 阈值线）。
#[derive(Clone, Debug, PartialEq)]
pub struct MarkLine {
    /// 参考线所属坐标轴。
    pub axis: MarkAxis,
    /// 参考线数据值。
    pub value: f64,
    /// 可选文字标注。
    pub label: Option<String>,
    /// 可选颜色（`None` 时使用主题默认警戒色）。
    pub color: Option<Color>,
    /// 是否虚线绘制（默认 `true`）。
    pub dashed: bool,
}

impl MarkLine {
    /// 创建水平参考线（绑定主 Y 轴）。
    pub fn horizontal(value: f64) -> Self {
        Self { axis: MarkAxis::Y(YAxisSlot::Left), value, label: None, color: None, dashed: true }
    }

    /// 创建垂直参考线（绑定 X 轴）。
    pub fn vertical(value: f64) -> Self {
        Self { axis: MarkAxis::X, value, label: None, color: None, dashed: true }
    }

    /// 绑定到右 Y 轴。
    pub fn right_axis(mut self) -> Self {
        self.axis = MarkAxis::Y(YAxisSlot::Right);
        self
    }

    /// 设置参考线文字标注。
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// 设置参考线颜色。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// 设置实线或虚线。
    pub fn dashed(mut self, dashed: bool) -> Self {
        self.dashed = dashed;
        self
    }
}

/// 图表上的半透明警戒区间或高亮时段带。
#[derive(Clone, Debug, PartialEq)]
pub struct MarkArea {
    /// 区间所属坐标轴。
    pub axis: MarkAxis,
    /// 起始数据值。
    pub start: f64,
    /// 结束数据值。
    pub end: f64,
    /// 可选文字说明。
    pub label: Option<String>,
    /// 可选填充底色（`None` 时使用极淡主题警戒色）。
    pub color: Option<Color>,
}

impl MarkArea {
    /// 创建水平区间带（绑定主 Y 轴）。
    pub fn horizontal(start: f64, end: f64) -> Self {
        Self { axis: MarkAxis::Y(YAxisSlot::Left), start, end, label: None, color: None }
    }

    /// 创建垂直区间带（绑定 X 轴）。
    pub fn vertical(start: f64, end: f64) -> Self {
        Self { axis: MarkAxis::X, start, end, label: None, color: None }
    }

    /// 绑定到右 Y 轴。
    pub fn right_axis(mut self) -> Self {
        self.axis = MarkAxis::Y(YAxisSlot::Right);
        self
    }

    /// 设置区间文字说明。
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// 设置区间底色。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }
}

/// 饼图 / 环形图的单个切片数据。
#[derive(Clone, Debug, PartialEq)]
pub struct PieSlice {
    /// 切片名称。
    pub name: String,
    /// 切片数值（非负，负值自动按 `0.0` 处理）。
    pub value: f64,
    /// 可选自定义颜色（`None` 时自动从主题色板取色）。
    pub color: Option<Color>,
    /// 数值单位后缀（如 `"项"`、`"万元"`）。
    pub unit: String,
}

impl PieSlice {
    /// 创建饼/环形图切片。
    pub fn new(name: impl Into<String>, value: f64) -> Self {
        Self { name: name.into(), value: value.max(0.0), color: None, unit: String::new() }
    }

    /// 设置切片自定义颜色。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// 设置切片数值单位。
    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = unit.into();
        self
    }
}

/// 在单调非减 X 数组中二分定位可见区间 `[lo, hi]` 对应的切片范围（两端各保留 1 个哨兵点避免裁剪边缘断线）。
pub fn visible_slice_indices(points: &[DataPoint], x_lo: f64, x_hi: f64) -> (usize, usize) {
    if points.is_empty() {
        return (0, 0);
    }
    // 确认数组按 X 非减有序后再二分；无序散点直接返回全集
    let ordered = points.windows(2).all(|w| w[0].x <= w[1].x);
    if !ordered {
        return (0, points.len());
    }
    let start = points.partition_point(|p| p.x < x_lo).saturating_sub(1);
    let end = (points.partition_point(|p| p.x <= x_hi) + 1).min(points.len());
    (start, end.max(start))
}

/// LTTB（Largest-Triangle-Three-Buckets）大数据降采样：
/// 在 O(N) 线性时间内把海量折线/面积点压缩至不超过 `threshold` 个代表点，保留首尾与视觉尖峰特征；
/// 若序列中含缺失值断点（`NaN`），会按连续有效段独立降采样并保留断点位置。
pub fn downsample_lttb(points: &[DataPoint], threshold: usize) -> Vec<DataPoint> {
    if threshold < 3 || points.len() <= threshold {
        return points.to_vec();
    }
    // 若存在缺失断点，按连续段按比例分配配额
    let has_gap = points.iter().any(|p| !p.is_valid());
    if has_gap {
        let mut segments: Vec<&[DataPoint]> = Vec::new();
        let mut i = 0usize;
        while i < points.len() {
            if !points[i].is_valid() {
                i += 1;
                continue;
            }
            let start = i;
            while i < points.len() && points[i].is_valid() {
                i += 1;
            }
            segments.push(&points[start..i]);
        }
        let valid_total: usize = segments.iter().map(|s| s.len()).sum();
        if valid_total == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(threshold + segments.len());
        for (idx, seg) in segments.iter().enumerate() {
            if idx > 0 {
                let gap_x = seg.first().map_or(0.0, |p| p.x);
                out.push(DataPoint::gap(gap_x));
            }
            let quota = ((seg.len() as f64 / valid_total as f64) * (threshold as f64)).round().max(3.0) as usize;
            out.extend(downsample_lttb_contiguous(seg, quota));
        }
        return out;
    }
    downsample_lttb_contiguous(points, threshold)
}

fn downsample_lttb_contiguous(points: &[DataPoint], threshold: usize) -> Vec<DataPoint> {
    let n = points.len();
    if threshold < 3 || n <= threshold {
        return points.to_vec();
    }
    let mut sampled = Vec::with_capacity(threshold);
    sampled.push(points[0].clone());

    let bucket_size = (n - 2) as f64 / (threshold - 2) as f64;
    let mut prev_idx = 0usize;

    for bucket in 0..(threshold - 2) {
        let range_start = ((bucket as f64) * bucket_size).floor() as usize + 1;
        let range_end = ((((bucket + 1) as f64) * bucket_size).floor() as usize + 1).min(n - 1);

        let next_start = ((((bucket + 1) as f64) * bucket_size).floor() as usize + 1).min(n - 1);
        let next_end = ((((bucket + 2) as f64) * bucket_size).floor() as usize + 1).min(n);

        // 计算下一桶均值点作为三角形第三顶点
        let (mut avg_x, mut avg_y, mut count) = (0.0_f64, 0.0_f64, 0usize);
        for p in &points[next_start..next_end] {
            avg_x += p.x;
            avg_y += p.y;
            count += 1;
        }
        if count > 0 {
            avg_x /= count as f64;
            avg_y /= count as f64;
        } else {
            avg_x = points[n - 1].x;
            avg_y = points[n - 1].y;
        }

        let a = &points[prev_idx];
        let mut best_area = -1.0_f64;
        let mut best_idx = range_start;
        for (offset, p) in points[range_start..range_end].iter().enumerate() {
            let area = ((a.x - avg_x) * (p.y - a.y) - (a.x - p.x) * (avg_y - a.y)).abs();
            if area > best_area {
                best_area = area;
                best_idx = range_start + offset;
            }
        }
        sampled.push(points[best_idx].clone());
        prev_idx = best_idx;
    }

    sampled.push(points[n - 1].clone());
    sampled
}

/// 单点堆叠计算结果：`base` 为堆叠起点，`top` 为堆叠终点（未堆叠系列为 `(0.0, y)`）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StackedSpan {
    /// 堆叠起点（通常为下方已累积高度，未堆叠时为 `0.0`）。
    pub base: f64,
    /// 堆叠终点（当前值累加后的高度）。
    pub top: f64,
    /// 该点在同堆叠组内是否为最外端柱段（用于只给最外端柱头绘制圆角）。
    pub is_outermost: bool,
}

/// 为可见系列统一计算堆叠区间表：`result[series_idx][point_idx] = StackedSpan`。
/// 正值沿正方向累加，负值沿负方向累加；百分比堆叠自动归一化到 `0.0..=100.0`。
pub fn compute_stacked_spans(series: &[Series], visible: &[bool]) -> Vec<Vec<StackedSpan>> {
    let mut out: Vec<Vec<StackedSpan>> = series
        .iter()
        .map(|s| s.points.iter().map(|p| StackedSpan { base: 0.0, top: p.y, is_outermost: true }).collect())
        .collect();

    // 按 (堆叠分组名, Y 轴槽位, 是否百分比) 归组，x 键取量化 bit 避免浮点哈希
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    struct GroupKey<'a>(&'a str, u8, bool);
    let mut groups: BTreeMap<GroupKey<'_>, Vec<usize>> = BTreeMap::new();
    for (si, s) in series.iter().enumerate() {
        if !visible.get(si).copied().unwrap_or(true) {
            continue;
        }
        if let Some(g) = s.stack.group_name() {
            let axis_id = match s.y_axis {
                YAxisSlot::Left => 0,
                YAxisSlot::Right => 1,
            };
            groups.entry(GroupKey(g, axis_id, s.stack.is_percent())).or_default().push(si);
        }
    }

    for (key, members) in groups {
        let is_percent = key.2;
        // 统计每个 X 位置上所有成员的绝对总和（百分比堆叠用）
        let mut totals: BTreeMap<i64, f64> = BTreeMap::new();
        if is_percent {
            for &si in &members {
                for p in &series[si].points {
                    if p.is_valid() {
                        let xk = (p.x * 1000.0).round() as i64;
                        *totals.entry(xk).or_insert(0.0) += p.y.abs();
                    }
                }
            }
        }

        let mut pos_acc: BTreeMap<i64, (f64, Option<(usize, usize)>)> = BTreeMap::new();
        let mut neg_acc: BTreeMap<i64, (f64, Option<(usize, usize)>)> = BTreeMap::new();

        for &si in &members {
            for (pi, p) in series[si].points.iter().enumerate() {
                if !p.is_valid() {
                    out[si][pi] = StackedSpan { base: f64::NAN, top: f64::NAN, is_outermost: false };
                    continue;
                }
                let xk = (p.x * 1000.0).round() as i64;
                let val = if is_percent {
                    let tot = totals.get(&xk).copied().unwrap_or(0.0);
                    if tot > 1e-12 { (p.y / tot) * 100.0 } else { 0.0 }
                } else {
                    p.y
                };
                let table = if val >= 0.0 { &mut pos_acc } else { &mut neg_acc };
                let entry = table.entry(xk).or_insert((0.0, None));
                if let Some((prev_si, prev_pi)) = entry.1 {
                    out[prev_si][prev_pi].is_outermost = false;
                }
                let base = entry.0;
                let top = base + val;
                entry.0 = top;
                if val.abs() > 1e-12 {
                    entry.1 = Some((si, pi));
                }
                out[si][pi] = StackedSpan { base, top, is_outermost: val.abs() > 1e-12 };
            }
        }
    }

    out
}
