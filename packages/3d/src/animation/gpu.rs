//! 独立实例批次的 GPU 动画。剪辑一次打包，同一份轨道可供多组角色和视口使用。
//! 轨道目标按节点标识映射，骨骼矩阵按原蒙皮索引输出，父子计算顺序单独存放。
use super::{AnimationClip, AnimationOutput, Interpolation};
use crate::{Aabb, InstancesId, Mat4, NodeId, Scene3D, Transform3D};
use std::{collections::HashMap, sync::Arc};

/// 绑定姿态在网格局部空间。骨骼数组下标与 SkinVertex.joints 一致。
#[derive(Clone, Copy, Debug)]
pub struct GpuJoint {
    /// 对应剪辑轨道的目标。
    pub node: NodeId,
    /// 父骨骼下标，允许在本关节之后。
    pub parent: Option<u32>,
    /// 相对于父骨骼的静止姿态。
    pub rest: Transform3D,
    /// 网格绑定姿态到该骨骼局部空间的变换。
    pub inverse_bind: Mat4,
}

/// 以秒为单位的独立播放状态，局部时间为时钟乘速度再加偏移。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuPlayback {
    /// 剪辑下标。
    pub clip: u32,
    /// 相位偏移，单位秒。
    pub offset: f32,
    /// 播放倍率，支持反向，零表示静止。
    pub speed: f32,
    /// 循环，否则停在首尾。
    pub looping: bool,
}
impl Default for GpuPlayback {
    fn default() -> Self {
        Self {
            clip: 0,
            offset: 0.,
            speed: 1.,
            looping: true,
        }
    }
}

/// 一份角色姿态。可在主剪辑上混合另一个独立时钟的剪辑。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuActor {
    /// 主剪辑。
    pub primary: GpuPlayback,
    /// 第二剪辑及其权重，范围 0 到 1。
    pub blend: Option<(GpuPlayback, f32)>,
}

#[derive(Debug)]
pub(crate) struct Rig {
    pub joints: u32,
    pub data: Vec<u8>,
    clips: Vec<(u32, f32)>,
}

/// 可共享的 GPU 轨道和角色状态。默认全部实例共享剪辑零的姿态。
#[derive(Clone, Debug)]
pub struct GpuAnimation {
    pub(crate) rig: Arc<Rig>,
    pub(crate) states: Arc<[u8]>,
    pub(crate) time: Option<f32>,
    pub(crate) bounds: Option<Aabb>,
    pub(crate) until: f32,
}

fn encode(out: &mut Vec<u8>, v: [u32; 4]) {
    out.extend_from_slice(v.map(u32::to_ne_bytes).as_flattened());
}
fn quat(q: crate::Quat) -> [f32; 4] {
    [q.x, q.y, q.z, q.w]
}

impl GpuAnimation {
    /// 打包现有关键帧。支持平移、旋转、缩放的阶跃、线性和三次轨道。
    /// 非骨架目标会忽略，骨架上的变形权重请用 AnimationPlayer。
    pub fn new(joints: &[GpuJoint], clips: &[AnimationClip]) -> Result<Self, String> {
        Self::compile(joints, clips, Mat4::IDENTITY)
    }

    /// 从已有的蒙皮节点提取骨架，例如 glTF 实例和播放器的 clips()。
    /// 保留非关节的中间父级，实例变换相对于提取时网格的世界坐标。
    pub fn from_scene(scene: &Scene3D, node: NodeId, clips: &[AnimationClip]) -> Result<Self, String> {
        let s = scene.lock();
        let skin = s
            .nodes
            .get(&node)
            .and_then(|n| n.skin)
            .and_then(|id| s.skins.get(&id))
            .ok_or("节点未绑定骨架")?;
        let space = crate::scene::WorldCache::sparse(&s.nodes)
            .get(node)
            .and_then(|(world, _)| world.inverse())
            .ok_or("网格变换不可逆")?;
        let mut order = skin.joints.clone();
        let mut indices: HashMap<_, _> = order.iter().enumerate().map(|(i, &n)| (n, i as u32)).collect();
        let mut joints = Vec::new();
        while joints.len() < order.len() {
            let id = order[joints.len()];
            let record = s.nodes.get(&id).ok_or("关节节点不存在")?;
            let parent = record.parent.map(|p| {
                *indices.entry(p).or_insert_with(|| {
                    order.push(p);
                    order.len() as u32 - 1
                })
            });
            let inverse_bind = skin.inverse_bind_matrices.get(joints.len()).copied().unwrap_or(Mat4::IDENTITY);
            joints.push(GpuJoint {
                node: id,
                rest: record.transform,
                parent,
                inverse_bind,
            });
        }
        drop(s);
        Self::compile(&joints, clips, space)
    }

    fn compile(joints: &[GpuJoint], clips: &[AnimationClip], space: Mat4) -> Result<Self, String> {
        if joints.is_empty() || joints.len() > 65536 || clips.is_empty() {
            return Err("需要骨架与至少一份剪辑".into());
        }
        let ids: HashMap<_, _> = joints.iter().enumerate().map(|(i, j)| (j.node, i)).collect();
        if ids.len() != joints.len() {
            return Err("骨架包含重复节点".into());
        }
        let mut children = vec![Vec::new(); joints.len()];
        let mut order = Vec::new();
        for (i, j) in joints.iter().enumerate() {
            if let Some(p) = j.parent {
                children.get_mut(p as usize).ok_or("父骨骼越界")?.push(i);
            } else {
                order.push(i);
            }
        }
        let mut index = 0;
        while index < order.len() {
            order.extend(&children[order[index]]);
            index += 1;
        }
        if order.len() != joints.len() {
            return Err("骨架层级有环".into());
        }
        let mut data = Vec::new();
        space.write_bytes(&mut data);
        for &i in &order {
            let j = joints[i];
            encode(&mut data, [i as u32, j.parent.unwrap_or(u32::MAX), 0, 0]);
            for v in [
                j.rest.translation.extend(0.).to_array(),
                quat(j.rest.rotation),
                j.rest.scale.extend(0.).to_array(),
            ]
            .into_iter()
            .chain(j.inverse_bind.cols)
            {
                if !v.iter().all(|x| x.is_finite()) {
                    return Err("骨架矩阵必须为有限值".into());
                }
                encode(&mut data, v.map(f32::to_bits));
            }
        }
        let mut offsets = Vec::new();
        for clip in clips {
            if !clip.duration.is_finite() || clip.duration < 0. {
                return Err("剪辑时长无效".into());
            }
            let table = data.len();
            offsets.push(((table / 16) as u32, clip.duration));
            data.resize(table + 16 * joints.len(), 0);
            for t in &clip.tracks {
                let Some(&joint) = ids.get(&t.target) else {
                    continue;
                };
                let times = &t.times;
                if times.is_empty()
                    || times.iter().any(|x| !x.is_finite() || *x < 0. || *x > clip.duration)
                    || times.windows(2).any(|k| k[0] >= k[1])
                {
                    return Err("关键帧时间无效".into());
                }
                let (channel, n) = match &t.output {
                    AnimationOutput::Translations(v) => (0, v.len()),
                    AnimationOutput::Rotations(v) => (1, v.len()),
                    AnimationOutput::Scales(v) => (2, v.len()),
                    AnimationOutput::MorphWeights { .. } => return Err("骨骼求值不接受变形权重".into()),
                };
                let mode = match t.interpolation {
                    Interpolation::Step => 0,
                    Interpolation::Linear => 1,
                    Interpolation::CubicSpline => 2,
                };
                let width = if mode == 2 { 3 } else { 1 };
                if n != times.len() * width {
                    return Err("关键帧数据长度不符".into());
                }
                let at = table + 16 * joint + channel * 4;
                if data[at..at + 4] != [0; 4] {
                    return Err("重复的骨骼属性轨道".into());
                }
                let address = (data.len() / 16) as u32;
                data[at..at + 4].copy_from_slice(&address.to_ne_bytes());
                encode(&mut data, [times.len() as u32, mode, 0, 0]);
                for (k, time) in times.iter().enumerate() {
                    encode(&mut data, [time.to_bits(), 0, 0, 0]);
                    for i in k * width..(k + 1) * width {
                        let value = match &t.output {
                            AnimationOutput::Translations(v) | AnimationOutput::Scales(v) => v[i].extend(0.).to_array(),
                            AnimationOutput::Rotations(v) => quat(v[i]),
                            _ => unreachable!(),
                        };
                        if !value.iter().all(|x| x.is_finite()) {
                            return Err("轨道包含非有限值".into());
                        }
                        encode(&mut data, value.map(f32::to_bits));
                    }
                }
            }
        }
        let rig = Arc::new(Rig {
            joints: joints.len() as u32,
            data,
            clips: offsets,
        });
        Self {
            rig,
            states: Arc::from([]),
            time: None,
            bounds: None,
            until: f32::NEG_INFINITY,
        }
        .with_actors(&[GpuActor::default()])
    }

    /// 指定角色播放状态。顺序对应实例槽，状态少于实例时循环复用。
    pub fn with_actors(mut self, actors: &[GpuActor]) -> Result<Self, String> {
        if actors.is_empty() || actors.len() > u32::MAX as usize / self.rig.joints as usize {
            return Err("角色数无效".into());
        }
        let mut states = Vec::with_capacity(actors.len() * 48);
        self.until = f32::NEG_INFINITY;
        for actor in actors {
            let (secondary, weight) = actor.blend.unwrap_or((actor.primary, 0.));
            if !(0.0..=1.0).contains(&weight) {
                return Err("混合权重越界".into());
            }
            for (state, active) in [(actor.primary, weight < 1.), (secondary, weight > 0.)] {
                let &(base, duration) = self.rig.clips.get(state.clip as usize).ok_or("剪辑下标越界")?;
                if !state.offset.is_finite() || !state.speed.is_finite() {
                    return Err("角色时间或速度无效".into());
                }
                if active && duration > 0. && state.speed != 0. {
                    let end = if state.looping {
                        f32::INFINITY
                    } else if state.speed > 0. {
                        (duration - state.offset) / state.speed
                    } else {
                        -state.offset / state.speed
                    };
                    self.until = self.until.max(end);
                }
                encode(
                    &mut states,
                    [base, duration.to_bits(), state.offset.to_bits(), state.speed.to_bits()],
                );
            }
            encode(
                &mut states,
                [actor.primary.looping as u32, secondary.looping as u32, weight.to_bits(), 0],
            );
        }
        self.states = states.into();
        Ok(self)
    }

    /// 用仿真时钟或编辑器时间轴驱动。None 跟随渲染时间。
    pub fn at(mut self, time: Option<f32>) -> Self {
        self.time = time.filter(|t| t.is_finite());
        self
    }

    /// 提供覆盖全部剪辑的保守局部包围盒。省略时禁用本批次的视锥剔除。
    pub fn with_bounds(mut self, bounds: Aabb) -> Self {
        self.bounds = (!bounds.is_empty()).then_some(bounds);
        self
    }

    /// 独立的播放状态数。
    pub fn actors(&self) -> u32 {
        (self.states.len() / 48) as u32
    }

    /// 每份姿态包含的关节数，含从场景提取的中间父级。
    pub fn joint_count(&self) -> u32 {
        self.rig.joints
    }
}

impl Scene3D {
    /// 在独立实例批次上启用 GPU 骨架。所有实例共享网格和轨道，姿态按槽号选取。
    /// 修改前校验所有蒙皮下标，失败不改变原批次。传 None 解除绑定。
    pub fn set_instances_animation(&self, id: InstancesId, animation: Option<GpuAnimation>) -> Result<(), String> {
        self.edit(|s| {
            let rec = s.instance_batches.get_mut(&id).ok_or("实例批次不存在")?;
            if let Some(anim) = &animation {
                if !rec.batch.lods.is_empty() {
                    return Err("GPU 动画批次需要统一蒙皮拓扑".into());
                }
                let mesh = s.meshes.get(&rec.batch.mesh).ok_or("动画网格不存在")?;
                let skin = mesh.data.skin_weights.as_ref().ok_or("网格没有蒙皮权重")?;
                if skin.is_empty()
                    || skin.len() != mesh.data.vertices.len()
                    || skin.iter().any(|s| s.joints.iter().any(|&j| u32::from(j) >= anim.rig.joints))
                {
                    return Err("蒙皮权重或骨骼下标无效".into());
                }
            }
            rec.animation = animation.map(|a| (s.meshes[&rec.batch.mesh].version, a));
            rec.version = s.next_res_version;
            s.next_res_version += 1;
            s.touch(crate::scene::Change::Instances);
            Ok(())
        })
    }
}
