//! 视口局部的页池。每页的顶点和局部索引相邻，所有别名都在本帧分配结束后才发布。
//! 只在空闲区无法满足申请且继续扩容会越过预算时整理，未传完的页只搬运已写前缀。
use super::{GeometryStats, GpuFrameContext, cache::Key, wgpu};
use std::{collections::HashMap, ops::Range};

const BLOCK: u64 = 4 << 20;

#[derive(Default)]
struct FreeList(Vec<Range<u64>>);

impl FreeList {
    fn release(&mut self, mut span: Range<u64>) {
        let i = self.0.partition_point(|r| r.end < span.start);
        while i < self.0.len() && self.0[i].start <= span.end {
            let adjacent = self.0.remove(i);
            span.start = span.start.min(adjacent.start);
            span.end = span.end.max(adjacent.end);
        }
        self.0.insert(i, span);
    }

    fn take(&mut self, i: usize, len: u64) -> u64 {
        let range = &mut self.0[i];
        let start = range.start;
        range.start += len;
        if range.start == range.end {
            self.0.remove(i);
        }
        start
    }
}

struct Block {
    buffer: wgpu::Buffer,
    free: FreeList,
}

#[derive(Clone, Copy)]
struct Allocation {
    block: u64,
    offset: u64,
    size: u64,
}

#[derive(Default)]
pub(super) struct Arena {
    blocks: HashMap<u64, Block>,
    table: HashMap<Key, Allocation>,
    serial: u64,
    bytes: u64,
}

pub(super) struct Request {
    pub size: u64,
    pub written: u64,
}

impl Arena {
    pub fn slice(&self, key: Key) -> (&wgpu::Buffer, u64) {
        let a = self.table[&key];
        (&self.blocks[&a.block].buffer, a.offset)
    }

    fn reuse(&mut self, size: u64) -> Option<Allocation> {
        let (_, block, i) = self
            .blocks
            .iter()
            .flat_map(|(&id, b)| b.free.0.iter().enumerate().map(move |(i, span)| (span.end - span.start, id, i)))
            .filter(|&(n, _, _)| n >= size)
            .min()?;
        let offset = self.blocks.get_mut(&block)?.free.take(i, size);
        Some(Allocation { block, offset, size })
    }

    fn grow(&mut self, device: &wgpu::Device, missing: &[(Key, u64)], stats: &mut GeometryStats) {
        let mut pages = missing;
        while !pages.is_empty() {
            let mut bytes = 0;
            let mut count = 0;
            for &(key, size) in pages {
                if count > 0 && bytes + size > BLOCK {
                    break;
                }
                self.table.insert(
                    key,
                    Allocation {
                        block: self.serial,
                        offset: bytes,
                        size,
                    },
                );
                count += 1;
                bytes += size;
            }
            let usage =
                wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("geometry.page_pool"),
                size: bytes,
                usage,
                mapped_at_creation: false,
            });
            self.blocks.insert(
                self.serial,
                Block {
                    buffer,
                    free: FreeList::default(),
                },
            );
            self.bytes += bytes;
            self.serial += 1;
            stats.pool_allocations += 1;
            pages = &pages[count..];
        }
    }

    pub fn sync(&mut self, cx: &mut GpuFrameContext<'_>, requests: &HashMap<Key, Request>, limit: u64, stats: &mut GeometryStats) {
        self.table.retain(|key, a| {
            if requests.get(key).is_some_and(|req| req.size == a.size) {
                return true;
            }
            self.blocks.get_mut(&a.block).unwrap().free.release(a.offset..a.offset + a.size);
            false
        });
        let mut missing: Vec<_> = requests
            .iter()
            .filter(|(k, _)| !self.table.contains_key(*k))
            .map(|(&k, v)| (k, v.size))
            .collect();
        missing.sort_unstable_by_key(|&(key, n)| (std::cmp::Reverse(n), key));
        missing.retain(|&(key, n)| {
            if let Some(a) = self.reuse(n) {
                self.table.insert(key, a);
                stats.pool_reuses += 1;
                false
            } else {
                true
            }
        });
        let need = missing.iter().map(|x| x.1).sum::<u64>();
        if self.bytes + need > limit {
            self.blocks.retain(|_, b| {
                if matches!(&b.free.0[..], [r] if r.start == 0 && r.end == b.buffer.size()) {
                    self.bytes -= b.buffer.size();
                    return false;
                }
                true
            });
        }
        if self.bytes + need > limit {
            let old = std::mem::take(self);
            let mut all: Vec<_> = requests.iter().map(|(&k, r)| (k, r.size)).collect();
            all.sort_unstable();
            self.grow(cx.device, &all, stats);
            for (&key, r) in requests {
                if r.written == 0 {
                    continue;
                }
                let (src, from) = old.slice(key);
                let (dst, to) = self.slice(key);
                cx.encoder.copy_buffer_to_buffer(src, from, dst, to, r.written);
                stats.pool_copy_bytes += r.written;
            }
        } else {
            self.grow(cx.device, &missing, stats);
        }
        debug_assert!(self.bytes <= limit);
    }
    pub fn capacity(&self) -> u64 {
        self.bytes
    }
    pub fn account(&self, used: u64, stats: &mut GeometryStats) {
        stats.pool_blocks = self.blocks.len() as u32;
        stats.pool_free_bytes = self.bytes - used;
        stats.resident_bytes = self.bytes;
    }
}
