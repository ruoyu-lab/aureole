//! 变速不变调：波形相似重叠相加（WSOLA）。
//!
//! 把声音切成一段段（25 毫秒的窗、一半重叠），输出每走半个窗，输入按倍速走 `倍速 × 半个窗`；
//! 每段在名义位置附近（±8 毫秒）找和上一段末尾最像的位置接上，交叉淡入淡出。音高不变，只有快慢变了。
//! 名义位置严格按倍速走，找最像的位置只是在附近挪一点，所以长时间播放音画也不会慢慢错开。

/// 时间伸缩器（交错的多声道样本）
pub(crate) struct Stretcher {
    rate: f64,
    channels: usize,
    /// 窗长、半窗、搜索范围（帧）
    window: usize,
    half: usize,
    tolerance: usize,
    /// 还没用完的输入（交错）；`input[0]` 是输入里的第 `input_base` 帧
    input: Vec<f32>,
    input_base: u64,
    /// 由累计输出帧数反推输入位置，避免非整数倍速逐窗累积舍入误差。
    emitted: u64,
    /// 重叠权重和相关性搜索的工作区，在同一个流里复用。
    fade: Vec<f32>,
    mono_tail: Vec<f32>,
    mono_input: Vec<f32>,
    /// 上一段的后半（交错），下一段的前半要和它交叉淡入淡出
    tail: Vec<f32>,
}

impl Stretcher {
    pub(crate) fn new(rate: f64, sample_rate: u32, channels: usize) -> Self {
        let window = ((f64::from(sample_rate) * 0.025) as usize).max(64) & !1;
        let half = window / 2;
        let fade = (0..half).map(|i| {
            let t = (i as f32 + 0.5) / half as f32;
            0.5 - 0.5 * (t * std::f32::consts::PI).cos()
        }).collect();
        Self {
            rate,
            channels: channels.max(1),
            window,
            half,
            tolerance: (f64::from(sample_rate) * 0.008) as usize,
            input: Vec::new(),
            input_base: 0,
            emitted: 0,
            fade,
            mono_tail: Vec::new(),
            mono_input: Vec::new(),
            tail: Vec::new(),
        }
    }

    /// 喂一段输入，交出能算出来的输出（交错）
    pub(crate) fn process(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        self.input.extend_from_slice(samples);
        let target = (self.total_frames() as f64 / self.rate).floor() as u64;
        self.emit(target, out);
    }

    fn total_frames(&self) -> u64 {
        self.input_base + (self.input.len() / self.channels) as u64
    }

    /// 最后一段没有后续输入可供搜索。只给分析窗口补零，实际输出严格截止到原始时长。
    pub(crate) fn finish(mut self, out: &mut Vec<f32>) {
        let target = (self.total_frames() as f64 / self.rate).round() as u64;
        if target <= self.emitted { return; }
        let end = out.len() + (target - self.emitted) as usize * self.channels;
        self.input.resize(self.input.len() + (self.window + self.tolerance) * self.channels, 0.0);
        self.emit(target.next_multiple_of(self.half as u64), out);
        out.truncate(end);
    }

    fn emit(&mut self, target: u64, out: &mut Vec<f32>) {
        let ch = self.channels;
        let frames = |v: &Vec<f32>| v.len() / ch;
        if self.emitted == 0 {
            if target < self.half as u64 || frames(&self.input) < self.window {
                return;
            }
            // 第一段：前半直接输出，后半留着接下一段
            out.extend_from_slice(&self.input[..self.half * ch]);
            self.tail = self.input[self.half * ch..self.window * ch].to_vec();
            self.emitted = self.half as u64;
        }
        while self.emitted + self.half as u64 <= target {
            let nominal = (self.emitted as f64 * self.rate).round() as i64 - self.input_base as i64;
            let lo = (nominal - self.tolerance as i64).max(0) as usize;
            let hi = nominal.max(0) as usize + self.tolerance;
            // 要的输入还没到
            if hi + self.window > frames(&self.input) {
                break;
            }
            let best = self.best_offset(lo, hi);
            let seg = &self.input[best * ch..(best + self.window) * ch];
            // 交叉淡入淡出（升余弦，两边加起来是 1：接上的两段波形相似，按幅度相加不会鼓出一块），输出半个窗
            for i in 0..self.half {
                let fade_in = self.fade[i];
                let fade_out = 1.0 - fade_in;
                for c in 0..ch {
                    out.push(self.tail[i * ch + c] * fade_out + seg[i * ch + c] * fade_in);
                }
            }
            self.tail.clear();
            self.tail.extend_from_slice(&seg[self.half * ch..]);
            self.emitted += self.half as u64;
            // 扔掉以后用不到的输入
            let next = (self.emitted as f64 * self.rate).round() as u64;
            let keep_from = next.saturating_sub(self.input_base + self.tolerance as u64) as usize;
            let drop = keep_from.min(frames(&self.input));
            if drop > 0 {
                self.input.drain(..drop * ch);
                self.input_base += drop as u64;
            }
        }
    }

    /// `[lo, hi]` 里和上一段末尾最像的起点（把各声道加起来比，按归一化的相关）。
    /// 先隔几帧粗找、再在最好的附近逐帧细找：计算量是逐帧全找的十几分之一，听不出差别
    fn best_offset(&mut self, lo: usize, hi: usize) -> usize {
        let ch = self.channels;
        let mono = |v: &[f32], i: usize| (0..ch).map(|c| v[i * ch + c]).sum::<f32>();
        // 各声道先加起来（每个样本只算一次）
        let (tail, input) = (&mut self.mono_tail, &mut self.mono_input);
        tail.clear();
        input.clear();
        tail.extend((0..self.half).map(|i| mono(&self.tail, i)));
        input.extend((lo..hi + self.half).map(|i| mono(&self.input, i)));
        let score = |start: usize, stride: usize| {
            let (mut dot, mut energy) = (0.0f32, 1e-9f32);
            for i in (0..self.half).step_by(stride) {
                let b = input[start - lo + i];
                dot += tail[i] * b;
                energy += b * b;
            }
            dot / energy.sqrt()
        };
        let pick = |range: &mut dyn Iterator<Item = usize>, stride: usize| {
            range.fold((lo, f32::MIN), |best, start| {
                let s = score(start, stride);
                if s > best.1 { (start, s) } else { best }
            })
        };
        const COARSE: usize = 4;
        let (coarse, _) = pick(&mut (lo..=hi).step_by(COARSE), COARSE);
        let (fine, _) = pick(&mut (coarse.saturating_sub(COARSE).max(lo)..=(coarse + COARSE).min(hi)), 2);
        fine
    }
}
