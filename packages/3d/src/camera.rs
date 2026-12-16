//! 三维相机与无头阻尼控制器（透视/正交、轨道旋转/平移/缩放、预设视角、屏幕↔世界射线）。

use std::sync::{Arc, Mutex};

use crate::math::{Aabb, DVec3, Mat4, Ray, Vec2, Vec3};
use crate::{FrameClock, FrameTime, ViewportWake};

/// 眼点约束：给出这一步从哪（第一个参数）移到哪（第二个），返回实际落脚的位置和碰到的面
pub type EyeConstraint = Arc<dyn Fn(Vec3, Vec3) -> EyeCorrection + Send + Sync>;

/// 眼点约束的回答
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EyeCorrection {
    /// 实际落脚的位置
    pub position: Vec3,
    /// 碰到的面的法线（之后的移动会去掉朝着这些面的部分）
    pub contact_normals: Vec<Vec3>,
}

/// 相机投影方式
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum Projection3D {
    /// 透视投影（采用 Reversed-Z 无限远平面，彻底消除大场景深度闪烁）
    Perspective {
        /// 垂直视场角（弧度），默认 42°
        fov_y: f32,
        /// 近裁剪面距离，默认 `0.05`
        near: f32,
    },
    /// 正交投影（专业建模/三视图刚需，采用 Reversed-Z 深度映射）
    Orthographic {
        /// 视口垂直半高（世界单位）
        half_height: f32,
        /// 近裁剪面
        near: f32,
        /// 远裁剪面
        far: f32,
    },
}

impl Default for Projection3D {
    fn default() -> Self {
        Self::Perspective { fov_y: 42.0_f32.to_radians(), near: 0.05 }
    }
}

/// 渲染一帧所需的只读相机快照
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera3D {
    /// 相机世界坐标
    pub position: Vec3,
    /// 注视目标世界坐标
    pub target: Vec3,
    /// 上方向（通常为 `+Y`）
    pub up: Vec3,
    /// 投影方式
    pub projection: Projection3D,
}

impl Default for Camera3D {
    fn default() -> Self {
        Self {
            position: Vec3::new(3.6, 2.5, 4.4),
            target: Vec3::new(0.0, 0.5, 0.0),
            up: Vec3::Y,
            projection: Projection3D::default(),
        }
    }
}

impl Camera3D {
    /// 计算右手观察矩阵
    pub fn view_matrix(&self) -> Mat4 {
        Mat4::look_at_rh(self.position, self.target, self.up)
    }

    /// 计算给定宽高比下的 Reversed-Z 投影矩阵
    pub fn projection_matrix(&self, aspect: f32) -> Mat4 {
        let aspect = aspect.max(1e-4);
        match self.projection {
            Projection3D::Perspective { fov_y, near } => Mat4::perspective_infinite_reverse_rh(fov_y, aspect, near),
            Projection3D::Orthographic { half_height, near, far } => {
                let h = half_height.max(1e-4);
                let w = h * aspect;
                Mat4::orthographic_reverse_rh(-w, w, -h, h, near, far)
            }
        }
    }

    /// 组合 `projection * view`
    pub fn view_projection(&self, aspect: f32) -> Mat4 {
        self.projection_matrix(aspect) * self.view_matrix()
    }

    /// 把逻辑视口坐标（左上为 `(0, 0)`）转换为世界空间射线，供精确拾取与 Gizmo 交互使用
    pub fn screen_to_ray(&self, screen: Vec2, viewport_size: [f32; 2]) -> Ray {
        let w = viewport_size[0].max(1.0);
        let h = viewport_size[1].max(1.0);
        let aspect = w / h;
        let ndc_x = (screen.x / w) * 2.0 - 1.0;
        let ndc_y = 1.0 - (screen.y / h) * 2.0;

        let inv_vp = self.view_projection(aspect).inverse().unwrap_or(Mat4::IDENTITY);
        // Reversed-Z: 近平面 z = 1.0，较远点 z = 0.5
        let p_near = inv_vp.project_point3(Vec3::new(ndc_x, ndc_y, 1.0));
        let p_far = inv_vp.project_point3(Vec3::new(ndc_x, ndc_y, 0.5));
        Ray::new(p_near, p_far - p_near)
    }

    /// 把世界坐标投影到视口逻辑像素坐标；若位于相机背面则返回 `None`
    pub fn world_to_screen(&self, world: Vec3, viewport_size: [f32; 2]) -> Option<Vec2> {
        let w = viewport_size[0].max(1.0);
        let h = viewport_size[1].max(1.0);
        let clip = self.view_projection(w / h).mul_vec4(world.extend(1.0));
        if clip.w <= 1e-6 {
            return None;
        }
        let ndc = clip.xyz() / clip.w;
        // Reversed-Z 下有效深度范围在 (0, 1]
        if ndc.z <= 0.0 || ndc.z > 1.0 {
            return None;
        }
        Some(Vec2::new((ndc.x * 0.5 + 0.5) * w, (0.5 - ndc.y * 0.5) * h))
    }
}

/// 预设工程视角（适合多视口与一键切换）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ViewPreset {
    /// 透视 3/4 视图
    Perspective,
    /// 正视图（+Z 看向原点）
    Front,
    /// 右视图（+X 看向原点）
    Right,
    /// 顶视图（+Y 俯视）
    Top,
    /// 等轴测视图
    Isometric,
}

/// 相机操控模式（轨道围绕 / 第一人称自由飞行）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CameraMode {
    /// 阻尼轨道模式（左键围绕目标旋转，右键/中键/Shift+左键平移，滚轮缩放）
    #[default]
    Orbit,
    /// 自由飞行模式（鼠标环视，WASD 前后左右，Q/E 升降，Shift 加速，零视角跳变无缝切换）
    Fly,
}

#[derive(Clone)]
struct OrbitState {
    clock: FrameClock,
    mode: CameraMode,
    target: Vec3,
    desired_target: Vec3,
    yaw: f32,
    desired_yaw: f32,
    pitch: f32,
    desired_pitch: f32,
    distance: f32,
    desired_distance: f32,
    min_distance: f32,
    max_distance: f32,
    damping: f32,
    orthographic: bool,
    fov_y: f32,
    near: f32,
    fly_speed: f32,
    fly_input: [f32; 3],
    fly_boost: bool,
    constraint: Option<EyeConstraint>,
    /// 相机坐标相对的场景原点（见 [`OrbitCamera::follow_origin`]）；第一次跟之前是 `None`：新建的相机的坐标本来就在场景当前的原点附近
    origin: Option<DVec3>,
    revision: u64,
}

impl OrbitState {
    fn is_settling(&self) -> bool {
        let fly_moving = self.mode == CameraMode::Fly
            && (self.fly_input[0].abs() > 1e-4 || self.fly_input[1].abs() > 1e-4 || self.fly_input[2].abs() > 1e-4);
        fly_moving
            || (self.yaw - self.desired_yaw).abs() > 1e-4
            || (self.pitch - self.desired_pitch).abs() > 1e-4
            || (self.distance - self.desired_distance).abs() > 1e-4
            || (self.target - self.desired_target).length_squared() > 1e-8
    }

    fn snap(&mut self) {
        self.yaw = self.desired_yaw;
        self.pitch = self.desired_pitch;
        self.distance = self.desired_distance;
        self.target = self.desired_target;
    }

    fn forward_from_angles(yaw: f32, pitch: f32) -> Vec3 {
        let cp = pitch.cos();
        let sp = pitch.sin();
        let cy = yaw.cos();
        let sy = yaw.sin();
        Vec3::new(-sy * cp, -sp, -cy * cp).normalize_or_zero()
    }

    fn camera(&self) -> Camera3D {
        let cp = self.pitch.cos();
        let sp = self.pitch.sin();
        let cy = self.yaw.cos();
        let sy = self.yaw.sin();
        let offset = Vec3::new(sy * cp, sp, cy * cp) * self.distance;
        let projection = if self.orthographic {
            let half_h = self.distance * (self.fov_y * 0.5).tan();
            Projection3D::Orthographic { half_height: half_h, near: -self.distance * 10.0, far: self.distance * 20.0 }
        } else {
            Projection3D::Perspective { fov_y: self.fov_y, near: self.near }
        };
        Camera3D { position: self.target + offset, target: self.target, up: Vec3::Y, projection }
    }
}

/// 带惯性阻尼的无头轨道相机控制器（`Clone + Send + Sync`）：
/// 既可交给 [`crate::viewport_3d`] 自动接管拖拽/右键平移/滚轮缩放，也可在业务代码或多视口中直接编程控制。
/// 修改视角时使用该相机的所有视口会自动重画，平滑过渡期间持续出帧。
#[derive(Clone)]
pub struct OrbitCamera {
    inner: Arc<Mutex<OrbitState>>,
    pub(crate) viewports: ViewportWake,
}

impl std::fmt::Debug for OrbitCamera {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let cam = self.snapshot();
        f.debug_struct("OrbitCamera").field("position", &cam.position).field("target", &cam.target).finish()
    }
}

impl Default for OrbitCamera {
    fn default() -> Self {
        Self::new()
    }
}

impl OrbitCamera {
    /// 创建默认 3/4 视角阻尼轨道相机
    pub fn new() -> Self {
        let yaw = 0.62_f32;
        let pitch = 0.38_f32;
        let distance = 5.4_f32;
        let target = Vec3::new(0.0, 0.55, 0.0);
        Self {
            viewports: ViewportWake::default(),
            inner: Arc::new(Mutex::new(OrbitState {
                clock: FrameClock::default(),
                mode: CameraMode::Orbit,
                target,
                desired_target: target,
                yaw,
                desired_yaw: yaw,
                pitch,
                desired_pitch: pitch,
                distance,
                desired_distance: distance,
                min_distance: 0.6,
                max_distance: 120.0,
                damping: 16.0,
                orthographic: false,
                fov_y: 42.0_f32.to_radians(),
                near: 0.05,
                fly_speed: 6.5,
                fly_input: [0.0; 3],
                fly_boost: false,
                constraint: None,
                origin: None,
                revision: 1,
            })),
        }
    }

    // 同时比较当前姿态和目标姿态。直接定位能中断滑行，重复写入同一目标不应反复叫醒视口。
    fn update(&self, change: impl FnOnce(&mut OrbitState)) {
        let state = |s: &OrbitState| {
            (
                (s.target, s.yaw, s.pitch, s.distance),
                (s.desired_target, s.desired_yaw, s.desired_pitch, s.desired_distance),
                s.mode,
                s.orthographic,
                s.fly_input,
                s.fly_boost,
            )
        };
        let mut s = crate::lock(&self.inner);
        let moving = s.is_settling();
        let before = state(&s);
        change(&mut s);
        if before == state(&s) {
            return;
        }
        s.revision += 1;
        let settling = s.is_settling();
        if settling && !moving {
            s.clock.restart();
        }
        drop(s);
        self.viewports.wake(settling);
    }

    /// 立即定位初始球坐标视角（无过渡，适合初始化场景构图）
    pub fn with_orbit(self, target: Vec3, yaw: f32, pitch: f32, distance: f32) -> Self {
        self.set_orbit(target, yaw, pitch, distance);
        self
    }

    /// 立即摆到这个球坐标视角（没有过渡，挂着它的视口跟着重画）：转台、序列帧出图时每帧摆一次
    pub fn set_orbit(&self, target: Vec3, yaw: f32, pitch: f32, distance: f32) {
        self.update(|s| {
            s.desired_target = target;
            s.desired_yaw = yaw;
            s.desired_pitch = pitch.clamp(-1.52, 1.52);
            s.desired_distance = distance.clamp(s.min_distance, s.max_distance);
            s.snap();
        });
    }

    /// 设置缩放距离上下限
    pub fn with_distance_limits(self, min: f32, max: f32) -> Self {
        self.update(|s| {
            s.min_distance = min.max(0.05);
            s.max_distance = max.max(s.min_distance);
            s.desired_distance = s.desired_distance.clamp(s.min_distance, s.max_distance);
            s.distance = s.distance.clamp(s.min_distance, s.max_distance);
        });
        self
    }

    /// 设置指数阻尼平滑系数（默认 `16.0`，越大越跟手，越小越柔和滑行）
    pub fn with_damping(self, damping: f32) -> Self {
        crate::lock(&self.inner).damping = damping.clamp(2.0, 60.0);
        self
    }

    /// 场景原点挪了（[`crate::Scene3D::set_origin`]）时相机跟着挪，看到的画面不变。视口每帧自动调；
    /// 同一个相机挂在几个视口上也只挪一次（记着自己相对哪个原点）
    pub fn follow_origin(&self, origin: DVec3) {
        let mut s = crate::lock(&self.inner);
        match s.origin.replace(origin) {
            // 第一次：相机的坐标本来就相对这个原点，不挪
            None => {}
            Some(old) if old == origin => {}
            Some(old) => {
                let shift = (origin - old).as_vec3();
                s.target -= shift;
                s.desired_target -= shift;
                s.revision += 1;
                let settling = s.is_settling();
                drop(s);
                self.viewports.wake(settling);
            }
        }
    }

    /// 相机坐标相对的场景原点（还没挂到视口上时是原点 0）
    pub fn origin(&self) -> DVec3 {
        crate::lock(&self.inner).origin.unwrap_or(DVec3::ZERO)
    }

    /// 给眼点加一个约束：自由飞行时眼点每次移动都先问它（从哪到哪），按它给的位置落脚。
    /// 碰撞漫游（可选模块 `collision` 的 [`OrbitCamera::with_collision`]）就是用它做的；传 `None` 去掉
    pub fn set_eye_constraint(&self, constraint: Option<EyeConstraint>) {
        let mut s = crate::lock(&self.inner);
        let old = std::mem::replace(&mut s.constraint, constraint);
        s.revision += 1;
        drop(s);
        drop(old);
    }

    /// 切换轨道 / 自由飞行模式（保持当前眼点与朝向完全不变，零跳变）
    pub fn set_mode(&self, mode: CameraMode) {
        self.update(|s| {
            if s.mode != mode {
                s.mode = mode;
                if mode == CameraMode::Fly {
                    s.orthographic = false;
                } else {
                    s.fly_input = [0.0; 3];
                    s.fly_boost = false;
                }
            }
        });
    }

    /// 读取当前操控模式
    pub fn mode(&self) -> CameraMode {
        crate::lock(&self.inner).mode
    }

    /// 设置自由飞行基础移动速度（世界单位/秒，默认 `6.5`）
    pub fn set_fly_speed(&self, speed: f32) {
        crate::lock(&self.inner).fly_speed = speed.clamp(0.5, 120.0);
    }

    /// 自由飞行视角环视（绕当前眼点原地旋转视线，`delta_yaw` / `delta_pitch` 为弧度增量）
    pub fn fly_look(&self, delta_yaw: f32, delta_pitch: f32) {
        self.update(|s| {
            if delta_yaw == 0.0 && delta_pitch == 0.0 {
                return;
            }
            let old_forward = OrbitState::forward_from_angles(s.desired_yaw, s.desired_pitch);
            let eye = s.desired_target - old_forward * s.desired_distance;
            s.desired_yaw += delta_yaw;
            s.desired_pitch = (s.desired_pitch + delta_pitch).clamp(-1.48, 1.48);
            let new_forward = OrbitState::forward_from_angles(s.desired_yaw, s.desired_pitch);
            s.desired_target = eye + new_forward * s.desired_distance;
        });
    }

    /// 沿自由飞行当前视线前后 / 左右 / 世界竖直方向即时位移一段距离
    pub fn fly_move(&self, forward_dist: f32, right_dist: f32, up_dist: f32) {
        self.update(|s| {
            let fwd = OrbitState::forward_from_angles(s.desired_yaw, s.desired_pitch);
            let right = fwd.cross(Vec3::Y).normalize_or_zero();
            let delta = fwd * forward_dist + right * right_dist + Vec3::Y * up_dist;
            s.desired_target += delta;
        });
    }

    /// 设置自由飞行连续方向输入（供 WASD / Q / E 键盘按住时按 120Hz 自动飞行）
    pub fn set_fly_input(&self, forward: f32, right: f32, up: f32, boost: bool) {
        self.update(|s| {
            s.fly_input = [forward.clamp(-1.0, 1.0), right.clamp(-1.0, 1.0), up.clamp(-1.0, 1.0)];
            s.fly_boost = boost;
        });
    }

    /// 切换透视 / 正交投影
    pub fn set_orthographic(&self, ortho: bool) {
        self.update(|s| {
            s.orthographic = ortho;
        });
    }

    /// 当前是否为正交投影
    pub fn is_orthographic(&self) -> bool {
        crate::lock(&self.inner).orthographic
    }

    /// 旋转轨道（`delta_yaw` / `delta_pitch` 为弧度增量）
    pub fn orbit(&self, delta_yaw: f32, delta_pitch: f32) {
        self.update(|s| {
            s.desired_yaw += delta_yaw;
            s.desired_pitch = (s.desired_pitch + delta_pitch).clamp(-1.52, 1.52);
        });
    }

    /// 沿相机屏幕平面平移目标点（`dx` / `dy` 为归一化像素或逻辑像素增量）
    pub fn pan(&self, dx: f32, dy: f32) {
        self.update(|s| {
            let cam = s.camera();
            let forward = (cam.target - cam.position).normalize_or_zero();
            let right = forward.cross(Vec3::Y).normalize_or_zero();
            let up = right.cross(forward).normalize_or_zero();
            let scale = s.distance * 0.0018;
            s.desired_target += (-right * dx + up * dy) * scale;
        });
    }

    /// 指数缩放相机距离（`delta > 0` 拉远，`< 0` 拉近）
    pub fn zoom(&self, delta: f32) {
        self.update(|s| {
            let factor = (1.0 + delta * 0.12).clamp(0.5, 2.0);
            s.desired_distance = (s.desired_distance * factor).clamp(s.min_distance, s.max_distance);
        });
    }

    /// 平滑切换预设视角（正视/顶视/右视/等轴测/透视）
    pub fn set_preset(&self, preset: ViewPreset) {
        self.update(|s| {
            match preset {
                ViewPreset::Perspective => {
                    s.orthographic = false;
                    s.desired_yaw = 0.62;
                    s.desired_pitch = 0.38;
                }
                ViewPreset::Front => {
                    s.orthographic = true;
                    s.desired_yaw = 0.0;
                    s.desired_pitch = 0.0;
                }
                ViewPreset::Right => {
                    s.orthographic = true;
                    s.desired_yaw = std::f32::consts::FRAC_PI_2;
                    s.desired_pitch = 0.0;
                }
                ViewPreset::Top => {
                    s.orthographic = true;
                    s.desired_yaw = 0.0;
                    s.desired_pitch = 1.50;
                }
                ViewPreset::Isometric => {
                    s.orthographic = true;
                    s.desired_yaw = std::f32::consts::FRAC_PI_4;
                    s.desired_pitch = 0.615_479_7; // atan(1/sqrt(2))
                }
            }
        });
    }

    /// 平滑把相机对准给定包围盒，让整个物体自然落在视口中心
    pub fn focus_bounds(&self, bounds: Aabb) {
        if bounds.is_empty() {
            return;
        }
        self.update(|s| {
            let sphere = bounds.bounding_sphere();
            let r = sphere.radius.max(0.25);
            let dist = (r / (s.fov_y * 0.5).sin()) * 1.15;
            s.desired_target = sphere.center;
            s.desired_distance = dist.clamp(s.min_distance, s.max_distance);
        });
    }

    /// 推进一帧阻尼滑行与自由飞行位移；相机变了（或还在滑行）时返回 `true`。
    /// 自由飞行时眼点动了、又有约束（[`Self::set_eye_constraint`]）时，按约束给的位置落脚，贴着约束面滑过去
    pub fn advance(&self, dt: f32) -> bool {
        self.advance_frame(FrameTime {
            elapsed: std::time::Duration::ZERO,
            delta_seconds: dt,
            live: false,
        })
    }

    pub(crate) fn advance_frame(&self, frame: FrameTime) -> bool {
        let (mut moved, sweep) = self.advance_inner(frame);
        if let Some((old_eye, new_eye, constraint)) = sweep {
            // 约束可能要查场景：不拿着相机的锁调它
            let correction = constraint(old_eye, new_eye);
            let corr = correction.position - new_eye;
            if corr.length_squared() > 1e-10 || !correction.contact_normals.is_empty() {
                let mut s = crate::lock(&self.inner);
                s.target += corr;
                s.desired_target += corr;
                // 剩下还要追的位移去掉朝着接触面的那部分，不然下一帧又往墙里推
                let mut remaining = s.desired_target - s.target;
                for n in &correction.contact_normals {
                    let into = remaining.dot(*n);
                    if into < 0.0 {
                        remaining -= *n * into;
                    }
                }
                s.desired_target = s.target + remaining;
                s.revision += 1;
                moved = true;
            }
        }
        if moved && !frame.live {
            self.viewports.wake(self.is_settling());
        }
        moved
    }

    fn advance_inner(&self, frame: FrameTime) -> (bool, Option<(Vec3, Vec3, EyeConstraint)>) {
        let mut s = crate::lock(&self.inner);
        let Some(dt) = s.clock.step(frame, &self.viewports) else { return (false, None) };
        let dt = dt.clamp(0.0, 0.1);
        if dt == 0.0 {
            return (s.is_settling(), None);
        }
        let old_eye = s.camera().position;
        let constraint = s.constraint.clone();
        let is_fly = s.mode == CameraMode::Fly;
        let mut moved = false;
        if is_fly
            && dt > 0.0
            && (s.fly_input[0].abs() > 1e-4 || s.fly_input[1].abs() > 1e-4 || s.fly_input[2].abs() > 1e-4)
        {
            let speed = s.fly_speed * if s.fly_boost { 2.4 } else { 1.0 };
            let fwd = OrbitState::forward_from_angles(s.desired_yaw, s.desired_pitch);
            let right = fwd.cross(Vec3::Y).normalize_or_zero();
            let dir = fwd * s.fly_input[0] + right * s.fly_input[1] + Vec3::Y * s.fly_input[2];
            let step = if dir.length_squared() > 1.0 { dir.normalize_or_zero() } else { dir };
            s.desired_target += step * (speed * dt);
            s.revision += 1;
            moved = true;
        }
        if !s.is_settling() {
            return (moved, None);
        }
        let alpha = -(-s.damping * dt).exp_m1();
        // 大坐标下，最后几步可能小于当前值的浮点分辨率，阻尼会停在目标旁边一直要帧。
        let approach = |current: f32, goal: f32| {
            let next = current + (goal - current) * alpha;
            if next != current || current == goal {
                next
            } else if current < goal {
                current.next_up()
            } else {
                current.next_down()
            }
        };
        s.yaw = approach(s.yaw, s.desired_yaw);
        s.pitch = approach(s.pitch, s.desired_pitch);
        s.distance = approach(s.distance, s.desired_distance);
        s.target = Vec3::new(
            approach(s.target.x, s.desired_target.x),
            approach(s.target.y, s.desired_target.y),
            approach(s.target.z, s.desired_target.z),
        );
        if !s.is_settling() {
            s.snap();
        }
        s.revision += 1;
        let new_eye = s.camera().position;
        let sweep = constraint.filter(|_| is_fly && (new_eye - old_eye).length_squared() > 1e-10).map(|c| (old_eye, new_eye, c));
        (true, sweep)
    }

    /// 当前是否仍在阻尼滑行中（供视口决定保持 120Hz 还是进入零功耗休眠）
    pub fn is_settling(&self) -> bool {
        crate::lock(&self.inner).is_settling()
    }

    /// 相机状态单调版本号
    pub fn revision(&self) -> u64 {
        crate::lock(&self.inner).revision
    }

    /// 读取当前 [`Camera3D`] 只读快照
    pub fn snapshot(&self) -> Camera3D {
        crate::lock(&self.inner).camera()
    }
}
