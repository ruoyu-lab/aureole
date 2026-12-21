//! 自主时钟。视口只读取最近一次完整发布，慢渲染不会积压逐帧命令。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::{FixedStep, Simulation3D, SimulationOptions, SimulationFrame, SimulationPoses};
use crate::{OrbitCamera, Scene3D, Viewport3D, viewport_3d};

/// 最新输入快照。用短临界区更新按住的键和待消费的边沿，求解器取样后立即释放锁。
pub struct SimulationInput<T>(Arc<Mutex<T>>);

impl<T> Clone for SimulationInput<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> SimulationInput<T> {
    /// 创建输入槽，适合按键状态、摇杆和指针。
    pub fn new(value: T) -> Self {
        Self(Arc::new(Mutex::new(value)))
    }

    /// 原子修改输入。闭包内不要重入或等待求解器。
    pub fn update<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        f(&mut *crate::lock(&self.0))
    }

    /// 返回当前快照并消费一次性事件。持续输入由调用方保留。
    pub fn sample(&self, consume: impl FnOnce(&mut T)) -> T where T: Clone {
        self.update(|value| {
            let sample = value.clone();
            consume(value);
            sample
        })
    }
}

/// 拥有独立时钟的后台仿真。保持该句柄存活，释放时唤醒并回收线程。
/// 视口不等待求解回调。播放场景的 [批量修改](Scene3D::batch) 中可以暂停、继续和单步。
/// 这些控制方法会等待当前求解结束。求解回调只写姿态，不要在回调中反向等待调用者或重入控制方法。
pub struct SimulationThread {
    sim: Simulation3D,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl SimulationThread {
    /// 以指定频率请求姿态发布。固定步频率来自 `config`。发布慢于求解时一次可执行多步。
    pub fn spawn(
        source: &Scene3D,
        config: SimulationOptions,
        publish_hz: u32,
        solve: impl FnMut(FixedStep, &mut SimulationPoses) + Send + 'static,
    ) -> std::io::Result<Self> {
        if !(1..=1_000_000_000).contains(&publish_hz) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "发布频率超出纳秒时钟范围"));
        }
        let sim = Simulation3D::new(source, config, solve);
        let clock = sim.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let worker = thread::Builder::new().name("aureole-3d-simulation".into()).spawn(move || {
            let start = Instant::now();
            let hz = u128::from(publish_hz);
            while !stopping.load(Ordering::Acquire) {
                let now = start.elapsed();
                let frame = clock.advance_to(now);
                if !frame.playing {
                    thread::park();
                    continue;
                }
                // 对齐绝对时间格，计算耗时超过一帧时跳过过期的发布点。
                let elapsed = start.elapsed().as_nanos();
                let next = (elapsed * hz / 1_000_000_000 + 1) * 1_000_000_000;
                thread::park_timeout(Duration::from_nanos((next.div_ceil(hz) - elapsed) as u64));
            }
        })?;
        Ok(Self { sim, stop, worker: Some(worker) })
    }

    /// 当前显示场景，供自定义渲染器和空间查询读取。
    pub fn scene(&self) -> &Scene3D {
        self.sim.scene()
    }

    /// 只观察已发布的结果，不在绘制线程推进。
    pub fn viewport(&self, camera: OrbitCamera) -> Viewport3D {
        viewport_3d(self.scene().clone(), camera)
    }

    /// 等当前步结束后暂停。
    pub fn pause(&self) {
        self.sim.pause();
        self.wake();
    }

    /// 恢复并重新校时。
    pub fn play(&self) {
        self.sim.play();
        self.wake();
    }

    /// 暂停并在调用线程同步执行一步。
    pub fn step(&self) -> SimulationFrame {
        let frame = self.sim.step();
        self.wake();
        frame
    }

    /// 读取求解器当前状态。若正在求解，会等待本次发布完成。
    pub fn status(&self) -> SimulationFrame {
        self.sim.status()
    }

    /// 停止并检查后台线程是否异常退出。
    pub fn join(mut self) -> thread::Result<()> {
        self.shutdown()
    }

    fn wake(&self) {
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
    }

    fn shutdown(&mut self) -> thread::Result<()> {
        self.stop.store(true, Ordering::Release);
        self.wake();
        match self.worker.take() {
            Some(worker) => worker.join(),
            None => Ok(()),
        }
    }
}

impl Drop for SimulationThread {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
