//! 引擎级 GPU 实例化三维粒子系统（[`ParticleSystem3D`] / [`ParticleOptions`] / [`EmitterShape`]）：
//! - 零外部第三方依赖、纯 Rust 确定性高速粒子模拟（单发射器数千至上万粒子仅需 1 次 Instanced Draw Call）；
//! - 原生支持重力、风场、旋涡湍流、空气阻力、生命周期尺寸曲线、随机自旋与线性 HDR 渐变色（与 5 级物理 HDR Bloom 自动联动）；
//! - 内置樱花花瓣、夏夜流萤、秋日红枫、冬日飞雪、瀑布水雾五套生态预设，可直接绑定到 [`crate::Viewport3D::particles`] 按 120Hz 自动推进。

use std::collections::BTreeMap;
use std::f32::consts::TAU;
use std::sync::{Arc, Mutex};

use crate::camera::OrbitCamera;
use crate::extend::FrameDriver;
use crate::math::{Quat, Transform3D, Vec3};
use crate::renderer::Renderer3D;
use crate::scene::{InstanceData, NodeId, Scene3D};
use crate::view::Viewport3D;

/// 粒子发射器唯一编号
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EmitterId(pub u32);

/// 粒子生成空间形状
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EmitterShape {
    /// 单点发射
    Point,
    /// 轴对齐立方体区域内均匀分布（适合落花、飞雪、林间流萤）
    Box {
        /// 三轴半尺寸
        half_extents: Vec3,
    },
    /// 球体体积内均匀分布
    Sphere {
        /// 球半径
        radius: f32,
    },
    /// 水平圆环带（适合绕岛飘舞的流萤或魔法微粒）
    Ring {
        /// 主半径
        radius: f32,
        /// 环带厚度
        thickness: f32,
    },
    /// 圆锥喷射区域（适合瀑布水雾、烟囱炊烟）
    Cone {
        /// 底部半径
        radius: f32,
        /// 半顶角（弧度）
        angle: f32,
    },
}

/// 单个三维粒子发射器的完整物理与视觉参数
#[derive(Clone, Debug)]
pub struct ParticleOptions {
    /// 最大存活粒子容量
    pub max_particles: usize,
    /// 每秒发射粒子速率（`0.0` 时仅维持现有粒子或由爆发发射驱动）
    pub emit_rate: f32,
    /// 粒子生命周期区间 `[min_sec, max_sec]`
    pub lifetime: [f32; 2],
    /// 发射中心世界坐标
    pub origin: Vec3,
    /// 发射区域形状
    pub shape: EmitterShape,
    /// 基础初速度（世界空间，米/秒）
    pub initial_velocity: Vec3,
    /// 三轴随机速度扰动半幅
    pub velocity_spread: Vec3,
    /// 重力加速度
    pub gravity: Vec3,
    /// 恒定环境风场加速度
    pub wind: Vec3,
    /// 空间正弦湍流扰动强度（让花瓣/雪花/萤火虫呈灵动曲线飘动）
    pub turbulence: f32,
    /// 围绕发射中心 Y 轴的温和旋涡角加速度
    pub swirl: f32,
    /// 空气线性阻力系数（`0.0..6.0`）
    pub drag: f32,
    /// 诞生时基础尺寸
    pub size_start: f32,
    /// 消逝时基础尺寸
    pub size_end: f32,
    /// 尺寸随机倍率变化幅度（`0.0..0.8`）
    pub size_variance: f32,
    /// 非均匀局部比例（例如扁平花瓣 `[1.3, 0.22, 0.85]`、叶片 `[1.25, 0.16, 1.0]`、方块雪粒 `[1.0, 1.0, 1.0]`）
    pub non_uniform_scale: Vec3,
    /// 随机三轴翻滚角速度幅度（弧度/秒）
    pub spin_speed: f32,
    /// 诞生线性 RGBA 颜色（RGB 可超过 `1.0` 触发 HDR Bloom 辉光）
    pub color_start: [f32; 4],
    /// 消逝线性 RGBA 颜色
    pub color_end: [f32; 4],
    /// 颜色明度/色相微调随机幅度（`0.0..0.4`）
    pub color_variance: f32,
    /// 最低世界高度阈值（低于该高度立即回收，防止粒子无限坠落）
    pub min_y: f32,
    /// 初始化/重建时的预热模拟秒数（让首帧天空即刻充盈而无需从零慢等）
    pub prewarm_seconds: f32,
    /// 是否启用该发射器
    pub enabled: bool,
}

impl Default for ParticleOptions {
    fn default() -> Self {
        Self {
            max_particles: 600,
            emit_rate: 120.0,
            lifetime: [3.0, 6.0],
            origin: Vec3::new(0.0, 6.0, 0.0),
            shape: EmitterShape::Box { half_extents: Vec3::new(6.0, 1.5, 6.0) },
            initial_velocity: Vec3::new(0.2, -0.6, 0.1),
            velocity_spread: Vec3::new(0.35, 0.25, 0.35),
            gravity: Vec3::new(0.0, -0.35, 0.0),
            wind: Vec3::new(0.25, 0.0, 0.1),
            turbulence: 0.75,
            swirl: 0.0,
            drag: 0.45,
            size_start: 0.14,
            size_end: 0.08,
            size_variance: 0.35,
            non_uniform_scale: Vec3::ONE,
            spin_speed: 2.2,
            color_start: [1.0, 1.0, 1.0, 1.0],
            color_end: [1.0, 1.0, 1.0, 0.0],
            color_variance: 0.1,
            min_y: -12.0,
            prewarm_seconds: 3.5,
            enabled: true,
        }
    }
}

impl ParticleOptions {
    /// 春日樱花飞瓣预设：轻盈精致的粉白扁平花瓣随风螺旋飘落
    pub fn sakura_petals(origin: Vec3, half_extents: Vec3, max_particles: usize) -> Self {
        let cap = max_particles.max(32);
        Self {
            max_particles: cap,
            emit_rate: (cap as f32) / 5.5,
            lifetime: [4.5, 7.8],
            origin,
            shape: EmitterShape::Box { half_extents },
            initial_velocity: Vec3::new(0.55, -0.42, 0.24),
            velocity_spread: Vec3::new(0.42, 0.20, 0.42),
            gravity: Vec3::new(0.0, -0.15, 0.0),
            wind: Vec3::new(0.36, 0.0, 0.14),
            turbulence: 1.15,
            swirl: 0.14,
            drag: 0.72,
            size_start: 0.072,
            size_end: 0.052,
            size_variance: 0.35,
            non_uniform_scale: Vec3::new(1.38, 0.18, 0.88),
            spin_speed: 3.1,
            color_start: [1.02, 0.42, 0.62, 1.0],
            color_end: [1.04, 0.72, 0.84, 0.94],
            color_variance: 0.18,
            min_y: -9.5,
            prewarm_seconds: 5.5,
            enabled: true,
        }
    }

    /// 夏夜暖金流萤预设：精致小巧的高动态范围暖金萤火微粒在林间池畔缓缓盘旋起伏（自动触发 HDR Bloom）
    pub fn fireflies(origin: Vec3, radius: f32, max_particles: usize) -> Self {
        let cap = max_particles.max(32);
        Self {
            max_particles: cap,
            emit_rate: (cap as f32) / 5.0,
            lifetime: [3.8, 6.8],
            origin,
            shape: EmitterShape::Ring { radius, thickness: radius * 0.75 },
            initial_velocity: Vec3::new(0.0, 0.22, 0.0),
            velocity_spread: Vec3::new(0.52, 0.32, 0.52),
            gravity: Vec3::new(0.0, 0.03, 0.0),
            wind: Vec3::ZERO,
            turbulence: 1.35,
            swirl: 0.32,
            drag: 0.85,
            size_start: 0.042,
            size_end: 0.058,
            size_variance: 0.38,
            non_uniform_scale: Vec3::ONE,
            spin_speed: 0.8,
            color_start: [3.4, 2.55, 0.38, 1.0],
            color_end: [1.6, 3.1, 0.52, 1.0],
            color_variance: 0.22,
            min_y: -6.0,
            prewarm_seconds: 5.0,
            enabled: true,
        }
    }

    /// 秋日红枫银杏落叶预设：朱红与琥珀金双色细叶在晚风中翻滚盘旋
    pub fn autumn_leaves(origin: Vec3, half_extents: Vec3, max_particles: usize) -> Self {
        let cap = max_particles.max(32);
        Self {
            max_particles: cap,
            emit_rate: (cap as f32) / 5.0,
            lifetime: [4.2, 7.0],
            origin,
            shape: EmitterShape::Box { half_extents },
            initial_velocity: Vec3::new(0.82, -0.52, -0.32),
            velocity_spread: Vec3::new(0.52, 0.24, 0.52),
            gravity: Vec3::new(0.0, -0.25, 0.0),
            wind: Vec3::new(0.58, 0.0, -0.20),
            turbulence: 1.35,
            swirl: 0.18,
            drag: 0.65,
            size_start: 0.084,
            size_end: 0.062,
            size_variance: 0.35,
            non_uniform_scale: Vec3::new(1.32, 0.16, 1.02),
            spin_speed: 3.6,
            color_start: [0.96, 0.16, 0.05, 1.0],
            color_end: [1.04, 0.52, 0.06, 0.96],
            color_variance: 0.26,
            min_y: -9.5,
            prewarm_seconds: 5.0,
            enabled: true,
        }
    }

    /// 冬日飞雪预设：细腻晶莹的微蓝白方块雪粒铺满天穹轻柔纷飞
    pub fn snowflakes(origin: Vec3, half_extents: Vec3, max_particles: usize) -> Self {
        let cap = max_particles.max(32);
        Self {
            max_particles: cap,
            emit_rate: (cap as f32) / 5.5,
            lifetime: [4.5, 7.5],
            origin,
            shape: EmitterShape::Box { half_extents },
            initial_velocity: Vec3::new(0.28, -0.74, 0.14),
            velocity_spread: Vec3::new(0.32, 0.22, 0.32),
            gravity: Vec3::new(0.0, -0.20, 0.0),
            wind: Vec3::new(0.24, 0.0, 0.12),
            turbulence: 0.92,
            swirl: 0.06,
            drag: 0.55,
            size_start: 0.054,
            size_end: 0.036,
            size_variance: 0.42,
            non_uniform_scale: Vec3::ONE,
            spin_speed: 1.8,
            color_start: [1.12, 1.24, 1.40, 1.0],
            color_end: [0.92, 1.04, 1.22, 0.92],
            color_variance: 0.12,
            min_y: -10.0,
            prewarm_seconds: 5.5,
            enabled: true,
        }
    }

    /// 瀑布飞溅水雾预设：从瀑布坠落点与崖边不断升腾飘散的细腻水珠与白雾
    pub fn waterfall_mist(origin: Vec3, max_particles: usize) -> Self {
        let cap = max_particles.max(32);
        Self {
            max_particles: cap,
            emit_rate: (cap as f32) / 2.2,
            lifetime: [1.4, 2.7],
            origin,
            shape: EmitterShape::Cone { radius: 0.42, angle: 0.45 },
            initial_velocity: Vec3::new(0.08, -1.75, 0.35),
            velocity_spread: Vec3::new(0.42, 0.72, 0.42),
            gravity: Vec3::new(0.0, -2.3, 0.0),
            wind: Vec3::new(0.14, 0.22, 0.24),
            turbulence: 0.72,
            swirl: 0.0,
            drag: 0.80,
            size_start: 0.095,
            size_end: 0.032,
            size_variance: 0.38,
            non_uniform_scale: Vec3::ONE,
            spin_speed: 2.0,
            color_start: [0.82, 1.12, 1.30, 0.92],
            color_end: [1.10, 1.22, 1.35, 0.65],
            color_variance: 0.1,
            min_y: -10.5,
            prewarm_seconds: 2.2,
            enabled: true,
        }
    }
}

#[derive(Clone, Copy)]
struct Particle {
    pos: Vec3,
    vel: Vec3,
    rot: Vec3,
    rot_vel: Vec3,
    age: f32,
    max_age: f32,
    size_mul: f32,
    color_tint: f32,
    phase: f32,
}

struct EmitterRuntime {
    node: NodeId,
    config: ParticleOptions,
    particles: Vec<Particle>,
    emit_accum: f32,
    rng: u64,
    sim_time: f32,
    scratch: Vec<InstanceData>,
}

impl EmitterRuntime {
    fn next_u32(&mut self) -> u32 {
        // 零依赖 xorshift64*
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        ((x.wrapping_mul(0x2545_f491_4f6c_dd1d)) >> 32) as u32
    }

    fn rand01(&mut self) -> f32 {
        (self.next_u32() as f32) * (1.0 / 4_294_967_296.0)
    }

    fn rand_signed(&mut self) -> f32 {
        self.rand01() * 2.0 - 1.0
    }

    fn spawn_one(&mut self) {
        if self.particles.len() >= self.config.max_particles {
            return;
        }
        let offset = match self.config.shape {
            EmitterShape::Point => Vec3::ZERO,
            EmitterShape::Box { half_extents } => Vec3::new(
                self.rand_signed() * half_extents.x,
                self.rand_signed() * half_extents.y,
                self.rand_signed() * half_extents.z,
            ),
            EmitterShape::Sphere { radius } => {
                let theta = self.rand01() * TAU;
                let z = self.rand_signed();
                let r = (1.0 - z * z).max(0.0).sqrt() * radius * self.rand01().cbrt();
                Vec3::new(r * theta.cos(), z * radius, r * theta.sin())
            }
            EmitterShape::Ring { radius, thickness } => {
                let theta = self.rand01() * TAU;
                let r = radius + self.rand_signed() * thickness * 0.5;
                let y = self.rand_signed() * thickness * 0.35;
                Vec3::new(r * theta.cos(), y, r * theta.sin())
            }
            EmitterShape::Cone { radius, angle } => {
                let theta = self.rand01() * TAU;
                let r = radius * self.rand01().sqrt();
                let spread = angle.tan() * 0.35;
                Vec3::new(r * theta.cos(), self.rand_signed() * spread, r * theta.sin())
            }
        };
        let vel = self.config.initial_velocity
            + Vec3::new(
                self.rand_signed() * self.config.velocity_spread.x,
                self.rand_signed() * self.config.velocity_spread.y,
                self.rand_signed() * self.config.velocity_spread.z,
            );
        let lo = self.config.lifetime[0].max(0.1);
        let hi = self.config.lifetime[1].max(lo);
        let max_age = lo + (hi - lo) * self.rand01();
        let spin = self.config.spin_speed;
        let rot = Vec3::new(self.rand01() * TAU, self.rand01() * TAU, self.rand01() * TAU);
        let rot_vel = Vec3::new(self.rand_signed() * spin, self.rand_signed() * spin, self.rand_signed() * spin);
        let size_mul = (1.0 + self.rand_signed() * self.config.size_variance).max(0.2);
        let color_tint = 1.0 + self.rand_signed() * self.config.color_variance;
        let phase = self.rand01() * TAU;

        self.particles.push(Particle {
            pos: self.config.origin + offset,
            vel,
            rot,
            rot_vel,
            age: 0.0,
            max_age,
            size_mul,
            color_tint,
            phase,
        });
    }

    fn prewarm(&mut self) {
        let secs = self.config.prewarm_seconds.clamp(0.0, 12.0);
        if secs <= 0.0 || !self.config.enabled {
            return;
        }
        let step = 1.0 / 30.0;
        let steps = (secs / step).round() as usize;
        for _ in 0..steps {
            self.step(step);
        }
    }

    fn step(&mut self, dt: f32) {
        self.sim_time += dt;
        let cfg = &self.config;
        if cfg.enabled && cfg.emit_rate > 0.0 && cfg.max_particles > 0 {
            self.emit_accum += cfg.emit_rate * dt;
            let count = (self.emit_accum.floor() as usize).min(cfg.max_particles.saturating_sub(self.particles.len()));
            self.emit_accum -= count as f32;
            if self.particles.len() >= cfg.max_particles {
                self.emit_accum = self.emit_accum.min(1.0);
            }
            for _ in 0..count {
                self.spawn_one();
            }
        } else if !cfg.enabled {
            self.particles.clear();
            return;
        }

        let drag_factor = (-self.config.drag.max(0.0) * dt).exp();
        let origin = self.config.origin;
        let gravity = self.config.gravity;
        let wind = self.config.wind;
        let turb = self.config.turbulence;
        let swirl = self.config.swirl;
        let min_y = self.config.min_y;
        let t_now = self.sim_time;

        let mut i = 0;
        while i < self.particles.len() {
            let p = &mut self.particles[i];
            p.age += dt;
            if p.age >= p.max_age || p.pos.y < min_y {
                self.particles.swap_remove(i);
                continue;
            }
            let mut acc = gravity + wind;
            if turb > 1e-4 {
                let f = t_now * 1.45 + p.phase;
                acc.x += (f + p.pos.y * 0.45).sin() * turb;
                acc.y += (f * 1.3 + p.pos.x * 0.35).cos() * turb * 0.55;
                acc.z += (f * 0.9 + p.pos.z * 0.45).cos() * turb;
            }
            if swirl.abs() > 1e-4 {
                let rel = p.pos - origin;
                let tang = Vec3::new(-rel.z, 0.0, rel.x).normalize_or_zero();
                acc += tang * swirl * 2.4;
            }
            p.vel = (p.vel + acc * dt) * drag_factor;
            p.pos += p.vel * dt;
            p.rot += p.rot_vel * dt;
            i += 1;
        }
    }

    fn build_instances(&mut self) -> Vec<InstanceData> {
        self.scratch.clear();
        self.scratch.reserve(self.particles.len());
        let cfg = &self.config;
        for p in &self.particles {
            let u = (p.age / p.max_age).clamp(0.0, 1.0);
            // 头尾柔和淡入淡出缩放，杜绝粒子突然闪现或硬切消失
            let fade_in = (u / 0.12).min(1.0);
            let fade_out = ((1.0 - u) / 0.18).min(1.0);
            let env = fade_in * fade_out;
            let base_size = (cfg.size_start + (cfg.size_end - cfg.size_start) * u) * p.size_mul * env;
            if base_size <= 1e-4 {
                continue;
            }
            let scale = cfg.non_uniform_scale * base_size;
            let rot = Quat::from_euler_yxz(p.rot.y, p.rot.x, p.rot.z);
            let c0 = cfg.color_start;
            let c1 = cfg.color_end;
            let tint = p.color_tint;
            let color = [
                ((c0[0] + (c1[0] - c0[0]) * u) * tint).max(0.0),
                ((c0[1] + (c1[1] - c0[1]) * u) * tint).max(0.0),
                ((c0[2] + (c1[2] - c0[2]) * u) * tint).max(0.0),
                (c0[3] + (c1[3] - c0[3]) * u).clamp(0.0, 1.0),
            ];
            self.scratch.push(InstanceData {
                transform: Transform3D { translation: p.pos, rotation: rot, scale },
                color,
                tile: 0,
            });
        }
        self.scratch.clone()
    }
}

struct ParticleSystemInner {
    publication: crate::frame_clock::Publication,
    next_id: u32,
    playing: bool,
    emitters: BTreeMap<EmitterId, EmitterRuntime>,
}

/// 跨线程多发射器三维粒子系统（`Clone + Send + Sync`）：
/// 将模拟结果直接写入 [`Scene3D`] 的 GPU 实例化节点，支持同时驱动数千至上万粒子的流畅 120Hz 实时渲染。
#[derive(Clone)]
pub struct ParticleSystem3D {
    inner: Arc<Mutex<ParticleSystemInner>>,
    wake: crate::ViewportWake,
}

impl Default for ParticleSystem3D {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for ParticleSystem3D {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = crate::lock(&self.inner);
        f.debug_struct("ParticleSystem3D")
            .field("playing", &g.playing)
            .field("emitters", &g.emitters.len())
            .field("active_particles", &g.emitters.values().map(|e| e.particles.len()).sum::<usize>())
            .finish()
    }
}

impl ParticleSystem3D {
    /// 创建一个新的粒子系统（默认处于播放状态）
    pub fn new() -> Self {
        Self {
            wake: Default::default(),
            inner: Arc::new(Mutex::new(ParticleSystemInner {
                publication: Default::default(),
                next_id: 1,
                playing: true,
                emitters: BTreeMap::new(),
            })),
        }
    }

    /// 添加一个绑定到场景实例化节点 `node` 的粒子发射器，并立即按 `config.prewarm_seconds` 预热填充初始粒子
    pub fn add_emitter(&self, node: NodeId, config: ParticleOptions, scene: &Scene3D) -> EmitterId {
        let (id, initial_instances) = {
            let mut g = crate::lock(&self.inner);
            let id = EmitterId(g.next_id);
            g.next_id += 1;
            let seed = 0x9e37_79b9_7f4a_7c15_u64 ^ u64::from(id.0).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            let mut rt = EmitterRuntime {
                node,
                config,
                particles: Vec::new(),
                emit_accum: 0.0,
                rng: seed.max(1),
                sim_time: 0.0,
                scratch: Vec::new(),
            };
            rt.prewarm();
            let inst = rt.build_instances();
            g.emitters.insert(id, rt);
            (id, inst)
        };
        scene.set_node_instances(node, initial_instances);
        id
    }

    /// 热更新指定发射器配置（可选择立即重新预热以无缝切换季节粒子，例如樱花 → 流萤 → 红枫 → 飞雪）
    pub fn set_emitter_config(&self, id: EmitterId, config: ParticleOptions, reset_and_prewarm: bool, scene: &Scene3D) {
        let update = {
            let mut g = crate::lock(&self.inner);
            let Some(rt) = g.emitters.get_mut(&id) else { return };
            rt.config = config;
            if !rt.config.enabled {
                rt.particles.clear();
            }
            if reset_and_prewarm {
                rt.particles.clear();
                rt.emit_accum = 0.0;
                rt.prewarm();
            } else if rt.particles.len() > rt.config.max_particles {
                rt.particles.truncate(rt.config.max_particles);
            }
            (rt.node, rt.build_instances())
        };
        scene.set_node_instances(update.0, update.1);
    }

    /// 开关粒子系统模拟播放
    pub fn set_playing(&self, playing: bool) {
        let mut state = crate::lock(&self.inner);
        if state.playing == playing {
            return;
        }
        state.playing = playing;
        state.publication.restart();
        drop(state);
        self.wake.wake(self.is_active());
    }

    /// 当前是否处于播放中且存在启用的发射器
    pub fn is_active(&self) -> bool {
        let g = crate::lock(&self.inner);
        g.playing
            && g.emitters
                .values()
                .any(|e| e.config.enabled && (!e.particles.is_empty() || (e.config.max_particles > 0 && e.config.emit_rate > 0.)))
    }

    /// 当前全部发射器的存活粒子总数
    pub fn active_particle_count(&self) -> usize {
        crate::lock(&self.inner)
            .emitters
            .values()
            .map(|e| e.particles.len())
            .sum()
    }

    /// 推进一帧粒子物理模拟并把实例矩阵同步到 `scene`；有更新时返回 `true`
    pub fn advance(&self, dt: f32, scene: &Scene3D) -> bool {
        if dt <= 0. {
            return false;
        }
        self.step(
            crate::FrameTime {
                elapsed: std::time::Duration::ZERO,
                delta_seconds: dt,
                live: false,
            },
            scene,
        )
    }

    fn step(&self, frame: crate::FrameTime, scene: &Scene3D) -> bool {
        let updates: Vec<(NodeId, Vec<InstanceData>)> = {
            let mut g = crate::lock(&self.inner);
            let Some(dt) = g.publication.step(frame, &self.wake, scene) else { return false };
            let dt = dt.clamp(0., 0.05);
            if !g.playing || (dt==0. && frame.delta_seconds==0.) {
                return false;
            }
            let mut out = Vec::with_capacity(g.emitters.len());
            for rt in g.emitters.values_mut() {
                if !rt.config.enabled && rt.particles.is_empty() {
                    continue;
                }
                rt.step(dt);
                out.push((rt.node, rt.build_instances()));
            }
            out
        };
        if updates.is_empty() {
            return false;
        }
        scene.batch(|| {
            for (node, instances) in updates {
                scene.set_node_instances(node, instances);
            }
        });
        true
    }
}

/// 粒子系统每帧推进一次；在播、有开着的发射器时视口连续出帧
impl FrameDriver for ParticleSystem3D {
    fn wake_source(&self) -> Option<&crate::ViewportWake> {
        Some(&self.wake)
    }
    fn advance(&mut self, scene: &Scene3D, _camera: &OrbitCamera, frame: crate::FrameTime) -> bool {
        self.step(frame, scene);
        self.is_active()
    }
}

impl Renderer3D {
    /// 每帧推进这个粒子系统（同 [`Renderer3D::with_driver`]）
    pub fn with_particles(self, system: ParticleSystem3D) -> Self {
        self.with_driver(system)
    }
}

impl Viewport3D {
    /// 每帧推进这个粒子系统；在播时视口连续出帧
    pub fn particles(self, system: ParticleSystem3D) -> Self {
        self.driver(system)
    }
}
