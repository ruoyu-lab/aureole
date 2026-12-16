//! 实例变换快照。共享页表，写入时只复制受影响的页。版本存在数据上，慢视口不消费快视口的更新。

use std::ops::{Index, Range};
use std::sync::{Arc, OnceLock};

use crate::math::{Aabb, BoundingSphere, Frustum, Transform3D, Vec3};

const PAGE: usize = 256;

#[derive(Clone, Debug)]
struct Page {
    values: Box<[Transform3D]>,
    latest: u64,
    bounds: OnceLock<(BoundingSphere, Aabb, f32)>,
    // 完整替换的页只需一个序号，首次局部更新才细化到各槽。
    stamps: Option<Box<[u64]>>,
}

impl Page {
    fn measure(&self, sphere: BoundingSphere) -> (BoundingSphere, Aabb, f32) {
        let mut bounds = Aabb::EMPTY;
        let mut scale = 0.0_f32;
        for pose in &self.values {
            let ws = sphere.transform(pose.to_mat4());
            let extent = Vec3::splat(ws.radius);
            scale = scale.max(ws.radius);
            bounds.include(ws.center - extent);
            bounds.include(ws.center + extent);
        }
        (sphere, bounds, if sphere.radius > 0. { scale / sphere.radius } else { 1. })
    }

    fn bounds_for(&self, sphere: BoundingSphere) -> Option<Aabb> {
        let (key, bounds, _) = self.bounds.get_or_init(|| self.measure(sphere));
        (*key == sphere).then_some(*bounds)
    }
}

/// 独立实例批次某个时刻的只读变换。克隆共享存储，后续写入不会改变旧快照。
#[derive(Clone, Debug)]
pub struct InstanceTransforms {
    pages: Arc<[Arc<Page>]>,
    len: usize,
    pub(crate) sequence: u64,
    replaced: u64,
}

impl InstanceTransforms {
    pub(super) fn new(values: &[Transform3D]) -> Self {
        let pages = values.chunks(PAGE)
            .map(|chunk| Arc::new(Page { values: chunk.into(), latest: 0, bounds: OnceLock::new(), stamps: None }))
            .collect();
        Self { pages, len: values.len(), sequence: 0, replaced: 0 }
    }

    /// 页表在锁外准备。整批发布只写一次版本，慢读者下次直接走连续上传。
    pub(super) fn replace(&mut self, mut next: Self) -> Self {
        next.sequence = self.sequence + 1;
        next.replaced = next.sequence;
        std::mem::replace(self, next)
    }

    /// 实例数量
    pub fn len(&self) -> usize {
        self.len
    }

    /// 批次为空
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 按实例下标访问
    pub fn get(&self, index: usize) -> Option<&Transform3D> {
        self.pages.get(index / PAGE)?.values.get(index % PAGE)
    }

    /// 按实例下标顺序遍历
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Transform3D> {
        self.pages.iter().flat_map(|p| p.values.iter())
    }

    /// 顺序访问每页的连续切片
    pub fn chunks(&self) -> impl ExactSizeIterator<Item = &[Transform3D]> {
        self.pages.iter().map(|p| p.values.as_ref())
    }

    /// 分层几何只需每页的世界边界与最大缩放。实例移动时复用现有的页失效机制。
    pub(crate) fn page_bounds(&self, sphere: BoundingSphere) -> impl Iterator<Item = (Aabb, f32)> {
        self.pages.iter().map(move |page| {
            let (key, bounds, scale) = *page.bounds.get_or_init(|| page.measure(sphere));
            if key == sphere { return (bounds, scale); }
            let (_, bounds, scale) = page.measure(sphere);
            (bounds, scale)
        })
    }

    /// 每页都在视锥内时整批保留槽位，阴影也能直接复用合并边界。
    pub(crate) fn visible_bounds(&self, sphere: BoundingSphere, frustum: Option<&Frustum>) -> Option<Aabb> {
        let mut combined = Aabb::EMPTY;
        for page in self.pages.iter() {
            let bounds = page.bounds_for(sphere)?;
            if frustum.is_some_and(|fr| !fr.contains_aabb(bounds)) { return None; }
            combined = combined.union(bounds);
        }
        Some(combined)
    }

    /// 先剔除整页。每页包围盒覆盖其全部世界包围球，网格边界变化时不复用旧结果。
    /// 输出原始槽号，便于保持拾取和运动历史的身份。
    pub(crate) fn candidates<'a>(
        &'a self,
        sphere: BoundingSphere,
        frustum: Option<&'a Frustum>,
    ) -> impl Iterator<Item = (usize, &'a Transform3D)> {
        self.pages.iter().enumerate().filter(move |(_, page)| {
            let Some(frustum) = frustum else { return true };
            if page.values.len() < 32 {
                return true;
            }
            page.bounds_for(sphere).is_none_or(|bounds| frustum.intersects_aabb(bounds))
        }).flat_map(|(index, page)| (index * PAGE..).zip(page.values.iter()))
    }

    /// 显式复制为连续数组
    pub fn to_vec(&self) -> Vec<Transform3D> {
        let mut out = Vec::with_capacity(self.len);
        for page in self.chunks() {
            out.extend_from_slice(page);
        }
        out
    }

    pub(super) fn patch(&mut self, updates: impl Iterator<Item = (usize, Transform3D)>) -> bool {
        let seq = self.sequence + 1;
        for (index, value) in updates {
            if self[index] == value {
                continue;
            }
            let page = Arc::make_mut(&mut Arc::make_mut(&mut self.pages)[index / PAGE]);
            let stamps = page.stamps.get_or_insert_with(|| vec![page.latest; page.values.len()].into());
            page.bounds.take();
            page.values[index % PAGE] = value;
            stamps[index % PAGE] = seq;
            page.latest = seq;
            self.sequence = seq;
        }
        self.sequence == seq
    }

    pub(crate) fn shift(&mut self, shift: crate::Vec3) {
        self.sequence += 1;
        self.replaced = self.sequence;
        for page in Arc::make_mut(&mut self.pages) {
            let page = Arc::make_mut(page);
            for tf in &mut page.values {
                tf.translation -= shift;
            }
            page.bounds.take();
            page.stamps = None;
            page.latest = self.sequence;
        }
    }

    /// 只比较当前读者尚未同步的页。每个下标至多报告一次，跨页区间仍连续。
    pub(crate) fn changes_since(&self, previous: u64, mut visit: impl FnMut(Range<usize>)) {
        if previous == self.sequence {
            return;
        }
        if previous < self.replaced {
            if self.len != 0 {
                visit(0..self.len);
            }
            return;
        }
        let mut run: Range<usize> = 0..0;
        let mut append = |start: usize, end: usize| {
            if start != run.end {
                if !run.is_empty() {
                    visit(run.clone());
                }
                run.start = start;
            }
            run.end = end;
        };
        for (i, page) in self.pages.iter().enumerate() {
            if page.latest <= previous {
                continue;
            }
            let base = i * PAGE;
            if let Some(stamps) = &page.stamps {
                for (offset, &seq) in stamps.iter().enumerate() {
                    if seq > previous {
                        append(base + offset, base + offset + 1);
                    }
                }
            } else {
                append(base, base + page.values.len());
            }
        }
        if !run.is_empty() {
            visit(run);
        }
    }
}

impl Index<usize> for InstanceTransforms {
    type Output = Transform3D;

    fn index(&self, index: usize) -> &Self::Output {
        &self.pages[index / PAGE].values[index % PAGE]
    }
}
