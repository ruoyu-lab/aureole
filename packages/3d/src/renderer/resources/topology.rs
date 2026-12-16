//! 只读的层次缓冲随最后一个使用者释放。GPU 设备和源层次确定身份，
//! 不按网格号复用，防止资源替换、撤销或慢视口读到其他版本的拓扑。
use super::*;
use crate::virtual_mesh::Hierarchy;
use std::sync::Mutex;

pub(in crate::renderer) struct Topology {
    pub tree: Arc<Hierarchy>,
    pub data: wgpu::Buffer,
    written: Mutex<u64>,
}

impl Topology {
    pub fn upload(&self, queue: &wgpu::Queue, available: u64) -> (u64, bool) {
        let mut written = crate::lock(&self.written);
        let n = (self.data.size() - *written).min(available) / 4 * 4;
        if n > 0 {
            let start = *written as usize;
            queue.write_buffer(&self.data, *written, &self.tree.bytes[start..start + n as usize]);
            *written += n;
        }
        (n, *written == self.data.size())
    }
}

#[derive(Default)]
pub(super) struct Pool {
    entries: HashMap<usize, Weak<Topology>>,
}

impl Pool {
    pub(super) fn bytes(&self) -> u64 {
        self.entries.values().filter_map(Weak::upgrade).map(|t| t.data.size()).sum()
    }
}

impl SharedGpu {
    pub(in crate::renderer) fn topology(
        &mut self,
        cx: &GpuFrameContext<'_>,
        tree: &Arc<Hierarchy>,
        available: u64,
    ) -> Option<(Arc<Topology>, u64)> {
        let pool = &mut self.sets.get_mut(&cx.gpu_id)?.topology;
        let key = Arc::as_ptr(tree) as usize;
        if let Some(asset) = pool.entries.get(&key).and_then(Weak::upgrade) {
            return Some((asset, 0));
        }
        let size = tree.bytes.len() as u64;
        if size > available {
            return None;
        }
        if pool.entries.len() == pool.entries.capacity() {
            pool.entries.retain(|_, v| v.strong_count() != 0);
        }
        let asset = Arc::new(Topology {
            tree: tree.clone(),
            data: cx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("hierarchy.topology"),
                size,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            written: Mutex::new(0),
        });
        pool.entries.insert(key, Arc::downgrade(&asset));
        Some((asset, size))
    }
}
