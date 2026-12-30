//! 样式表与选择规则层叠：按元素种类、样式名标签（[`Element::class`]）、状态和父子/后代/兄弟关系匹配，
//! 按特异性与书写顺序层叠合成最终样式；元素直接设的内联属性永远优先于样式表。
//!
//! 样式表在构造时按最右简单选择器编译成索引桶（按类名、种类名分桶），只在子树挂载、结构变化、
//! 类名变化或样式表热更新时增量重算，不进入每帧热路径。链式 API 与 `.aur` / `.aurs` 共用同一套引擎。

mod group;
pub use group::SelectorGroup;

use std::collections::HashMap;
use std::rc::Rc;

use crate::element::Element;
use crate::property::{IntoProp, Prop};
use crate::style::{State, States, Style};

/// 两个简单选择器段之间的结构关系。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Combinator {
    /// 任意后代（`A B`）
    Descendant,
    /// 直接子元素（`A > B`）
    Child,
    /// 紧邻的后一个兄弟元素（`A + B`）
    NextSibling,
    /// 前面有任意一个匹配的兄弟元素（`A ~ B`）。
    FollowingSibling,
}

/// 兄弟元素中的结构位置。序号从 1 开始，按挂载顺序计算。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChildPosition {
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

impl ChildPosition {
    pub(crate) fn matches(self, index: usize, count: usize) -> bool {
        let (position, step, offset) = match self {
            Self::First => return index == 0,
            Self::Last => return index + 1 == count,
            Self::Only => return count == 1,
            Self::Nth { step, offset } => (index + 1, step, offset),
            Self::NthLast { step, offset } => (count - index, step, offset),
        };
        let delta = position as i64 - i64::from(offset);
        let step = i64::from(step);
        if step == 0 { delta == 0 } else { delta % step == 0 && delta / step >= 0 }
    }
}

/// 选择器链中的单一段，可指定种类、部位、类名、结构位置及交互状态。
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CompoundSelector {
    /// 元素种类名（如 `"row"`、`"column"`、`"text"`、`"button"`）；`None` 表示匹配任意元素（含 `*`）
    pub tag: Option<Box<str>>,
    /// 控件或自定义组件内部部位名（如 `"thumb"`、`"track"`、`"header"`）；`None` 表示不限部位
    pub part: Option<Box<str>>,
    /// 必须同时具备的样式类名列表（不含前导 `.`）
    pub classes: Vec<Box<str>>,
    /// 任意一项出现就排除该元素。
    pub excluded_classes: Vec<Box<str>>,
    /// 必须全部未启用的状态。
    pub excluded_states: u16,
    /// 需要同时满足的结构位置。
    pub positions: Vec<ChildPosition>,
    /// 状态位掩码（`State::bit()` 的按位或）
    pub states: u16,
}

impl CompoundSelector {
    /// 匹配任意元素（`*`）
    pub fn any() -> Self {
        Self::default()
    }

    /// 按元素种类匹配（如 `CompoundSelector::tag("column")`）
    pub fn tag(name: impl Into<Box<str>>) -> Self {
        Self { tag: Some(name.into()), ..Self::default() }
    }

    /// 按内部部位名匹配（如 `CompoundSelector::part("thumb")` 对应 `::thumb`）
    pub fn part(name: impl Into<Box<str>>) -> Self {
        Self { part: Some(name.into()), ..Self::default() }
    }

    /// 按样式类名匹配（如 `CompoundSelector::class("card")`）
    pub fn class(name: impl Into<Box<str>>) -> Self {
        Self { classes: vec![name.into()], ..Self::default() }
    }

    /// 追加内部部位名条件（如 `::thumb`）
    pub fn with_part(mut self, name: impl Into<Box<str>>) -> Self {
        self.part = Some(name.into());
        self
    }

    /// 追加一个必须同时具备的样式类名
    pub fn with_class(mut self, name: impl Into<Box<str>>) -> Self {
        self.classes.push(name.into());
        self
    }

    /// 排除具有某个类名的元素。
    pub fn without_class(mut self, name: impl Into<Box<str>>) -> Self {
        self.excluded_classes.push(name.into());
        self
    }

    /// 排除处于指定交互状态的元素。
    pub fn without_state(mut self, state: State) -> Self {
        self.excluded_states |= state.bit();
        self
    }

    /// 追加一个结构位置条件，例如 `ChildPosition::Last`。
    pub fn with_position(mut self, position: ChildPosition) -> Self {
        if !self.positions.contains(&position) {
            self.positions.push(position);
        }
        self
    }

    /// 追加一个交互状态条件（如 `State::Hovered`、`State::Disabled`）
    pub fn with_state(mut self, state: State) -> Self {
        self.states |= state.bit();
        self
    }

    /// 追加一组原始状态位掩码
    pub fn with_state_mask(mut self, mask: u16) -> Self {
        self.states |= mask;
        self
    }

    /// 本段的结构条件（不含动态状态）是否匹配给定元素种类、部位名与类名集合
    pub(crate) fn matches_static(&self, tag: Option<&str>, part: Option<&str>, classes: &[Box<str>]) -> bool {
        if let Some(want_tag) = self.tag.as_deref()
            && tag != Some(want_tag)
        {
            return false;
        }
        if let Some(want_part) = self.part.as_deref()
            && part != Some(want_part)
        {
            return false;
        }
        self.classes.iter().all(|need| classes.contains(need))
            && self.excluded_classes.iter().all(|name| !classes.contains(name))
    }

    /// 特异性：`(类名数 + 状态数 + 结构条件数, 种类名数 + 部位名数)`
    pub(crate) fn specificity(&self) -> (u16, u16) {
        let cs = (self.classes.len() + self.excluded_classes.len() + self.positions.len() + self.states.count_ones() as usize + self.excluded_states.count_ones() as usize).min(u16::MAX as usize) as u16;
        let tp = u16::from(self.tag.is_some()) + u16::from(self.part.is_some());
        (cs, tp)
    }
}

/// 一条完整的选择器链：从左到右排列，每段与下一段之间由 [`Combinator`] 连接。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selector {
    /// `(选择器段, 连接下一段的组合子)`；最后一段的组合子必为 `None`
    pub segments: Vec<(CompoundSelector, Option<Combinator>)>,
}

impl Selector {
    /// 单段选择器（如 `.card`、`row.header:hover`）
    pub fn simple(compound: CompoundSelector) -> Self {
        Self { segments: vec![(compound, None)] }
    }

    /// 通过关系组合子接上右侧更深一层的选择器段（如 `A > B`、`A B`、`A + B`）
    pub fn then(mut self, combinator: Combinator, next: CompoundSelector) -> Self {
        if let Some(last) = self.segments.last_mut() {
            last.1 = Some(combinator);
        }
        self.segments.push((next, None));
        self
    }

    /// 最右（目标元素）选择器段
    pub fn target(&self) -> Option<&CompoundSelector> {
        self.segments.last().map(|(c, _)| c)
    }

    /// 整条选择器的层叠特异性：`(类、状态和结构条件总数, 种类名与部位名总数)`
    pub fn specificity(&self) -> (u16, u16) {
        self.segments.iter().fold((0u16, 0u16), |(a, b), (seg, _)| {
            let (sa, sb) = seg.specificity();
            (a.saturating_add(sa), b.saturating_add(sb))
        })
    }
}

/// 样式表规则的响应式生效条件（如 `@media (min_width: 800px)`、`@media (dark)`）。
pub type RuleCondition = Rc<dyn Fn() -> bool>;

type ContainerCondition = (Box<str>, Rc<dyn Fn(crate::Rect) -> bool>);

/// 样式表中的一条规则：选择器 + 样式声明 + 可选响应式条件 + 书写序。
#[derive(Clone)]
pub struct StyleRule {
    /// 匹配规则的选择器链
    pub selector: Selector,
    /// 命中时应用的样式对象（可包含响应式主题色、过渡动画与嵌套状态）
    pub style: Style,
    /// 可选的响应式条件（返回 `true` 时生效，如窗口宽度断点或深浅外观）
    pub condition: Option<RuleCondition>,
    pub(crate) containers: Vec<ContainerCondition>,
    pub(crate) filters: Vec<(usize, SelectorGroup)>,
    /// 书写顺序（同特异性时后写的胜出）
    pub order: u32,
}

impl StyleRule {
    /// 新建一条规则（`order` 在加入 [`StyleSheet`] 时自动按插入顺序补齐或保留）
    pub fn new(selector: Selector, style: Style) -> Self {
        Self { selector, style, condition: None, containers: Vec::new(), filters: Vec::new(), order: 0 }
    }

    /// 查询最近的同名祖先容器的布局框。空名字匹配最近的查询容器，多次调用取交集。
    pub fn in_container(mut self, name: impl Into<Box<str>>, test: impl Fn(crate::Rect) -> bool + 'static) -> Self {
        self.containers.push((name.into(), Rc::new(test)));
        self
    }

    /// 给规则附加响应式条件（例如窗口尺寸断点或深浅外观；条件变化时原地切换、不重建节点）
    pub fn when(mut self, condition: impl IntoProp<bool>) -> Self {
        let condition = condition.into_reader();
        self.condition = Some(match self.condition {
            Some(previous) => Rc::new(move || previous() && condition()),
            None => Rc::new(condition),
        });
        self
    }
}

#[derive(Clone, Default)]
struct CompiledSheet {
    rules: Vec<StyleRule>,
    /// 按最右段部位名分桶（`::part` 规则只访问真正标有该部位的节点，常规节点零开销）
    by_part: HashMap<Box<str>, Vec<usize>>,
    /// 按最右段首个类名分桶，避免全表扫描
    by_class: HashMap<Box<str>, Vec<usize>>,
    /// 无类名与部位名但有种类名时按种类名分桶
    by_tag: HashMap<Box<str>, Vec<usize>>,
    /// 既无部位、类名也无种类名的通配规则（如 `*`、`:hover`）
    universal: Vec<usize>,
    /// 是否作为组件作用域隔离边界（阻止外层样式表渗入本组件内部后代）
    scoped: bool,
}

impl CompiledSheet {
    fn push(&mut self, mut rule: StyleRule) {
        let idx = self.rules.len();
        self.index_rule(idx, &mut rule);
        self.rules.push(rule);
    }

    fn index_rule(&mut self, idx: usize, rule: &mut StyleRule) {
        rule.order = idx as u32;
        if let Some(target) = rule.selector.target()
            && !self.index(idx, target)
        {
            let mut keys = Vec::new();
            let last = rule.selector.segments.len() - 1;
            let indexed = rule.filters.iter().any(|(i, group)| *i == last && group.index_keys(&mut keys));
            if indexed {
                for key in keys { self.index(idx, key); }
            } else {
                self.universal.push(idx);
            }
        }
    }

    fn index(&mut self, idx: usize, target: &CompoundSelector) -> bool {
        let (bucket, key) = if let Some(name) = &target.part {
            (&mut self.by_part, name)
        } else if let Some(name) = target.classes.first() {
            (&mut self.by_class, name)
        } else if let Some(name) = &target.tag {
            (&mut self.by_tag, name)
        } else {
            return false;
        };
        if let Some(indices) = bucket.get_mut(key) {
            indices.push(idx);
        } else {
            bucket.insert(key.clone(), vec![idx]);
        }
        true
    }

    pub(crate) fn candidates(&self, tag: Option<&str>, part: Option<&str>, classes: &[Box<str>], out: &mut Vec<usize>) {
        out.clear();
        out.extend_from_slice(&self.universal);
        if let Some(part) = part
            && let Some(bucket) = self.by_part.get(part)
        {
            out.extend_from_slice(bucket);
        }
        if let Some(tag) = tag
            && let Some(bucket) = self.by_tag.get(tag)
        {
            out.extend_from_slice(bucket);
        }
        for class in classes {
            if let Some(bucket) = self.by_class.get(class.as_ref()) {
                out.extend_from_slice(bucket);
            }
        }
        if out.len() > 1 {
            out.sort_unstable();
            out.dedup();
        }
    }
}

/// 编译后的样式表（克隆只增加引用计数）。可静态挂到子树，也可装进 `Signal<StyleSheet>` 供调试期热重载。
#[derive(Clone, Default)]
pub struct StyleSheet(Option<Rc<CompiledSheet>>);

impl StyleSheet {
    /// 空样式表
    pub fn new() -> Self {
        Self(None)
    }

    /// 由一组规则构建并编译索引表
    pub fn from_rules(mut rules: Vec<StyleRule>) -> Self {
        if rules.is_empty() { return Self::new(); }
        let mut compiled = CompiledSheet::default();
        // 索引直接指向输入的连续规则，构建期间不再同时保留两个规则数组。
        for (index, rule) in rules.iter_mut().enumerate() {
            compiled.index_rule(index, rule);
        }
        compiled.rules = rules;
        Self(Some(Rc::new(compiled)))
    }

    // 未共享时原地追加，包括最右段的索引。首次写入已共享的样式表时才复制。
    fn compiled_mut(&mut self) -> &mut CompiledSheet {
        Rc::make_mut(self.0.get_or_insert_with(Default::default))
    }

    /// 追加一条完整规则，保留已有的条件和选择器组。
    pub fn push(mut self, rule: StyleRule) -> Self {
        self.compiled_mut().push(rule);
        self
    }

    /// 追加一条规则并返回新的样式表
    pub fn rule(self, selector: Selector, style: Style) -> Self {
        self.push(StyleRule::new(selector, style))
    }

    /// 追加一条带响应式条件（如 `@media`）的规则
    pub fn rule_when(self, selector: Selector, style: Style, condition: impl IntoProp<bool>) -> Self {
        self.push(StyleRule::new(selector, style).when(condition))
    }

    /// 标记为组件作用域隔离样式表：挂载该样式表的节点成为作用域边界，外层样式表不再渗入其内部后代
    pub fn scoped(mut self) -> Self {
        self.compiled_mut().scoped = true;
        self
    }

    /// 是否启用了组件作用域隔离
    pub fn is_scoped(&self) -> bool {
        self.0.as_ref().is_some_and(|c| c.scoped)
    }

    // 同一个根节点也可能跨越多层组件。外层规则先应用，独立的内层作用域不接收外层规则。
    fn nested(inner: Self, outer: impl FnOnce() -> Self) -> Self {
        if inner.is_scoped() { return inner; }
        let outer = outer();
        if outer.0.is_none() { inner } else if inner.0.is_none() { outer } else { outer.extend(&inner) }
    }

    /// 合并另一份样式表（`other` 的规则排在后面，同特异性时后加入的优先）
    pub fn extend(mut self, other: &StyleSheet) -> Self {
        let Some(other) = &other.0 else { return self };
        if self.0.is_none() { return Self(Some(other.clone())); }
        let compiled = self.compiled_mut();
        compiled.scoped |= other.scoped;
        compiled.rules.reserve(other.rules.len());
        for rule in &other.rules { compiled.push(rule.clone()); }
        self
    }

    /// 是否不包含任何规则
    pub fn is_empty(&self) -> bool {
        self.0.as_ref().is_none_or(|c| c.rules.is_empty())
    }

    /// 规则总数
    pub fn len(&self) -> usize {
        self.0.as_ref().map_or(0, |c| c.rules.len())
    }

    pub(crate) fn rules(&self) -> &[StyleRule] {
        self.0.as_ref().map_or(&[], |c| &c.rules)
    }

    pub(crate) fn candidates(&self, tag: Option<&str>, part: Option<&str>, classes: &[Box<str>], out: &mut Vec<usize>) {
        if let Some(compiled) = &self.0 {
            compiled.candidates(tag, part, classes, out);
        } else {
            out.clear();
        }
    }

    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl IntoProp<StyleSheet> for StyleSheet {
    fn into_prop(self) -> Prop<StyleSheet> {
        Prop::Static(self)
    }
}

/// 建造者 [`Element`] 上暂存的样式类名与样式表配置（默认 `None`，不用时零堆分配）。
#[derive(Default)]
pub(crate) struct ElementSheetProps {
    pub bound_styles: Vec<(usize, Box<dyn Fn() -> Style>)>,
    pub container_name: Option<Prop<String>>,
    pub static_classes: Vec<Box<str>>,
    pub dynamic_classes: Vec<Prop<String>>,
    pub toggle_classes: Vec<(Box<str>, Prop<bool>)>,
    pub stylesheet: Option<Prop<StyleSheet>>,
    pub extra_states: Option<States>,
}

/// 按空白拆分类名列表并去重。
pub(crate) fn split_classes(text: &str, out: &mut Vec<Box<str>>) {
    for token in text.split_whitespace() {
        let name = token.strip_prefix('.').unwrap_or(token);
        if !name.is_empty() && !out.iter().any(|c| c.as_ref() == name) {
            out.push(name.into());
        }
    }
}

impl Element {
    /// 让后代样式规则查询这个容器。查询使用布局尺寸，不含缩放和滚动。
    pub fn container_name<S: Into<String> + 'static>(mut self, name: impl IntoProp<S>) -> Self {
        let name = match name.into_prop() {
            Prop::Static(name) => Prop::Static(name.into()),
            Prop::Dynamic(read) => Prop::Dynamic(Box::new(move || read().into())),
        };
        self.sheet.get_or_insert_with(Default::default).container_name = Some(name);
        self
    }

    /// 声明元素的语义种类名（用于样式表种类选择器如 `row`、`column`、`button`）。
    pub fn tag_name(mut self, tag: &'static str) -> Self {
        self.tag = Some(tag);
        self
    }

    /// 声明元素的内部部位名（用于 `.aurs` 与样式表的 `::part` 选择器，例如 `slider::thumb`、`my_card::header`）。
    ///
    /// 内置基础控件与使用 [`crate::theme::Part`] 的官方包/第三方组件会自动标注部位名；
    /// 任何自定义组件也可直接调用 `.part("header")` 开放内部部位给外部样式表定制。
    pub fn part(mut self, name: impl Into<Box<str>>) -> Self {
        let name: Box<str> = name.into();
        if !name.is_empty() {
            self.part = Some(std::borrow::Cow::Owned(name.into()));
        }
        self
    }

    /// 为元素添加一个或多个样式类名（空白分隔，如 `"card active"`），支持静态字符串与响应式闭包。
    pub fn class<S: Into<String> + 'static>(mut self, names: impl IntoProp<S>) -> Self {
        let props = self.sheet.get_or_insert_with(Default::default);
        match names.into_prop() {
            Prop::Static(s) => split_classes(&s.into(), &mut props.static_classes),
            Prop::Dynamic(f) => props.dynamic_classes.push(Prop::Dynamic(Box::new(move || f().into()))),
        }
        self
    }

    /// 按条件开关单个样式类名：条件为真时具备该类名，为假时移除；条件变化时仅增量重算受影响的样式。
    pub fn class_when(mut self, name: impl Into<Box<str>>, on: impl IntoProp<bool>) -> Self {
        let props = self.sheet.get_or_insert_with(Default::default);
        let name = name.into();
        match on.into_prop() {
            Prop::Static(true) => split_classes(&name, &mut props.static_classes),
            Prop::Static(false) => {}
            Prop::Dynamic(f) => props.toggle_classes.push((name, Prop::Dynamic(f))),
        }
        self
    }

    /// 切换单个命名变体，`.variant("tone", "primary")` 对应 `.tone-primary`。空值移除此变体。
    pub fn variant<S: Into<String> + 'static>(self, axis: impl Into<String>, value: impl IntoProp<S>) -> Self {
        let axis = axis.into();
        let class = move |v: S| {
            let v = v.into();
            if v.is_empty() || v.contains(char::is_whitespace) || axis.contains(char::is_whitespace) { String::new() }
            else { format!("{axis}-{v}") }
        };
        match value.into_prop() {
            Prop::Static(v) => self.class(class(v)),
            Prop::Dynamic(read) => self.class(move || class(read())),
        }
    }

    /// 为当前元素及其整棵子树挂载一份样式表（支持静态 [`StyleSheet`] 与响应式 `Signal<StyleSheet>` 热更新）。
    /// 已有样式表时，调用方提供外层规则。同等特异性下先应用外层，内层 scoped 保持隔离。
    pub fn stylesheet(mut self, sheet: impl IntoProp<StyleSheet>) -> Self {
        let props = self.sheet.get_or_insert_with(Default::default);
        props.stylesheet = Some(match (props.stylesheet.take(), sheet.into_prop()) {
            (None, sheet) => sheet,
            (Some(Prop::Static(inner)), Prop::Static(outer)) => Prop::Static(StyleSheet::nested(inner, || outer)),
            (Some(inner), outer) => {
                let (inner, outer) = (inner.into_reader(), outer.into_reader());
                Prop::Dynamic(Box::new(move || StyleSheet::nested(inner(), &outer)))
            }
        });
        self
    }
}
