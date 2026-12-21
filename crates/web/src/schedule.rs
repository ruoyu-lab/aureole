//! 每个窗口独立学习整帧成本。局部和滚动复用优先，不用这些帧估算整屏吞吐量。
use super::Snapshot;
use cpu::{Region, Workload};
use scene::Viewport;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
#[repr(u32)]
pub(super) enum Path {
    #[default]
    Idle,
    Single,
    Patch,
    Scroll,
    Bands,
}

#[derive(Default)]
struct History {
    local: Option<f64>,
    parallel: Option<f64>,
    bands: bool,
    streak: u8,
}

#[derive(Default)]
pub(super) struct Schedule {
    pub path: Path,
    pub limit: u32,
    pub count: u32,
    pub pool: u32,
    pub synced: bool,
    pub parts: Vec<(Region, Vec<u8>)>,
    pub totals: Option<cpu::CacheStats>,
    history: [History; 3],
    pending: Option<(usize, f64)>,
    cached: Option<Path>,
}

impl Schedule {
    pub fn begin(&mut self) {
        self.path = Path::Idle;
        self.pending = None;
        self.parts.clear();
        self.totals = None;
        self.count = 1;
    }

    pub fn choose(
        &mut self,
        current: &Snapshot,
        viewport: Viewport,
        region: Region,
        stable_group: bool,
    ) -> bool {
        let full = Region::full(viewport);
        let fraction = ratio(region, full);
        self.path = if region == full {
            Path::Single
        } else {
            Path::Patch
        };
        if self.limit < 2 || fraction <= 0.35 {
            return false;
        }
        let work = Workload::estimate(&current.list.quads, &current.layers, viewport, full);
        let n = self
            .limit
            .min(8)
            .min(viewport.height / 32)
            .min((work.megapixels / 0.20).ceil() as u32);
        if n < 2 {
            return false;
        }
        let cached = stable_group
            && match self.cached {
                Some(Path::Single) => true,
                Some(Path::Bands) => self.synced && self.pool == n,
                _ => false,
            };
        if !self.decide(work, fraction, n, cached) {
            return false;
        }
        self.path = Path::Bands;
        self.count = n;
        true
    }

    fn decide(&mut self, work: Workload, fraction: f64, n: u32, cached: bool) -> bool {
        let class = if cached {
            2
        } else if work.shaded < work.megapixels * 0.20 {
            0
        } else {
            1
        };
        // 冷启动按填充、着色和线程往返估计，采样后使用各条路径自己的滑动平均。
        let units = if cached {
            work.megapixels * 1.8
        } else {
            work.megapixels * 0.85 + work.shaded * 6.
        };
        let fresh = self.pool != n;
        let history = &self.history[class];
        let local = history.local.unwrap_or(1.) * units * fraction;
        let parallel = history.parallel.map_or_else(
            || {
                let transfer = 0.6 + 0.35 * work.megapixels;
                transfer + units / (0.72 * f64::from(n))
            },
            |factor| factor * units,
        );
        let startup = if fresh { 6. } else { 0. };
        // 缓存只在原先的渲染器上有效。已有命中的整组避免切换后重新光栅化。
        let prefer = if cached {
            self.cached == Some(Path::Bands) && !fresh
        } else if history.bands {
            parallel + startup < local * 1.10
        } else {
            local > 4. && parallel + startup < local * 0.80
        };
        let history = &mut self.history[class];
        if prefer != history.bands
            && (history.local.is_some() || history.parallel.is_some())
            && !cached
        {
            history.streak += 1;
            if history.streak >= 2 {
                history.bands = prefer;
                history.streak = 0;
            }
        } else {
            history.bands = prefer;
            history.streak = 0;
        }
        if fraction == 1. && (!fresh || !history.bands) {
            self.pending = Some((class, units));
        }
        history.bands
    }

    pub fn feedback(&mut self, ms: f64, hit: bool) {
        if matches!(self.path, Path::Bands | Path::Single) {
            self.cached = hit.then_some(self.path);
        }
        let Some((class, units)) = self.pending.take() else {
            return;
        };
        if !ms.is_finite() || ms <= 0. || (hit && class != 2) {
            return;
        }
        let history = &mut self.history[class];
        let slot = if self.path == Path::Bands {
            &mut history.parallel
        } else {
            &mut history.local
        };
        let sample = ms / units;
        *slot = Some(slot.map_or(sample, |old| {
            0.75 * old + 0.25 * sample.clamp(old * 0.25, old * 4.)
        }));
    }
}

fn ratio(region: Region, full: Region) -> f64 {
    f64::from(region.width()) * f64::from(region.height())
        / (f64::from(full.width()) * f64::from(full.height()))
}
