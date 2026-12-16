use super::*;
use crate::{Vec3, Vertex3D};
use std::collections::HashMap;

pub(super) type Face = [u32; 3];

pub(super) fn build(mesh: MeshData, opts: MeshletOptions, resident: bool) -> Result<VirtualMesh, String> {
    if !(3..=256).contains(&opts.vertices) || !(1..=256).contains(&opts.triangles) || !(1..=65536).contains(&opts.page_triangles) {
        return Err("网格簇或页容量越界".into());
    }
    if !resident && (mesh.skin_weights.is_some() || !mesh.morph_targets.is_empty() || !mesh.custom.is_empty()) {
        return Err("分页要求标准顶点。蒙皮、变形目标和自定义顶点请用 ResidentMesh::build".into());
    }
    let (faces, tail) = mesh.indices.as_chunks::<3>();
    if faces.is_empty()
        || !tail.is_empty()
        || mesh.indices.len() > u32::MAX as usize
        || mesh.vertices.len() > u32::MAX as usize
        || mesh.indices.iter().any(|&i| i as usize >= mesh.vertices.len())
        || !mesh.vertices.iter().all(valid_vertex)
    {
        return Err("三角形索引或顶点属性无效".into());
    }
    let mut builder = Builder {
        vertices: &mesh.vertices,
        opts,
        pages: Vec::new(),
        directory: Vec::new(),
    };
    builder.partition(&mut faces.to_vec());
    let Builder { pages, directory, .. } = builder;
    let pages: Vec<_> = pages.into_iter().map(Option::unwrap).collect();
    Ok(VirtualMesh(Arc::new(Asset {
        extra_cpu_bytes: directory.iter().map(GeometryPage::decoded_bytes).sum(),
        directory,
        source: PageSource::Memory(pages),
        deformation: None,
        original: Some(Arc::new(mesh)),
    })))
}

pub(super) fn valid_vertex(v: &Vertex3D) -> bool {
    v.position
        .into_iter()
        .chain(v.normal)
        .chain(v.tangent)
        .chain(v.uv)
        .chain(v.color)
        .all(f32::is_finite)
}

struct Builder<'a> {
    vertices: &'a [Vertex3D],
    opts: MeshletOptions,
    pages: Vec<Option<Arc<MeshletPage>>>,
    directory: Vec<GeometryPage>,
}

impl Builder<'_> {
    // 对三角形中心作空间中分。保留全局顶点号直到父级简化结束，避免焊合 UV 或法线接缝。
    fn partition(&mut self, faces: &mut [Face]) -> (u32, Vec<Face>) {
        let mut bounds = Aabb::EMPTY;
        for &i in faces.as_flattened() {
            bounds.include(self.vertices[i as usize].position.into());
        }
        let size = bounds.half_extents().to_array();
        let axis = (0..3).max_by(|&a, &b| size[a].total_cmp(&size[b])).unwrap();
        let vertices = self.vertices;
        let key = |f: &Face| f.iter().map(|&i| vertices[i as usize].position[axis]).sum::<f32>();
        let mid = faces.len() / 2;
        if faces.len() > self.opts.page_triangles {
            faces.select_nth_unstable_by(mid, |a, b| key(a).total_cmp(&key(b)).then(a.cmp(b)));
        }
        let id = self.directory.len();
        self.pages.push(None);
        self.directory.push(GeometryPage {
            bounds,
            error: 0.,
            children: None,
            triangles: 0,
            vertices: 0,
            meshlets: 0,
        });
        let (children, error, triangles) = if faces.len() <= self.opts.page_triangles {
            (None, 0., faces.to_vec())
        } else {
            let (a, b) = faces.split_at_mut(mid);
            let (left, mut joined) = self.partition(a);
            let (right, other) = self.partition(b);
            joined.extend(other);
            let inherited = self.directory[left as usize].error.max(self.directory[right as usize].error);
            let delta = super::simplify::reduce(&mut joined, vertices, self.opts.page_triangles);
            (Some([left, right]), inherited + delta, joined)
        };
        let data = pack(vertices, &triangles, bounds, self.opts);
        self.directory[id] = GeometryPage {
            bounds,
            children,
            error,
            triangles: triangles.len() as u32,
            vertices: data.mesh.vertices.len() as u32,
            meshlets: data.meshlets.len() as u32,
        };
        // 页按后序生成，最终按目录编号排列。
        self.pages[id] = Some(Arc::new(data));
        (id as u32, triangles)
    }
}

fn pack(vertices: &[Vertex3D], faces: &[Face], bounds: Aabb, opts: MeshletOptions) -> MeshletPage {
    let mut map = HashMap::new();
    let mut local = Vec::new();
    let mut source_vertices = Vec::new();
    let mut indices = Vec::with_capacity(faces.len() * 3);
    let mut adjacent: Vec<Vec<usize>> = Vec::new();
    let mut remapped = Vec::with_capacity(faces.len());
    for (i, face) in faces.iter().enumerate() {
        remapped.push(face.map(|v| {
            let id = *map.entry(v).or_insert_with(|| {
                adjacent.push(Vec::new());
                local.push(vertices[v as usize]);
                source_vertices.push(v);
                local.len() as u32 - 1
            });
            adjacent[id as usize].push(i);
            id
        }));
    }
    let mut seen = vec![false; faces.len()];
    let mut members = vec![usize::MAX; local.len()];
    let mut pending = Vec::new();
    let mut groups = Vec::new();
    let mut next = 0;
    while next < faces.len() {
        if seen[next] {
            next += 1;
            continue;
        }
        let mut g = Meshlet {
            vertices: Vec::new(),
            triangles: Vec::new(),
            bounds: Aabb::EMPTY,
            first_index: indices.len() as u32,
        };
        pending.clear();
        pending.push(next);
        while let Some(i) = pending.pop() {
            if seen[i] {
                continue;
            }
            let face = remapped[i];
            let extra = face.iter().filter(|&&v| members[v as usize] == usize::MAX).count();
            if g.vertices.len() + extra > opts.vertices {
                continue;
            }
            seen[i] = true;
            indices.extend(face);
            let tri = face.map(|v| {
                let idx = &mut members[v as usize];
                if *idx == usize::MAX {
                    *idx = g.vertices.len();
                    g.vertices.push(v);
                    g.bounds.include(Vec3::from(local[v as usize].position));
                    pending.extend(adjacent[v as usize].iter().copied().filter(|&j| !seen[j]));
                }
                *idx as u8
            });
            g.triangles.push(tri);
            if g.triangles.len() >= opts.triangles {
                break;
            }
            if pending.is_empty() {
                while next < faces.len() && seen[next] {
                    next += 1;
                }
                if next < faces.len() {
                    pending.push(next);
                }
            }
        }
        for &v in &g.vertices {
            members[v as usize] = usize::MAX;
        }
        groups.push(g);
    }
    let mesh = MeshData {
        vertices: local,
        indices,
        bounds,
        dynamic: false,
        skin_weights: None,
        morph_targets: Vec::new(),
        custom: Vec::new(),
    };
    MeshletPage {
        source_vertices: source_vertices.into(),
        mesh: Arc::new(mesh),
        meshlets: groups.into(),
    }
}
