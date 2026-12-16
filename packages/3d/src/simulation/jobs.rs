//! 并行任务只写本地命令。所有任务成功后按注册顺序合并，不依赖线程完成顺序。

use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};

use super::{FixedStep, SimulationPoses};
use crate::{InstancesId, NodeId, Transform3D};

enum Write {
    Node(NodeId, Transform3D, bool),
    Instance(InstancesId, usize, Transform3D, bool),
}

/// 一个分区的求解输出，跨步复用存储。分区可以持有自己的实体世界或物理引擎。
#[derive(Default)]
pub struct PoseBatch {
    writes: Vec<Write>,
}

impl PoseBatch {
    /// 提交节点的局部姿态。
    pub fn set_node(&mut self, id: NodeId, pose: Transform3D) {
        self.writes.push(Write::Node(id, pose, false));
    }

    /// 直接定位，跳过本次插值。
    pub fn snap_node(&mut self, id: NodeId, pose: Transform3D) {
        self.writes.push(Write::Node(id, pose, true));
    }

    /// 提交一个实例的姿态。
    pub fn set_instance(&mut self, id: InstancesId, index: usize, pose: Transform3D) {
        self.writes.push(Write::Instance(id, index, pose, false));
    }

    /// 直接定位一个实例。
    pub fn snap_instance(&mut self, id: InstancesId, index: usize, pose: Transform3D) {
        self.writes.push(Write::Instance(id, index, pose, true));
    }

    /// 一次导入连续实例区间。下标溢出时整段不写。
    pub fn set_range(&mut self, id: InstancesId, start: usize, values: &[Transform3D]) -> bool {
        let Some(end) = start.checked_add(values.len()) else { return false };
        self.writes.extend((start..end).zip(values).map(|(i, &t)| Write::Instance(id, i, t, false)));
        true
    }

    /// 将本批输出转移给当前步。也适合从外部任务系统接收结果。
    pub fn drain_into(&mut self, poses: &mut SimulationPoses) {
        for write in self.writes.drain(..) {
            match write {
                Write::Node(id, t, false) => poses.set_node(id, t),
                Write::Node(id, t, true) => poses.snap_node(id, t),
                Write::Instance(id, i, t, false) => poses.set_instance(id, i, t),
                Write::Instance(id, i, t, true) => poses.snap_instance(id, i, t),
            }
        }
    }
}

/// 可替换的外部系统。每步从自己的数据读取输入，只输出变化的姿态。
pub trait SimulationSystem: Send + 'static {
    /// 执行一步，不要等待同组其他分区结束。
    fn solve(&mut self, step: FixedStep, out: &mut PoseBatch);
}

impl<F: FnMut(FixedStep, &mut PoseBatch) + Send + 'static> SimulationSystem for F {
    fn solve(&mut self, step: FixedStep, out: &mut PoseBatch) {
        self(step, out);
    }
}

type Task = Box<dyn SimulationSystem>;

struct Worker {
    start: Option<SyncSender<(FixedStep, PoseBatch)>>,
    done: Receiver<PoseBatch>,
    thread: Option<JoinHandle<()>>,
    output: PoseBatch,
}

impl Worker {
    fn spawn(mut tasks: Vec<Task>) -> std::io::Result<Self> {
        let (start, input) = mpsc::sync_channel::<(FixedStep, PoseBatch)>(1);
        let (output, done) = mpsc::sync_channel(1);
        let thread = thread::Builder::new().name("aureole-3d-solver".into()).spawn(move || {
            while let Ok((step, mut poses)) = input.recv() {
                for system in &mut tasks {
                    system.solve(step, &mut poses);
                }
                if output.send(poses).is_err() {
                    return;
                }
            }
        })?;
        Ok(Self { start: Some(start), done, thread: Some(thread), output: PoseBatch::default() })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.start.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// 固定数量的常驻求解线程。适用于彼此独立的物理岛或实体分区。
/// 每次调用在全部分区完成后才返回，重计算可交给 [`super::SimulationThread`]。
pub struct ParallelSolver {
    workers: Vec<Worker>,
    local: Vec<Task>,
    output: PoseBatch,
}

impl ParallelSolver {
    /// 按输入顺序分配连续分区。上限为 1 或只有一个分区时原地执行。
    pub fn new(systems: Vec<Box<dyn SimulationSystem>>, max_workers: usize) -> std::io::Result<Self> {
        let n = systems.len().min(max_workers.max(1));
        let mut workers = Vec::with_capacity(n);
        let mut local = systems;
        if n > 1 {
            let mut iter = std::mem::take(&mut local).into_iter();
            for left in (1..=n).rev() {
                let count = iter.len().div_ceil(left);
                workers.push(Worker::spawn(iter.by_ref().take(count).collect())?);
            }
        }
        Ok(Self { workers, local, output: PoseBatch::default() })
    }

    /// 执行独立分区。重复目标按注册顺序写入，后写优先。任务崩溃时不发布半步结果。
    pub fn solve(&mut self, step: FixedStep, poses: &mut SimulationPoses) {
        for worker in &mut self.workers {
            let task = (step, std::mem::take(&mut worker.output));
            worker.start.as_ref().unwrap().send(task).expect("求解线程已退出");
        }
        for system in &mut self.local {
            system.solve(step, &mut self.output);
        }
        for worker in &mut self.workers {
            worker.output = worker.done.recv().expect("求解线程异常退出");
        }
        self.output.drain_into(poses);
        for worker in &mut self.workers {
            worker.output.drain_into(poses);
        }
    }
}
