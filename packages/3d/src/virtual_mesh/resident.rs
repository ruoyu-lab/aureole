//! 把空间页的局部索引映射到唯一的顶点表。光追使用叶面，光栅可用任意完整层次截面。
use super::{MeshletOptions, VirtualMesh};
use crate::{MeshData, Vertex3D};
use std::{collections::HashMap, sync::Arc};

/// 可编辑的常驻网格簇。顶点和完整索引仍由场景管理，层次数据只引用顶点号。
#[derive(Clone)]
pub struct ResidentMesh {
    pub(crate) source: Arc<MeshData>,
    pub(crate) hierarchy: Arc<Hierarchy>,
}

pub(crate) struct Hierarchy {
    pub bytes: Vec<u8>,
    pub nodes: u32,
    pub joints: u32,
    pub root_indices: u32,
    pub bounds: crate::Aabb,
    // 按 (源顶点号, 叶页号) 排序，局部编辑时用两次二分取出所有受影响副本。
    incidence: Vec<(u32, u32)>,
    pub leaf_clusters: u32,
}

impl Hierarchy {
    pub fn cpu_bytes(&self) -> u64 {
        self.bytes.capacity() as u64 + self.incidence.capacity() as u64 * size_of::<(u32, u32)>() as u64
    }

    pub fn touched(&self, ranges: &[std::ops::Range<u64>], dirty: &mut Vec<u32>, bits: &mut Vec<u32>) -> bool {
        dirty.clear();
        bits.resize(self.nodes.div_ceil(32) as usize, 0);
        bits.fill(0);
        let mut visited = 0;
        for r in ranges {
            let start = (r.start / Vertex3D::STRIDE) as u32;
            let end = (r.end / Vertex3D::STRIDE) as u32;
            let lo = self.incidence.partition_point(|&(v, _)| v < start);
            let hi = self.incidence.partition_point(|&(v, _)| v < end);
            visited += hi - lo;
            // 密集变形直接并行扫叶页，省去对海量重复页号的排序与传输。
            if visited > self.incidence.len() / 4 {
                dirty.clear();
                return false;
            }
            // 每页只入队一次。姿态检测直接使用同一位图，不再重新编码。
            for &(_, page) in &self.incidence[lo..hi] {
                let word = &mut bits[(page / 32) as usize];
                let mask = 1 << (page % 32);
                if *word & mask == 0 {
                    *word |= mask;
                    dirty.push(page);
                }
            }
        }
        dirty.sort_unstable();
        true
    }

    pub fn clusters_in_page(&self, page: u32) -> u32 {
        let offset = (4 + page as usize * 12 + 9) * 4;
        u32::from_ne_bytes(self.bytes[offset..offset + 4].try_into().unwrap())
    }
}

impl ResidentMesh {
    /// 为固定拓扑的网格构建 GPU 细节层次。允许动态顶点、蒙皮和变形目标。
    pub fn build(mesh: MeshData, options: MeshletOptions) -> Result<Self, String> {
        super::build::build(mesh, options, true)?.into_resident()
    }
    /// 完整分辨率网格，保留所有顶点属性。
    pub fn source(&self) -> &MeshData {
        &self.source
    }
    /// GPU 层次数据大小，已包括分簇索引和参考位置。
    pub fn hierarchy_bytes(&self) -> u64 {
        self.hierarchy.bytes.len() as u64
    }
}

fn put(data: &mut Vec<u8>, words: impl IntoIterator<Item = u32>) {
    for value in words {
        data.extend_from_slice(&value.to_ne_bytes());
    }
}

impl VirtualMesh {
    /// 同步将所有层级转换为共用的常驻顶点表。适用于后台导入、编辑或精确出图。
    /// 从磁盘恢复时按首次出现顺序分配顶点，按叶页顺序保存三角形。
    pub fn into_resident(self) -> Result<ResidentMesh, String> {
        let pages = self.pages();
        let mut parents = vec![u32::MAX; pages.len()];
        let mut sibling = vec![u32::MAX; pages.len()];
        let mut n = 0u64;
        let mut triangles = 0u64;
        for (i, p) in pages.iter().enumerate() {
            n += u64::from(p.meshlets);
            triangles += u64::from(p.triangles);
            if let Some([a, b]) = p.children {
                parents[a as usize] = i as u32;
                parents[b as usize] = i as u32;
                sibling[a as usize] = b;
                sibling[b as usize] = a;
                // GPU 输出区最多容纳完整网格。父级不能比两个子级合计更大。
                if u64::from(p.triangles) > u64::from(pages[a as usize].triangles) + u64::from(pages[b as usize].triangles) {
                    return Err("父级三角形超过子级容量".into());
                }
            }
        }
        let nodes = pages.len() as u64;
        let index_base = 4 + 12 * (nodes + n);
        let rest = index_base + triangles * 3;
        if rest > u32::MAX as u64 {
            return Err("层次索引超过 GPU 寻址范围".into());
        }
        // 头部、节点、网格簇和局部三角形，最后存参考位置。偏移以 32 位字为单位。
        let mut bytes = Vec::new();
        put(&mut bytes, [nodes as u32, n as u32, index_base as u32, rest as u32]);
        let mut first = 0;
        for (i, p) in pages.iter().enumerate() {
            put(&mut bytes, p.bounds.min.to_array().map(f32::to_bits));
            put(&mut bytes, [p.error.to_bits()]);
            put(&mut bytes, p.bounds.max.to_array().map(f32::to_bits));
            put(
                &mut bytes,
                [
                    parents[i],
                    first,
                    p.meshlets,
                    p.children.map_or(0, |[left, _]| left),
                    sibling[i],
                ],
            );
            first += p.meshlets;
        }
        let mut remap = HashMap::<u32, u32>::new();
        let mut vertices = Vec::<Vertex3D>::new();
        let mut full = Vec::new();
        let mut all = Vec::<u32>::new();
        let mut local = Vec::new();
        let mut seen = Vec::new();
        let mut incidence = Vec::new();
        let mut leaf_clusters = 0;
        let skin = self.0.original.as_ref().and_then(|mesh| mesh.skin_weights.as_deref());
        let mut joints = Vec::new();
        let mut mapping = HashMap::new();
        let mut dependencies = Vec::new();
        let mut affected = Vec::new();
        for (id, info) in pages.iter().enumerate() {
            let page = self.read_page(id as u32)?;
            local.clear();
            for (&v, &source_id) in page.mesh.vertices.iter().zip(page.source_vertices.iter()) {
                if self.in_memory() {
                    local.push(source_id);
                } else {
                    let next = vertices.len() as u32;
                    let key = *remap.entry(source_id).or_insert(next);
                    if key == next {
                        vertices.push(v);
                    } else if vertices[key as usize] != v {
                        return Err("不同页中的同一顶点属性不一致".into());
                    }
                    local.push(key);
                }
            }
            // 首簇的保留字段指向整页涉及的关节，稀疏骨架只需为真正使用的关节保留历史。
            let start = dependencies.len() as u32;
            if info.children.is_none() {
                if let Some(skin) = skin {
                    affected.clear();
                    for &v in &local {
                        let sv = skin.get(v as usize).ok_or("蒙皮权重与顶点数量不匹配")?;
                        for (j, weight) in sv.joints.into_iter().zip(sv.weights) {
                            if weight == 0. {
                                continue;
                            }
                            let dense = *mapping.entry(j).or_insert_with(|| {
                                joints.push(u32::from(j));
                                joints.len() as u32 - 1
                            });
                            affected.push(dense);
                        }
                    }
                    affected.sort_unstable();
                    affected.dedup();
                    dependencies.extend_from_slice(&affected);
                }
                incidence.extend(local.iter().map(|&v| (v, id as u32)));
                leaf_clusters += info.meshlets;
            }
            let offset = all.len() as u32;
            for cluster in page.meshlets.iter() {
                put(&mut bytes, cluster.bounds.min.to_array().map(f32::to_bits));
                put(&mut bytes, [offset + cluster.first_index]);
                put(&mut bytes, cluster.bounds.max.to_array().map(f32::to_bits));
                put(
                    &mut bytes,
                    [
                        cluster.triangles.len() as u32 * 3,
                        id as u32,
                        start,
                        dependencies.len() as u32,
                        0,
                    ],
                );
            }
            all.extend(page.mesh.indices.iter().map(|&i| local[i as usize]));
            if info.children.is_none() {
                let indices = &mut all[offset as usize..];
                if !self.in_memory() {
                    full.extend_from_slice(indices);
                }
                // 每个参考位置至少占 3 个字，32 位字寻址保证顶点号最高位空闲。
                // 只在 GPU 目录中标记本叶页内的重复引用，不改变源网格、索引顺序和归档。
                seen.clear();
                seen.resize(local.len(), false);
                for (dst, &id) in indices.iter_mut().zip(&page.mesh.indices) {
                    if std::mem::replace(&mut seen[id as usize], true) {
                        *dst |= 1 << 31;
                    }
                }
            }
        }
        let source = self.0.original.clone().unwrap_or_else(|| {
            Arc::new(MeshData {
                bounds: crate::geometry::compute_bounds(&vertices),
                vertices,
                indices: full,
                dynamic: false,
                skin_weights: None,
                morph_targets: Vec::new(),
                custom: Vec::new(),
            })
        });
        if rest + source.vertices.len() as u64 * 3 + 1 + joints.len() as u64 + dependencies.len() as u64 > u32::MAX as u64 {
            return Err("参考顶点超过 GPU 寻址范围".into());
        }
        put(&mut bytes, all);
        for v in &source.vertices {
            put(&mut bytes, v.position.map(f32::to_bits));
        }
        let count = joints.len() as u32;
        let table = (bytes.len() / 4) as u32;
        bytes[4..8].copy_from_slice(&table.to_ne_bytes());
        if count != 0 {
            put(&mut bytes, [count]);
            put(&mut bytes, joints);
            put(&mut bytes, dependencies);
        }
        incidence.sort_unstable();
        incidence.dedup();
        let hierarchy = Hierarchy {
            bytes,
            nodes: nodes as u32,
            joints: count,
            root_indices: pages[0].triangles * 3,
            bounds: pages[0].bounds,
            incidence,
            leaf_clusters,
        };
        Ok(ResidentMesh {
            source,
            hierarchy: Arc::new(hierarchy),
        })
    }
}
