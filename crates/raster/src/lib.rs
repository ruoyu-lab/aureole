//! 在物理像素坐标中填充或描边矢量路径，输出左上原点、每像素一字节的覆盖率。
//! 填充使用物理坐标，描边还支持先展开轮廓再做仿射变换。
#![forbid(unsafe_code)]

mod area;
mod columns;
mod scan;
mod stroke;
mod waveform;
pub use waveform::{Waveform,WaveformFrame,WaveformStats};
pub use stroke::{Cap, Join, Stroke, Stroker};

mod geometry;
mod path_data;
pub use geometry::{Placement, Transform, bounds};
pub use path_data::parse as parse_path;

/// 路径中的横纵坐标。
pub type Point = [f32; 2];

/// 路径指令。新子路径、结束输入都会隐式闭合上一个轮廓。
#[derive(Clone, Copy, Debug)]
pub enum Command {
    /// 移动到子路径起点。
    MoveTo(Point),
    /// 直线终点。
    LineTo(Point),
    /// 二次曲线的控制点、终点。
    QuadTo(Point, Point),
    /// 三次曲线的两个控制点、终点。
    CurveTo(Point, Point, Point),
    /// 回到当前子路径起点。
    Close,
}

/// 多个轮廓重叠时的填充规则。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fill {
    /// 绕数不为零时填充。
    NonZero,
    /// 穿过奇数条边时填充。
    EvenOdd,
}

/// 输出范围。
#[derive(Clone, Copy, Debug)]
pub enum Target {
    /// 包含控制点的整数外接框，参数为允许的最大边长。
    Bounds(u32),
    /// 裁剪到原点为 (0, 0) 的固定画布，参数为宽、高。
    Canvas(u32, u32),
}

/// 每行紧密排列的灰度覆盖率。0 透明，255 完全覆盖。
#[derive(Debug, Default)]
pub struct Mask {
    /// 左边界，物理像素。
    pub left: i32,
    /// 上边界，物理像素。
    pub top: i32,
    /// 每行字节数。
    pub width: u32,
    /// 行数。
    pub height: u32,
    /// 逐行覆盖率。
    pub pixels: Vec<u8>,
}

/// 栅格化失败原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 坐标非有限或超出支持范围。
    InvalidPoint,
    /// 遮罩尺寸超过目标限制。
    TooLarge,
    /// 线宽、尖角限制或虚线参数无效。
    InvalidStroke,
    /// 细分或扫描的工作量超过上限。
    TooComplex,
}

#[derive(Clone, Copy)]
struct Edge {
    top: f64,
    bottom: f64,
    x: f64,
    end: f64,
    slope: f64,
    winding: i32,
}

type Vertex = [f64; 2];

#[derive(Default)]
struct Path {
    points: Vec<Vertex>,
    ends: Vec<usize>,
    min: Vertex,
    max: Vertex,
    remaining: usize,
}

// WASM SIMD128 的两个 f64 通道分别推进横纵坐标，与标量使用相同的加法顺序。
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn emit(out: &mut Vec<Vertex>, n: usize, pos: Vertex, delta: Vertex, accel: Vertex, jerk: Vertex) {
    use core::arch::wasm32::*;
    let pair = |[x, y]: Vertex| f64x2(x, y);
    let [mut p, mut d, mut a, j] = [pos, delta, accel, jerk].map(pair);
    out.extend((1..n).map(|_| {
        p = f64x2_add(p, d);
        d = f64x2_add(d, a);
        a = f64x2_add(a, j);
        [f64x2_extract_lane::<0>(p), f64x2_extract_lane::<1>(p)]
    }));
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn emit(
    out: &mut Vec<Vertex>,
    n: usize,
    mut pos: Vertex,
    mut delta: Vertex,
    mut accel: Vertex,
    jerk: Vertex,
) {
    out.extend((1..n).map(|_| {
        for i in 0..2 {
            pos[i] += delta[i];
            delta[i] += accel[i];
            accel[i] += jerk[i];
        }
        pos
    }));
}

impl Path {
    fn point(&mut self, p: Point) -> Result<Vertex, Error> {
        let v = p.map(f64::from);
        for (axis, &n) in v.iter().enumerate() {
            if !n.is_finite() || n.abs() > f64::from(i32::MAX) {
                return Err(Error::InvalidPoint);
            }
            self.min[axis] = self.min[axis].min(n);
            self.max[axis] = self.max[axis].max(n);
        }
        Ok(v)
    }

    fn push(&mut self, p: Vertex) -> Result<(), Error> {
        self.remaining = self.remaining.checked_sub(1).ok_or(Error::TooComplex)?;
        self.points.push(p);
        Ok(())
    }

    fn close(&mut self) {
        if self.points.len() > self.ends.last().copied().unwrap_or(0) {
            self.ends.push(self.points.len());
        }
    }

    // 线性插值的逐轴最大误差 <= max |B''| / (8 n²)。二次曲线的二阶导数为常量，
    // 三次曲线的二阶导数在两个端点值之间。按每段曲率选 n，误差不超过 1/64 像素。
    fn curve(&mut self, a: Vertex, b: Vertex, c: Vertex, d: Option<Vertex>) -> Result<(), Error> {
        let diff = |p: Vertex, q: Vertex, r: Vertex| {
            (p[0] - 2. * q[0] + r[0])
                .abs()
                .max((p[1] - 2. * q[1] + r[1]).abs())
        };
        let curvature = match d {
            None => 2. * diff(a, b, c),
            Some(end) => 6. * diff(a, b, c).max(diff(b, c, end)),
        };
        let n = (curvature * 8.).sqrt().ceil().max(1.) as usize;
        // 三次曲线弯曲不均时，分别按两半的二阶导数上界细分。
        if let Some(d) = d
            && n >= 24
        {
            let mid = |p: Vertex, q: Vertex| [(p[0] + q[0]) * 0.5, (p[1] + q[1]) * 0.5];
            let ab = mid(a, b);
            let cd = mid(c, d);
            let bc = mid(b, c);
            let abc = mid(ab, bc);
            let bcd = mid(bc, cd);
            let m = mid(abc, bcd);
            let center = diff(ab, abc, m); // 两半共用的二阶差分
            let left = (48. * diff(a, ab, abc).max(center)).sqrt().ceil().max(1.) as usize;
            let right = (48. * diff(bcd, cd, d).max(center)).sqrt().ceil().max(1.) as usize;
            if left + right + 2 < n {
                self.segment(a, ab, abc, Some(m), left)?;
                return self.segment(m, bcd, cd, Some(d), right);
            }
        }
        self.segment(a, b, c, d, n)
    }

    fn segment(
        &mut self,
        a: Vertex,
        b: Vertex,
        c: Vertex,
        d: Option<Vertex>,
        n: usize,
    ) -> Result<(), Error> {
        if n > self.remaining {
            return Err(Error::TooComplex);
        }
        self.remaining -= n;

        // 前向差分。对各轴同时推进位置、一阶和二阶差分，最后一个点用精确端点。
        let h = 1. / n as f64;

        let mut delta = [0.; 2];
        let mut accel = [0.; 2];
        let mut jerk = [0.; 2];
        for i in 0..2 {
            let u = b[i] - a[i];
            let v = c[i] - b[i] - u;
            let (linear, quad, cubic) = if let Some(d) = d {
                (
                    3. * h * u,
                    3. * h * h * v,
                    h * h * h * (d[i] - 2. * c[i] + b[i] - v),
                )
            } else {
                (2. * h * u, h * h * v, 0.)
            };
            delta[i] = linear + quad + cubic;
            accel[i] = 2. * quad + 6. * cubic;
            jerk[i] = 6. * cubic;
        }
        emit(&mut self.points, n, a, delta, accel, jerk);
        self.points.push(d.unwrap_or(c));
        Ok(())
    }

    fn build(
        &mut self,
        commands: impl IntoIterator<Item = Command>,
        mut closed: impl FnMut(usize),
    ) -> Result<(), Error> {
        self.points.clear();
        self.ends.clear();
        self.min = [f64::INFINITY; 2];
        self.max = [f64::NEG_INFINITY; 2];
        self.remaining = 1 << 20;
        let commands = commands.into_iter();
        self.points.reserve(commands.size_hint().0.min(4096));
        let mut current = [0.; 2];
        let mut start = None;
        for cmd in commands {
            if start.is_none() && !matches!(cmd, Command::MoveTo(_) | Command::Close) {
                self.point(current.map(|v| v as f32))?;
                self.push(current)?;
                start = Some(current);
            }
            current = match cmd {
                Command::MoveTo(p) => {
                    self.close();
                    let v = self.point(p)?;
                    self.push(v)?;
                    start = Some(v);
                    v
                }
                Command::Close => {
                    if start.is_some() {
                        closed(self.ends.len());
                    }
                    self.close();
                    start.take().unwrap_or(current)
                }
                Command::LineTo(p) => {
                    let end = self.point(p)?;
                    self.push(end)?;
                    end
                }
                Command::QuadTo(p, q) => {
                    let b = self.point(p)?;
                    let end = self.point(q)?;
                    self.curve(current, b, end, None)?;
                    end
                }
                Command::CurveTo(p, q, r) => {
                    let b = self.point(p)?;
                    let c = self.point(q)?;
                    let end = self.point(r)?;
                    self.curve(current, b, c, Some(end))?;
                    end
                }
            };
        }
        self.close();
        Ok(())
    }

    fn edges(&self, edges: &mut Vec<Edge>) {
        edges.clear();
        // 一点最多生成一条边。小路径一次留足，长路径可能有大量水平边，限制预留量。
        edges.reserve(self.points.len().min(256));
        let mut start = 0;
        for &end in &self.ends {
            let mut prev = self.points[end - 1];
            for &p in &self.points[start..end] {
                let a = prev;
                prev = p;
                if a[1] == p[1] {
                    continue;
                }
                let ([x, top], [end, bottom], winding) =
                    if a[1] < p[1] { (a, p, 1) } else { (p, a, -1) };
                edges.push(Edge {
                    top,
                    bottom,
                    x,
                    end,
                    slope: (end - x) / (bottom - top),
                    winding,
                });
            }
            start = end;
        }
    }
}

/// 可重复使用的栅格化工作区，每个任务独占一份。
#[derive(Default)]
pub struct Rasterizer {
    path: Path,
    edges: Vec<Edge>,
    area: area::Area,
    sweep: scan::Workspace,
    columns: columns::Columns,
}

impl Rasterizer {
    /// 内部向量保留的堆容量（字节），不含调用者拥有的输出。
    pub fn workspace_bytes(&self) -> usize {
        self.path.points.capacity() * size_of::<Vertex>()
            + self.path.ends.capacity() * size_of::<usize>()
            + self.edges.capacity() * size_of::<Edge>()
            + self.area.bytes()
            + self.sweep.bytes()
            + self.columns.bytes()
    }

    /// 复用路径、扫描缓冲和调用方的像素存储。失败后仍可继续使用工作区。
    pub fn fill_into(
        &mut self,
        commands: impl IntoIterator<Item = Command>,
        rule: Fill,
        target: Target,
        mask: &mut Mask,
    ) -> Result<(), Error> {
        self.path.build(commands, |_| {})?;
        self.draw(rule, target, mask, false)
    }

    fn draw(
        &mut self,
        rule: Fill,
        target: Target,
        mask: &mut Mask,
        certified_outline: bool,
    ) -> Result<(), Error> {
        let path = &self.path;
        let (left, top, width, height) = match target {
            Target::Canvas(w, h) => (0, 0, w, h),
            Target::Bounds(limit) => {
                if path.points.is_empty() || path.min[1] == path.max[1] {
                    mask.pixels.clear();
                    mask.width = 0;
                    mask.height = 0;
                    mask.top = 0;
                    mask.left = 0;
                    return Ok(());
                }
                let [x, y] = path.min.map(f64::floor);
                let [r, b] = path.max.map(f64::ceil);
                let (w, h) = ((r - x) as u32, (b - y) as u32);
                if w > limit || h > limit {
                    return Err(Error::TooLarge);
                }
                (x as i32, y as i32, w, h)
            }
        };
        if width.max(height) > 65536 || u64::from(width) * u64::from(height) > 64 << 20 {
            return Err(Error::TooLarge);
        }
        let simple = (certified_outline && (width as u64 + 1) * height as u64 <= 1 << 20)
            || area::eligible(path, width, height);
        mask.left = left;
        mask.top = top;
        mask.width = width;
        mask.height = height;
        mask.pixels.clear();
        mask.pixels.resize((width * height) as usize, 0);
        if !mask.pixels.is_empty() && !path.points.is_empty() {
            if simple {
                self.area.draw(path, mask);
            } else {
                path.edges(&mut self.edges);
                match scan::draw(&mut self.sweep, &mut self.edges, rule, mask) {
                    // 一条扫描带内交点过密时重新按列积分，覆盖掉未完成的部分。
                    Err(Error::TooComplex) => self.columns.draw(path, rule, target, mask)?,
                    other => other?,
                }
            }
        }
        Ok(())
    }
}

/// 填充一个路径。自动范围保留负坐标；固定范围会裁掉画布外的部分。
/// 遮罩最多 64 MiB，单边最多 65536 像素。空路径可得到全透明画布。
pub fn fill(
    commands: impl IntoIterator<Item = Command>,
    rule: Fill,
    target: Target,
) -> Result<Mask, Error> {
    let mut mask = Mask::default();
    Rasterizer::default().fill_into(commands, rule, target, &mut mask)?;
    Ok(mask)
}
