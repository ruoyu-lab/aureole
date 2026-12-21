//! 官方库最小起手模板：应用外壳、一体标题栏、可拖动分栏、Markdown 实时预览、设置页、抽屉表单、命令面板与动态换肤。
//! 教程第 28 章（`docs/guide/28-用官方库搭应用.md`）里的代码示例全部直接取自本文件。
//!
//! ```bash
//! cd packages && cargo run --release -p aureole-notes --bin starter
//! ```

use aureole::prelude::*;
use aureole_kit::prelude::*;
use aureole_theme::{Corners, Look, Size};

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Notes,
    Settings,
    About,
}

#[derive(Clone)]
struct Note {
    id: u32,
    title: String,
    body: Signal<String>,
}

const WELCOME_MD: &str = "\
# 欢迎使用 Aureole 官方库

这份起手模板**一行样式都没写**，用 `aureole-kit`、`aureole-theme` 和 `aureole-icons` 搭出完整桌面应用骨架。

## 核心特性

- [x] `shell` 侧栏导航与 `top_bar::integrated()` 一体标题栏
- [x] `split` 可拖动分栏与 `markdown` 零依赖渲染
- [x] `Look` 现场换外观、`commands` ⌘K 命令面板

```rust
App::new(app)
    .title(\"小笔记\")
    .size(920, 620)
    .window(shell_window)
    .run();
```

| 快捷键 | 作用 |
| :--- | :--- |
| `⌘K` / `Ctrl+K` | 打开命令面板 |
| `⌘N` / `Ctrl+N` | 新建笔记 |
";

const GUIDE_MD: &str = "\
# 定制局部外观

装上 `Look` 之后，照样可以通过 `Theme::from(look).part(..)` 只微调某一个部位，其余部位保持整套外观一致。

> 颜色类变化会立即生效；圆角、疏密大小与分组样式在元素建好时读取，放进 `child_keyed` 里即可实时整套切换。
";

/// 基于 `Look` 构建主题，并演示如何用 `parts` 局部微调单个部位
fn build_theme(look: Look) -> Theme {
    Theme::from(look).part(&aureole_kit::parts::markdown::QUOTE_BAR, |s| s.background(aureole::theme::tone(|p| p.accent)))
}

/// 笔记页：左侧列表 + 右侧 Markdown 阅读/实时编辑分栏；手机窄屏自动收成单栏，点列表项滑入详情、左边缘右滑或顶栏返回
fn notes_page(notes: Signal<Vec<Note>>, selected: Signal<u32>, editing: Signal<bool>, showing: Signal<SplitPane>) -> Element {
    let left = page("笔记")
        .note(move || format!("{} 篇", notes.with(Vec::len)))
        .action(button("新建").primary().on_click(move || open_new_note_drawer(notes, selected, showing)))
        .child(
            list(move || notes.get(), |n| n.id, move |n| {
                let id = n.id;
                list_row(n.title).leading(icons::file_text()).on_click(move || {
                    selected.set(id);
                    showing.set(SplitPane::Second);
                })
            })
            .empty(move || empty("还没有笔记").icon(icons::inbox()).action(button("新建第一篇").primary().on_click(move || open_new_note_drawer(notes, selected, showing)))),
        )
        .build();

    let right = column().grow(1).min_width(0).min_height(0).child_keyed(
        move || (selected.get(), editing.get()),
        move |(id, is_edit)| {
            let Some(note) = notes.with(|all| all.iter().find(|n| n.id == id).cloned().or_else(|| all.first().cloned())) else {
                return page("笔记").child(empty("选一篇笔记开始阅读").icon(icons::file_text())).build();
            };
            let body = note.body;
            let toggle = segmented(editing, [(false, "阅读"), (true, "编辑")]);
            let preview = move || markdown(body).on_link_click(|url| toast(format!("打开链接：{url}"))).on_copy(|_| toast("已复制代码"));
            if is_edit {
                let editor = page(note.title).note("编辑 Markdown 源码，下方实时预览").action(toggle).child(field("源码", body).control(text_area)).build();
                let live = page("实时预览").child(preview()).build();
                split(editor, live).direction(Direction::Column).initial(220.0).min(140.0).min_second(160.0).build()
            } else {
                page(note.title).action(toggle).child(preview()).build()
            }
        },
    );

    split(left, right).initial(260.0).min(200.0).min_second(320.0).showing(showing).build()
}

/// 侧边抽屉 + 表单校验：点「新建」滑出，校验通过后追加笔记并弹轻提示
fn open_new_note_drawer(notes: Signal<Vec<Note>>, selected: Signal<u32>, showing: Signal<SplitPane>) {
    drawer("新建笔记")
        .content(move |d| {
            let f = form();
            let title = signal(String::new());
            let summary = signal(String::new());
            sheet()
                .child(f.field("标题", title).required().control(|v| text_field(v).placeholder("给笔记起个名字")))
                .child(f.field("首段内容", summary).note("可选，支持 Markdown 语法").control(|v| text_area(v).placeholder("记录你的想法…")))
                .actions(
                    actions()
                        .confirm("创建", move || {
                            f.submit(|| {
                                let name = title.get_untracked().trim().to_owned();
                                let intro = summary.get_untracked();
                                let md = if intro.trim().is_empty() { format!("# {name}\n\n从这里开始记录。") } else { format!("# {name}\n\n{intro}") };
                                let id = notes.with_untracked(|all| all.iter().map(|n| n.id).max().unwrap_or(0) + 1);
                                notes.update(|all| all.insert(0, Note { id, title: name, body: signal(md) }));
                                selected.set(id);
                                showing.set(SplitPane::Second);
                                d.close();
                                toast("已创建笔记");
                            });
                        })
                        .cancel("取消", move || d.close()),
                )
        })
        .show();
}

/// 设置页：横幅、分组设置行、动态切外观与危险操作确认对话框
fn settings_page(look: Signal<Look>, show_tip: Signal<bool>, notes: Signal<Vec<Note>>) -> Element {
    let corners = signal(look.with_untracked(|l| l.corners));
    let size = signal(look.with_untracked(|l| l.size));
    page("设置")
        .note("修改外观立即生效，按 ⌘K 可随时打开命令面板")
        .banner(banner("当前使用官方库最小模板").note("可随时切换预设、圆角和疏密大小").open(show_tip))
        .child(
            group("外观")
                .row(
                    setting("预设")
                        .note("先选一套现成的，再微调圆角和大小")
                        .control(button("通透").on_click(move || look.set(Look::clear())))
                        .control(button("浮起").on_click(move || look.set(Look::floating())))
                        .control(button("淡彩").on_click(move || look.set(Look::tinted()))),
                )
                .row(setting("圆角").control(segmented(corners, [(Corners::None, "关闭"), (Corners::Small, "小"), (Corners::Medium, "中"), (Corners::Large, "大"), (Corners::Pill, "胶囊")]).on_change(move |c| {
                    look.update(|l| *l = l.corners(c));
                })))
                .row(setting("大小").control(segmented(size, [(Size::Small, "小"), (Size::Medium, "适中"), (Size::Large, "大")]).on_change(move |sz| {
                    look.update(|l| *l = l.size(sz));
                }))),
        )
        .actions(
            actions()
                .extra(button("清空全部笔记…").danger().on_click(move || {
                    confirm("清空全部笔记？").note("这会移除当前列表里的所有示例笔记。").danger("清空").on_confirm(move || {
                        notes.set(Vec::new());
                        toast("已清空");
                    }).show();
                }))
                .confirm("完成", || toast("设置已生效")),
        )
        .build()
}

fn main() {
    let current = signal(Page::Notes);
    let look = signal(Look::floating());
    let show_tip = signal(true);
    let editing = signal(false);
    let selected = signal(1u32);
    let showing = signal(SplitPane::First);
    let notes = signal(vec![
        Note { id: 1, title: "欢迎使用".into(), body: signal(WELCOME_MD.into()) },
        Note { id: 2, title: "定制外观".into(), body: signal(GUIDE_MD.into()) },
    ]);

    App::new(move || {
        commands(move || {
            vec![
                command("新建笔记", move || open_new_note_drawer(notes, selected, showing)).group("笔记").icon(icons::file_text).shortcut("CmdOrCtrl+N").keywords("xinjian new"),
                command("切换到深色", || aureole::set_appearance_mode(AppearanceMode::Dark)).group("外观").icon(icons::moon).keywords("shense dark"),
                command("切换到浅色", || aureole::set_appearance_mode(AppearanceMode::Light)).group("外观").icon(icons::sun).keywords("qianse light"),
            ]
        });

        // 颜色变化自动生效；圆角、大小、分组在建元素时读取，放进 child_keyed 就能整套实时切换
        column().grow(1).child_keyed(
            move || look.get(),
            move |current_look| {
                aureole::theme::set_theme(build_theme(current_look));
                let title = move || match current.get() {
                    Page::Notes => "小笔记 · 笔记",
                    Page::Settings => "小笔记 · 设置",
                    Page::About => "小笔记 · 关于",
                };
                shell(current)
                    .top_bar(
                        top_bar(title)
                            .icon(icons::book_open())
                            .integrated(true)
                            .leading(split_back_button(showing))
                            .leading(icon_button(icons::search(), "搜索命令").on_click(open_commands)),
                    )
                    .item(Page::Notes, "笔记", icons::file_text())
                    .badge(move || notes.with(Vec::len))
                    .item(Page::Settings, "设置", icons::settings())
                    .section("其他")
                    .item(Page::About, "关于", icons::info())
                    .content(move |p| match p {
                        Page::Notes => notes_page(notes, selected, editing, showing),
                        Page::Settings => settings_page(look, show_tip, notes),
                        Page::About => page("关于").note("Aureole 官方库起手模板").child(body("一行样式都不写，用官方组件包与外观包搭出完整桌面应用。")).build(),
                    })
                    .build()
            },
        )
    })
    .title("小笔记")
    .size(920, 620)
    .window(shell_window)
    .run();
}
