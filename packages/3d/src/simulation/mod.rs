//! 在独立场景上运行固定步仿真。多个视口可共用一个时钟，也可由应用自行推进。
//! 求解器只依赖步号、输入与自己的状态，显示插值不会回写到下一步的物理解。

mod clock;
mod poses;
mod jobs;
mod worker;

pub use jobs::{ParallelSolver, PoseBatch, SimulationSystem};
pub use worker::{SimulationInput, SimulationThread};

use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use clock::{FixedStep, SimulationOptions, SimulationFrame};
pub use poses::SimulationPoses;
use clock::Clock;
use crate::{OrbitCamera, Renderer3D, Scene3D, ViewOptions3D, Viewport3D, viewport_3d};

type Solver = Box<dyn FnMut(FixedStep, &mut SimulationPoses) + Send>;

struct Runner {
    clock: Clock,
    solve: Solver,
    poses: SimulationPoses,
}

impl Runner {
    fn run(&mut self, scene: &Scene3D, mut frame: SimulationFrame) -> SimulationFrame {
        if frame.steps > 0 {
            let origin = self.poses.rebase(scene);
            for _ in 0..frame.steps {
                self.poses.begin_step();
                let step = self.clock.next(origin);
                (self.solve)(step, &mut self.poses);
                frame.tick = step.tick;
            }
        }
        frame.missing_targets = self.poses.publish(scene, frame.alpha);
        frame
    }
}

/// 一条共享时间线和一个独立的播放场景。克隆只复制句柄。
///
/// 同一宿主时钟上的视口用 [`Self::viewport`]。独立窗口、网络时钟或离线导出可在外部
/// 统一调用 [`Self::advance_to`] 或 [`Self::step`]，然后只绘制 [`Self::scene`]。
#[derive(Clone)]
pub struct Simulation3D {
    scene: Scene3D,
    runner: Arc<Mutex<Runner>>,
}

impl Simulation3D {
    /// 从当前场景建立播放副本，保留资源编号与共享几何，不带编辑选区、撤销栈和自定义渲染通道。
    ///
    /// 回调串行执行，不持有场景锁。请勿在回调内重入同一时间线的推进或播放控制方法。
    /// 使用自动视口时回调运行在渲染线程，耗时的求解宜交给外部线程。
    pub fn new(
        source: &Scene3D,
        config: SimulationOptions,
        solve: impl FnMut(FixedStep, &mut SimulationPoses) + Send + 'static,
    ) -> Self {
        let runner = Runner { clock: Clock::new(config), solve: Box::new(solve), poses: SimulationPoses::default() };
        Self { scene: source.playback_copy(), runner: Arc::new(Mutex::new(runner)) }
    }

    /// 最近一次发布的显示场景，可用于绘制、拾取和附着标注。
    pub fn scene(&self) -> &Scene3D {
        &self.scene
    }

    /// 共用时间线与场景数据，独立配置可见层、剖切等视图选项。
    pub fn view(&self, options: ViewOptions3D) -> Self {
        Self { scene: self.scene.view(options), runner: self.runner.clone() }
    }

    /// 自动随宿主时钟推进，暂停时允许视口休眠。
    pub fn viewport(&self, camera: OrbitCamera) -> Viewport3D {
        let mut view = viewport_3d(self.scene.clone(), camera);
        view.simulation = Some(self.clone());
        view
    }

    /// 为自定义表面或离屏渲染创建自动推进的渲染器。
    pub fn renderer(&self, camera: OrbitCamera) -> Renderer3D {
        let mut renderer = Renderer3D::new(self.scene.clone(), camera);
        renderer.simulation = Some(self.clone());
        renderer
    }

    /// 按绝对时间推进。第一次调用只校时，重复或较早时间戳不重复求解或发布。
    pub fn advance_to(&self, time: Duration) -> SimulationFrame {
        let mut runner = crate::lock(&self.runner);
        match runner.clock.advance(time) {
            Some(frame) => runner.run(&self.scene, frame),
            None => runner.clock.frame(),
        }
    }

    /// 查看当前步号与播放状态，不推进。
    pub fn status(&self) -> SimulationFrame {
        crate::lock(&self.runner).clock.frame()
    }

    /// 停在最新完整解，清空剩余时间。
    pub fn pause(&self) {
        self.set_playing(false);
    }

    /// 继续运行，下一帧重新校时，忽略暂停期间的时间。
    pub fn play(&self) {
        self.set_playing(true);
    }

    fn set_playing(&self, playing: bool) {
        let mut runner = crate::lock(&self.runner);
        if runner.clock.frame().playing != playing {
            runner.clock.set_playing(playing);
            if !playing {
                runner.poses.publish(&self.scene, 1.0);
            }
            drop(runner);
            self.scene.wake_views();
        }
    }

    /// 暂停并精确前进一个固定步，立即显示完整解。适合调试、逐帧检查和离线重放。
    pub fn step(&self) -> SimulationFrame {
        let mut runner = crate::lock(&self.runner);
        runner.clock.set_playing(false);
        let frame = SimulationFrame { steps: 1, ..runner.clock.frame() };
        runner.run(&self.scene, frame)
    }
}
