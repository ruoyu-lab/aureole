//! 派生的只读曲面视图。原场景负责唤醒视口，视图按需同步最近一次完整提交。
//! 独立持有查询、绘制和显存缓存，避免不同精度的网格共用同一 GPU 资源键。

use std::sync::{Arc, Mutex};

use super::{BATCHING, Scene3D};

pub(super) struct SurfaceView {
    pub(super) source: Scene3D,
    max_level: u32,
    revision: Mutex<u64>,
}

impl Scene3D {
    /// 创建跟随原场景的干净预览，限制细分显示级数。零级只看控制网格。
    /// 传给另一个视口或离屏渲染器，使用返回值进行对应视图的拾取。
    /// 预览没有选区、编辑笼、辅助叠加或历史。请在原场景修改内容，预览上的本地改动会在同步时覆盖。
    pub fn surface_view(&self, max_level: u32) -> Self {
        let mut scene = Self::new();
        Arc::get_mut(&mut scene.shared).unwrap().surface_view = Some(SurfaceView {
            source: self.clone(), max_level, revision: Mutex::new(0),
        });
        scene
    }
}

impl SurfaceView {
    pub(super) fn refresh(&self, target: &Scene3D) {
        // 自己正在批量写源场景时保留上次完整画面，不递归获取批量锁。
        if BATCHING.with(|b| b.borrow().contains(&self.source.key())) {
            return;
        }
        let mut synced = crate::lock(&self.revision);
        if self.source.lock().revision == *synced {
            return;
        }
        let mut next = {
            let _gate = crate::lock(&self.source.shared.gate);
            self.source.lock().clean_snapshot()
        };
        let revision = next.revision;
        // 放开源场景锁后求值。移动相机、只改材质或选区时复用已有的曲面与加速结构。
        for (&id, rec) in &mut next.meshes {
            {
                let old = crate::lock(&target.inner);
                if let Some(cached) = old.meshes.get(&id)
                    && cached.geometry_key() == rec.geometry_key() && cached.write_seq == rec.write_seq
                {
                    rec.data = cached.data.clone();
                    rec.edit_mesh = cached.edit_mesh.clone();
                    rec.bvh = cached.bvh.clone();
                    rec.edit_bvh = cached.edit_bvh.clone();
                    continue;
                }
            }
            let Some(source) = rec.edit_mesh.as_ref() else { continue };
            if source.displayed <= self.max_level {
                continue;
            }
            let mut reduced = source.clone();
            if let Some(settings) = &mut reduced.subdivision {
                settings.viewport = self.max_level;
            }
            // 更低级数使用同一份已成功细分的拓扑。求值失败时保留本次原场景的完整结果。
            if let Ok((edit, data)) = reduced.evaluate(|| false) {
                rec.edit_mesh = Some(edit);
                rec.data = data;
                rec.bvh = None;
                rec.partial_writes.clear();
            }
        }
        let mut current = crate::lock(&target.inner);
        next.revision = current.revision.wrapping_add(1);
        *current = next;
        *synced = revision;
    }
}
