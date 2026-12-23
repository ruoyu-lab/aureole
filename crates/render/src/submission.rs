//! Windows 的 WARP 可以并行编码，但多个逻辑设备同时提交命令会让软件驱动崩溃。
//! 只协调队列提交。不能挪到设备锁或渲染器锁中，同一进程的不同设备也会相撞。

use crate::Gpu;
#[cfg(windows)]
use crate::{GpuBackend, GpuKind};

#[derive(Clone, Copy)]
pub(crate) struct Submission {
    #[cfg(windows)]
    warp: bool,
}

impl Submission {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        #[cfg(windows)]
        {
            let info = device.adapter_info();
            Self { warp: info.backend == wgpu::Backend::Dx12 && info.device_type == wgpu::DeviceType::Cpu }
        }
        #[cfg(not(windows))]
        {
            let _ = device;
            Self {}
        }
    }

    pub(crate) fn for_gpu(gpu: &Gpu) -> Self {
        #[cfg(not(windows))]
        let _ = gpu;
        Self {
            #[cfg(windows)]
            warp: is_warp(gpu.info.backend, gpu.info.kind),
        }
    }

    pub(crate) fn submit(self, queue: &wgpu::Queue, commands: Option<wgpu::CommandBuffer>) -> wgpu::SubmissionIndex {
        // submit 可能在当前线程调用完成回调。允许该回调再次提交，不能因递归拿锁死锁。
        // 编码器 finish、等待设备、映射和读像素都在锁外。
        #[cfg(windows)]
        let _guard = self.warp.then(|| WARP.lock());
        queue.submit(commands)
    }
}

#[cfg(windows)]
static WARP: parking_lot::ReentrantMutex<()> = parking_lot::const_reentrant_mutex(());

#[cfg(windows)]
fn is_warp(backend: GpuBackend, kind: GpuKind) -> bool {
    backend == GpuBackend::Dx12 && kind == GpuKind::Software
}

impl Gpu {
    pub(crate) fn submit(&self, commands: wgpu::CommandBuffer) -> wgpu::SubmissionIndex {
        Submission::for_gpu(self).submit(&self.queue, Some(commands))
    }
}
