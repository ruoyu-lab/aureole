//! 首次编辑时建立源顶点到页的稀疏索引。每次操作从参考姿态计算误差，避免反复编辑使误差只增不减。
use super::*;
use crate::{Vec3, geometry::compute_bounds};
use std::ops::Range;

const BLOCK: usize = 256;

struct Bind {
    positions: Vec<Vec3>,
    errors: Vec<f32>,
    blocks: Vec<Vec<u32>>,
    bytes: u64,
}

#[derive(Clone)]
pub(super) struct Refit {
    bind: Arc<Bind>,
    motion: Vec<f32>,
}

impl Refit {
    fn new(pages: &[Arc<MeshletPage>], directory: &[GeometryPage], source: &MeshData) -> Self {
        let positions: Vec<_> = source.vertices.iter().map(|v| Vec3::from(v.position)).collect();
        let mut blocks = vec![Vec::new(); positions.len().div_ceil(BLOCK)];
        for (i, page) in pages.iter().enumerate() {
            for &v in page.source_vertices.iter() {
                let ids = &mut blocks[v as usize / BLOCK];
                if ids.last() != Some(&(i as u32)) {
                    ids.push(i as u32);
                }
            }
        }
        let bytes = positions.len() * size_of::<Vec3>()
            + blocks.len() * size_of::<Vec<u32>>()
            + blocks.iter().map(|v| v.capacity() * size_of::<u32>()).sum::<usize>()
            + pages.len() * size_of::<f32>();
        Self {
            bind: Arc::new(Bind {
                positions,
                errors: directory.iter().map(|p| p.error).collect(),
                blocks,
                bytes: bytes as u64,
            }),
            motion: vec![0.; pages.len()],
        }
    }
    pub(super) fn bytes(&self) -> u64 {
        self.bind.bytes + std::mem::size_of_val(&self.motion[..]) as u64
    }
}

impl VirtualMesh {
    // 只在内存分页上调用。旧帧仍可使用旧页，缓存按页身份判断是否需要重新上传。
    pub(crate) fn patch(&mut self, source: Arc<MeshData>, range: Range<usize>) {
        let asset = Arc::make_mut(&mut self.0);
        let PageSource::Memory(pages) = &mut asset.source else {
            unreachable!()
        };
        let refit = asset
            .deformation
            .get_or_insert_with(|| Refit::new(pages, &asset.directory, asset.original.as_ref().unwrap()));
        let mut dirty = vec![false; pages.len()];
        for ids in &refit.bind.blocks[range.start / BLOCK..=(range.end - 1) / BLOCK] {
            for &i in ids {
                dirty[i as usize] = true;
            }
        }
        for i in (0..pages.len()).rev() {
            let old = &pages[i];
            let touched = dirty[i] && old.source_vertices.iter().any(|&id| range.contains(&(id as usize)));
            let children = asset.directory[i].children.map(|ids| ids.map(|id| id as usize));
            dirty[i] = touched || children.is_some_and(|[a, b]| dirty[a] || dirty[b]);
            if !dirty[i] {
                continue;
            }
            let page = Arc::make_mut(&mut pages[i]);
            let mesh = Arc::make_mut(&mut page.mesh);
            if touched {
                for (v, &id) in mesh.vertices.iter_mut().zip(page.source_vertices.iter()) {
                    *v = source.vertices[id as usize];
                }
                for g in Arc::make_mut(&mut page.meshlets) {
                    g.bounds = Aabb::EMPTY;
                    for &v in &g.vertices {
                        g.bounds.include(mesh.vertices[v as usize].position.into());
                    }
                }
            }
            if let Some([a, b]) = children {
                refit.motion[i] = refit.motion[a].max(refit.motion[b]);
                asset.directory[i].error = refit.bind.errors[i] + 2. * refit.motion[i];
                mesh.bounds = asset.directory[a].bounds.union(asset.directory[b].bounds);
            } else {
                mesh.bounds = compute_bounds(&mesh.vertices);
                refit.motion[i] = page
                    .source_vertices
                    .iter()
                    .map(|&v| {
                        let v = v as usize;
                        (Vec3::from(source.vertices[v].position) - refit.bind.positions[v]).length()
                    })
                    .fold(0., f32::max);
            }
            asset.directory[i].bounds = mesh.bounds;
        }
        asset.original = Some(source);
    }
}
