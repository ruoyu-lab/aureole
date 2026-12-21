//! 对绕数只有 0 和同一个 ±1 的轮廓，非零与奇偶规则等价。
//! 这种情况下各段独立累加有向面积即可，取绝对值前无需逐带排序或求交。
//! 不能证明时继续走扫描线。
use super::{Mask, Path, Vertex};

#[derive(Default)]
pub(super) struct Area {
    values: Vec<f64>,
    bits: Vec<u64>,
}

// 相对核内一点，所有边沿同一方向扫过且只绕一圈，因此内部绕数恒为 ±1。
// 可选的内圆要求边与圆心的距离大于半径，保证内层轮廓严格被外层包围。

#[inline(never)]
pub(super) fn star<const OUTER: bool>(points: &[Vertex], center: Vertex, radius_sq: f64) -> i32 {
    let [cx, cy] = center;
    let mut hits = 0u64;
    let mut positive = 0u64;
    let mut negative = 0u64;
    let mut failed = 0u64;
    let check = |[x, y]: Vertex, [u, v]: Vertex| {
        let det = (x - cx) * (v - cy) - (y - cy) * (u - cx);
        let not_clear = OUTER && det * det <= radius_sq * ((x - u) * (x - u) + (y - v) * (y - v));
        (
            u64::from((y > cy) != (v > cy)),
            u64::from(det > 0.),
            u64::from(det < 0.),
            u64::from(not_clear),
        )
    };
    // 无提前退出，保持相邻点的交叉积与穿越计数为独立的向量归约。
    for pair in points.windows(2) {
        let (h, p, m, f) = check(pair[0], pair[1]);
        hits += h;
        positive += p;
        negative += m;
        failed += f;
    }
    let a = points[points.len() - 1];
    let b = points[0];
    let (h, p, m, f) = if a == b { (0, 0, 0, 0) } else { check(a, b) };
    if hits + h != 2 || failed + f != 0 {
        return 0;
    }
    let count = (points.len() - usize::from(a == b)) as u64;
    if positive + p == count {
        1
    } else if negative + m == count {
        -1
    } else {
        0
    }
}

fn monotone(points: &[Vertex]) -> bool {
    let mut left = 0u64;
    let mut right = 0u64;
    for pair in points.windows(2) {
        left |= u64::from(pair[0][0] > pair[1][0]);
        right |= u64::from(pair[0][0] < pair[1][0]);
    }
    left & right == 0
}

pub(super) fn eligible(path: &Path, width: u32, height: u32) -> bool {
    // 只为较紧凑的遮罩保留差分网格。每行最右侧有一列哨兵。
    if path.points.len() < 12
        || (width as u64 + 1) * height as u64 > 1 << 20
        || path.points.len() as u64 * u64::from(width.max(height)) > 1 << 24
    {
        return false;
    }

    let points = &path.points;
    let [_, y] = points[0];
    let last = points[points.len() - 1];
    let center = [
        (path.min[0] + path.max[0]) * 0.5,
        (path.min[1] + path.max[1]) * 0.5,
    ];
    match *path.ends.as_slice() {
        [_] => {
            // 沿横轴单调，起止点都在上下边界之一。每个垂直截面至多有一个内部区间。
            if last[1] == y && (path.min[1] == y || path.max[1] == y) && monotone(points) {
                return true;
            }
            star::<false>(points, center, 0.) != 0
        }
        [end, _] => {
            // 两个方向相反的星形轮廓。内层包围圆必须完全落在外层内。
            let (a, b) = points.split_at(end);
            let (outer, inner) = if (a[0][0] - center[0]).hypot(a[0][1] - center[1])
                >= (b[0][0] - center[0]).hypot(b[0][1] - center[1])
            {
                (a, b)
            } else {
                (b, a)
            };
            let inside = star::<false>(inner, center, 0.);
            if inside == 0 {
                return false;
            }
            let r = inner.iter().fold(0f64, |r, p| {
                let x = p[0] - center[0];
                let y = p[1] - center[1];
                r.max(x * x + y * y)
            });
            star::<true>(outer, center, r) == -inside
        }
        _ => false,
    }
}
impl Area {
    pub(super) fn bytes(&self) -> usize {
        self.values.capacity() * size_of::<f64>() + self.bits.capacity() * size_of::<u64>()
    }

    pub(super) fn draw(&mut self, path: &Path, mask: &mut Mask) {
        let width = mask.width as usize;
        let height = mask.height as usize;
        let stride = width + 1;
        let blocks = stride.div_ceil(64);
        // 回收差分时清零，只初始化新增部分。切换不同尺寸时不反复缩容。
        if self.values.len() < stride * height {
            let slots = (stride * height).next_power_of_two();
            self.values.resize(slots, 0.);
        }
        if self.bits.len() < blocks * height {
            self.bits.resize(blocks * height, 0);
        }
        if blocks == 1 {
            self.accumulate::<true>(path, mask, width, height, stride, blocks);
        } else {
            self.accumulate::<false>(path, mask, width, height, stride, blocks);
        }
    }
    fn accumulate<const NARROW: bool>(
        &mut self,
        path: &Path,
        mask: &mut Mask,
        width: usize,
        height: usize,
        stride: usize,
        blocks: usize,
    ) {
        let points = &path.points;
        let mut first = 0;
        for &stop in &path.ends {
            let mut prev = points[stop - 1];
            for &p in &points[first..stop] {
                let a = prev;
                prev = p;
                if p[1] == a[1] {
                    continue;
                }
                let ([x, top], [end, bottom], sign) =
                    if a[1] < p[1] { (a, p, 1.) } else { (p, a, -1.) };
                let top = top - mask.top as f64;
                let bottom = bottom - mask.top as f64;
                let left = x - mask.left as f64;
                let right = end - mask.left as f64;
                let mut row = top as usize;
                if row >= height || bottom <= 0. {
                    continue;
                }
                let slope = (end - x) / (bottom - top);
                let mut y = top.max(0.);
                let mut x0 = if top >= 0. { left } else { left - top * slope };
                loop {
                    let next = (row as f64 + 1.).min(bottom);
                    let x1 = if next == bottom {
                        right
                    } else {
                        left + (next - top) * slope
                    };
                    let weight = sign * (next - y);
                    let (lo, hi) = if x0 < x1 { (x0, x1) } else { (x1, x0) };
                    let i = lo as usize;
                    let at = row * stride;
                    let bit = if NARROW { row } else { row * blocks };
                    if i < width {
                        // 同列按梯形面积分配到两个差分槽，跨一条网格线时拆成两侧三角形。
                        if lo >= 0. && hi < i as f64 + 1. {
                            let d = weight * ((x0 + x1) * 0.5 - i as f64);
                            self.values[at + i] += weight - d;
                            self.values[at + i + 1] += d;
                            if NARROW {
                                self.bits[bit] |= 3 << i;
                            } else {
                                self.bits[bit + i / 64] |= 3 << (i % 64);
                                if i % 64 == 63 {
                                    self.bits[bit + i / 64 + 1] |= 1;
                                }
                            }
                        } else if lo >= 0. && hi < i as f64 + 2. && i + 1 < width {
                            let left = i as f64 + 1. - lo;
                            let right = hi - (i + 1) as f64;
                            let k = weight * 0.5 / (hi - lo);
                            let l = left * left * k;
                            let r = right * right * k;
                            self.values[at + i] += l;
                            self.values[at + i + 1] += weight - l - r;
                            self.values[at + i + 2] += r;
                            if NARROW {
                                self.bits[bit] |= 7 << i;
                            } else {
                                self.bits[bit + i / 64] |= 7 << (i % 64);
                                if i % 64 > 61 {
                                    self.bits[bit + i / 64 + 1] |= 7 >> (64 - i % 64);
                                }
                            }
                        } else {
                            let buf = &mut self.values[at..at + stride];
                            let bits = &mut self.bits[bit..bit + blocks];
                            super::scan::deposit(buf, bits, lo, hi, weight);
                        }
                    }
                    row += 1;
                    if next == bottom || row == height {
                        break;
                    }
                    x0 = x1;
                    y = next;
                }
            }
            first = stop;
        }
        self.finish(mask, width, stride, blocks);
    }

    fn finish(&mut self, mask: &mut Mask, width: usize, stride: usize, blocks: usize) {
        for ((row, buf), words) in mask
            .pixels
            .chunks_exact_mut(width)
            .zip(self.values.chunks_exact_mut(stride))
            .zip(self.bits.chunks_exact_mut(blocks))
        {
            let mut start = 0;
            let mut area = 0f64;
            for (k, word) in words.iter_mut().enumerate() {
                let mut bits = std::mem::take(word);
                while bits != 0 {
                    let i = k * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if start < i && area.abs() >= 0.5 / 255. {
                        let alpha = (area.abs() * 255. + 0.5) as u8;
                        if i == start + 1 {
                            row[start] = alpha;
                        } else {
                            row[start..i].fill(alpha);
                        }
                    }
                    area += std::mem::take(&mut buf[i]);
                    start = i;
                }
            }
            if area.abs() >= 0.5 / 255. {
                row[start..].fill((area.abs() * 255. + 0.5) as u8);
            }
        }
    }
}
