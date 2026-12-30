//! 直角坐标图的动画：系列的双向显现 / 收起、数据形变与图例强调，以及悬停准星的滑移。

use super::*;

impl ChartScene {
    /// 驱动底层数据的显现 / 收起（显示：左→右，关闭：右→左）、数据形变与图例悬停柔化。
    ///
    /// 严格不订阅 hover 与 cursor_x，确保指针扫过图表时底层数据画布始终 0 重绘。
    pub(super) fn watch_data(&self) {
        let scene = self.clone();
        effect(move || {
            let state = scene.state;
            let spec = &scene.spec;
            let series = (scene.source)();
            let visible = state.visibility_vec(series.len());
            let emphasized = state.emphasized_series();
            let zoom = state.zoom();
            let total_pts: usize = series.iter().map(|s| s.points.len()).sum();
            let allow_morph = scene.data_loop.is_enabled() && total_pts <= MAX_MORPH_POINTS;
            let now = clock_secs();
            let norms = if allow_morph {
                compute_target_norms(&series, &visible, &spec.x_axis, &spec.y_left, spec.y_right.as_ref(), spec.horizontal, zoom)
            } else {
                Vec::new()
            };
            let target = DataTarget { visible: &visible, alpha: emphasis_alpha(&series, emphasized), norms, zoom, allow_morph };
            let need_run = scene.data_anim.borrow_mut().retarget(target, now, &scene.data_loop);
            if need_run {
                kick_data_loop(&scene.data_anim, &scene.data_loop);
            }
        });
    }

    /// 上屏：当前可见的系列从左侧画到右侧。
    pub(super) fn mount(&self) {
        let Self { state, data_anim, data_loop, .. } = self;
        let mut st = data_anim.borrow_mut();
        if st.mounted {
            return;
        }
        st.mounted = true;
        if !data_loop.is_enabled() {
            return;
        }
        let now = clock_secs();
        if !data_loop.is_running() {
            st.last_time = now;
        }
        let mut any_visible = false;
        let n = st.reveals.len();
        let vis = untracked(|| state.visibility_vec(n));
        for (i, tr) in st.reveals.iter_mut().enumerate() {
            if vis.get(i).copied().unwrap_or(true) {
                tr.animate_to(now, 1.0, 0.62);
                any_visible = true;
            }
        }
        drop(st);
        if any_visible {
            kick_data_loop(data_anim, data_loop);
        }
    }

    /// 悬停（或联动过来的游标）变化时，准星与高亮节点平滑滑移、原地淡入淡出。
    pub(super) fn watch_hover(&self) {
        let scene = self.clone();
        effect(move || {
            if !scene.spec.interactive {
                return;
            }
            let state = scene.state;
            let local_hover = state.hover();
            let sync_x = state.sync().and_then(|s| s.cursor_x());
            let active_hover = local_hover.or_else(|| {
                let snap_guard = scene.snapshot.borrow();
                compute_hover_at_x(snap_guard.as_ref()?, &scene.spec.x_axis, sync_x?)
            });

            let anim_loop = &scene.overlay_loop;
            let mut anim = scene.overlay_anim.borrow_mut();
            if !anim_loop.is_running() {
                anim.last_time = clock_secs();
            }
            anim.retarget(active_hover, anim_loop.is_enabled());
            drop(anim);
            if anim_loop.is_enabled() {
                let anim = Rc::clone(&scene.overlay_anim);
                anim_loop.ensure_running(move || anim.borrow_mut().step(clock_secs()));
            } else {
                anim_loop.invalidate();
            }
        });
    }
}

/// 图例悬停时柔化其余系列；显隐本身交给双向 [`RevealTrack`]（左→右画入 / 右→左收回）。
fn emphasis_alpha(series: &[Series], emphasized: Option<usize>) -> Vec<f32> {
    let dimmed = |s: &Series| if s.kind == SeriesKind::Scatter { 0.18 } else { 0.22 };
    series.iter().enumerate().map(|(i, s)| if emphasized.is_some_and(|em| em != i) { dimmed(s) } else { 1.0 }).collect()
}

/// 数据动画的新目标。
struct DataTarget<'a> {
    visible: &'a [bool],
    alpha: Vec<f32>,
    /// 归一化高度；点太多不做形变时为空。
    norms: Norms,
    zoom: [f64; 2],
    allow_morph: bool,
}

impl CartesianDataAnim {
    /// 换目标，返回要不要接着走动画。第一次、系列数变了或动画关闭时直接到位。
    fn retarget(&mut self, target: DataTarget<'_>, now: f64, anim_loop: &AnimLoop) -> bool {
        let DataTarget { visible, alpha, norms, zoom, allow_morph } = target;
        let n = alpha.len();
        let zoom_changed = self.initialized && ((self.last_zoom[0] - zoom[0]).abs() > 1e-6 || (self.last_zoom[1] - zoom[1]).abs() > 1e-6);
        let shape_matches = self.cur_norms.len() == norms.len() && self.cur_norms.iter().zip(&norms).all(|(a, b)| a.len() == b.len());

        self.last_zoom = zoom;
        if !anim_loop.is_running() {
            self.last_time = now;
        }
        self.target_alpha = alpha;

        if !self.initialized || !anim_loop.is_enabled() || self.reveals.len() != n {
            // 首次挂载前停在 0.0，待 on_mount 再从左侧画到右侧
            let wait_for_mount = anim_loop.is_enabled() && !self.mounted;
            self.reveals = (0..n)
                .map(|i| {
                    let vis = visible.get(i).copied().unwrap_or(true);
                    RevealTrack::settled(if !vis || wait_for_mount { 0.0 } else { 1.0 })
                })
                .collect();
            self.series_alpha = self.target_alpha.clone();
            self.snap_norms(norms);
            self.initialized = true;
            return false;
        }

        let (reveal_moving, freshly_shown) = self.retarget_reveals(visible, now);
        if !allow_morph || zoom_changed || !shape_matches {
            self.snap_norms(norms);
        } else {
            self.retarget_norms(norms, visible, &freshly_shown);
        }
        let alpha_differs = self.series_alpha.iter().zip(&self.target_alpha).any(|(a, b)| (a - b).abs() > 0.004);
        reveal_moving || self.morph_active || alpha_differs
    }

    /// 每条系列的双向显现 / 收起（显示 0→1 左到右，关闭 1→0 右到左）；返回还有没有在走的，以及哪些是刚重新打开的。
    fn retarget_reveals(&mut self, visible: &[bool], now: f64) -> (bool, Vec<bool>) {
        let n = self.reveals.len();
        let is_mounted = self.mounted;
        let mut reveal_moving = false;
        let mut freshly_shown = vec![false; n];
        for (i, tr) in self.reveals.iter_mut().enumerate() {
            let vis = visible.get(i).copied().unwrap_or(true);
            let tgt = if vis && is_mounted { 1.0 } else { 0.0 };
            if vis && tr.target() < 0.5 && tr.cur <= 0.01 {
                freshly_shown[i] = true;
            }
            let dur = if tgt > 0.5 { 0.52 } else { 0.44 };
            tr.animate_to(now, tgt, dur);
            if (tr.cur - tgt).abs() > 1e-4 {
                reveal_moving = true;
            }
        }
        (reveal_moving, freshly_shown)
    }

    /// 高度形变：正在右→左收回的隐藏系列保留原高度不塌陷，刚重新开启的系列直接落位后从左向右画入。
    fn retarget_norms(&mut self, mut target_norms: Norms, visible: &[bool], freshly_shown: &[bool]) {
        for i in 0..target_norms.len() {
            let vis = visible.get(i).copied().unwrap_or(true);
            if !vis {
                // 正在收回的隐藏系列冻结在原画面高度，纯靠右→左擦除/波浪收回
                target_norms[i] = self.cur_norms[i].clone();
            } else if freshly_shown[i] {
                self.cur_norms[i] = target_norms[i].clone();
            }
        }
        let norms_differ = self.cur_norms.iter().zip(&target_norms).any(|(a, b)| {
            a.iter().zip(b).any(|(&(ab, at), &(bb, bt))| {
                (ab.is_finite() && bb.is_finite() && (ab - bb).abs() > 0.002)
                    || (at.is_finite() && bt.is_finite() && (at - bt).abs() > 0.002)
            })
        });
        self.target_norms = target_norms;
        self.morph_active = norms_differ;
    }

    fn snap_norms(&mut self, norms: Norms) {
        self.cur_norms = norms.clone();
        self.target_norms = norms;
        self.morph_active = false;
    }
}

impl OverlayAnimState {
    /// 换悬停目标；动画关闭时直接到位。
    fn retarget(&mut self, hover: Option<ChartHover>, enabled: bool) {
        let Some(hit) = hover else {
            self.target_alpha = 0.0;
            if !enabled {
                self.cur_alpha = 0.0;
                self.last_hit = None;
            }
            return;
        };
        let was_hidden = self.cur_alpha <= 0.05;
        self.target_anchor = hit.anchor;
        self.target_points = hit.items.iter().map(|it| (it.series_index, it.point)).collect();
        self.target_alpha = 1.0;
        self.last_hit = Some(hit);

        if !enabled {
            self.cur_alpha = 1.0;
        }
        if !enabled || was_hidden {
            // 首次进入画布时就地显现，绝不从边缘飞入
            self.cur_anchor = self.target_anchor;
            self.cur_points = self.target_points.clone();
        } else {
            let old = std::mem::take(&mut self.cur_points);
            let previous = |si: usize, tp: [f32; 2]| old.iter().find(|&&(osi, _)| osi == si).map_or(tp, |&(_, p)| p);
            self.cur_points = self.target_points.iter().map(|&(si, tp)| (si, previous(si, tp))).collect();
        }
    }

    /// 走一步，返回是否还没停稳。
    fn step(&mut self, t_now: f64) -> bool {
        let dt = ((t_now - self.last_time) as f32).clamp(0.0, 0.05);
        self.last_time = t_now;

        let mut moving = false;
        let (ax, mx) = exp_approach(self.cur_anchor[0], self.target_anchor[0], dt, 0.022, 0.25);
        let (ay, my) = exp_approach(self.cur_anchor[1], self.target_anchor[1], dt, 0.022, 0.25);
        self.cur_anchor = [ax, ay];
        moving |= mx || my;

        for i in 0..self.cur_points.len().min(self.target_points.len()) {
            let (si, cp) = self.cur_points[i];
            let (_, tp) = self.target_points[i];
            let (nx, mpx) = exp_approach(cp[0], tp[0], dt, 0.022, 0.25);
            let (ny, mpy) = exp_approach(cp[1], tp[1], dt, 0.022, 0.25);
            self.cur_points[i] = (si, [nx, ny]);
            moving |= mpx || mpy;
        }

        let (na, ma) = exp_approach(self.cur_alpha, self.target_alpha, dt, 0.025, 0.008);
        self.cur_alpha = na;
        moving |= ma;
        if self.cur_alpha <= 0.008 && self.target_alpha <= 0.0 {
            self.last_hit = None;
        }
        moving
    }
}
