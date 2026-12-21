//! Aureole 声明式视图（`.aur`）与样式表（`.aurs`）的运行期引擎。
//!
//! 职责边界：
//! - [`compile_sheet`] / [`compile_sheet_ir`]：把 `.aurs` 编译为带动态主题令牌与 `calc(...)` 的 [`aureole_core::StyleSheet`]；
//! - [`ViewBindings`] / [`Val`] / [`IntoBinding`]：为调试期热重载提供与 `.rs` 状态解耦的绑定表；
//! - [`render_view`]：把统一 [`markup_syntax::ViewIr`] 解释构造成实时响应的 [`aureole_core::Element`]；
//! - [`HotSession`] 按路径管理视图和样式依赖，整组校验成功才更新预览。

pub mod bindings;
pub mod hot;
#[cfg(feature = "devtools")]
mod origin;
pub mod runtime;
pub mod sheet;
mod template;

pub use bindings::{
    ActionFn, BindProbe, BindProbeFallback, BindProbeHit, BindProbeSlot, Binding, ClosureReturn,
    ComponentFactory, ComponentProps, FromVal, IntoBinding, PropFn,
    PropVal, ReadPropValue, SlotFn, TypedPropError, Val, ViewBindings, ViewChoice, ViewMethodsBridge, apply_exit_spec, apply_transition_spec,
    build_radio_group, build_select, build_segmented, parse_placement,
};
pub use hot::{HotSession, Reload, ReloadStats, SourceResolver};
pub use runtime::{eval_expr, render_node, render_view};
pub use sheet::{
    compile_sheet, compile_sheet_ir, compile_style_ir, compile_sheet_with_imports, metric_picker,
    palette_picker,
};

/// 内部宏：依据 `aureole-markup` 是否启用 `debug_assertions + devtools` 在编译期择一展开热重载分支或零开销静态分支。
#[doc(hidden)]
#[cfg(all(debug_assertions, feature = "devtools"))]
#[macro_export]
macro_rules! __dispatch_backend {
    (hot: { $($hot:tt)* }, static: { $($st:tt)* }) => {{
        $($hot)*
    }};
}

/// 内部宏：依据 `aureole-markup` 是否启用 `debug_assertions + devtools` 在编译期择一展开热重载分支或零开销静态分支。
#[doc(hidden)]
#[cfg(not(all(debug_assertions, feature = "devtools")))]
#[macro_export]
macro_rules! __dispatch_backend {
    (hot: { $($hot:tt)* }, static: { $($st:tt)* }) => {{
        $($st)*
    }};
}

// 供过程宏展开代码稳定引用的底层重导出
#[doc(hidden)]
pub mod __private {
    pub use markup_syntax::MediaCondIr;
    pub use crate::sheet::{animation_track, matches_media};
    #[cfg(feature = "devtools")]
    pub use crate::hot::disk::{watch_sheet, watch_view};
    use aureole_core::property::PropId;
    use aureole_core::{Element, Length, Style};

    pub use animation::{Curve, Spring, Tween};

    // 宏的单个声明失败时只跳过这一项，已设置的属性与子元素都要保留。
    fn parsed<T: crate::template::Target>(
        target: T,
        id: PropId,
        text: &str,
        at: &str,
        set: impl FnOnce(T, PropId, &str) -> Result<T, aureole_core::property::ParseError>,
    ) -> T {
        let result = crate::template::Template::prepare(id, text).and_then(|template| {
            if template.is_none() {
                id.metadata().parse(text).map_err(|err| err.to_string())?;
            }
            Ok(template)
        });
        match result {
            Ok(Some(template)) => template.apply(target),
            Ok(None) => set(target, id, text).unwrap_or_else(|e| unreachable!("{e:?}")),
            Err(error) => {
                tracing::warn!("{at}：`{}` 的值“{text}”不对（{error}），没有设", id.name());
                target
            }
        }
    }

    /// 视图属性的文字值。
    pub fn element_parsed(el: Element, id: PropId, text: &str, at: &str) -> Element {
        parsed(el, id, text, at, Element::set_parsed)
    }

    /// 样式声明的文字值。
    pub fn style_parsed(style: Style, id: PropId, text: &str, at: &str) -> Style {
        parsed(style, id, text, at, Style::set_parsed)
    }

    /// 富文本片段不单独挂载元素，静态与热重载都直接应用片段支持的文字声明。
    pub fn span_declaration(span: aureole_core::Span, name: &str, value: &str) -> aureole_core::Span {
        use aureole_core::property::PropType;
        use aureole_core::theme;
        if let Some(token) = value.strip_prefix('$') {
            if name == "color" && let Some(pick) = crate::palette_picker(token) {
                return span.color(theme::tone(pick));
            }
            if let Some(pick) = crate::metric_picker(token) {
                let read = move || pick(&theme::theme().current_metrics());
                return match name {
                    "font_size" => span.font_size(read),
                    "font_weight" => span.font_weight(read),
                    _ => span,
                };
            }
        }
        let scalar = markup_syntax::values::scalar(name, value);
        match (name, scalar.parse::<f32>()) {
            ("font_size", Ok(value)) => span.font_size(value),
            ("font_weight", Ok(value)) => span.font_weight(value),
            ("letter_spacing", Ok(value)) => span.letter_spacing(value),
            ("font_family", _) => span.font_family(scalar.to_owned()),
            ("italic", _) => span.italic(scalar == "true"),
            ("strikethrough", _) => span.strikethrough(scalar == "true"),
            ("underline", _) => span.underline(scalar == "true"),
            ("color", _) => match scene::Color::parse(scalar) {
                Ok(color) => span.color(color),
                Err(_) => span,
            },
            _ => span,
        }
    }

    /// 样式表里的 `transition: 属性 时长 ..`：属性不能做动画时记警告、跳过
    pub fn style_transition(style: Style, id: PropId, curve: impl Into<animation::Curve>, at: &str) -> Style {
        match aureole_core::Property::from_id(id) {
            Some(property) => style.transition(property, curve),
            None => {
                tracing::warn!("{at}：`{}` 不能做过渡动画，`transition` 里的这一项没有设", id.metadata().name);
                style
            }
        }
    }

    /// 名字在不在表里（编译时查 `.aur` 用到的方法名，`const` 里用）
    pub const fn contains_name(list: &[&str], name: &str) -> bool {
        let mut i = 0;
        while i < list.len() {
            let (a, b) = (list[i].as_bytes(), name.as_bytes());
            if a.len() == b.len() {
                let mut j = 0;
                while j < a.len() && a[j] == b[j] {
                    j += 1;
                }
                if j == a.len() {
                    return true;
                }
            }
            i += 1;
        }
        false
    }

    /// `.aur` 里的 `calc("..")`：不对时记警告，当成 `auto`
    pub fn calc_or_auto(text: &str, at: &str) -> Length {
        aureole_core::calc(text).unwrap_or_else(|e| {
            tracing::warn!("{at}：calc(\"{text}\") 不对（{e}），按 auto");
            Length::Auto
        })
    }
    pub use aureole_core as core;
    pub use controls;
    pub use markup_syntax as syntax;
    pub use reactive;
    pub use scene;
}
