//! 以顶点和像素行为界切出水平带。带内按绕数找出真正的内外边界，
//! 把每条边右侧的面积记成一阶差分，每行只做一次前缀和。
use super::{Edge, Error, Fill, Mask};

impl Edge {
    fn at(&self, y: f64) -> f64 {
        // 相接两段恰好使用同一个端点，避免异常小的缝隙或伪交点。
        if y == self.bottom {
            self.end
        } else {
            self.x + (y - self.top) * self.slope
        }
    }
}

// 行里只有边界处有差分，64 列共用一个位图。连续的内部与外部区间直接填充。
#[derive(Default)]
struct Row {
    values: Vec<f64>,
    dirty: Vec<u64>,
}
impl Row {
    fn finish(&mut self, dst: &mut [u8]) {
        let mut area = 0.;
        let mut start = 0;
        for (k, word) in self.dirty.iter_mut().enumerate() {
            let mut bits = std::mem::take(word);
            while bits != 0 {
                let i = k * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if i > start && area > 0. {
                    dst[start..i].fill((area * 255. + 0.5) as u8);
                }
                area += std::mem::take(&mut self.values[i]);
                start = i;
            }
        }
        if area > 0. {
            dst[start..].fill((area * 255. + 0.5) as u8);
        }
    }

    // 从 (a, top) 到 (b, bottom) 的边，每个水平切片从交点向右填充。
    // 边在同一列里时，像素覆盖率是梯形面积；跨列时按垂直网格线切开。
    // 左边界之外的部分仍计入首列绕数，右边界之外不产生贡献。
    fn deposit(&mut self, a: f64, b: f64, weight: f64) {
        deposit(&mut self.values, &mut self.dirty, a, b, weight);
    }
}
pub(super) fn deposit(row: &mut [f64], bits: &mut [u64], a: f64, b: f64, weight: f64) {
    let w = row.len() - 1;
    let (lo, hi) = (a.min(b), a.max(b));
    if lo >= w as f64 {
        return;
    }
    if hi <= 0. {
        bits[0] |= 1;
        row[0] += weight;
        return;
    }
    let first = lo as usize;
    let last = hi as usize;
    if lo >= 0. && first == last {
        bits[first / 64] |= 1 << (first % 64);
        bits[(first + 1) / 64] |= 1 << ((first + 1) % 64);
        let right = weight * ((lo + hi) * 0.5 - first as f64);
        row[first] += weight - right;
        row[first + 1] += right;
        return;
    }
    let end = (hi.ceil() as usize).min(w);
    // 一次标记整段边界。横跨三列以上时内列等差，成批累加。
    let from = first / 64;
    let to = end / 64;
    let head = u64::MAX << (first % 64);
    let tail = u64::MAX >> (63 - end % 64);
    if from == to {
        bits[from] |= head & tail;
    } else {
        bits[from] |= head;
        bits[from + 1..to].fill(u64::MAX);
        bits[to] |= tail;
    }
    let density = weight / (hi - lo);
    if lo >= 0. && hi <= w as f64 && end >= first + 3 {
        let left = first as f64 + 1. - lo;
        let right = hi + 1. - end as f64;
        let k = density * 0.5;
        row[first] += left * left * k;
        row[first + 1] += (1. + left * (2. - left)) * k;
        for d in &mut row[first + 2..end - 1] {
            *d += density;
        }
        row[end - 1] += (1. + right * (2. - right)) * k;
        row[end] += right * right * k;
        return;
    }
    if lo < 0. {
        row[0] -= lo * density;
    }
    for i in first..end {
        let x = i as f64;
        let left = (lo - x).max(0.);
        let right = (hi - x).min(1.);
        let mass = density * (right - left);
        let next = mass * 0.5 * (left + right);
        row[i] += mass - next;
        row[i + 1] += next;
    }
}
struct Crossing {
    start: f64,
    end: f64,
    winding: i32,
}

#[derive(Default)]
pub(super) struct Workspace {
    active: Vec<Edge>,
    scan: Scan,
}

impl Workspace {
    pub(super) fn bytes(&self) -> usize {
        self.active.capacity() * size_of::<Edge>()
            + self.scan.crossings.capacity() * size_of::<Crossing>()
            + self.scan.row.values.capacity() * size_of::<f64>()
            + self.scan.row.dirty.capacity() * size_of::<u64>()
    }
}

#[derive(Default)]
struct Scan {
    row: Row,
    crossings: Vec<Crossing>,
    remaining: usize,
}

impl Scan {
    fn band(
        &mut self,
        rule: Fill,
        active: &[Edge],
        mut top: f64,
        bottom: f64,
    ) -> Result<(), Error> {
        if let [a, b] = active {
            // 仅两条边时两种填充规则等价。交点前后各算一个三角形。
            let (a0, a1, b0, b1) = (a.at(top), a.at(bottom), b.at(top), b.at(bottom));
            let h = bottom - top;
            if (a0 - b0) * (a1 - b1) < 0. {
                let t = (b0 - a0) / ((b0 - a0) + (a1 - b1));
                let x = a0 + (a1 - a0) * t;
                self.row.deposit(a0.min(b0), x, h * t);
                self.row.deposit(a0.max(b0), x, -h * t);
                self.row.deposit(x, a1.min(b1), h * (1. - t));
                self.row.deposit(x, a1.max(b1), -h * (1. - t));
            } else {
                self.row.deposit(a0.min(b0), a1.min(b1), h);
                self.row.deposit(a0.max(b0), a1.max(b1), -h);
            }
            return Ok(());
        }
        while top < bottom {
            self.remaining = self
                .remaining
                .checked_sub(active.len())
                .ok_or(Error::TooComplex)?;
            let xs = &mut self.crossings;
            xs.clear();
            xs.extend(active.iter().map(|e| Crossing {
                start: e.at(top),
                end: e.at(bottom),
                winding: e.winding,
            }));
            xs.sort_unstable_by(|a, b| {
                a.start
                    .total_cmp(&b.start)
                    .then_with(|| a.end.total_cmp(&b.end))
            });
            // 同一带内两边可能交叉。最早交点一定来自当前相邻的两条边。
            // 合并数值噪声范围内的重合点，防止在同一交点反复切分。
            // 重新计算交点后，原来相交的边可能仍差几个浮点尾数。先让它们按
            // 出射方向排序，否则旧顺序会遮住下一对即将相交的边。
            let mut first = 0;
            while first < xs.len() {
                let mut next = first + 1;
                while next < xs.len() && xs[next].start - xs[first].start <= 1e-8 {
                    xs[next].start = xs[first].start;
                    next += 1;
                }
                if next > first + 1 {
                    xs[first..next].sort_unstable_by(|a, b| a.end.total_cmp(&b.end));
                }
                first = next;
            }
            let mut fraction = 1.0_f64;
            for pair in xs.windows(2) {
                let (a, b) = (&pair[0], &pair[1]);
                if a.end > b.end {
                    let gap = b.start - a.start;
                    fraction = fraction.min(gap / (gap + (a.end - b.end)));
                }
            }
            let stop = if fraction == 1. {
                bottom
            } else {
                let y = top + fraction * (bottom - top);
                if y <= top {
                    return Err(Error::TooComplex);
                }
                y
            };
            if fraction < 1. {
                for x in &mut *xs {
                    x.end = x.start + fraction * (x.end - x.start);
                }
            }
            let mut winding = 0;
            let mut inside = false;
            for x in &*xs {
                winding += x.winding;
                let next = match rule {
                    Fill::NonZero => winding != 0,
                    Fill::EvenOdd => winding & 1 != 0,
                };
                if next != inside {
                    let weight = if next { stop - top } else { top - stop };
                    self.row.deposit(x.start, x.end, weight);
                    inside = next;
                }
            }
            top = stop;
        }
        Ok(())
    }
}

// 整行内只有一个不自交的梯形，且两侧没有共用像素，直接写出两边覆盖率与中间实色段。
fn span(row: &mut [u8], a: Edge, b: Edge, y: f64) -> bool {
    let (mut l0, mut l1, mut r0, mut r1) = (a.at(y), a.at(y + 1.), b.at(y), b.at(y + 1.));
    if l0 > r0 {
        std::mem::swap(&mut l0, &mut r0);
        std::mem::swap(&mut l1, &mut r1);
    }
    let end = l0.max(l1).ceil() as usize;
    let start = r0.min(r1) as usize;
    if l1 > r1 || end > start || l0.min(l1) < 0. || r0.max(r1) > row.len() as f64 {
        return false;
    }
    row[end..start].fill(255);
    fringe(row, l0, l1, false);
    fringe(row, r0, r1, true);
    true
}

fn fringe(row: &mut [u8], a: f64, b: f64, right: bool) {
    let (lo, hi) = (a.min(b), a.max(b));
    let first = lo as usize;
    let end = hi.ceil() as usize;
    if first == end {
        return;
    }
    let encode = |v: f64| ((if right { 1. - v } else { v }) * 255. + 0.5) as u8;
    if first + 1 == end {
        row[first] = encode(first as f64 + 1. - (lo + hi) * 0.5);
        return;
    }
    // 对边右侧的覆盖长度积分。首尾像素为三角形，中间是线性坡面。
    let inv = 1. / (hi - lo);
    let left = first as f64 + 1. - lo;
    row[first] = encode(left * left * 0.5 * inv);
    for (i, pixel) in row[first + 1..end - 1].iter_mut().enumerate() {
        *pixel = encode((left + i as f64 + 0.5) * inv);
    }
    let tail = hi - (end - 1) as f64;
    row[end - 1] = encode(1. - tail * tail * 0.5 * inv);
}

pub(super) fn draw(
    workspace: &mut Workspace,
    edges: &mut [Edge],
    rule: Fill,
    mask: &mut Mask,
) -> Result<(), Error> {
    let left = f64::from(mask.left);
    for e in &mut *edges {
        e.x -= left;
        e.end -= left;
    }
    if let [a, b] = edges
        && a.x == a.end
        && b.x == b.end
        && a.top == b.top
        && a.bottom == b.bottom
    {
        // 轴对齐矩形的每个像素只需横纵两个覆盖长度相乘。
        let lo = a.x.min(b.x).max(0.);
        let hi = a.x.max(b.x).min(f64::from(mask.width));
        let top = a.top - f64::from(mask.top);
        let bottom = a.bottom - f64::from(mask.top);
        if hi <= lo {
            return Ok(());
        }
        let start = lo as usize;
        let stop = hi.ceil() as usize;
        for (i, row) in mask
            .pixels
            .chunks_exact_mut(mask.width as usize)
            .enumerate()
        {
            let y = i as f64;
            let h = (y + 1.).min(bottom) - y.max(top);
            if h <= 0. {
                continue;
            }
            let alpha = h * 255.;
            row[start..stop].fill((alpha + 0.5) as u8);
            row[start] = (alpha * (hi.min(start as f64 + 1.) - lo) + 0.5) as u8;
            if stop > start + 1 {
                row[stop - 1] = (alpha * (hi - (stop - 1) as f64) + 0.5) as u8;
            }
        }
        return Ok(());
    }
    edges.sort_unstable_by(|a, b| a.top.total_cmp(&b.top));
    let width = mask.width as usize;
    let Workspace { active, scan } = workspace;
    active.clear();
    scan.remaining = 1 << 24;
    // 上一帧可能在带内达到预算上限而中止，重置工作区后再使用。
    scan.row.values.clear();
    scan.row.values.resize(width + 1, 0.);
    scan.row.dirty.clear();
    scan.row.dirty.resize(width / 64 + 1, 0);
    let mut pending = &edges[..];
    // 只有越过顶点时才增删活动边。一个长梯形可以连续画很多整行。
    let mut next_vertex = f64::NEG_INFINITY;
    for (i, dst) in mask.pixels.chunks_exact_mut(width).enumerate() {
        let start = f64::from(mask.top) + i as f64;
        let end = start + 1.;
        let mut y = start;
        while y < end {
            if y >= next_vertex {
                active.retain(|e| e.bottom > y);
                while let Some((edge, rest)) = pending.split_first() {
                    if edge.top > y {
                        break;
                    }
                    if edge.bottom > y {
                        active.push(*edge);
                    }
                    pending = rest;
                }
                next_vertex = pending.first().map_or(f64::INFINITY, |e| e.top);
                for edge in active.iter() {
                    next_vertex = next_vertex.min(edge.bottom);
                }
            }
            let stop = end.min(next_vertex);
            if let [a, b] = active.as_slice()
                && y == start
                && stop == end
                && span(dst, *a, *b, y)
            {
                break;
            }
            if !active.is_empty() {
                scan.band(rule, active, y, stop)?;
            }
            if stop == end {
                scan.row.finish(dst);
            }
            y = stop;
        }
    }
    Ok(())
}
