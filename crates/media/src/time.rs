//! 媒体里的时间：纳秒为单位的有符号整数。
//!
//! 文件里的时间戳各有各的时间单位（MP4 的轨道常见 90000、48000、30000/1001 帧率的 30000），读出来就换成纳秒，
//! 之后比较、相减都在一个单位里。有符号：编辑表把开头一段裁掉、B 帧重排时，时间戳可以在零之前。

use std::fmt;
use std::ops::{Add, AddAssign, Neg, Sub, SubAssign};
use std::time::Duration;

/// 媒体时间（纳秒，可以是负的）：包、帧、声音的时间戳，媒体时钟的读数
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MediaTime(i64);

impl MediaTime {
    /// 零
    pub const ZERO: Self = Self(0);
    /// 能表示的最大时间（当作"无穷远"）
    pub const MAX: Self = Self(i64::MAX);
    /// 能表示的最小时间
    pub const MIN: Self = Self(i64::MIN);

    /// 多少纳秒
    pub const fn from_nanos(nanos: i64) -> Self {
        Self(nanos)
    }

    /// 多少微秒
    pub const fn from_micros(micros: i64) -> Self {
        Self(micros.saturating_mul(1_000))
    }

    /// 多少毫秒
    pub const fn from_millis(millis: i64) -> Self {
        Self(millis.saturating_mul(1_000_000))
    }

    /// 多少秒（小数）。不是有限数时当作零
    pub fn from_secs_f64(secs: f64) -> Self {
        if secs.is_finite() { Self((secs * 1e9).round().clamp(i64::MIN as f64, i64::MAX as f64) as i64) } else { Self::ZERO }
    }

    /// 以 `scale`（每秒多少个单位）计的 `value`：文件里的时间戳。`scale` 是零时当作零
    pub fn from_rational(value: i64, scale: u32) -> Self {
        if scale == 0 {
            return Self::ZERO;
        }
        // 用 128 位算，不会在长片子、大时间单位上溢出；四舍五入到纳秒
        let nanos = (i128::from(value) * 1_000_000_000 + i128::from(scale) / 2 * i128::from(value.signum())) / i128::from(scale);
        Self(nanos.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64)
    }

    /// 换成 `scale`（每秒多少个单位）计的值，四舍五入
    pub fn to_rational(self, scale: u32) -> i64 {
        let v = (i128::from(self.0) * i128::from(scale) + 500_000_000 * i128::from(self.0.signum())) / 1_000_000_000;
        v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }

    /// 纳秒
    pub const fn as_nanos(self) -> i64 {
        self.0
    }

    /// 秒（小数）
    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 / 1e9
    }

    /// 换成 `Duration`；负的当作零
    pub fn to_duration(self) -> Duration {
        Duration::from_nanos(self.0.max(0) as u64)
    }

    /// 乘一个倍数（倍速），四舍五入
    pub fn scale(self, factor: f64) -> Self {
        Self::from_secs_f64(self.as_secs_f64() * factor)
    }

    /// 两个里大的那个
    pub fn max(self, other: Self) -> Self {
        if self >= other { self } else { other }
    }

    /// 两个里小的那个
    pub fn min(self, other: Self) -> Self {
        if self <= other { self } else { other }
    }

    /// 夹在 `lo..=hi` 里
    pub fn clamp(self, lo: Self, hi: Self) -> Self {
        self.max(lo).min(hi)
    }

    /// 是不是负的
    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }
}

impl From<Duration> for MediaTime {
    fn from(d: Duration) -> Self {
        Self(i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
    }
}

impl Add for MediaTime {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }
}

impl Sub for MediaTime {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }
}

impl AddAssign for MediaTime {
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

impl SubAssign for MediaTime {
    fn sub_assign(&mut self, rhs: Self) {
        *self = *self - rhs;
    }
}

impl Neg for MediaTime {
    type Output = Self;
    fn neg(self) -> Self {
        Self(self.0.saturating_neg())
    }
}

impl fmt::Debug for MediaTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.6}s", self.as_secs_f64())
    }
}

impl fmt::Display for MediaTime {
    /// `时:分:秒.毫秒`，不到一小时时省掉小时
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let ms = (self.0.unsigned_abs() + 500_000) / 1_000_000;
        let (h, m, s, ms) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
        if h > 0 { write!(f, "{sign}{h}:{m:02}:{s:02}.{ms:03}") } else { write!(f, "{sign}{m}:{s:02}.{ms:03}") }
    }
}
