//! 只在遇到多组测量约束时扩展。容器放置结果和内容测量结果分开，
//! 不能用仅测量的尺寸替代有基线、溢出和定位信息的完整布局。
use crate::layout_types::{
    AvailableSpace, LayoutInput, LayoutOutput, Line, RequestedAxis, RunMode, Size, SizingMode,
};
use aureole_inline::InlineVec;
use std::num::NonZeroU32;

pub(super) struct Cache {
    placed: Option<(Key, LayoutOutput)>,
    tail: Option<NonZeroU32>,
    live: u8,
    grid_line: bool,
}

// 每棵树一份连续存储。一个节点的记录构成至多九项的环，tail 指向最新一项，
// tail.next 是覆盖候选。清空时只标记失效，下次写入或卸载时整环接回空闲链。
const LIMIT: u8 = 9;
struct Entry {
    key: Key,
    size: Size<f32>,
    next: Option<NonZeroU32>,
}

#[derive(Default)]
pub(super) struct Measurements {
    slots: InlineVec<Entry, 8>,
    free: Option<NonZeroU32>,
}

impl Measurements {
    fn acquire(&mut self, key: Key, size: Size<f32>) -> NonZeroU32 {
        if let Some(id) = self.free {
            let slot = &mut self.slots[id.get() as usize - 1];
            self.free = slot.next;
            slot.key = key;
            slot.size = size;
            return id;
        }
        let id = u32::try_from(self.slots.len() + 1)
            .ok()
            .and_then(NonZeroU32::new)
            .expect("测量槽已耗尽");
        self.slots.push(Entry {
            key,
            size,
            next: None,
        });
        id
    }
    fn recycle(&mut self, tail: NonZeroU32) {
        let end = &mut self.slots[tail.get() as usize - 1];
        std::mem::swap(&mut self.free, &mut end.next);
    }
    pub(super) fn release(&mut self, cache: Cache) {
        if let Some(tail) = cache.tail {
            self.recycle(tail);
        }
    }
}

// 给定尺寸和可用空间互斥。区分父级强制尺寸与可作为百分比基准的确定尺寸。
#[derive(Clone, Copy, PartialEq)]
enum Source {
    Known,
    Indefinite,
    Available,
    Min,
    Max,
}

fn bound(size: Option<f32>, definite: bool, available: AvailableSpace) -> (Source, f32) {
    match (size, definite, available) {
        (Some(n), true, _) => (Source::Known, n),
        (Some(n), false, _) => (Source::Indefinite, n),
        (_, _, AvailableSpace::MinContent) => (Source::Min, 0.),
        (_, _, AvailableSpace::MaxContent) => (Source::Max, 0.),
        (_, _, AvailableSpace::Definite(n)) => (Source::Available, n),
    }
}

// 数值和来源分开排布。保留完整浮点精度和可选参照的存在性，None 不等同于零。
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Key {
    lengths: [f32; 4],
    source: [Source; 2],
    has_parent: [bool; 2],
    axis: RequestedAxis,
    mode: SizingMode,
    collapse: Line<bool>,
}

pub(super) fn key(input: &LayoutInput) -> Key {
    let k = input.known_dimensions;
    let d = input.known_dimensions_are_definite;
    let a = input.available_space;
    let p = input.parent_size;
    let (x, w) = bound(k.width, d.width, a.width);
    let (y, h) = bound(k.height, d.height, a.height);
    Key {
        lengths: [
            w,
            h,
            p.width.unwrap_or_default(),
            p.height.unwrap_or_default(),
        ],
        source: [x, y],
        has_parent: [p.width.is_some(), p.height.is_some()],
        axis: input.axis,
        mode: input.sizing_mode,
        collapse: input.vertical_margins_are_collapsible,
    }
}

impl Cache {
    pub(super) fn new() -> Self {
        Self {
            placed: None,
            tail: None,
            live: 0,
            grid_line: false,
        }
    }
    pub(super) fn is_empty(&self) -> bool {
        self.placed.is_none() && self.live == 0
    }
    pub(super) fn clear(&mut self) {
        self.grid_line = false;
        self.placed = None;
        self.live = 0;
    }
    pub(super) fn get(&self, pool: &Measurements, input: &LayoutInput) -> Option<LayoutOutput> {
        let query = key(input);
        match input.run_mode {
            RunMode::PerformHiddenLayout => None,
            RunMode::PerformLayout => {
                let (stored, output) = self.placed.as_ref()?;
                (*stored == query).then_some(*output)
            }
            RunMode::ComputeSize => {
                let mut id = self.tail?;
                for _ in 0..self.live {
                    let entry = &pool.slots[id.get() as usize - 1];
                    let axis = entry.key.axis;
                    if (axis == RequestedAxis::Both || axis == query.axis)
                        && entry.key == (Key { axis, ..query })
                    {
                        return Some(LayoutOutput::from_outer_size(entry.size));
                    }
                    id = entry.next?;
                }
                None
            }
        }
    }
    pub(super) fn place(&mut self, input: &LayoutInput, output: LayoutOutput) {
        self.grid_line = false;
        self.placed = Some((key(input), output));
    }

    // 仅限无内边距、无尺寸上下限的网格叶子。上次位置由单行文字确定时，
    // 新列宽仍能容纳整行，溢出和基线保持不变。更新键以免其它路径读到旧尺寸。
    pub(super) fn grid_line(
        &mut self,
        input: &LayoutInput,
        size: Size<f32>,
    ) -> Option<LayoutOutput> {
        if !self.grid_line {
            return None;
        }
        let (stored, result) = self.placed.as_mut()?;
        if size.width < result.scrollable_overflow_rect.rect().right {
            return None;
        }
        if result.size != size
            || stored.lengths[2] != input.parent_size.width?
            || stored.lengths[3] != input.parent_size.height?
        {
            result.size = size;
            *stored = key(input);
        }
        Some(*result)
    }

    pub(super) fn mark_grid_line(&mut self) {
        self.grid_line = true;
    }

    pub(super) fn store(
        &mut self,
        pool: &mut Measurements,
        input: &LayoutInput,
        output: LayoutOutput,
    ) {
        match input.run_mode {
            RunMode::PerformHiddenLayout => {}
            RunMode::PerformLayout => self.place(input, output),
            RunMode::ComputeSize => {
                let k = key(input);
                if self.live == 0
                    && let Some(old) = self.tail.take()
                {
                    pool.recycle(old);
                }
                let id = if self.live == LIMIT {
                    let first = pool.slots[self.tail.unwrap().get() as usize - 1]
                        .next
                        .unwrap();
                    let slot = &mut pool.slots[first.get() as usize - 1];
                    slot.key = k;
                    slot.size = output.size;
                    first
                } else {
                    let new = pool.acquire(k, output.size);
                    let first = match self.tail {
                        Some(old) => pool.slots[old.get() as usize - 1]
                            .next
                            .replace(new)
                            .unwrap(),
                        None => new,
                    };
                    pool.slots[new.get() as usize - 1].next = Some(first);
                    self.live += 1;
                    new
                };
                self.tail = Some(id);
            }
        }
    }
}
