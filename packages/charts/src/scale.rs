//! 比例尺与刻度引擎：线性（[`LinearScale`]）、时间（[`TimeScale`]）、对数（[`LogScale`]）与类目（[`BandScale`]）。
//!
//! 全部为纯数据与纯函数实现，不依赖界面与 GPU，便于单元测试与在无头/自定义渲染层中直接复用。

/// 单个坐标轴刻度（数据值与可读文本标签）。
#[derive(Clone, Debug, PartialEq)]
pub struct AxisTick {
    /// 刻度在数据域中的数值位置。
    pub value: f64,
    /// 展示在坐标轴上的可读文本。
    pub label: String,
}

/// 将任意正数跨度规整为视觉友好的 `1 / 2 / 5 × 10^n` 步长（Heckbert Nice Numbers 算法）。
pub fn nice_number(range: f64, round: bool) -> f64 {
    if !range.is_finite() || range <= 0.0 {
        return 1.0;
    }
    let exp = range.log10().floor();
    let base = 10.0_f64.powf(exp);
    let frac = range / base;
    let nice = if round {
        if frac < 1.5 {
            1.0
        } else if frac < 3.0 {
            2.0
        } else if frac < 7.0 {
            5.0
        } else {
            10.0
        }
    } else if frac <= 1.0 {
        1.0
    } else if frac <= 2.0 {
        2.0
    } else if frac <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice * base
}

/// 数值紧凑格式化：自动去除 `-0` 与冗余尾零，大数自动转为 `K / M / B` 简称。
pub fn format_compact_number(v: f64) -> String {
    if !v.is_finite() {
        return "—".to_owned();
    }
    let v = if v.abs() < 1e-12 { 0.0 } else { v };
    let abs = v.abs();
    if abs >= 1_000_000_000.0 {
        format!("{}B", trim_decimal(v / 1_000_000_000.0, 2))
    } else if abs >= 1_000_000.0 {
        format!("{}M", trim_decimal(v / 1_000_000.0, 2))
    } else if abs >= 10_000.0 {
        format!("{}K", trim_decimal(v / 1_000.0, 1))
    } else if abs >= 100.0 {
        trim_decimal(v, 1)
    } else if abs >= 1.0 {
        trim_decimal(v, 2)
    } else if abs == 0.0 {
        "0".to_owned()
    } else {
        trim_decimal(v, 4)
    }
}

/// 数值详细格式化（适合 Tooltip 精确展示，带千分位分隔符）。
pub fn format_precise_number(v: f64) -> String {
    if !v.is_finite() {
        return "—".to_owned();
    }
    let v = if v.abs() < 1e-12 { 0.0 } else { v };
    let decimals = if (v - v.round()).abs() < 1e-9 {
        0
    } else if v.abs() >= 100.0 {
        1
    } else if v.abs() >= 1.0 {
        2
    } else {
        4
    };
    let raw = trim_decimal(v, decimals);
    add_thousands_sep(&raw)
}

fn trim_decimal(v: f64, max_decimals: usize) -> String {
    let s = format!("{v:.max_decimals$}");
    if s.contains('.') {
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed == "-0" { "0".to_owned() } else { trimmed.to_owned() }
    } else if s == "-0" {
        "0".to_owned()
    } else {
        s
    }
}

fn add_thousands_sep(s: &str) -> String {
    let (sign, rest) = if let Some(r) = s.strip_prefix('-') { ("-", r) } else { ("", s) };
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    if int_part.len() <= 3 {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len() + int_part.len() / 3);
    out.push_str(sign);
    for (idx, ch) in int_part.chars().enumerate() {
        let rem = int_part.len() - idx;
        if idx > 0 && rem.is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if let Some(f) = frac_part {
        out.push('.');
        out.push_str(f);
    }
    out
}

/// 线性数值比例尺：将连续数据区间 `[domain.0, domain.1]` 线性映射到像素区间 `[range.0, range.1]`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinearScale {
    /// 数据区间 `(min, max)`。
    pub domain: (f64, f64),
    /// 像素区间 `(start, end)`（例如 Y 轴通常为 `(bottom, top)`）。
    pub range: (f32, f32),
}

impl LinearScale {
    /// 构造线性比例尺；若数据区间退化（`min == max` 或含非有限值），自动扩展为对称安全区间。
    pub fn new(domain: (f64, f64), range: (f32, f32)) -> Self {
        let (mut lo, mut hi) = domain;
        if !lo.is_finite() || !hi.is_finite() {
            lo = 0.0;
            hi = 1.0;
        }
        if lo > hi {
            std::mem::swap(&mut lo, &mut hi);
        }
        if (hi - lo).abs() < 1e-12 {
            if lo.abs() < 1e-12 {
                lo = 0.0;
                hi = 1.0;
            } else {
                let pad = (lo.abs() * 0.2).max(1.0);
                lo -= pad;
                hi += pad;
            }
        }
        Self { domain: (lo, hi), range }
    }

    /// 按目标刻度数量向外规整为整刻度区间（Nice Domain），并可选强制包含零基线。
    pub fn nice(mut self, target_ticks: usize, include_zero: bool) -> Self {
        let ticks = target_ticks.clamp(2, 20);
        let (mut lo, mut hi) = self.domain;
        if include_zero {
            lo = lo.min(0.0);
            hi = hi.max(0.0);
        }
        let span = hi - lo;
        if span <= 1e-12 {
            hi = lo + 1.0;
        }
        let nice_range = nice_number(hi - lo, false);
        let step = nice_number(nice_range / (ticks.saturating_sub(1).max(1) as f64), true);
        let nice_lo = (lo / step).floor() * step;
        let nice_hi = (hi / step).ceil() * step;
        self.domain = (nice_lo, if (nice_hi - nice_lo).abs() < 1e-12 { nice_lo + step } else { nice_hi });
        self
    }

    /// 数据值映射到像素坐标。
    #[inline]
    pub fn map(&self, value: f64) -> f32 {
        let span = self.domain.1 - self.domain.0;
        if span.abs() < 1e-15 {
            return self.range.0;
        }
        let t = (value - self.domain.0) / span;
        self.range.0 + (self.range.1 - self.range.0) * (t as f32)
    }

    /// 像素坐标反算回数据值。
    #[inline]
    pub fn invert(&self, px: f32) -> f64 {
        let span_px = self.range.1 - self.range.0;
        if span_px.abs() < 1e-9 {
            return self.domain.0;
        }
        let t = f64::from((px - self.range.0) / span_px);
        self.domain.0 + (self.domain.1 - self.domain.0) * t
    }

    /// 生成视觉整洁的刻度列表（步长严格为 `1 / 2 / 5 × 10^n`）。
    pub fn ticks(&self, target_count: usize) -> Vec<AxisTick> {
        let count = target_count.clamp(2, 24);
        let span = self.domain.1 - self.domain.0;
        if !span.is_finite() || span <= 1e-15 {
            return vec![AxisTick { value: self.domain.0, label: format_compact_number(self.domain.0) }];
        }
        let step = nice_number(span / (count.saturating_sub(1).max(1) as f64), true);
        let start = (self.domain.0 / step).ceil() * step;
        let eps = step * 1e-6;
        let mut out = Vec::with_capacity(count + 2);
        let mut v = start;
        let mut guard = 0usize;
        while v <= self.domain.1 + eps && guard < 64 {
            let clean = if v.abs() < eps { 0.0 } else { v };
            out.push(AxisTick { value: clean, label: format_compact_number(clean) });
            v += step;
            guard += 1;
        }
        if out.is_empty() {
            out.push(AxisTick { value: self.domain.0, label: format_compact_number(self.domain.0) });
            out.push(AxisTick { value: self.domain.1, label: format_compact_number(self.domain.1) });
        }
        out
    }
}

/// 对数数值比例尺（适用于跨越多个数量级的指标，如延迟分布或吞吐量）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LogScale {
    /// 正数数据区间 `(min, max)`。
    pub domain: (f64, f64),
    /// 像素区间 `(start, end)`。
    pub range: (f32, f32),
    /// 对数底数（默认 `10.0`）。
    pub base: f64,
}

impl LogScale {
    /// 构造对数比例尺（底数至少为 `2.0`，域下限至少为 `1e-9`）。
    pub fn new(domain: (f64, f64), range: (f32, f32), base: f64) -> Self {
        let base = if base.is_finite() && base >= 2.0 { base } else { 10.0 };
        let lo = domain.0.max(1e-9);
        let hi = domain.1.max(lo * base);
        Self { domain: (lo, hi), range, base }
    }

    /// 正数数据值映射到像素坐标。
    #[inline]
    pub fn map(&self, value: f64) -> f32 {
        let log_lo = self.domain.0.log(self.base);
        let log_hi = self.domain.1.log(self.base);
        let span = log_hi - log_lo;
        if span.abs() < 1e-12 {
            return self.range.0;
        }
        let v = value.max(self.domain.0).log(self.base);
        let t = (v - log_lo) / span;
        self.range.0 + (self.range.1 - self.range.0) * (t as f32)
    }

    /// 像素坐标反算回正数数据值。
    #[inline]
    pub fn invert(&self, px: f32) -> f64 {
        let span_px = self.range.1 - self.range.0;
        if span_px.abs() < 1e-9 {
            return self.domain.0;
        }
        let log_lo = self.domain.0.log(self.base);
        let log_hi = self.domain.1.log(self.base);
        let t = f64::from((px - self.range.0) / span_px);
        self.base.powf(log_lo + (log_hi - log_lo) * t)
    }

    /// 生成以底数整次幂为主的刻度列表。
    pub fn ticks(&self) -> Vec<AxisTick> {
        let start_exp = self.domain.0.log(self.base).ceil() as i32;
        let end_exp = self.domain.1.log(self.base).floor() as i32;
        let mut out = Vec::new();
        for e in start_exp..=end_exp.min(start_exp + 24) {
            let v = self.base.powi(e);
            out.push(AxisTick { value: v, label: format_compact_number(v) });
        }
        if out.is_empty() {
            out.push(AxisTick { value: self.domain.0, label: format_compact_number(self.domain.0) });
            out.push(AxisTick { value: self.domain.1, label: format_compact_number(self.domain.1) });
        }
        out
    }
}

/// 时间比例尺：以 Unix 秒（`f64`）为数据域，按可见时间跨度自动选取秒 / 分 / 时 / 日 / 月 / 年整刻度。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeScale {
    /// 起止时间戳（Unix 秒）。
    pub domain: (f64, f64),
    /// 像素区间 `(start, end)`。
    pub range: (f32, f32),
}

/// 候选时间步长（秒）：从 1 秒到 1 年。
const TIME_STEPS: &[f64] = &[
    1.0,
    5.0,
    10.0,
    15.0,
    30.0,
    60.0,
    300.0,
    600.0,
    900.0,
    1800.0,
    3600.0,
    7200.0,
    21_600.0,
    43_200.0,
    86_400.0,
    172_800.0,
    604_800.0,
    1_296_000.0,
    2_592_000.0,
    7_776_000.0,
    31_536_000.0,
];

impl TimeScale {
    /// 构造时间比例尺。
    pub fn new(domain: (f64, f64), range: (f32, f32)) -> Self {
        let inner = LinearScale::new(domain, range);
        Self { domain: inner.domain, range: inner.range }
    }

    /// 时间戳映射到像素坐标。
    #[inline]
    pub fn map(&self, timestamp_secs: f64) -> f32 {
        LinearScale { domain: self.domain, range: self.range }.map(timestamp_secs)
    }

    /// 像素坐标反算回时间戳（Unix 秒）。
    #[inline]
    pub fn invert(&self, px: f32) -> f64 {
        LinearScale { domain: self.domain, range: self.range }.invert(px)
    }

    /// 根据当前时间跨度生成视觉整齐的时间刻度与格式化标签。
    pub fn ticks(&self, target_count: usize) -> Vec<AxisTick> {
        let count = target_count.clamp(2, 16);
        let span = (self.domain.1 - self.domain.0).max(1.0);
        let approx = span / (count.saturating_sub(1).max(1) as f64);
        let step = TIME_STEPS
            .iter()
            .copied()
            .find(|&s| s >= approx)
            .unwrap_or_else(|| nice_number(approx, true));
        let start = (self.domain.0 / step).ceil() * step;
        let mut out = Vec::with_capacity(count + 2);
        let mut t = start;
        let mut guard = 0usize;
        while t <= self.domain.1 + step * 1e-6 && guard < 48 {
            out.push(AxisTick { value: t, label: format_timestamp(t, span) });
            t += step;
            guard += 1;
        }
        if out.is_empty() {
            out.push(AxisTick { value: self.domain.0, label: format_timestamp(self.domain.0, span) });
            out.push(AxisTick { value: self.domain.1, label: format_timestamp(self.domain.1, span) });
        }
        out
    }
}

/// 将 Unix 秒按给定时间跨度格式化为简洁易读的日期/时间文本（UTC 基准，纯算法零依赖）。
pub fn format_timestamp(ts_secs: f64, span_secs: f64) -> String {
    let total = ts_secs.round() as i64;
    let days = total.div_euclid(86_400);
    let rem = total.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    if span_secs < 120.0 {
        format!("{hour:02}:{min:02}:{sec:02}")
    } else if span_secs < 86_400.0 * 1.5 {
        format!("{hour:02}:{min:02}")
    } else if span_secs < 86_400.0 * 10.0 {
        format!("{month:02}-{day:02} {hour:02}:{min:02}")
    } else if span_secs < 86_400.0 * 240.0 {
        format!("{month:02}-{day:02}")
    } else if span_secs < 86_400.0 * 900.0 {
        format!("{year:04}-{month:02}")
    } else {
        format!("{year:04}")
    }
}

/// Howard Hinnant 算法：将自 1970-01-01 起的天数换算为 `(年, 月, 日)`。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

/// 类目带状比例尺：将离散类目 `0..count` 均匀排布在像素区间内，用于柱状图、条形图与类目折线图。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BandScale {
    /// 类目总数。
    pub count: usize,
    /// 像素区间 `(start, end)`。
    pub range: (f32, f32),
    /// 相邻类目带之间的缝隙占比（`0.0..0.9`，默认 `0.24`）。
    pub padding_inner: f32,
    /// 首尾两端外侧留白占比（`0.0..1.0`，默认 `0.18`）。
    pub padding_outer: f32,
    step: f32,
    band_width: f32,
    origin: f32,
}

impl BandScale {
    /// 构造类目带状比例尺。
    pub fn new(count: usize, range: (f32, f32), padding_inner: f32, padding_outer: f32) -> Self {
        let padding_inner = padding_inner.clamp(0.0, 0.85);
        let padding_outer = padding_outer.clamp(0.0, 1.0);
        let total = range.1 - range.0;
        let (step, band_width, origin) = if count == 0 || total.abs() < 1e-6 {
            (0.0, 0.0, range.0)
        } else {
            let n = count as f32;
            let denom = (n - padding_inner + padding_outer * 2.0).max(1.0);
            let step = total / denom;
            let band_width = (step * (1.0 - padding_inner)).abs();
            let origin = range.0 + step * padding_outer;
            (step, band_width, origin)
        };
        Self { count, range, padding_inner, padding_outer, step, band_width, origin }
    }

    /// 单个类目带的像素宽度（始终非负）。
    #[inline]
    pub fn band_width(&self) -> f32 {
        self.band_width
    }

    /// 相邻两个类目带起点之间的步距（方向与 `range` 一致）。
    #[inline]
    pub fn step(&self) -> f32 {
        self.step
    }

    /// 第 `index` 个类目带的起始像素位置（按从小到大返回左右/上下边界中的起点）。
    #[inline]
    pub fn band_start(&self, index: usize) -> f32 {
        let raw = self.origin + self.step * (index as f32);
        if self.step >= 0.0 { raw } else { raw - self.band_width }
    }

    /// 第 `index` 个类目带的中心像素位置。
    #[inline]
    pub fn band_center(&self, index: usize) -> f32 {
        let raw = self.origin + self.step * (index as f32);
        if self.step >= 0.0 {
            raw + self.band_width * 0.5
        } else {
            raw - self.band_width * 0.5
        }
    }

    /// 查找距离给定像素坐标最近的类目索引。
    pub fn nearest_index(&self, px: f32) -> Option<usize> {
        if self.count == 0 || self.step.abs() < 1e-6 {
            return None;
        }
        let half = self.step * (1.0 - self.padding_inner) * 0.5;
        let idx = ((px - self.origin - half) / self.step).round() as isize;
        Some(idx.clamp(0, (self.count - 1) as isize) as usize)
    }
}
