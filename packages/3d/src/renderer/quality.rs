//! 每视口独立的光栅质量预算。场景、离线采样数、模拟时钟和输出色彩空间不参与调整。

use aureole::gpu::wgpu::DeviceType;

use super::Antialiasing;

/// 可选效果的上限。不会打开场景未请求的效果。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QualityTier {
    /// 单采样或显式的 TAA，关闭屏幕空间后处理和混合光追。
    Economy,
    /// 保留抗锯齿、泛光和环境遮蔽，关闭屏幕空间反射、景深和混合光追。
    Balanced,
    /// 完整保留用户配置，适合建模、截图和固定画质测量。
    #[default]
    High,
}

/// 默认固定高档。自动模式按适配器和分辨率起步，有 GPU 时间戳时才继续调整。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityPolicy {
    /// 固定档位，结果不依赖设备负载。
    Fixed(QualityTier),
    /// 为已计时的 GPU 通道设置目标帧率，零按 1 处理。
    Auto {
        /// 每秒目标帧数。
        target_fps: u16,
    },
}

impl Default for QualityPolicy {
    fn default() -> Self {
        Self::Fixed(QualityTier::High)
    }
}

#[derive(Default)]
pub(super) struct QualityState {
    pub(super) policy: QualityPolicy,
    initial: Option<QualityTier>,
    device: Option<DeviceType>,
    pub(super) tier: QualityTier,
    pressure: i16,
    settling: u8,
}

impl QualityState {
    pub(super) fn new(policy: QualityPolicy) -> Self {
        let tier = match policy {
            QualityPolicy::Fixed(tier) => tier,
            QualityPolicy::Auto { .. } => QualityTier::High,
        };
        Self { policy, tier, ..Self::default() }
    }

    pub(super) fn adaptive(&self) -> bool {
        matches!(self.policy, QualityPolicy::Auto { .. })
    }

    pub(super) fn update(&mut self, device: impl FnOnce() -> DeviceType, reset: bool, size: [u32; 2], gpu_ms: Option<f32>) {
        let QualityPolicy::Auto { target_fps } = self.policy else { return };
        if reset {
            self.device = None;
            self.initial = None;
        }
        let kind = *self.device.get_or_insert_with(device);
        let pixels = u64::from(size[0]) * u64::from(size[1]);
        let start = match kind {
            DeviceType::Cpu | DeviceType::VirtualGpu => QualityTier::Economy,
            DeviceType::DiscreteGpu if pixels <= 3840 * 2160 => QualityTier::High,
            _ if pixels > 3840 * 2160 => QualityTier::Economy,
            _ => QualityTier::Balanced,
        };
        if self.initial != Some(start) {
            self.initial = Some(start);
            self.select(start);
            return;
        }
        let Some(ms) = gpu_ms.filter(|v| v.is_finite() && *v > 0.0) else { return };
        if self.settling > 0 {
            self.settling -= 1;
            return;
        }
        let load = ms * f32::from(target_fps.max(1)) / 1000.0;
        // 连续超预算才降档，升档需更长时间且保留余量。孤立的编译尖峰不触发切换。
        self.pressure = if load > 1.08 {
            self.pressure.max(0) + 1
        } else if load < 0.60 {
            self.pressure.min(0) - 1
        } else {
            0
        };
        if self.pressure >= 8 {
            self.select(match self.tier {
                QualityTier::High => QualityTier::Balanced,
                _ => QualityTier::Economy,
            });
        } else if self.pressure <= -90 {
            self.select(match self.tier {
                QualityTier::Economy => QualityTier::Balanced,
                _ => QualityTier::High,
            });
        }
    }

    fn select(&mut self, tier: QualityTier) {
        self.tier = tier;
        self.pressure = 0;
        self.settling = 12;
    }
}

impl QualityTier {
    pub(super) fn antialiasing(self, requested: Antialiasing) -> Antialiasing {
        match (self, requested) {
            (Self::Economy, Antialiasing::Msaa(_)) => Antialiasing::None,
            _ => requested,
        }
    }
}
