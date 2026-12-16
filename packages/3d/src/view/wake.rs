//! 共享控制器与视口的连接。只在挂载列表变化时复制列表，唤醒时不持锁。
use super::{GpuSurfaceHandle, Scene3D};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

type Wake = Arc<dyn Fn(bool) + Send + Sync>;

#[derive(Default)]
struct Source {
    listeners: Mutex<Arc<Vec<(u64, Wake)>>>,
    // 最后一个视口卸载后，下一次挂载可能使用一条从零开始的宿主时间线。
    epoch: AtomicU64,
}

/// 可跨线程克隆的按需出帧通知源。用 [`super::Viewport3D::wake_on`] 绑定一个或多个视口。
/// 只在数据变化时通知，不需要轮询。视口卸载时自动解除绑定。
#[derive(Clone, Default)]
pub struct ViewportWake(Arc<Source>);

impl ViewportWake {
    /// 创建独立的通知源。
    pub fn new() -> Self {
        Self::default()
    }

    /// 请求重画，适合编辑、异步任务完成和单次输入。
    pub fn request_redraw(&self) {
        self.notify(false, false);
    }

    /// 启动连续出帧，直到视口的推进器和其他活动全部停止。
    pub fn request_frames(&self) {
        self.notify(true, false);
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.0.epoch.load(Ordering::Acquire)
    }

    // 相机和场景工具在渲染中已被当前视口消费，异步操作则可能在本帧消费点之后才提交。
    pub(crate) fn wake(&self, continuous: bool) {
        self.notify(continuous, true);
    }

    fn notify(&self, continuous: bool, skip_current: bool) {
        let listeners = crate::lock(&self.0.listeners).clone();
        for (token, wake) in listeners.iter() {
            if !skip_current || !Scene3D::is_rendering(*token) {
                wake(continuous);
            }
        }
    }
}

pub(super) struct Subscription {
    pub token: u64,
    pub handle: GpuSurfaceHandle,
    pub scene: Scene3D,
    sources: Vec<ViewportWake>,
}

impl Subscription {
    pub fn new(scene: Scene3D, handle: GpuSurfaceHandle, sources: Vec<ViewportWake>) -> Self {
        let token = scene.watch(handle.clone());
        let target = handle.clone();
        let wake: Wake = Arc::new(move |settling| {
            if settling {
                target.set_continuous(true);
            }
            target.request_redraw();
        });
        for source in &sources {
            let mut listeners = crate::lock(&source.0.listeners);
            if listeners.is_empty() {
                source.0.epoch.store(token, Ordering::Release);
            }
            if !listeners.iter().any(|(id, _)| *id == token) {
                Arc::make_mut(&mut listeners).push((token, wake.clone()));
            }
        }
        Self {
            token,
            handle,
            scene,
            sources,
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        for source in &self.sources {
            Arc::make_mut(&mut crate::lock(&source.0.listeners)).retain(|(token, _)| *token != self.token);
        }
        self.scene.unwatch(self.token);
    }
}
