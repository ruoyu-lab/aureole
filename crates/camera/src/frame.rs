//! 相机画面里的坐标换到元素里（Android 交来的帧是传感器的方向、比元素小，预览铺满元素时裁掉一部分）。

/// 画面里的一点换到元素里：先按 `rotation` 转正（画面 `size` 是转正以前的宽高），再像预览那样铺满元素（多出来的裁掉），
/// 前面的相机左右镜像
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn to_view([x, y]: [f32; 2], [width, height]: [f32; 2], rotation: i32, mirrored: bool, [view_width, view_height]: [f32; 2]) -> [f32; 2] {
    let (ux, uy, uw, uh) = match rotation.rem_euclid(360) {
        90 => (height - y, x, height, width),
        180 => (width - x, height - y, width, height),
        270 => (y, width - x, height, width),
        _ => (x, y, width, height),
    };
    let scale = (view_width / uw).max(view_height / uh);
    let mut vx = ux * scale + (view_width - uw * scale) / 2.0;
    let vy = uy * scale + (view_height - uh * scale) / 2.0;
    if mirrored {
        vx = view_width - vx;
    }
    [vx, vy]
}
