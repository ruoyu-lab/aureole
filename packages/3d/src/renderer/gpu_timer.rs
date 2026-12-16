//! 三维渲染器各通道 GPU 时间戳计时（异步多槽不阻塞读回）。
//!
//! 仅在逻辑设备启用了 `wgpu::Features::TIMESTAMP_QUERY` 时创建；未启用时调用方不持有本对象，零开销。
//!
//! 工作方式（兼容 Apple Metal、DX12、Vulkan）：
//! - 每个槽位持有一个可容纳 [`MAX_PASSES_PER_FRAME`] 对起止时间戳的 `wgpu::QuerySet`、解析缓冲与 `MAP_READ` 读回缓冲；
//! - 第 N 帧在各渲染通道/计算通道的 `timestamp_writes` 里记录一对 `(begin, end)` 索引，帧末标为 `WRITTEN`；
//! - 第 N+1 帧编码开头把 `WRITTEN` 槽 `resolve_query_set` + `copy_buffer_to_buffer` 到读回缓冲（规避 Apple GPU 同命令缓冲片元结束时间戳尚未落盘的问题），标为 `RESOLVED`；
//! - 第 N+2 帧编码开头（此时第 N+1 帧已提交）发起异步 `map_async(Read)`，标为 `MAPPING`；
//! - 后续帧调用 `device.poll(Poll)` 收割 `READY` 槽，按通道名合并累加毫秒数并更新最近一次快照，绝不阻塞 CPU 等 GPU。

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use aureole::gpu::wgpu;

/// 单帧最多记录的通道数（每通道占用 2 个时间戳下标：开始与结束；128 × 8 = 1024 字节，自然满足 256 字节解析对齐）
const MAX_PASSES_PER_FRAME: u32 = 64;
const QUERIES_PER_SLOT: u32 = MAX_PASSES_PER_FRAME * 2;
const SLOT_BYTES: u64 = QUERIES_PER_SLOT as u64 * 8;
/// 环形槽位数：全部槽位共用 1 个 `wgpu::QuerySet`（规避 Metal 单设备并发 `MTLCounterSampleBuffer` 数量上限）
const SLOT_COUNT: usize = 4;
const TOTAL_QUERIES: u32 = QUERIES_PER_SLOT * SLOT_COUNT as u32;
const TOTAL_RESOLVE_BYTES: u64 = SLOT_BYTES * SLOT_COUNT as u64;

const STATE_FREE: u8 = 0;
const STATE_WRITTEN: u8 = 1;
const STATE_RESOLVED: u8 = 2;
const STATE_MAPPING: u8 = 3;
const STATE_READY: u8 = 4;

struct TimerSlot {
    frame: u64,
    base_index: u32,
    resolve_offset: u64,
    readback_buf: wgpu::Buffer,
    names: Vec<String>,
    pass_count: u32,
    state: Arc<AtomicU8>,
}

/// 跨帧多槽异步 GPU 通道计时器（单 `QuerySet` + 单 `resolve_buf` 分段复用）
pub(crate) struct PassGpuTimer {
    query_set: wgpu::QuerySet,
    resolve_buf: wgpu::Buffer,
    slots: Vec<TimerSlot>,
    period_ns: f64,
    last_timings: Vec<(String, f32)>,
    fresh_ms: Option<f32>,
    last_frame: Option<u64>,
    span_ms: Option<f32>,
}

/// 单帧时间戳分配器（借用当前帧空闲槽位；未启用计时或所有槽位在途时内部为 `None`，零开销）
pub(crate) struct FramePassRecorder<'a> {
    slot: Option<ActiveSlot<'a>>,
}

struct ActiveSlot<'a> {
    query_set: &'a wgpu::QuerySet,
    base_index: u32,
    names: &'a mut Vec<String>,
    pass_count: &'a mut u32,
    state: &'a AtomicU8,
}

impl PassGpuTimer {
    /// 当设备启用了 `TIMESTAMP_QUERY` 时创建计时器，否则返回 `None`（零开销）
    pub(crate) fn try_new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let period_ns = f64::from(queue.get_timestamp_period());
        if !period_ns.is_finite() || period_ns <= 0.0 {
            return None;
        }
        let query_set = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("scene3d.pass_timer_qs"),
            ty: wgpu::QueryType::Timestamp,
            count: TOTAL_QUERIES,
        });
        let resolve_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.pass_timer_resolve"),
            size: TOTAL_RESOLVE_BYTES,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let slots = (0..SLOT_COUNT)
            .map(|i| TimerSlot {
                frame: 0,
                base_index: i as u32 * QUERIES_PER_SLOT,
                resolve_offset: i as u64 * SLOT_BYTES,
                readback_buf: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.pass_timer_readback"),
                    size: SLOT_BYTES,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                names: Vec::with_capacity(16),
                pass_count: 0,
                state: Arc::new(AtomicU8::new(STATE_FREE)),
            })
            .collect();
        Some(Self {
            query_set,
            resolve_buf,
            slots,
            period_ns,
            last_timings: Vec::new(),
            fresh_ms: None,
            last_frame: None,
            span_ms: None,
        })
    }

    /// 每帧开始录制命令前调用：
    /// 1. 非阻塞轮询并收割已就绪的读回槽；
    /// 2. 对上一帧已解析拷贝完毕的槽位发起异步 `map_async`；
    /// 3. 在当前 `encoder` 开头把上一帧写入完毕的槽位解析并拷贝到读回缓冲；
    /// 4. 挑选一个空闲槽位供本帧各通道记录时间戳。
    pub(crate) fn begin_frame<'a>(
        &'a mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        frame: u64,
        sample: bool,
    ) -> FramePassRecorder<'a> {
        // 1. 非阻塞检查是否有槽位映射完成
        let _ = device.poll(wgpu::PollType::Poll);
        for slot in &mut self.slots {
            if slot.state.load(Ordering::Acquire) != STATE_READY {
                continue;
            }
            let count = slot.pass_count as usize;
            let byte_len = (count * 16) as u64;
            if count > 0
                && self.last_frame.is_none_or(|previous| previous < slot.frame)
                && byte_len <= SLOT_BYTES
                && let Ok(view) = slot.readback_buf.get_mapped_range(0..byte_len)
            {
                let ticks: Vec<u64> = view.as_chunks::<8>().0.iter().copied().map(u64::from_ne_bytes).collect();
                self.last_timings = aggregate_pass_timings(&slot.names, &ticks, self.period_ns);
                self.last_frame = Some(slot.frame);
                self.span_ms = timestamp_span(&ticks, self.period_ns);
                self.fresh_ms = self.span_ms;
            }
            slot.readback_buf.unmap();
            slot.names.clear();
            slot.pass_count = 0;
            slot.state.store(STATE_FREE, Ordering::Release);
        }

        // 2. 上一帧已经 resolve + copy 并提交的槽位：发起异步 map_async（不阻塞）
        for slot in &mut self.slots {
            if slot.state.load(Ordering::Acquire) != STATE_RESOLVED {
                continue;
            }
            let byte_len = u64::from(slot.pass_count) * 16;
            if byte_len == 0 || byte_len > SLOT_BYTES {
                slot.names.clear();
                slot.pass_count = 0;
                slot.state.store(STATE_FREE, Ordering::Release);
                continue;
            }
            let state = Arc::clone(&slot.state);
            state.store(STATE_MAPPING, Ordering::Release);
            slot.readback_buf.map_async(wgpu::MapMode::Read, 0..byte_len, move |res| {
                state.store(if res.is_ok() { STATE_READY } else { STATE_FREE }, Ordering::Release);
            });
        }

        // 3. 把先前写入时间戳但尚未 resolve 的槽位在本帧命令开头解析并拷贝到读回缓冲
        for slot in &mut self.slots {
            if slot.state.load(Ordering::Acquire) != STATE_WRITTEN {
                continue;
            }
            let count = slot.pass_count;
            if count == 0 || count > MAX_PASSES_PER_FRAME {
                slot.names.clear();
                slot.pass_count = 0;
                slot.state.store(STATE_FREE, Ordering::Release);
                continue;
            }
            let query_count = count * 2;
            let byte_len = u64::from(query_count) * 8;
            encoder.resolve_query_set(
                &self.query_set,
                slot.base_index..(slot.base_index + query_count),
                &self.resolve_buf,
                slot.resolve_offset,
            );
            encoder.copy_buffer_to_buffer(&self.resolve_buf, slot.resolve_offset, &slot.readback_buf, 0, byte_len);
            slot.state.store(STATE_RESOLVED, Ordering::Release);
        }

        // 4. 挑选一个空闲槽位供本帧写入
        if !sample {
            return FramePassRecorder::disabled();
        }
        let free_idx = self.slots.iter().position(|s| s.state.load(Ordering::Acquire) == STATE_FREE);
        match free_idx {
            Some(idx) => {
                let slot = &mut self.slots[idx];
                slot.frame = frame;
                slot.names.clear();
                slot.pass_count = 0;
                FramePassRecorder {
                    slot: Some(ActiveSlot {
                        query_set: &self.query_set,
                        base_index: slot.base_index,
                        names: &mut slot.names,
                        pass_count: &mut slot.pass_count,
                        state: &slot.state,
                    }),
                }
            }
            None => FramePassRecorder::disabled(),
        }
    }

    /// 返回最近一次已完成异步读回的各通道 GPU 耗时（单位：毫秒）
    pub(crate) fn last_timings(&self) -> Vec<(String, f32)> {
        self.last_timings.clone()
    }

    pub(super) fn last_frame(&self) -> Option<u64> {
        self.last_frame
    }

    pub(super) fn span_ms(&self) -> Option<f32> {
        self.span_ms
    }

    pub(super) fn take_gpu_ms(&mut self) -> Option<f32> {
        self.fresh_ms.take()
    }
}

impl<'a> FramePassRecorder<'a> {
    /// 空录制器（未开启 `TIMESTAMP_QUERY` 或所有槽位在途时使用，零开销）
    pub(crate) fn disabled() -> Self {
        Self { slot: None }
    }

    /// 本帧是否处于激活的 GPU 计时状态
    pub(crate) fn is_enabled(&self) -> bool {
        self.slot.is_some()
    }

    /// 为单个渲染或计算通道分配一对 `(query_set, begin_index, end_index)` 时间戳下标
    pub(crate) fn allocate_pair(&mut self, name: impl Into<String>) -> Option<(&'a wgpu::QuerySet, u32, u32)> {
        let active = self.slot.as_mut()?;
        if *active.pass_count >= MAX_PASSES_PER_FRAME {
            return None;
        }
        let begin = active.base_index + *active.pass_count * 2;
        let end = begin + 1;
        *active.pass_count += 1;
        active.names.push(name.into());
        Some((active.query_set, begin, end))
    }

    /// 构造传给 `wgpu::RenderPassDescriptor::timestamp_writes` 的写入配置
    pub(crate) fn render_pass_writes(&mut self, name: impl Into<String>) -> Option<wgpu::RenderPassTimestampWrites<'a>> {
        let (query_set, begin, end) = self.allocate_pair(name)?;
        Some(wgpu::RenderPassTimestampWrites {
            query_set,
            beginning_of_pass_write_index: Some(begin),
            end_of_pass_write_index: Some(end),
        })
    }

    /// 构造传给 `wgpu::ComputePassDescriptor::timestamp_writes` 的写入配置
    pub(crate) fn compute_pass_writes(&mut self, name: impl Into<String>) -> Option<wgpu::ComputePassTimestampWrites<'a>> {
        let (query_set, begin, end) = self.allocate_pair(name)?;
        Some(wgpu::ComputePassTimestampWrites {
            query_set,
            beginning_of_pass_write_index: Some(begin),
            end_of_pass_write_index: Some(end),
        })
    }

    /// 为后续主通道、阴影与后处理保留查询槽；繁忙批次不因计时再划分通道。
    pub(crate) fn geometry_writes(&mut self, name: &'static str) -> Option<wgpu::ComputePassTimestampWrites<'a>> {
        if *self.slot.as_ref()?.pass_count >= MAX_PASSES_PER_FRAME / 2 {
            return None;
        }
        self.compute_pass_writes(name)
    }

    /// 借出供 [`crate::CustomPassContext`] 使用的计时帮手
    pub(crate) fn helper(&mut self) -> crate::extend::PassTimerHelper<'_> {
        match self.slot.as_mut() {
            Some(active) => crate::extend::PassTimerHelper::from_parts(
                active.query_set,
                active.base_index,
                active.names,
                active.pass_count,
                MAX_PASSES_PER_FRAME,
            ),
            None => crate::extend::PassTimerHelper::disabled(),
        }
    }

    /// 结束本帧录制：若本帧写入了至少一个通道则将槽位标记为 `WRITTEN` 待下一帧解析
    pub(crate) fn finish(self) {
        if let Some(active) = self.slot
            && *active.pass_count > 0
        {
            active.state.store(STATE_WRITTEN, Ordering::Release);
        }
    }
}

// GPU 允许前后通道重叠。把它们的时长相加会重复计算，影响自动画质和瓶颈判断。
fn timestamp_span(ticks: &[u64], period_ns: f64) -> Option<f32> {
    let mut first = u64::MAX;
    let mut last = 0;
    for &[start, end] in ticks.as_chunks::<2>().0 {
        if end > start && end != u64::MAX {
            first = first.min(start);
            last = last.max(end);
        }
    }
    let ms = last.checked_sub(first)? as f64 * period_ns / 1e6;
    (ms.is_finite() && ms > 0. && ms <= 10_000.).then_some(ms as f32)
}

/// 按首次出现顺序将各通道的时间戳差值换算为毫秒，同名通道自动累加（例如多级阴影或两遍主通道）
fn aggregate_pass_timings(names: &[String], ticks: &[u64], period_ns: f64) -> Vec<(String, f32)> {
    let mut out: Vec<(String, f64)> = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let Some(&t0) = ticks.get(i * 2) else { break };
        let Some(&t1) = ticks.get(i * 2 + 1) else { break };
        let ms = if t1 >= t0 {
            let delta = (t1 - t0) as f64 * period_ns / 1_000_000.0;
            // 过滤驱动重置/休眠可能产生的离群极大值（超过 10 秒）
            if delta.is_finite() && delta <= 10_000.0 { delta } else { 0.0 }
        } else {
            0.0
        };
        if let Some((_, sum)) = out.iter_mut().find(|(n, _)| n == name) {
            *sum += ms;
        } else {
            out.push((name.clone(), ms));
        }
    }
    out.into_iter().map(|(n, ms)| (n, ms as f32)).collect()
}
