//! 路径的坐标变换、控制点外接框与遮罩放置。
use super::{Command, Mask, Point};

/// 列主序二维仿射变换。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    /// 线性部分的两列。
    pub linear: [f32; 4],
    /// 变换后的平移。
    pub offset: Point,
}

impl Transform {
    /// 不改变坐标。
    pub const IDENTITY: Self = Self::scale(1., 1.);

    /// 两个坐标轴分别缩放。
    pub const fn scale(x: f32, y: f32) -> Self {
        Self {
            linear: [x, 0., 0., y],
            offset: [0.; 2],
        }
    }

    /// 追加平移。
    pub fn then_translate(mut self, x: f32, y: f32) -> Self {
        self.offset[0] += x;
        self.offset[1] += y;
        self
    }

    /// 变换一个点。
    pub fn apply(self, [x, y]: Point) -> Point {
        let [a, b, c, d] = self.linear;
        [
            a * x + c * y + self.offset[0],
            b * x + d * y + self.offset[1],
        ]
    }
}

impl Command {
    /// 对所有控制点和端点应用同一变换。
    pub fn transform(self, t: Transform) -> Self {
        match self {
            Self::MoveTo(p) => Self::MoveTo(t.apply(p)),
            Self::LineTo(p) => Self::LineTo(t.apply(p)),
            Self::QuadTo(c, p) => Self::QuadTo(t.apply(c), t.apply(p)),
            Self::CurveTo(a, b, p) => Self::CurveTo(t.apply(a), t.apply(b), t.apply(p)),
            Self::Close => Self::Close,
        }
    }
}

/// 包含控制点的保守外接框，返回 `[x0, y0, x1, y1]`。
/// 没有点或坐标非有限时返回 None。
pub fn bounds(commands: &[Command]) -> Option<[f32; 4]> {
    let mut min = [f32::INFINITY; 2];
    let mut max = [f32::NEG_INFINITY; 2];
    let mut include = |p: Point| {
        for i in 0..2 {
            if !p[i].is_finite() {
                return None;
            }
            min[i] = min[i].min(p[i]);
            max[i] = max[i].max(p[i]);
        }
        Some(())
    };
    // 没有起始 MoveTo 时，展平器从原点开始。
    if commands
        .iter()
        .find(|c| !matches!(c, Command::Close))
        .is_some_and(|c| !matches!(c, Command::MoveTo(_)))
    {
        include([0., 0.])?;
    }
    for &cmd in commands {
        match cmd {
            Command::MoveTo(p) | Command::LineTo(p) => include(p)?,
            Command::QuadTo(c, p) => {
                include(c)?;
                include(p)?;
            }
            Command::CurveTo(a, b, p) => {
                include(a)?;
                include(b)?;
                include(p)?;
            }
            Command::Close => {}
        }
    }
    (min[0] <= max[0]).then_some([min[0], min[1], max[0], max[1]])
}

/// 遮罩的整数边界。坐标原点由使用者决定。
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Placement {
    /// 左边界。
    pub left: i32,
    /// 上边界。
    pub top: i32,
    /// 物理宽度。
    pub width: u32,
    /// 物理高度。
    pub height: u32,
}
impl Mask {
    /// 将覆盖率与位置分开，供图集和离屏输出使用。
    pub fn into_parts(self) -> (Vec<u8>, Placement) {
        (
            self.pixels,
            Placement {
                left: self.left,
                top: self.top,
                width: self.width,
                height: self.height,
            },
        )
    }
}
