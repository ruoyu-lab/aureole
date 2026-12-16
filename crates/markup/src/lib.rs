//! Aureole 声明式视图（`.aur`）与样式表（`.aurs`）的运行期引擎。
//!
//! 职责边界：
//! - [`compile_sheet`] / [`compile_sheet_ir`]：把 `.aurs` 编译为带动态主题令牌与 `calc(...)` 的 [`aureole_core::StyleSheet`]；
//! - [`ViewBindings`] / [`Val`] / [`IntoBinding`]：为调试期热重载提供与 `.rs` 状态解耦的绑定表；
//! - [`render_view`]：把统一 [`markup_syntax::ViewIr`] 解释构造成实时响应的 [`aureole_core::Element`]；
//! - [`HotSession`]（及启用 `devtools` 特性后的 `live_view` / `live_style_sheet`）：
//!   支持改 `.aurs` 原地热换零重建、改 `.aur` 保留全部 `Signal` 状态零丢失、语法出错不崩溃并浮现精准行列提示条。

pub mod bindings;
pub mod hot;
pub mod runtime;
pub mod sheet;

pub use bindings::{
    ActionFn, BindProbe, BindProbeFallback, BindProbeHit, BindProbeSlot, Binding, ClosureReturn,
    ComponentFactory, ComponentProps, DEFAULT_SLOT, FromVal, IntoBinding, MaybeIntoBinding, PropFn,
    PropVal, ReadPropValue, SlotFn, TypedPropError, Val, ViewBindings, ViewMethodsBridge, apply_exit_spec,
    build_radio_group, build_select, build_segmented, key_event_name, lookup_component,
    parse_placement, register_component,
};
#[cfg(feature = "devtools")]
pub use hot::{live_style_sheet, live_view};
pub use hot::{HotSession, SourceResolver};
pub use runtime::{CompiledAurComponent, SharedViewIr, eval_expr, render_node, render_view};
pub use sheet::{
    compile_sheet, compile_sheet_ir, compile_sheet_with_imports, merge_sheets, metric_picker,
    palette_picker, parse_curve,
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
    use aureole_core::property::PropId;
    use aureole_core::{Element, Length, Style};

    pub use animation::{Curve, Spring, Tween};

    /// 写成字符串的长度（`width: "calc(100% - 24px)"`）：编译时查过结构，核心再解析一遍；
    /// 还是不对时记警告、不设这个属性，不会让界面崩掉
    pub fn set_length_text(el: Element, id: PropId, text: &str, at: &str) -> Element {
        match id.metadata().parse(text) {
            // 和 `set_parsed` 用的是同一个解析，这里不会失败
            Ok(_) => el.set_parsed(id, text).unwrap_or_else(|e| unreachable!("{e:?}")),
            Err(e) => {
                tracing::warn!("{at}：`{}` 的值“{text}”不是长度（{e:?}），没有设", id.metadata().name);
                el
            }
        }
    }

    /// 样式表（`.aurs`）里一条声明的值：编译时查过长度、数、颜色，别的（渐变、角度、枚举）这里解析；
    /// 不对时记警告、不设这个属性
    pub fn style_parsed(style: Style, id: PropId, text: &str, at: &str) -> Style {
        match id.metadata().parse(text) {
            Ok(_) => style.set_parsed(id, text).unwrap_or_else(|e| unreachable!("{e:?}")),
            Err(e) => {
                tracing::warn!("{at}：样式表里 `{}` 的值“{text}”不对（{e:?}），没有设", id.metadata().name);
                style
            }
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
