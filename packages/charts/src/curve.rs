//! 专业图表几何曲线与矢量形状生成器：
//! - 单调三次样条（Fritsch–Carlson 算法，平滑且严格无过冲）；
//! - 阶梯折线展开与面积图闭合填充路径；
//! - 独立四角圆角柱体路径（支持仅柱顶/端头圆角、底边严格平贴零轴）；
//! - 任意内径、外径、缝隙与圆角的精确扇区/环形弧段路径。

use std::f32::consts::{FRAC_PI_3, TAU};

use aureole::VectorPath;

use crate::data::CurveStyle;

/// 计算单调三次样条（Fritsch–Carlson 算法）的各段三次贝塞尔控制点 `[(c1, c2, p_next)]`。
/// 输入点需按 `x` 单调非减排列；返回结果长度固定为 `points.len().saturating_sub(1)`。
pub fn monotone_cubic_segments(points: &[[f32; 2]]) -> Vec<([f32; 2], [f32; 2], [f32; 2])> {
    let n = points.len();
    if n < 2 {
        return Vec::new();
    }
    if n == 2 {
        let (p0, p1) = (points[0], points[1]);
        let c1 = [p0[0] + (p1[0] - p0[0]) / 3.0, p0[1] + (p1[1] - p0[1]) / 3.0];
        let c2 = [p1[0] - (p1[0] - p0[0]) / 3.0, p1[1] - (p1[1] - p0[1]) / 3.0];
        return vec![(c1, c2, p1)];
    }

    let mut dx = vec![0.0_f32; n - 1];
    let mut slope = vec![0.0_f32; n - 1];
    for i in 0..(n - 1) {
        let h = points[i + 1][0] - points[i][0];
        dx[i] = h;
        slope[i] = if h.abs() > 1e-6 { (points[i + 1][1] - points[i][1]) / h } else { 0.0 };
    }

    let mut tangents = vec![0.0_f32; n];
    tangents[0] = slope[0];
    tangents[n - 1] = slope[n - 2];
    for i in 1..(n - 1) {
        let d0 = slope[i - 1];
        let d1 = slope[i];
        if d0 * d1 <= 0.0 || dx[i - 1].abs() <= 1e-6 || dx[i].abs() <= 1e-6 {
            // 局部极值点斜率强制归零，彻底消除过冲
            tangents[i] = 0.0;
        } else {
            let w0 = 2.0 * dx[i] + dx[i - 1];
            let w1 = dx[i] + 2.0 * dx[i - 1];
            tangents[i] = (w0 + w1) / (w0 / d0 + w1 / d1);
        }
    }

    // Fritsch–Carlson 单调性约束：alpha^2 + beta^2 <= 9
    for i in 0..(n - 1) {
        let d = slope[i];
        if d.abs() <= 1e-9 {
            tangents[i] = 0.0;
            tangents[i + 1] = 0.0;
        } else {
            let alpha = tangents[i] / d;
            let beta = tangents[i + 1] / d;
            let sq = alpha * alpha + beta * beta;
            if sq > 9.0 {
                let tau = 3.0 / sq.sqrt();
                tangents[i] = tau * alpha * d;
                tangents[i + 1] = tau * beta * d;
            }
        }
    }

    let mut segs = Vec::with_capacity(n - 1);
    for i in 0..(n - 1) {
        let p0 = points[i];
        let p1 = points[i + 1];
        let h = dx[i] / 3.0;
        let c1 = [p0[0] + h, p0[1] + tangents[i] * h];
        let c2 = [p1[0] - h, p1[1] - tangents[i + 1] * h];
        segs.push((c1, c2, p1));
    }
    segs
}

/// 将点列按阶梯模式展开为直角拐点序列。
pub fn expand_step_points(points: &[[f32; 2]], style: CurveStyle) -> Vec<[f32; 2]> {
    if points.len() < 2 || matches!(style, CurveStyle::Linear | CurveStyle::Smooth) {
        return points.to_vec();
    }
    let mut out = Vec::with_capacity(points.len() * 2);
    out.push(points[0]);
    for w in points.windows(2) {
        let [x0, y0] = w[0];
        let [x1, y1] = w[1];
        match style {
            CurveStyle::StepBefore => {
                out.push([x0, y1]);
                out.push([x1, y1]);
            }
            CurveStyle::StepAfter => {
                out.push([x1, y0]);
                out.push([x1, y1]);
            }
            CurveStyle::StepMiddle => {
                let xm = (x0 + x1) * 0.5;
                out.push([xm, y0]);
                out.push([xm, y1]);
                out.push([x1, y1]);
            }
            CurveStyle::Linear | CurveStyle::Smooth => out.push([x1, y1]),
        }
    }
    out
}

/// 按指定曲线风格构造开放折线 / 平滑曲线 / 阶梯线 [`VectorPath`]。
pub fn build_line_path(points: &[[f32; 2]], style: CurveStyle) -> VectorPath {
    if points.is_empty() {
        return VectorPath::builder().build();
    }
    let mut b = VectorPath::builder();
    match style {
        CurveStyle::Smooth => {
            b = b.move_to(points[0][0], points[0][1]);
            for (c1, c2, p1) in monotone_cubic_segments(points) {
                b = b.curve_to(c1[0], c1[1], c2[0], c2[1], p1[0], p1[1]);
            }
        }
        CurveStyle::Linear => {
            b = b.move_to(points[0][0], points[0][1]);
            for p in &points[1..] {
                b = b.line_to(p[0], p[1]);
            }
        }
        CurveStyle::StepBefore | CurveStyle::StepAfter | CurveStyle::StepMiddle => {
            let expanded = expand_step_points(points, style);
            b = b.move_to(expanded[0][0], expanded[0][1]);
            for p in &expanded[1..] {
                b = b.line_to(p[0], p[1]);
            }
        }
    }
    b.build()
}

/// 构造面积图闭合填充路径：上边界为 `top`、下边界为 `bottom`（可为水平零基线或下层堆叠曲线）。
pub fn build_area_path(top: &[[f32; 2]], bottom: &[[f32; 2]], style: CurveStyle) -> VectorPath {
    if top.len() < 2 || bottom.len() < 2 {
        return VectorPath::builder().build();
    }
    let mut b = VectorPath::builder();
    match style {
        CurveStyle::Smooth => {
            b = b.move_to(top[0][0], top[0][1]);
            for (c1, c2, p1) in monotone_cubic_segments(top) {
                b = b.curve_to(c1[0], c1[1], c2[0], c2[1], p1[0], p1[1]);
            }
            let last_bot = bottom[bottom.len() - 1];
            b = b.line_to(last_bot[0], last_bot[1]);
            let bot_segs = monotone_cubic_segments(bottom);
            for (idx, &(c1, c2, _)) in bot_segs.iter().enumerate().rev() {
                let p_prev = bottom[idx];
                b = b.curve_to(c2[0], c2[1], c1[0], c1[1], p_prev[0], p_prev[1]);
            }
            b = b.close();
        }
        CurveStyle::Linear => {
            b = b.move_to(top[0][0], top[0][1]);
            for p in &top[1..] {
                b = b.line_to(p[0], p[1]);
            }
            for p in bottom.iter().rev() {
                b = b.line_to(p[0], p[1]);
            }
            b = b.close();
        }
        CurveStyle::StepBefore | CurveStyle::StepAfter | CurveStyle::StepMiddle => {
            let top_exp = expand_step_points(top, style);
            let bot_exp = expand_step_points(bottom, style);
            b = b.move_to(top_exp[0][0], top_exp[0][1]);
            for p in &top_exp[1..] {
                b = b.line_to(p[0], p[1]);
            }
            for p in bot_exp.iter().rev() {
                b = b.line_to(p[0], p[1]);
            }
            b = b.close();
        }
    }
    b.build()
}

/// 构造支持四角独立圆角 `[top_left, top_right, bottom_right, bottom_left]` 的矩形矢量路径。
/// 用于绘制“柱顶圆角、柱底平直贴轴”的柱状图与条形图。
pub fn rounded_bar_path(x: f32, y: f32, w: f32, h: f32, radii: [f32; 4]) -> VectorPath {
    if w <= 0.0 || h <= 0.0 {
        return VectorPath::builder().build();
    }
    let max_r = (w.min(h) * 0.5).max(0.0);
    let [tl, tr, br, bl] = radii.map(|r| r.clamp(0.0, max_r));
    let k = 0.552_284_8_f32;
    let x1 = x + w;
    let y1 = y + h;

    let mut b = VectorPath::builder().move_to(x + tl, y).line_to(x1 - tr, y);
    if tr > 0.0 {
        b = b.curve_to(x1 - tr * (1.0 - k), y, x1, y + tr * (1.0 - k), x1, y + tr);
    }
    b = b.line_to(x1, y1 - br);
    if br > 0.0 {
        b = b.curve_to(x1, y1 - br * (1.0 - k), x1 - br * (1.0 - k), y1, x1 - br, y1);
    }
    b = b.line_to(x + bl, y1);
    if bl > 0.0 {
        b = b.curve_to(x + bl * (1.0 - k), y1, x, y1 - bl * (1.0 - k), x, y1 - bl);
    }
    b = b.line_to(x, y + tl);
    if tl > 0.0 {
        b = b.curve_to(x, y + tl * (1.0 - k), x + tl * (1.0 - k), y, x + tl, y);
    }
    b.close().build()
}

/// 构造精确的饼图扇区或环形图弧段路径（角度单位为弧度，`0` 指向正右方，顺时针递增；支持圆角）。
pub fn donut_sector_path(
    cx: f32,
    cy: f32,
    inner_r: f32,
    outer_r: f32,
    start_angle: f32,
    end_angle: f32,
    corner_radius: f32,
) -> VectorPath {
    let sweep = end_angle - start_angle;
    if outer_r <= 0.5 || sweep <= 1e-4 {
        return VectorPath::builder().build();
    }
    let inner_r = inner_r.clamp(0.0, (outer_r - 1.0).max(0.0));

    // 接近完整 360° 整圆/整环时用同心圆闭合，避免角部圆弧退化
    if sweep >= TAU - 1e-3 {
        let mut b = VectorPath::builder();
        b = append_arc_move(b, cx, cy, outer_r, start_angle, start_angle + TAU);
        b = b.close();
        if inner_r > 0.5 {
            b = append_arc_move(b, cx, cy, inner_r, start_angle + TAU, start_angle);
            b = b.close();
        }
        return b.build();
    }

    let thickness = outer_r - inner_r;
    let max_cr = (thickness * 0.48).min(outer_r * (sweep * 0.42));
    let cr_out = corner_radius.clamp(0.0, max_cr);
    let cr_in = if inner_r > 2.0 { corner_radius.clamp(0.0, max_cr.min(inner_r * (sweep * 0.42))) } else { 0.0 };

    let outer_da = if outer_r > 1e-3 { (cr_out / outer_r).min(sweep * 0.45) } else { 0.0 };
    let inner_da = if inner_r > 1e-3 { (cr_in / inner_r).min(sweep * 0.45) } else { 0.0 };

    let pt = |r: f32, a: f32| [cx + r * a.cos(), cy + r * a.sin()];

    let mut b = VectorPath::builder();
    if cr_out <= 0.25 {
        let p_out_start = pt(outer_r, start_angle);
        b = b.move_to(p_out_start[0], p_out_start[1]);
        b = append_arc(b, cx, cy, outer_r, start_angle, end_angle);
        if inner_r > 0.5 {
            let p_in_end = pt(inner_r, end_angle);
            b = b.line_to(p_in_end[0], p_in_end[1]);
            b = append_arc(b, cx, cy, inner_r, end_angle, start_angle);
        } else {
            b = b.line_to(cx, cy);
        }
        return b.close().build();
    }

    // 带圆角扇区：外圆弧缩进 outer_da，四处拐角以二次贝塞尔切线平滑连接
    let r_out_in = outer_r - cr_out;
    let r_in_out = inner_r + cr_in;

    let p_start_edge = pt(r_out_in, start_angle);
    let p_start_corner = pt(outer_r, start_angle);
    let p_arc_start = pt(outer_r, start_angle + outer_da);
    let p_end_corner = pt(outer_r, end_angle);
    let p_end_edge = pt(r_out_in, end_angle);

    b = b.move_to(p_start_edge[0], p_start_edge[1]);
    b = b.quadratic_to(p_start_corner[0], p_start_corner[1], p_arc_start[0], p_arc_start[1]);
    b = append_arc(b, cx, cy, outer_r, start_angle + outer_da, end_angle - outer_da);
    b = b.quadratic_to(p_end_corner[0], p_end_corner[1], p_end_edge[0], p_end_edge[1]);

    if inner_r > 0.5 {
        if cr_in > 0.25 {
            let p_in_end_edge = pt(r_in_out, end_angle);
            let p_in_end_corner = pt(inner_r, end_angle);
            let p_in_arc_end = pt(inner_r, end_angle - inner_da);
            let p_in_start_corner = pt(inner_r, start_angle);
            let p_in_start_edge = pt(r_in_out, start_angle);
            b = b.line_to(p_in_end_edge[0], p_in_end_edge[1]);
            b = b.quadratic_to(p_in_end_corner[0], p_in_end_corner[1], p_in_arc_end[0], p_in_arc_end[1]);
            b = append_arc(b, cx, cy, inner_r, end_angle - inner_da, start_angle + inner_da);
            b = b.quadratic_to(p_in_start_corner[0], p_in_start_corner[1], p_in_start_edge[0], p_in_start_edge[1]);
        } else {
            let p_in_end = pt(inner_r, end_angle);
            b = b.line_to(p_in_end[0], p_in_end[1]);
            b = append_arc(b, cx, cy, inner_r, end_angle, start_angle);
        }
    } else {
        b = b.line_to(cx, cy);
    }

    b.close().build()
}

fn append_arc_move(
    b: aureole::VectorPathBuilder,
    cx: f32,
    cy: f32,
    r: f32,
    start: f32,
    end: f32,
) -> aureole::VectorPathBuilder {
    let b = b.move_to(cx + r * start.cos(), cy + r * start.sin());
    append_arc(b, cx, cy, r, start, end)
}

/// 将任意角度圆弧拆分为不超过 `60°` 的子段，每段用精确三次贝塞尔拟合（误差 `< 2e-4`）。
fn append_arc(
    mut b: aureole::VectorPathBuilder,
    cx: f32,
    cy: f32,
    r: f32,
    start: f32,
    end: f32,
) -> aureole::VectorPathBuilder {
    let total = end - start;
    if total.abs() < 1e-5 {
        return b;
    }
    let segs = ((total.abs() / FRAC_PI_3).ceil() as usize).max(1);
    let step = total / (segs as f32);
    let alpha = (4.0 / 3.0) * (step * 0.25).tan();

    for i in 0..segs {
        let a0 = start + step * (i as f32);
        let a1 = a0 + step;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();
        let c1x = cx + r * (c0 - alpha * s0);
        let c1y = cy + r * (s0 + alpha * c0);
        let c2x = cx + r * (c1 + alpha * s1);
        let c2y = cy + r * (s1 - alpha * c1);
        let x1 = cx + r * c1;
        let y1 = cy + r * s1;
        b = b.curve_to(c1x, c1y, c2x, c2y, x1, y1);
    }
    b
}
