//! 单一事实来源静态架构表：元素/控件、属性、简写、事件与主题令牌清单。
//!
//! `aureole-markup` 内的契约测试会逐条对照 `aureole_core::PropId::all()` 校验本表，
//! 保证 `.aur` / `.aurs` 与链式 API 100% 对等、绝不漂移。

/// 内置属性的值分类（用于静态校验与宏代码生成）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PropKind {
    /// 长度（含 `calc(...)`、`px`、`%`、`vw`/`vh`/`em`/`rem`、`auto`）
    Length,
    /// 浮点数
    Float,
    /// 有符号整数
    Int,
    /// 无符号整数
    Usize,
    /// 布尔值
    Bool,
    /// 字符串
    String,
    /// 纯色（`Color`）
    Color,
    /// 填充（纯色或渐变 `Fill`）
    Fill,
    /// 角度（`deg`/`rad`/`turn`）
    Angle,
    /// 枚举或结构化类型（交由 `PropMetadata::parse` 或类型化方法处理）
    Structured,
}

/// 一条核心属性描述（与 `aureole_core::PropId` 一一对应）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PropSpec {
    /// 属性名（与链式方法同名）
    pub name: &'static str,
    /// 值分类
    pub kind: PropKind,
    /// 是否可用于 `Style` / `.aurs` 样式表
    pub styleable: bool,
}

/// 一条元素或基础控件描述。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ElementSpec {
    /// 种类标签名
    pub tag: &'static str,
    /// 是否允许子节点
    pub allows_children: bool,
    /// 在标签表面中，纯文本子内容是否折叠为首个位置参数（如 `<text>你好</text>`、`<button>保存</button>`）
    pub text_as_arg: bool,
    /// 该控件特有的非核心属性名（如 `label`、`min`、`max`、`step`、`options`、`value`）
    pub extra_attrs: &'static [&'static str],
}

/// 主题令牌分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKindSpec {
    /// 来自 `Palette` 的动态颜色（响应浅深色与强调色切换）
    Color,
    /// 来自 `Metrics` 的尺寸或透明度标量（`f32`）
    Metric,
}

/// 全部核心注册属性（与 `aureole-core` 的 `PropId::all()` 严格保持一致）。
pub const CORE_PROPS: &[PropSpec] = &[
    // 标识与共享元素
    PropSpec { name: "name", kind: PropKind::String, styleable: false },
    PropSpec { name: "shared", kind: PropKind::String, styleable: false },
    PropSpec { name: "shared_curve", kind: PropKind::Structured, styleable: false },
    // 无障碍
    PropSpec { name: "accessibility_role", kind: PropKind::Structured, styleable: false },
    PropSpec { name: "accessibility_name", kind: PropKind::String, styleable: false },
    PropSpec { name: "accessibility_description", kind: PropKind::String, styleable: false },
    PropSpec { name: "accessibility_control_name", kind: PropKind::String, styleable: false },
    PropSpec { name: "accessibility_hidden", kind: PropKind::Bool, styleable: false },
    PropSpec { name: "accessibility_live", kind: PropKind::Structured, styleable: false },
    PropSpec { name: "accessibility_checked", kind: PropKind::Structured, styleable: false },
    PropSpec { name: "accessibility_selected", kind: PropKind::Bool, styleable: false },
    PropSpec { name: "accessibility_expanded", kind: PropKind::Bool, styleable: false },
    PropSpec { name: "accessibility_active", kind: PropKind::Bool, styleable: false },
    PropSpec { name: "accessibility_value", kind: PropKind::Structured, styleable: false },
    PropSpec { name: "accessibility_value_text", kind: PropKind::String, styleable: false },
    // 编辑器
    PropSpec { name: "password", kind: PropKind::Bool, styleable: false },
    PropSpec { name: "purpose", kind: PropKind::Structured, styleable: false },
    PropSpec { name: "placeholder", kind: PropKind::String, styleable: false },
    PropSpec { name: "submit_key", kind: PropKind::Structured, styleable: false },
    PropSpec { name: "accepts_tab", kind: PropKind::Bool, styleable: false },
    PropSpec { name: "select_on_focus", kind: PropKind::Bool, styleable: false },
    // 布局
    PropSpec { name: "direction", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "align", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "justify", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "grow", kind: PropKind::Float, styleable: true },
    PropSpec { name: "width", kind: PropKind::Length, styleable: true },
    PropSpec { name: "height", kind: PropKind::Length, styleable: true },
    PropSpec { name: "padding", kind: PropKind::Length, styleable: true },
    PropSpec { name: "gap", kind: PropKind::Length, styleable: true },
    PropSpec { name: "padding_x", kind: PropKind::Length, styleable: true },
    PropSpec { name: "padding_y", kind: PropKind::Length, styleable: true },
    PropSpec { name: "padding_left", kind: PropKind::Length, styleable: true },
    PropSpec { name: "padding_right", kind: PropKind::Length, styleable: true },
    PropSpec { name: "padding_top", kind: PropKind::Length, styleable: true },
    PropSpec { name: "padding_bottom", kind: PropKind::Length, styleable: true },
    PropSpec { name: "wrap", kind: PropKind::Bool, styleable: true },
    PropSpec { name: "columns", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "rows", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "auto_rows", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "auto_columns", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "reading_direction", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "grid_flow", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "grid_areas", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "grid_column", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "grid_row", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "justify_items", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "justify_self", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "align_self", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "align_content", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "shrink", kind: PropKind::Float, styleable: true },
    PropSpec { name: "basis", kind: PropKind::Length, styleable: true },
    PropSpec { name: "gap_x", kind: PropKind::Length, styleable: true },
    PropSpec { name: "gap_y", kind: PropKind::Length, styleable: true },
    PropSpec { name: "min_width", kind: PropKind::Length, styleable: true },
    PropSpec { name: "min_height", kind: PropKind::Length, styleable: true },
    PropSpec { name: "max_width", kind: PropKind::Length, styleable: true },
    PropSpec { name: "max_height", kind: PropKind::Length, styleable: true },
    PropSpec { name: "aspect_ratio", kind: PropKind::Float, styleable: true },
    PropSpec { name: "margin_left", kind: PropKind::Length, styleable: true },
    PropSpec { name: "margin_right", kind: PropKind::Length, styleable: true },
    PropSpec { name: "margin_top", kind: PropKind::Length, styleable: true },
    PropSpec { name: "margin_bottom", kind: PropKind::Length, styleable: true },
    PropSpec { name: "sticky_left", kind: PropKind::Length, styleable: true },
    PropSpec { name: "sticky_right", kind: PropKind::Length, styleable: true },
    PropSpec { name: "sticky_top", kind: PropKind::Length, styleable: true },
    PropSpec { name: "sticky_bottom", kind: PropKind::Length, styleable: true },
    PropSpec { name: "inset_left", kind: PropKind::Length, styleable: true },
    PropSpec { name: "inset_right", kind: PropKind::Length, styleable: true },
    PropSpec { name: "inset_top", kind: PropKind::Length, styleable: true },
    PropSpec { name: "inset_bottom", kind: PropKind::Length, styleable: true },
    PropSpec { name: "layout_position", kind: PropKind::Structured, styleable: false },
    // 绘制与外观
    PropSpec { name: "background", kind: PropKind::Fill, styleable: true },
    PropSpec { name: "radius", kind: PropKind::Float, styleable: true },
    PropSpec { name: "radius_top_left", kind: PropKind::Float, styleable: true },
    PropSpec { name: "radius_top_right", kind: PropKind::Float, styleable: true },
    PropSpec { name: "radius_bottom_right", kind: PropKind::Float, styleable: true },
    PropSpec { name: "radius_bottom_left", kind: PropKind::Float, styleable: true },
    PropSpec { name: "border_width", kind: PropKind::Float, styleable: true },
    PropSpec { name: "border_color", kind: PropKind::Fill, styleable: true },
    PropSpec { name: "shadow", kind: PropKind::Structured, styleable: true },
    // 图片
    PropSpec { name: "source", kind: PropKind::Structured, styleable: false },
    PropSpec { name: "fit", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "image_position_x", kind: PropKind::Float, styleable: true },
    PropSpec { name: "image_position_y", kind: PropKind::Float, styleable: true },
    PropSpec { name: "tint", kind: PropKind::Color, styleable: true },
    PropSpec { name: "playing", kind: PropKind::Bool, styleable: false },
    // 合成与变换
    PropSpec { name: "animation", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "opacity", kind: PropKind::Float, styleable: true },
    PropSpec { name: "scale", kind: PropKind::Float, styleable: true },
    PropSpec { name: "rotation", kind: PropKind::Angle, styleable: true },
    PropSpec { name: "translation_x", kind: PropKind::Float, styleable: true },
    PropSpec { name: "translation_y", kind: PropKind::Float, styleable: true },
    PropSpec { name: "backface_hidden", kind: PropKind::Bool, styleable: true },
    PropSpec { name: "rotation_x", kind: PropKind::Angle, styleable: true },
    PropSpec { name: "rotation_y", kind: PropKind::Angle, styleable: true },
    PropSpec { name: "perspective", kind: PropKind::Float, styleable: true },
    PropSpec { name: "child_perspective", kind: PropKind::Float, styleable: true },
    PropSpec { name: "transform_origin_x", kind: PropKind::Float, styleable: true },
    PropSpec { name: "transform_origin_y", kind: PropKind::Float, styleable: true },
    PropSpec { name: "clip", kind: PropKind::Bool, styleable: true },
    PropSpec { name: "blur", kind: PropKind::Float, styleable: true },
    PropSpec { name: "backdrop_blur", kind: PropKind::Float, styleable: true },
    PropSpec { name: "backdrop_saturation", kind: PropKind::Float, styleable: true },
    // 矢量与特效
    PropSpec { name: "path", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "stroke", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "stroke_start", kind: PropKind::Float, styleable: true },
    PropSpec { name: "stroke_end", kind: PropKind::Float, styleable: true },
    PropSpec { name: "shader", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "shader_params", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "filter", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "blend", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "group_cache", kind: PropKind::Bool, styleable: true },
    PropSpec { name: "mask", kind: PropKind::Structured, styleable: false },
    // 文字
    PropSpec { name: "text", kind: PropKind::String, styleable: false },
    PropSpec { name: "font_size", kind: PropKind::Float, styleable: true },
    PropSpec { name: "font_weight", kind: PropKind::Float, styleable: true },
    PropSpec { name: "line_height", kind: PropKind::Float, styleable: true },
    PropSpec { name: "underline", kind: PropKind::Bool, styleable: true },
    PropSpec { name: "strikethrough", kind: PropKind::Bool, styleable: true },
    PropSpec { name: "color", kind: PropKind::Fill, styleable: true },
    PropSpec { name: "font_family", kind: PropKind::String, styleable: true },
    PropSpec { name: "letter_spacing", kind: PropKind::Float, styleable: true },
    PropSpec { name: "text_align", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "selection_color", kind: PropKind::Color, styleable: true },
    PropSpec { name: "selection_root", kind: PropKind::Bool, styleable: false },
    PropSpec { name: "italic", kind: PropKind::Bool, styleable: true },
    PropSpec { name: "tabular_numbers", kind: PropKind::Bool, styleable: true },
    PropSpec { name: "max_lines", kind: PropKind::Usize, styleable: true },
    PropSpec { name: "selectable", kind: PropKind::Bool, styleable: true },
    PropSpec { name: "inline_align", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "ligated", kind: PropKind::Bool, styleable: true },
    // 交互与滚动
    PropSpec { name: "focusable", kind: PropKind::Bool, styleable: true },
    PropSpec { name: "focus_arrows", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "focus_ring", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "stack_order", kind: PropKind::Int, styleable: true },
    PropSpec { name: "cursor", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "hit_test", kind: PropKind::Structured, styleable: true },
    PropSpec { name: "window_drag_area", kind: PropKind::Bool, styleable: false },
    PropSpec { name: "window_maximize_button", kind: PropKind::Bool, styleable: false },
    PropSpec { name: "disabled", kind: PropKind::Bool, styleable: false },
    PropSpec { name: "drag_preview", kind: PropKind::Structured, styleable: false },
    PropSpec { name: "drag_preview_axis", kind: PropKind::Structured, styleable: false },
    PropSpec { name: "drag_preview_contained", kind: PropKind::Bool, styleable: false },
    PropSpec { name: "flow_gap", kind: PropKind::Float, styleable: false },
    PropSpec { name: "scrollbar_color", kind: PropKind::Color, styleable: false },
    PropSpec { name: "scrollbar_size", kind: PropKind::Float, styleable: false },
];

/// `.aurs` 与 `.aur` 均支持的简写属性。
pub const SHORTHAND_PROPS: &[&str] = &[
    "size",
    "full_width",
    "full_height",
    "full_size",
    "radii",
    "border",
    "margin",
    "margin_x",
    "margin_y",
    "inset",
    "inset_x",
    "inset_y",
    "position",
    "grid_area",
    "image_position",
    "translation",
    "transform_origin",
    "stroke_range",
    "transition",
];

/// 仅在 `.aur` 元素上可用的通用指令属性（不可用于 `.aurs` 样式表）。
pub const ELEMENT_SPECIAL_ATTRS: &[&str] = &[
    "exit",
    "focus_handle",
    "container_name",
    "part",
];

/// 内置元素与基础控件表。
pub const ELEMENTS: &[ElementSpec] = &[
    ElementSpec { tag: "column", allows_children: true, text_as_arg: false, extra_attrs: &[] },
    ElementSpec { tag: "row", allows_children: true, text_as_arg: false, extra_attrs: &[] },
    ElementSpec { tag: "rect", allows_children: true, text_as_arg: false, extra_attrs: &[] },
    ElementSpec { tag: "grid", allows_children: true, text_as_arg: false, extra_attrs: &[] },
    ElementSpec { tag: "flow", allows_children: true, text_as_arg: false, extra_attrs: &[] },
    ElementSpec { tag: "spacer", allows_children: false, text_as_arg: false, extra_attrs: &[] },
    ElementSpec { tag: "fill", allows_children: true, text_as_arg: false, extra_attrs: &[] },
    ElementSpec { tag: "slot", allows_children: true, text_as_arg: false, extra_attrs: &["of"] },
    ElementSpec { tag: "scroll", allows_children: true, text_as_arg: false, extra_attrs: &[] },
    ElementSpec { tag: "scroll_x", allows_children: true, text_as_arg: false, extra_attrs: &[] },
    ElementSpec { tag: "scroll_y", allows_children: true, text_as_arg: false, extra_attrs: &[] },
    ElementSpec { tag: "scroll_y_fit", allows_children: true, text_as_arg: false, extra_attrs: &[] },
    ElementSpec { tag: "text", allows_children: false, text_as_arg: true, extra_attrs: &["value"] },
    ElementSpec { tag: "rich_text", allows_children: true, text_as_arg: false, extra_attrs: &[] },
    ElementSpec { tag: "span", allows_children: false, text_as_arg: true, extra_attrs: &["value", "code", "link"] },
    ElementSpec {
        tag: "overlay",
        allows_children: true,
        text_as_arg: false,
        extra_attrs: &["open", "placement", "offset", "margin", "modal", "auto_focus", "passthrough"],
    },
    ElementSpec { tag: "image", allows_children: false, text_as_arg: false, extra_attrs: &["src"] },
    ElementSpec { tag: "path", allows_children: false, text_as_arg: false, extra_attrs: &["d"] },
    ElementSpec { tag: "text_field", allows_children: false, text_as_arg: false, extra_attrs: &["value"] },
    ElementSpec { tag: "text_area", allows_children: false, text_as_arg: false, extra_attrs: &["value"] },
    ElementSpec { tag: "button", allows_children: true, text_as_arg: true, extra_attrs: &["label"] },
    ElementSpec { tag: "label", allows_children: false, text_as_arg: true, extra_attrs: &["value", "target"] },
    ElementSpec { tag: "checkbox", allows_children: false, text_as_arg: false, extra_attrs: &["value", "label"] },
    ElementSpec { tag: "switch", allows_children: false, text_as_arg: false, extra_attrs: &["value", "label"] },
    ElementSpec { tag: "slider", allows_children: false, text_as_arg: false, extra_attrs: &["value", "min", "max", "step", "direction"] },
    ElementSpec { tag: "progress_bar", allows_children: false, text_as_arg: false, extra_attrs: &["value"] },
    ElementSpec { tag: "number_field", allows_children: false, text_as_arg: false, extra_attrs: &["value", "min", "max", "step"] },
    ElementSpec { tag: "select", allows_children: false, text_as_arg: false, extra_attrs: &["value", "options", "placeholder"] },
    ElementSpec { tag: "segmented", allows_children: false, text_as_arg: false, extra_attrs: &["value", "options"] },
    ElementSpec { tag: "radio_group", allows_children: false, text_as_arg: false, extra_attrs: &["value", "options", "direction"] },
    ElementSpec { tag: "date_picker", allows_children: false, text_as_arg: false, extra_attrs: &["value", "placeholder", "show_today_button"] },
    ElementSpec { tag: "time_picker", allows_children: false, text_as_arg: false, extra_attrs: &["value", "placeholder", "show_seconds", "show_now_button", "twelve_hour"] },
    ElementSpec { tag: "color_picker", allows_children: false, text_as_arg: false, extra_attrs: &["value", "alpha_enabled", "show_value_field"] },
    ElementSpec { tag: "file_picker", allows_children: false, text_as_arg: false, extra_attrs: &["value", "title", "clearable", "droppable"] },
    ElementSpec { tag: "calendar", allows_children: false, text_as_arg: false, extra_attrs: &["value", "show_today_button"] },
];

/// 原生借用事件的单一清单。语法、静态展开和热重载都从这里获取签名。
#[macro_export]
macro_rules! native_events {
    ($emit:ident) => {
        $emit! {
            PointerEvent => [on_pointer_down, on_pointer_move, on_pointer_up, on_pointer_cancel, on_pointer_enter, on_pointer_leave, on_pointer_down_capture, on_pointer_move_capture, on_pointer_up_capture],
            KeyEvent => [on_key_down, on_key_up, on_key_down_capture, on_key_up_capture],
            WheelEvent => [on_wheel, on_wheel_capture],
            ScrollEvent => [on_scroll],
            FieldChangeEvent => [on_field_change, on_field_change_capture],
            DragEvent => [on_drag, on_drag_capture],
            PinchEvent => [on_pinch, on_pinch_capture],
            RotateEvent => [on_rotate, on_rotate_capture],
        }
    };
}

macro_rules! event_schema {
    ($($ty:ident => [$($name:ident),+]),+ $(,)?) => {
        /// 内置事件名表。
        pub const EVENTS: &[&str] = &[
            "on_click", "on_secondary_click", "on_double_click", "on_middle_click",
            "on_change", "on_commit", "on_submit", "on_dismiss", "on_mount",
            "on_hover", "on_press", "on_focus", "on_keyboard_focus",
            $($(stringify!($name),)+)+
        ];

        /// 原生事件参数类型。事件处理器在派发期间借用该事件。
        pub fn native_event_type(name: &str) -> Option<&'static str> {
            match name {
                $($(stringify!($name))|+ => Some(stringify!($ty)),)+
                _ => None,
            }
        }
    };
}
native_events!(event_schema);

/// 主题调色板颜色令牌（对应 `aureole_core::theme::Palette` 全部 36 个字段）。
pub const PALETTE_TOKENS: &[&str] = &[
    "background",
    "surface",
    "text",
    "muted",
    "placeholder",
    "border",
    "border_hover",
    "line",
    "indicator",
    "fill",
    "fill_pressed",
    "track",
    "track_hover",
    "track_pressed",
    "accent",
    "accent_hover",
    "accent_pressed",
    "on_accent",
    "accent_text",
    "accent_soft",
    "accent_soft_pressed",
    "danger",
    "danger_hover",
    "danger_pressed",
    "on_danger",
    "danger_soft",
    "success",
    "success_soft",
    "warning",
    "warning_soft",
    "selection",
    "selection_inactive",
    "code",
    "scrollbar",
    "tooltip",
    "on_tooltip",
];

/// 主题尺寸令牌（对应 `aureole_core::theme::Metrics` 标量字段）。
pub const METRIC_TOKENS: &[&str] = &[
    "control_height",
    "radius",
    "panel_radius",
    "font_size",
    "small_font_size",
    "disabled_opacity",
];

/// 可声明过渡的核心属性。契约测试逐项核对核心注册表，语法层不用链接渲染引擎。
pub fn is_animatable(name: &str) -> bool {
    matches!(name,
        "width" | "height" | "padding" | "padding_x" | "padding_y" | "padding_left" | "padding_right"
        | "padding_top" | "padding_bottom" | "gap" | "gap_x" | "gap_y" | "layout_position"
        | "background" | "radius" | "radius_top_left" | "radius_top_right" | "radius_bottom_right"
        | "radius_bottom_left" | "border_width" | "border_color" | "shadow" | "opacity" | "scale"
        | "rotation" | "translation_x" | "translation_y" | "rotation_x" | "rotation_y" | "perspective"
        | "blur" | "backdrop_blur" | "backdrop_saturation" | "path" | "stroke_start" | "stroke_end"
        | "filter" | "color"
    )
}

/// 按名字查找核心属性描述。
pub fn prop_spec(name: &str) -> Option<&'static PropSpec> {
    CORE_PROPS.iter().find(|p| p.name == name)
}

/// `overlay` 的 `placement` 可选值。
pub const OVERLAY_PLACEMENTS: &[&str] = &[
    "top", "top_start", "top_end", "bottom", "bottom_start", "bottom_end",
    "left", "left_start", "left_end", "right", "right_start", "right_end", "center",
];

/// 布局枚举的 Rust 类型及变体。可选值由契约测试与核心属性表逐项核对。
pub fn layout_variant(name: &str, keyword: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "align" | "align_self" | "justify_items" | "justify_self" => Some(("Align", align_variant(keyword)?)),
        "justify" | "align_content" => Some(("Justify", justify_variant(keyword)?)),
        "reading_direction" => Some(("ReadingDirection", match keyword {
            "inherit" => "Inherit", "ltr" => "Ltr", "rtl" => "Rtl", _ => return None,
        })),
        "grid_flow" => Some(("GridFlow", match keyword {
            "row" => "Row", "column" => "Column", "row_dense" => "RowDense", "column_dense" => "ColumnDense", _ => return None,
        })),
        "direction" | "focus_arrows" | "drag_preview_axis" => Some(("Direction", direction_variant(keyword)?)),
        _ => None,
    }
}

/// 视图里的枚举关键字无需在 Rust 绑定表查找。
pub fn is_view_keyword(name: &str, keyword: &str) -> bool {
    layout_variant(name, keyword).is_some() || (name == "placement" && OVERLAY_PLACEMENTS.contains(&keyword))
}

fn align_variant(s: &str) -> Option<&'static str> {
    Some(match s {
        "start" => "Start",
        "center" => "Center",
        "end" => "End",
        "stretch" => "Stretch",
        "baseline" => "Baseline",
        _ => return None,
    })
}

fn justify_variant(s: &str) -> Option<&'static str> {
    Some(match s {
        "start" => "Start",
        "center" => "Center",
        "end" => "End",
        "stretch" => "Stretch",
        "space_between" => "SpaceBetween",
        "space_around" => "SpaceAround",
        "space_evenly" => "SpaceEvenly",
        _ => return None,
    })
}

fn direction_variant(s: &str) -> Option<&'static str> {
    Some(match s {
        "row" => "Row",
        "column" => "Column",
        _ => return None,
    })
}

/// 构造控件时传入的布尔选项，值补全和静态编译共用。
pub fn is_control_flag(name: &str) -> bool {
    matches!(name, "show_seconds" | "show_today_button" | "show_now_button" | "show_value_field"
        | "alpha_enabled" | "twelve_hour" | "clearable" | "droppable")
}

/// 是否是已知简写属性。
pub fn is_shorthand_prop(name: &str) -> bool {
    SHORTHAND_PROPS.contains(&name)
}

/// 是否是元素专属通用指令属性（如 `exit`、`focus_handle`、`part`）。
pub fn is_element_special_attr(name: &str) -> bool {
    ELEMENT_SPECIAL_ATTRS.contains(&name)
}

/// 是否可在 `.aurs` 样式表中书写。
pub fn is_style_prop(name: &str) -> bool {
    if is_shorthand_prop(name) {
        return true;
    }
    prop_spec(name).is_some_and(|p| p.styleable)
}

/// 按名字查找内置元素/控件描述。
pub fn element_spec(tag: &str) -> Option<&'static ElementSpec> {
    ELEMENTS.iter().find(|e| e.tag == tag)
}

/// 判断标签是否为开放扩展的自定义/第三方组件（大写开头如 `MyCard`，或路径限定如 `kit::badge`、`self::header`）。
pub fn is_custom_component(tag: &str) -> bool {
    tag.contains("::") || tag.chars().next().is_some_and(|c| c.is_ascii_uppercase())
}

/// 是否是已知内置事件名。
pub fn is_event(name: &str) -> bool {
    EVENTS.contains(&name)
}

/// 查找内置主题令牌分类（不含 `$`）。
pub fn theme_token_kind(name: &str) -> Option<TokenKindSpec> {
    if PALETTE_TOKENS.contains(&name) {
        Some(TokenKindSpec::Color)
    } else if METRIC_TOKENS.contains(&name) {
        Some(TokenKindSpec::Metric)
    } else {
        None
    }
}

/// 简单的编辑距离最近候选查找，用于拼写错误提示。
pub fn suggest<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut best: Option<(&'a str, usize)> = None;
    for cand in candidates {
        let d = edit_distance(name, cand);
        let limit = (name.len() / 3).clamp(1, 3);
        if d <= limit && best.is_none_or(|(_, bd)| d < bd) {
            best = Some((cand, d));
        }
    }
    best.map(|(c, _)| c)
}

/// 编辑距离：增、删、改一个字算一步，相邻两个字对调（`titel` → `title`）也算一步
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut rows = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in rows.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in rows[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut d = (rows[i - 1][j] + 1).min(rows[i][j - 1] + 1).min(rows[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d = d.min(rows[i - 2][j - 2] + 1);
            }
            rows[i][j] = d;
        }
    }
    rows[a.len()][b.len()]
}

/// 元素专属参数取代同义的底层属性，校验器和补全列表共用此规则。
pub fn allows_core_property(tag: &str, name: &str) -> bool {
    !matches!((tag, name), ("text" | "span", "text") | ("image", "source") | ("path", "path"))
}
