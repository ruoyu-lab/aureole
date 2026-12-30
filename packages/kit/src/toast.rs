//! 轻提示：窗口边缘或四角的一条非阻塞反馈（默认底部居中，支持 [`ToastPosition`] 切到左上/顶中/右上/左下/底中/右下），
//! 支持快捷调用 [`toast`] 与富构建器 [`Toast`]（语义色 [`Tone`]、图标、动作按钮、自定义停留时长、显示位置、
//! 手动关闭句柄 [`ToastHandle`] 及无头自定义视图 [`toast_view`]）。
//!
//! 提示不抢焦点；危险/错误语义通过 `Role::Alert` + `Live::Assertive` 立即播报，其余通过 `Role::Status` + `Live::Polite` 播报。

use std::rc::Rc;
use std::time::Duration;

use aureole::prelude::*;

use crate::Tone;
use crate::parts::toast as part;

/// 默认轻提示停留时长
pub(crate) const DEFAULT_DURATION: Duration = Duration::from_millis(2600);

/// 轻提示在窗口中的显示位置（默认 [`ToastPosition::BottomCenter`]）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ToastPosition {
    /// 左上角
    TopLeft,
    /// 顶部居中
    TopCenter,
    /// 右上角
    TopRight,
    /// 左下角
    BottomLeft,
    /// 底部居中（默认）
    #[default]
    BottomCenter,
    /// 右下角
    BottomRight,
}

impl ToastPosition {
    /// 全部六个可选方位（按上排左→右、下排左→右排列）
    pub const ALL: [Self; 6] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];

    /// 是否位于窗口顶部一行
    pub const fn is_top(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopCenter | Self::TopRight)
    }

    /// 堆叠容器的水平对齐方式
    pub(crate) const fn align(self) -> Align {
        match self {
            Self::TopLeft | Self::BottomLeft => Align::Start,
            Self::TopCenter | Self::BottomCenter => Align::Center,
            Self::TopRight | Self::BottomRight => Align::End,
        }
    }

    /// 对应浮层的定位方向
    pub(crate) const fn placement(self) -> Placement {
        match self {
            Self::TopLeft => Placement::bottom().start(),
            Self::TopCenter => Placement::bottom(),
            Self::TopRight => Placement::bottom().end(),
            Self::BottomLeft => Placement::top().start(),
            Self::BottomCenter => Placement::top(),
            Self::BottomRight => Placement::top().end(),
        }
    }

    /// 对应窗口内的锚点坐标（按上下左右安全区避开标题栏/红绿灯、侧栏、浮起留白与状态栏，保证四边严格等距 8px）
    pub(crate) fn anchor(self, size: [f32; 2], insets: [f32; 4]) -> [f32; 2] {
        const EDGE: f32 = 8.0;
        let [w, h] = size;
        let [top_in, right_in, bottom_in, left_in] = insets;
        let left = left_in.max(0.0) + EDGE;
        let right = (w - right_in.max(0.0) - EDGE).max(left);
        let center_x = (left + right) * 0.5;
        let top = top_in.max(0.0) + EDGE;
        let bottom = (h - bottom_in.max(0.0) - EDGE).max(top);
        match self {
            Self::TopLeft => [left, top],
            Self::TopCenter => [center_x, top],
            Self::TopRight => [right, top],
            Self::BottomLeft => [left, bottom],
            Self::BottomCenter => [center_x, bottom],
            Self::BottomRight => [right, bottom],
        }
    }
}

type IconFn = Rc<dyn Fn() -> Element>;

#[derive(Clone, Default)]
pub(crate) struct ToastStyles {
    pub root: Style,
    pub icon: Style,
    pub text: Style,
    pub action: Style,
    pub close: Style,
}

#[derive(Clone)]
pub(crate) struct ToastRecord {
    pub id: u64,
    pub window: Option<WindowHandle>,
    pub position: ToastPosition,
    pub text: String,
    pub tone: Tone,
    pub icon: Option<IconFn>,
    pub action: Option<(String, Rc<dyn Fn()>)>,
    pub closable: bool,
    pub styles: ToastStyles,
}

/// 已显示轻提示的控制句柄（`Copy`）：可查询是否仍在显示或提前关闭
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ToastHandle {
    id: u64,
}

impl ToastHandle {
    pub(crate) fn new(id: u64) -> Self {
        Self { id }
    }

    /// 立即关闭这条轻提示（已关闭时无操作）
    pub fn dismiss(self) {
        crate::host::dismiss_toast(self.id);
    }

    /// 这条轻提示此刻是否仍显示在界面上，响应式
    pub fn is_open(self) -> bool {
        crate::host::is_toast_open(self.id)
    }
}

/// 轻提示的无头状态（`Copy`）：供 [`toast_view`] 完全替换轻提示默认外观时读取内容、语义、图标与执行动作/关闭
#[derive(Clone, Copy)]
pub struct ToastState {
    shared: crate::Stored<ToastRecord>,
}

impl ToastState {
    pub(crate) fn new(record: ToastRecord) -> Self {
        Self { shared: crate::Stored::new(record) }
    }

    /// 轻提示唯一编号
    pub fn id(self) -> u64 {
        self.shared.get().id
    }

    /// 提示文字
    pub fn text(self) -> String {
        self.shared.get().text.clone()
    }

    /// 语义色调（中性 / 信息 / 成功 / 警告 / 危险）
    pub fn tone(self) -> Tone {
        self.shared.get().tone
    }

    /// 这条轻提示的显示方位
    pub fn position(self) -> ToastPosition {
        self.shared.get().position
    }

    /// 是否设置了前置图标
    pub fn has_icon(self) -> bool {
        self.shared.get().icon.is_some()
    }

    /// 构建前置图标元素（未设置时返回 `None`）
    pub fn icon(self) -> Option<Element> {
        self.shared.get().icon.as_ref().map(|f| f())
    }

    /// 动作按钮文字（未设置动作时返回 `None`）
    pub fn action_label(self) -> Option<String> {
        self.shared.get().action.as_ref().map(|(label, _)| label.clone())
    }

    /// 是否显示关闭按钮
    pub fn is_closable(self) -> bool {
        self.shared.get().closable
    }

    /// 这条轻提示此刻是否仍显示，响应式
    pub fn is_open(self) -> bool {
        crate::host::is_toast_open(self.shared.get().id)
    }

    /// 对应的控制句柄
    pub fn handle(self) -> ToastHandle {
        ToastHandle { id: self.shared.get().id }
    }

    /// 无障碍角色：危险提示报 `Role::Alert`，其余报 `Role::Status`
    pub fn role(self) -> Role {
        if self.shared.get().tone == Tone::Danger { Role::Alert } else { Role::Status }
    }

    /// 无障碍实时区域级别：危险提示立即打断播报（`Live::Assertive`），其余礼貌播报（`Live::Polite`）
    pub fn live(self) -> Live {
        if self.shared.get().tone == Tone::Danger { Live::Assertive } else { Live::Polite }
    }

    /// 触发轻提示附带的动作回调（在作用域外运行）并关闭本条轻提示；有动作时返回 `true`
    pub fn trigger_action(self) -> bool {
        let (id, cb) = {
            let r = self.shared.get();
            let Some((_, cb)) = &r.action else { return false };
            (r.id, Rc::clone(cb))
        };
        crate::host::dismiss_toast(id);
        aureole::detached(move || cb());
        true
    }

    /// 立即关闭本条轻提示
    pub fn dismiss(self) {
        crate::host::dismiss_toast(self.shared.get().id);
    }

    pub(crate) fn styles(self) -> ToastStyles {
        self.shared.get().styles.clone()
    }
}

/// 富轻提示构建器：支持语义色调、图标、操作按钮、自定义停留时长、常驻模式与局部样式覆写，调用 [`.show()`](Self::show) 弹出并拿到 [`ToastHandle`]
///
/// ```no_run
/// # use std::time::Duration;
/// # use aureole_kit::prelude::*;
/// let handle = Toast::success("已删除 3 条记录")
///     .action("撤销", || {})
///     .duration(Duration::from_secs(4))
///     .show();
/// handle.dismiss();
/// ```
pub struct Toast {
    text: String,
    tone: Tone,
    position: Option<ToastPosition>,
    icon: Option<IconFn>,
    action: Option<(String, Rc<dyn Fn()>)>,
    duration: Option<Duration>,
    closable: Option<bool>,
    styles: ToastStyles,
}

impl Toast {
    /// 创建一条中性轻提示（默认停留 2.6 秒）
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: Tone::Neutral,
            position: None,
            icon: None,
            action: None,
            duration: Some(DEFAULT_DURATION),
            closable: None,
            styles: ToastStyles::default(),
        }
    }

    /// 创建一条强调语义轻提示
    pub fn accent(text: impl Into<String>) -> Self {
        Self::new(text).tone(Tone::Accent)
    }

    /// 创建一条成功语义轻提示
    pub fn success(text: impl Into<String>) -> Self {
        Self::new(text).tone(Tone::Success)
    }

    /// 创建一条警告语义轻提示
    pub fn warning(text: impl Into<String>) -> Self {
        Self::new(text).tone(Tone::Warning)
    }

    /// 创建一条危险/错误语义轻提示（自动以 `Role::Alert` + `Live::Assertive` 播报）
    pub fn danger(text: impl Into<String>) -> Self {
        Self::new(text).tone(Tone::Danger)
    }

    /// 设置语义色调
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// 指定本条轻提示在窗口中的显示位置（未设时使用全局默认 [`toast_position`]）
    pub fn position(mut self, position: ToastPosition) -> Self {
        self.position = Some(position);
        self
    }

    /// 设置前置图标（如 `.icon(icons::check)`）
    pub fn icon<V: View>(mut self, icon: impl Fn() -> V + 'static) -> Self {
        self.icon = Some(Rc::new(move || icon().into_element()));
        self
    }

    /// 附带一个可点击的操作按钮（如“撤销”“查看详情”）；点击后在作用域外执行回调并关闭轻提示
    pub fn action(mut self, label: impl Into<String>, on_click: impl Fn() + 'static) -> Self {
        self.action = Some((label.into(), Rc::new(on_click)));
        self
    }

    /// 设置自动关闭前的停留时长
    pub fn duration(mut self, duration: Duration) -> Self {
        self.duration = Some(duration);
        self
    }

    /// 设为常驻轻提示（不自动消失，需用户点关闭或代码调用 [`ToastHandle::dismiss`]）；默认自动显示关闭按钮
    pub fn persistent(mut self) -> Self {
        self.duration = None;
        self
    }

    /// 是否显示右侧关闭按钮（定时轻提示默认 `false`，常驻轻提示默认 `true`）
    pub fn closable(mut self, closable: bool) -> Self {
        self.closable = Some(closable);
        self
    }

    /// 覆写轻提示外框样式
    pub fn style(mut self, style: &Style) -> Self {
        self.styles.root = self.styles.root.extend(style);
        self
    }

    /// 覆写前置图标容器样式
    pub fn icon_style(mut self, style: &Style) -> Self {
        self.styles.icon = self.styles.icon.extend(style);
        self
    }

    /// 覆写提示文字样式
    pub fn text_style(mut self, style: &Style) -> Self {
        self.styles.text = self.styles.text.extend(style);
        self
    }

    /// 覆写操作按钮样式
    pub fn action_style(mut self, style: &Style) -> Self {
        self.styles.action = self.styles.action.extend(style);
        self
    }

    /// 覆写关闭按钮样式
    pub fn close_style(mut self, style: &Style) -> Self {
        self.styles.close = self.styles.close.extend(style);
        self
    }

    /// 弹出轻提示并返回可提前关闭或查询状态的 [`ToastHandle`]
    pub fn show(self) -> ToastHandle {
        let closable = self.closable.unwrap_or(self.duration.is_none());
        let position = self.position.unwrap_or_else(crate::host::toast_position_untracked);
        let id = crate::host::next_id();
        let window = current_window();
        let record = ToastRecord {
            id,
            window,
            position,
            text: self.text,
            tone: self.tone,
            icon: self.icon,
            action: self.action,
            closable,
            styles: self.styles,
        };
        crate::host::push_toast_record(record, self.duration)
    }
}

/// 快捷显示一条中性轻提示（在调用它的窗口里，2.6 秒后自动消失）。需要语义色调、图标、操作按钮、位置或手动关闭时用 [`Toast`]
pub fn toast(text: impl Into<String>) {
    let _ = Toast::new(text).show();
}

/// 设置全局默认轻提示显示位置（影响后续未单独指定 `.position(..)` 的 [`toast`] 与 [`Toast`]）
pub fn set_toast_position(position: ToastPosition) {
    crate::host::set_toast_position(position);
}

/// 读取当前全局默认轻提示显示位置（响应式）
pub fn toast_position() -> ToastPosition {
    crate::host::toast_position()
}

/// 替换当前窗口里轻提示的默认界面（第 3 层无头定制），作用域清理时自动还原默认界面
pub fn toast_view<V: View>(view: impl Fn(ToastState) -> V + 'static) {
    crate::host::register_toast_view(Rc::new(move |state| view(state).into_element()));
}

/// 默认轻提示渲染视图（仅调用 [`ToastState`] 公开方法与部位样式）
pub(crate) fn render_default(state: ToastState) -> Element {
    let styles = state.styles();
    let has_trailing = state.action_label().is_some() || state.is_closable();
    let mut el = row()
        .style(&part::ROOT.style())
        .style(&tone_style(state.tone()))
        .style_when(has_trailing, &Style::new().padding_right(8))
        .style(&styles.root)
        .name("toast")
        .accessibility_role(state.role())
        .accessibility_live(state.live());

    if let Some(icon) = state.icon() {
        let mut slot = row();
        if !aureole::theme::is_unstyled() && let Some(color) = tone_accent(state.tone()) {
            slot = slot.color(color);
        }
        el = el.child(slot.style(&part::ICON.style()).style(&styles.icon).child(icon));
    }

    el = el.child(text(state.text()).style(&part::TEXT.style()).style(&styles.text).name("toast:text"));

    if let Some(label) = state.action_label() {
        el = el.child(
            row()
                .style(&part::ACTION.style())
                .style(&styles.action)
                .name("toast:action")
                .focusable(true)
                .accessibility_role(Role::Button)
                .accessibility_name(label.clone())
                .on_click(move || {
                    state.trigger_action();
                })
                .child(text(label)),
        );
    }

    if state.is_closable() {
        el = el.child(
            row()
                .style(&part::CLOSE.style())
                .style(&styles.close)
                .name("toast:close")
                .focusable(true)
                .accessibility_role(Role::Button)
                .accessibility_name(|| crate::texts::with_kit_texts(|t| t.close.clone()))
                .on_click(move || state.dismiss())
                .child(crate::glyphs::close(11.0)),
        );
    }

    el
}

fn tone_style(t: Tone) -> Style {
    match t {
        Tone::Neutral => Style::new(),
        Tone::Accent => part::TONE_ACCENT.style(),
        Tone::Success => part::TONE_SUCCESS.style(),
        Tone::Warning => part::TONE_WARNING.style(),
        Tone::Danger => part::TONE_DANGER.style(),
    }
}

fn tone_accent(t: Tone) -> Option<impl Fn() -> Color + 'static> {
    use aureole::theme::tone as palette_tone;
    match t {
        Tone::Neutral => None,
        Tone::Accent => Some(palette_tone(|p| p.accent)),
        Tone::Success => Some(palette_tone(|p| p.success)),
        Tone::Warning => Some(palette_tone(|p| p.warning)),
        Tone::Danger => Some(palette_tone(|p| p.danger)),
    }
}
