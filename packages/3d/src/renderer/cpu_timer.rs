//! 只在请求统计时采样。CPU 编码和 GPU 计时分开，不能相加当作用户感知的帧间隔。
use std::time::Instant;

/// 当前帧渲染器在 CPU 上各阶段的耗时，单位为毫秒。包含等待场景锁的时间，
/// 不含宿主队列提交、GPU 完成等待、像素回读与屏幕呈现。
#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub struct CpuTimings3D {
    /// 驱动器、相机、设备及首帧准备。
    pub prepare: f32,
    /// 场景捕获、流式调度与共享 GPU 资源更新。
    pub resources: f32,
    /// 可见性、批次、管线和实例数据准备。
    pub batches: f32,
    /// 动画、层次调度和绘制命令编码。
    pub encode: f32,
}

impl CpuTimings3D {
    /// 四段耗时之和。
    pub fn total_ms(self) -> f32 {
        self.prepare + self.resources + self.batches + self.encode
    }
}

pub(super) struct Timer(Option<Instant>);

impl Timer {
    pub fn new(enabled: bool) -> Self {
        Self(enabled.then(Instant::now))
    }
    pub fn split(&mut self) -> f32 {
        let Some(start) = &mut self.0 else { return 0. };
        let now = Instant::now();
        let ms = now.duration_since(*start).as_secs_f32() * 1000.;
        *start = now;
        ms
    }
}
