//! 密集交叉的轮廓按物理列分桶。每个子列独立按填充规则求区间，
//! 纵向按区间长度积分，重叠的实段不会重复加深。
use super::{Error, Fill, Mask, Path, Target};

const RATE: usize = 16;

#[derive(Clone, Copy)]
struct Edge {
    y: f64,
    slope: f64,
    stop: usize,
    winding: i32,
}
#[derive(Default)]
pub(super) struct Columns {
    first: Vec<usize>,
    edges: Vec<(Edge, usize)>,
    active: Vec<Edge>,
    diff: Vec<f64>,
}

impl Columns {
    pub(super) fn bytes(&self) -> usize {
        self.first.capacity() * size_of::<usize>()
            + self.edges.capacity() * size_of::<(Edge, usize)>()
            + self.active.capacity() * size_of::<Edge>()
            + self.diff.capacity() * size_of::<f64>()
    }
    pub(super) fn draw(
        &mut self,
        p: &Path,
        rule: Fill,
        target: Target,
        mask: &mut Mask,
    ) -> Result<(), Error> {
        let (x, y, w, h) = match target {
            Target::Bounds(limit) => {
                let [x, y] = p.min.map(f64::floor);
                let w = (p.max[0].ceil() - x) as u32;
                let h = (p.max[1].ceil() - y) as u32;
                if w > limit || h > limit {
                    return Err(Error::TooLarge);
                }
                (x as i32, y as i32, w, h)
            }
            Target::Canvas(w, h) => (0, 0, w, h),
        };
        if w == 0 || h == 0 || w > 4096 || h > 4096 {
            return Err(Error::TooComplex);
        }
        let width = w as usize;
        let height = h as usize;
        let n = width * RATE;
        let pos = |v: f64| (((v - f64::from(x)) * RATE as f64 - 0.5).ceil() as usize).min(n);
        self.first.clear();
        self.first.resize(n, usize::MAX);
        self.edges.clear();
        let mut begin = 0;
        let mut budget = 1_usize << 23;
        for &end in &p.ends {
            let mut prev = p.points[end - 1];
            for &v in &p.points[begin..end] {
                let a = prev;
                prev = v;
                let ([x0, y0], [x1, y1], winding) =
                    if a[0] < v[0] { (a, v, 1) } else { (v, a, -1) };
                let start = pos(x0);
                let stop = pos(x1);
                if start == stop {
                    continue;
                }
                budget = budget.checked_sub(stop - start).ok_or(Error::TooComplex)?;
                let slope = (y1 - y0) / (x1 - x0);
                let at = f64::from(x) + (start as f64 + 0.5) / RATE as f64;
                let edge = Edge {
                    y: y0 - f64::from(y) + (at - x0) * slope,
                    slope: slope / RATE as f64,
                    stop,
                    winding,
                };
                self.edges.push((edge, self.first[start]));
                self.first[start] = self.edges.len() - 1;
            }
            begin = end;
        }
        mask.left = x;
        mask.top = y;
        mask.width = w;
        mask.height = h;
        mask.pixels.clear();
        mask.pixels.resize(width * height, 0);
        self.diff.clear();
        self.diff.resize(height + 2, 0.);
        let active = &mut self.active;
        active.clear();
        for col in 0..width {
            let mut lo = height;
            let mut hi = 0;
            for step in col * RATE..(col + 1) * RATE {
                let mut i = self.first[step];
                while i != usize::MAX {
                    let (e, next) = self.edges[i];
                    active.push(e);
                    i = next;
                }
                if active.len() <= 32 {
                    for k in 1..active.len() {
                        let mut j = k;
                        while j > 0 && active[j].y < active[j - 1].y {
                            active.swap(j, j - 1);
                            j -= 1;
                        }
                    }
                } else {
                    active.sort_unstable_by(|a, b| a.y.total_cmp(&b.y));
                }
                let mut winding = 0;
                let mut keep = 0;
                for k in 0..active.len() {
                    let mut edge = active[k];
                    let entering = match rule {
                        Fill::NonZero => winding == 0,
                        Fill::EvenOdd => winding & 1 == 0,
                    };
                    winding += edge.winding;
                    if entering || winding == 0 || rule == Fill::EvenOdd {
                        let value = edge.y.clamp(0., height as f64);
                        let row = value as usize;
                        lo = lo.min(row);
                        hi = hi.max(row + 1);
                        let sign = if entering { 1. } else { -1. };
                        let frac = sign * (value - row as f64);
                        self.diff[row] += sign - frac;
                        self.diff[row + 1] += frac;
                    }
                    if step + 1 < edge.stop {
                        edge.y += edge.slope;
                        active[keep] = edge;
                        keep += 1;
                    }
                }
                active.truncate(keep);
            }
            let mut area = 0.;
            for row in lo..hi {
                area += std::mem::take(&mut self.diff[row]);
                if row < height {
                    mask.pixels[row * width + col] = (area * (255. / RATE as f64) + 0.5) as u8;
                }
            }
            self.diff[hi] = 0.;
        }
        Ok(())
    }
}
