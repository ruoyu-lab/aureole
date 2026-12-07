//! 碰撞与漫游（可选模块，特性 `collision`）：球体、胶囊体和场景网格的碰撞，贴墙滑动，漫游角色控制器，相机防穿墙。
//!
//! 全部建在场景的查询快照（[`SceneQuery`]，网格的包围盒层次结构）和相机的眼点约束上，核心不知道有碰撞这回事：
//! - [`SceneCollision`]：`intersect_sphere` / `intersect_capsule` 穿透检测，`move_and_slide_sphere` / `move_and_slide_capsule`
//!   贴墙滑动（大位移拆成小步防穿薄墙、墙角收敛、地面墙面顶棚分开判断）；对 [`Scene3D`] 和 [`SceneQuery`] 都能用，
//!   连续查好几次时先 `scene.query()` 取一份快照更省；
//! - [`CharacterController3D`]：重力、跳跃、坡度和自动迈台阶；
//! - [`OrbitCamera::with_collision`]：自由飞行时相机贴着墙面滑过去，不穿进模型。
//!
//! 隐藏的节点、`collidable == false` 的节点不参与。

use std::sync::Arc;

use crate::camera::{EyeCorrection, OrbitCamera};
use crate::math::{Aabb, Mat4, Ray, Vec3};
use crate::picking::ray_triangle;
use crate::scene::{NodeId, Scene3D, SceneQuery};

const SKIN_EPS: f32 = 1e-4;
const DEFAULT_MAX_SLOPE_RAD: f32 = 0.837_758_04; // 48°

/// 单次球体或胶囊体碰撞接触信息
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CollisionHit {
    /// 碰撞到的场景节点编号
    pub node: NodeId,
    /// 若碰撞到 GPU 实例化节点中的某个实例，则为实例下标
    pub instance: Option<usize>,
    /// 世界空间表面最近接触点
    pub point: Vec3,
    /// 从碰撞表面指向球体/胶囊体外部的单位推离法线
    pub normal: Vec3,
    /// 穿透深度（严格 `> 0.0`）
    pub penetration: f32,
}

/// 滑动碰撞求解结果（由 `move_and_slide_sphere` / `move_and_slide_capsule` / [`CharacterController3D::step`] 返回）
#[derive(Clone, Debug, PartialEq)]
pub struct SlideResult {
    /// 经过防穿透推离与切线滑动后的最终世界坐标（胶囊体为脚底中心坐标）
    pub position: Vec3,
    /// 沿全部接触平面投影消去法向分量后的剩余速度/位移方向
    pub velocity_remainder: Vec3,
    /// 是否踩在可行走地面/缓坡上（接触法线 `normal.y >= cos(max_slope)`）
    pub grounded: bool,
    /// 是否接触到侧墙或过陡斜坡
    pub hit_wall: bool,
    /// 是否顶到天花板或下方阻挡面（接触法线 `normal.y <= -0.7`）
    pub hit_ceiling: bool,
    /// 本次移动中收集到的代表性接触列表
    pub contacts: Vec<CollisionHit>,
}

/// 空间内点 `p` 到三角形 `(a, b, c)` 上的精确最近点（Voronoi 区域分治，零退化除零）
#[inline]
pub(crate) fn closest_point_on_triangle(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }

    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }

    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let denom = d1 - d3;
        let v = if denom.abs() > 1e-12 { d1 / denom } else { 0.0 };
        return a + ab * v;
    }

    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }

    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let denom = d2 - d6;
        let w = if denom.abs() > 1e-12 { d2 / denom } else { 0.0 };
        return a + ac * w;
    }

    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let denom = (d4 - d3) + (d5 - d6);
        let w = if denom.abs() > 1e-12 { (d4 - d3) / denom } else { 0.0 };
        return b + (c - b) * w;
    }

    let denom_sum = va + vb + vc;
    if denom_sum.abs() <= 1e-12 {
        return a;
    }
    let denom = 1.0 / denom_sum;
    let v = vb * denom;
    let w = vc * denom;
    a + ab * v + ac * w
}

/// 两条 3D 线段 `[p0, p1]` 与 `[q0, q1]` 之间的精确最近点对 `(c_p, c_q)`
#[inline]
fn closest_points_segments(p0: Vec3, p1: Vec3, q0: Vec3, q1: Vec3) -> (Vec3, Vec3) {
    let d1 = p1 - p0;
    let d2 = q1 - q0;
    let r = p0 - q0;
    let a = d1.length_squared();
    let e = d2.length_squared();
    let f = d2.dot(r);

    let (s, t) = if a <= 1e-12 && e <= 1e-12 {
        (0.0, 0.0)
    } else if a <= 1e-12 {
        (0.0, (f / e).clamp(0.0, 1.0))
    } else {
        let c = d1.dot(r);
        if e <= 1e-12 {
            ((-c / a).clamp(0.0, 1.0), 0.0)
        } else {
            let b = d1.dot(d2);
            let denom = a * e - b * b;
            let mut s = if denom.abs() > 1e-12 {
                ((b * f - c * e) / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut t = (b * s + f) / e;
            if t < 0.0 {
                t = 0.0;
                s = (-c / a).clamp(0.0, 1.0);
            } else if t > 1.0 {
                t = 1.0;
                s = ((b - c) / a).clamp(0.0, 1.0);
            }
            (s, t)
        }
    };
    (p0 + d1 * s, q0 + d2 * t)
}

/// 3D 线段 `[p0, p1]` 与三角形 `(a, b, c)` 之间的精确最近点对 `(seg_pt, tri_pt)`
#[inline]
fn closest_points_segment_triangle(p0: Vec3, p1: Vec3, a: Vec3, b: Vec3, c: Vec3) -> (Vec3, Vec3) {
    let seg_vec = p1 - p0;
    let seg_len = seg_vec.length();
    if seg_len <= 1e-7 {
        return (p0, closest_point_on_triangle(p0, a, b, c));
    }
    // 1. 若线段直接穿过三角形，则最近点重合（距离为 0）
    let ray = Ray { origin: p0, direction: seg_vec / seg_len };
    if let Some((t, _, _, _)) = ray_triangle(ray, a, b, c)
        && t <= seg_len
    {
        let hit = ray.at(t);
        return (hit, hit);
    }

    // 2. 比较线段两端点投影到三角形，以及线段到三角形三条边的最近点对
    let mut best_seg = p0;
    let mut best_tri = closest_point_on_triangle(p0, a, b, c);
    let mut best_d2 = (best_seg - best_tri).length_squared();

    let t1 = closest_point_on_triangle(p1, a, b, c);
    let d2 = (p1 - t1).length_squared();
    if d2 < best_d2 {
        best_d2 = d2;
        best_seg = p1;
        best_tri = t1;
    }

    for (e0, e1) in [(a, b), (b, c), (c, a)] {
        let (sp, tp) = closest_points_segments(p0, p1, e0, e1);
        let d2 = (sp - tp).length_squared();
        if d2 < best_d2 {
            best_d2 = d2;
            best_seg = sp;
            best_tri = tp;
        }
    }

    (best_seg, best_tri)
}

fn intersect_sphere_inner(view: &SceneQuery, center: Vec3, radius: f32) -> Option<CollisionHit> {
    if !radius.is_finite() || radius <= 1e-6 {
        return None;
    }
    let r2 = radius * radius;
    let world_query = Aabb::new(center - Vec3::splat(radius), center + Vec3::splat(radius));
    let mut best: Option<CollisionHit> = None;

    for node in view.nodes() {
        if !node.is_collidable() {
            continue;
        }
        let (id, world) = (node.id(), node.world());
        let Some(mesh) = view.mesh(node.mesh()) else { continue };
        let (data, bvh) = (mesh.data(), mesh.bvh());

        let verts = &data.vertices;
        let indices = &data.indices;

        let mut test_instance = |m: Mat4, inst_idx: Option<usize>| {
            if !data.bounds.transform(m).intersects(world_query) {
                return;
            }
            let Some(inv) = m.inverse() else { return };
            let local_query = world_query.transform(inv);
            bvh.query_aabb(local_query, |tri_i| {
                let base = (tri_i as usize) * 3;
                if base + 2 >= indices.len() {
                    return;
                }
                let a = m.transform_point3(Vec3::from(verts[indices[base] as usize].position));
                let b = m.transform_point3(Vec3::from(verts[indices[base + 1] as usize].position));
                let c = m.transform_point3(Vec3::from(verts[indices[base + 2] as usize].position));
                let cp = closest_point_on_triangle(center, a, b, c);
                let diff = center - cp;
                let d2 = diff.length_squared();
                if d2 < r2 {
                    let dist = d2.sqrt();
                    let pen = radius - dist;
                    if best.is_none_or(|b_hit| pen > b_hit.penetration) {
                        let normal = if dist > 1e-6 {
                            diff / dist
                        } else {
                            let fn_vec = (b - a).cross(c - a).normalize_or_zero();
                            if fn_vec.length_squared() > 0.5 { fn_vec } else { Vec3::Y }
                        };
                        best = Some(CollisionHit { node: id, instance: inst_idx, point: cp, normal, penetration: pen });
                    }
                }
            });
        };

        if node.instances().is_empty() {
            test_instance(world, None);
        } else {
            for (i, inst) in node.instances().iter().enumerate() {
                test_instance(world * inst.transform.to_mat4(), Some(i));
            }
        }
    }

    best
}

fn intersect_capsule_inner(view: &SceneQuery, p0: Vec3, p1: Vec3, radius: f32) -> Option<CollisionHit> {
    if !radius.is_finite() || radius <= 1e-6 {
        return None;
    }
    let r2 = radius * radius;
    let world_query = Aabb::new(p0.min(p1) - Vec3::splat(radius), p0.max(p1) + Vec3::splat(radius));
    let mid = (p0 + p1) * 0.5;
    let mut best: Option<CollisionHit> = None;

    for node in view.nodes() {
        if !node.is_collidable() {
            continue;
        }
        let (id, world) = (node.id(), node.world());
        let Some(mesh) = view.mesh(node.mesh()) else { continue };
        let (data, bvh) = (mesh.data(), mesh.bvh());

        let verts = &data.vertices;
        let indices = &data.indices;

        let mut test_instance = |m: Mat4, inst_idx: Option<usize>| {
            if !data.bounds.transform(m).intersects(world_query) {
                return;
            }
            let Some(inv) = m.inverse() else { return };
            let local_query = world_query.transform(inv);
            bvh.query_aabb(local_query, |tri_i| {
                let base = (tri_i as usize) * 3;
                if base + 2 >= indices.len() {
                    return;
                }
                let a = m.transform_point3(Vec3::from(verts[indices[base] as usize].position));
                let b = m.transform_point3(Vec3::from(verts[indices[base + 1] as usize].position));
                let c = m.transform_point3(Vec3::from(verts[indices[base + 2] as usize].position));
                let (seg_pt, tri_pt) = closest_points_segment_triangle(p0, p1, a, b, c);
                let diff = seg_pt - tri_pt;
                let d2 = diff.length_squared();
                if d2 < r2 {
                    let dist = d2.sqrt();
                    let pen = radius - dist;
                    if best.is_none_or(|b_hit| pen > b_hit.penetration) {
                        let normal = if dist > 1e-6 {
                            diff / dist
                        } else {
                            let mut fn_vec = (b - a).cross(c - a).normalize_or_zero();
                            if fn_vec.length_squared() <= 0.5 {
                                fn_vec = Vec3::Y;
                            } else if (mid - tri_pt).dot(fn_vec) < 0.0 {
                                fn_vec = -fn_vec;
                            }
                            fn_vec
                        };
                        best = Some(CollisionHit {
                            node: id,
                            instance: inst_idx,
                            point: tri_pt,
                            normal,
                            penetration: pen,
                        });
                    }
                }
            });
        };

        if node.instances().is_empty() {
            test_instance(world, None);
        } else {
            for (i, inst) in node.instances().iter().enumerate() {
                test_instance(world * inst.transform.to_mat4(), Some(i));
            }
        }
    }

    best
}

fn push_unique_contact(contacts: &mut Vec<CollisionHit>, hit: CollisionHit) {
    if contacts.len() >= 16 {
        return;
    }
    for existing in contacts.iter_mut() {
        if existing.node == hit.node && existing.instance == hit.instance && existing.normal.dot(hit.normal) > 0.96 {
            if hit.penetration > existing.penetration {
                *existing = hit;
            }
            return;
        }
    }
    contacts.push(hit);
}

fn record_contact_flags(
    hit: CollisionHit,
    min_ground_ny: f32,
    grounded: &mut bool,
    hit_wall: &mut bool,
    hit_ceiling: &mut bool,
    contacts: &mut Vec<CollisionHit>,
    vel_rem: &mut Vec3,
) {
    if hit.normal.y >= min_ground_ny {
        *grounded = true;
    } else if hit.normal.y <= -0.7 {
        *hit_ceiling = true;
    } else {
        *hit_wall = true;
    }
    let vn = vel_rem.dot(hit.normal);
    if vn < 0.0 {
        *vel_rem -= hit.normal * vn;
    }
    push_unique_contact(contacts, hit);
}

/// 和场景网格的碰撞（对 [`Scene3D`] 和它的查询快照 [`SceneQuery`] 都能用）
pub trait SceneCollision {
    /// 世界空间的球体 `(center, radius)` 和网格穿透了没有；有好几处接触时返回穿得最深的一处
    fn intersect_sphere(&self, center: Vec3, radius: f32) -> Option<CollisionHit>;

    /// 世界空间的胶囊体（轴线 `[p0, p1]`、半径 `radius`）和网格穿透了没有；有好几处接触时返回穿得最深的一处
    fn intersect_capsule(&self, p0: Vec3, p1: Vec3, radius: f32) -> Option<CollisionHit>;

    /// 把球体从 `origin` 移动 `displacement`，碰到墙面、地面、墙角时贴着滑过去，不穿墙。
    /// 大位移按 `radius * 0.45` 拆成小步（防穿薄墙）；`max_slides` 是每一小步最多推几次（推荐 `4`）
    fn move_and_slide_sphere(&self, origin: Vec3, displacement: Vec3, radius: f32, max_slides: u32) -> SlideResult;

    /// 把直立的胶囊体（脚底中心 `foot`、总高 `height`、半径 `radius`）移动 `displacement`，
    /// 按 `max_slope_rad` 分出能走的地面和墙，贴着碰到的面滑过去
    fn move_and_slide_capsule(&self, foot: Vec3, height: f32, radius: f32, displacement: Vec3, max_slope_rad: f32) -> SlideResult;
}

impl SceneCollision for SceneQuery {
    fn intersect_sphere(&self, center: Vec3, radius: f32) -> Option<CollisionHit> {
        intersect_sphere_inner(self, center, radius)
    }

    fn intersect_capsule(&self, p0: Vec3, p1: Vec3, radius: f32) -> Option<CollisionHit> {
        intersect_capsule_inner(self, p0, p1, radius)
    }

    fn move_and_slide_sphere(&self, origin: Vec3, displacement: Vec3, radius: f32, max_slides: u32) -> SlideResult {
        let radius = radius.max(1e-4);
        let max_iters = max_slides.clamp(1, 12);
        let min_ground_ny = DEFAULT_MAX_SLOPE_RAD.cos();

        let view = self;

        let mut pos = origin;
        let mut vel_rem = displacement;
        let mut grounded = false;
        let mut hit_wall = false;
        let mut hit_ceiling = false;
        let mut contacts = Vec::new();

        // 起点若已有轻微重叠先推离，确保初始状态无嵌墙
        for _ in 0..max_iters {
            let Some(hit) = intersect_sphere_inner(view, pos, radius) else { break };
            if hit.penetration <= 1e-5 {
                break;
            }
            pos += hit.normal * (hit.penetration + SKIN_EPS);
            record_contact_flags(hit, min_ground_ny, &mut grounded, &mut hit_wall, &mut hit_ceiling, &mut contacts, &mut vel_rem);
        }

        let total_len = displacement.length();
        if total_len > 1e-6 {
            let max_step = (radius * 0.45).max(0.02);
            let substeps = ((total_len / max_step).ceil() as usize).clamp(1, 16);
            let mut rem_step = displacement / (substeps as f32);

            for _ in 0..substeps {
                pos += rem_step;
                let mut prev_normal: Option<Vec3> = None;
                for _ in 0..max_iters {
                    let Some(hit) = intersect_sphere_inner(view, pos, radius) else { break };
                    if hit.penetration <= 1e-5 {
                        break;
                    }
                    pos += hit.normal * (hit.penetration + SKIN_EPS);
                    record_contact_flags(
                        hit,
                        min_ground_ny,
                        &mut grounded,
                        &mut hit_wall,
                        &mut hit_ceiling,
                        &mut contacts,
                        &mut vel_rem,
                    );
                    let vn = rem_step.dot(hit.normal);
                    if vn < 0.0 {
                        rem_step -= hit.normal * vn;
                    }
                    // 拐角双面接触时将剩余速度投影到交线方向，消除墙角抖动
                    if let Some(pn) = prev_normal {
                        let crease = pn.cross(hit.normal);
                        let c2 = crease.length_squared();
                        if c2 > 1e-5 && rem_step.dot(pn) < 0.0 {
                            let cdir = crease / c2.sqrt();
                            rem_step = cdir * rem_step.dot(cdir);
                        }
                    }
                    prev_normal = Some(hit.normal);
                }
            }
        }

        SlideResult { position: pos, velocity_remainder: vel_rem, grounded, hit_wall, hit_ceiling, contacts }
    }

    fn move_and_slide_capsule(
        &self,
        foot: Vec3,
        height: f32,
        radius: f32,
        displacement: Vec3,
        max_slope_rad: f32,
    ) -> SlideResult {
        let radius = radius.max(1e-4);
        let height = height.max(radius * 2.0);
        let min_ground_ny = max_slope_rad.clamp(0.05, std::f32::consts::FRAC_PI_2 - 0.02).cos();
        let seg_offsets = (Vec3::Y * radius, Vec3::Y * (height - radius));

        let view = self;

        let mut pos = foot;
        let mut vel_rem = displacement;
        let mut grounded = false;
        let mut hit_wall = false;
        let mut hit_ceiling = false;
        let mut contacts = Vec::new();

        for _ in 0..4 {
            let Some(hit) = intersect_capsule_inner(view, pos + seg_offsets.0, pos + seg_offsets.1, radius) else { break };
            if hit.penetration <= 1e-5 {
                break;
            }
            pos += hit.normal * (hit.penetration + SKIN_EPS);
            record_contact_flags(hit, min_ground_ny, &mut grounded, &mut hit_wall, &mut hit_ceiling, &mut contacts, &mut vel_rem);
        }

        let total_len = displacement.length();
        if total_len > 1e-6 {
            let max_step = (radius * 0.45).max(0.02);
            let substeps = ((total_len / max_step).ceil() as usize).clamp(1, 16);
            let mut rem_step = displacement / (substeps as f32);

            for _ in 0..substeps {
                pos += rem_step;
                let mut prev_normal: Option<Vec3> = None;
                for _ in 0..6 {
                    let Some(hit) = intersect_capsule_inner(view, pos + seg_offsets.0, pos + seg_offsets.1, radius) else {
                        break;
                    };
                    if hit.penetration <= 1e-5 {
                        break;
                    }
                    pos += hit.normal * (hit.penetration + SKIN_EPS);
                    record_contact_flags(
                        hit,
                        min_ground_ny,
                        &mut grounded,
                        &mut hit_wall,
                        &mut hit_ceiling,
                        &mut contacts,
                        &mut vel_rem,
                    );
                    let vn = rem_step.dot(hit.normal);
                    if vn < 0.0 {
                        rem_step -= hit.normal * vn;
                    }
                    if let Some(pn) = prev_normal {
                        let crease = pn.cross(hit.normal);
                        let c2 = crease.length_squared();
                        if c2 > 1e-5 && rem_step.dot(pn) < 0.0 {
                            let cdir = crease / c2.sqrt();
                            rem_step = cdir * rem_step.dot(cdir);
                        }
                    }
                    prev_normal = Some(hit.normal);
                }
            }
        }

        SlideResult { position: pos, velocity_remainder: vel_rem, grounded, hit_wall, hit_ceiling, contacts }
    }
}

/// 直接对场景用：每次调用取一份查询快照（场景没改时是同一份，不锁着场景算）
impl SceneCollision for Scene3D {
    fn intersect_sphere(&self, center: Vec3, radius: f32) -> Option<CollisionHit> {
        self.query().intersect_sphere(center, radius)
    }

    fn intersect_capsule(&self, p0: Vec3, p1: Vec3, radius: f32) -> Option<CollisionHit> {
        self.query().intersect_capsule(p0, p1, radius)
    }

    fn move_and_slide_sphere(&self, origin: Vec3, displacement: Vec3, radius: f32, max_slides: u32) -> SlideResult {
        self.query().move_and_slide_sphere(origin, displacement, radius, max_slides)
    }

    fn move_and_slide_capsule(&self, foot: Vec3, height: f32, radius: f32, displacement: Vec3, max_slope_rad: f32) -> SlideResult {
        self.query().move_and_slide_capsule(foot, height, radius, displacement, max_slope_rad)
    }
}

/// 相机防穿墙：自由飞行时眼点每一步都按半径 `radius` 的球体贴墙滑动
impl OrbitCamera {
    /// 自由飞行（[`crate::CameraMode::Fly`]）时不穿进 `scene` 里的模型：眼点当成半径 `radius` 的球，碰到墙面、地板贴着滑过去
    pub fn with_collision(self, scene: &Scene3D, radius: f32) -> Self {
        self.set_collision(scene, radius);
        self
    }

    /// 运行时开关相机防穿墙（`radius <= 0` 关掉）
    pub fn set_collision(&self, scene: &Scene3D, radius: f32) {
        if !radius.is_finite() || radius <= 0.0 {
            self.set_eye_constraint(None);
            return;
        }
        let scene = scene.clone();
        self.set_eye_constraint(Some(Arc::new(move |from: Vec3, to: Vec3| {
            let slide = scene.move_and_slide_sphere(from, to - from, radius, 4);
            EyeCorrection { position: slide.position, contact_normals: slide.contacts.iter().map(|c| c.normal).collect() }
        })));
    }
}

/// 零依赖无头三维漫游角色控制器（胶囊体防穿墙、重力、跳跃、斜坡行走与台阶自动迈步 Step-Up）。
///
/// 完全独立于 UI 与相机，可在 [`crate::Viewport3D::on_frame`] 120Hz 渲染回调或任意固定步长循环中调用 [`Self::step`]，
/// 将 `eye_position()` 同步给第一人称相机，或将 `position` 同步给第三人称角色节点。
#[derive(Clone, Debug, PartialEq)]
pub struct CharacterController3D {
    /// 胶囊体脚底中心的世界坐标
    pub position: Vec3,
    /// 当前世界空间速度（`y` 分量由重力与跳跃积分驱动）
    pub velocity: Vec3,
    /// 胶囊体半径（世界单位，默认 `0.35`）
    pub radius: f32,
    /// 胶囊体总高度（世界单位，默认 `1.75`）
    pub height: f32,
    /// 允许自动迈上的最大台阶高度（世界单位，默认 `0.35`；设为 `0.0` 关闭自动迈步）
    pub step_height: f32,
    /// 竖直向下重力加速度（世界单位/秒²，默认 `18.0`）
    pub gravity: f32,
    /// 允许稳定站立与行走的最大坡度（弧度，默认 `48°`）
    pub max_slope_rad: f32,
    /// 当前是否稳定站在地面上
    pub grounded: bool,
}

impl Default for CharacterController3D {
    fn default() -> Self {
        Self::new(Vec3::ZERO)
    }
}

impl CharacterController3D {
    /// 在给定脚底世界坐标处创建默认人体尺寸的漫游控制器（半径 `0.35`、高 `1.75`、迈步 `0.35`）
    pub fn new(foot_position: Vec3) -> Self {
        Self {
            position: foot_position,
            velocity: Vec3::ZERO,
            radius: 0.35,
            height: 1.75,
            step_height: 0.35,
            gravity: 18.0,
            max_slope_rad: DEFAULT_MAX_SLOPE_RAD,
            grounded: false,
        }
    }

    /// 配置胶囊体半径与总高度
    pub fn with_capsule(mut self, radius: f32, height: f32) -> Self {
        self.radius = radius.max(0.05);
        self.height = height.max(self.radius * 2.0);
        self
    }

    /// 配置台阶自动迈步高度（`0.0` 禁用）
    pub fn with_step_height(mut self, step_height: f32) -> Self {
        self.step_height = step_height.max(0.0);
        self
    }

    /// 配置重力加速度
    pub fn with_gravity(mut self, gravity: f32) -> Self {
        self.gravity = gravity.max(0.0);
        self
    }

    /// 返回第一人称眼点世界坐标（默认位于脚底上方 `88%` 身高处）
    pub fn eye_position(&self) -> Vec3 {
        self.position + Vec3::Y * (self.height * 0.88)
    }

    /// 推进一帧角色移动、防穿墙滑动、台阶自动迈步与重力/跳跃求解。
    ///
    /// - `wish_horizontal_vel`：期望的水平移动速度向量（`y` 分量自动忽略）；
    /// - `jump_impulse`：若当前站在地面上且 `> 0.0`，则赋予竖直向上的起跳初速度；
    /// - `dt`：时间步长（秒，内部自动钳制在 `[0.0, 0.1]` 防大卡顿穿模）。
    pub fn step(&mut self, scene: &Scene3D, wish_horizontal_vel: Vec3, jump_impulse: f32, dt: f32) -> SlideResult {
        // 这一步里查好几次：只取一份快照
        let scene = &*scene.query();
        let dt = dt.clamp(0.0, 0.1);
        let jumped = self.grounded && jump_impulse > 0.0;
        if jumped {
            self.velocity.y = jump_impulse;
            self.grounded = false;
        }
        self.velocity.y -= self.gravity * dt;

        let horiz_disp = Vec3::new(wish_horizontal_vel.x, 0.0, wish_horizontal_vel.z) * dt;
        let mut horiz_res = scene.move_and_slide_capsule(self.position, self.height, self.radius, horiz_disp, self.max_slope_rad);
        let mut stepped_up = false;

        // 贴地遇到矮台阶/门槛阻挡时，尝试“抬升 → 水平前移 → 严格竖直落回台阶面”自动平滑迈步
        if self.grounded && !jumped && self.step_height > 1e-3 && horiz_res.hit_wall && horiz_disp.length_squared() > 1e-8 {
            let flat_prog_normal = {
                let d = horiz_res.position - self.position;
                d.x * d.x + d.z * d.z
            };
            let up_res = scene.move_and_slide_capsule(
                self.position,
                self.height,
                self.radius,
                Vec3::Y * self.step_height,
                self.max_slope_rad,
            );
            let actual_up = (up_res.position.y - self.position.y).max(0.0);
            if actual_up > 1e-3 {
                let fwd_res = scene.move_and_slide_capsule(
                    up_res.position,
                    self.height,
                    self.radius,
                    horiz_disp,
                    self.max_slope_rad,
                );
                let flat_prog_step = {
                    let d = fwd_res.position - self.position;
                    d.x * d.x + d.z * d.z
                };
                if flat_prog_step > flat_prog_normal + 1e-5 {
                    // 严格锁定 (x, z) 竖直二分落点，避免胶囊体底球面在台阶棱边被侧推滑回低处
                    let seg_lo = Vec3::Y * self.radius;
                    let seg_hi = Vec3::Y * (self.height - self.radius).max(self.radius);
                    let mut lo = self.position.y;
                    let mut hi = fwd_res.position.y;
                    let base_xz = Vec3::new(fwd_res.position.x, 0.0, fwd_res.position.z);
                    let blocked_at_lo = scene
                        .intersect_capsule(base_xz + Vec3::Y * lo + seg_lo, base_xz + Vec3::Y * lo + seg_hi, self.radius)
                        .is_some();
                    if blocked_at_lo {
                        for _ in 0..10 {
                            let mid = 0.5 * (lo + hi);
                            let p = base_xz + Vec3::Y * mid;
                            if scene.intersect_capsule(p + seg_lo, p + seg_hi, self.radius).is_some() {
                                lo = mid;
                            } else {
                                hi = mid;
                            }
                        }
                        let landed = base_xz + Vec3::Y * hi;
                        // 向前一个半径处探针确认目标确实是高度 <= step_height 的可行走平顶而非过陡尖棱
                        let hdir = horiz_disp.normalize_or_zero();
                        let probe_fwd = scene.move_and_slide_capsule(
                            up_res.position,
                            self.height,
                            self.radius,
                            hdir * (self.radius + 0.06),
                            self.max_slope_rad,
                        );
                        let probe_xz = Vec3::new(probe_fwd.position.x, 0.0, probe_fwd.position.z);
                        let mut p_lo = self.position.y;
                        let mut p_hi = probe_fwd.position.y;
                        for _ in 0..10 {
                            let mid = 0.5 * (p_lo + p_hi);
                            let p = probe_xz + Vec3::Y * mid;
                            if scene.intersect_capsule(p + seg_lo, p + seg_hi, self.radius).is_some() {
                                p_lo = mid;
                            } else {
                                p_hi = mid;
                            }
                        }
                        let min_ground_ny = self.max_slope_rad.cos();
                        let probe_hit = scene.intersect_capsule(
                            probe_xz + Vec3::Y * (p_hi - 0.015) + seg_lo,
                            probe_xz + Vec3::Y * (p_hi - 0.015) + seg_hi,
                            self.radius,
                        );
                        let walkable_top = probe_hit.is_some_and(|h| h.normal.y >= min_ground_ny)
                            && p_hi > self.position.y + 1e-3
                            && p_hi <= self.position.y + self.step_height + 0.03;
                        if walkable_top && hi > self.position.y + 1e-3 && hi <= self.position.y + self.step_height + 0.03 {
                            horiz_res.position = landed;
                            horiz_res.grounded = true;
                            horiz_res.hit_wall = false;
                            stepped_up = true;
                        }
                    }
                }
            }
        }

        // 竖直位移：贴地且未起跳时附加微小向下贴地探测，沿下坡行走不腾空抖动
        let snap_down = if self.grounded && !jumped && !stepped_up && self.velocity.y <= 0.0 { -0.02 } else { 0.0 };
        let vert_disp = if stepped_up && self.velocity.y <= 0.0 {
            Vec3::ZERO
        } else {
            Vec3::Y * (self.velocity.y * dt + snap_down)
        };
        let vert_res = scene.move_and_slide_capsule(horiz_res.position, self.height, self.radius, vert_disp, self.max_slope_rad);

        let grounded = stepped_up || vert_res.grounded || (horiz_res.grounded && self.velocity.y <= 0.0 && !jumped);
        let hit_ceiling = vert_res.hit_ceiling || horiz_res.hit_ceiling;
        let hit_wall = horiz_res.hit_wall || vert_res.hit_wall;

        if grounded && self.velocity.y < 0.0 {
            self.velocity.y = 0.0;
        }
        if hit_ceiling && self.velocity.y > 0.0 {
            self.velocity.y = 0.0;
        }
        let actual_horiz = if dt > 1e-6 {
            let d = vert_res.position - self.position;
            Vec3::new(d.x / dt, self.velocity.y, d.z / dt)
        } else {
            self.velocity
        };
        self.position = vert_res.position;
        self.velocity.x = actual_horiz.x;
        self.velocity.z = actual_horiz.z;
        self.grounded = grounded;

        let mut contacts = horiz_res.contacts;
        for c in vert_res.contacts {
            push_unique_contact(&mut contacts, c);
        }

        SlideResult {
            position: self.position,
            velocity_remainder: self.velocity,
            grounded,
            hit_wall,
            hit_ceiling,
            contacts,
        }
    }
}
