//! 线和点：CAD 的边线、标注线、辅助线、轨迹、点云、捕捉点。
//!
//! 和网格一样先登记数据（[`Scene3D::add_lines`](crate::Scene3D::add_lines) / [`Scene3D::add_points`](crate::Scene3D::add_points)），
//! 再用节点摆进场景（[`Scene3D::add_line_node`](crate::Scene3D::add_line_node) / [`Scene3D::add_point_node`](crate::Scene3D::add_point_node)），
//! 一份数据可以挂好几个节点。线宽、点的大小按屏幕像素算，离多远都一样粗。

use std::collections::HashMap;

use crate::geometry::MeshData;
use crate::math::{Aabb, Vec3};

/// 一组线段（局部坐标）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineSet {
    /// 端点
    pub positions: Vec<Vec3>,
    /// 每个端点的颜色（线性 RGBA）；空的时候都是白色，线的颜色只看样式（[`LineStyle::color`]）
    pub colors: Vec<[f32; 4]>,
    /// 线段：两个端点的下标
    pub segments: Vec<[u32; 2]>,
}

impl LineSet {
    /// 空的线段集
    pub fn new() -> Self {
        Self::default()
    }

    fn push_point(&mut self, p: Vec3, color: [f32; 4]) -> u32 {
        push_colored(&mut self.positions, &mut self.colors, p, color);
        (self.positions.len() - 1) as u32
    }

    /// 加一条线段
    pub fn push_segment(&mut self, a: Vec3, b: Vec3, color: [f32; 4]) {
        let ia = self.push_point(a, color);
        let ib = self.push_point(b, color);
        self.segments.push([ia, ib]);
    }

    /// 加一条折线（`closed` 时首尾相连）；折点共用端点，接头处没有缝
    pub fn push_polyline(&mut self, points: &[Vec3], closed: bool, color: [f32; 4]) {
        if points.len() < 2 {
            return;
        }
        let first = self.positions.len() as u32;
        for &p in points {
            self.push_point(p, color);
        }
        let n = points.len() as u32;
        for i in 0..n - 1 {
            self.segments.push([first + i, first + i + 1]);
        }
        if closed && n > 2 {
            self.segments.push([first + n - 1, first]);
        }
    }

    /// 链式：加一条线段
    pub fn with_segment(mut self, a: Vec3, b: Vec3, color: [f32; 4]) -> Self {
        self.push_segment(a, b, color);
        self
    }

    /// 链式：加一条折线
    pub fn with_polyline(mut self, points: &[Vec3], closed: bool, color: [f32; 4]) -> Self {
        self.push_polyline(points, closed, color);
        self
    }

    /// 网格的轮廓线：只属于一个三角形的边（开口的边界），和两侧法线夹角超过 `crease_degrees` 的边（棱）。
    /// 光滑曲面内部的边不要，CAD 显示“带边的着色”用的就是这些线。位置相同的顶点算同一个点（按位置焊接）
    pub fn from_mesh_edges(mesh: &MeshData, crease_degrees: f32, color: [f32; 4]) -> Self {
        let cos_limit = crease_degrees.clamp(0.0, 180.0).to_radians().cos();
        // 按位置焊接：网格常把同一个角拆成好几个顶点（法线、UV 不同），接缝两边的顶点还会差最后一位小数，
        // 所以按模型大小的百万分之一取整后再比
        let size = (mesh.bounds.max - mesh.bounds.min).length().max(1e-6);
        let step = size * 1e-6;
        let mut welded: HashMap<[i64; 3], u32> = HashMap::new();
        let mut positions: Vec<Vec3> = Vec::new();
        let mut weld = |p: [f32; 3]| -> u32 {
            let key = p.map(|c| (f64::from(c) / f64::from(step)).round() as i64);
            *welded.entry(key).or_insert_with(|| {
                positions.push(Vec3::from(p));
                (positions.len() - 1) as u32
            })
        };
        let ids: Vec<u32> = mesh.vertices.iter().map(|v| weld(v.position)).collect();
        // 每条边记下挨着它的三角形的法线
        let mut edges: HashMap<(u32, u32), Vec<Vec3>> = HashMap::new();
        for tri in mesh.indices.as_chunks::<3>().0 {
            let (Some(&a), Some(&b), Some(&c)) = (ids.get(tri[0] as usize), ids.get(tri[1] as usize), ids.get(tri[2] as usize)) else {
                continue;
            };
            if a == b || b == c || c == a {
                continue;
            }
            let n = (positions[b as usize] - positions[a as usize]).cross(positions[c as usize] - positions[a as usize]).normalize_or_zero();
            for (u, v) in [(a, b), (b, c), (c, a)] {
                edges.entry((u.min(v), u.max(v))).or_default().push(n);
            }
        }
        let mut keys: Vec<_> = edges.keys().copied().collect();
        keys.sort_unstable();
        let mut set = Self::new();
        for key in keys {
            let normals = &edges[&key];
            let keep = match normals.as_slice() {
                [_] => true,
                [n0, n1] => n0.dot(*n1) < cos_limit,
                _ => true,
            };
            if keep {
                set.push_segment(positions[key.0 as usize], positions[key.1 as usize], color);
            }
        }
        set
    }

    /// 端点的包围盒
    pub fn bounds(&self) -> Aabb {
        let mut bounds = Aabb::EMPTY;
        for &p in &self.positions {
            bounds.include(p);
        }
        bounds
    }

    /// 下标越界的线段去掉、颜色表补齐或截掉（登记进场景时自动做）
    pub(crate) fn sanitized(mut self) -> Self {
        let n = self.positions.len() as u32;
        self.segments.retain(|s| s[0] < n && s[1] < n);
        if !self.colors.is_empty() {
            self.colors.resize(self.positions.len(), WHITE);
        }
        self
    }

    /// 传给 GPU 的每段数据：两个端点、两个颜色
    pub(crate) fn segment_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.segments.len() * SEGMENT_STRIDE as usize);
        for s in &self.segments {
            let (a, b) = (self.positions[s[0] as usize], self.positions[s[1] as usize]);
            let (ca, cb) = (self.color_at(s[0]), self.color_at(s[1]));
            for f in [a.x, a.y, a.z, b.x, b.y, b.z].into_iter().chain(ca).chain(cb) {
                out.extend_from_slice(&f.to_ne_bytes());
            }
        }
        out
    }

    fn color_at(&self, i: u32) -> [f32; 4] {
        self.colors.get(i as usize).copied().unwrap_or(WHITE)
    }
}

/// 一组点（局部坐标）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PointSet {
    /// 位置
    pub positions: Vec<Vec3>,
    /// 每个点的颜色（线性 RGBA）；空的时候都是白色
    pub colors: Vec<[f32; 4]>,
}

impl PointSet {
    /// 空的点集
    pub fn new() -> Self {
        Self::default()
    }

    /// 从位置建（都是白色）
    pub fn from_positions(positions: Vec<Vec3>) -> Self {
        Self { positions, colors: Vec::new() }
    }

    /// 加一个点
    pub fn push(&mut self, p: Vec3, color: [f32; 4]) {
        push_colored(&mut self.positions, &mut self.colors, p, color);
    }

    /// 链式：加一个点
    pub fn with_point(mut self, p: Vec3, color: [f32; 4]) -> Self {
        self.push(p, color);
        self
    }

    /// 包围盒
    pub fn bounds(&self) -> Aabb {
        let mut bounds = Aabb::EMPTY;
        for &p in &self.positions {
            bounds.include(p);
        }
        bounds
    }

    pub(crate) fn sanitized(mut self) -> Self {
        if !self.colors.is_empty() {
            self.colors.resize(self.positions.len(), WHITE);
        }
        self
    }

    /// 传给 GPU 的每点数据：位置、颜色
    pub(crate) fn point_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.positions.len() * POINT_STRIDE as usize);
        for (i, p) in self.positions.iter().enumerate() {
            let c = self.colors.get(i).copied().unwrap_or(WHITE);
            for f in [p.x, p.y, p.z].into_iter().chain(c) {
                out.extend_from_slice(&f.to_ne_bytes());
            }
        }
        out
    }
}

const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];

/// 加一个带颜色的点：一直都是白色时不存颜色表；第一次出现别的颜色时把之前的点补成白色
fn push_colored(positions: &mut Vec<Vec3>, colors: &mut Vec<[f32; 4]>, p: Vec3, color: [f32; 4]) {
    if !colors.is_empty() || color != WHITE {
        colors.resize(positions.len(), WHITE);
        colors.push(color);
    }
    positions.push(p);
}
/// 每段：两个端点（6 个浮点）+ 两个颜色（8 个浮点）
pub(crate) const SEGMENT_STRIDE: u64 = 56;
/// 每点：位置（3 个浮点）+ 颜色（4 个浮点）
pub(crate) const POINT_STRIDE: u64 = 28;

/// 线、点和别的物体前后遮挡的方式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DepthMode {
    /// 被前面的物体挡住（默认）
    #[default]
    Test,
    /// 总在最上面（选中的轮廓、标注、辅助线）
    OnTop,
}

/// 线的样式
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineStyle {
    /// 线宽（屏幕逻辑像素）
    pub width: f32,
    /// 颜色（乘在每个端点的颜色上，线性 RGBA）
    pub color: [f32; 4],
    /// 遮挡方式
    pub depth: DepthMode,
    /// 虚线：实线长、空白长（屏幕逻辑像素）；`None` 是实线
    pub dash: Option<[f32; 2]>,
    /// 测深度时往相机方向挪一点，免得和它所在的表面抢深度闪烁（贴在面上的边线要开）：挪的距离是到相机距离乘这个比例，
    /// 渲染器另外再加线宽一半（加一像素）对应世界长度的两倍，盖住线撑开到斜面上的部分。只影响深度测试，屏幕位置不变
    pub depth_bias: f32,
}

impl Default for LineStyle {
    fn default() -> Self {
        Self { width: 1.5, color: WHITE, depth: DepthMode::Test, dash: None, depth_bias: 2e-4 }
    }
}

impl LineStyle {
    /// 这么宽、这个颜色的实线
    pub fn new(width: f32, color: [f32; 4]) -> Self {
        Self { width, color, ..Self::default() }
    }

    /// 改成虚线
    pub fn dashed(mut self, on: f32, off: f32) -> Self {
        self.dash = Some([on.max(0.5), off.max(0.5)]);
        self
    }

    /// 总在最上面
    pub fn on_top(mut self) -> Self {
        self.depth = DepthMode::OnTop;
        self
    }
}

/// 点的样式
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointStyle {
    /// 直径（屏幕逻辑像素）
    pub size: f32,
    /// 颜色（乘在每个点的颜色上，线性 RGBA）
    pub color: [f32; 4],
    /// 圆点（否则是方点）
    pub round: bool,
    /// 遮挡方式
    pub depth: DepthMode,
}

impl Default for PointStyle {
    fn default() -> Self {
        Self { size: 6.0, color: WHITE, round: true, depth: DepthMode::Test }
    }
}

impl PointStyle {
    /// 这么大、这个颜色的圆点
    pub fn new(size: f32, color: [f32; 4]) -> Self {
        Self { size, color, ..Self::default() }
    }

    /// 总在最上面
    pub fn on_top(mut self) -> Self {
        self.depth = DepthMode::OnTop;
        self
    }
}
