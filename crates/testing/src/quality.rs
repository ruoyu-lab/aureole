//! 按逻辑像素检查控件与动画，失败信息包含元素名和首个异常帧。无需 GPU。

use crate::Harness;
use aureole_core::Rect;

/// 内部控件挨着外框的哪些边。上、下两边始终参与。
#[derive(Clone, Copy, Debug)]
pub enum Inset {
    /// 左端按钮
    Left,
    /// 右端按钮
    Right,
    /// 四边等距
    All,
}

fn valid(r: Rect) -> bool {
    [r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()) && r.width > 0. && r.height > 0.
}

fn limit(v: f32) -> bool {
    v.is_finite() && v >= 0.
}

/// 检查包含关系、相邻边等距与同心圆角。对静止、未缩放旋转的命名元素使用。
/// `radius_floor` 是设计系统给内部小圆角保留的下限，严格同心时传 0，外框为直角时忽略。
/// 留白从最外沿量起，包括内绘的描边。成功时返回实测上边距。
pub fn check_inset(
    h: &Harness,
    outer: &str,
    inner: &str,
    side: Inset,
    radius_floor: f32,
    tolerance: f32,
) -> Result<f32, String> {
    let get = |name| {
        h.element_info(name)
            .ok_or_else(|| format!("找不到元素 {name}"))
    };
    let (a, b) = (get(outer)?, get(inner)?);
    let (p, q) = (a.window_bounds, b.window_bounds);
    let (r, s) = (a.paint.radius, b.paint.radius);
    if !valid(p) || !valid(q) || ![tolerance, radius_floor, r, s].into_iter().all(limit) {
        return Err(format!(
            "{outer} / {inner} 无效尺寸、半径或容差 {p:?} {q:?} {r} {s}"
        ));
    }
    let top = q.y - p.y;
    let bottom = p.height - q.height - top;
    let left = q.x - p.x;
    let right = p.width - q.width - left;
    let (mut lo, mut hi) = (top.min(bottom), top.max(bottom));
    for gap in [
        (!matches!(side, Inset::Right)).then_some(left),
        (!matches!(side, Inset::Left)).then_some(right),
    ]
    .into_iter()
    .flatten()
    {
        lo = lo.min(gap);
        hi = hi.max(gap);
    }
    if lo.min(left).min(right) < -tolerance || hi - lo > tolerance {
        return Err(format!(
            "{outer} / {inner} {side:?} 留白不等或越界，上 {top} 右 {right} 下 {bottom} 左 {left}"
        ));
    }
    let outer_radius = r.min(p.width.min(p.height) * 0.5);
    let cap = q.width.min(q.height) * 0.5;
    let expected = if outer_radius == 0. {
        0.
    } else {
        (outer_radius - top).max(radius_floor).min(cap)
    };
    if (s - expected).abs() > tolerance {
        return Err(format!(
            "{outer} / {inner} 圆角应为 {expected}，实际 {s}，外框半径 {outer_radius}，留白 {top}"
        ));
    }
    Ok(top)
}

/// 运动方向。用来约束不该回弹的平移。
#[derive(Clone, Copy, Debug)]
pub enum Direction {
    /// 向左
    Left,
    /// 向右
    Right,
    /// 向上
    Up,
    /// 向下
    Down,
}

/// 第 0 帧是动作前的基准，后面每帧一个窗口坐标矩形。卸载后为 None。
#[derive(Debug)]
pub struct MotionTrace {
    name: String,
    frames: Vec<Option<Rect>>,
}

impl MotionTrace {
    /// 先记录起点，执行一次动作，再逐帧采样。间隔由 Harness 的虚拟刷新率决定。
    pub fn record(h: &Harness, name: &str, frames: usize, action: impl FnOnce()) -> Self {
        let mut samples = vec![h.window_bounds(name)];
        action();
        for _ in 0..frames {
            h.frame();
            samples.push(h.window_bounds(name));
        }
        Self::from_frames(name, samples)
    }

    /// 检查自行采集的连续帧，例如主线程阻塞时用合成后的图元矩形。
    pub fn from_frames(name: &str, frames: Vec<Option<Rect>>) -> Self {
        Self {
            name: name.into(),
            frames,
        }
    }

    /// 读出所有样本，用于检查特定曲线、速度或相邻控件。
    pub fn frames(&self) -> &[Option<Rect>] {
        &self.frames
    }

    /// 状态切换前后及全过程，位置和尺寸相对起点的变化不超过容差。
    pub fn stable(&self, tolerance: f32) -> Result<(), String> {
        self.check(None, 0., 0., tolerance, None)
    }

    /// 单向平移，检查反向跳动、横向偏移、尺寸变化、单帧位移和终点。
    pub fn slide(
        &self,
        direction: Direction,
        distance: f32,
        max_step: f32,
        tolerance: f32,
    ) -> Result<(), String> {
        self.check(Some(direction), distance, max_step, tolerance, None)
    }

    /// 原地退场，可选一个方向的微小平移。要求至少保留指定帧数，且在采样结束前卸载、不重现。
    pub fn exit(
        &self,
        direction: Option<Direction>,
        max_distance: f32,
        max_step: f32,
        tolerance: f32,
        min_frames: usize,
    ) -> Result<(), String> {
        self.check(
            direction,
            max_distance,
            max_step,
            tolerance,
            Some(min_frames),
        )
    }

    fn check(
        &self,
        direction: Option<Direction>,
        distance: f32,
        max_step: f32,
        tolerance: f32,
        exit: Option<usize>,
    ) -> Result<(), String> {
        let name = &self.name;
        if self.frames.len() < 2 || ![distance, max_step, tolerance].into_iter().all(limit) {
            return Err(format!("{name} 需要至少一帧及有效的非负参数"));
        }
        let start = self.frames[0]
            .filter(|r| valid(*r))
            .ok_or_else(|| format!("{name} 第 0 帧缺少有效矩形"))?;
        let mut gone = false;
        let mut previous = 0.;
        let mut peak = 0_f32;
        for (i, frame) in self.frames.iter().enumerate().skip(1) {
            let Some(r) = frame else {
                if exit.is_none_or(|min| i <= min) {
                    return Err(format!("{name} 第 {i} 帧提前消失"));
                }
                gone = true;
                continue;
            };
            if gone || !valid(*r) {
                return Err(format!("{name} 第 {i} 帧卸载后重现或矩形无效 {r:?}"));
            }
            let (x, y) = (r.x - start.x, r.y - start.y);
            let (along, across) = match direction {
                Some(Direction::Left) => (-x, y),
                Some(Direction::Right) => (x, y),
                Some(Direction::Up) => (-y, x),
                Some(Direction::Down) => (y, x),
                None => (0., x.abs().max(y.abs())),
            };
            if (r.width - start.width).abs() > tolerance
                || (r.height - start.height).abs() > tolerance
                || across.abs() > tolerance
                || along > distance + tolerance
                || along < peak - tolerance
                || along - previous > max_step + tolerance
            {
                return Err(format!(
                    "{name} 第 {i} 帧异常，起点 {start:?}，当前 {r:?}，方向 {direction:?}，累计位移 {along}，单帧位移 {}",
                    along - previous
                ));
            }
            previous = along;
            peak = peak.max(along);
        }
        if exit.is_some() && !gone {
            return Err(format!("{name} 到最后一帧仍未卸载"));
        }
        if exit.is_none() && (previous - distance).abs() > tolerance {
            return Err(format!(
                "{name} 未到终点，期望位移 {distance}，实际 {previous}"
            ));
        }
        Ok(())
    }
}
