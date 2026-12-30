//! 语言知识库：直接对接框架单一事实来源（`aureole-core` 属性表与 `aureole-markup-syntax` 架构表）。
//!
//! 全部 核心属性的中文文档、类型、可动画性与固定枚举选项均实时读自 `aureole_core::PropId`，
//! 保证补全、悬停文档与框架核心严格同步、永不漂移。

use aureole_core::property::PropId;
use aureole_core::theme::{Metrics, Palette};
use markup_syntax::schema::{self, ElementSpec, PropKind};

/// 单个已知元素或基础控件的说明。
#[derive(Clone, Copy, Debug)]
pub struct ElementDoc {
    /// 标签名
    pub tag: &'static str,
    /// 一句话中文说明
    pub summary: &'static str,
    /// 详细说明或用法示例
    pub detail: &'static str,
    /// 关联的默认内部 `::part` 部位名（空表示无内置子部位）
    pub parts: &'static [&'static str],
}

/// 简写属性或通用元素指令说明。
#[derive(Clone, Copy, Debug)]
pub struct ExtraPropDoc {
    /// 属性名
    pub name: &'static str,
    /// 值写法提示
    pub value_hint: &'static str,
    /// 中文说明
    pub summary: &'static str,
}

/// 内置事件说明。
#[derive(Clone, Copy, Debug)]
pub struct EventDoc {
    /// 事件名
    pub name: &'static str,
    /// 回调签名提示
    pub signature: &'static str,
    /// 中文说明
    pub summary: &'static str,
}

/// 样式状态伪类说明。
#[derive(Clone, Copy, Debug)]
pub struct StateDoc {
    /// 推荐写法（不含冒号）
    pub name: &'static str,
    /// 中文说明
    pub summary: &'static str,
}

/// `@media` 响应式条件说明。
#[derive(Clone, Copy, Debug)]
pub struct MediaDoc {
    /// 条件关键字
    pub name: &'static str,
    /// 补全片段模板
    pub snippet: &'static str,
    /// 中文说明
    pub summary: &'static str,
}

/// 全部内置元素与基础控件文档表。
pub const ELEMENT_DOCS: &[ElementDoc] = &[
    ElementDoc { tag: "column", summary: "竖排弹性容器", detail: "默认主轴竖向（`direction: column`），支持 `gap`、`align`、`justify` 等全部布局属性。", parts: &[] },
    ElementDoc { tag: "row", summary: "横排弹性容器", detail: "默认主轴横向（`direction: row`），适合工具栏、表单行与水平排版。", parts: &[] },
    ElementDoc { tag: "rect", summary: "通用矩形盒子容器", detail: "可用于色块、分隔线、徽标底板、卡片或带圆角/投影的装饰元素。", parts: &[] },
    ElementDoc { tag: "grid", summary: "网格布局容器", detail: "配合 `columns`、`rows`、`gap_x`、`gap_y` 排布二维网格。", parts: &[] },
    ElementDoc { tag: "flow", summary: "流式绕排容器", detail: "子元素超出宽度时自动换行，配合 `flow_gap` 控制间距。", parts: &[] },
    ElementDoc { tag: "spacer", summary: "弹性占位空白", detail: "在 `row` 或 `column` 内自动伸展占据剩余空间，不能包含子节点。", parts: &[] },
    ElementDoc { tag: "fill", summary: "向组件传入具名内容", detail: "直接置于 .aur 组件中，保留调用方作用域，对应 slot(header) 等出口。", parts: &[] },
    ElementDoc { tag: "slot", summary: "默认、具名或 Rust 视图插槽", detail: "零适配嵌入任意返回 `impl View` / `Element` 的 Rust 方法（如表格、图表、停靠布局）。\n\n用法：`slot(my_slot)` 或 `<slot of={my_slot} />`。", parts: &[] },
    ElementDoc { tag: "scroll", summary: "双向滚动视口", detail: "内容超出时支持横向与纵向滚动。", parts: &[] },
    ElementDoc { tag: "scroll_x", summary: "横向滚动视口", detail: "仅允许水平方向滚动。", parts: &[] },
    ElementDoc { tag: "scroll_y", summary: "纵向滚动视口", detail: "仅允许垂直方向滚动。", parts: &[] },
    ElementDoc { tag: "scroll_y_fit", summary: "贴合内容高度的纵向滚动视口", detail: "内容不足时贴合内容高度，超出上限后滚动。", parts: &[] },
    ElementDoc { tag: "text", summary: "纯文本元素", detail: "支持字符串插值 `\"共 {count} 项\"`，可通过 `font_size`、`font_weight`、`color` 等排版。", parts: &[] },
    ElementDoc { tag: "rich_text", summary: "富文本段落容器", detail: "包裹多个 `span` 子片段，支持混排字重、颜色、行内代码与可点击链接。", parts: &[] },
    ElementDoc { tag: "span", summary: "富文本行内片段", detail: "放在 `rich_text` 内；支持 `code: true`、`link: \"https://...\"`、`on_click` 与文字样式属性。", parts: &[] },
    ElementDoc { tag: "overlay", summary: "锚点浮层容器", detail: "首个子节点为触发锚点，其余子节点为浮层内容；浮层自动通过逻辑父节点继承外层 `.aurs` 样式表。\n\n专属属性：`open`、`placement`、`offset`、`margin`、`modal`、`auto_focus`、`passthrough`、`on_dismiss`。", parts: &[] },
    ElementDoc { tag: "image", summary: "图片元素", detail: "通过 `src` 绑定图片路径或资源，配合 `fit` 控制缩放裁剪方式。", parts: &[] },
    ElementDoc { tag: "path", summary: "矢量路径元素", detail: "通过 `d` 传入 SVG 路径字符串，支持 `color` 填充、`stroke` 描边与 `stroke_range`。", parts: &[] },
    ElementDoc { tag: "text_field", summary: "单行文本输入框", detail: "双向绑定 `Signal<String>`；支持 `placeholder`、`password`、`select_on_focus`、`on_change`、`on_commit`、`on_submit`。", parts: &[] },
    ElementDoc { tag: "text_area", summary: "多行文本编辑框", detail: "双向绑定 `Signal<String>`；支持 `placeholder`、`accepts_tab`、`submit_key`、`on_change`。", parts: &[] },
    ElementDoc { tag: "button", summary: "基础按钮控件", detail: "支持首参文案或子节点，响应点击与键盘 `Enter`/`Space` 激活。", parts: &[] },
    ElementDoc { tag: "label", summary: "表单关联标签", detail: "通过 `target: focus_handle` 关联输入框或控件，点击标签自动聚焦目标控件。", parts: &[] },
    ElementDoc { tag: "checkbox", summary: "复选框控件", detail: "双向绑定 `Signal<bool>`，支持 `label` 与 `on_change`。", parts: &["box", "mark"] },
    ElementDoc { tag: "switch", summary: "切换开关控件", detail: "双向绑定 `Signal<bool>`，支持 `label` 与 `on_change`。", parts: &["track", "thumb"] },
    ElementDoc { tag: "slider", summary: "滑动条控件", detail: "双向绑定 `Signal<f32>`；支持 `min`、`max`、`step`、`direction` 与 `on_change`。", parts: &["track", "track_vertical", "fill", "thumb"] },
    ElementDoc { tag: "progress_bar", summary: "进度条控件", detail: "绑定 `0.0..=1.0` 进度值（静态数、信号或派生值）。", parts: &["fill"] },
    ElementDoc { tag: "number_field", summary: "数字微调输入框", detail: "双向绑定 `Signal<f64>`；支持 `min`、`max`、`step` 与 `on_change`。", parts: &["field", "button"] },
    ElementDoc { tag: "select", summary: "下拉选择框控件", detail: "双向绑定 `Signal<T>`；通过 `options: [(\"val\", \"标签\"), ...]` 提供选项，支持 `placeholder` 与 `on_change`。", parts: &["arrow", "list", "option", "mark"] },
    ElementDoc { tag: "segmented", summary: "分段选择控件", detail: "双向绑定 `Signal<T>`；将多个选项并排成切换条，通过 `options` 提供选项。", parts: &["item", "indicator"] },
    ElementDoc { tag: "radio_group", summary: "单选按钮组控件", detail: "双向绑定 `Signal<T>`；通过 `options` 提供选项，支持 `direction: row` 横向排列。", parts: &["row", "item", "circle", "mark"] },
    ElementDoc { tag: "date_picker", summary: "日期选择器控件", detail: "双向绑定日期值，支持 `placeholder` 与日历弹出面板。", parts: &["field", "button", "header", "nav", "weekday", "day", "footer", "action"] },
    ElementDoc { tag: "time_picker", summary: "时间选择器控件", detail: "双向绑定时间值，支持 `placeholder`、`show_seconds`、`twelve_hour`。", parts: &["field", "button", "column", "item"] },
    ElementDoc { tag: "color_picker", summary: "颜色选择器控件", detail: "双向绑定 `Signal<Color>`，点击展开调色面板。", parts: &["field", "button", "area", "hue", "alpha", "slider_track", "slider_thumb", "preview", "value_field", "format", "thumb", "swatch"] },
    ElementDoc { tag: "file_picker", summary: "文件选择器控件", detail: "双向绑定 `Signal<FileValue>`，支持 `title`、`clearable`、`droppable`。", parts: &["button", "label", "clear"] },
    ElementDoc { tag: "calendar", summary: "独立日历面板控件", detail: "直接内联展示月历视图并绑定日期信号。", parts: &["header", "nav", "weekday", "day", "footer", "action"] },
];

/// 简写属性文档表。
pub const SHORTHAND_DOCS: &[ExtraPropDoc] = &[
    ExtraPropDoc { name: "size", value_hint: "<len> [<len>]", summary: "同时设置 `width` 与 `height`（1 个值为正方形，2 个值为宽和高）" },
    ExtraPropDoc { name: "full_width", value_hint: "true | false", summary: "设为 `true` 时将宽度展开为 `100%`" },
    ExtraPropDoc { name: "full_height", value_hint: "true | false", summary: "设为 `true` 时将高度展开为 `100%`" },
    ExtraPropDoc { name: "full_size", value_hint: "true | false", summary: "设为 `true` 时将宽与高同时展开为 `100%`" },
    ExtraPropDoc { name: "radii", value_hint: "<tl> [<tr_bl> [<br> [<bl>]]]", summary: "分别设置四个角的圆角半径（顺序：左上、右上、右下、左下），支持 1～4 个数值" },
    ExtraPropDoc { name: "border", value_hint: "<width> <color>", summary: "同时设置向内绘制的 `border_width` 与 `border_color`（如 `1px $line`）" },
    ExtraPropDoc { name: "margin", value_hint: "<t> [<r> [<b> [<l>]]]", summary: "设置四边外边距，支持 1～4 个长度值" },
    ExtraPropDoc { name: "margin_x", value_hint: "<len>", summary: "同时设置 `margin_left` 与 `margin_right`" },
    ExtraPropDoc { name: "margin_y", value_hint: "<len>", summary: "同时设置 `margin_top` 与 `margin_bottom`" },
    ExtraPropDoc { name: "inset", value_hint: "<t> [<r> [<b> [<l>]]]", summary: "设置绝对定位四边偏移，支持 1～4 个长度值" },
    ExtraPropDoc { name: "inset_x", value_hint: "<len>", summary: "同时设置 `inset_left` 与 `inset_right`" },
    ExtraPropDoc { name: "inset_y", value_hint: "<len>", summary: "同时设置 `inset_top` 与 `inset_bottom`" },
    ExtraPropDoc { name: "grid_area", value_hint: "<name>", summary: "在两个轴上使用命名区域" },
    ExtraPropDoc { name: "position", value_hint: "<x> <y>", summary: "同时设置 `inset_left` 与 `inset_top`" },
    ExtraPropDoc { name: "image_position", value_hint: "<x> <y>", summary: "同时设置图片的水平和垂直对齐比例" },
    ExtraPropDoc { name: "translation", value_hint: "<x> <y>", summary: "同时设置渲染线程合成平移 `translation_x` 与 `translation_y`" },
    ExtraPropDoc { name: "transform_origin", value_hint: "<x> <y>", summary: "同时设置变换锚点比例 `transform_origin_x` 与 `transform_origin_y`" },
    ExtraPropDoc { name: "stroke_range", value_hint: "<start> <end>", summary: "同时设置矢量路径描边裁剪区间 `stroke_start` 与 `stroke_end`" },
    ExtraPropDoc { name: "transition", value_hint: "<prop> <dur> <curve>, ...", summary: "声明可打断的属性过渡动效（如 `background 150ms ease_out, scale spring(320ms, 0.8)`）" },
];

/// 仅在 `.aur` 元素上可用的通用指令属性。
pub const SPECIAL_ATTR_DOCS: &[ExtraPropDoc] = &[
    ExtraPropDoc { name: "class", value_hint: "<string>", summary: "静态类名、字符串绑定或插值。多个类名用空白分隔，随信号更新。" },
    ExtraPropDoc { name: "style", value_hint: r#""prop: value; ...""#, summary: "行内样式声明，与 .aurs 共用值语法。直接写在元素上的属性优先。" },
    ExtraPropDoc { name: "exit", value_hint: "\"<prop> <target> <dur> <curve>\"", summary: "声明条件卸载时的原地退场动画（如 `\"opacity 0 120ms ease_out\"`）" },
    ExtraPropDoc { name: "focus_handle", value_hint: "<FocusHandle>", summary: "绑定焦点句柄，可与 `label(target: ...)` 或 Rust 逻辑联动聚焦" },
    ExtraPropDoc { name: "container_name", value_hint: "\"<name>\"", summary: "将此元素的布局尺寸用于后代 @container 规则" },
    ExtraPropDoc { name: "part", value_hint: "\"<name>\"", summary: "为当前元素标注开放部位名，使外部 `.aurs` 可用 `::<name>` 精确选择" },
];

/// 全部 23 个内置事件文档表。
pub const EVENT_DOCS: &[EventDoc] = &[
    EventDoc { name: "on_click", signature: "fn()", summary: "主按钮点击或键盘获焦激活" },
    EventDoc { name: "on_secondary_click", signature: "fn()", summary: "次按钮（右键）点击" },
    EventDoc { name: "on_double_click", signature: "fn()", summary: "双击事件" },
    EventDoc { name: "on_middle_click", signature: "fn()", summary: "中键点击" },
    EventDoc { name: "on_change", signature: "fn(value)", summary: "控件值发生变化时触发（每次输入/拖动/切换）" },
    EventDoc { name: "on_commit", signature: "fn(value)", summary: "控件编辑提交完成时触发（如失焦或确认）" },
    EventDoc { name: "on_submit", signature: "fn(String)", summary: "输入框按下提交键（默认 Enter）时触发" },
    EventDoc { name: "on_dismiss", signature: "fn()", summary: "浮层点击外部区域或按 Esc 请求关闭时触发" },
    EventDoc { name: "on_hover", signature: "fn(bool)", summary: "指针进入或离开元素时触发" },
    EventDoc { name: "on_press", signature: "fn(bool)", summary: "元素按下状态切换时触发" },
    EventDoc { name: "on_focus", signature: "fn(bool)", summary: "元素焦点状态变化" },
    EventDoc { name: "on_keyboard_focus", signature: "fn(bool)", summary: "键盘导航焦点变化" },
    EventDoc { name: "on_pointer_down", signature: "fn(&PointerEvent)", summary: "指针按下" },
    EventDoc { name: "on_pointer_move", signature: "fn(&PointerEvent)", summary: "指针移动" },
    EventDoc { name: "on_pointer_up", signature: "fn(&PointerEvent)", summary: "指针松开" },
    EventDoc { name: "on_pointer_cancel", signature: "fn(&PointerEvent)", summary: "指针取消" },
    EventDoc { name: "on_pointer_enter", signature: "fn(&PointerEvent)", summary: "指针进入" },
    EventDoc { name: "on_pointer_leave", signature: "fn(&PointerEvent)", summary: "指针离开" },
    EventDoc { name: "on_pointer_down_capture", signature: "fn(&PointerEvent)", summary: "指针按下（捕获阶段）" },
    EventDoc { name: "on_pointer_move_capture", signature: "fn(&PointerEvent)", summary: "指针移动（捕获阶段）" },
    EventDoc { name: "on_pointer_up_capture", signature: "fn(&PointerEvent)", summary: "指针松开（捕获阶段）" },
    EventDoc { name: "on_key_down", signature: "fn(&KeyEvent)", summary: "按键按下" },
    EventDoc { name: "on_key_up", signature: "fn(&KeyEvent)", summary: "按键松开" },
    EventDoc { name: "on_key_down_capture", signature: "fn(&KeyEvent)", summary: "按键按下（捕获阶段）" },
    EventDoc { name: "on_key_up_capture", signature: "fn(&KeyEvent)", summary: "按键松开（捕获阶段）" },
    EventDoc { name: "on_wheel", signature: "fn(&WheelEvent)", summary: "滚轮滚动" },
    EventDoc { name: "on_wheel_capture", signature: "fn(&WheelEvent)", summary: "滚轮滚动（捕获阶段）" },
    EventDoc { name: "on_scroll", signature: "fn(&ScrollEvent)", summary: "滚动偏移变化" },
    EventDoc { name: "on_field_change", signature: "fn(&FieldChangeEvent)", summary: "表单项改值" },
    EventDoc { name: "on_field_change_capture", signature: "fn(&FieldChangeEvent)", summary: "表单项改值（捕获阶段）" },
    EventDoc { name: "on_drag", signature: "fn(&DragEvent)", summary: "拖动手势" },
    EventDoc { name: "on_drag_capture", signature: "fn(&DragEvent)", summary: "拖动手势（捕获阶段）" },
    EventDoc { name: "on_pinch", signature: "fn(&PinchEvent)", summary: "捏合手势" },
    EventDoc { name: "on_pinch_capture", signature: "fn(&PinchEvent)", summary: "捏合手势（捕获阶段）" },
    EventDoc { name: "on_rotate", signature: "fn(&RotateEvent)", summary: "旋转手势" },
    EventDoc { name: "on_rotate_capture", signature: "fn(&RotateEvent)", summary: "旋转手势（捕获阶段）" },
    EventDoc { name: "on_mount", signature: "fn()", summary: "元素首次挂载进视图树时触发" },
];

/// 7 种 `.aurs` 状态伪类文档表。
pub const STATE_DOCS: &[StateDoc] = &[
    StateDoc { name: "hover", summary: "指针悬停在元素上方" },
    StateDoc { name: "focus", summary: "元素处于键盘/输入焦点状态" },
    StateDoc { name: "pressed", summary: "元素正被鼠标或键盘按下" },
    StateDoc { name: "selected", summary: "选项、列表项或标签处于选中状态" },
    StateDoc { name: "checked", summary: "复选框、开关或单选项处于勾选状态" },
    StateDoc { name: "open", summary: "下拉框、折叠项或浮层触发器处于展开状态" },
    StateDoc { name: "disabled", summary: "控件处于禁用不可交互状态" },
];

/// 按挂载顺序匹配的结构伪类。
pub const POSITION_DOCS: &[StateDoc] = &[
    StateDoc { name: "first_child", summary: "同一父元素下的第一个子元素" },
    StateDoc { name: "last_child", summary: "同一父元素下的最后一个子元素" },
    StateDoc { name: "only_child", summary: "父元素下只有这个子元素时匹配" },
    StateDoc { name: "nth_child", summary: "从 1 开始按顺序匹配，例如 :nth_child(odd)、:nth_child(3n + 1)" },
    StateDoc { name: "nth_last_child", summary: "从末尾开始计数，例如 :nth_last_child(-n + 2) 匹配最后两项" },
];

/// 同一节点上的逻辑选择器组。
pub const GROUP_DOCS: &[StateDoc] = &[
    StateDoc { name: "is", summary: "匹配任一分支，取全部分支中的最高特异性，如 :is(.hot, button:hover)" },
    StateDoc { name: "where", summary: "匹配任一分支，不增加特异性，如 :where(.light, .quiet)" },
    StateDoc { name: "not", summary: "排除匹配任一分支的元素，如 :not(.quiet, :disabled)" },
];

pub(crate) fn pseudo_docs() -> impl Iterator<Item = &'static StateDoc> {
    STATE_DOCS.iter().chain(POSITION_DOCS).chain(GROUP_DOCS)
}

/// `@media` 和 `@container` 响应式条件文档表。
pub const MEDIA_DOCS: &[MediaDoc] = &[
    MediaDoc { name: "short", snippet: "short", summary: "矮屏" },
    MediaDoc { name: "medium_height", snippet: "medium_height", summary: "中等高度" },
    MediaDoc { name: "tall", snippet: "tall", summary: "高屏" },
    MediaDoc { name: "portrait", snippet: "portrait", summary: "高度大于宽度" },
    MediaDoc { name: "square", snippet: "square", summary: "宽高相同" },
    MediaDoc { name: "landscape", snippet: "landscape", summary: "宽度大于高度" },
    MediaDoc { name: "min_scale", snippet: "min_scale: 2", summary: "最小缩放因子" },
    MediaDoc { name: "max_scale", snippet: "max_scale: 2", summary: "最大缩放因子" },
    MediaDoc { name: "min_aspect_ratio", snippet: "min_aspect_ratio: 16/9", summary: "最小宽高比" },
    MediaDoc { name: "max_aspect_ratio", snippet: "max_aspect_ratio: 16/9", summary: "最大宽高比" },
    MediaDoc { name: "min_width", snippet: "min_width: 800px", summary: "窗口逻辑宽度大于等于阈值" },
    MediaDoc { name: "max_width", snippet: "max_width: 760px", summary: "窗口逻辑宽度小于等于阈值" },
    MediaDoc { name: "min_height", snippet: "min_height: 600px", summary: "窗口逻辑高度大于等于阈值" },
    MediaDoc { name: "max_height", snippet: "max_height: 500px", summary: "窗口逻辑高度小于等于阈值" },
    MediaDoc { name: "compact", snippet: "compact", summary: "窗口处于紧凑尺寸档（`SizeClass::Compact`）" },
    MediaDoc { name: "regular", snippet: "regular", summary: "窗口处于中等尺寸档（`SizeClass::Regular`）" },
    MediaDoc { name: "wide", snippet: "wide", summary: "窗口处于宽屏尺寸档（`SizeClass::Wide`）" },
    MediaDoc { name: "dark", snippet: "dark", summary: "当前窗口为深色外观" },
    MediaDoc { name: "light", snippet: "light", summary: "当前窗口为浅色外观" },
    MediaDoc { name: "reduced_motion", snippet: "reduced_motion", summary: "系统开启减弱动态效果偏好" },
];

/// 常用过渡曲线提示。
pub const TRANSITION_CURVES: &[(&str, &str)] = &[
    ("ease_out", "标准缓出曲线（推荐用于大多数交互反馈）"),
    ("ease_in", "标准缓入曲线（适合退场）"),
    ("ease_in_out", "对称缓入缓出曲线"),
    ("linear", "线性匀速过渡"),
    ("cubic_bezier(0.2, 0, 0.2, 1)", "自定义三次贝塞尔曲线"),
    ("smooth", "平滑弹簧预设"),
    ("snappy", "快速弹簧预设"),
    ("bouncy", "回弹弹簧预设"),
    ("spring(320ms, 0.8)", "物理弹簧曲线 `spring(时长, 阻尼比)`"),
];

/// 查找内置元素文档。
pub fn element_doc(tag: &str) -> Option<&'static ElementDoc> {
    ELEMENT_DOCS.iter().find(|e| e.tag == tag)
}

/// 查找内置元素架构规格。
pub fn element_spec(tag: &str) -> Option<&'static ElementSpec> {
    schema::element_spec(tag)
}

/// 查找简写或通用元素指令文档。
pub fn extra_prop_doc(name: &str) -> Option<&'static ExtraPropDoc> {
    SHORTHAND_DOCS.iter().chain(SPECIAL_ATTR_DOCS.iter()).find(|p| p.name == name)
}

/// 查找内置事件文档。
pub fn event_doc(name: &str) -> Option<&'static EventDoc> {
    EVENT_DOCS.iter().find(|e| e.name == name)
}

/// 查找状态伪类文档。
pub fn state_doc(name: &str) -> Option<&'static StateDoc> {
    STATE_DOCS.iter().find(|s| s.name == name)
}

/// 查找 `@media` 条件文档。
pub fn media_doc(name: &str) -> Option<&'static MediaDoc> {
    MEDIA_DOCS.iter().find(|m| m.name == name)
}

/// 收集全部内置控件的去重 `::part` 部位名（按部位 -> 所属控件列表）。
pub fn builtin_part_owners(part: &str) -> Vec<&'static str> {
    let mut owners = Vec::new();
    for el in ELEMENT_DOCS {
        if el.parts.contains(&part) {
            owners.push(el.tag);
        }
    }
    // 表格与通用部位补充
    if matches!(part, "header" | "divider" | "header_cell" | "row" | "cell" | "resizer") && !owners.contains(&"table") {
        owners.push("table");
    }
    owners
}

/// 列出全部常见内置控件的去重部位名。
pub fn all_builtin_parts() -> Vec<&'static str> {
    let mut parts: Vec<&'static str> = Vec::new();
    for el in ELEMENT_DOCS {
        for &p in el.parts {
            if !parts.contains(&p) {
                parts.push(p);
            }
        }
    }
    for extra in ["header", "divider", "header_cell", "cell", "resizer"] {
        if !parts.contains(&extra) {
            parts.push(extra);
        }
    }
    parts
}

/// 读取调色板令牌在浅色与深色模式下的默认十六进制表示及浅色 RGBA。
pub fn palette_token_colors(name: &str) -> Option<(String, String, [f32; 4])> {
    let pick = markup::palette_picker(name)?;
    let light = pick(&Palette::LIGHT);
    let dark = pick(&Palette::DARK);
    let [r, g, b, a] = light.0;
    let rgba = [f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0, f32::from(a) / 255.0];
    Some((format_hex(light.0), format_hex(dark.0), rgba))
}

/// 读取主题尺寸令牌的默认数值。
pub fn metric_token_default(name: &str) -> Option<f32> {
    let pick = markup::metric_picker(name)?;
    Some(pick(&Metrics::default()))
}

fn format_hex([r, g, b, a]: [u8; 4]) -> String {
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

/// 生成核心属性的 Markdown 悬停文档（直接从 `aureole-core` 读取元数据）。
pub fn core_prop_markdown(name: &str) -> Option<String> {
    let id = PropId::from_name(name)?;
    let meta = id.metadata();
    let mut md = format!("```text\n{name}: {}\n```\n\n{}", meta.value_type, meta.doc);
    let mut flags = Vec::new();
    if meta.styleable {
        flags.push("可用于 `.aurs`");
    } else {
        flags.push("仅用于 `.aur` 元素");
    }
    if meta.inherited {
        flags.push("子孙继承");
    }
    if let Some(anim) = meta.animation {
        if anim.composited {
            flags.push("可动画（渲染线程合成加速）");
        } else {
            flags.push("可动画");
        }
    }
    md.push_str(&format!("\n\n**特性**：{}", flags.join(" · ")));
    let choices = meta.choices();
    if !choices.is_empty() {
        let joined = choices.iter().map(|c| format!("`{c}`")).collect::<Vec<_>>().join("、");
        md.push_str(&format!("\n\n**可选值**：{joined}"));
    }
    Some(md)
}

/// 生成主题令牌 `$token` 的 Markdown 悬停文档。
pub fn token_markdown(name: &str) -> Option<String> {
    if let Some((light, dark, _)) = palette_token_colors(name) {
        return Some(format!(
            "```text\n${name}  (动态调色板颜色令牌)\n```\n\n随浅色/深色外观与强调色自动实时响应。\n\n- 浅色默认：`{light}`\n- 深色默认：`{dark}`"
        ));
    }
    if let Some(val) = metric_token_default(name) {
        let unit = if name == "disabled_opacity" { "" } else { "px" };
        return Some(format!(
            "```text\n${name}  (动态主题尺寸令牌)\n```\n\n随外观疏密与圆角档位自动实时响应。\n\n- 默认值：`{val}{unit}`"
        ));
    }
    None
}

/// 判断核心属性的值是否偏向颜色（用于值补全优先推荐颜色令牌）。
pub fn prop_expects_color(prop: &str) -> bool {
    matches!(prop, "border" | "shadow")
        || schema::prop_spec(prop).is_some_and(|s| matches!(s.kind, PropKind::Color | PropKind::Fill))
}

/// 判断核心属性的值是否偏向长度/尺寸（用于值补全推荐尺寸令牌与 `calc(...)`）。
pub fn prop_expects_length(prop: &str) -> bool {
    matches!(
        prop,
        "size" | "margin" | "margin_x" | "margin_y" | "inset" | "inset_x" | "inset_y" | "position"
            | "radius" | "radii" | "radius_top_left" | "radius_top_right" | "radius_bottom_right"
            | "radius_bottom_left" | "font_size"
    )
        || schema::prop_spec(prop).is_some_and(|s| matches!(s.kind, PropKind::Length))
}

/// 控件专属额外属性的简要说明。
pub fn extra_attr_summary(tag: &str, attr: &str) -> Option<&'static str> {
    Some(match (tag, attr) {
        ("slot", "of") => "要嵌入的 Rust 视图方法名（返回 `impl View` 或 `Element`）",
        ("text" | "span", "value") => "文本内容表达式",
        ("span", "code") => "以行内代码胶囊样式渲染该片段",
        ("span", "link") => "将片段渲染为可点击链接",
        ("overlay", "open") => "控制浮层开关状态的布尔表达式或 `Signal<bool>`",
        ("overlay", "placement") => "浮层相对锚点的放置方向（如 `\"bottom_start\"`）",
        ("overlay", "offset") => "浮层与锚点之间的像素间距",
        ("overlay", "margin") => "浮层与窗口边缘的避障安全边距",
        ("overlay", "modal") => "是否作为模态浮层阻止底层交互",
        ("overlay", "auto_focus") => "展开时是否自动聚焦浮层内容",
        ("overlay", "passthrough") => "是否允许指针穿透浮层空白区",
        ("image", "src") => "图片文件路径或资源",
        ("path", "d") => "SVG 路径指令字符串",
        ("label", "target") => "关联的 `FocusHandle`，点击标签时聚焦目标输入控件",
        (_, "value") => "控件主值绑定（`Signal<T>` 或表达式）",
        (_, "label") => "控件显示文案",
        (_, "min") => "允许的最小值",
        (_, "max") => "允许的最大值",
        (_, "step") => "调整步长",
        ("slider" | "radio_group", "direction") => "排列方向，横向 row 或竖向 column",
        ("calendar" | "date_picker", "show_today_button") => "是否显示今天按钮",
        ("time_picker", "show_now_button") => "是否显示现在按钮",
        ("color_picker", "alpha_enabled") => "是否允许调节透明度",
        ("color_picker", "show_value_field") => "是否显示颜色输入框",
        (_, "options") => "选项列表，如 `[(\"a\", \"选项 A\"), (\"b\", \"选项 B\")]`",
        ("time_picker", "show_seconds") => "是否显示秒选择列",
        ("time_picker", "twelve_hour") => "是否使用 12 小时制",
        ("file_picker", "title") => "系统文件选择对话框标题",
        ("file_picker", "clearable") => "是否显示清空已选文件的按钮",
        ("file_picker", "droppable") => "是否支持从外部拖放文件到控件上",
        _ => return None,
    })
}
