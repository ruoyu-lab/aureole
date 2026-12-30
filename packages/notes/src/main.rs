//! 官方库的示例：一个笔记应用的设置、笔记、文件夹、待办、成员和账户，**一行样式都没写**。
//! 按 ⌘K（Windows、Linux 是 Ctrl+K）打开命令面板；在"外观"页最上面现场换一套样子。
//!
//! ```bash
//! cd packages && cargo run --release -p aureole-notes
//! # 可选：只读写显式指定的一篇 Markdown，无此参数时使用内存示例
//! cargo run -p aureole-notes -- --note ./随记.md
//! ```

mod document;

use document::{CloseAction, Document, Snapshot};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use aureole::prelude::*;
use aureole::{Scope, Timer, on_cleanup};
use aureole_kit::prelude::*;
use aureole_theme::{Content, Controls, Corners, Groups, Look, Sidebar, Size};

#[derive(Clone, Copy, PartialEq)]
enum TopBarMode {
    Integrated,
    Separate,
}

#[derive(Clone, Copy, PartialEq)]
enum StatusBarMode {
    Translucent,
    Solid,
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Look,
    Assistant,
    Notes,
    Folders,
    Todo,
    Members,
    Account,
    About,
}

impl Page {
    fn label(self) -> &'static str {
        match self {
            Page::Look => "外观",
            Page::Assistant => "助手",
            Page::Notes => "笔记",
            Page::Folders => "文件夹",
            Page::Todo => "待办",
            Page::Members => "成员",
            Page::Account => "账户与同步",
            Page::About => "关于",
        }
    }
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
            sheet()
                .child(f.field("名字", name).required().control(text_field))
                .child(f.field("邮箱", email).note("用来登录").required().validate(|v| (!v.contains('@')).then_some("邮箱里要有 @")).control(text_field))
                .child(f.field("角色", role).control(|v| select(v, [("管理员", "管理员"), ("成员", "成员"), ("待验证", "待验证")])))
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
            .danger("移除", move || confirm(format!("移除「{name}」？")).note("移除后要重新邀请才能加入。").danger("移除").on_confirm(move || toast(format!("已移除「{name}」"))).show())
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
            confirm(format!("移除 {count} 个成员？")).note("移除后要重新邀请才能加入。").danger("移除").on_confirm(move || {
                checked.set(Vec::new());
                toast(format!("已移除 {count} 人（示例里不会真的移除）"));
            }).show();
        }))
        .build()
}

/// 文件夹：下级展开时才去取（示例里等一会儿当作取）；右键菜单示范图标、分组标题、勾选态、禁用态与二级子菜单
fn folders_page() -> Element {
    let current = signal(Some("工作/一月".to_owned()));
    let loaded = signal(std::collections::HashMap::<String, Vec<String>>::from([
        ("工作".to_owned(), vec!["工作/一月".to_owned(), "工作/二月".to_owned(), "工作/三月".to_owned()]),
    ]));
    let sort_by = signal("name");
    let pinned = signal(std::collections::HashSet::<String>::from(["工作".to_owned()]));
    let name_of = |path: &str| path.rsplit('/').next().unwrap_or(path).to_owned();
    let load = move |path: String| {
        let _ = aureole::after(std::time::Duration::from_millis(700), move || {
            let inside = ["一月", "二月", "三月"].iter().map(|m| format!("{path}/{m}")).collect();
            loaded.update(|l| {
                l.insert(path, inside);
            });
        });
    };
    let left = page("文件夹")
        .note("右键任意目录体验多级菜单与图标；拖分界线改宽度")
        .child(
            tree(|| ["工作", "读书", "旅行", "归档"].map(str::to_owned).to_vec(), |path: &String| path.clone(), move |path| {
                let name = name_of(&path);
                let full = path.clone();
                let open_name = name.clone();
                tree_row(name.clone())
                    .icon(icons::folder())
                    .on_open(move || toast(format!("打开「{open_name}」")))
                    .context_menu(move || {
                        let name = name.clone();
                        let full = full.clone();
                        let cur_sort = sort_by.get_untracked();
                        let is_pinned = pinned.with_untracked(|p| p.contains(&full));

                        let new_sub = menu()
                            .item("子文件夹…", {
                                let parent = full.clone();
                                move || {
                                    let parent = parent.clone();
                                    prompt("新建子文件夹")
                                        .placeholder("文件夹名称")
                                        .confirm("创建")
                                        .on_confirm(move |v| {
                                            let trimmed = v.trim();
                                            if !trimmed.is_empty() {
                                                let child = format!("{parent}/{trimmed}");
                                                loaded.update(|l| l.entry(parent.clone()).or_default().push(child.clone()));
                                                current.set(Some(child));
                                                toast(format!("已创建「{trimmed}」"));
                                            }
                                        })
                                        .show();
                                }
                            })
                            .icon(icons::folder_plus)
                            .shortcut("CmdOrCtrl+Shift+N")
                            .item("Markdown 笔记…", {
                                let name = name.clone();
                                move || toast(format!("在「{name}」下新建笔记"))
                            })
                            .icon(icons::file_plus)
                            .shortcut("CmdOrCtrl+N");

                        let sort_sub = menu()
                            .item("按名称", move || {
                                sort_by.set("name");
                                toast("已切换为按名称排序");
                            })
                            .checked(cur_sort == "name")
                            .item("按修改时间", move || {
                                sort_by.set("time");
                                toast("已切换为按修改时间排序");
                            })
                            .checked(cur_sort == "time")
                            .item("按条目数量", move || {
                                sort_by.set("count");
                                toast("已切换为按条目数量排序");
                            })
                            .checked(cur_sort == "count");

                        let export_sub = menu()
                            .item("导出 Markdown 归档", {
                                let name = name.clone();
                                move || toast(format!("正在导出「{name}」为归档…"))
                            })
                            .icon(icons::download)
                            .item("复制共享链接", {
                                let full = full.clone();
                                move || {
                                    let _ = aureole::clipboard::write_text(format!("https://qingshi.app/folder/{full}"));
                                    toast("已复制共享链接");
                                }
                            })
                            .icon(icons::copy)
                            .separator()
                            .item("发布到团队空间（需升级）", || {})
                            .icon(icons::archive)
                            .disabled(true);

                        let toggle_path = full.clone();
                        let copy_path = full.clone();
                        let rename_name = name.clone();
                        let del_name = name.clone();
                        let open_path = full;

                        menu()
                            .header(format!("目录 · {name}"))
                            .item("打开目录", move || {
                                current.set(Some(open_path.clone()));
                                toast(format!("已打开「{name}」"));
                            })
                            .icon(icons::folder_open)
                            .submenu("新建", new_sub)
                            .icon(icons::folder_plus)
                            .submenu("排序方式", sort_sub)
                            .icon(icons::arrow_up_down)
                            .submenu("导出与分享", export_sub)
                            .icon(icons::share)
                            .separator()
                            .item("置顶此目录", move || {
                                let now_pinned = !is_pinned;
                                pinned.update(|p| {
                                    if now_pinned {
                                        p.insert(toggle_path.clone());
                                    } else {
                                        p.remove(&toggle_path);
                                    }
                                });
                                toast(if now_pinned { "已置顶目录" } else { "已取消置顶" });
                            })
                            .icon(icons::pin)
                            .checked(is_pinned)
                            .item("重命名…", move || prompt("重命名").value(rename_name.clone()).on_confirm(|v| toast(format!("改成「{v}」"))).show())
                            .icon(icons::pencil)
                            .shortcut("F2")
                            .item("复制路径", move || {
                                let _ = aureole::clipboard::write_text(copy_path.clone());
                                toast(format!("已复制路径：{copy_path}"));
                            })
                            .icon(icons::copy)
                            .shortcut("CmdOrCtrl+C")
                            .separator()
                            .danger("删除文件夹…", move || {
                                let name = del_name.clone();
                                confirm(format!("删除「{del_name}」？"))
                                    .note("目录里的子笔记也会一并移入废纸篓。")
                                    .danger("删除")
                                    .on_confirm(move || toast(format!("已删除「{name}」（示例）")))
                                    .show();
                            })
                            .icon(icons::trash)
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
        .build();

    let preview = page("预览")
        .note("点击面包屑中任意上级目录可快速回跳")
        .child(column().child_keyed(
            move || current.get(),
            move |selected_path| {
                let mut segs = vec!["全部文件夹".to_owned()];
                if let Some(p) = &selected_path {
                    segs.extend(p.split('/').map(str::to_owned));
                }
                let segs_for_cb = segs.clone();
                breadcrumb().items(segs, move |idx| {
                    if idx == 0 {
                        current.set(None);
                    } else {
                        current.set(Some(segs_for_cb[1..=idx].join("/")));
                    }
                })
            },
        ))
        .child(
            group("概要")
                .row(setting("当前目录").control(muted(move || current.get().unwrap_or_else(|| "全部文件夹".to_owned()))))
                .row(setting("排序方式").control(tag(move || match sort_by.get() {
                    "time" => "按修改时间",
                    "count" => "按条目数量",
                    _ => "按名称",
                }).tone(Tone::Accent))),
        )
        .build();

    let meta_json = move || {
        let path = current.get().unwrap_or_else(|| "/".to_owned());
        let is_pin = pinned.with(|p| p.contains(&path));
        let sort = sort_by.get();
        format!("{{\n  \"path\": \"{path}\",\n  \"sort\": \"{sort}\",\n  \"pinned\": {is_pin},\n  \"encoding\": \"UTF-8\"\n}}")
    };
    let detail = page("属性")
        .note("独立代码块 code_block（无需包在 markdown 里）")
        .child(code_block("json", meta_json).on_copy(|_| toast("已复制目录属性 JSON")))
        .build();

    split(left, split(preview, detail).direction(Direction::Column).primary(SplitPrimary::Second).initial(200.0).min(130.0).min_second(180.0))
        .initial(300.0)
        .min(200.0)
        .min_second(260.0)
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

#[derive(Clone, Copy, PartialEq)]
enum NoteMode {
    Read,
    Edit,
}

struct Note {
    id: u32,
    title: String,
    preview: String,
    edited: String,
    starred: Signal<bool>,
    body: Signal<String>,
    document: Option<Document>,
}

const NOTE_MEETING: &str = "\
# 1.4.2 发布前周会

下周发布 **1.4.2**，重点先把同步的冲突处理和 *Markdown 视图* 一起收口，废弃的 ~~全量覆盖策略~~ 已经下线。参考 [发布清单](https://aureole.dev/docs)。

## 本周待办

- [x] 冲突合并逻辑与单元测试落地
- [x] 可拖动分栏组件接入文件夹与笔记页
- [ ] 完成 Markdown 视图在深浅色与三档字号下的验收

## 模块分工

| 模块 | 负责人 | 进度 |
| :--- | :---: | ---: |
| 同步冲突合并 | 梨茶 | 100% |
| 可拖动分栏 `split` | 青石 | 100% |
| Markdown 视图 | 林间 | 90% |

> 好的默认值比再多的选项都重要。开箱即用的排版节奏，比让每个页面自己调像素省心得多。

## 同步配置示例

```toml
# 本地与云端合并策略
[sync]
strategy = \"three-way-merge\"
interval_secs = 30
conflict_backup = true
```

```rust
/// 合并两端修订，保留更新的时间戳
pub fn merge_note(local: &str, remote: &str, rev: u64) -> String {
    if local == remote {
        return local.to_owned();
    }
    format!(\"{local}\\n<!-- rev {rev} -->\\n{remote}\")
}
```

---

会议纪要已归档，详细变更见下方附件或切换右上角「编辑」实时修改预览。";

const NOTE_DESIGN: &str = "\
# 设计的细节

阅读一本关于日常界面与排版节奏的书，随手记下几条最打动人的原则：

> 克制不是把东西删光，而是把视觉重量留给用户此刻真正要看的内容。
> > 当组件本身有清晰的层次，页面就不需要到处贴边框和底色。

## 三个检查清单

1. **视觉层级**：标题、正文、次要说明与代码块的字号和对比度拉得开。
2. **交互反馈**：
   - 悬停态要轻，按下态要实；
   - 复制、保存这类动作给即时、不打断的反馈。
3. **跨主题一致**：切换浅色、深色与强调色时，阅读区域依旧柔和耐看。

试试拖动选中跨越两段文字并按 `Cmd+C` 复制，或点击 [青石设计笔记](https://aureole.dev/design)。";

const NOTE_TRIP: &str = "\
# 秋季短途出行

三天两晚轻装出发，按顺序打包：

- [x] 充电器与数据线
- [x] 证件与两本书
- [ ] 折叠雨伞与薄外套

## 行程安排

| 日期 | 安排 | 备注 |
| :--- | :---: | ---: |
| 周五晚 | 抵达、入住 | 步行 8 分钟 |
| 周六 | 山径徒步 + 书店 | 带水壶 |
| 周日 | 咖啡馆整理照片 | 下午返程 |

```sh
# 出发前导出离线地图包
qingshi-cli export --bundle autumn-trip --offline
```";

/// 设置页里的值：放在界面外面，换页时不丢
#[derive(Clone)]
struct ChatMsg {
    id: u64,
    from_user: bool,
    author: &'static str,
    time: String,
    text: String,
}

fn initial_chat() -> Vec<ChatMsg> {
    let pairs: [(&str, &str); 8] = [
        ("帮我梳理一下这周周会记录里还没收尾的事项。", "已对照《周会记录》整理出 3 项：同步冲突处理、1.4.2 回归验证与变更说明确认。"),
        ("哪些笔记提到了默认值和留白原则？", "《读书：设计的细节》中提到：好的默认值比堆满配置项更重要，边界留白应保持等距同心。"),
        ("下周出行前有哪些物品还没打包？", "《旅行清单》里列出了充电器、护照、两本书和雨伞，可以顺手转成待办逐项勾选。"),
        ("可以把搜索范围缩小到工作和研发分类吗？", "没问题，在左侧「引用笔记本」多选下拉里勾选分类即可实时缩小检索范围。"),
        ("提问标签支持快捷输入吗？", "支持。在左侧「提问标签」里输入文字后按回车或逗号就会自动切成标签，空输入按退格会删掉最后一个。"),
        ("消息很多时向上翻看旧记录，新消息进来会强行把我拉回底部吗？", "不会。向上滚动离开底部后会自动暂停贴底跟随，只累计未读条数并浮现「N 条新消息」回底按钮。"),
        ("发送后如果回答太长，中途能停下来吗？", "可以。生成过程中发送按钮会在原地切为红色停止键，布局零抖动，点一下立即中断流式输出。"),
        ("现在试试在下方输入任意问题，或者先往上滚几行再点右上角「模拟新消息」。", "另外还可以点左侧的「外观」随时切换浅色/深色、大小密度和锐角/胶囊圆角，看看所有新组件如何自适应。"),
    ];
    let mut out = Vec::with_capacity(pairs.len() * 2);
    let mut id = 1u64;
    for (i, (q, a)) in pairs.into_iter().enumerate() {
        let minute = 10 + i * 2;
        out.push(ChatMsg { id, from_user: true, author: "你", time: format!("10:{minute:02}"), text: q.to_owned() });
        id += 1;
        out.push(ChatMsg { id, from_user: false, author: "青石助手", time: format!("10:{:02}", minute + 1), text: a.to_owned() });
        id += 1;
    }
    out
}

#[derive(Clone, Copy)]
struct Settings {
    look: Signal<Look>,
    /// 窗口顶上标题栏的摆法
    top_bar: Signal<TopBarMode>,
    /// 窗口底部状态栏的材质
    status_bar: Signal<StatusBarMode>,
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
    note_scope: Scope,
    notes: Signal<Vec<Rc<Note>>>,
    recent_notes: Signal<Vec<u32>>,
    selected_note: Signal<u32>,
    note_mode: Signal<NoteMode>,
    note_filter: Signal<Filter>,
    show_preview: Signal<bool>,
    todo: Signal<Vec<(u32, &'static str)>>,
    todo_tip: Signal<bool>,
    update: Signal<bool>,
    branch: Signal<&'static str>,
    shortcut_search: Signal<String>,
    shortcut_new: Signal<String>,
    assistant_model: Signal<Option<&'static str>>,
    assistant_scopes: Signal<Vec<&'static str>>,
    assistant_tags: Signal<Vec<String>>,
    assistant_draft: Signal<String>,
    assistant_messages: Signal<Vec<ChatMsg>>,
}

impl Settings {
    fn select_note(self, id: u32) {
        if self.recent_notes.with_untracked(|ids| ids.first() != Some(&id)) {
            self.recent_notes.update(|ids| {
                ids.retain(|&v| v != id);
                ids.insert(0, id);
                ids.truncate(8);
            });
        }
        self.selected_note.set_if_changed(id);
    }

    fn visible_notes(self) -> Vec<Rc<Note>> {
        self.notes.with(|all| match self.note_filter.get() {
            Filter::All => all.clone(),
            Filter::Starred => all.iter().filter(|note| note.starred.get()).cloned().collect(),
            Filter::Recent => self.recent_notes.with(|ids| {
                ids.iter().filter_map(|id| all.iter().find(|note| note.id == *id).cloned()).collect()
            }),
        })
    }

    fn new() -> Self {
        let note = |id, title: &str, preview: &str, edited: &str, starred, body: &str| Rc::new(Note {
            id,
            title: title.into(),
            preview: preview.into(),
            edited: edited.into(),
            starred: signal(starred),
            body: signal(body.into()),
            document: None,
        });
        Self {
            look: signal(Look::floating()),
            top_bar: signal(TopBarMode::Integrated),
            status_bar: signal(StatusBarMode::Translucent),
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
            branch: signal("master"),
            shortcut_search: signal("CmdOrCtrl+K".to_owned()),
            shortcut_new: signal("CmdOrCtrl+N".to_owned()),
            note_scope: Scope::new(),
            notes: signal(vec![
                note(1, "周会记录", "下周发布 1.4.2，先把同步的冲突处理做完", "今天 10:24", true, NOTE_MEETING),
                note(2, "读书：设计的细节", "好的默认值比再多的选项都重要", "昨天", false, NOTE_DESIGN),
                note(3, "旅行清单", "充电器、护照、两本书、雨伞", "11 月 28 日", false, NOTE_TRIP),
            ]),
            selected_note: signal(1),
            recent_notes: signal(vec![1]),
            note_mode: signal(NoteMode::Read),
            note_filter: signal(Filter::All),
            show_preview: signal(true),
            assistant_model: signal(Some("qingshi-pro")),
            assistant_scopes: signal(vec!["work", "design"]),
            assistant_tags: signal(vec!["周会".to_owned(), "原生".to_owned(), "1.4.2".to_owned()]),
            assistant_draft: signal(String::new()),
            assistant_messages: signal(initial_chat()),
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
fn look_group(look: Signal<Look>, top_bar: Signal<TopBarMode>, status_bar: Signal<StatusBarMode>) -> Group {
    let preset = |name: &'static str, preset: fn() -> Look| button(name).name(format!("settings:{name}")).on_click(move || look.set(preset()));
    group("样子")
        .row(setting("现成的").note("先挑一个，下面的可以接着单独换").control(preset("通透", Look::clear)).control(preset("浮起", Look::floating)).control(preset("淡彩", Look::tinted)))
        .row(setting("标题栏").control(segmented(top_bar, [(TopBarMode::Integrated, "一体"), (TopBarMode::Separate, "单独一条")])))
        .row(setting("状态栏").note("系统材质时和侧栏、顶栏连成一整块").control(segmented(status_bar, [(StatusBarMode::Translucent, "系统材质"), (StatusBarMode::Solid, "实底")])))
        .row(choose("侧栏", look, |l| l.sidebar, Look::sidebar, [(Sidebar::Light, "透明偏白"), (Sidebar::Translucent, "透明"), (Sidebar::Tinted, "淡彩"), (Sidebar::Dark, "深色")]))
        .row(choose("内容区", look, |l| l.content, Look::content, [(Content::Flush, "贴边"), (Content::Floating, "浮起")]))
        .row(choose("分组", look, |l| l.groups, Look::groups, [(Groups::Outlined, "细线框"), (Groups::Soft, "浅底"), (Groups::Lines, "只有线")]))
        .row(choose("控件", look, |l| l.controls, Look::controls, [(Controls::Outlined, "描边"), (Controls::Filled, "填充")]))
        .row(choose("圆角", look, |l| l.corners, Look::corners, [(Corners::None, "关闭"), (Corners::Small, "小"), (Corners::Medium, "中"), (Corners::Large, "大"), (Corners::Pill, "胶囊")]))
        .row(choose("大小", look, |l| l.size, Look::size, [(Size::Small, "小"), (Size::Medium, "适中"), (Size::Large, "大")]))
        .row(choose("强调色", look, |l| l.accent, Look::accent, [(Look::TEAL, "青碧"), (Look::BLUE, "蓝"), (Look::VIOLET, "紫"), (Look::INK, "墨黑")]))
}

fn appearance_page(s: Settings) -> Element {
    page("外观")
        .note("改了马上看到")
        .banner(banner("有新版本 1.5").note("同步更快，修了 12 个问题").action("更新", || toast("开始下载")).open(s.update))
        .child(look_group(s.look, s.top_bar, s.status_bar))
        .child(
            group("常规")
                .row(setting("工作区名称").note("显示在窗口标题和最近列表里").control(text_field(s.name).name("settings:workspace")))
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
        .child(
            group("快捷键")
                .row(setting("打开命令面板").note("点右侧录入框后直接按组合键；Backspace 清空，Esc 取消").control(shortcut_field(s.shortcut_search)))
                .row(setting("新建笔记").note("按键胶囊自动按系统平台切换").control(shortcut_field(s.shortcut_new))),
        )
        .child(collapsible("高级").note("一般不用改").content(move || {
            group("实验功能")
                .row(setting("硬件加速").note("关掉后改用软件绘制，慢一些").control(switch(signal(true))))
                .row(setting("诊断信息").control(tag("已开启").tone(Tone::Success)))
        }))
        .actions(
            actions()
                .extra(button("清除缓存…").danger().on_click(|| {
                    confirm("清除缓存？").note("会删除 312 MB 的缓存图片，下次打开时重新下载。").danger("清除").on_confirm(|| toast("已清除 312 MB")).show()
                }))
                .confirm("保存", || toast("设置已保存"))
                .cancel("取消", || toast("已还原")),
        )
        .build()
}

/// 自定义导出模态框：示范 `dialog` + `sheet` + `actions`
fn open_export_dialog(title: String) {
    dialog(format!("导出「{title}」"))
        .note("居中模态弹窗可放入任意选项与表单")
        .width(440.0)
        .content(move |d| {
            let fmt = signal("md");
            let with_toc = signal(true);
            let with_hl = signal(true);
            let name = title.clone();
            sheet()
                .child(
                    group("导出选项")
                        .row(setting("格式").control(segmented(fmt, [("md", "Markdown"), ("pdf", "PDF"), ("png", "长图")])))
                        .row(setting("包含目录").control(switch(with_toc)))
                        .row(setting("保留代码高亮").control(switch(with_hl))),
                )
                .actions(
                    actions()
                        .confirm("开始导出", move || {
                            let kind = match fmt.get_untracked() {
                                "pdf" => "PDF",
                                "png" => "长图",
                                _ => "Markdown",
                            };
                            d.close();
                            toast(format!("已导出「{name}」({kind})"));
                        })
                        .cancel("取消", move || d.close()),
                )
        })
        .show();
}

fn notes(settings: Settings) -> Element {
    let (notes, selected) = (settings.notes, settings.selected_note);
    let (filter, mode, show_preview) = (settings.note_filter, settings.note_mode, settings.show_preview);
    let visible = move || settings.visible_notes();
    let filter_btn = icon_button(icons::sliders_horizontal(), "视图选项").popover_with(
        popover(move |p| {
            column()
                .gap(10)
                .child(heading("列表显示选项"))
                .child(checkbox(show_preview).label("显示摘要预览"))
                .child(row().justify(Justify::End).child(button("完成").primary().on_click(move || p.close())))
        })
        .width(220.0),
    );
    let left = page("笔记")
        .note(move || format!("{} 篇", notes.with(Vec::len)))
        .action(filter_btn)
        .action(button("新建笔记").primary().name("notes:new").on_click(move || new_note(settings)))
        .child(tabs(filter).tab(Filter::All, "全部").tab(Filter::Starred, "收藏").tab(Filter::Recent, "最近"))
        .child(
            list(visible, |n| n.id, move |n| {
                let id = n.id;
                let starred = n.starred;
                let preview = n.preview.clone();
                list_row(n.title.clone())
                    .leading(icons::file_text())
                    .note(move || if show_preview.get() { preview.clone() } else { String::new() })
                    .trailing(caption(n.edited.clone()))
                    .trailing(icon_toggle(icons::star(), "收藏", starred).on_click(move || toast(if starred.get_untracked() { "已收藏" } else { "已取消收藏" })))
                    .on_click(move || settings.select_note(id))
            })
            .empty(move || {
                empty("还没有收藏的笔记").icon(icons::inbox()).note("在笔记右边点星标，它就会出现在这里").action(button("看全部笔记").on_click(move || filter.set(Filter::All)))
            }),
        )
        .build();

    let right = column().grow(1).min_width(0).min_height(0).child_keyed(
        move || (selected.get(), mode.get()),
        move |(id, current_mode)| {
            let Some(note) = notes.with(|all| all.iter().find(|n| n.id == id).cloned().or_else(|| all.first().cloned())) else {
                return page("笔记").child(empty("还没有笔记").icon(icons::file_text())).build();
            };
            let body = note.body;
            let heading = page(note.title.clone());
            let heading = if let Some(file) = note.document {
                aureole::shortcut("CmdOrCtrl+S", move || file.save(settings.note_scope)).preemptive(true);
                heading.note(move || file.status()).action(
                    button("保存").name("notes:save").on_click(move || file.save(settings.note_scope)),
                )
            } else {
                let label = match current_mode {
                    NoteMode::Read => format!("更新于 {}", note.edited),
                    NoteMode::Edit => "编辑 Markdown 源码，下方实时预览".into(),
                };
                heading.note(label).action(button("导出…").on_click(move || open_export_dialog(note.title.clone())))
            };
            let switch = segmented(mode, [(NoteMode::Read, "阅读"), (NoteMode::Edit, "编辑")]).build().name("notes:mode");
            let preview = move || {
                markdown(body)
                    .on_link_click(|url| toast(format!("打开链接：{url}")))
                    .on_copy(|_| toast("已复制代码到剪贴板"))
            };
            match current_mode {
                NoteMode::Read => heading.action(switch).child(preview()).build(),
                NoteMode::Edit => {
                    // 由分栏视口约束正文，长文在编辑器内滚动，不能把输入区撑出分栏。
                    let pane = signal(aureole::Rect::default());
                    let editor = heading
                        .action(switch)
                        .body_style(&Style::new().height(move || pane.get().height))
                        .child(
                            text_area(body)
                                .name("notes:source")
                                .accessibility_name("Markdown 源码")
                                .full_width(true)
                                .height(0)
                                .grow(1)
                                .min_height(move || aureole::theme::metrics().control_height * 2.),
                        )
                        .build()
                        .name("notes:editor")
                        .report_bounds(pane);
                    let live = page("实时预览").child(preview()).build();
                    split(editor, live).direction(Direction::Column).initial(240.0).min(150.0).min_second(180.0).build()
                }
            }
        },
    );

    split(left, right).initial(300.0).min(220.0).min_second(320.0).build()
}

fn new_note(settings: Settings) {
    let notes = settings.notes;
    prompt("新建笔记").placeholder("标题").confirm("创建").on_confirm(move |title| {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return;
        }
        let id = notes.with_untracked(|n| n.iter().map(|n| n.id).max().unwrap_or(0) + 1);
        let template = format!("# {trimmed}\n\n从这里开始记录，支持 **加粗**、`行内代码`、列表与代码块。\n\n- [ ] 第一条待办\n");
        // 确认回调在对话框作用域外运行。正文和收藏应跟随笔记本，切页后保留，关闭后释放。
        let (starred, body) = settings.note_scope.run(|| (signal(false), signal(template)));
        notes.update(|n| {
            n.insert(0, Rc::new(Note { id, title: trimmed.into(), preview: "刚创建的 Markdown 笔记".into(), edited: "刚刚".into(), starred, body, document: None }));
        });
        settings.note_filter.set(Filter::All);
        settings.select_note(id);
        toast("已创建");
    }).show();
}

/// 同步配置向导：用抽屉 + 步骤条 + 表单示范三步配置流程
fn open_sync_wizard(synced: Signal<f32>) {
    drawer("配置同步向导")
        .content(move |d| {
            let cur = signal(0usize);
            let mode = signal("cloud");
            let endpoint = signal("https://sync.qingshi.app/vault".to_owned());
            let encrypt = signal(true);
            let addr_err = signal(false);

            let content = column().child_keyed(move || cur.get(), move |idx| match idx {
                0 => group("同步方式")
                    .row(setting("服务类型").note("可随时在设置中切换").control(radio_group(mode, [("cloud", "青石云"), ("webdav", "WebDAV"), ("lan", "局域网")])))
                    .row(setting("端到端加密").note("本地加密后再上传").control(switch(encrypt)))
                    .build(),
                1 => field("仓库地址", endpoint)
                    .note("留空点「下一步」可看到步骤条出错态")
                    .validate(move |_| addr_err.get().then_some("请填写同步地址"))
                    .control(|v| text_field(v).placeholder("https://...").on_change(move |_| addr_err.set(false)))
                    .build(),
                _ => group("确认配置")
                    .row(setting("方式").control(muted(move || match mode.get() {
                        "webdav" => "WebDAV",
                        "lan" => "局域网",
                        _ => "青石云",
                    })))
                    .row(setting("地址").control(muted(endpoint)))
                    .row(setting("端到端加密").control(tag(move || if encrypt.get() { "已开启" } else { "关闭" }).tone(Tone::Success)))
                    .build(),
            });

            sheet()
                .child(
                    stepper(cur)
                        .step("选择方式")
                        .step(step("连接地址").error(addr_err))
                        .step("确认启用"),
                )
                .child(content)
                .actions(
                    actions()
                        .extra(
                            button("上一步")
                                .disabled(move || cur.get() == 0)
                                .on_click(move || cur.update(|n| *n = n.saturating_sub(1))),
                        )
                        .confirm(move || if cur.get() < 2 { "下一步" } else { "启用同步" }, move || {
                            let step_now = cur.get_untracked();
                            if step_now == 1 && endpoint.get_untracked().trim().is_empty() {
                                addr_err.set(true);
                                return;
                            }
                            if step_now < 2 {
                                cur.set(step_now + 1);
                            } else {
                                synced.set(1.0);
                                d.close();
                                toast("已启用同步配置");
                            }
                        })
                        .cancel("取消", move || d.close()),
                )
        })
        .show();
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
                    confirm("退出登录？").note("下次打开要重新登录。这台设备上的笔记会保留。").danger("退出").on_confirm(|| toast("已退出登录（示例里不会真的退出）")).show()
                }))),
        )
        .child(
            group("同步")
                .row(
                    setting("同步")
                        .note(move || if s.synced.get() >= 1.0 { "已同步，刚刚".to_owned() } else { format!("还剩 {} 个文件", ((1.0 - s.synced.get()) * 37.0).ceil()) })
                        .control(progress_bar(s.synced))
                        .control(button("立即同步").on_click(move || s.synced.update(|v| *v = (*v + 0.1).min(1.0)))),
                )
                .row(
                    setting("同步向导")
                        .note("分步配置同步方式、地址与加密选项")
                        .control(button("配置向导…").on_click(move || open_sync_wizard(s.synced))),
                ),
        )
        .build()
}

/// 助手页：集中体验可搜索组合框、多选下拉、标签输入、贴底虚拟消息流、自适应多行输入栏、富轻提示与菜单构建器
fn assistant_page(s: Settings) -> Element {
    let page_scope = Scope::current();
    let stream = signal(None::<(u64, Timer)>);
    let streaming = move || stream.with(Option::is_some);
    let persistent_toast = signal(None::<ToastHandle>);
    let toast_pos = signal(toast_position());
    let attach_note = signal(true);
    let incoming_seq = signal(1usize);

    // 同步消息可能在回复中途到达，停止时按回复编号查找。
    let stop_stream = move |manual: bool| {
        let Some((reply_id, timer)) = stream.get_untracked() else { return };
        timer.cancel();
        stream.set(None);
        s.assistant_messages.update(|list| {
            if let Some(reply) = list.iter_mut().find(|m| m.id == reply_id) {
                reply.time = "已停止".to_owned();
                if manual {
                    reply.text.push_str("（已手动停止）");
                }
            }
        });
        if manual {
            toast("已停止生成");
        }
    };

    on_cleanup(move || stop_stream(false));

    let models = [
        SelectOption::new("qingshi-pro", "青石 Pro（推理）").keywords("pro tuili reasoning"),
        SelectOption::new("qingshi-fast", "青石 Flash（极速）").keywords("flash jisu fast"),
        SelectOption::new("local-7b", "本地 7B（离线）").keywords("local bendi offline"),
        SelectOption::new("local-14b", "本地 14B（长上下文）").keywords("local 14b long"),
        SelectOption::new("summary", "摘要专精模型").keywords("zhaiyao summary"),
        SelectOption::new("translate", "双语润色模型").keywords("fanyi translate"),
    ];
    let scopes = [
        SelectOption::new("work", "工作周会").keywords("work zhouhui"),
        SelectOption::new("design", "设计规范").keywords("design sheji"),
        SelectOption::new("reading", "读书摘录").keywords("reading dushu"),
        SelectOption::new("travel", "出行清单").keywords("travel lvxing"),
        SelectOption::new("research", "技术调研").keywords("research diaoyan"),
        SelectOption::new("archive", "历史归档").keywords("archive guidang"),
    ];

    let append_incoming = move || {
        let n = incoming_seq.get_untracked();
        incoming_seq.set(n + 1);
        let next_id = s.assistant_messages.with_untracked(|list| list.iter().map(|m| m.id).max().unwrap_or(0) + 1);
        s.assistant_messages.push(ChatMsg {
            id: next_id,
            from_user: false,
            author: "青石助手",
            time: "刚刚".to_owned(),
            text: format!("收到第 {n} 条同步动态：如果你正停留在上方历史消息处，底部会出现未读回底按钮，点它即可滚回最新位置。"),
        });
    };

    let quick_menu = menu()
        .header("快捷操作")
        .entry(
            menu_item("汇总今日待办", move || {
                s.assistant_draft.set("帮我把今天的待办和周会记录汇总成三条行动项".to_owned());
            })
            .icon(icons::sparkles)
            .shortcut("CmdOrCtrl+J"),
        )
        .entry(menu_item("推送一条新消息", append_incoming).icon(icons::bell))
        .separator()
        .entry(
            menu_item("重置示例对话", move || {
                stop_stream(false);
                s.assistant_messages.set(initial_chat());
                Toast::accent("已恢复默认示例对话").show();
            })
            .icon(icons::trash)
            .danger(true),
        );

    let left = page("助手配置")
        .note("体验组合框、多选下拉、标签输入与富轻提示")
        .child(
            group("检索与筛选")
                .row(
                    field("问答模型", s.assistant_model)
                        .note("支持中英文关键字即时过滤")
                        .control(
                            |v| combobox(v, models)
                                .placeholder("选择问答模型")
                                .search_placeholder("搜索模型或拼音关键词…")
                                .clearable(true)
                                .on_change(|v| {
                                    if let Some(id) = v {
                                        toast(format!("已切换模型：{id}"));
                                    }
                                }),
                        ),
                )
                .row(
                    field("引用笔记本", s.assistant_scopes)
                        .note("最多选 4 项，空输入退格可删尾项")
                        .control(
                            |v| multi_select(v, scopes)
                                .placeholder("勾选要引用的分类")
                                .search_placeholder("搜索分类…")
                                .max_selected(4)
                                .clearable(true),
                        ),
                )
                .row(
                    field("提问标签", s.assistant_tags)
                        .note("回车或逗号切分，自动去重，上限 6 个")
                        .control(|v| tag_input(v).placeholder("输入标签后回车…").max_tags(6)),
                ),
        )
        .child(
            group("富轻提示与菜单")
                .row(
                    field("提示位置", toast_pos)
                        .note("全局默认方位，也支持单条 Toast::position(..) 覆盖")
                        .control(
                            |v| select(
                                v,
                                [
                                    (ToastPosition::BottomCenter, "底部居中"),
                                    (ToastPosition::TopLeft, "左上角"),
                                    (ToastPosition::TopCenter, "顶部居中"),
                                    (ToastPosition::TopRight, "右上角"),
                                    (ToastPosition::BottomLeft, "左下角"),
                                    (ToastPosition::BottomRight, "右下角"),
                                ],
                            )
                            .on_change(|pos: ToastPosition| {
                                set_toast_position(pos);
                                Toast::accent("提示位置已切换").show();
                            }),
                        ),
                )
                .row(
                    row()
                        .wrap(true)
                        .gap(8)
                        .child(button("成功+撤销").on_click(|| {
                            Toast::success("布局与筛选条件已保存").action("撤销", || toast("已撤销上次保存")).show();
                        }))
                        .child(button("警告提示").on_click(|| {
                            Toast::warning("本地索引同步较慢，请稍候").show();
                        }))
                        .child(button(text(move || if persistent_toast.get().is_some_and(ToastHandle::is_open) { "关闭常驻" } else { "常驻错误" })).on_click(move || {
                            if let Some(h) = persistent_toast.get_untracked().filter(|h| h.is_open()) {
                                h.dismiss();
                                persistent_toast.set(None);
                            } else {
                                let h = Toast::danger("连接中断，等待重试")
                                    .persistent()
                                    .action("立即重试", move || {
                                        Toast::success("已重新连上同步服务").show();
                                    })
                                    .show();
                                persistent_toast.set(Some(h));
                            }
                        }))
                        .child(button("菜单示例").menu(quick_menu)),
                ),
        )
        .build();

    let feed = message_feed(
        s.assistant_messages,
        |m| m.id,
        move |m| {
            let id = m.id;
            let badge = if m.from_user { tag(m.author) } else { tag(m.author).tone(Tone::Accent) };
            column()
                .gap(4)
                .padding_x(12)
                .padding_y(10)
                .child(row().gap(8).align(Align::Center).child(badge).child(caption(move || {
                    s.assistant_messages.with(|list| list.iter().find(|item| item.id == id).map(|item| item.time.clone()).unwrap_or_default())
                })))
                .child(body(move || {
                    s.assistant_messages.with(|list| list.iter().find(|item| item.id == id).map(|item| item.text.clone()).unwrap_or_default())
                }))
        },
    )
    .estimate_height(78)
    .grow(1)
    .min_height(0);

    let on_submit = move |prompt: String| {
        stop_stream(false);
        let base_id = s.assistant_messages.with_untracked(|list| list.iter().map(|m| m.id).max().unwrap_or(0) + 1);
        let reply_id = base_id + 1;
        let model = s.assistant_model.get_untracked().unwrap_or("未指定模型");
        let scope_count = s.assistant_scopes.with_untracked(Vec::len);
        let tag_count = s.assistant_tags.with_untracked(Vec::len);
        let full_reply = format!(
            "已基于模型「{model}」（引用 {scope_count} 个分类、{tag_count} 个标签）收到你的问题：「{prompt}」。\n正在演示流式回复效果：发送按钮此时在原地切换为红色停止键，随时可以点击停止中断输出；完成后会自动切回发送键，整体布局零抖动。"
        );
        s.assistant_messages.extend([
            ChatMsg { id: base_id, from_user: true, author: "你", time: "刚刚".to_owned(), text: prompt },
            ChatMsg { id: reply_id, from_user: false, author: "青石助手", time: "生成中".to_owned(), text: String::new() },
        ]);
        let chars: Vec<char> = full_reply.chars().collect();
        let cursor = Rc::new(Cell::new(0usize));
        let start_timer = move || {
            every(Duration::from_millis(55), move || {
                let at = cursor.get();
                if at >= chars.len() {
                    if let Some((_, timer)) = stream.get_untracked() {
                        timer.cancel();
                        stream.set(None);
                    }
                    s.assistant_messages.update(|list| {
                        if let Some(item) = list.iter_mut().find(|m| m.id == reply_id) {
                            item.time = "刚刚".to_owned();
                        }
                    });
                    return;
                }
                let end = (at + 4).min(chars.len());
                let chunk: String = chars[at..end].iter().collect();
                cursor.set(end);
                s.assistant_messages.update(|list| {
                    if let Some(item) = list.iter_mut().find(|m| m.id == reply_id) {
                        item.text.push_str(&chunk);
                    }
                });
            })
        };
        let timer = match page_scope {
            Some(scope) => scope.run(start_timer),
            None => start_timer(),
        };
        stream.set(Some((reply_id, timer)));
    };

    let right = column()
        .grow(1)
        .min_width(0)
        .min_height(0)
        .padding(20)
        .gap(12)
        .child(
            row()
                .align(Align::Center)
                .gap(8)
                .child(heading("笔记助手"))
                .child(caption(move || format!("{} 条消息", s.assistant_messages.with(Vec::len))))
                .child(rect().grow(1))
                .child(button("模拟新消息").name("chat:incoming").on_click(append_incoming))
                .child(button("重置").on_click(move || {
                    stop_stream(false);
                    s.assistant_messages.set(initial_chat());
                })),
        )
        .child(feed)
        .child(
            composer(s.assistant_draft)
                .min_rows(2)
                .max_rows(6)
                .placeholder("输入问题体验自适应多行增高与流式回复（Enter 发送，Shift+Enter 换行）…")
                .streaming(streaming)
                .attachment(tag("当前笔记本"))
                .attachment(row().child_when(move || attach_note.get(), || tag("周会记录.md").tone(Tone::Accent)))
                .leading(icon_toggle(icons::paperclip(), "附带周会记录", attach_note))
                .trailing(caption(move || if streaming() { "生成中，点右侧红色键可随时停止" } else { "Enter 发送 · Shift+Enter 换行" }))
                .on_submit(on_submit)
                .on_stop(move || stop_stream(true)),
        );

    split(left, right).initial(320).min(250).min_second(380).build()
}

fn about() -> Element {
    let words = signal(12_840u32);
    page("关于")
        .note("版本 1.4.2（2026-12-02）")
        .child(body("一个安静的笔记应用。所有内容存在这台电脑上，只有你打开同步时才上传。"))
        .child(
            group("数字滚动").row(
                setting("累计字数").note("点击按钮观察里程表滚动与宽度平滑变化").control(
                    row()
                        .gap(10)
                        .align(Align::Baseline)
                        .child(rolling_number(move || format!("{}", words.get())).font_size(18).font_weight(600))
                        .child(muted("字"))
                        .child(button("-120").on_click(move || words.update(|n| *n = n.saturating_sub(120))))
                        .child(button("+350").on_click(move || words.update(|n| *n = n.saturating_add(350)))),
                ),
            ),
        )
        .child(heading("文字角色"))
        .child(body("标题、小标题、正文、次要文字、说明：五种角色，字号、粗细、颜色都由外观决定，代码里只选角色。"))
        .child(caption("© 2026 青石"))
        .build()
}

fn main() -> std::io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut file = None;
    let mut initial = Page::Look;
    while let Some(arg) = args.next() {
        if arg == "--note" {
            let path = args.next().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "--note 后需要 Markdown 路径"))?;
            file = Some(Snapshot::open(std::path::absolute(path)?)?);
            initial = Page::Notes;
            break;
        }
        if arg == "--assistant" {
            initial = Page::Assistant;
        }
    }
    let closing = Rc::new(Cell::new(None));
    let mounted = closing.clone();
    App::new(move || {
        let settings = Settings::new();
        mounted.set(file.map(|f| Document::attach(f, settings)));
        notes_window(signal(initial), settings)
    })
    .title("青石笔记")
    .size(980, 700)
    .window(move |w| shell_window(w).on_close_request(move |event| {
        let Some(file) = closing.get() else { return };
        match file.close_action() {
            CloseAction::Close => {}
            CloseAction::Wait => {
                event.prevent_builtin(aureole::Builtin::CLOSE);
                toast("请等本地笔记保存完成");
            }
            CloseAction::ConfirmDiscard => {
                event.prevent_builtin(aureole::Builtin::CLOSE);
                if let Some(window) = aureole::current_window() {
                    confirm("本地笔记尚未保存").note("退出后将丢失本次修改。").danger("放弃并退出")
                        .on_confirm(move || {
                            if file.close_action() != CloseAction::Wait { window.close(); }
                        }).show();
                }
            }
        }
    }))
    .run();
    Ok(())
}

fn notes_window(current: Signal<Page>, settings: Settings) -> Element {
    commands(move || {
        vec![
            command("新建笔记", move || new_note(settings)).group("笔记").icon(icons::file_text).shortcut("CmdOrCtrl+N").keywords("xinjian xjbj new"),
            command("邀请成员", || prompt("邀请成员").placeholder("邮箱").confirm("发送邀请").on_confirm(|v| toast(format!("已邀请 {v}"))).show()).group("成员").icon(icons::users).keywords("yaoqing invite"),
            command("切换到深色", || aureole::set_appearance_mode(AppearanceMode::Dark)).group("外观").icon(icons::moon).keywords("shense dark"),
            command("切换到浅色", || aureole::set_appearance_mode(AppearanceMode::Light)).group("外观").icon(icons::sun).keywords("qianse light"),
        ]
    });
    let app = move |(look, bar, sb_mode): (Look, TopBarMode, StatusBarMode)| {
        aureole::theme::set_theme(look);
        let title = move || format!("{} · {}", settings.name.get(), current.get().label());
        let make_bar = || {
            top_bar(title)
                .icon(icons::book_open())
                .leading(icon_button(icons::search(), "搜索命令").on_click(open_commands))
                .trailing(icon_toggle(icons::bell(), "提醒", settings.messages))
        };
        let shell = shell(current);
        let shell = match bar {
            TopBarMode::Integrated => shell.top_bar(make_bar().integrated(true)),
            TopBarMode::Separate => shell.top_bar(make_bar()),
        };
        let bar_bottom = status_bar()
            .translucent(sb_mode == StatusBarMode::Translucent)
            .leading(
                status_item(settings.branch)
                    .icon(icons::git_branch())
                    .menu_dynamic(move || {
                        let cur = settings.branch.get_untracked();
                        menu()
                            .header("切换同步分支")
                            .item("master", move || {
                                settings.branch.set("master");
                                toast("已切到 master");
                            })
                            .checked(cur == "master")
                            .item("draft", move || {
                                settings.branch.set("draft");
                                toast("已切到 draft");
                            })
                            .checked(cur == "draft")
                    }),
            )
            .leading_separator()
            .leading(
                status_item(move || if settings.synced.get() >= 1.0 { "已同步".to_owned() } else { format!("同步 {}%", (settings.synced.get() * 100.0).round() as u32) })
                    .dot(move || if settings.synced.get() >= 1.0 { Tone::Success } else { Tone::Warning })
                    .on_click(move || current.set(Page::Account)),
            )
            .trailing(status_item(move || format!("{} 篇笔记", settings.notes.with(Vec::len))))
            .trailing_separator()
            .trailing(status_item("UTF-8"))
            .trailing_separator()
            .trailing(row().gap(5).align(Align::Center).child(caption("命令")).child(kbd(settings.shortcut_search)).on_click(open_commands));
        shell
            .status_bar(bar_bottom)
            .item(Page::Look, "外观", icons::palette())
            .item(Page::Assistant, "助手", icons::sparkles())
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
                Page::Assistant => assistant_page(settings),
                Page::Notes => notes(settings),
                Page::Folders => folders_page(),
                Page::Todo => todo_page(settings.todo, settings.todo_tip),
                Page::Members => members_page(),
                Page::Account => account(settings),
                Page::About => about(),
            })
            .build()
    };
    // 圆角、分组在控件建的时候取：换了样子就重建
    column().grow(1).child_keyed(move || (settings.look.get(), settings.top_bar.get(), settings.status_bar.get()), app)
}
