//! 把中心线展开成有方向的闭合轮廓。以非零绕数一次填充，交叠处只合成一次。
pub(crate) mod envelope;
use super::{Command, Error, Fill, Mask, Path, Rasterizer, Target, Transform, Vertex};

/// 开放路径或每一段虚线的端点形状。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cap {
    /// 平头。
    Butt,
    /// 圆头。
    Round,
    /// 沿切线伸出半个线宽的方头。
    Square,
}

/// 线段相接处的外侧轮廓。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Join {
    /// 尖角，超出限制后斜切。
    Miter,
    /// 圆角。
    Round,
    /// 斜切角。
    Bevel,
}

/// 与输入坐标使用相同物理像素单位的描边参数。
#[derive(Clone, Copy, Debug)]
pub struct Stroke<'a> {
    /// 正线宽。
    pub width: f32,
    /// 端点。
    pub cap: Cap,
    /// 连接方式。
    pub join: Join,
    /// 尖角长度与半线宽之比的上限，至少为 1。
    pub miter_limit: f32,
    /// 画线和留白的长度交替排列，均为正数。空切片表示实线。
    pub dashes: &'a [f32],
    /// 从图案中此位置开始，允许负值。
    pub offset: f32,
}

impl Stroke<'_> {
    /// 默认平头、尖角实线。
    pub fn new(width: f32) -> Self {
        Self {
            width,
            cap: Cap::Butt,
            join: Join::Miter,
            miter_limit: 4.,
            dashes: &[],
            offset: 0.,
        }
    }
}

/// 可复用的描边工作区。一次调用内的所有子路径共用同一张遮罩。
#[derive(Default)]
pub struct Stroker {
    center: Path,
    envelope: envelope::Envelope,
    closed: Vec<usize>,
    dashed: Vec<Vertex>,
    seam: Vec<Vertex>,
    directions: Vec<Direction>,
    raster: Rasterizer,
}

impl Stroker {
    /// 工作区保留的堆容量，不含调用者的输出。
    pub fn workspace_bytes(&self) -> usize {
        self.raster.workspace_bytes()
            + self.envelope.bytes()
            + (self.center.points.capacity() + self.dashed.capacity() + self.seam.capacity())
                * size_of::<Vertex>()
            + (self.closed.capacity() + self.center.ends.capacity()) * size_of::<usize>()
            + self.directions.capacity() * size_of::<Direction>()
    }

    /// 展平曲线、按弧长切分虚线、生成描边轮廓，写入单通道覆盖率。
    pub fn stroke_into(
        &mut self,
        commands: impl IntoIterator<Item = Command>,
        style: Stroke<'_>,
        target: Target,
        mask: &mut Mask,
    ) -> Result<(), Error> {
        self.draw(commands, style, target, mask, None)
    }

    /// 以路径单位定义线宽与图案，先展开轮廓再做仿射变换。
    /// 按 SVG 语义允许零长度的虚线段（圆头点线），全零图案视为实线。
    pub fn stroke_transformed_into(
        &mut self,
        commands: &[Command],
        style: Stroke<'_>,
        t: Transform,
        target: Target,
        mask: &mut Mask,
    ) -> Result<(), Error> {
        let [a, b, c, d] = t.linear;
        if t.linear.into_iter().chain(t.offset).any(|v| !v.is_finite()) {
            return Err(Error::InvalidPoint);
        }
        // 最大奇异值给出所有方向的缩放上界。先在这个精度下展平和切分，
        // 再将余下的线性变换施加到轮廓，避免非等比缩放改变虚线相位。
        let uniform = b == 0. && c == 0. && a == d && a > 0.;
        let scale = if uniform {
            a
        } else {
            // 取不小于上界的二次幂。两次反向缩放只改变指数，
            // 防止 2/3 这类系数把恰在整数边界的轮廓多撑出一列。
            let bound = ((a + d).hypot(b - c) + (a - d).hypot(b + c)) * 0.5;
            bound.log2().ceil().exp2()
        };
        if scale <= 0. || !scale.is_finite() {
            return Err(Error::InvalidPoint);
        }
        let (first, last) = if uniform {
            (t, Transform::IDENTITY)
        } else {
            (
                Transform::scale(scale, scale),
                Transform {
                    linear: t.linear.map(|v| v / scale),
                    offset: t.offset,
                },
            )
        };
        let mut pair = [0.; 2];
        let many;
        let dashes: &[f32] = if style.dashes.iter().all(|&v| v == 0.) {
            &[]
        } else if scale == 1. {
            style.dashes
        } else if let [on, off] = style.dashes {
            pair[0] = on * scale;
            pair[1] = off * scale;
            &pair
        } else {
            many = style.dashes.iter().map(|v| v * scale).collect::<Vec<_>>();
            &many
        };
        let scaled = Stroke {
            width: style.width * scale,
            offset: style.offset * scale,
            dashes,
            ..style
        };
        self.draw(
            commands.iter().map(|c| c.transform(first)),
            scaled,
            target,
            mask,
            Some(last),
        )
    }

    fn draw(
        &mut self,
        commands: impl IntoIterator<Item = Command>,
        style: Stroke<'_>,
        target: Target,
        mask: &mut Mask,
        transform: Option<Transform>,
    ) -> Result<(), Error> {
        if !style.width.is_finite()
            || style.width <= 0.
            || !style.miter_limit.is_finite()
            || style.miter_limit < 1.
            || !style.offset.is_finite()
            || style
                .dashes
                .iter()
                .any(|&d| !d.is_finite() || d < 0. || (transform.is_none() && d == 0.))
            || (!style.dashes.is_empty() && style.dashes.iter().all(|&d| d == 0.))
        {
            return Err(Error::InvalidStroke);
        }
        if style.width > 131072. {
            return Err(Error::TooLarge);
        }
        self.closed.clear();
        let mut curved = false;
        self.center.build(
            commands
                .into_iter()
                .inspect(|c| curved |= matches!(c, Command::QuadTo(..) | Command::CurveTo(..))),
            |i| self.closed.push(i),
        )?;
        let radius = f64::from(style.width) * 0.5;
        let post = transform.filter(|t| *t != Transform::IDENTITY);
        let round = post.is_none()
            && style.cap == Cap::Round
            && style.join == Join::Round
            && style.dashes.is_empty()
            && self.center.ends.len() == 1
            && self.closed.is_empty();
        let graph = &self.center.points;
        let dense = round
            && graph.len() > 64
            && (graph.len() >= 65_536
                || (curved && graph.len() >= 256)
                || graph.windows(2).any(|p| (p[1][1] - p[0][1]).abs() > 16.));
        if dense && self.envelope.draw(graph, radius, target, mask)? {
            return Ok(());
        }
        let out = &mut self.raster.path;
        out.points.clear();
        out.ends.clear();
        out.min = [f64::INFINITY; 2];
        out.max = [f64::NEG_INFINITY; 2];
        out.remaining = 1 << 20;
        let mut outline = Outline {
            out,
            style,
            radius,
            dirs: &mut self.directions,
        };
        let mut first = 0;
        let mut closed = self.closed.iter().copied().peekable();
        for (i, &stop) in self.center.ends.iter().enumerate() {
            let points = &self.center.points[first..stop];
            first = stop;
            let ring = closed.next_if_eq(&i).is_some();
            if points.len() < 2 {
                continue;
            }
            if style.dashes.is_empty() {
                outline.run(points, ring)?;
            } else {
                dash(points, ring, &mut outline, &mut self.dashed, &mut self.seam)?;
            }
        }
        if let Some(t) = post {
            out.min = [f64::INFINITY; 2];
            out.max = [f64::NEG_INFINITY; 2];
            let [a, b, c, d] = t.linear.map(f64::from);
            let [tx, ty] = t.offset.map(f64::from);
            for p in &mut out.points {
                let [x, y] = *p;
                *p = [a * x + c * y + tx, b * x + d * y + ty];
                for (axis, &v) in p.iter().enumerate() {
                    if !v.is_finite() || v.abs() > f64::from(i32::MAX) {
                        return Err(Error::InvalidPoint);
                    }
                    out.min[axis] = out.min[axis].min(v);
                    out.max[axis] = out.max[axis].max(v);
                }
            }
        }
        let simple = disjoint(out);
        if !simple
            && round
            && !dense
            && self
                .envelope
                .draw(&self.center.points, radius, target, mask)?
        {
            return Ok(());
        }
        // 大量交叉边逐个求交很昂贵。密集路径按列求非零区间；很细的线保留解析扫描。
        let path = &self.raster.path;
        if !simple && path.points.len() > 500 && style.width >= 1. {
            return self.raster.columns.draw(path, Fill::NonZero, target, mask);
        }
        self.raster.draw(Fill::NonZero, target, mask, simple)
    }
}

#[derive(Clone, Copy)]
struct Direction {
    tangent: Vertex,
    len: f64,
}

fn add([x, y]: Vertex, [u, v]: Vertex) -> Vertex {
    [x + u, y + v]
}
fn sub([x, y]: Vertex, [u, v]: Vertex) -> Vertex {
    [x - u, y - v]
}
fn mul([x, y]: Vertex, k: f64) -> Vertex {
    [x * k, y * k]
}
fn dot([x, y]: Vertex, [u, v]: Vertex) -> f64 {
    x * u + y * v
}
fn normal([x, y]: Vertex) -> Vertex {
    [-y, x]
}

struct Outline<'a> {
    out: &'a mut Path,
    dirs: &'a mut Vec<Direction>,
    style: Stroke<'a>,
    radius: f64,
}

impl Outline<'_> {
    fn push(&mut self, p: Vertex) -> Result<(), Error> {
        for (i, v) in p.into_iter().enumerate() {
            if !v.is_finite() || v.abs() > i32::MAX as f64 {
                return Err(Error::InvalidPoint);
            }
            self.out.min[i] = self.out.min[i].min(v);
            self.out.max[i] = self.out.max[i].max(v);
        }
        self.out.push(p)
    }
    fn offset(&mut self, p: Vertex, n: Vertex) -> Result<(), Error> {
        self.push(add(p, mul(n, self.radius)))
    }
    // 两端方向为单位向量。由弓高限制控制圆弧精度，不为每个点调用三角函数。
    fn arc(&mut self, p: Vertex, a: Vertex, b: Vertex) -> Result<(), Error> {
        let sum = add(a, b);
        let length = dot(sum, sum).sqrt();
        if length > 0. && (2. - length) * self.radius > 1. / 32. {
            let mid = mul(sum, 1. / length);
            self.arc(p, a, mid)?;
            self.arc(p, mid, b)?;
        } else {
            self.offset(p, b)?;
        }
        Ok(())
    }

    fn join(&mut self, p: Vertex, prev: Direction, next: Direction) -> Result<(), Error> {
        let a = prev.tangent;
        let b = next.tangent;
        let n = normal(a);
        let m = normal(b);
        let turn = dot(n, b);
        let denom = 1. + dot(a, b);
        if denom > 1e-10 {
            // 内侧交点必须落在相邻的两条线段内，极短边或折返时保留各自的矩形边界。
            let inner = turn >= 0.;
            let limit = f64::from(self.style.miter_limit);
            let merge = if inner {
                self.radius * turn <= 0.5 * prev.len.min(next.len) * denom
            } else {
                match self.style.join {
                    Join::Miter => 2. <= limit * limit * denom,
                    Join::Round => {
                        2. * self.radius * self.radius <= (self.radius + 1. / 64.).powi(2) * denom
                    }
                    Join::Bevel => false,
                }
            };
            if merge {
                return self.offset(p, mul(add(n, m), 1. / denom));
            }
        }
        self.offset(p, n)?;
        if turn > 0. {
            self.push(p)?;
        } else if self.style.join == Join::Round {
            if denom < 1e-10 {
                self.arc(p, n, a)?;
                return self.arc(p, a, m);
            }
            return self.arc(p, n, m);
        }
        self.offset(p, m)
    }

    fn run(&mut self, points: &[Vertex], ring: bool) -> Result<(), Error> {
        // 跳过重复点，同时保留显式闭合与首尾恰好相等这两种路径的区别。
        self.dirs.clear();
        let mut last = points[0];
        for &p in points[1..].iter().chain(ring.then_some(&points[0])) {
            let d = sub(p, last);
            let len = dot(d, d).sqrt();
            if len > 0. {
                self.dirs.push(Direction {
                    tangent: mul(d, 1. / len),
                    len,
                });
                last = p;
            }
        }
        if self.dirs.is_empty() {
            let p = points[0];
            match self.style.cap {
                Cap::Butt => return Ok(()),
                Cap::Round => {
                    self.offset(p, [1., 0.])?;
                    for (a, b) in [
                        ([1., 0.], [0., -1.]),
                        ([0., -1.], [-1., 0.]),
                        ([-1., 0.], [0., 1.]),
                        ([0., 1.], [1., 0.]),
                    ] {
                        self.arc(p, a, b)?;
                    }
                }
                Cap::Square => {
                    for n in [[1., 1.], [1., -1.], [-1., -1.], [-1., 1.]] {
                        self.offset(p, n)?;
                    }
                }
            }
            self.out.close();
            return Ok(());
        }
        for reverse in [false, true] {
            let count = self.dirs.len();
            let direction = |d: Direction| {
                if reverse {
                    Direction {
                        tangent: mul(d.tangent, -1.),
                        ..d
                    }
                } else {
                    d
                }
            };
            let mut prev = direction(self.dirs[if reverse { 0 } else { count - 1 }]);
            let mut p = if ring || !reverse { points[0] } else { last };
            let mut i = 0;
            for j in 0..points.len() - 1 + usize::from(ring) {
                let k = if reverse {
                    points.len() + usize::from(ring) - 2 - j
                } else {
                    j + 1
                };
                let q = points.get(k).copied().unwrap_or(points[0]);
                if p == q {
                    continue;
                }
                let next = direction(self.dirs[if reverse { count - 1 - i } else { i }]);
                if ring || i != 0 {
                    self.join(p, prev, next)?;
                } else {
                    let t = next.tangent;
                    let n = normal(t);
                    let c = if self.style.cap == Cap::Square {
                        sub(p, mul(t, self.radius))
                    } else {
                        p
                    };
                    self.offset(c, mul(n, -1.))?;
                    if self.style.cap == Cap::Round {
                        self.arc(c, mul(n, -1.), mul(t, -1.))?;
                        self.arc(c, mul(t, -1.), n)?;
                    } else {
                        self.offset(c, n)?;
                    }
                }
                i += 1;
                prev = next;
                p = q;
            }
            if ring {
                self.out.close();
            }
        }
        if !ring {
            self.out.close();
        }
        Ok(())
    }
}

// 在同一条子路径内保持相位，直到进入空白才结束一段。闭合路径的首尾
// 若属于同一条实段，需要拼回一次转角，不能在闭合点重复加端帽。
fn flush(run: &mut [Vertex], out: &mut Outline<'_>, ring: bool) -> Result<(), Error> {
    if !ring && out.style.cap == Cap::Round && out.style.join == Join::Round && run.len() >= 4 {
        // 圆头虚线在顶点附近切断时，极短的首尾边会在内侧形成回折。
        // 仅当中间点到替代线段的距离小于 1/64 像素才合并，弧长和相位不变。
        let redundant = |a: Vertex, b: Vertex, c: Vertex| {
            let u = sub(b, a);
            let v = sub(c, a);
            let k = dot(u, v);
            let vv = dot(v, v);
            k >= 0. && k <= vv && vv > 0. && dot(normal(u), v).powi(2) * 4096. <= vv
        };
        let n = run.len();
        let left = redundant(run[0], run[1], run[2]);
        if left {
            run[1] = run[0];
        }
        let right = redundant(run[n - 3], run[n - 2], run[n - 1]);
        if right {
            run[n - 2] = run[n - 1];
        }
        out.run(&run[usize::from(left)..n - usize::from(right)], false)
    } else {
        out.run(run, ring)
    }
}
fn dash(
    points: &[Vertex],
    ring: bool,
    out: &mut Outline<'_>,
    run: &mut Vec<Vertex>,
    seam: &mut Vec<Vertex>,
) -> Result<(), Error> {
    let pattern = out.style.dashes;
    let period = pattern.iter().map(|&v| f64::from(v)).sum::<f64>()
        * if pattern.len() % 2 == 1 { 2. } else { 1. };
    let mut skip = f64::from(out.style.offset).rem_euclid(period);
    let mut index = 0;
    let length = |i: usize| f64::from(pattern[i % pattern.len()]);
    while skip > 0. && skip >= length(index) {
        skip -= length(index);
        index += 1;
    }
    let mut left = length(index) - skip;
    let mut first = ring && index % 2 == 0;
    run.clear();
    seam.clear();
    let mut a = points[0];
    let mut steps = 0;
    let mut segments = points[1..]
        .iter()
        .chain((ring && points[0] != points[points.len() - 1]).then_some(&points[0]))
        .peekable();
    while let Some(&b) = segments.next() {
        let vector = sub(b, a);
        let len = dot(vector, vector).sqrt();
        let mut walked = 0.;
        let mut start = a;
        while walked < len {
            steps += 1;
            if steps > 1 << 20 {
                return Err(Error::TooComplex);
            }
            if left == 0. {
                // 零长度实段仍有端帽。只推进图案下标，不推进几何距离。
                if index % 2 == 0 {
                    out.run(&[start, start], false)?;
                }
                index += 1;
                left = length(index);
                continue;
            }
            let take = left.min(len - walked);
            let stop = if take == len - walked {
                len
            } else {
                walked + take
            };
            if stop <= walked {
                return Err(Error::TooComplex);
            }
            let end = if stop == len {
                b
            } else {
                add(a, mul(vector, stop / len))
            };
            if index % 2 == 0 {
                if run.is_empty() {
                    run.push(start);
                }
                run.push(end);
            }
            left -= take;
            if left == 0. {
                if ring && stop == len && segments.peek().is_none() {
                    break;
                }
                if !run.is_empty() {
                    if first {
                        std::mem::swap(run, seam);
                        first = false;
                    } else {
                        flush(run, out, false)?;
                        run.clear();
                    }
                }
                index += 1;
                left = length(index);
            }
            start = end;
            walked = stop;
        }
        a = b;
    }
    if !run.is_empty() {
        if !seam.is_empty() {
            run.extend_from_slice(&seam[1..]);
        }
        flush(run, out, first)?;
    } else if !seam.is_empty() {
        flush(seam, out, false)?;
    }
    Ok(())
}

// 沿主轴从最小点同时遍历轮廓的两侧。两条折线都单调且在每个分段
// 两端的上下关系不变，则内部绕数最多一圈，可以直接积分。
fn simple<const AXIS: usize>(v: &[Vertex]) -> bool {
    let (mut lo, mut hi) = (0, 0);
    for (i, p) in v.iter().enumerate() {
        if p[AXIS] < v[lo][AXIS] {
            lo = i;
        }
        if p[AXIS] > v[hi][AXIS] {
            hi = i;
        }
    }
    if hi == lo {
        return false;
    }
    let (mut i, mut j) = (lo, lo);
    let (mut pos, mut neg) = (false, false);
    while i != hi && j != hi {
        let l = if i + 1 == v.len() { 0 } else { i + 1 };
        let r = if j == 0 { v.len() - 1 } else { j - 1 };
        let (a, b, c, d) = (v[i], v[l], v[j], v[r]);
        let (x, u, y, w) = (a[AXIS], b[AXIS], c[AXIS], d[AXIS]);
        if x > u || y > w {
            return false;
        }
        if x < u && y < w {
            let side = |a: Vertex, b: Vertex, p: Vertex| {
                (b[AXIS] - a[AXIS]) * (p[1 - AXIS] - a[1 - AXIS])
                    - (p[AXIS] - a[AXIS]) * (b[1 - AXIS] - a[1 - AXIS])
            };
            let s = if x >= y {
                side(c, d, a)
            } else {
                -side(a, b, c)
            };
            let t = if u <= w {
                side(c, d, b)
            } else {
                -side(a, b, d)
            };
            pos |= s > 0. || t > 0.;
            neg |= s < 0. || t < 0.;
            if pos && neg {
                return false;
            }
        }
        if u <= w {
            i = l;
        }
        if w <= u {
            j = r;
        }
    }
    while i != hi {
        if v[i][AXIS] != v[hi][AXIS] {
            return false;
        }
        i = if i + 1 == v.len() { 0 } else { i + 1 };
    }
    while j != hi {
        if v[j][AXIS] != v[hi][AXIS] {
            return false;
        }
        j = if j == 0 { v.len() - 1 } else { j - 1 };
    }
    true
}
fn disjoint(p: &Path) -> bool {
    let mut first = 0;
    let mut older = f64::NEG_INFINITY;
    let mut prev = [f64::NEG_INFINITY; 4];
    for &end in &p.ends {
        let points = &p.points[first..end];
        if p.ends.len() > 1 {
            let mut b = [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ];
            for &[x, y] in points {
                b[0] = b[0].min(x);
                b[1] = b[1].min(y);
                b[2] = b[2].max(x);
                b[3] = b[3].max(y);
            }
            if b[0] < older
                || (b[0] < prev[2] && b[2] > prev[0] && b[1] < prev[3] && b[3] > prev[1])
            {
                return false;
            }
            older = older.max(prev[2]);
            prev = b;
            let center = [(b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5];
            if super::area::star::<false>(points, center, 0.) != 0 {
                first = end;
                continue;
            }
        }
        if !simple::<0>(points) && !simple::<1>(points) {
            return false;
        }
        first = end;
    }
    true
}
