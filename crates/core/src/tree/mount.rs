//! 挂载和属性绑定：把元素建成节点、子元素挂上去，属性写进节点或者绑定成副作用。
//!
//! 属性按注册表的顺序绑定（`tree/property_table.rs` 里的 `order`，也就是编号的先后）：建造者里的属性已经按编号排好，
//! 挂载时逐个调用每个属性自己的绑定函数（静态值直接写，绑定建一个副作用）。少数要等子元素挂好的属性
//! （`late`：绕排的间距、滚动条的颜色）在子元素之后绑定。
//!
//! 和事件的入口一样**先求值、再借用树**（见 `tree/route.rs`）：属性的值（用户代码）在副作用里先求出来，
//! 再借用树写进去；`on_mount` 之类的处理器在挂好之后、不借着树时调用。

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use reactive::Effect;
use aureole_inline::InlineVec;

use super::node::Children;
use super::{ChildSlot, NodeId, Tree, TreeRef, accessibility, flow, inline, interaction, links, overlays, scrolling, stylesheet};
use crate::editor::EditorBlock;
use crate::element::{Child, Element};
use crate::property::{Prop, PropSet};
use crate::property::registry::{Entry, KindMask, PropId, PropType, Props, Slot, Stored};
use crate::scroll::{Mounting, ScrollOptions};

impl Tree {
    fn set_children(&mut self, id: NodeId, children: Children, slots: Vec<ChildSlot>) {
        let Some(cold) = self.nodes.cold_mut(id) else { return };
        cold.slots = slots;
        self.nodes[id].children = children;
        self.rebuild_children(id);
    }
}

/// 在当前作用域（窗口或测试工具的）里建好这棵树的窗口大小信号，提供给里面的绑定（[`crate::window_size_class`] 等）
pub fn attach_metrics(tree: &TreeRef, window: Option<crate::host::WindowId>) {
    let size = tree.borrow().layout.viewport();
    let scale = tree.borrow().scale();
    let metrics = crate::responsive::WindowMetrics::attach(size, scale, window);
    tree.borrow_mut().layout.set_metrics(metrics);
}

// 只读已经构造的静态节点，不提前执行条件、列表生成器和用户的属性闭包。
fn static_count(element: &Element, needs_fonts: &mut bool) -> usize {
    if !*needs_fonts && element.kind.as_ref().is_some_and(|kind| kind.downcast_ref::<crate::text::TextBlock>().is_some()) {
        *needs_fonts = true;
    }
    let mut count = 1;
    if let Some(scroll) = &element.scroll {
        count += static_count(&scroll.holder, needs_fonts) + static_count(&scroll.content, needs_fonts);
    }
    for child in &element.children {
        if let Child::Static(el) = child {
            count += static_count(el, needs_fonts);
        }
    }
    count
}

/// 挂载根元素。根元素没指定高度和 grow 时默认占满窗口。
pub fn mount_root(tree: &TreeRef, mut element: Element) {
    if !element.props.has(PropId::GROW) && !element.props.has(PropId::HEIGHT) {
        element.put(PropId::GROW, Slot::Static(1.0f32.store()));
    }
    // 与节点计数一起检查静态文字。先释放扫描字体的临时内存，再为节点批量留空间。
    // 动态子树仍由实际挂载的第一个文字元素触发初始化。
    let mut needs_fonts = false;
    let count = static_count(&element, &mut needs_fonts);
    if needs_fonts {
        tree.borrow_mut().text.ensure_fonts();
    }
    if count >= 16 {
        let mut t = tree.borrow_mut();
        t.nodes.reserve_batch(count);
        t.layout.reserve_batch(count);
    }
    let id = mount(tree, element);
    let mut t = tree.borrow_mut();
    let layout = t.nodes[id].layout;
    t.layout.add_root(layout);
    t.nodes.add_root(id);
}

/// 在已知已挂载父节点（动态子元素、浮层、虚拟列表行）下挂载元素：精确继承父节点的样式表上下文。
pub(crate) fn mount_in(tree: &TreeRef, parent: NodeId, element: Element) -> NodeId {
    let in_sheet = stylesheet::has_ancestor_sheet(&tree.borrow(), parent);
    let _guard = in_sheet.then(|| SheetMountGuard::enter(tree));
    mount(tree, element)
}

struct SheetMountGuard<'a>(&'a TreeRef);

impl<'a> SheetMountGuard<'a> {
    fn enter(tree: &'a TreeRef) -> Self {
        tree.borrow_mut().stylesheets.mounting_depth += 1;
        Self(tree)
    }
}

impl Drop for SheetMountGuard<'_> {
    fn drop(&mut self) {
        let mut t = self.0.borrow_mut();
        t.stylesheets.mounting_depth = t.stylesheets.mounting_depth.saturating_sub(1);
    }
}

/// 挂载一个元素及其子树，返回还没挂到父节点上的节点。
/// 绑定建立在当前作用域里；动态子元素各自有作用域，卸载时一起释放
pub(crate) fn mount(tree: &TreeRef, element: Element) -> NodeId {
    mount_node(tree, element, crate::theme::claim_root())
}

// 静态孩子与父级共享作用域，不必逐节点沿响应式拥有者链找局部主题。
fn mount_node(tree: &TreeRef, mut element: Element, theme_root: bool) -> NodeId {
    let value = element.kind::<EditorBlock>().map(|editor| editor.value);
    // 多行输入框自己带滚动：滚动句柄挂载时交给元素树
    let own_scroll = element.kind_mut::<EditorBlock>().filter(|e| e.multiline()).map(|e| e.scroll_handle.take());
    let scroll = element.scroll.take();
    let mut interaction = element.input.take();
    // 样式对象、控件记的状态：禁用先写进去，下面的属性绑定第一次读到的就是对的
    if let Some(i) = interaction.as_deref_mut()
        && let Some(states) = i.states
    {
        crate::style::wire_disabled(states, &mut element.props);
    }
    let shown_state = interaction.as_deref_mut().and_then(|i| i.shown_state.take());
    let accessibility = element.accessibility.take();
    let flow = element.flow.take();
    let mut sheet_props = element.sheet.take();
    if let Some(props) = sheet_props.as_mut() && !props.bound_styles.is_empty()
        && props.stylesheet.is_none() && tree.borrow().stylesheets.mounting_depth == 0
    {
        props.stylesheet = Some(crate::Prop::Static(crate::StyleSheet::new()));
    }
    let part = element.part.take();
    let applied_styles = std::mem::take(&mut element.applied_styles);
    let default_direction = element.default_direction.take();
    let own_states = interaction.as_deref().and_then(|i| i.states);
    let _sheet_guard = sheet_props.as_ref().is_some_and(|p| p.stylesheet.is_some()).then(|| SheetMountGuard::enter(tree));
    let has_sheet_context = tree.borrow().stylesheets.mounting_depth > 0;
    let inline_props = {
        let mut set = crate::property::registry::PropSet::EMPTY;
        for entry in element.props.entries() {
            if !entry.span && !(entry.id == PropId::DIRECTION && default_direction.is_some()) {
                set.insert(entry.id);
            }
        }
        set
    };
    // 处于样式表子树中且通过 `.style` / `Part::style` 设过默认样式的元素：把 `span == true` 的样式属性交给
    // 样式表层叠引擎统一与 `.aurs` 规则合并，杜绝 `Part::style` 与 `.aurs` 两个 Effect 竞态，并支持热更新后干净回退到 `Part::style`
    if has_sheet_context && !applied_styles.is_empty() {
        element.props.retain_inline();
    }
    // 字符网格：数据改了下一帧重画（行数列数变了重新布局），并同步物理像素对齐后的精确格尺寸
    #[cfg(feature = "char-grid")]
    let grid = element
        .kind::<crate::char_grid::CharGridBlock>()
        .map(|block| (block.grid.version_signal(), block.grid.cell_size_signal()));
    let id = tree.borrow_mut().insert(&mut element);
    if theme_root {
        bind(tree, Some(Prop::Dynamic(Box::new(crate::theme::palette))), move |t, palette| {
            let colors = super::DefaultColors::new(&palette);
            if t.theme_roots.insert(id, colors).is_some_and(|before| before != colors) {
                t.layout.restyle();
                t.paint.invalidate();
            }
        });
    }
    // 建节点时按它们定内容的种类，建好以后再取走
    let rich = element.rich.take();
    let image = element.image.take();
    if element.grid_layout {
        super::property_table::mark_grid(tree, id);
    }
    if let Some(props) = accessibility {
        accessibility::attach(tree, id, *props);
    }
    // 输入框：有 `on_commit` 时跟踪"改完了"；绑定的值从外部变化时同步进编辑器
    if let Some(value) = value {
        {
            let mut t = tree.borrow_mut();
            let commit = t.listens(id, crate::handlers::EventType::Commit);
            if let Some(editor) = t.nodes.kind_mut::<EditorBlock>(id) {
                editor.track_commit(commit);
            }
        }
        // 借着读，不克隆整段文字（输入框自己写回去的值流回来时，比一遍就放过）。值规整过时
        // （输入框不收的换行、回车）释放树的借用以后写回去，输入框和信号始终一样
        let weak = Rc::downgrade(tree);
        Effect::new(move || {
            let normalized = value.with(|v| weak.upgrade().and_then(|tree| tree.borrow_mut().update_editor_value(id, v)));
            if let Some(normalized) = normalized {
                value.set(normalized);
            }
        });
    }
    // 富文本的各段；放在里面的元素和子元素一起挂载
    let inlines = rich.filter(|r| r.rich).map_or_else(Vec::new, |rich| links::mount_spans(tree, id, rich.spans));
    // 图片：来源和淡入、加载状态、播放句柄一起绑定；淡入时透明度乘上"有图片在显示了"
    let source = element.props.take(PropId::SOURCE);
    if source.is_some() || image.is_some() {
        let playing = element.props.has(PropId::PLAYING);
        if let Some(loaded) = crate::image::bind(tree, id, source.map(|e| e.slot), image, playing) {
            fade_in_opacity(&mut element.props, loaded);
        }
    }
    let arrangement = Arrangement { scroll: scroll.is_some(), flow: flow.is_some(), grid: element.grid_layout };
    let node_kind_mask = kind_of(&tree.borrow(), id, arrangement);
    #[cfg(feature = "inspect")]
    {
        let mut t = tree.borrow_mut();
        t.note_mount(id, node_kind_mask, element.location, own_states, std::mem::take(&mut element.styles));
    }
    stylesheet::attach(tree, id, part, sheet_props, applied_styles, inline_props, default_direction, node_kind_mask, own_states);
    if let Some(shown) = shown_state {
        stylesheet::show_state(tree, id, shown);
    }
    let late = bind_props(tree, id, element.props, arrangement);
    #[cfg(feature = "char-grid")]
    if let Some((version, cell_size)) = grid {
        tree.borrow_mut().measures.add_char_grid(id, cell_size);
        bind(tree, Some(Prop::Dynamic(Box::new(move || version.get()))), move |tree, _: u64| tree.char_grid_changed(id));
    }
    let overlays = interaction.map(|i| interaction::attach(tree, id, *i)).unwrap_or_default();
    // 滚动视口：里面的虚拟列表挂载时要找到它的句柄
    let viewport = scroll.as_ref().map(|config| Mounting::enter(config.handle));

    // 静态位置与展开后的顺序相同。只有动态位置和会隐藏的行内元素需要另外记住声明顺序。
    let count = element.children.len() + usize::from(scroll.is_some());
    let grouped = !inlines.is_empty() || element.children.iter().any(|c| matches!(c, Child::Dynamic(_)));
    let mut children = Children::with_capacity(if grouped { 0 } else { count });
    let mut slots = Vec::with_capacity(if grouped { count + inlines.len() } else { 0 });
    let mut push_static = |slots: &mut Vec<ChildSlot>, child| {
        if grouped { slots.push(ChildSlot::Static(child)); } else { children.push(child); }
    };
    // 视口：托架是第一个子元素，内容挂在托架里（先托架后内容，和写成子元素时建节点的顺序一样）
    let scroll = scroll.map(|config| {
        let ScrollOptions { axes, handle, surface, holder, content, text_rows } = *config;
        if let Some(source) = text_rows {
            tree.borrow_mut().selection_roots.attach_rows(id, source);
        }
        let holder = mount_node(tree, *holder, false);
        let content = mount_node(tree, *content, false);
        {
            let mut t = tree.borrow_mut();
            if axes[0] {
                let layout = t.nodes[holder].layout;
                t.layout.set_scroll_x_holder(layout);
            }
            t.set_children(holder, [content].into_iter().collect(), Vec::new());
        }
        push_static(&mut slots, holder);
        scrolling::Parts { axes, handle, surface, holder, content }
    });
    if !element.children.is_empty() {
        let kind = tree.borrow().nodes.element_kind(id).map(|k| (k.name(), k.kind_mask()));
        if let Some((name, mask)) = kind.filter(|(_, mask)| mask.intersects(CHILDLESS)) {
            ignored_children(name, mask);
        }
    }
    let mut dynamic = Vec::new();
    for child in element.children {
        match child {
            Child::Static(child) => push_static(&mut slots, mount_node(tree, *child, false)),
            Child::Dynamic(children) => {
                dynamic.push((slots.len(), children));
                slots.push(ChildSlot::Dynamic(Vec::new()));
            }
        }
    }
    if !inlines.is_empty() {
        let mounted: Vec<(usize, NodeId)> = inlines.into_iter().map(|(span, element)| (span, mount_node(tree, element, false))).collect();
        slots.extend(mounted.iter().map(|&(_, node)| ChildSlot::Static(node)));
        inline::attach(tree, id, &mounted);
    }
    // 绕排的子元素是哪几个节点（按声明的位置）
    let statics: Vec<Option<NodeId>> = match flow {
        Some(_) if !grouped => children.iter().copied().map(Some).collect(),
        Some(_) => slots.iter().map(|s| if let ChildSlot::Static(n) = s { Some(*n) } else { None }).collect(),
        None => Vec::new(),
    };
    tree.borrow_mut().set_children(id, children, slots);
    if let Some(flow) = flow {
        flow::attach(tree, id, *flow, &statics);
    }
    for (slot, children) in dynamic {
        children.mount(tree, id, slot);
    }
    if let Some(parts) = scroll {
        scrolling::mount_viewport(tree, id, parts);
    }
    // 多行输入框：自己带滚动（内容是它自己画的）
    if let Some(handle) = own_scroll {
        scrolling::mount_own_viewport(tree, id, handle);
    }
    drop(viewport);
    // 要等子元素、视口建好的属性
    for entry in late {
        bind_prop(tree, id, entry);
    }
    if !overlays.is_empty() {
        // 浮层内容延迟挂载，不能把首次字体扫描留到用户点击时。
        tree.borrow_mut().text.ensure_fonts();
        overlays::declare(tree, id, overlays);
    }
    if let Some(on_mount) = element.events.on_mount {
        on_mount();
    }
    id
}

/// 容器的几样：是不是滚动视口、绕排容器、网格（种类对象在节点上，这几样在建造者上）
#[derive(Clone, Copy)]
struct Arrangement {
    scroll: bool,
    flow: bool,
    grid: bool,
}

/// 按注册表的顺序绑定元素上设了的属性，返回要等子元素挂好才绑定的那几个。
/// 只适用于某几种元素的属性设在别的元素上时不绑定（本来也不起作用），调试构建里提示一次
fn bind_props(tree: &TreeRef, id: NodeId, mut props: Props, arrangement: Arrangement) -> InlineVec<Entry, 2> {
    bind_shared_spacing(tree, id, &mut props, PropSet::EMPTY);
    let mut late = InlineVec::new();
    let mut mask = None;
    for entry in props.into_entries() {
        let meta = entry.id.metadata();
        if meta.applies_to != KindMask::ANY {
            let mask = *mask.get_or_insert_with(|| kind_of(&tree.borrow(), id, arrangement));
            if !meta.applies_to.intersects(mask) {
                misapplied(entry.id, mask);
                tree.borrow_mut().forget_source(id, entry.id);
                continue;
            }
        }
        if meta.late {
            late.push(entry);
        } else {
            bind_prop(tree, id, entry);
        }
    }
    late
}

/// 同一简写剩下的边共用一个副作用。先按最终目标过滤，再合并同源绑定，
/// 使一次信号更新只求值一次，同时保留每条边自己的覆盖层和过渡。
pub(super) fn bind_shared_spacing(tree: &TreeRef, id: NodeId, props: &mut Props, skip: PropSet) -> PropSet {
    let mut written = PropSet::EMPTY;
    while let Some(entry) = props.entries().iter().find(|e| {
        e.id.is_spacing() && !skip.contains(e.id) && matches!(e.slot, Slot::Shared(_))
    }) {
        let first = entry.id;
        let slot = props.take(first).unwrap().slot;
        let mut parts = InlineVec::<PropId, 4>::new();
        parts.push(first);
        for other in props.entries() {
            if other.id.is_spacing() && !skip.contains(other.id) && other.slot.identity() == slot.identity() {
                parts.push(other.id);
            }
        }
        for &part in &parts {
            written.insert(part);
            if part != first {
                props.take(part);
            }
        }
        let weak = Rc::downgrade(tree);
        let bind = || Effect::new(move || {
            let Some(value) = slot.get::<crate::layout::Length>() else { return };
            let Some(tree) = weak.upgrade() else { return };
            reactive::batch(|| {
                let mut t = tree.borrow_mut();
                for &part in &parts {
                    if let Some(v) = t.hold_back(id, part, value) {
                        t.set_spacing(id, part, v);
                    }
                }
            });
        });
        #[cfg(feature = "inspect")]
        reactive::inspect::labeled(super::inspect::raw(id), first.metadata().name, bind);
        #[cfg(not(feature = "inspect"))]
        bind();
    }
    written
}

/// 绑定一个属性。开发工具在看时，属性的副作用记着绑在哪个元素的哪个属性上（信号的"谁在读"）
pub(super) fn bind_prop(tree: &TreeRef, id: NodeId, entry: Entry) {
    let meta = entry.id.metadata();
    #[cfg(feature = "inspect")]
    reactive::inspect::labeled(super::inspect::raw(id), meta.name, || (meta.bind)(tree, id, entry.slot));
    #[cfg(not(feature = "inspect"))]
    (meta.bind)(tree, id, entry.slot);
}

/// 节点是哪种元素：带内容的由种类自己说（[`crate::kinds::ElementKind::kind_mask`]），容器是 `CONTAINER`；
/// 再加上滚动视口、绕排、网格的位
fn kind_of(tree: &Tree, id: NodeId, arrangement: Arrangement) -> KindMask {
    let mut mask = tree.nodes.element_kind(id).map_or(KindMask::CONTAINER, |kind| kind.kind_mask());
    if arrangement.scroll {
        mask |= KindMask::SCROLL;
    }
    if arrangement.flow {
        mask |= KindMask::FLOW;
    }
    if arrangement.grid {
        mask |= KindMask::GRID;
    }
    mask
}

thread_local! {
    /// 设在不适用的元素上的属性（只在调试构建里记）：(属性, 元素的种类)
    static MISAPPLIED: std::cell::RefCell<Vec<(PropId, KindMask)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// 属性设在了不适用的元素上（比如 `placeholder` 设在不是输入框的元素上）：调试构建里每个属性提示一次
fn misapplied(prop: PropId, kind: KindMask) {
    if cfg!(debug_assertions) {
        MISAPPLIED.with(|m| {
            let mut m = m.borrow_mut();
            if !m.iter().any(|(p, _)| *p == prop) {
                tracing::warn!(property = prop.name(), element = ?kind, "属性设在了不适用的元素上，不起作用（适用于 {:?}）", prop.metadata().applies_to);
            }
            m.push((prop, kind));
        });
    }
}

/// 取走调试构建里记下的"属性设在了不适用的元素上"：(属性, 元素的种类)。测试用；发布构建里总是空的
pub fn take_misapplied() -> Vec<(PropId, KindMask)> {
    MISAPPLIED.with(|m| std::mem::take(&mut *m.borrow_mut()))
}

/// 自己画内容、不排子元素的种类：文字、输入框、路径、图片、画布、字符网格。挂在它们上面的子元素不显示
const CHILDLESS: KindMask = KindMask::TEXT
    .union(KindMask::EDITOR)
    .union(KindMask::PATH)
    .union(KindMask::IMAGE)
    .union(KindMask::CANVAS)
    .union(KindMask::CHAR_GRID);

thread_local! {
    /// 挂了子元素的不排子元素的种类（只在调试构建里记）
    static IGNORED_CHILDREN: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// 子元素挂在了不排子元素的元素上（`text("…").child(..)`，编译得过，但子元素不显示）：调试构建里每种元素提示一次
fn ignored_children(kind: &'static str, mask: KindMask) {
    if cfg!(debug_assertions) {
        IGNORED_CHILDREN.with(|m| {
            let mut m = m.borrow_mut();
            if !m.contains(&kind) {
                let hint = if mask.intersects(KindMask::TEXT) {
                    "要在文字里放元素用 rich_text().inline(..)，要排在文字旁边就和文字一起放进 row() / column()"
                } else {
                    "要叠在它上面，就和它一起放进一个容器（row()、column()、rect()）"
                };
                tracing::warn!(element = kind, "{kind} 元素不排子元素，挂在它上面的 .child(..) 不显示；{hint}");
            }
            m.push(kind);
        });
    }
}

/// 取走调试构建里记下的"子元素挂在了不排子元素的元素上"：元素种类的名字。测试用；发布构建里总是空的
pub fn take_ignored_children() -> Vec<&'static str> {
    IGNORED_CHILDREN.with(|m| std::mem::take(&mut *m.borrow_mut()))
}

/// 图片淡入：解码好之前透明度是 0，之后是设的透明度（没设时是 1）
fn fade_in_opacity(props: &mut Props, loaded: reactive::Signal<bool>) {
    let opacity = props.take(PropId::OPACITY).map(|e| e.slot);
    let slot = match opacity {
        None => Slot::Bound(Box::new(move || if loaded.get() { 1.0f32 } else { 0.0 })),
        Some(Slot::Static(Stored::F32(v))) => Slot::Bound(Box::new(move || if loaded.get() { v } else { 0.0 })),
        Some(slot) => Slot::Bound(Box::new(move || if loaded.get() { slot.get::<f32>().unwrap_or(1.0) } else { 0.0 })),
    };
    props.put(PropId::OPACITY, slot, false);
}

/// 静态值直接写入；绑定值建一个副作用，信号变化时重新求值并写入。
/// 求值（用户代码）在借用树之前完成，副作用里可以安全地读任何信号。
/// 属性表以外的东西（输入框的值、富文本的段、浮层、无障碍的提示……）用它
pub(crate) fn bind<T: 'static>(tree: &TreeRef, prop: Option<Prop<T>>, apply: impl Fn(&mut Tree, T) + 'static) {
    match prop {
        None => {}
        Some(Prop::Static(value)) => apply(&mut tree.borrow_mut(), value),
        Some(Prop::Dynamic(f)) => {
            let tree: Weak<RefCell<Tree>> = Rc::downgrade(tree);
            Effect::new(move || {
                let value = f();
                if let Some(tree) = tree.upgrade() {
                    apply(&mut tree.borrow_mut(), value);
                }
            });
        }
    }
}
