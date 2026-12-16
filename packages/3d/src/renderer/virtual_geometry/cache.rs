//! 驻留以一对同级页为替换单位。预留空间后再开始 I/O，缺页或失败保持上级可绘制。
//! 磁盘读取与管线编译分开排队，饱和时留待下一帧。
use super::super::{GpuMesh, resources::mesh_upload::write_page};
use super::arena::{Arena, Request};
use super::plan::Capacity;
use crate::{GeometryStats, MeshId, MeshletPage, VirtualMesh};
use aureole::gpu::{GpuFrameContext, wgpu};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, OnceLock, mpsc},
};

pub(super) type Key = (MeshId, u32);
type ResultPage = Result<Arc<MeshletPage>, String>;
type Job = Box<dyn FnOnce() + Send>;

fn load(asset: &VirtualMesh, id: u32) -> Option<State> {
    if asset.in_memory() {
        return Some(State::Decoded(asset.read_page(id)));
    }
    static QUEUE: OnceLock<Option<mpsc::SyncSender<Job>>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Job>(32);
        std::thread::Builder::new()
            .name("aureole-geometry".into())
            .spawn(move || {
                for job in rx {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                }
            })
            .ok()?;
        Some(tx)
    });
    let Some(queue) = queue else {
        return Some(State::Failed("无法启动几何加载线程".into()));
    };
    let (tx, rx) = mpsc::channel();
    let asset = asset.clone();
    match queue.try_send(Box::new(move || {
        let _ = tx.send(asset.read_page(id));
    })) {
        Ok(()) => Some(State::Reading(rx)),
        Err(mpsc::TrySendError::Full(_)) => None,
        Err(_) => Some(State::Failed("几何加载线程已退出".into())),
    }
}

enum State {
    Reading(mpsc::Receiver<ResultPage>),
    Decoded(ResultPage),
    Upload(Arc<MeshletPage>, u64),
    Ready(Arc<MeshletPage>, Option<(wgpu::Buffer, u32)>),
    Failed(String),
}

struct Slot {
    state: State,
    last: u64,
    cost: Capacity,
}
#[derive(Default)]
pub(super) struct Cache {
    slots: HashMap<Key, Slot>,
    clock: u64,
    scratch: Vec<u8>,
    arena: Arena,
    requests: HashMap<Key, Request>,
    assets: HashMap<MeshId, VirtualMesh>,
}

impl Cache {
    pub fn contains(&self, key: Key, asset: &VirtualMesh) -> bool {
        self.slots.contains_key(&key) && self.assets.get(&key.0).is_some_and(|old| old.same_page(asset, key.1))
    }

    pub fn empty(&self) -> bool {
        self.assets.is_empty()
    }
    pub fn ready(&self, key: Key) -> Option<&MeshletPage> {
        match &self.slots.get(&key)?.state {
            State::Ready(page, _) => Some(page),
            _ => None,
        }
    }

    pub fn mesh(&mut self, key: Key, cx: &GpuFrameContext<'_>, wire: bool) -> GpuMesh {
        let State::Ready(page, wire_buffer) = &mut self.slots.get_mut(&key).unwrap().state else {
            unreachable!()
        };
        if wire && wire_buffer.is_none() {
            *wire_buffer = super::super::resources::build_wireframe_index_buffer(cx.device, cx.queue, &page.mesh.indices);
        }
        let (buf, offset) = self.arena.slice(key);
        GpuMesh {
            page_offset: Some(offset),
            vertex_buf: buf.clone(),
            index_buf: buf.clone(),
            vertex_count: page.mesh.vertices.len() as u32,
            index_count: page.mesh.indices.len() as u32,
            bounds: page.mesh.bounds,
            wire_index_buf: wire_buffer.clone(),
            custom_buf: None,
            skin_buf: None,
            vertex_patch: None,
            version: 1,
            write_seq: 0,
        }
    }

    pub fn errors(&self) -> Vec<(MeshId, u32, String)> {
        let mut errors: Vec<_> = self
            .slots
            .iter()
            .filter_map(|(&(id, page), slot)| {
                if let State::Failed(msg) = &slot.state {
                    Some((id, page, msg.clone()))
                } else {
                    None
                }
            })
            .collect();
        errors.sort_unstable();
        errors
    }

    pub fn retry(&mut self) {
        self.requests.clear();
        self.slots.retain(|_, slot| !matches!(slot.state, State::Failed(_)));
    }

    pub fn update(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        assets: &HashMap<MeshId, VirtualMesh>,
        plan: &super::Plan,
        mut upload: u64,
        stats: &mut GeometryStats,
    ) -> u64 {
        self.clock += 1;
        let requested: &HashSet<_> = &plan.wanted;
        let mut free = plan.spare;
        let mut stale = Vec::new();
        let mut reserved = Capacity::default();
        let previous = self.slots.len();
        self.slots.retain(|&(id, page), slot| {
            if !assets
                .get(&id)
                .zip(self.assets.get(&id))
                .is_some_and(|(a, b)| a.same_page(b, page))
            {
                return false;
            }
            if requested.contains(&(id, page)) {
                slot.last = self.clock;
                reserved.gpu += slot.cost.gpu;
                reserved.total += slot.cost.total;
            } else if matches!(slot.state, State::Ready(..)) {
                stale.push((slot.last, (id, page)));
            } else {
                return false;
            }
            true
        });
        self.assets.clone_from(assets);
        stale.sort_unstable();
        for (_, key) in stale.into_iter().rev() {
            let cost = self.slots[&key].cost;
            if !free.reserve(cost) {
                self.slots.remove(&key);
                stats.evictions += 1;
            } else {
                reserved.gpu += cost.gpu;
                reserved.total += cost.total;
            }
        }
        let mut changed = self.slots.len() != previous;
        let mut saturated = false;
        for &key in &plan.order {
            let (id, page) = key;
            let asset = &assets[&id];
            let cost = Capacity::cost(asset, page);
            if let std::collections::hash_map::Entry::Vacant(entry) = self.slots.entry(key) {
                if (upload < 4 && asset.in_memory()) || (saturated && !asset.in_memory()) {
                    stats.pending_pages += 1;
                    continue;
                }
                let Some(state) = load(asset, page) else {
                    saturated = true;
                    stats.pending_pages += 1;
                    continue;
                };
                changed = true;
                entry.insert(Slot {
                    state,
                    last: self.clock,
                    cost,
                });
                reserved.gpu += cost.gpu;
                reserved.total += cost.total;
            }
        }
        let limit = reserved.gpu + free.gpu.min(free.total);
        if changed || self.arena.capacity() > limit || self.slots.len() != self.requests.len() {
            self.requests.clear();
            for (&key, slot) in &self.slots {
                let written = match &slot.state {
                    State::Ready(..) => slot.cost.gpu,
                    State::Upload(_, n) => *n,
                    _ => 0,
                };
                self.requests.insert(
                    key,
                    Request {
                        size: slot.cost.gpu,
                        written,
                    },
                );
            }
            self.arena.sync(cx, &self.requests, limit, stats);
        }
        self.arena.account(reserved.gpu, stats);
        for &key in &plan.order {
            let Some(slot) = self.slots.get_mut(&key) else {
                continue;
            };
            if let State::Reading(rx) = &slot.state {
                match rx.try_recv() {
                    Ok(value) => slot.state = State::Decoded(value),
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(_) => slot.state = State::Failed("读取几何页中断".into()),
                }
            }
            if let State::Decoded(result) = &slot.state {
                slot.state = match result {
                    Ok(data) => State::Upload(data.clone(), 0),
                    Err(msg) => State::Failed(msg.clone()),
                }
            }
            if upload >= 4
                && let State::Upload(data, offset) = &mut slot.state
            {
                let (buf, base) = self.arena.slice(key);
                let n = write_page(cx.queue, buf, base, &data.mesh, *offset, upload, &mut self.scratch);
                stats.uploaded_bytes += n;
                upload -= n;
                *offset += n;
                if *offset == slot.cost.gpu {
                    slot.state = State::Ready(data.clone(), None);
                }
            }
            match slot.state {
                State::Ready(..) => {}
                State::Failed(_) => stats.failed_pages += 1,
                _ => stats.pending_pages += 1,
            }
        }
        reserved.total - reserved.gpu
    }
}
