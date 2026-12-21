//! 横坐标单调、圆头圆角实线等于沿中心线扫过一个圆盘。
//! 竖直截面上，所有能覆盖这一列的圆心在路径上连续，覆盖集合是单一区间。
//! 只求区间上下端，不生成交叉轮廓。保留每个顶点，包括同一列内的峰谷。
use super::{Error, Mask, Target, Vertex};

pub(crate) const SAMPLES: usize = 16;
const RATE: f64 = SAMPLES as f64;

#[derive(Default)]
pub(super) struct Envelope {
    spans: Vec<Vertex>,
    column: Vec<f64>,
}

impl Envelope {
    pub(super) fn bytes(&self) -> usize {
        self.spans.capacity() * size_of::<Vertex>() + self.column.capacity() * size_of::<f64>()
    }

    pub(super) fn draw(
        &mut self,
        points: &[Vertex],
        r: f64,
        target: Target,
        mask: &mut Mask,
    ) -> Result<bool, Error> {
        if points.len() < 64 || !(0.5..=16.).contains(&r) {
            return Ok(false);
        }
        let mut left = f64::INFINITY;
        let mut right = f64::NEG_INFINITY;
        let mut top = f64::INFINITY;
        let mut bottom = f64::NEG_INFINITY;
        let reverse = points[0][0] > points[points.len() - 1][0];
        let mut last = points[0][0];
        for &[x, y] in points {
            if if reverse { x > last } else { x < last } {
                return Ok(false);
            }
            left = left.min(x);
            right = right.max(x);
            top = top.min(y);
            bottom = bottom.max(y);
            last = x;
        }
        let (x, y, w, h) = match target {
            Target::Bounds(limit) => {
                let x = (left - r).floor();
                let y = (top - r).floor();
                let w = ((right + r).ceil() - x) as u32;
                let h = ((bottom + r).ceil() - y) as u32;
                if w > limit || h > limit {
                    return Err(Error::TooLarge);
                }
                (x as i32, y as i32, w, h)
            }
            Target::Canvas(w, h) => (0, 0, w, h),
        };
        if w == 0
            || h == 0
            || w > 4096
            || h > 4096
            || points.len() as f64 * RATE * 2. * r > 64_000_000.
        {
            return Ok(false);
        }
        let width = w as usize;
        let height = h as usize;
        let total = width * SAMPLES;
        self.spans.clear();
        self.spans.resize(total, [f64::INFINITY, f64::NEG_INFINITY]);
        project(points, reverse, x, r, &mut self.spans);
        mask.left = x;
        mask.top = y;
        mask.width = w;
        mask.height = h;
        mask.pixels.clear();
        mask.pixels.resize(width * height, 0);
        resolve(
            &self.spans,
            &mut self.column,
            &mut mask.pixels,
            width,
            height,
            y,
        );
        Ok(true)
    }
}

// 仅在原生目标上并行。每个子列只有一个写入者，分界两侧各带上
// 半径范围内的端点，以及两端与范围相交的第一条线段。
fn project(points: &[Vertex], reverse: bool, x: i32, r: f64, spans: &mut [Vertex]) {
    #[cfg(not(target_arch = "wasm32"))]
    if points.len() >= 65536 && spans.len() >= 256 * SAMPLES {
        let n = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(8);
        if n > 1 {
            let chunk = (spans.len() / SAMPLES).div_ceil(n) * SAMPLES;
            let parts = spans
                .chunks_mut(chunk)
                .enumerate()
                .map(|(i, dst)| {
                    let origin = x + (i * chunk / SAMPLES) as i32;
                    let left = f64::from(origin) - r;
                    let right = f64::from(origin) + (dst.len() / SAMPLES) as f64 + r;
                    let first = points
                        .partition_point(|p| if reverse { p[0] > right } else { p[0] < left })
                        .saturating_sub(1);
                    let end = (points
                        .partition_point(|p| if reverse { p[0] >= left } else { p[0] <= right })
                        + 1)
                    .min(points.len());
                    (origin, &points[first..end], std::sync::Mutex::new(dst))
                })
                .collect::<Vec<_>>();
            // 同一列里有大量竖线时不应反复扫描相同片段。
            if parts.iter().map(|(_, p, _)| p.len()).sum::<usize>() <= points.len() * 2 {
                std::thread::scope(|scope| {
                    for (i, (origin, slice, dest)) in parts.iter().enumerate().rev() {
                        let job = move || {
                            project_part(slice, reverse, *origin, r, &mut dest.lock().unwrap())
                        };
                        if i == 0
                            || std::thread::Builder::new()
                                .spawn_scoped(scope, job)
                                .is_err()
                        {
                            job();
                        }
                    }
                });
                return;
            }
        }
    }
    project_part(points, reverse, x, r, spans);
}
fn project_part(points: &[Vertex], reverse: bool, x: i32, r: f64, spans: &mut [Vertex]) {
    let total = spans.len();
    let first = |p: f64| (((p - f64::from(x)) * RATE - 0.5).ceil() as usize).min(total);
    let sample = |k: usize| f64::from(x) + (k as f64 + 0.5) / RATE;
    let mut prev = points[0];
    for &point in points {
        // 端点圆弧和两条外公切线给出每一段胶囊的上下包络。
        let [cx, cy] = point;
        let begin = first(cx - r);
        for (i, span) in spans[begin..first(cx + r)].iter_mut().enumerate() {
            let dx = sample(i + begin) - cx;
            let dy = (r * r - dx * dx).max(0.).sqrt();
            span[0] = span[0].min(cy - dy);
            span[1] = span[1].max(cy + dy);
        }
        let ([a, b], [c, d]) = if reverse {
            (point, prev)
        } else {
            (prev, point)
        };
        prev = point;
        if a == c {
            continue;
        }
        let dx = c - a;
        let dy = d - b;
        let k = r / (dx * dx + dy * dy).sqrt();
        let slope = dy / dx;
        for (side, sign) in [(0, -1.), (1, 1.)] {
            let x0 = a - sign * dy * k;
            let y0 = b + sign * dx * k;
            let begin = first(x0);
            let end = first(c - sign * dy * k);
            let start = sample(begin) - x0;
            for (j, span) in spans[begin..end].iter_mut().enumerate() {
                let v = y0 + (start + j as f64 / RATE) * slope;
                span[side] = if side == 0 {
                    span[0].min(v)
                } else {
                    span[1].max(v)
                };
            }
        }
    }
}
/// 纵向按实际长度积分，列首尾的分数覆盖写入差分缓冲。
pub(crate) fn resolve(
    spans: &[Vertex],
    diff: &mut Vec<f64>,
    pixels: &mut [u8],
    width: usize,
    height: usize,
    y: i32,
) {
    diff.clear();
    diff.resize(height + 2, 0.);
    for (i, column) in spans.as_chunks::<SAMPLES>().0.iter().enumerate() {
        let mut start = height;
        let mut end = 0;
        for &[a, b] in column {
            if a >= b {
                continue;
            }
            let lo = (a - f64::from(y)).clamp(0., height as f64);
            let hi = (b - f64::from(y)).clamp(0., height as f64);
            let l = lo as usize;
            let h = hi as usize;
            start = start.min(l);
            end = end.max(h + 1);
            let f = lo - l as f64;
            let g = hi - h as f64;
            diff[l] += 1. - f;
            diff[l + 1] += f;
            diff[h] -= 1. - g;
            diff[h + 1] -= g;
        }
        let mut coverage = 0.;
        for row in start..end {
            coverage += std::mem::take(&mut diff[row]);
            if row < height {
                pixels[row * width + i] = (coverage * (255. / RATE) + 0.5) as u8;
            }
        }
        diff[end] = 0.;
    }
}
