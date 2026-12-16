//! 测量数据和显示分离。隐藏的目标保留绑定，重新显示时恢复读数。

use crate::{NodeId, PickItem, Scene3D, ScenePoint, SceneQuery, Vec3};
use super::{FaceId, MeasureInner, MeasureTool, Measurement};

pub(super) enum Binding {
    Distance(ScenePoint, ScenePoint),
    Angle(ScenePoint, ScenePoint, ScenePoint),
    Area(NodeId, Vec<FaceId>),
}

pub(super) struct Record {
    binding: Option<Binding>,
    pub(super) result: Option<Measurement>,
}

pub(super) struct Sample {
    pub(super) point: ScenePoint,
    pub(super) position: Vec3,
}

impl Measurement {
    pub(super) fn distance(a: Vec3, b: Vec3) -> Self {
        let delta = b - a;
        Self::Distance { a, b, distance: delta.length(), delta }
    }

    pub(super) fn angle(a: Vec3, vertex: Vec3, b: Vec3) -> Self {
        let va = (a - vertex).normalize_or_zero();
        let vb = (b - vertex).normalize_or_zero();
        let radians = if va.length_squared() > 0.25 && vb.length_squared() > 0.25 {
            va.dot(vb).clamp(-1.0, 1.0).acos()
        } else {
            0.0
        };
        Self::Angle { a, vertex, b, radians, degrees: radians.to_degrees() }
    }
}

impl Binding {
    fn evaluate(&self, scene: &Scene3D, query: &SceneQuery) -> Option<Measurement> {
        let p = |point| query.resolve_point(point);
        match *self {
            Self::Distance(a, b) => Some(Measurement::distance(p(a)?, p(b)?)),
            Self::Angle(a, v, b) => Some(Measurement::angle(p(a)?, p(v)?, p(b)?)),
            Self::Area(node, ref faces) => {
                let world = query.item_matrix(PickItem::for_node(node, None))?;
                MeasureTool::face_area(scene, node, world, faces)
            }
        }
    }
}

impl MeasureInner {
    pub(super) fn visible(&self) -> impl Iterator<Item = &Measurement> {
        self.results.iter().filter_map(|r| r.result.as_ref())
    }
}

impl MeasureTool {
    pub(super) fn record(&self, binding: Option<Binding>, value: Measurement) -> Measurement {
        let mut g = crate::lock(&self.inner);
        g.results.push(Record { binding, result: Some(value.clone()) });
        g.spatial = None;
        drop(g);
        self.bump();
        value
    }

    pub(super) fn bind(&self, scene: &Scene3D, binding: Binding) -> Option<Measurement> {
        let value = binding.evaluate(scene, &scene.query())?;
        Some(self.record(Some(binding), value))
    }

    /// 添加随节点或实例移动的距离测量。任一目标不可用时不添加。
    pub fn bind_distance(&self, scene: &Scene3D, a: ScenePoint, b: ScenePoint) -> Option<Measurement> {
        self.bind(scene, Binding::Distance(a, b))
    }

    /// 添加随三个空间点变化的角度测量，第二个点为角顶点。
    pub fn bind_angle(&self, scene: &Scene3D, a: ScenePoint, vertex: ScenePoint, b: ScenePoint) -> Option<Measurement> {
        self.bind(scene, Binding::Angle(a, vertex, b))
    }

    /// 按最新场景变换刷新并读取有效测量。挂到视口的工具会在绘制前自动刷新。
    pub fn results_in(&self, scene: &Scene3D) -> Vec<Measurement> {
        self.refresh_bindings(scene);
        self.results()
    }

    pub(crate) fn refresh_bindings(&self, scene: &Scene3D) {
        let mut g = crate::lock(&self.inner);
        if g.pending.is_empty() && g.results.is_empty() {
            return;
        }
        let v = scene.versions();
        let spatial = [v.structure, v.geometry, v.transforms, v.instances];
        if g.spatial == Some(spatial) {
            return;
        }
        if g.pending.is_empty() && g.results.iter().all(|r| r.binding.is_none()) {
            g.spatial = Some(spatial);
            return;
        }
        // 等待批量提交时不持有工具锁，写入者也可以修改标注。
        drop(g);
        let query = scene.query();
        let mut g = crate::lock(&self.inner);
        g.spatial = Some(spatial);
        let mut changed = false;
        for record in &mut g.results {
            let Some(binding) = &record.binding else { continue };
            let result = binding.evaluate(scene, &query);
            if record.result != result {
                record.result = result;
                changed = true;
            }
        }
        for sample in &mut g.pending {
            let Some(position) = query.resolve_point(sample.point) else {
                g.pending.clear();
                changed = true;
                break;
            };
            if sample.position != position {
                sample.position = position;
                changed = true;
            }
        }
        drop(g);
        if changed {
            self.bump();
        }
    }
}
