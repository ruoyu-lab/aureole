//! 官方库的示例：一个笔记应用的设置、笔记、文件夹、待办、成员和账户，**一行样式都没写**。
//! 按 ⌘K（Windows、Linux 是 Ctrl+K）打开命令面板；在"外观"页最上面现场换一套样子。
//!
//! ```bash
//! cd packages && cargo run --release -p aureole-notes
//! ```

use aureole::prelude::*;
use aureole_kit::prelude::*;
use aureole_theme::{Content, Controls, Corners, Groups, Look, Sidebar};

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Look,
    Notes,
    Folders,
    Todo,
    Members,
    Account,
    About,
}

#[derive(Clone)]
struct Member {
    id: u32,
    name: &'static str,
    email: &'static str,
    role: &'static str,
}

/// 示例里的成员：一共 46 个，一页 8 个
fn members() -> Vec<Member> {
    const NAMES: [&str; 12] = ["梨茶", "青石", "林间", "Ada", "晚风", "Bao", "小满", "Kai", "白露", "Mina", "知秋", "Ren"];
    const ROLES: [&str; 4] = ["管理员", "成员", "成员", "待验证"];
    (0..46u32).map(|i| Member { id: i, name: NAMES[i as usize % 12], email: "someone@qingshi.app", role: ROLES[i as usize % 4] }).collect()
}

/// 改一个成员的资料：抽屉里一个表单
fn edit_member(m: &Member) {
    let m = m.clone();
    drawer("成员资料")
        .note("改了以后本人会收到通知")
        .content(move |d| {
            let (name, email, role, f) = (signal(m.name.to_owned()), signal(m.email.to_owned()), signal(m.role), form());
            let save = move || {
                toast(format!("已保存「{}」", name.get_untracked()));
                d.close();
            };
            panel()
                .child(f.field("名字").required(name).control(text_field(name)))
                .child(f.field("邮箱").note("用来登录").required(email).error(move || (!email.with(|e| e.contains('@'))).then_some("邮箱里要有 @")).control(text_field(email)))
                .child(f.field("角色").control(select(role, [("管理员", "管理员"), ("成员", "成员"), ("待验证", "待验证")])))
                .actions(actions().confirm("保存", move || f.submit(save)).cancel("取消", move || d.close()))
        })
        .show();
}

fn members_page() -> Element {
    let checked = signal(Vec::<u32>::new());
    let query = signal(String::new());
    let page_no = signal(1usize);
    let refreshing = signal(false);
    let all = members();
    let found = move || {
        let q = query.get();
        all.iter().filter(|m| q.is_empty() || m.name.contains(q.as_str())).cloned().collect::<Vec<_>>()
    };
    let total = {
        let found = found.clone();
        move || found().len().div_ceil(8).max(1)
    };
    let shown = {
        let found = found.clone();
        move || found().into_iter().skip((page_no.get() - 1) * 8).take(8).collect::<Vec<_>>()
    };
    let member_menu = |name: &'static str| {
        menu()
            .item("复制邮箱", move || toast(format!("已复制「{name}」的邮箱")))
            .shortcut("CmdOrCtrl+C")
            .item("重置密码", move || toast(format!("已给「{name}」发送重置邮件")))
            .separator()
            .danger("移除", move || confirm(format!("移除「{name}」？")).message("移除后要重新邀请才能加入。").danger("移除").on_confirm(move || toast(format!("已移除「{name}」"))).show())
    };
    page("成员")
        .note(move || format!("{} 人", found().len()))
        .action(button("邀请成员").primary().on_click(|| prompt("邀请成员").placeholder("邮箱").confirm("发送邀请").on_confirm(|v| toast(format!("已邀请 {v}"))).show()))
        .child(
            toolbar()
                .child(search_field(query).placeholder("搜索成员"))
                .spacer()
                .child(icon_button(icons::refresh_cw(), "刷新").on_click(move || {
                    refreshing.set(true);
                    let _ = aureole::after(std::time::Duration::from_millis(1500), move || refreshing.set(false));
                }))
                .separator()
                .child(icon_button(icons::ellipsis(), "更多").menu(menu().item("导出名单", || toast("已导出")).item("批量邀请", || toast("批量邀请"))))
        )
        .child(column().child_keyed(move || refreshing.get(), move |busy| {
            if busy {
                return skeleton_text(6);
            }
            let shown = shown.clone();
            check_list(shown, |m| m.id, checked, move |m| {
                let role = tag(m.role).tone(match m.role {
                    "管理员" => Tone::Accent,
                    "待验证" => Tone::Warning,
                    _ => Tone::Neutral,
                });
                list_row(m.name)
                    .media(avatar(m.name))
                    .note(m.email)
                    .trailing(role)
                    .trailing(icon_button(icons::ellipsis(), "更多").menu(member_menu(m.name)))
                    .context_menu(move || member_menu(m.name))
                    .on_click({
                        let m = m.clone();
                        move || edit_member(&m)
                    })
            })
            .select_all("这一页的成员")
            .empty(|| empty("没有找到成员").note("换个名字试试"))
            .build()
        }))
        .child(pagination(page_no, total))
        .selection(selection_bar(checked).action("导出", move || toast(format!("已导出 {} 人", checked.with_untracked(Vec::len)))).danger("移除…", move || {
            let count = checked.with_untracked(Vec::len);
            confirm(format!("移除 {count} 个成员？")).message("移除后要重新邀请才能加入。").danger("移除").on_confirm(move || {
                checked.set(Vec::new());
                toast(format!("已移除 {count} 人（示例里不会真的移除）"));
            }).show();
        }))
        .build()
}

/// 文件夹：下级展开时才去取（示例里等一会儿当作取）
fn folders_page() -> Element {
    let current = signal(None::<String>);
    let loaded = signal(std::collections::HashMap::<String, Vec<String>>::new());
    let name_of = |path: &str| path.rsplit('/').next().unwrap_or(path).to_owned();
    let load = move |path: String| {
        let _ = aureole::after(std::time::Duration::from_millis(700), move || {
            let inside = ["一月", "二月", "三月"].iter().map(|m| format!("{path}/{m}")).collect();
            loaded.update(|l| {
                l.insert(path, inside);
            });
        });
    };
    page("文件夹")
        .note(move || current.get().map_or("选一个文件夹".to_owned(), |path| format!("选中：{path}")))
        .child(
            tree(|| ["工作", "读书", "旅行", "归档"].map(str::to_owned).to_vec(), |path: &String| path.clone(), move |path| {
                let name = name_of(&path);
                let menu_of = name.clone();
                tree_row(name.clone()).icon(icons::folder()).on_open(move || toast(format!("打开「{name}」"))).context_menu(move || {
                    let name = menu_of.clone();
                    menu().item("重命名…", move || prompt("重命名").value(name.clone()).on_confirm(|v| toast(format!("改成「{v}」"))).show())
                })
            })
            .children(move |path: &String| match loaded.with(|l| l.get(path).cloned()) {
                // 示例里最多三层
                _ if path.matches('/').count() >= 2 => Children::Leaf,
                Some(inside) => Children::Items(inside),
                None => Children::Loading,
            })
            .load(load)
            .selected(current),
        )
        .build()
}

/// 待办：拖着换顺序
fn todo_page(todo: Signal<Vec<(u32, &'static str)>>, tip: Signal<bool>) -> Element {
    page("待办")
        .note("按住一行拖动换顺序，或者选中后按 Alt（Option）+ ↑ ↓")
        .banner(banner("今天有 2 件到期").note("做完的点一下右边的按钮").tone(Tone::Warning).open(tip))
        .child(sortable(todo, |t| t.0, move |(id, title)| {
            list_row(title).trailing(button("完成").on_click(move || {
                todo.update(|t| t.retain(|t| t.0 != id));
                toast(format!("完成「{title}」"));
            }))
        }))
        .build()
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Starred,
    Recent,
}

#[derive(Clone)]
struct Note {
    id: u32,
    title: String,
    preview: String,
    edited: String,
    starred: Signal<bool>,
}

/// 设置页里的值：放在界面外面，换页时不丢
#[derive(Clone, Copy)]
struct Settings {
    look: Signal<Look>,
    /// 窗口顶上单独有一条标题栏
    top_bar: Signal<bool>,
    name: Signal<String>,
    language: Signal<&'static str>,
    mode: Signal<&'static str>,
    size: Signal<f32>,
    per_page: Signal<f64>,
    view: Signal<&'static str>,
    launch: Signal<bool>,
    messages: Signal<bool>,
    updates: Signal<bool>,
    nickname: Signal<String>,
    synced: Signal<f32>,
    notes: Signal<Vec<Note>>,
    todo: Signal<Vec<(u32, &'static str)>>,
    todo_tip: Signal<bool>,
    update: Signal<bool>,
}

impl Settings {
    fn new() -> Self {
        let note = |id, title: &str, preview: &str, edited: &str, starred| Note { id, title: title.into(), preview: preview.into(), edited: edited.into(), starred: signal(starred) };
        Self {
            look: signal(Look::floating()),
            top_bar: signal(false),
            name: signal(String::from("青石笔记")),
            language: signal("zh"),
            mode: signal("system"),
            size: signal(15.0),
            per_page: signal(40.0),
            view: signal("list"),
            launch: signal(true),
            messages: signal(true),
            updates: signal(false),
            nickname: signal(String::from("梨茶")),
            synced: signal(0.62),
            todo: signal(vec![(1, "写周会记录"), (2, "回复合同的邮件"), (3, "订下周的机票"), (4, "给花浇水"), (5, "整理照片")]),
            todo_tip: signal(true),
            update: signal(true),
            notes: signal(vec![
                note(1, "周会记录", "下周发布 1.4.2，先把同步的冲突处理做完", "今天 10:24", true),
                note(2, "读书：设计的细节", "好的默认值比再多的选项都重要", "昨天", false),
                note(3, "旅行清单", "充电器、护照、两本书、雨伞", "11 月 28 日", false),
            ]),
        }
    }
}

/// 一行：几种里挑一种，改的是 `look` 里的一样
fn choose<T, const N: usize>(name: &'static str, look: Signal<Look>, read: fn(&Look) -> T, write: fn(Look, T) -> Look, options: [(T, &'static str); N]) -> Setting
where
    T: Copy + PartialEq + 'static,
{
    let value = signal(look.with_untracked(read));
    setting(name).control(segmented(value, options).on_change(move |v: T| look.update(|l| *l = write(*l, v))))
}

/// 换一套样子：先挑一个现成的，再换其中几样
fn look_group(look: Signal<Look>, top_bar: Signal<bool>) -> Group {
    let preset = |name: &'static str, preset: fn() -> Look| button(name).on_click(move || look.set(preset()));
    group("样子")
        .row(setting("现成的").note("先挑一个，下面的可以接着单独换").control(preset("通透", Look::clear)).control(preset("浮起", Look::floating)).control(preset("淡彩", Look::tinted)))
        .row(setting("标题栏").control(segmented(top_bar, [(false, "一体"), (true, "单独一条")])))
        .row(choose("侧栏", look, |l| l.sidebar, Look::sidebar, [(Sidebar::Light, "透明偏白"), (Sidebar::Translucent, "透明"), (Sidebar::Tinted, "淡彩"), (Sidebar::Dark, "深色")]))
        .row(choose("内容区", look, |l| l.content, Look::content, [(Content::Flush, "贴边"), (Content::Floating, "浮起")]))
        .row(choose("分组", look, |l| l.groups, Look::groups, [(Groups::Outlined, "细线框"), (Groups::Soft, "浅底"), (Groups::Lines, "只有线")]))
        .row(choose("控件", look, |l| l.controls, Look::controls, [(Controls::Outlined, "描边"), (Controls::Filled, "填充")]))
        .row(choose("圆角", look, |l| l.corners, Look::corners, [(Corners::Small, "小"), (Corners::Medium, "中"), (Corners::Large, "大"), (Corners::Pill, "胶囊")]))
        .row(choose("强调色", look, |l| l.accent, Look::accent, [(Look::TEAL, "青碧"), (Look::BLUE, "蓝"), (Look::VIOLET, "紫"), (Look::INK, "墨黑")]))
}

fn appearance_page(s: Settings) -> Element {
    page("外观")
        .note("改了马上看到")
        .banner(banner("有新版本 1.5").note("同步更快，修了 12 个问题").action("更新", || toast("开始下载")).open(s.update))
        .child(look_group(s.look, s.top_bar))
        .child(
            group("常规")
                .row(setting("工作区名称").note("显示在窗口标题和最近列表里").control(text_field(s.name)))
                .row(setting("语言").control(select(s.language, [("zh", "简体中文"), ("zh-tw", "繁體中文"), ("en", "English"), ("ja", "日本語")])))
                .row(setting("主题").control(radio_group(s.mode, [("system", "跟随系统"), ("light", "浅色"), ("dark", "深色")]).direction(Direction::Row).on_change(|mode: &'static str| {
                    aureole::set_appearance_mode(match mode {
                        "light" => AppearanceMode::Light,
                        "dark" => AppearanceMode::Dark,
                        _ => AppearanceMode::System,
                    })
                }))),
        )
        .child(
            group("阅读")
                .row(setting("正文字号").control(slider(s.size).range(12.0, 22.0).step(1.0)).value(move || format!("{} px", s.size.get())))
                .row(setting("每页显示").note("列表一次加载的条数").control(number_field(s.per_page).range(10.0, 200.0).step(10.0)))
                .row(setting("默认视图").control(segmented(s.view, [("list", "列表"), ("grid", "网格"), ("time", "时间线")]))),
        )
        .child(
            group("行为")
                .row(setting("开机时启动").control(switch(s.launch)))
                .row(setting("提醒我").control(checkbox(s.messages).label("新消息")).control(checkbox(s.updates).label("版本更新"))),
        )
        .child(collapsible("高级").note("一般不用改").content(move || {
            group("实验功能")
                .row(setting("硬件加速").note("关掉后改用软件绘制，慢一些").control(switch(signal(true))))
                .row(setting("诊断信息").control(tag("已开启").tone(Tone::Success)))
        }))
        .actions(
            actions()
                .extra(button("清除缓存…").danger().on_click(|| {
                    confirm("清除缓存？").message("会删除 312 MB 的缓存图片，下次打开时重新下载。").danger("清除").on_confirm(|| toast("已清除 312 MB")).show()
                }))
                .confirm("保存", || toast("设置已保存"))
                .cancel("取消", || toast("已还原")),
        )
        .build()
}

fn notes(notes: Signal<Vec<Note>>) -> Element {
    let filter = signal(Filter::All);
    let visible = move || notes.get().into_iter().filter(|n| match filter.get() {
        Filter::All => true,
        Filter::Starred => n.starred.get(),
        Filter::Recent => n.id == 1,
    }).collect::<Vec<_>>();
    page("笔记")
        .note(move || format!("{} 篇", notes.with(Vec::len)))
        .action(button("新建笔记").primary().on_click(move || new_note(notes)))
        .child(tabs(filter).tab(Filter::All, "全部").tab(Filter::Starred, "收藏").tab(Filter::Recent, "最近"))
        .child(
            list(visible, |n| n.id, |n| {
                let title = n.title.clone();
                let starred = n.starred;
                list_row(n.title)
                    .leading(icons::file_text())
                    .note(n.preview)
                    .trailing(caption(n.edited))
                    .trailing(icon_toggle(icons::star(), "收藏", starred).on_click(move || toast(if starred.get_untracked() { "已收藏" } else { "已取消收藏" })))
                    .on_click(move || toast(format!("打开「{title}」")))
            })
            .empty(move || {
                empty("还没有收藏的笔记").icon(icons::inbox()).note("在笔记右边点星标，它就会出现在这里").action(button("看全部笔记").on_click(move || filter.set(Filter::All)))
            }),
        )
        .build()
}

fn new_note(notes: Signal<Vec<Note>>) {
    prompt("新建笔记").placeholder("标题").confirm("创建").on_confirm(move |title| {
        if title.trim().is_empty() {
            return;
        }
        let id = notes.with_untracked(|n| n.iter().map(|n| n.id).max().unwrap_or(0) + 1);
        notes.update(|n| n.insert(0, Note { id, title: title.trim().into(), preview: "空白笔记".into(), edited: "刚刚".into(), starred: signal(false) }));
        toast("已创建");
    }).show();
}

fn account(s: Settings) -> Element {
    page("账户与同步")
        .child(
            group("账户")
                .row(setting("昵称").control(muted(s.nickname)).control(button("修改…").on_click(move || {
                    prompt("修改昵称").value(s.nickname.get_untracked()).confirm("保存").on_confirm(move |v| {
                        if !v.trim().is_empty() {
                            s.nickname.set(v.trim().into());
                            toast("昵称已修改");
                        }
                    }).show()
                })))
                .row(setting("退出登录").note("这台设备上的笔记会保留").control(button("退出…").danger().on_click(|| {
                    confirm("退出登录？").message("下次打开要重新登录。这台设备上的笔记会保留。").danger("退出").on_confirm(|| toast("已退出登录（示例里不会真的退出）")).show()
                }))),
        )
        .child(
            group("同步").row(
                setting("同步")
                    .note(move || if s.synced.get() >= 1.0 { "已同步，刚刚".to_owned() } else { format!("还剩 {} 个文件", ((1.0 - s.synced.get()) * 37.0).ceil()) })
                    .control(progress_bar(s.synced))
                    .control(button("立即同步").on_click(move || s.synced.update(|v| *v = (*v + 0.1).min(1.0)))),
            ),
        )
        .build()
}

fn about() -> Element {
    page("关于")
        .note("版本 1.4.2（2026-12-02）")
        .child(body("一个安静的笔记应用。所有内容存在这台电脑上，只有你打开同步时才上传。"))
        .child(heading("文字角色"))
        .child(body("标题、小标题、正文、次要文字、说明：五种角色，字号、粗细、颜色都由外观决定，代码里只选角色。"))
        .child(caption("© 2026 青石"))
        .build()
}

fn main() {
    let current = signal(Page::Look);
    let settings = Settings::new();
    App::new(move || {
        commands(move || {
            vec![
                command("新建笔记", move || new_note(settings.notes)).group("笔记").icon(icons::file_text).shortcut("CmdOrCtrl+N").keywords("xinjian xjbj new"),
                command("邀请成员", || prompt("邀请成员").placeholder("邮箱").confirm("发送邀请").on_confirm(|v| toast(format!("已邀请 {v}"))).show()).group("成员").icon(icons::users).keywords("yaoqing invite"),
                command("切换到深色", || aureole::set_appearance_mode(AppearanceMode::Dark)).group("外观").icon(icons::moon).keywords("shense dark"),
                command("切换到浅色", || aureole::set_appearance_mode(AppearanceMode::Light)).group("外观").icon(icons::sun).keywords("qianse light"),
            ]
        });
        let app = move |(look, bar): (Look, bool)| {
            aureole::theme::set_theme(look);
            let shell = shell(current);
            let shell = if bar {
                shell.top_bar(top_bar(settings.name).leading(icon_button(icons::search(), "搜索命令").on_click(open_commands)).trailing(icon_toggle(icons::bell(), "提醒", settings.messages)))
            } else {
                shell
            };
            shell
                .item(Page::Look, "外观", icons::palette())
                .item(Page::Notes, "笔记", icons::file_text())
                .badge(move || settings.notes.with(Vec::len))
                .item(Page::Folders, "文件夹", icons::folder())
                .item(Page::Todo, "待办", icons::list_todo())
                .badge(move || settings.todo.with(Vec::len))
                .item(Page::Members, "成员", icons::users())
                .section("账户")
                .item(Page::Account, "账户与同步", icons::user())
                .item(Page::About, "关于", icons::info())
                .footer(avatar("梨茶").diameter(28.0))
                .footer(text(move || format!("{} · 已登录", settings.nickname.get())))
                .content(move |page| match page {
                    Page::Look => appearance_page(settings),
                    Page::Notes => notes(settings.notes),
                    Page::Folders => folders_page(),
                    Page::Todo => todo_page(settings.todo, settings.todo_tip),
                    Page::Members => members_page(),
                    Page::Account => account(settings),
                    Page::About => about(),
                })
                .build()
        };
        // 圆角、分组在控件建的时候取：换了样子就重建
        column().grow(1).child_keyed(move || (settings.look.get(), settings.top_bar.get()), app)
    })
    .title("青石笔记")
    .size(980, 700)
    .window(shell_window)
    .run();
}
