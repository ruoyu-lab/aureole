//! 命令面板：按 ⌘K（Windows、Linux 是 Ctrl+K）弹出来，打几个字找到应用里的动作，回车就执行。
//! 各处用 [`commands`] 登记自己的命令，归登记它的作用域所有：在页面里登记的，离开这一页就没了。

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{Scope, WindowHandle, on_cleanup, shortcut, window_size};

use crate::chord::chord_label;
use crate::host::{belongs, next_id};
use crate::parts::palette as part;
use crate::search;

/// 记住最近用过的几条
const RECENT: usize = 5;

/// 一条命令，[`command`] 建
#[derive(Clone)]
pub struct Command {
    label: String,
    group: String,
    icon: Option<Rc<dyn Fn() -> Element>>,
    shortcut: Option<String>,
    keywords: String,
    run: Rc<dyn Fn()>,
}

/// 名字是 `label`、执行 `run` 的命令。名字写成动作（"新建笔记""切换深色"），同一个窗口里不要重复
pub fn command(label: impl Into<String>, run: impl Fn() + 'static) -> Command {
    Command { label: label.into(), group: String::new(), icon: None, shortcut: None, keywords: String::new(), run: Rc::new(run) }
}

impl Command {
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

#[derive(Clone, Copy)]
struct State {
    sources: Signal<Vec<Source>>,
    /// 哪个窗口开着命令面板
    open: Signal<Option<Option<WindowHandle>>>,
    recent: Signal<Vec<String>>,
}

thread_local! {
    static STATE: Cell<Option<State>> = const { Cell::new(None) };
}

/// 这个线程的命令（第一次用到时建，建在所有作用域之外）
fn state() -> State {
    STATE.get().unwrap_or_else(|| {
        let state = aureole::detached(|| State { sources: signal(Vec::new()), open: signal(None), recent: signal(Vec::new()) });
        STATE.set(Some(state));
        state
    })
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
    shortcut("CmdOrCtrl+K", || if is_open() { close() } else { open_commands() });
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

fn register(commands: Rc<dyn Fn() -> Vec<Command>>, pages: bool) {
    let (id, sources) = (next_id(), state().sources);
    sources.update(|s| s.push(Source { id, window: current_window(), commands, pages }));
    if Scope::current().is_some() {
        on_cleanup(move || sources.update(|s| s.retain(|s| s.id != id)));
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

/// 最近执行过的命令的名字，新的在前：应用要记住时存下来，下次启动时放回去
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
    sources.iter().filter(|s| own || !s.pages).flat_map(|s| untracked(|| (s.commands)())).collect()
}

/// 列表里的一行：一条命令，或者一组的标题
#[derive(Clone, PartialEq, Eq, Hash)]
enum Line {
    Group(String),
    Item { index: usize, marks: Vec<usize> },
}

/// 找：没打字时最近用过的在前，然后一组一组地列；打了字按对得上的程度排
fn find(all: &[Command], recent: &[String], query: &str) -> Vec<Line> {
    if query.trim().is_empty() {
        let recent: Vec<usize> = recent.iter().filter_map(|label| all.iter().position(|c| c.label == *label)).collect();
        let mut lines = Vec::new();
        if !recent.is_empty() {
            lines.push(Line::Group("最近使用".into()));
            lines.extend(recent.iter().map(|index| Line::Item { index: *index, marks: Vec::new() }));
        }
        let rest: Vec<usize> = (0..all.len()).filter(|i| !recent.contains(i)).collect();
        let mut seen = HashSet::new();
        for group in rest.iter().map(|i| &all[*i].group).filter(|g| seen.insert(*g)) {
            if !group.is_empty() {
                lines.push(Line::Group(group.clone()));
            }
            lines.extend(rest.iter().filter(|i| all[**i].group == *group).map(|index| Line::Item { index: *index, marks: Vec::new() }));
        }
        return lines;
    }
    let mut hits: Vec<(i32, Line)> = all
        .iter()
        .enumerate()
        .filter_map(|(index, c)| search::matches(query, &c.label, &[&c.keywords, &c.group]).map(|hit| (hit.score, Line::Item { index, marks: hit.marks })))
        .collect();
    // 分数一样的保持登记的顺序
    hits.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    hits.into_iter().map(|(_, line)| line).collect()
}

/// 弹出来的那一块
fn panel(here: Option<WindowHandle>) -> Element {
    let all = Rc::new(collect(here));
    let recent = state().recent.get_untracked();
    let query = signal(String::new());
    // 回车会执行的是第几条（`all` 里的）
    let active = signal(None::<usize>);
    // 用键盘换的：滚进看得见的地方
    let follow = signal(false);

    let lines = {
        let all = all.clone();
        memo(move || query.with(|q| find(&all, &recent, q)))
    };
    let items = memo(move || lines.with(|l| l.iter().filter_map(|l| if let Line::Item { index, .. } = l { Some(*index) } else { None }).collect::<Vec<_>>()));
    Effect::new(move || {
        active.set(items.with(|i| i.first().copied()));
        follow.set(true);
    });

    let run = {
        let all = all.clone();
        Rc::new(move |index: usize| {
            let command = all[index].clone();
            state().recent.update(|r| {
                r.retain(|label| *label != command.label);
                r.insert(0, command.label.clone());
                r.truncate(RECENT);
            });
            close();
            command.run();
        })
    };
    let enter = run.clone();
    let on_key = move |e: &KeyEvent| {
        if e.composing {
            return;
        }
        let by: isize = if e.is("ArrowDown") {
            1
        } else if e.is("ArrowUp") {
            -1
        } else if e.is("Enter") {
            if let Some(index) = active.get_untracked() {
                enter(index);
            }
            return e.stop_propagation();
        } else {
            return;
        };
        items.with_untracked(|items| {
            if items.is_empty() {
                return;
            }
            let at = items.iter().position(|i| Some(*i) == active.get_untracked()).map_or(-1, |i| i as isize);
            active.set(Some(items[(at + by).rem_euclid(items.len() as isize) as usize]));
            follow.set(true);
        });
        e.stop_propagation();
    };

    // 有一条带图标，别的也空出图标的位置，名字对齐
    let icons = all.iter().any(|c| c.icon.is_some());
    let line = Rc::new(move |line: Line| match line {
        Line::Group(title) => text(title).style(&part::GROUP.style()),
        Line::Item { index, marks } => {
            let run = run.clone();
            item(&all[index], &marks, icons, move || active.get() == Some(index), follow)
                // 指针动了才换：列表在它下面滚动不算
                .on_pointer_move(move || {
                    follow.set(false);
                    active.set(Some(index));
                })
                .on_click(move || run(index))
        }
    });
    let list = move || {
        let line = line.clone();
        let list = column().style(&part::LIST.style()).accessibility_role(Role::ListBox).each(move || lines.get(), Line::clone, move |l| line(l));
        scroll_y_fit(list).max_height(|| (window_size()[1] * 0.6).clamp(120.0, 420.0))
    };
    column()
        .style(&part::ROOT.style())
        .name("palette")
        .accessibility_role(Role::Dialog)
        .accessibility_name("命令")
        .on_key_down_capture(on_key)
        .child(
            row()
                .style(&part::SEARCH.style())
                .child(row().style(&crate::parts::search::ICON.style()).child(crate::glyphs::search(16.0)))
                .child(text_field(query).style(&part::INPUT.style()).name("palette:input").placeholder("搜索命令").accessibility_name("搜索命令")),
        )
        .child(rect().style(&part::LINE.style()))
        .child_when(move || items.with(|i| !i.is_empty()), list)
        .child_when(move || items.with(Vec::is_empty), move || text(move || format!("没有找到“{}”", query.get().trim())).style(&part::NOTHING.style()).name("palette:nothing"))
}

/// 一条命令
fn item(command: &Command, marks: &[usize], icons: bool, active: impl Fn() -> bool + Copy + 'static, follow: Signal<bool>) -> Element {
    let handle = ElementHandle::new();
    Effect::new(move || {
        if active() && follow.get() {
            handle.scroll_into_view();
        }
    });
    let mut el = row()
        .style_with(&part::ITEM.style(), &States::new().selected(active))
        .name(format!("palette:{}", command.label))
        .element_handle(handle)
        .accessibility_role(Role::ListBoxOption)
        .accessibility_name(command.label.clone())
        .accessibility_selected(active)
        .accessibility_active(active);
    if icons {
        let slot = row().style(&part::ICON.style());
        el = el.child(match &command.icon {
            Some(icon) => slot.child(icon()),
            None => slot,
        });
    }
    el = el.child(label(&command.label, marks).style(&part::LABEL.style()));
    if let Some(chord) = &command.shortcut {
        el = el.child(text(chord_label(chord)).style(&part::SHORTCUT.style()));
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
