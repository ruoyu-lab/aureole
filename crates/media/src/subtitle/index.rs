//! 区间树的叶子按开始时间排列，父节点记录子树里最晚的结束时间。
//! 顺序追加平摊 O(log n)，定位可直接跳过已经结束的整段，也能找回跨越跳转点的长字幕。
use super::{SubtitleContent, SubtitleCue};
use crate::MediaTime;

/// 按媒体时间检索的字幕。适合离线解析和播放中逐包追加。
#[derive(Clone, Debug, Default)]
pub struct SubtitleIndex {
    cues: Vec<SubtitleCue>,
    ends: Vec<MediaTime>,
    bytes: usize,
    // 批量预读时，尚无足够的过期条目，避免每次插入都重扫索引。
    next_sweep: usize,
}

impl SubtitleIndex {
    /// 批量构造，起点相同时保留文件顺序。
    pub fn new(mut cues: Vec<SubtitleCue>) -> Self {
        cues.retain(|c| c.start < c.end);
        cues.sort_by_key(|c| c.start);
        let bytes = cues.iter().map(weight).sum();
        let mut this = Self { cues, ends: Vec::new(), bytes, next_sweep: 0 };
        this.rebuild();
        this
    }

    /// 原始时间顺序的全部字幕。
    pub fn cues(&self) -> &[SubtitleCue] {
        &self.cues
    }

    /// 接收一条字幕。忽略时间无效或跳转后重复交付的同一条字幕。
    pub fn insert(&mut self, cue: SubtitleCue) -> bool {
        if cue.start >= cue.end {
            return false;
        }
        let i = self.cues.partition_point(|c| c.start <= cue.start);
        if self.cues[..i].iter().rev().take_while(|c| c.start == cue.start).any(|c| *c == cue) {
            return false;
        }
        self.bytes += weight(&cue);
        self.cues.insert(i, cue);
        let capacity = self.ends.len() / 2;
        if i + 1 != self.cues.len() || i >= capacity {
            self.rebuild();
        } else {
            // 新的显示集（包括清屏）会结束上一个没有明确结束时间的位图。
            if i != 0 && self.open_bitmap(i - 1) {
                self.update(i - 1);
            }
            self.update(i);
        }
        true
    }

    fn open_bitmap(&self, i: usize) -> bool {
        self.cues[i].end == MediaTime::MAX && matches!(self.cues[i].content, SubtitleContent::Bitmap(_))
    }

    fn end(&self, i: usize) -> MediaTime {
        if self.open_bitmap(i)
            && let Some(next) = self.cues.get(i + 1)
        {
            return next.start;
        }
        self.cues[i].end
    }

    fn rebuild(&mut self) {
        let size = self.cues.len().next_power_of_two();
        self.ends.clear();
        self.ends.resize(2 * size, MediaTime::MIN);
        for i in 0..self.cues.len() {
            self.ends[size + i] = self.end(i);
        }
        for i in (1..size).rev() {
            self.ends[i] = self.ends[i * 2].max(self.ends[i * 2 + 1]);
        }
    }

    fn update(&mut self, i: usize) {
        let mut node = self.ends.len() / 2 + i;
        self.ends[node] = self.end(i);
        while node > 1 {
            node /= 2;
            self.ends[node] = self.ends[node * 2].max(self.ends[node * 2 + 1]);
        }
    }

    /// 当前所有可见字幕。只克隆共享引用，文字与压缩位图保留在索引里。
    pub fn at(&self, time: MediaTime) -> Vec<SubtitleCue> {
        let limit = self.cues.partition_point(|c| c.start <= time);
        let mut out = Vec::new();
        if limit > 0 {
            self.visit(1, 0, self.ends.len() / 2, limit, time, &mut out);
        }
        out
    }

    fn visit(&self, node: usize, lo: usize, hi: usize, limit: usize, time: MediaTime, out: &mut Vec<SubtitleCue>) {
        if lo >= limit || self.ends[node] <= time {
            return;
        }
        if hi - lo == 1 {
            let mut cue = self.cues[lo].clone();
            if matches!(&cue.content, SubtitleContent::Bitmap(b) if b.is_empty()) {
                return;
            }
            cue.end = self.ends[node];
            out.push(cue);
            return;
        }
        let mid = (lo + hi) / 2;
        self.visit(node * 2, lo, mid, limit, time, out);
        self.visit(node * 2 + 1, mid, hi, limit, time, out);
    }

    /// 流式轨道只缓存有限历史，批量淘汰避免每条都移动数组。保留仍然有效的长字幕。
    pub(crate) fn trim(&mut self, now: MediaTime) {
        if self.cues.len() < 16_384 && self.bytes < 32 * 1024 * 1024 {
            return;
        }
        if self.cues.len() < self.next_sweep {
            return;
        }
        let batch = (self.cues.len() / 4).max(1);
        let mut count = batch;
        let mut i = 0;
        let base = self.ends.len() / 2;
        self.cues.retain(|_| {
            let remove = count > 0 && self.ends[base + i] <= now;
            i += 1;
            if remove {
                count -= 1;
            }
            !remove
        });
        self.next_sweep = self.cues.len() + count.min(256);
        if count == batch {
            return;
        }
        self.bytes = self.cues.iter().map(weight).sum();
        self.rebuild();
    }
}

fn weight(cue: &SubtitleCue) -> usize {
    match &cue.content {
        SubtitleContent::Text(t) => t.runs.iter().map(|r| r.text.len() + size_of_val(r)).sum(),
        SubtitleContent::Bitmap(b) => b.iter().map(|part| part.pixels.bytes()).sum(),
    }
}
