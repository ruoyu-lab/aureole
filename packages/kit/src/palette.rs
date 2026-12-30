//! 命令面板：按 ⌘K（Windows、Linux 是 Ctrl+K）弹出来，打几个字找到应用里的动作，回车就执行。
//! 各处用 [`commands`] 登记自己的命令，归登记它的作用域所有：在页面里登记的，离开这一页就没了。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{Scope, Shortcut, WindowHandle, on_cleanup, shortcut, virtual_list, window_size};

use crate::chord::chord_label;
use crate::host::{belongs, next_id};
use crate::parts::palette as part;
use crate::search;

/// 记住最近用过的几条
const RECENT: usize = 5;

/// 一条命令，[`command`] 建
#[derive(Clone)]
pub struct Command {
    action: Option<aureole::Action>,
    label: String,
    group: String,
    icon: Option<Rc<dyn Fn() -> Element>>,
    shortcut: Option<String>,
    keywords: String,
    run: Rc<dyn Fn()>,
}

/// 名字是 `label`、执行 `run` 的命令。名字写成动作（"新建笔记""切换深色"），同一个窗口里不要重复
pub fn command(label: impl Into<String>, run: impl Fn() + 'static) -> Command {
    Command { action: None, label: label.into(), group: String::new(), icon: None, shortcut: None, keywords: String::new(), run: Rc::new(run) }
}

impl Command {
    /// 复用应用动作。面板按稳定标识记住最近使用项，禁用的动作不列出。
    pub fn from_action(action: &aureole::Action) -> Self {
        let run = action.clone();
        let mut item = command(action.label(), move || { run.run(); });
        item.action = Some(action.clone());
        item
    }

    fn identity(&self) -> &str {
        self.action.as_ref().map_or(&self.label, aureole::Action::id)
    }

    fn enabled(&self) -> bool {
        self.action.as_ref().is_none_or(aureole::Action::is_enabled)
    }

    /// 归在哪一组下面
    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = group.into();
        self
    }

    /// 前面的图标：返回元素的函数（每次显示时建）
    pub fn icon<V: View>(mut self, icon: impl Fn() -> V + 'static) -> Self {
        self.icon = Some(Rc::new(move || icon().into_element()));
        self
    }

    /// 快捷键，写法同 [`aureole::shortcut`]（`"CmdOrCtrl+N"`）。不用另外登记：不开命令面板按它也执行，右边按平台的写法显示
    pub fn shortcut(mut self, chord: impl Into<String>) -> Self {
        self.shortcut = Some(chord.into());
        self
    }

    /// 搜索时也找这些字（拼音、英文、别的叫法），不显示
    pub fn keywords(mut self, keywords: impl Into<String>) -> Self {
        self.keywords = keywords.into();
        self
    }

    /// 执行：在所有作用域之外（见 `dialog.rs`）
    fn run(&self) {
        aureole::detached(|| (self.run)());
    }
}

/// 一处登记的命令
#[derive(Clone)]
struct Source {
    id: u64,
    window: Option<WindowHandle>,
    commands: Rc<dyn Fn() -> Vec<Command>>,
    /// 应用外壳的页：应用自己登记过命令才一起出现
    pages: bool,
}

type PaletteViewFn = Rc<dyn Fn(CommandPaletteState) -> Element>;

#[derive(Clone)]
struct CustomView {
    id: u64,
    window: Option<WindowHandle>,
    view: PaletteViewFn,
}

#[derive(Clone, Copy)]
struct State {
    sources: Signal<Vec<Source>>,
    /// 哪个窗口开着命令面板
    open: Signal<Option<Option<WindowHandle>>>,
    recent: Signal<Vec<String>>,
    views: Signal<Vec<CustomView>>,
}

thread_local! {
    static STATE: Cell<Option<State>> = const { Cell::new(None) };
    /// 每个窗口只登记一条打开命令面板的 `CmdOrCtrl+K` 快捷键（多处调用 [`commands`] 不重复登记）
    static TOGGLE_SHORTCUTS: RefCell<Vec<(Option<WindowHandle>, Shortcut)>> = const { RefCell::new(Vec::new()) };
}

/// 这个线程的命令（第一次用到时建，建在所有作用域之外）
fn state() -> State {
    STATE.get().unwrap_or_else(|| {
        let state = aureole::detached(|| State { sources: signal(Vec::new()), open: signal(None), recent: signal(Vec::new()), views: signal(Vec::new()) });
        STATE.set(Some(state));
        state
    })
}

/// 命令面板列表中的一行匹配结果，供 [`CommandPaletteState::matches`] 返回
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CommandMatch {
    /// 分组标题（如“最近使用”或命令分组名）
    Group(String),
    /// 一条命中的命令
    Item {
        /// 命令在当前候选列表中的唯一序号（传给 [`CommandPaletteState::execute`]、[`CommandPaletteState::set_active`]）
        index: usize,
        /// 命令显示标题
        label: String,
        /// 所属分组名（未分组时为空串）
        group: String,
        /// 格式化后的平台快捷键展示文本
        shortcut: Option<String>,
        /// 匹配到的字符在 `label` 中的下标列表（便于高亮渲染）
        marks: Vec<usize>,
        /// 是否设置了前置图标
        has_icon: bool,
    },
}

struct PaletteShared {
    all: Vec<Command>,
    lines: Memo<Vec<CommandMatch>>,
    items: Memo<Vec<usize>>,
    here: Option<WindowHandle>,
}

/// 命令面板的无头状态（`Copy`）：管理搜索词、模糊匹配排序、最近使用记忆、键盘上下选择与执行关闭；
/// 默认命令面板界面也只调用这里的公开方法。通过 [`command_palette_view`] 完全替换命令面板外观时可直接驱动交互
#[derive(Clone, Copy)]
pub struct CommandPaletteState {
    query: Signal<String>,
    active: Signal<Option<usize>>,
    follow: Signal<bool>,
    shared: crate::Stored<PaletteShared>,
}

impl CommandPaletteState {
    /// 当前搜索词，响应式
    pub fn query(self) -> String {
        self.query.get()
    }

    /// 搜索词的底层信号（可直接传给 `text_field(state.query_signal())`）
    pub fn query_signal(self) -> Signal<String> {
        self.query
    }

    /// 修改搜索词
    pub fn set_query(self, query: impl Into<String>) {
        self.query.set(query.into());
    }

    /// 当前按分组/匹配度排好的展示行列表（含分组标题与命中命令），响应式
    pub fn matches(self) -> Vec<CommandMatch> {
        self.shared.get().lines.get()
    }

    /// 当前是否有任意命中的命令，响应式
    pub fn has_matches(self) -> bool {
        self.shared.get().items.with(|i| !i.is_empty())
    }

    /// 当前高亮待执行的命令序号，响应式
    pub fn active(self) -> Option<usize> {
        self.active.get()
    }

    /// 指定命令序号此刻是否高亮选中，响应式
    pub fn is_active(self, index: usize) -> bool {
        self.active.get() == Some(index)
    }

    /// 指针悬停到某条命令时更新当前高亮项（不触发键盘滚动跟随）
    pub fn set_active(self, index: Option<usize>) {
        self.follow.set(false);
        self.active.set(index);
    }

    /// 当前高亮项切换是否来自键盘导航（用于决定是否自动 `scroll_into_view`），响应式
    pub fn is_keyboard_follow(self) -> bool {
        self.follow.get()
    }

    /// 当前窗口的命令面板是否仍处于打开态，响应式
    pub fn is_open(self) -> bool {
        let here = self.shared.get().here;
        state().open.get().is_some_and(|w| belongs(w, here))
    }

    /// 候选命令里是否有任意一项设置了图标（便于统一预留图标列对齐）
    pub fn has_icons(self) -> bool {
        self.shared.get().all.iter().any(|c| c.icon.is_some())
    }

    /// 渲染第 `index` 条命令配置的前置图标（未配置时返回 `None`）
    pub fn icon(self, index: usize) -> Option<Element> {
        self.shared.get().all.get(index).and_then(|c| c.icon.as_ref().map(|ic| ic()))
    }

    /// 键盘向下选中下一条命令（到尾循环回第一条）
    pub fn select_next(self) {
        self.step(1);
    }

    /// 键盘向上选中上一条命令（到头循环到最后一条）
    pub fn select_prev(self) {
        self.step(-1);
    }

    fn step(self, by: isize) {
        let items = self.shared.get().items;
        items.with_untracked(|items| {
            if items.is_empty() {
                return;
            }
            let active = self.active.get_untracked();
            let at = items.iter().position(|i| Some(*i) == active);
            self.active.set(Some(items[crate::cycle_index(at, by, items.len())]));
            self.follow.set(true);
        });
    }

    /// 执行第 `index` 条命令：记录到 [`recent_commands`]、关闭命令面板并在作用域外运行回调；存在时返回 `true`
    pub fn execute(self, index: usize) -> bool {
        let command = self.shared.get().all.get(index).cloned();
        let Some(command) = command.filter(Command::enabled) else { return false };
        state().recent.update(|r| {
            r.retain(|label| *label != command.identity());
            r.insert(0, command.identity().to_owned());
            r.truncate(RECENT);
        });
        close();
        command.run();
        true
    }

    /// 执行当前高亮选中的命令；有选中项时返回 `true`
    pub fn execute_active(self) -> bool {
        let Some(index) = self.active.get_untracked() else { return false };
        self.execute(index)
    }

    /// 关闭命令面板
    pub fn close(self) {
        close();
    }

    /// 处理命令面板按键（↑↓ 移动高亮项、Enter 执行当前高亮项；输入法组合中自动忽略）；消费按键时返回 `true`
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        if e.composing {
            return false;
        }
        if e.is("ArrowDown") {
            self.select_next();
            true
        } else if e.is("ArrowUp") {
            self.select_prev();
            true
        } else if e.is("Enter") {
            self.execute_active();
            true
        } else {
            false
        }
    }
}

/// 为当前窗口注册自定义命令面板界面（完全替换默认面板外观，同时保留 [`commands`]、快捷键与 [`CommandPaletteState`] 的搜索、排序与执行逻辑）。
/// 随当前响应式作用域卸载自动恢复默认界面
pub fn command_palette_view<V: View>(view: impl Fn(CommandPaletteState) -> V + 'static) {
    let window = current_window();
    let (id, views) = (next_id(), state().views);
    let view: PaletteViewFn = Rc::new(move |s| view(s).into_element());
    views.update(|list| list.push(CustomView { id, window, view }));
    if Scope::current().is_some() {
        on_cleanup(move || views.update(|list| list.retain(|v| v.id != id)));
    }
}

/// 登记这个窗口的命令，按 ⌘K（Ctrl+K）就能找到；应用外壳的各页也一起能找到。`list` 里读到的信号变了命令跟着变，
/// 登记它的作用域释放（页面换了、窗口关了）时去掉，可以在几个地方登记
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// App::new(|| {
///     commands(|| vec![
///         command("新建笔记", || toast("新建")).group("笔记").shortcut("CmdOrCtrl+N").keywords("xinjian new"),
///         command("切换深色", || aureole::set_appearance_mode(AppearanceMode::Dark)).group("外观"),
///     ]);
///     host(column())
/// });
/// ```
pub fn commands(list: impl Fn() -> Vec<Command> + 'static) {
    let list: Rc<dyn Fn() -> Vec<Command>> = Rc::new(list);
    register(list.clone(), false);
    // 命令自己的快捷键：命令变了重新登记
    Effect::new(move || {
        for command in list() {
            if let Some(chord) = command.shortcut.clone() {
                shortcut(&chord, move || {
                    close();
                    command.run();
                });
            }
        }
    });
}

/// 应用外壳的各页：换到哪一页
pub(crate) fn register_pages(list: impl Fn() -> Vec<Command> + 'static) {
    register(Rc::new(list), true);
}

fn ensure_toggle_shortcut(window: Option<WindowHandle>) {
    TOGGLE_SHORTCUTS.with(|list| {
        let mut list = list.borrow_mut();
        if list.iter().any(|(w, _)| *w == window) {
            return;
        }
        // 在作用域外登记，避免先挂载的那一处卸载时把同窗口其他命令源的快捷键一起取消；
        // 等该窗口所有应用命令源都卸载时再由 `prune_toggle_shortcut` 显式清理
        let handle = aureole::detached(|| shortcut("CmdOrCtrl+K", || if is_open() { close() } else { open_commands() }));
        list.push((window, handle));
    });
}

fn prune_toggle_shortcut(window: Option<WindowHandle>) {
    let still_has = state().sources.with_untracked(|s| s.iter().any(|s| !s.pages && s.window == window));
    if !still_has {
        TOGGLE_SHORTCUTS.with(|list| {
            let mut list = list.borrow_mut();
            if let Some(pos) = list.iter().position(|(w, _)| *w == window) {
                let (_, handle) = list.remove(pos);
                handle.cancel();
            }
        });
    }
}

fn register(commands: Rc<dyn Fn() -> Vec<Command>>, pages: bool) {
    let window = current_window();
    let (id, sources) = (next_id(), state().sources);
    sources.update(|s| s.push(Source { id, window, commands, pages }));
    if !pages {
        ensure_toggle_shortcut(window);
    }
    if Scope::current().is_some() {
        on_cleanup(move || {
            sources.update(|s| s.retain(|s| s.id != id));
            if !pages {
                prune_toggle_shortcut(window);
            }
        });
    }
}

/// 打开命令面板（在调用它的窗口里）：放一个搜索按钮时用，快捷键已经登记好了
pub fn open_commands() {
    crate::host::warn_unhosted();
    if !crate::host::has_dialog() {
        state().open.set(Some(current_window()));
    }
}

fn is_open() -> bool {
    state().open.with_untracked(Option::is_some)
}

fn close() {
    state().open.set(None);
}

/// 最近执行过的命令，新的在前。共享动作使用稳定标识，普通命令使用标题，可保存后在下次启动时还原。
pub fn recent_commands() -> Signal<Vec<String>> {
    state().recent
}

/// 命令面板的浮层和开关，[`crate::host`] 挂在窗口的根上
pub(crate) fn layer(here: Option<WindowHandle>) -> (impl Fn() -> bool + 'static, Overlay) {
    let open = state().open;
    let overlay = Overlay::new(move || crate::motion::enter(panel(here), -8.0, 1.0, 120))
        .at(|| {
            let [w, h] = window_size();
            [w / 2.0, (h * 0.14).max(16.0)]
        })
        .placement(Placement::bottom())
        .modal(true)
        .backdrop(Color::rgba(0, 0, 0, 0.12))
        .backdrop_transition(crate::motion::fade(120))
        .on_dismiss(|_| close());
    (move || open.get().is_some_and(|w| belongs(w, here)), overlay)
}

/// 这个窗口此刻的命令
fn collect(here: Option<WindowHandle>) -> Vec<Command> {
    let sources: Vec<Source> = state().sources.with_untracked(|s| s.iter().filter(|s| belongs(s.window, here)).cloned().collect());
    let own = sources.iter().any(|s| !s.pages);
    sources.iter().filter(|s| own || !s.pages).flat_map(|s| untracked(|| (s.commands)())).filter(Command::enabled).collect()
}

/// 找：没打字时最近用过的在前，然后一组一组地列；打了字按对得上的程度排
fn find(all: &[Command], recent: &[String], query: &str) -> Vec<CommandMatch> {
    let make_item = |index: usize, marks: Vec<usize>| {
        let c = &all[index];
        CommandMatch::Item {
            index,
            label: c.label.clone(),
            group: c.group.clone(),
            shortcut: c.shortcut.as_deref().map(chord_label),
            marks,
            has_icon: c.icon.is_some(),
        }
    };
    if query.trim().is_empty() {
        let recent: Vec<usize> = recent.iter().filter_map(|label| all.iter().position(|c| c.identity() == label)).collect();
        let mut lines = Vec::new();
        if !recent.is_empty() {
            lines.push(CommandMatch::Group(crate::texts::with_kit_texts(|t| t.palette_recent.clone())));
            lines.extend(recent.iter().map(|index| make_item(*index, Vec::new())));
        }
        let mut positions = HashMap::new();
        let mut groups = Vec::<(&str, Vec<usize>)>::new();
        for (i, command) in all.iter().enumerate() {
            if recent.contains(&i) { continue; }
            let name = command.group.as_str();
            let slot = *positions.entry(name).or_insert_with(|| {
                groups.push((name, Vec::new()));
                groups.len() - 1
            });
            groups[slot].1.push(i);
        }
        for (name, members) in groups {
            if !name.is_empty() { lines.push(CommandMatch::Group(name.to_owned())); }
            lines.extend(members.into_iter().map(|i| make_item(i, Vec::new())));
        }
        return lines;
    }
    let mut query = search::Query::new(query);
    let mut hits: Vec<(i32, CommandMatch)> = all
        .iter()
        .enumerate()
        .filter_map(|(index, c)| query.hit(&c.label, &[&c.keywords, &c.group]).map(|hit| (hit.score, make_item(index, hit.marks))))
        .collect();
    // 分数一样的保持登记的顺序
    hits.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    hits.into_iter().map(|(_, line)| line).collect()
}

/// 弹出来的那一块（默认面板只调用 [`CommandPaletteState`] 的公开方法）
fn panel(here: Option<WindowHandle>) -> Element {
    let all = collect(here);
    let recent = state().recent.get_untracked();
    let query = signal(String::new());
    // 回车会执行的是第几条（`all` 里的）
    let active = signal(None::<usize>);
    // 用键盘换的：滚进看得见的地方
    let follow = signal(false);

    let all_for_lines = all.clone();
    let lines = memo(move || query.with(|q| find(&all_for_lines, &recent, q)));
    let items = memo(move || lines.with(|l| l.iter().filter_map(|l| if let CommandMatch::Item { index, .. } = l { Some(*index) } else { None }).collect::<Vec<_>>()));
    Effect::new(move || {
        active.set(items.with(|i| i.first().copied()));
        follow.set(true);
    });

    let palette_state = CommandPaletteState {
        query,
        active,
        follow,
        shared: crate::Stored::new(PaletteShared { all, lines, items, here }),
    };

    let custom = state().views.with_untracked(|views| views.iter().rev().find(|v| belongs(v.window, here)).map(|v| v.view.clone()));
    if let Some(custom) = custom {
        return custom(palette_state);
    }

    // 有一条带图标，别的也空出图标的位置，名字对齐
    let icons = palette_state.has_icons();
    let list = move || {
        let m = aureole::theme::metrics();
        let group_h = part::group_height(&m);
        let item_h = part::item_height(&m);
        let slot_h = move |entry: &CommandMatch| match entry {
            CommandMatch::Group(_) => group_h + 1.0,
            CommandMatch::Item { .. } => item_h + 1.0,
        };
        let lines_memo = palette_state.shared.get().lines;
        let total_height = memo(move || lines_memo.with(|l| l.iter().map(slot_h).sum::<f32>()));
        let scroll = ScrollHandle::new();
        Effect::new(move || {
            let Some(active_index) = palette_state.active() else { return };
            if !palette_state.is_keyboard_follow() {
                return;
            }
            let first_item = palette_state.shared.get().items.with_untracked(|i| i.first().copied());
            let pos = lines_memo.with_untracked(|lines| {
                let mut y = 0.0f32;
                for entry in lines {
                    let h = slot_h(entry);
                    if matches!(entry, CommandMatch::Item { index, .. } if *index == active_index) {
                        return Some((y, h));
                    }
                    y += h;
                }
                None
            });
            let Some((top, h)) = pos else { return };
            untracked(|| {
                if first_item == Some(active_index) {
                    scroll.jump_to(0.0, 0.0);
                    return;
                }
                let (offset, viewport) = (scroll.offset_y(), scroll.viewport_size()[1]);
                if viewport <= 0.0 {
                    return;
                }
                if top < offset {
                    scroll.jump_to(0.0, top);
                } else if top + h > offset + viewport {
                    scroll.jump_to(0.0, top + h - viewport);
                }
            });
        });
        let vlist = virtual_list(lines_memo, CommandMatch::clone, slot_h, move |entry| match entry {
            CommandMatch::Group(title) => text(title).style(&part::GROUP.style()).height(group_h),
            CommandMatch::Item { index, label: name, shortcut, marks, .. } => item(palette_state, index, &name, shortcut.as_deref(), &marks, icons)
                .height(item_h)
                // 指针动了才换：列表在它下面滚动不算
                .on_pointer_move(move || palette_state.set_active(Some(index)))
                .on_click(move || {
                    palette_state.execute(index);
                }),
        })
        .scroll_handle(scroll)
        .accessibility_role(Role::ListBox)
        .height(move || {
            let max_h = ((window_size()[1] * 0.6).clamp(120.0, 420.0) - 12.0).max(item_h);
            total_height.get().min(max_h)
        });
        column().style(&part::LIST.style()).child(vlist)
    };
    column()
        .style(&part::ROOT.style())
        .name("palette")
        .accessibility_role(Role::Dialog)
        .accessibility_name(|| crate::texts::with_kit_texts(|t| t.palette_title.clone()))
        .on_key_down_capture(move |e: &KeyEvent| {
            if palette_state.handle_key(e) {
                e.stop_propagation();
            }
        })
        .child(
            row()
                .style(&part::SEARCH.style())
                .child(row().style(&crate::parts::search::ICON.style()).child(crate::glyphs::search(16.0)))
                .child(
                    text_field(palette_state.query_signal())
                        .style(&part::INPUT.style())
                        .name("palette:input")
                        .placeholder(|| crate::texts::with_kit_texts(|t| t.palette_placeholder.clone()))
                        .accessibility_name(|| crate::texts::with_kit_texts(|t| t.palette_placeholder.clone())),
                ),
        )
        .child(rect().style(&part::LINE.style()))
        .child_when(move || palette_state.has_matches(), list)
        .child_when(move || !palette_state.has_matches(), move || {
            text(move || {
                let q = palette_state.query();
                crate::texts::with_kit_texts(|t| t.format_palette_empty(q.trim()))
            })
            .style(&part::NOTHING.style())
            .name("palette:nothing")
        })
}

/// 一条命令（只调用 [`CommandPaletteState`] 公开方法）
fn item(palette: CommandPaletteState, index: usize, name: &str, shortcut: Option<&str>, marks: &[usize], icons: bool) -> Element {
    let active = move || palette.is_active(index);
    let mut el = row()
        .style_with(&part::ITEM.style(), &States::new().selected(active))
        .name(format!("palette:{name}"))
        .accessibility_role(Role::ListBoxOption)
        .accessibility_name(name.to_owned())
        .accessibility_selected(active)
        .accessibility_active(active);
    if icons {
        let slot = row().style(&part::ICON.style());
        el = el.child(match palette.icon(index) {
            Some(icon) => slot.child(icon),
            None => slot,
        });
    }
    el = el.child(label(name, marks).style(&part::LABEL.style()));
    if let Some(chord) = shortcut {
        el = el.child(text(chord.to_owned()).style(&part::SHORTCUT.style()));
    }
    el
}

/// 名字，对上的字加粗
fn label(name: &str, marks: &[usize]) -> Element {
    if marks.is_empty() {
        return text(name.to_owned());
    }
    let mut runs: Vec<(bool, String)> = Vec::new();
    for (i, c) in name.chars().enumerate() {
        let marked = marks.contains(&i);
        match runs.last_mut() {
            Some((same, run)) if *same == marked => run.push(c),
            _ => runs.push((marked, c.to_string())),
        }
    }
    runs.into_iter().fold(rich_text(), |el, (marked, run)| if marked { el.span(span(run).font_weight(700.0)) } else { el.span(run) })
}
