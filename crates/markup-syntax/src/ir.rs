//! 统一中间表示（IR）：块表面与标签表面解析后产出完全一致的 [`ViewIr`]，`.aurs` 产出 [`SheetIr`]。

use crate::span::Span;

/// `.aur` 文件的表面风格（单文件自动锁定且不可混用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SyntaxDialect {
    /// 花括号块表面：`column.card(gap: 12) { ... }`
    Block,
    /// 尖括号标签表面：`<column class="card" gap=12>...</column>`
    Tag,
}

impl SyntaxDialect {
    /// 可读名称。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Block => "花括号块语法",
            Self::Tag => "尖括号标签语法",
        }
    }
}

/// `.aur` 顶部引入的一份 `.aurs` 样式表（或 `.aurs` 中 `@import` 的另一份样式表）。
#[derive(Clone, Debug, PartialEq)]
pub struct StyleUse {
    /// 相对当前文件的路径
    pub path: String,
    /// 是否启用组件作用域隔离（`use scoped "./card.aurs"` / `<style scoped src="./card.aurs" />`）
    pub scoped: bool,
    /// 源码范围
    pub span: Span,
}

/// `.aur` 文件内联声明的样式块（`<style [scoped]>...</style>` 或 `style [scoped] { ... }`）。
#[derive(Clone, Debug, PartialEq)]
pub struct InlineStyle {
    /// 样式正文源码（保持完整 `.aurs` 语法）
    pub source: String,
    /// 是否启用组件作用域隔离（阻断外层样式渗入内部后代）
    pub scoped: bool,
    /// 整条样式块在 `.aur` 源码中的字节范围
    pub span: Span,
    /// 样式正文在 `.aur` 源码中的精确字节范围（供诊断行列映射回原 `.aur` 文件）
    pub content_span: Span,
}

/// `.aur` 顶部声明的组件引入（`<import from="./card.aur" as="Card" />` 或 `import Card from "./card.aur"`）。
#[derive(Clone, Debug, PartialEq)]
pub struct ComponentImport {
    /// 当前文件内使用的局部组件名（必须以大写英文字母开头，如 `Card`）
    pub alias: String,
    /// 来源路径：以 `.aur` 结尾表示声明式视图组件文件，其余表示 Rust 组件路径别名（如 `crate::widgets::Badge`）
    pub source: String,
    /// 是否指向 `.aur` 声明式组件文件
    pub is_aur: bool,
    /// 整条引入声明的字节范围
    pub span: Span,
    /// 来源路径或模块路径在源码中的字节范围
    pub source_span: Span,
    /// 组件别名在源码中的字节范围
    pub alias_span: Span,
}

/// 一份 `.aur` 视图文件的统一中间表示。
#[derive(Clone, Debug, PartialEq)]
pub struct ViewIr {
    /// 该文件锁定的表面风格
    pub dialect: SyntaxDialect,
    /// 顶部引入的外部样式表（按书写顺序层叠）
    pub styles: Vec<StyleUse>,
    /// 同文件内联样式块（允许写在根节点之前或之后，按书写顺序层叠于外部样式表之后）
    pub inline_styles: Vec<InlineStyle>,
    /// 顶部引入的组件（`.aur` 声明式组件或 Rust 组件路径别名）
    pub imports: Vec<ComponentImport>,
    /// 视图根节点
    pub root: NodeIr,
}

/// 视图树里的一个节点。
#[derive(Clone, Debug, PartialEq)]
pub enum NodeIr {
    /// 元素或基础控件
    Element(ElementIr),
    /// 条件分支（`if / else` 或 `<if>/<else>`）
    If {
        /// 条件表达式
        cond: ExprIr,
        /// 条件成立时的子节点
        then_branch: Vec<NodeIr>,
        /// 条件不成立时的子节点（可为空）
        else_branch: Vec<NodeIr>,
        /// 源码范围
        span: Span,
    },
    /// 列表循环（`for item in iter key ...` 或 `<for each=... item=... key=...>`）
    For {
        /// 循环项变量名
        item: String,
        /// 稳定键表达式（缺省时退化为下标）
        key: Option<ExprIr>,
        /// 集合表达式
        iter: ExprIr,
        /// 循环体子节点
        body: Vec<NodeIr>,
        /// 源码范围
        span: Span,
    },
}

impl NodeIr {
    /// 按源码顺序访问所有元素，包含条件的两支和列表模板。
    pub fn visit_elements(&self, visit: &mut impl FnMut(&ElementIr)) {
        let children = match self {
            Self::Element(el) => {
                visit(el);
                &el.children
            }
            Self::If { then_branch, else_branch, .. } => {
                for node in then_branch {
                    node.visit_elements(visit);
                }
                else_branch
            }
            Self::For { body, .. } => body,
        };
        for child in children {
            child.visit_elements(visit);
        }
    }
}

/// 视图的类名声明。列表绑定可同时提供多个以空白分隔的类名。
#[derive(Clone, Debug, PartialEq)]
pub enum ClassIr {
    /// 单个静态类名。
    Static(String),
    /// 类名字符串表达式或插值。
    Binding(ExprIr),
    /// 条件成立时添加一个类名。
    When(String, ExprIr),
    /// 命名变体，展开为一个带轴名前缀的类。
    Variant(String, ExprIr),
}

impl ClassIr {
    /// 此声明中需要校验和捕获的表达式。
    pub fn expression(&self) -> Option<&ExprIr> {
        match self {
            Self::Static(_) => None,
            Self::Binding(e) | Self::When(_, e) | Self::Variant(_, e) => Some(e),
        }
    }
}

/// 元素或基础控件节点。
#[derive(Clone, Debug, PartialEq)]
pub struct ElementIr {
    /// 元素种类名（如 `column`、`text`、`button`、`text_field`）
    pub tag: String,
    /// 按书写顺序列出的静态类名、类名绑定与条件类名。
    pub classes: Vec<ClassIr>,
    /// 元素的行内样式声明，优先于样式表，低于直接属性。
    pub style: Vec<DeclIr>,
    /// 位置参数（如 `text("你好")`、`button("保存")`、`text_field(name)`）
    pub args: Vec<ExprIr>,
    /// 命名属性列表（含简写属性与控件参数）
    pub attrs: Vec<AttrIr>,
    /// 事件绑定列表（`on_click`、`on_change` 等）
    pub events: Vec<EventIr>,
    /// 子节点
    pub children: Vec<NodeIr>,
    /// 源码范围
    pub span: Span,
}

/// 元素上的一条命名属性。
#[derive(Clone, Debug, PartialEq)]
pub struct AttrIr {
    /// 属性名（`snake_case`）
    pub name: String,
    /// 属性值表达式
    pub value: ExprIr,
    /// 源码范围
    pub span: Span,
}

/// 元素上的一条事件绑定。
#[derive(Clone, Debug, PartialEq)]
pub struct EventIr {
    /// 事件名（如 `on_click`、`on_change`）
    pub name: String,
    /// 处理器表达式（方法名、闭包名或带参调用如 `remove(item.id)`）
    pub handler: ExprIr,
    /// 源码范围
    pub span: Span,
}

/// 插值字符串的一段。
#[derive(Clone, Debug, PartialEq)]
pub enum InterpPart {
    /// 静态字面片段
    Text(String),
    /// `{expr}` 表达式片段
    Expr(ExprIr),
}

/// 一元运算符。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    /// 逻辑非 `!`
    Not,
    /// 算术负号 `-`
    Neg,
}

/// 二元运算符。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Rem,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `&&`
    And,
    /// `||`
    Or,
}

/// 视图表达式中的字面量。
#[derive(Clone, Debug, PartialEq)]
pub enum LiteralIr {
    /// 字符串字面量
    Str(String),
    /// 整数
    Int(i64),
    /// 浮点数
    Float(f64),
    /// 布尔值
    Bool(bool),
    /// 十六进制颜色（含 `#` 前缀，如 `#2563eb`）
    Color(String),
    /// 带单位的数值（如 `(12.0, "px")`、`(50.0, "%")`、`(180.0, "ms")`）
    Dimension(f64, String),
}

/// `.aur` 中允许的纯视图表达式子集。
#[derive(Clone, Debug, PartialEq)]
pub enum ExprIr {
    /// 绑定名或枚举关键字（如 `title`、`center`、`row`）
    Ident(String, Span),
    /// 成员访问（如 `item.title`、`user.profile.name`）
    Field {
        /// 基础表达式
        base: Box<ExprIr>,
        /// 字段名
        field: String,
        /// 源码范围
        span: Span,
    },
    /// 常量字面量
    Literal(LiteralIr, Span),
    /// 插值字符串（`"共 {count} 项"`）
    Interp {
        /// 交替出现的文本与表达式段
        parts: Vec<InterpPart>,
        /// 源码范围
        span: Span,
    },
    /// 主题令牌引用（如 `$accent`、`$surface`、`$panel_radius`）
    Token(String, Span),
    /// 一元运算
    Unary {
        /// 运算符
        op: UnaryOp,
        /// 操作数
        expr: Box<ExprIr>,
        /// 源码范围
        span: Span,
    },
    /// 二元运算
    Binary {
        /// 运算符
        op: BinaryOp,
        /// 左操作数
        left: Box<ExprIr>,
        /// 右操作数
        right: Box<ExprIr>,
        /// 源码范围
        span: Span,
    },
    /// 三元条件表达式 `cond ? a : b`
    Ternary {
        /// 条件
        cond: Box<ExprIr>,
        /// 成立值
        then_expr: Box<ExprIr>,
        /// 不成立值
        else_expr: Box<ExprIr>,
        /// 源码范围
        span: Span,
    },
    /// 函数或方法调用（如 `calc("100% - 24px")`、`remove(item.id)`）
    Call {
        /// 被调表达式
        callee: Box<ExprIr>,
        /// 参数列表
        args: Vec<ExprIr>,
        /// 源码范围
        span: Span,
    },
    /// 元组（如 `(200, 40)` 或 `(1, $border)`）
    Tuple(Vec<ExprIr>, Span),
    /// 列表字面量（如 `["低", "中", "高"]` 或 `[("a", "选项 A"), ("b", "选项 B")]`）
    List(Vec<ExprIr>, Span),
}

impl ExprIr {
    /// 取得表达式的源码范围。
    pub fn span(&self) -> Span {
        match self {
            Self::Ident(_, s)
            | Self::Field { span: s, .. }
            | Self::Literal(_, s)
            | Self::Interp { span: s, .. }
            | Self::Token(_, s)
            | Self::Unary { span: s, .. }
            | Self::Binary { span: s, .. }
            | Self::Ternary { span: s, .. }
            | Self::Call { span: s, .. }
            | Self::Tuple(_, s)
            | Self::List(_, s) => *s,
        }
    }
}

// ---- .aurs 样式表 IR ----

/// 一份 `.aurs` 样式表的中间表示（嵌套规则与嵌套 `@media` 已展平，保持书写顺序）。
#[derive(Clone, Debug, PartialEq)]
pub struct SheetIr {
    /// 本样式表对后续导入方可见的变量、组合与动画。
    pub scope: crate::StyleScope,
    /// `@import "./tokens.aurs";` 引入的外部样式表列表（按书写顺序）
    pub imports: Vec<StyleUse>,
    /// 文件顶层声明的局部样式变量（已按声明顺序解析）
    pub vars: Vec<VarDeclIr>,
    /// 展平后的全部规则
    pub rules: Vec<RuleIr>,
}

/// 样式表顶层的局部变量声明：`$name: value;`。
#[derive(Clone, Debug, PartialEq)]
pub struct VarDeclIr {
    /// 变量名（不含 `$`）
    pub name: String,
    /// 展开后的原始值文本
    pub value: String,
    /// 源码范围
    pub span: Span,
}

/// `@media (...)` 响应式条件原子项（同一条规则上的多项条件以逻辑与 `and` 组合）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaCondIr {
    /// 窗口逻辑宽度 `>= w`（`(min_width: 800px)`）
    MinWidth(f32),
    /// 窗口逻辑宽度 `<= w`（`(max_width: 760px)`）
    MaxWidth(f32),
    /// 窗口逻辑高度 `>= h`（`(min_height: 600px)`）
    MinHeight(f32),
    /// 窗口逻辑高度 `<= h`（`(max_height: 500px)`）
    MaxHeight(f32),
    /// 紧凑尺寸档（`SizeClass::Compact`）
    Compact,
    /// 中等尺寸档（`SizeClass::Regular`）
    Regular,
    /// 宽屏尺寸档（`SizeClass::Wide`）
    Wide,
    /// 矮屏
    Short,
    /// 中等高度
    MediumHeight,
    /// 高屏
    Tall,
    /// 高度大于宽度
    Portrait,
    /// 宽高相同
    Square,
    /// 宽度大于高度
    Landscape,
    /// 最小缩放因子
    MinScale(f32),
    /// 最大缩放因子
    MaxScale(f32),
    /// 最小宽高比
    MinAspectRatio(f32),
    /// 最大宽高比
    MaxAspectRatio(f32),
    /// 深色外观
    Dark,
    /// 浅色外观
    Light,
    /// 系统开启减弱动态效果
    ReducedMotion,
}

/// 按最近的匹配祖先求值的容器条件。
#[derive(Clone, Debug, PartialEq)]
pub struct ContainerIr {
    /// 空名匹配任意已声明的容器。
    pub name: String,
    /// 同一个容器上的各项约束。
    pub conditions: Vec<MediaCondIr>,
}

/// 一条展平后的样式规则。
#[derive(Clone, Debug, PartialEq)]
pub struct RuleIr {
    /// 逗号分隔的选择器列表（任一命中即生效）
    pub selectors: Vec<SelectorIr>,
    /// 关联的 `@media` 响应式条件列表（空表示无条件规则，多项全部成立时生效）
    pub media: Vec<MediaCondIr>,
    /// 嵌套容器条件，各自独立寻找祖先。
    pub containers: Vec<ContainerIr>,
    /// 属性声明列表
    pub decls: Vec<DeclIr>,
    /// 源码范围
    pub span: Span,
}

/// 样式表里的状态伪类（与 `aureole_core::State` 7 种状态一一对应）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StateIr {
    /// `:hover`
    Hovered,
    /// `:focus`
    Focused,
    /// `:pressed`
    Pressed,
    /// `:selected`
    Selected,
    /// `:checked`
    Checked,
    /// `:open`
    Open,
    /// `:disabled`
    Disabled,
}

impl StateIr {
    /// 样式表中的规范拼写，不含冒号。
    pub const fn name(self) -> &'static str {
        match self {
            Self::Hovered => "hover",
            Self::Focused => "focus",
            Self::Pressed => "pressed",
            Self::Selected => "selected",
            Self::Checked => "checked",
            Self::Open => "open",
            Self::Disabled => "disabled",
        }
    }

    /// 从 `.aurs` 冒号后的名字解析。
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Hovered, Self::Focused, Self::Pressed, Self::Selected, Self::Checked, Self::Open, Self::Disabled]
            .into_iter().find(|s| s.name() == name)
    }

    /// 规范名称（对应 `aureole_core::State` 变体名）。
    pub const fn variant_name(self) -> &'static str {
        match self {
            Self::Hovered => "Hovered",
            Self::Focused => "Focused",
            Self::Pressed => "Pressed",
            Self::Selected => "Selected",
            Self::Checked => "Checked",
            Self::Open => "Open",
            Self::Disabled => "Disabled",
        }
    }
}

/// 选择器组合子。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CombinatorIr {
    /// 后代（空格）
    Descendant,
    /// 直接子代（`>`）
    Child,
    /// 紧邻后继兄弟（`+`）
    NextSibling,
    /// 任意后继兄弟（`~`）。
    FollowingSibling,
}

/// 兄弟元素中的结构位置。序号从 1 开始，按挂载顺序计算。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChildPositionIr {
    /// 第一个子元素。
    First,
    /// 最后一个子元素。
    Last,
    /// 唯一的子元素。
    Only,
    /// 正数第 step * n + offset 项，n 从零开始。
    Nth {
        /// 步长，可以为负或零。
        step: i32,
        /// 起点。
        offset: i32,
    },
    /// 由末尾倒数第 step * n + offset 项。
    NthLast {
        /// 步长，可以为负或零。
        step: i32,
        /// 起点。
        offset: i32,
    },
}

impl std::fmt::Display for ChildPositionIr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (name, step, offset) = match *self {
            Self::First => return f.write_str("first_child"),
            Self::Last => return f.write_str("last_child"),
            Self::Only => return f.write_str("only_child"),
            Self::Nth { step, offset } => ("nth_child", step, offset),
            Self::NthLast { step, offset } => ("nth_last_child", step, offset),
        };
        match (step, offset) {
            (2, 0) => write!(f, "{name}(even)"),
            (2, 1) => write!(f, "{name}(odd)"),
            (0, b) => write!(f, "{name}({b})"),
            (a, 0) => write!(f, "{name}({a}n)"),
            (a, b) => write!(f, "{name}({a}n{b:+})"),
        }
    }
}

/// 限制同一元素的逻辑伪类。多个分支共享一条规则，不做笛卡尔展开。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SelectorGroupIr {
    /// 任选一项。
    Is(Vec<CompoundSelectorIr>),
    /// 任选一项且不计入权重。
    Where(Vec<CompoundSelectorIr>),
    /// 排除每个分支。
    Not(Vec<CompoundSelectorIr>),
}

impl SelectorGroupIr {
    /// 伪类名，不带冒号。
    pub fn name(&self) -> &'static str {
        match self { Self::Is(_) => "is", Self::Where(_) => "where", Self::Not(_) => "not" }
    }

    /// 保留声明顺序的分支列表。
    pub fn branches(&self) -> &[CompoundSelectorIr] {
        match self { Self::Is(v) | Self::Where(v) | Self::Not(v) => v }
    }
}

/// 复合选择器（作用在同一个元素上）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CompoundSelectorIr {
    /// 元素种类名（`None` 表示通配 `*` 或仅按部位/类/状态匹配）
    pub tag: Option<String>,
    /// 控件或组件内部部位名（`::thumb`、`::header` 等，不含 `::`）
    pub part: Option<String>,
    /// 类名列表（不含 `.`）
    pub classes: Vec<String>,
    /// 附加的逻辑伪类，每项必须同时满足。
    pub groups: Vec<SelectorGroupIr>,
    /// 结构位置列表。
    pub positions: Vec<ChildPositionIr>,
    /// 状态列表
    pub states: Vec<StateIr>,
}

impl CompoundSelectorIr {
    /// 仅含一个类名，没有其他匹配条件。供静态与动态样式编译器共用。
    pub fn single_class(&self) -> Option<&str> {
        let [name] = self.classes.as_slice() else { return None };
        (self.tag.is_none() && self.part.is_none() && self.groups.is_empty()
            && self.positions.is_empty() && self.states.is_empty()).then_some(name.as_str())
    }

    /// 遍历此复合段及其嵌套组里的全部分支，供静态校验和符号索引复用。
    pub fn visit(&self, f: &mut impl FnMut(&Self)) {
        f(self);
        for branch in self.groups.iter().flat_map(SelectorGroupIr::branches) {
            branch.visit(f);
        }
    }

    /// 合并另一个复合选择器到当前选择器上（用于 `&` 嵌套拼接，如 `.card` + `&:hover.active`）。
    pub fn merge_from(&mut self, other: &Self) {
        if self.tag.is_none() {
            self.tag = other.tag.clone();
        }
        if self.part.is_none() {
            self.part = other.part.clone();
        }
        for c in &other.classes {
            if !self.classes.contains(c) {
                self.classes.push(c.clone());
            }
        }
        self.groups.extend(other.groups.iter().cloned());
        for p in &other.positions {
            if !self.positions.contains(p) {
                self.positions.push(*p);
            }
        }
        for s in &other.states {
            if !self.states.contains(s) {
                self.states.push(*s);
            }
        }
    }
}

/// 完整选择器链：`head (comb compound)*`。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SelectorIr {
    /// 最左段的复合选择器
    pub head: CompoundSelectorIr,
    /// 后续组合子链
    pub rest: Vec<(CombinatorIr, CompoundSelectorIr)>,
}

impl SelectorIr {
    /// 单段选择器。
    pub fn simple(head: CompoundSelectorIr) -> Self {
        Self { head, rest: Vec::new() }
    }

    /// 末尾追加一段。
    pub fn then(mut self, comb: CombinatorIr, compound: CompoundSelectorIr) -> Self {
        self.rest.push((comb, compound));
        self
    }

    /// 取得最右段的可变引用。
    pub fn target_mut(&mut self) -> &mut CompoundSelectorIr {
        self.rest.last_mut().map_or(&mut self.head, |(_, c)| c)
    }
}

/// 样式规则里的一条属性声明：`prop: value;`。
#[derive(Clone, Debug, PartialEq)]
pub struct DeclIr {
    /// 已链接的本地关键帧。普通属性以及 animation: none 不需要轨道。
    pub animation: Option<Box<crate::values::AnimationIr>>,
    /// 属性名（`snake_case`）
    pub prop: String,
    /// 展开局部变量后的规范值文本（保留主题 `$token` 引用与 `calc(...)`）
    pub value: String,
    /// 源码范围
    pub span: Span,
}

impl NodeIr {
    /// 清除位置以按语义比较两份视图。只用于副本，保留原树供诊断与定位。
    pub fn clear_spans(&mut self) {
        match self {
            NodeIr::Element(el) => {
                el.span = Span::default();
                for a in &mut el.args {
                    strip_spans_expr(a);
                }
                for cls in &mut el.classes {
                    if let ClassIr::Binding(e) | ClassIr::When(_, e) | ClassIr::Variant(_, e) = cls {
                        strip_spans_expr(e);
                    }
                }
                for decl in &mut el.style {
                    decl.span = Span::default();
                }
                for attr in &mut el.attrs {
                    attr.span = Span::default();
                    strip_spans_expr(&mut attr.value);
                }
                for ev in &mut el.events {
                    ev.span = Span::default();
                    strip_spans_expr(&mut ev.handler);
                }
                for ch in &mut el.children {
                    ch.clear_spans();
                }
            }
            NodeIr::If { cond, then_branch, else_branch, span } => {
                *span = Span::default();
                strip_spans_expr(cond);
                for n in then_branch {
                    n.clear_spans();
                }
                for n in else_branch {
                    n.clear_spans();
                }
            }
            NodeIr::For { key, iter, body, span, .. } => {
                *span = Span::default();
                if let Some(k) = key {
                    strip_spans_expr(k);
                }
                strip_spans_expr(iter);
                for n in body {
                    n.clear_spans();
                }
            }
        }
    }

}

fn strip_spans_expr(expr: &mut ExprIr) {
    match expr {
        ExprIr::Ident(_, s) | ExprIr::Literal(_, s) | ExprIr::Token(_, s) => *s = Span::default(),
        ExprIr::Field { base, span, .. } => {
            *span = Span::default();
            strip_spans_expr(base);
        }
        ExprIr::Interp { parts, span } => {
            *span = Span::default();
            for p in parts {
                if let InterpPart::Expr(e) = p {
                    strip_spans_expr(e);
                }
            }
        }
        ExprIr::Unary { expr, span, .. } => {
            *span = Span::default();
            strip_spans_expr(expr);
        }
        ExprIr::Binary { left, right, span, .. } => {
            *span = Span::default();
            strip_spans_expr(left);
            strip_spans_expr(right);
        }
        ExprIr::Ternary { cond, then_expr, else_expr, span } => {
            *span = Span::default();
            strip_spans_expr(cond);
            strip_spans_expr(then_expr);
            strip_spans_expr(else_expr);
        }
        ExprIr::Call { callee, args, span } => {
            *span = Span::default();
            strip_spans_expr(callee);
            for a in args {
                strip_spans_expr(a);
            }
        }
        ExprIr::Tuple(items, span) | ExprIr::List(items, span) => {
            *span = Span::default();
            for i in items {
                strip_spans_expr(i);
            }
        }
    }
}
