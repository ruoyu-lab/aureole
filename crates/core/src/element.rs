//! 元素：建造者 [`Element`] 本身、子元素和结构（名字、子元素、`each`）、各种元素的构造函数。
//!
//! 属性的链式方法由属性表（`tree/property_table.rs`）生成，都只是调用 [`Element::set`]；一次设几个属性的简写、
//! 过渡和退场在 `element/property_methods.rs`，处理器的登记（`on_click` 之类）在 `element/events.rs`。
//! 它们都只通过 [`Element`] 上的字段 `props`、`events` 碰元素。

mod events;
mod methods;
mod property_methods;

pub use methods::ElementMethods;

use std::hash::Hash;
use std::sync::Arc;

use animation::Curve;
use reactive::Signal;

use crate::property::PropertyValue;
use crate::dynamic::{Dynamic, Each};
use crate::editor::EditorBlock;
use crate::property::IntoProp;
use crate::property::registry::{FromPropValue, PropKey, PropId, Props, Slot};
use crate::scroll::ScrollOptions;
use crate::kinds::ElementKind;
use crate::layout::Direction;
use crate::vector::VectorPath;

pub(crate) use events::Events;
pub(crate) use property_methods::RichProps;

/// 能放进元素树的东西。组件就是返回 `impl View` 的普通函数。
pub trait View {
    /// 转成元素
    fn into_element(self) -> Element;
}

/// 开发工具记的源码位置：开着 `inspect` 特性时是一个调用位置，不开时什么都不存
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Origin(#[cfg(feature = "inspect")] &'static std::panic::Location<'static>);

impl Origin {
    /// 调用方的位置（调用的函数要标 `#[track_caller]`，位置才一路传到应用代码里）
    #[track_caller]
    #[inline(always)]
    pub(crate) fn here() -> Self {
        Self(
            #[cfg(feature = "inspect")]
            std::panic::Location::caller(),
        )
    }

    /// 记下的位置
    #[cfg(feature = "inspect")]
    pub(crate) fn location(self) -> Option<&'static std::panic::Location<'static>> {
        Some(self.0)
    }

    /// 视图变成元素。传进来的本身就是元素时用建它的那一行；是控件的建造者、组件这类别的视图时，
    /// 元素是在框架里建的，换成放它的这一行（调用 `child`、`each` 的地方）
    #[inline(always)]
    pub(crate) fn element<V: View>(self, view: V) -> Element {
        #[cfg_attr(not(feature = "inspect"), allow(unused_mut))]
        let mut element = view.into_element();
        #[cfg(feature = "inspect")]
        if std::any::type_name::<V>() != std::any::type_name::<Element>() {
            element.location = self.0;
        }
        element
    }
}

/// 横向排列子元素的容器
#[track_caller]
pub fn row() -> Element {
    let mut el = Element::default().tag_name("row");
    el.props.put(PropId::DIRECTION, Direction::Row.into_slot(|v| v), false);
    el.default_direction = Some(Direction::Row);
    el
}

/// 纵向排列子元素的容器
#[track_caller]
pub fn column() -> Element {
    let mut el = Element::default().tag_name("column");
    el.props.put(PropId::DIRECTION, Direction::Column.into_slot(|v| v), false);
    el.default_direction = Some(Direction::Column);
    el
}

/// 一个矩形，也可以有子元素（默认横向排列）
#[track_caller]
pub fn rect() -> Element {
    Element::default().tag_name("rect")
}

/// 单行输入框（基础控件之一），内容和 `value` 双向同步：输入时写回信号（输入法预编辑期间不写，
/// 提交后才写），外部改信号时更新输入框。支持中文输入法、选区、撤销重做（Command+Z / Shift+Command+Z）、
/// Command+A/C/X/V、Option 按词移动、Command 到行首行尾；[`Element::password`] 是密码模式。
///
/// 默认的样子：宽 200、高 30、左右内边距 8、圆角 4，白底加 1 像素灰色描边，悬停时描边深一点，
/// 有焦点时描边变强调色（不另画焦点环），禁用时变淡。都是一个样式对象先用上的，后面的链式方法、
/// `.style(&s)` 照常盖过它（见 [`Element::style`]）；状态有悬停、焦点（有焦点就算）、禁用。
/// 输入框的宽度不随内容变化；宽度设成 [`auto`](crate::auto)`()` 时跟着里面的字变（算上输入法正在组的字，用 `min_width`、
/// `max_width` 限制，超过时在里面横着滚）。[`Element::select_on_focus`] 让它拿到焦点时全选。
/// 用户改了内容时调用 [`Element::on_change`]，改完时调用 [`Element::on_commit`]。
///
/// ```no_run
/// # use aureole::prelude::*;
/// let name = signal(String::new());
/// text_field(name).placeholder("名字").width(240).on_commit(|name| println!("改成了 {name}"));
/// // 没有框的样子：去掉描边和底色
/// text_field(name).style(&Style::new().border(0, Color::TRANSPARENT).background(Color::TRANSPARENT).padding_x(0));
/// // 跟着字变宽的小框
/// text_field(name).width(auto()).min_width(24).max_width(320);
/// ```
#[track_caller]
pub fn text_field(value: Signal<String>) -> Element {
    let el = Element::from_kind(EditorBlock::new(value, false)).tag_name("text_field");
    el.focus_ring(crate::interaction::FocusRing::NONE).style(&crate::theme::TEXT_FIELD.style())
}

/// 多行输入框（基础控件之一），内容和 `value` 双向同步。按元素宽度自动换行，回车换行（[`Element::submit_key`] 可以改成提交）。
/// 高度跟着内容长（用 `min_height` / `max_height` 限制），超过时在里面滚动，插入点始终滚在看得见的地方；
/// 也可以直接给固定高度或 `grow`。默认的样子和 [`text_field`] 一样（宽 320、最小高 64、四边内边距 8）。
///
/// 插入点移动：方向键（Option 按词、Command 到行首行尾和文档首尾、Option+↑↓ 到段首段尾）、Home / End、
/// Page Up / Down；Shift 扩展选区。指针：点击、拖选（可以跨行）、双击选词、三击选整段。
/// 中文输入法的候选框跟着任意一行上的插入点走。撤销重做、剪贴板和 [`text_field`] 一样。
///
/// 是一个元素，内部自己带滚动（滚动的手感、橡皮筋、滚动条和滚动视口一样，滚动也在渲染线程上推进）：
/// 背景、边框、圆角、内边距、大小、文字样式都直接设在它上面。Tab 默认留给焦点切换，[`Element::accepts_tab`] 让它插入制表符。
///
/// ```no_run
/// # use aureole::prelude::*;
/// let notes = signal(String::new());
/// text_area(notes)
///     .placeholder("写点什么…")
///     .width(420).min_height(120).max_height(360)
///     .padding(12).radius(10).background(Color::hex(0xfbfbfc))
///     .submit_key(SubmitKey::PrimaryEnter)
///     .on_submit(|text| println!("{text}"));
/// ```
#[track_caller]
pub fn text_area(value: Signal<String>) -> Element {
    let el = Element::from_kind(EditorBlock::new(value, true)).tag_name("text_area").clip(true);
    el.focus_ring(crate::interaction::FocusRing::NONE).style(&crate::theme::TEXT_AREA.style())
}

/// 文字。内容可以是固定的字符串（字面量、`String`，或者任何 `&str` / `&String`，复制一份），
/// 也可以绑定：`text(move || format!("{} 项", n.get()))`。
/// 宽度不够时自动换行；中英文混排、emoji 由系统字体自动回退
#[track_caller]
pub fn text<S: Into<String> + 'static>(content: impl IntoProp<S>) -> Element {
    Element::from_kind(crate::text::TextBlock::default()).tag_name("text").set(crate::property::TEXT, content)
}

/// 矢量路径：图标、自定义形状、折线图。默认用文字颜色（[`Element::color`]，可继承）填充，
/// 所以图标会跟着周围文字的颜色走；[`Element::stroke`] 改成描边。路径可以绑定信号（比如图表数据）。
///
/// ```no_run
/// # use aureole::prelude::*;
/// let check = VectorPath::svg("M4 12 L9 17 L20 6").view_box(0.0, 0.0, 24.0, 24.0);
/// path(check).size(16, 16).stroke(Stroke::new(2.0).round()).color(Color::hex(0x30d158));
/// ```
#[track_caller]
pub fn path(path: impl IntoProp<VectorPath>) -> Element {
    Element::from_kind(crate::vector::PathBlock::default()).tag_name("path").set(crate::property::PATH, path)
}

/// 元素的描述，挂载时才变成元素树里的节点。
///
/// 每个属性方法都接受 [`IntoProp`]：静态值、闭包、`Signal` 或 `Memo`。
/// 布局属性变化会触发重新布局；绘制属性（颜色、圆角、阴影、透明度、
/// 平移、缩放、旋转）变化只重建绘制数据，不碰布局。
/// 用 [`Element::transition`] 声明的属性，变化时按曲线过渡。
pub struct Element {
    /// 设了的属性，按注册表的编号排好（也就是挂载时绑定的顺序），一个属性一条
    pub(crate) props: Props,
    /// 网格容器（[`crate::grid`]）
    pub(crate) grid_layout: bool,
    pub(crate) children: Vec<Child>,
    /// 处理器（见 `element/events.rs`）
    pub(crate) events: Events,
    /// 声明了过渡的属性和曲线
    pub(crate) animations: Vec<(PropId, Curve)>,
    /// 退场时过渡到的值
    pub(crate) exit: Vec<(PropId, PropertyValue, Option<Curve>)>,
    /// 退场交给直接子元素：容器自己不声明退场，但删掉它时检查子元素有没有退场并让它们播完再整棵卸载
    pub(crate) delegate_exit: bool,
    /// 加入的关键帧时间线句柄（[`Element::motion_handle`]）
    pub(crate) motion: Vec<u64>,
    /// 滚动视口（`scroll_x` / `scroll_y` / `scroll`）
    pub(crate) scroll: Option<Box<ScrollOptions>>,
    /// 叠放次序、指针形状、焦点、指针手势、按键、浮层（见 `interaction.rs`、`overlay.rs`）
    pub(crate) input: Option<Box<crate::interaction::Interaction>>,
    /// 角色、名字、状态等无障碍属性（见 `accessibility.rs`）
    pub(crate) accessibility: Option<Box<crate::accessibility::AccessibilityProps>>,
    /// 绕排容器：哪些子元素绕排（见 `flow.rs`）
    pub(crate) flow: Option<Box<crate::flow::FlowProps>>,
    /// 富文本的各段、链接的处理器（见 `rich_text.rs`）
    pub(crate) rich: Option<Box<RichProps>>,
    /// 图片的淡入、加载状态、播放句柄（见 `image.rs`）
    pub(crate) image: Option<Box<crate::image::ImageExtras>>,
    /// 元素的种类（[`Element::from_kind`]）；容器没有
    pub(crate) kind: Option<Box<dyn ElementKind>>,
    /// 语义种类名（供样式表种类选择器匹配，如 `"row"`、`"column"`、`"button"`）
    pub(crate) tag: Option<&'static str>,
    /// 部位名（样式表的 `::part` 选择器用）：用了主题部位的样式对象时自动记下，指向部位的静态名字，不分配
    pub(crate) part: Option<std::borrow::Cow<'static, str>>,
    /// 样式类名与子树样式表配置（默认 `None`，不用时零堆分配）
    pub(crate) sheet: Option<Box<crate::stylesheet::ElementSheetProps>>,
    /// 通过 `.style` / `.style_with` / `.style_when` 应用的样式对象（只在样式表管着的子树里用：和样式表的规则一起层叠、失配时退回）。
    /// 常见的只用一个样式对象，放在元素里面，不分配
    pub(crate) applied_styles: crate::style::AppliedStyles,
    /// `row()` / `column()` 自带的默认排布方向（允许被 `.aurs` 覆盖并在失配时恢复；显式 `.direction(...)` 会清空它）
    pub(crate) default_direction: Option<Direction>,
    /// 建这个元素的源码位置
    #[cfg(feature = "inspect")]
    pub(crate) location: &'static std::panic::Location<'static>,
    /// 按顺序用了的样式对象（开发工具用）
    #[cfg(feature = "inspect")]
    pub(crate) styles: Vec<crate::style::Style>,
    #[cfg(feature = "inspect")]
    pub(crate) inspection: Option<crate::inspection::Provider>,
}

impl Default for Element {
    /// 空的元素。标了 `#[track_caller]`：开发工具记下的源码位置是调用建元素的函数的地方，
    /// 建元素的函数（[`row`]、[`text`]……）也都标了，位置一路传到应用代码里写它的那一行
    #[track_caller]
    fn default() -> Self {
        Self {
            props: Props::default(),
            grid_layout: false,
            children: Vec::new(),
            events: Events::default(),
            animations: Vec::new(),
            exit: Vec::new(),
            delegate_exit: false,
            motion: Vec::new(),
            scroll: None,
            input: None,
            accessibility: None,
            flow: None,
            rich: None,
            image: None,
            kind: None,
            tag: None,
            part: None,
            sheet: None,
            applied_styles: crate::style::AppliedStyles::new(),
            default_direction: None,
            #[cfg(feature = "inspect")]
            location: std::panic::Location::caller(),
            #[cfg(feature = "inspect")]
            styles: Vec::new(),
            #[cfg(feature = "inspect")]
            inspection: None,
        }
    }
}

/// 自定义着色器：用 WGSL 写一个函数
///
/// ```wgsl
/// fn shade(in: ShaderInput) -> vec4<f32> {
///     // in.uv：元素里的位置（0..1）；in.size：元素大小；in.time：秒；
///     // in.params：元素上传入的 4 个数；in.color：元素的背景色
///     return vec4(in.uv, 0.5 + 0.5 * sin(in.time), 1.0);
/// }
/// ```
///
/// 返回 sRGB、未预乘的颜色（和 `Color::hex` 写的颜色一样）。着色器在渲染线程上第一次用到时编译，
/// 出错时记一条错误（`tracing`）、不画。用到 `in.time` 的着色器要标记 [`Shader::animated`]，
/// 渲染线程才会在它可见时每帧重画（不经过主线程）。
#[derive(Clone)]
pub struct Shader {
    pub(crate) source: Arc<str>,
    pub(crate) animated: bool,
}

/// 同一份源码（同一个 `Arc`）、同样的设置才算一样：着色器按源码登记
impl PartialEq for Shader {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.source, &other.source) && self.animated == other.animated
    }
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shader").field("source", &self.source.len()).field("animated", &self.animated).finish()
    }
}

impl Shader {
    /// 用 WGSL 源码创建；不会立即编译
    pub fn new(source: impl Into<Arc<str>>) -> Self {
        Self { source: source.into(), animated: false }
    }

    /// 画面随时间变化（用到了 `in.time`）
    pub fn animated(mut self, animated: bool) -> Self {
        self.animated = animated;
        self
    }
}

/// 子元素：挂载时确定的静态元素，或者由 `each` / `child_when` 维护的一组
pub(crate) enum Child {
    Static(Box<Element>),
    Dynamic(Box<dyn Dynamic>),
}

impl View for Element {
    fn into_element(self) -> Element {
        self
    }
}

/// 一段固定的文字：`.child("说明")`、`button("保存")`，同 [`text`]
impl View for &str {
    fn into_element(self) -> Element {
        text(self)
    }
}

/// 一段固定的文字，同 [`text`]
impl View for String {
    fn into_element(self) -> Element {
        text(self)
    }
}

impl Element {
    /// 一种带内容的元素：内容由 `kind` 量大小、画出来（见 [`crate::kinds`]）。返回的元素和别的元素一样设属性、挂事件、
    /// 放子元素。内置的画布就是这样做的：
    ///
    /// ```
    /// # use aureole::prelude::*;
    /// # use aureole::kinds::{Drawing, ElementKind, PaintContext};
    /// /// 一个画着对角线的方块
    /// struct Cross(Drawing);
    ///
    /// impl ElementKind for Cross {
    ///     fn name(&self) -> &'static str {
    ///         "cross"
    ///     }
    ///
    ///     fn paint(&mut self, cx: &mut PaintContext) {
    ///         let [w, h] = cx.size();
    ///         self.0.record([w, h], cx.scale_factor(), |c| c.line([0.0, 0.0], [w, h], Stroke::new(2.0), Color::hex(0x138a84)));
    ///         self.0.paint(cx);
    ///     }
    /// }
    ///
    /// let cross = Element::from_kind(Cross(Drawing::new())).size(40, 40);
    /// ```
    #[track_caller]
    pub fn from_kind(kind: impl ElementKind) -> Element {
        Element { kind: Some(Box::new(kind)), ..Default::default() }
    }

    /// 退场交给子元素：框架内部的包装容器（如 `reorderable` 的行外框）用，不对外暴露
    pub(crate) fn delegate_exit(mut self) -> Self {
        self.delegate_exit = true;
        self
    }

    /// 元素的种类对象（[`Element::from_kind`] 给的），换成具体的类型：自己的种类在工厂函数之后还要改设置时用
    pub fn kind<K: ElementKind>(&self) -> Option<&K> {
        self.kind.as_deref()?.downcast_ref()
    }

    /// 同 [`Element::kind`]，可以改
    pub fn kind_mut<K: ElementKind>(&mut self) -> Option<&mut K> {
        self.kind.as_deref_mut()?.downcast_mut()
    }

    /// 按键设一个属性：`rect().set(property::OPACITY, 0.5)`，和 `.opacity(0.5)` 一样（属性的链式方法就是调用它）。
    /// 值可以是静态值、闭包、信号、派生值，能转换的和链式方法一样转换（`Color` 转成 `Fill`、数字转成 `Length`，
    /// 见 [`FromPropValue`]）；同一个属性设几次时后设的算数
    pub fn set<T: FromPropValue<V>, V: 'static>(mut self, key: PropKey<T>, value: impl IntoProp<V>) -> Self {
        let id = key.id();
        if id == PropId::DIRECTION {
            self.default_direction = None;
        }
        self.props.put(id, value.into_slot(T::from_prop_value), false);
        self
    }

    /// 按属性编号与文字值解析并设置静态值（与 [`PropMetadata::parse`](crate::property::PropMetadata::parse) 同源）
    pub fn set_parsed(mut self, id: PropId, text: &str) -> Result<Self, crate::property::registry::ParseError> {
        let stored = (id.metadata().parse_stored)(text)?;
        if id == PropId::DIRECTION {
            self.default_direction = None;
        }
        self.props.put(id, Slot::Static(stored), false);
        Ok(self)
    }

    /// 设一个属性（已经换成建造者里的值）
    pub(crate) fn put(&mut self, id: PropId, slot: Slot) {
        if id == PropId::DIRECTION {
            self.default_direction = None;
        }
        self.props.put(id, slot, false);
    }

    /// 添加一个子元素
    #[track_caller]
    pub fn child(mut self, child: impl View) -> Self {
        self.children.push(Child::Static(Box::new(Origin::here().element(child))));
        self
    }

    /// 添加一组子元素（固定的，不随数据变化；会变的列表用 [`Element::each`]）
    #[track_caller]
    pub fn children<V: View>(mut self, children: impl IntoIterator<Item = V>) -> Self {
        let origin = Origin::here();
        self.children.extend(children.into_iter().map(|child| Child::Static(Box::new(origin.element(child)))));
        self
    }

    /// 随数据增删的子元素列表，按 `key` 增量更新：key 不变的项保留节点和状态，
    /// 新 key 才创建，消失的 key 连同它的绑定和信号一起释放，顺序变化只是重排。
    ///
    /// 每一项的视图只在它第一次出现时构建一次；项里会变的字段请放进信号。
    /// 可以和 `child` 混用，按声明顺序排列。
    ///
    /// ```
    /// # use aureole::prelude::*;
    /// #[derive(Clone)]
    /// struct Todo { id: u32, title: String, done: Signal<bool> }
    ///
    /// let todos = signal(Vec::<Todo>::new());
    /// column().each(move || todos.get(), |todo| todo.id, |todo| {
    ///     text(todo.title).color(move || if todo.done.get() { Color::hex(0x8e8e93) } else { Color::WHITE })
    /// });
    /// ```
    #[track_caller]
    pub fn each<T, Key, V>(
        mut self,
        items: impl Fn() -> Vec<T> + 'static,
        key: impl Fn(&T) -> Key + 'static,
        view: impl Fn(T) -> V + 'static,
    ) -> Self
    where
        T: 'static,
        Key: Eq + Hash + 'static,
        V: View,
    {
        self.children.push(Child::Dynamic(Box::new(Each { items, key, view, origin: Origin::here(), what: "each" })));
        self
    }

    /// 条件为真时显示子元素；条件变假时连同它的绑定和信号一起释放
    #[track_caller]
    pub fn child_when<V: View>(mut self, when: impl IntoProp<bool>, view: impl Fn() -> V + 'static) -> Self {
        let when = when.into_reader();
        let items = move || if when() { vec![()] } else { Vec::new() };
        self.children.push(Child::Dynamic(Box::new(Each { items, key: |_: &()| (), view: move |_| view(), origin: Origin::here(), what: "child_when" })));
        self
    }

    /// 按 `key` 显示一份内容（页签对应的页、一条会变的状态文字）：`key` 变了，**先让旧的退场，退场完再挂上新的**，
    /// 新旧不会叠在一起。旧的没有声明退场动画（[`Element::exit`]）时马上换。退场期间 `key` 又变了，
    /// 等退场完只挂最新的那份；`key` 没变时什么都不做。旧的连同它的绑定和信号一起释放。
    /// 要新旧同时出现（一个淡出、一个同时淡入）用 `each(move || vec![key()], |k| k.clone(), view)`
    ///
    /// ```
    /// # use aureole::prelude::*;
    /// let page = signal(0);
    /// // 旧的一页淡出 160 毫秒，之后新的一页淡入
    /// column().child_keyed(move || page.get(), |page| {
    ///     let shown = signal(false);
    ///     text(format!("第 {} 页", page + 1))
    ///         .opacity(move || if shown.get() { 1.0 } else { 0.0 })
    ///         .transition(Property::Opacity, Tween::new(ms(160)).ease_out())
    ///         .exit(Property::Opacity, 0.0)
    ///         .on_mount(move || shown.set(true))
    /// });
    /// ```
    #[track_caller]
    pub fn child_keyed<K, V>(mut self, key: impl IntoProp<K>, view: impl Fn(K) -> V + 'static) -> Self
    where
        K: PartialEq + Clone + 'static,
        V: View,
    {
        self.children.push(Child::Dynamic(Box::new(crate::dynamic::Keyed { key: key.into_reader(), view, origin: Origin::here() })));
        self
    }

}
