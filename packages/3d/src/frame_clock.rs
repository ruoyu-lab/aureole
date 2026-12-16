//! 以宿主的绝对时间给共享控制器去重。多个视口有各自的渲染间隔，不能逐个累加。
use crate::ViewportWake;
use std::time::Duration;

/// 传给每帧推进器的时间。宿主视口共享同一时间轴；离屏由调用者显式推进。
#[derive(Clone, Copy, Debug)]
pub struct FrameTime {
    /// 从宿主或离屏序列起点算起的精确时间。
    pub elapsed: Duration,
    /// 当前渲染器的时间增量，单位为秒。
    pub delta_seconds: f32,
    /// 是否由挂载的视口驱动。
    pub live: bool,
}

/// 同一控制器可挂到多个视口。把时钟放在该控制器的共享状态中，连同状态一起加锁。
#[derive(Default, Clone, Debug)]
pub struct FrameClock {
    last: Option<(u64, Duration)>,
    restarting: bool,
}

impl FrameClock {
    /// 对同一挂载期内的重复或过期时间返回 `None`。首次挂载只校时，显式离屏步长不合并。
    pub fn step(&mut self, frame: FrameTime, source: &ViewportWake) -> Option<f32> {
        if !frame.live {
            return Some(frame.delta_seconds);
        }
        let epoch = source.epoch();
        let dt = match self.last {
            Some((id, last)) if id == epoch => {
                if frame.elapsed <= last {
                    return None;
                }
                let gap = (frame.elapsed - last).as_secs_f32();
                if self.restarting && gap > 0.1 { 0. } else { gap.min(0.1) }
            }
            _ => 0.,
        };
        self.last = Some((epoch, frame.elapsed));
        self.restarting = false;
        Some(dt)
    }

    /// 重新开始运动时忽略长时间休眠产生的积压，仍保留本帧去重标记。
    pub fn restart(&mut self) {
        self.restarting = true;
    }
}

/// 一个共享源在同一帧仅推进一次，各独立场景各自接收一次结果。
#[cfg(any(feature = "animation", feature = "particles"))]
#[derive(Default)]
pub(crate) struct Publication {
    clock: FrameClock,
    destinations: Vec<usize>,
}

#[cfg(any(feature = "animation", feature = "particles"))]
impl Publication {
    pub fn restart(&mut self) {
        self.clock.restart();
        self.destinations.clear();
    }

    pub fn step(&mut self, frame: FrameTime, source: &ViewportWake, scene: &crate::Scene3D) -> Option<f32> {
        if !frame.live {
            return Some(frame.delta_seconds);
        }
        let tick = self.clock.step(frame, source);
        if tick.is_some() {
            self.destinations.clear();
        }
        let key = scene.key();
        if self.destinations.contains(&key) {
            return None;
        }
        self.destinations.push(key);
        Some(tick.unwrap_or(0.))
    }
}
