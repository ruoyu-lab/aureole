//! 固定窗口中的等间隔实线。圆头圆角描边是沿中心线扫过的圆盘并集。
//! 每个竖直截面是一个区间。保留所有采样点，只处理会改变上下边界的圆弧和公切线。
use crate::{
    Error, Vertex,
    stroke::envelope::{SAMPLES, resolve},
};
use std::ops::Range;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

/// 一次波形更新的实际工作量。
#[derive(Clone, Copy, Default, Debug)]
pub struct WaveformStats {
    /// 重新光栅化的物理列数，不含平移复用的列。
    pub columns: usize,
    /// 最大并行分块数。没有光栅化时为 0。
    pub workers: usize,
}

/// 可跨帧持有的覆盖率快照。相邻版本之间可以只上传变动的列。
#[derive(Clone)]
pub struct WaveformFrame {
    pixels: Arc<Vec<u8>>,
    size: [u32; 2],
    id: u64,
    previous: u64,
    changed: Range<usize>,
}
impl WaveformFrame {
    /// 物理宽高。
    pub fn size(&self) -> [u32; 2] {
        self.size
    }
    /// 按行排列的单通道像素。
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }
    /// 本次内容的标识。
    pub fn id(&self) -> u64 {
        self.id
    }
    /// 相对指定版本需要重新上传的物理列。跨版本或不同波形自动返回整帧。
    pub fn changes_since(&self, id: u64) -> Range<usize> {
        if id == self.id {
            0..0
        } else if id == self.previous {
            self.changed.clone()
        } else {
            0..self.size[0] as usize
        }
    }
}

/// 等间隔采样的圆头、圆角实线，坐标和线宽使用物理像素。
/// 首点的 x 为 0，第 i 点的 x 为 i × 宽度 / 点数，输出裁到固定画布。
pub struct Waveform {
    samples: Arc<Vec<f32>>,
    #[cfg(not(target_arch = "wasm32"))]
    pool: Vec<Worker>,
    head: usize,
    radius: f64,
    frame: WaveformFrame,
    stripes: Vec<Stripe>,
    limit: usize,
    stats: WaveformStats,
}

fn next_id() -> u64 {
    static ID: AtomicU64 = AtomicU64::new(1);
    ID.fetch_add(1, Ordering::Relaxed)
}
fn validate(y: &[f32]) -> Result<(), Error> {
    let invalid = y
        .iter()
        .fold(0u32, |bad, v| bad | u32::from(!v.is_finite()));
    if invalid != 0 {
        return Err(Error::InvalidPoint);
    }
    Ok(())
}

impl Waveform {
    /// 建立空白画布，宽高均为 1 至 4096，线宽为 1 至 32。
    pub fn new(width: u32, height: u32, line_width: f32) -> Result<Self, Error> {
        if !(1..=4096).contains(&width) || !(1..=4096).contains(&height) {
            return Err(Error::TooLarge);
        }
        if !(1.0..=32.0).contains(&line_width) {
            return Err(Error::InvalidStroke);
        }
        Ok(Self {
            samples: Arc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            pool: Vec::new(),
            head: 0,
            radius: f64::from(line_width) * 0.5,
            frame: WaveformFrame {
                pixels: Arc::new(vec![0; (width * height) as usize]),
                size: [width, height],
                id: next_id(),
                previous: 0,
                changed: 0..width as usize,
            },
            stripes: Vec::new(),
            limit: 0,
            stats: WaveformStats::default(),
        })
    }
    /// 0 自动，1 单线程，其他值为线程上限（最多 8）。不支持线程的目标始终串行。
    pub fn set_workers(&mut self, limit: usize) {
        self.limit = limit;
        #[cfg(not(target_arch = "wasm32"))]
        if limit > 0 {
            self.pool.truncate(limit - 1);
        }
    }
    /// 最近一次成功更新的统计。
    pub fn stats(&self) -> WaveformStats {
        self.stats
    }
    /// 当前遮罩，克隆快照可在下一次更新后继续读取原帧。
    pub fn frame(&self) -> &WaveformFrame {
        &self.frame
    }
    /// 全量替换纵坐标并重新设置窗口容量。至少两个点。
    pub fn replace(&mut self, values: &[f32]) -> Result<(), Error> {
        if values.len() < 2 {
            return Err(Error::InvalidPoint);
        }
        validate(values)?;
        let data = Arc::make_mut(&mut self.samples);
        data.clear();
        data.extend_from_slice(values);
        self.head = 0;
        let w = self.frame.size[0] as usize;
        self.paint(0..w, 0);
        Ok(())
    }
    /// 修改相对窗口左端的连续样本，仅重新绘制受影响的物理列。
    pub fn patch(&mut self, start: usize, values: &[f32]) -> Result<(), Error> {
        let n = self.samples.len();
        if start > n || values.len() > n - start {
            return Err(Error::InvalidPoint);
        }
        validate(values)?;
        if values.is_empty() {
            self.stats = WaveformStats::default();
            return Ok(());
        }
        self.write((self.head + start) % n, values);
        let dx = f64::from(self.frame.size[0]) / n as f64;
        let left = ((start.saturating_sub(1) as f64 * dx - self.radius).floor()) as usize;
        let right = (((start + values.len()) as f64 * dx + self.radius).ceil() as usize)
            .min(self.frame.size[0] as usize);
        self.paint(left..right, 0);
        Ok(())
    }
    /// 追加并淘汰同样数量的旧样本。整像素滚动只重画两端，非整像素滚动重新计算覆盖率。
    pub fn append(&mut self, values: &[f32]) -> Result<(), Error> {
        let n = self.samples.len();
        if n == 0 {
            return Err(Error::InvalidPoint);
        }
        if values.len() >= n {
            return self.replace(&values[values.len() - n..]);
        }
        validate(values)?;
        if values.is_empty() {
            self.stats = WaveformStats::default();
            return Ok(());
        }
        self.write(self.head, values);
        self.head = (self.head + values.len()) % n;
        let w = self.frame.size[0] as usize;
        let dist = values.len() as u64 * w as u64;
        let shift = (dist / n as u64) as usize;
        let pad = self.radius.ceil() as usize + (w.div_ceil(n));
        if dist.is_multiple_of(n as u64) && shift + 2 * pad < w {
            self.paint(w - shift - pad..w, shift);
        } else {
            self.paint(0..w, 0);
        }
        Ok(())
    }
    fn write(&mut self, offset: usize, values: &[f32]) {
        let count = values.len().min(self.samples.len() - offset);
        let data = Arc::make_mut(&mut self.samples);
        data[offset..offset + count].copy_from_slice(&values[..count]);
        data[..values.len() - count].copy_from_slice(&values[count..]);
    }
    fn paint(&mut self, cols: Range<usize>, shift: usize) {
        let [w, h] = self.frame.size.map(|v| v as usize);
        if shift == 0 && cols.len() == w && Arc::strong_count(&self.frame.pixels) > 1 {
            self.frame.pixels = Arc::new(vec![0; w * h]);
        }
        let pixels = Arc::make_mut(&mut self.frame.pixels);
        let graph = Graph {
            data: self.samples.clone(),
            head: self.head,
            width: w,
            height: h,
            r: self.radius,
        };
        self.stats = WaveformStats::default();
        if shift != 0 {
            for row in pixels.chunks_exact_mut(w) {
                row.copy_within(shift.., 0);
            }
            let pad = w - shift - cols.start;
            graph.render(
                0..pad,
                pixels,
                &mut self.stripes,
                self.limit,
                &mut self.stats,
                #[cfg(not(target_arch = "wasm32"))]
                &mut self.pool,
            );
        }
        graph.render(
            cols.clone(),
            pixels,
            &mut self.stripes,
            self.limit,
            &mut self.stats,
            #[cfg(not(target_arch = "wasm32"))]
            &mut self.pool,
        );
        self.frame.previous = self.frame.id;
        self.frame.id = next_id();
        self.frame.changed = if shift == 0 { cols } else { 0..w };
    }
}

#[derive(Default)]
struct Stripe {
    spans: Vec<Vertex>,
    pixels: Vec<u8>,
    diff: Vec<f64>,
}
#[derive(Clone)]
struct Graph {
    data: Arc<Vec<f32>>,
    head: usize,
    width: usize,
    height: usize,
    r: f64,
}
impl Graph {
    fn render(
        &self,
        cols: Range<usize>,
        pixels: &mut [u8],
        stripes: &mut Vec<Stripe>,
        limit: usize,
        stats: &mut WaveformStats,
        #[cfg(not(target_arch = "wasm32"))] pool: &mut Vec<Worker>,
    ) {
        let n = self.data.len();
        let workers = workers(
            limit,
            (n as u64 * cols.len() as u64 / self.width as u64) as usize,
            cols.len(),
        );
        #[cfg(not(target_arch = "wasm32"))]
        let workers = {
            while pool.len() + 1 < workers {
                let Some(w) = Worker::start() else {
                    break;
                };
                pool.push(w);
            }
            workers.min(pool.len() + 1)
        };
        stats.columns += cols.len();
        stats.workers = stats.workers.max(workers);
        if stripes.len() < workers {
            stripes.resize_with(workers, Stripe::default);
        }
        let range = |i: usize| {
            cols.start + i * cols.len() / workers..cols.start + (i + 1) * cols.len() / workers
        };
        #[cfg(not(target_arch = "wasm32"))]
        for (i, w) in pool.iter().take(workers - 1).enumerate() {
            let index = i + 1;
            let job = (
                self.clone(),
                range(index),
                std::mem::take(&mut stripes[index]),
            );
            if let Err(failed) = w.send.send(job) {
                stripes[index] = failed.0.2;
            }
        }
        self.stripe(range(0), &mut stripes[0]);
        #[cfg(not(target_arch = "wasm32"))]
        for (i, w) in pool.iter().take(workers - 1).enumerate() {
            match w.recv.recv() {
                Ok(stripe) => stripes[i + 1] = stripe,
                Err(_) => self.stripe(range(i + 1), &mut stripes[i + 1]),
            }
        }
        for (i, s) in stripes[..workers].iter().enumerate() {
            let region = range(i);
            for (row, part) in pixels
                .chunks_exact_mut(self.width)
                .zip(s.pixels.chunks_exact(region.len()))
            {
                row[region.clone()].copy_from_slice(part);
            }
        }
    }

    fn stripe(&self, region: Range<usize>, s: &mut Stripe) {
        let w = region.len();
        let n = self.data.len();
        let dx = self.width as f64 / n as f64;
        let r = self.r;
        let total = w * SAMPLES;
        let rate = SAMPLES as f64;
        let first = |p: f64| (((p - region.start as f64) * rate - 0.5).ceil() as usize).min(total);
        let sample = |j: usize| region.start as f64 + (j as f64 + 0.5) / rate;
        // 加一条相邻边。每块只提交自己的列，分界的圆角与串行时一致。
        let start = (((region.start as f64 - r) / dx).floor() as usize)
            .saturating_sub(1)
            .min(n - 1);
        let stop = ((((region.end as f64 + r) / dx).ceil() as usize) + 2).min(n);
        s.spans.clear();
        s.spans.resize(total, [f64::INFINITY, f64::NEG_INFINITY]);
        let y = |i: usize| {
            let j = i + self.head;
            f64::from(self.data[if j < n { j } else { j - n }])
        };
        let mut prev = -r;
        let mut lower = -r;
        let mut a = y(start);
        // 相邻的两组都在一个半径以内。如果它们的峰谷已经盖住这一段，
        // 任意截面上总有左边或右边的圆盘比该段更靠外，无需更新包络。
        let step = ((r * 0.5 / dx) as usize).min(128);
        let block = if step >= 16 { step } else { stop - start };
        let bounds = |i: usize| {
            let mut range = [f64::INFINITY, f64::NEG_INFINITY];
            for j in i..i + block {
                let v = y(j);
                range[0] = range[0].min(v);
                range[1] = range[1].max(v);
            }
            range
        };
        let mut before = [f64::INFINITY, f64::NEG_INFINITY];
        let mut here = if step >= 16 && start + block <= stop {
            bounds(start)
        } else {
            before
        };
        let mut skipped = false;
        for from in (start..stop).step_by(block) {
            let after = if from + 2 * block <= stop {
                bounds(from + block)
            } else {
                [f64::INFINITY, f64::NEG_INFINITY]
            };
            let lo = before[0].max(after[0]) + r;
            let hi = before[1].min(after[1]) - r;
            before = here;
            here = after;
            for i in from..(from + block).min(stop) {
                let x = i as f64 * dx;
                let b = if i + 1 < stop { y(i + 1) } else { a };
                if a > lo && a < hi && b > lo && b < hi && i + 1 < from + block {
                    skipped = true;
                    a = b;
                    continue;
                }
                if skipped {
                    let v = a - y(i - 1);
                    prev = r * v / (dx * dx + v * v).sqrt();
                    lower = -prev;
                    skipped = false;
                }
                let dy = b - a;
                let norm = (dy * dy + dx * dx).sqrt();
                let off = r * dy / norm;
                let height = r * dx / norm;
                // 外公切线的水平偏移为 ±r·dy/length。两个相邻切点之间只有
                // 朝外的圆弧可能贡献极值，其余子列由邻边的公切线覆盖。
                for (side, old, offset, h) in [(0, prev, off, -height), (1, lower, -off, height)] {
                    let begin = first(x + old);
                    let end = if i + 1 == stop {
                        first(x + r)
                    } else {
                        first(x + offset)
                    };
                    if begin < end && (if side == 0 { a <= lo } else { a >= hi }) {
                        for (j, span) in s.spans[begin..end].iter_mut().enumerate() {
                            let d = sample(j + begin) - x;
                            let rise = (r * r - d * d).max(0.).sqrt();
                            if side == 0 {
                                span[0] = span[0].min(a - rise);
                            } else {
                                span[1] = span[1].max(a + rise);
                            }
                        }
                    }
                    // 与下一点的起始位置共用乘法，不能把 i*dx+dx 的舍入误差带到子列边界。
                    let exit = first((i + 1) as f64 * dx + offset);
                    if end < exit && i + 1 < stop {
                        for (j, span) in s.spans[end..exit].iter_mut().enumerate() {
                            let v = a + h + (sample(j + end) - x - offset) * (dy / dx);
                            if side == 0 {
                                span[0] = span[0].min(v);
                            } else {
                                span[1] = span[1].max(v);
                            }
                        }
                    }
                }
                prev = off;
                lower = -off;
                a = b;
            }
        }
        s.pixels.clear();
        s.pixels.resize(w * self.height, 0);
        resolve(&s.spans, &mut s.diff, &mut s.pixels, w, self.height, 0);
    }
}
fn workers(limit: usize, count: usize, width: usize) -> usize {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (limit, count, width);
        1
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if limit == 1 || width < 32 || (limit == 0 && count < 32768) {
            return 1;
        }
        let available = std::thread::available_parallelism().map_or(1, usize::from);
        let n = if limit == 0 {
            count.div_ceil(16000)
        } else {
            limit
        };
        n.min(available).min(8).min(width / 16).max(1)
    }
}

// 只在大范围更新时按需启动。每次提交一个任务，回收后才修改输入。
// 两个方向的通道都随窗口释放；若建线程失败，现有线程平分全部列。
#[cfg(not(target_arch = "wasm32"))]
struct Worker {
    send: std::sync::mpsc::Sender<(Graph, Range<usize>, Stripe)>,
    recv: std::sync::mpsc::Receiver<Stripe>,
}
#[cfg(not(target_arch = "wasm32"))]
impl Worker {
    fn start() -> Option<Self> {
        use std::sync::mpsc;
        let (send, jobs) = mpsc::channel::<(Graph, Range<usize>, Stripe)>();
        let (done, recv) = mpsc::channel();
        std::thread::Builder::new()
            .name("aureole-wave".into())
            .spawn(move || {
                while let Ok((graph, cols, mut stripe)) = jobs.recv() {
                    graph.stripe(cols, &mut stripe);
                    drop(graph);
                    if done.send(stripe).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { send, recv })
    }
}
