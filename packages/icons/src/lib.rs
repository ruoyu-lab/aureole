//! Aureole 的图标包：两千多个线条图标，一个图标一个函数，写名字就能用。
//!
//! ```no_run
//! use aureole::prelude::*;
//! use aureole_icons as icons;
//!
//! row().gap(8).child(icons::bell()).child(text("通知"));
//! icons::settings().size(20, 20).color(Color::hex(0x2f6fed));
//! ```
//!
//! - **颜色**跟着文字颜色：放在按钮里、侧栏里，悬停、选中、禁用、深浅色时一起变。要单独的颜色用 `.color(..)`。
//! - **大小**默认 16，用 `.size(..)` 改，线跟着粗细；要单独的粗细用 `.stroke(Stroke::new(1.5).round())`（按 24 的画布算，默认 2）。
//!   外观能改部位 [`ICON`]，一次改所有图标。
//! - **只有用到的图标进应用**：没调用的函数链接时去掉。只有用了 [`Icon::all`]、[`Icon::find`]、[`Icon::search`] 才会带上全部。
//! - 对辅助技术是装饰，跳过：只有图标的按钮另外给名字（`aureole_kit::icon_button(icons::x(), "关闭")`）。
//!
//! 函数名是图标的英文名，连字符换成下划线（`refresh-cw` 是 [`refresh_cw`]），和 Rust 的关键字重名的后面多一个下划线
//! （[`box_`]、[`move_`]、[`type_`]）。按词找图标：`cd packages && cargo run --release -p aureole-notes --bin icons`，点一下就复制写法。
//!
//! 图标的形状来自 Lucide（ISC 许可，其中一部分来自 Feather，MIT 许可），声明在包里的 `LICENSE-ICONS`。
//! 用这个包的应用发布时，把这份声明和别的第三方许可放在一起。

use std::cell::RefCell;
use std::collections::HashMap;

use aureole::prelude::*;
use aureole::theme::Part;

/// 图标的样子：大小 16，24 的画布上 2 粗的线，圆头
pub static ICON: Part = Part::new("icons.icon", |_| Style::new().size(16, 16).shrink(0).stroke(Stroke::new(2.0).round()));

/// 一个图标：名字、按什么词能找到它。给让用户挑图标的界面用；写死的图标直接调用它的函数
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Icon {
    name: &'static str,
    function: &'static str,
    keywords: &'static str,
    path: &'static str,
}

impl Icon {
    /// 全部图标，按名字排好
    pub fn all() -> &'static [Icon] {
        ALL
    }

    /// 按名字（`refresh-cw`）找，没有时是 `None`
    pub fn find(name: &str) -> Option<Icon> {
        ALL.binary_search_by(|icon| icon.name.cmp(name)).ok().map(|i| ALL[i])
    }

    /// 名字、相关的词里有 `query` 的图标（几个词用空格分开，都要有），名字里有的在前；空的是全部
    pub fn search(query: &str) -> Vec<Icon> {
        let query = query.to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        let named = |icon: &Icon| words.iter().all(|w| icon.name.contains(w));
        let related = |icon: &Icon| words.iter().all(|w| icon.name.contains(w) || icon.keywords.contains(w));
        let (mut first, rest): (Vec<Icon>, Vec<Icon>) = ALL.iter().copied().filter(related).partition(named);
        first.extend(rest);
        first
    }

    /// 名字（`refresh-cw`）：存进设置、数据里用它，再用 [`Icon::find`] 找回来
    pub fn name(self) -> &'static str {
        self.name
    }

    /// 函数名（`refresh_cw`）
    pub fn function(self) -> &'static str {
        self.function
    }

    /// 相关的词，英文，逗号分开
    pub fn keywords(self) -> &'static str {
        self.keywords
    }

    /// 建成元素：和直接调用图标函数（如 [`bell`]）一样，后面可直接链式设 `.size(..)`、`.color(..)`、`.name(..)`
    pub fn build(self) -> Element {
        element(self.path)
    }

    /// 转成带 [`ElementMethods`] 的图标视图构建器，便于先链式配置元素属性再放入 `.child(..)` 或 `.build()`
    pub fn view(self) -> IconView {
        IconView { icon: self, after: Vec::new() }
    }
}

impl View for Icon {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 图标视图构建器，[`Icon::view`] 建；支持 [`ElementMethods`] 链式调用并保持 [`Icon`] 自身轻量 `Copy` 与目录查找能力
pub struct IconView {
    icon: Icon,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

impl IconView {
    /// 覆写图标元素的样式对象（叠在默认 [`ICON`] 部位样式之后）
    pub fn style(self, style: &Style) -> Self {
        let style = style.clone();
        self.element(move |el| el.style(&style))
    }

    /// 建成元素
    pub fn build(self) -> Element {
        self.after.into_iter().fold(self.icon.build(), |el, f| f(el))
    }
}

impl View for IconView {
    fn into_element(self) -> Element {
        self.build()
    }
}

impl ElementMethods for IconView {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

thread_local! {
    /// 解析好的形状：同一个图标用多少次都是同一条路径，只解析、栅格化一次
    static PATHS: RefCell<HashMap<&'static str, VectorPath>> = RefCell::default();
}

fn element(data: &'static str) -> Element {
    let shape = PATHS.with(|paths| paths.borrow_mut().entry(data).or_insert_with(|| VectorPath::svg(data).view_box(0.0, 0.0, 24.0, 24.0)).clone());
    path(shape).style(&ICON.style())
}

macro_rules! icons {
    ($($function:ident $name:literal $keywords:literal $path:literal;)*) => {
        $(
            #[doc = concat!("图标 `", $name, "`。相关的词：", $keywords)]
            pub fn $function() -> Element {
                element($path)
            }
        )*

        static ALL: &[Icon] = &[$(Icon { name: $name, function: stringify!($function), keywords: $keywords, path: $path }),*];
    };
}

include!("list.rs");
