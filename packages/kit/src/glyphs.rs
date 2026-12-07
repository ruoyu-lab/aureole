//! 组件自己用的几个小图标：形状来自图标包，不管多大线都是 1.4 粗，12 的小箭头也看得清。颜色跟着文字颜色

use aureole::prelude::*;
use aureole_icons as icons;

fn sized(icon: Element, size: f32) -> Element {
    icon.size(size, size).stroke(Stroke::new(1.4 * 24.0 / size).round())
}

/// 向右的箭头（折叠面板、树、下一页）
pub(crate) fn chevron_right(size: f32) -> Element {
    sized(icons::chevron_right(), size)
}

/// 向左的箭头（上一页）
pub(crate) fn chevron_left(size: f32) -> Element {
    sized(icons::chevron_left(), size)
}

/// 放大镜（搜索框）
pub(crate) fn search(size: f32) -> Element {
    sized(icons::search(), size)
}

/// 叉（关闭、清除）
pub(crate) fn close(size: f32) -> Element {
    sized(icons::x(), size)
}

/// 六个点：能拖动
pub(crate) fn grip(size: f32) -> Element {
    sized(icons::grip_vertical(), size)
}

/// 侧栏（收起、展开）：和标题栏里别的按钮排在一起，线的粗细跟它们一样
pub(crate) fn sidebar(size: f32) -> Element {
    icons::panel_left().size(size, size)
}

/// 一般的消息
pub(crate) fn info(size: f32) -> Element {
    sized(icons::info(), size)
}

/// 成功
pub(crate) fn done(size: f32) -> Element {
    sized(icons::circle_check(), size)
}

/// 警告
pub(crate) fn warning(size: f32) -> Element {
    sized(icons::triangle_exclamation_point(), size)
}

/// 失败、出错
pub(crate) fn error(size: f32) -> Element {
    sized(icons::circle_exclamation_point(), size)
}

/// 勾（多选的方框）：粗细和框架的勾选框一样
pub(crate) fn check() -> Element {
    icons::check().size(12, 12).stroke(Stroke::new(3.0).round())
}

/// 任务列表勾选的小勾：几何中心对齐 (12, 12)，与基础复选框同形，尺寸由 `parts::markdown::TASK_MARK` 控制
pub(crate) fn task_check() -> Element {
    let shape = VectorPath::svg("M5 12.5 L10 17 L19 7").view_box(0.0, 0.0, 24.0, 24.0);
    path(shape).stroke(Stroke::new(3.0).round())
}

/// 复制（代码块右上角）
pub(crate) fn copy(size: f32) -> Element {
    sized(icons::copy(), size)
}

/// 轻巧的勾（复制成功反馈）
pub(crate) fn check_small(size: f32) -> Element {
    sized(icons::check(), size)
}

/// 图片占位图标
pub(crate) fn image(size: f32) -> Element {
    sized(icons::image(), size)
}

/// 转圈的弧（加载中）：和外面一样大
pub(crate) fn arc() -> Element {
    icons::loader_circle().size(pct(100), pct(100)).stroke(Stroke::new(2.4).round())
}
