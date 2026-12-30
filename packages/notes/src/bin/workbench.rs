//! 工作台停靠布局完整演示：`cd packages && cargo run --release -p aureole-notes --bin workbench`。
//!
//! 默认呈现「原生通透 · 浮岛卡纸」风格：
//! - 窗口无系统标题栏（`shell_window` 透出系统材质），34px 统一顶栏与 38px 窄左侧工具条无缝融入同一块通透底板；
//! - 面板组以纯白圆角浮岛卡片悬浮其上，组间仅留 2px 精致呼吸缝与悬停浮现分隔条，支持胶囊 / 下划线 / 连接式 / 弧角曲面四种标签形态实时切换；
//! - 支持拖拽拆分、标签栏内滑行重排、浮窗自由拖动与八向缩放、拖出独立系统窗口 ⇄ 实时拖回主窗、外部工具项直接拖入；
//! - 支持 `⌘K` 命令面板、未保存关闭守卫、撤销/重做历史、多工作区切换与布局 JSON 实时导出/热恢复。

use std::cell::Cell;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::{set_theme, tone};
use aureole::{
    Appearance, AppearanceMode, Builtin, Cursor, PointerEvent, appearance, appearance_mode,
    current_window, set_appearance_mode, title_bar_info,
};
use aureole_dock::codec;
use aureole_dock::prelude::*;
use aureole_kit::prelude::*;
use aureole_theme::Look;

/// 预置文件列表（用于资源管理器点击打开或外部拖拽进工作台）。
const SAMPLE_FILES: &[(&str, &str, &str)] = &[
    (
        "file:main",
        "main.rs",
        "use aureole::prelude::*;\nuse aureole_dock::prelude::*;\nuse aureole_kit::prelude::*;\nuse aureole_theme::Look;\n\nfn main() {\n    let dock = Dock::new(DockOptions::new());\n    dock.add_panel(PanelState::new(\"file:main\", \"editor\", \"main.rs\"), None);\n\n    App::new(move || host(dock_view(dock.clone(), render_panel)))\n        .theme(Look::floating())\n        .window(shell_window)\n        .run();\n}\n",
    ),
    (
        "file:solver",
        "solver.rs",
        "/// 确定性像素求解器：支持外框边距、组间呼吸缝、描边同心内缩与最小尺寸钳制。\npub fn solve_grid(\n    layout: &LayoutState,\n    bounds: DockRect,\n    limits: DockLimits,\n    border: f32,\n) -> GridSolution {\n    // 扁平保活槽位层让面板跨组拖动绝不重建\n    GridSolution::default()\n}\n",
    ),
    (
        "file:readme",
        "README.md",
        "# Aureole 工作台演示\n\n默认启用「浮岛卡纸」风格，同时保留完整的外观与交互可定制能力：\n\n1. **拖拽拆分与平滑预览**：在标签栏内滑行换位，拉出后靠近其他面板组边缘（半透明流畅预览动画）拆分或中央合并；\n2. **浮窗与独立窗双向实时停靠**：拖出主窗口外缘即弹出独立系统窗口，抓起独立窗口标题栏或标签拖回主窗可实时吸附归位；\n3. **多套外观实时热切**：点击右上角调节按钮或按 `⌘K` 打开命令面板，在「浮岛卡纸 / 极简线性 / 柔和连接」之间无缝切换；\n4. **窄导航栏直接拖入**：最左侧 38px 工具条上的任意图标均支持点击激活或直接拖入工作台摆放；\n5. **未保存关闭守卫**：在 `main.rs` 中修改内容后点击标签关闭按钮，可体验 `on_before_close` 二次确认。\n",
    ),
    (
        "file:config",
        "dock.json",
        "{\n  \"version\": 2,\n  \"style\": \"islands\",\n  \"gap\": 2,\n  \"padding\": 4,\n  \"groupRadius\": 10,\n  \"tabStyle\": \"pill\",\n  \"tabPosition\": \"top\",\n  \"locked\": false\n}\n",
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkbenchStyle {
    Islands,
    Hairline,
    Attached,
}

impl WorkbenchStyle {
    const ALL: [Self; 3] = [Self::Islands, Self::Hairline, Self::Attached];

    fn name(self) -> &'static str {
        match self {
            Self::Islands => "浮岛卡纸",
            Self::Hairline => "极简线性",
            Self::Attached => "柔和连接",
        }
    }

    fn look(self) -> Look {
        match self {
            Self::Islands => Look::floating(),
            Self::Hairline => Look::clear().accent(Look::INK),
            Self::Attached => Look::clear(),
        }
    }

    fn apply_to_options(self, opts: &mut DockOptions) {
        let preset = match self {
            Self::Islands => DockOptions::new(),
            Self::Hairline => DockOptions::hairline(),
            Self::Attached => DockOptions::attached(),
        };
        let preset = framed(preset);
        opts.limits = preset.limits;
        opts.group_radius = preset.group_radius;
        opts.group_border_width = preset.group_border_width;
        opts.tab_style = preset.tab_style;
    }
}

/// 工作台的停靠区上面贴着顶栏、左边贴着工具条、下面贴着状态栏：这三边不再留白（不然卡片和它们之间多一道缝，
/// 顶栏、工具条里的东西看着不在正中），只有右边贴着窗口边的那边照预设留
fn framed(options: DockOptions) -> DockOptions {
    let right = options.limits.padding.right;
    options.padding(DockInsets::new(0.0, right, 0.0, 0.0))
}

fn apply_workbench_style(dock: &Dock, style_sig: Signal<WorkbenchStyle>, next: WorkbenchStyle) {
    style_sig.set(next);
    dock.update_options(|o| next.apply_to_options(o));
    set_theme(next.look());
}

fn pick_color(light: Color, dark: Color) -> impl Fn() -> Color + Copy + 'static {
    move || if appearance() == Appearance::Dark { dark } else { light }
}

const fn dark_tint(a: f32) -> Color {
    Color::rgba(180, 180, 180, a)
}

fn default_code_layout() -> LayoutState {
    let mut layout = LayoutState::empty();
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("explorer", "explorer", "资源管理器")
            .min_width(172.0)
            .keeps_size(true)
            .closable(false),
        None,
    );
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("file:main", "editor", "main.rs")
            .param("path", "packages/dock/src/main.rs")
            .param("dirty", false)
            .min_width(240.0),
        Some(DockPlacement::beside_panel("explorer", Side::Right).share(0.79)),
    );
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("file:readme", "preview", "README.md").param("path", "README.md"),
        Some(DockPlacement::within_panel("file:main")),
    );
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("file:solver", "editor", "solver.rs")
            .param("path", "packages/dock/src/solver.rs")
            .param("dirty", false),
        Some(DockPlacement::within_panel("file:main")),
    );
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("inspector", "inspector", "检查器")
            .min_width(210.0)
            .keeps_size(true),
        Some(DockPlacement::beside_panel("file:main", Side::Right).share(0.27)),
    );
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("terminal", "terminal", "输出与事件日志")
            .min_height(118.0)
            .keeps_size(true),
        Some(DockPlacement::beside_panel("file:main", Side::Bottom).share(0.28)),
    );
    aureole_dock::ops::set_active_panel(&layout, "file:main")
}

fn focus_reading_layout() -> LayoutState {
    let mut layout = LayoutState::empty();
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("file:readme", "preview", "README.md").param("path", "README.md"),
        None,
    );
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("file:main", "editor", "main.rs")
            .param("path", "packages/dock/src/main.rs")
            .param("dirty", false),
        Some(DockPlacement::beside_panel("file:readme", Side::Right).share(0.52)),
    );
    layout
}

fn main() {
    let app = App::new(build_workbench_app)
        .title("Aureole 工作台")
        .theme(WorkbenchStyle::Islands.look())
        .size(1240, 780)
        // 红绿灯在顶栏里上下居中，离左边和离上边一样远
        .window(|w| shell_window(w).title_bar_controls_position(LIGHTS_INSET, LIGHTS_INSET).min_size(840, 520));
    // 开发工具能连上（devtools 特性）
    #[cfg(feature = "devtools")]
    let app = app.plugin(aureole::devtools::DevtoolsPlugin);
    app.run();
}

fn build_workbench_app() -> Element {
    workbench(Dock::with_layout(default_code_layout(), framed(DockOptions::new())))
}

fn workbench(dock: Dock) -> Element {
    let style = signal(WorkbenchStyle::Islands);
    let workspaces = signal({
        let ws = Workspaces::<()>::new("代码工作台", Some(dock.layout_untracked()));
        let ws = ws.save_as("专注阅读").keep_layout(focus_reading_layout());
        ws.switch("w-default")
    });
    let logs = signal(vec![
        "[启动] 工作台已初始化，默认「浮岛卡纸」风格（2px 呼吸缝 · 胶囊标签 · ⌘K 命令面板）".to_owned(),
    ]);
    let scratch_seq = Rc::new(Cell::new(1u32));

    let push_log = move |msg: String| {
        logs.update(|list| {
            list.push(msg);
            if list.len() > 80 {
                let drop = list.len() - 80;
                list.drain(0..drop);
            }
        });
    };

    // 同步布局到当前工作区并写入事件日志
    let _ = dock.on_change(move |layout| {
        workspaces.update(|ws| *ws = ws.keep_layout(layout.clone()));
    });
    let _ = dock.on_add(move |p| push_log(format!("[新增] {} ({})", p.title, p.id)));
    let _ = dock.on_remove(move |p| push_log(format!("[关闭] {} ({})", p.title, p.id)));
    let _ = dock.on_move(move |m| push_log(format!("[移动] {} : {:?} -> {:?}", m.panel, m.from_location, m.to_location)));
    let _ = dock.on_activate(move |id| {
        if let Some(id) = id {
            push_log(format!("[激活] {id}"));
        }
    });
    let _ = dock.on_maximize(move |g| match g {
        Some(id) => push_log(format!("[最大化] 面板组 {id}")),
        None => push_log("[还原] 退出面板最大化".to_owned()),
    });

    register_workbench_commands(dock.clone(), style, workspaces, scratch_seq.clone(), push_log);

    let dock_bar = dock.clone();
    let dock_rail = dock.clone();
    let dock_main = dock.clone();
    let dock_status = dock.clone();
    let dock_count = dock.clone();
    let dock_style_status = dock.clone();
    let seq_group = scratch_seq.clone();

    // 顶部 34px 融合式控制条（与系统红绿灯齐平，支持窗口拖动）
    let header_bar = build_top_bar(dock_bar, workspaces, style, push_log);

    // 极窄 38px 左侧透明图标工具条（点击激活 / 直接拖入工作台）
    let drag_rail = build_external_drag_rail(dock_rail, scratch_seq);

    // 核心停靠工作台视图
    let workbench = dock_view(dock_main.clone(), move |panel| render_panel_body(panel, logs))
        .tab_view(render_custom_tab)
        .group_actions(move |group| {
            let seq = seq_group.clone();
            let group_kind = {
                let g = group.clone();
                memo(move || {
                    let mut has_editor = false;
                    let mut has_terminal = false;
                    for pid in g.panels() {
                        if let Some(p) = g.dock().panel(&pid) {
                            match p.component().as_str() {
                                "editor" | "preview" => has_editor = true,
                                "terminal" => has_terminal = true,
                                _ => {}
                            }
                        }
                    }
                    (has_editor, has_terminal)
                })
            };
            row()
                .align(Align::Center)
                .gap(2)
                .child_when(
                    move || group_kind.get().0,
                    move || {
                        let seq = seq.clone();
                        let g = group.clone();
                        icon_button(icons::plus().size(13, 13), "在此组新建便签")
                            .size(22, 22)
                            .on_click(move || {
                                let n = seq.get();
                                seq.set(n + 1);
                                let id = format!("scratch:{n}");
                                g.dock().add_panel(
                                    PanelState::new(id, "editor", format!("便签 {n}.md")).param("dirty", false),
                                    Some(DockPlacement::tabs(g.id())),
                                );
                            })
                    },
                )
                .child_when(
                    move || group_kind.get().1,
                    move || {
                        icon_button(icons::eraser().size(13, 13), "清空事件日志")
                            .size(22, 22)
                            .on_click(move || logs.set(Vec::new()))
                    },
                )
        })
        .context_menu({
            let d_menu = dock_main.clone();
            move |ctx, m| match ctx {
                DockMenuContext::Tab { panel_id, .. } => {
                    let pid = panel_id.clone();
                    let pid_float = panel_id.clone();
                    let d = d_menu.clone();
                    Some(
                        m.separator()
                            .item("复制面板 ID", move || {
                                let _ = aureole::clipboard::write_text(pid.clone());
                                toast(format!("已复制面板 ID：{pid}"));
                            })
                            .icon(icons::copy)
                            .item("浮出到中央预览", move || {
                                d.float_panel(&pid_float, Some(DockRect::new(220.0, 110.0, 460.0, 340.0)));
                            })
                            .icon(icons::app_window),
                    )
                }
                DockMenuContext::Group { .. } => Some(m),
                _ => Some(m),
            }
        })
        .grow(1)
        .min_width(0)
        .min_height(0);

    // 底部通透状态栏（直接贴在磨砂底板上，与顶栏、窄工具条浑然一体）
    let footer = status_bar()
        .translucent(true)
        .leading(
            status_item(move || workspaces.with(|w| w.current().name.clone()))
                .dot(Tone::Accent),
        )
        .leading(status_item(move || {
            dock_status
                .active_panel()
                .and_then(|id| dock_status.panel(&id).map(|p| p.title()))
                .unwrap_or_else(|| "无活动面板".into())
        }))
        .trailing(
            status_item(move || style.get().name()).on_click(move || {
                let cur = style.get_untracked();
                let idx = WorkbenchStyle::ALL.iter().position(|&s| s == cur).unwrap_or(0);
                let next = WorkbenchStyle::ALL[(idx + 1) % WorkbenchStyle::ALL.len()];
                apply_workbench_style(&dock_style_status, style, next);
                toast(format!("已切换风格：{}", next.name()));
            }),
        )
        .trailing(status_item(move || format!("{} 面板", dock_count.panel_ids().len())))
        .trailing(status_item("UTF-8"));

    // 统一窗口底板：支持系统窗口材质时铺极轻一层雾面提亮，无材质平台则回退到柔和浅灰/深石板底
    let root_canvas = move || {
        let dark = appearance() == Appearance::Dark;
        let has_backdrop = current_window().is_some_and(|w| !w.backdrop().is_opaque());
        if has_backdrop {
            if dark {
                Color::rgba(14, 16, 21, 0.62)
            } else {
                Color::rgba(241, 244, 249, 0.56)
            }
        } else if dark {
            Color::hex(0x131519)
        } else {
            Color::hex(0xedf0f5)
        }
    };

    host(
        column()
            .full_size(true)
            .min_width(0)
            .min_height(0)
            .background(root_canvas)
            .child(header_bar)
            .child(
                row()
                    .grow(1)
                    .min_width(0)
                    .min_height(0)
                    .child(drag_rail)
                    .child(workbench),
            )
            .child(footer),
    )
}

fn register_workbench_commands(
    dock: Dock,
    style: Signal<WorkbenchStyle>,
    workspaces: Signal<Workspaces<()>>,
    seq: Rc<Cell<u32>>,
    push_log: impl Fn(String) + Copy + 'static,
) {
    commands(move || {
        let mut list = Vec::new();

        for preset in WorkbenchStyle::ALL {
            let d = dock.clone();
            list.push(
                command(format!("切换风格：{}", preset.name()), move || {
                    apply_workbench_style(&d, style, preset);
                    push_log(format!("[外观] 切换为「{}」", preset.name()));
                    toast(format!("已切换风格：{}", preset.name()));
                })
                .group("外观风格")
                .icon(icons::sliders_horizontal)
                .keywords("style theme fengge waiguan"),
            );
        }

        list.push(
            command("切换浅色 / 深色外观", move || {
                let next_dark = appearance_mode() != AppearanceMode::Dark;
                set_appearance_mode(if next_dark { AppearanceMode::Dark } else { AppearanceMode::Light });
                set_theme(style.get_untracked().look());
            })
            .group("外观风格")
            .icon(icons::moon)
            .keywords("dark light shense qianse"),
        );

        let d_new = dock.clone();
        let seq_cmd = seq.clone();
        list.push(
            command("新建空白便签", move || {
                let n = seq_cmd.get();
                seq_cmd.set(n + 1);
                d_new.add_panel(PanelState::new(format!("scratch:{n}"), "editor", format!("便签 {n}.md")).param("dirty", false), None);
            })
            .group("面板操作")
            .icon(icons::plus)
            .shortcut("CmdOrCtrl+N")
            .keywords("new note scratch xinjian"),
        );

        let d_float = dock.clone();
        list.push(
            command("当前面板转为浮动窗口", move || {
                if let Some(id) = d_float.active_panel() {
                    d_float.float_panel(&id, None);
                }
            })
            .group("面板操作")
            .icon(icons::picture_in_picture_2)
            .keywords("float fuchuang"),
        );

        let d_pop = dock.clone();
        list.push(
            command("当前面板弹出独立系统窗口", move || {
                if let Some(id) = d_pop.active_panel() {
                    d_pop.popout_panel(&id, None);
                }
            })
            .group("面板操作")
            .icon(icons::external_link)
            .keywords("popout window duli"),
        );

        let d_split = dock.clone();
        list.push(
            command("当前面板向右拆分", move || {
                if let Some(id) = d_split.active_panel()
                    && let Some(p) = d_split.panel(&id)
                {
                    p.split_right();
                }
            })
            .group("面板操作")
            .icon(icons::columns_2)
            .keywords("split chaifen"),
        );

        let d_undo = dock.clone();
        list.push(
            command("撤销布局改动", move || {
                d_undo.undo();
            })
            .group("历史与工作区")
            .icon(icons::undo)
            .keywords("undo chexiao"),
        );

        let d_redo = dock.clone();
        list.push(
            command("重做布局改动", move || {
                d_redo.redo();
            })
            .group("历史与工作区")
            .icon(icons::redo)
            .keywords("redo chongzuo"),
        );

        let d_reset = dock.clone();
        list.push(
            command("恢复默认代码工作台布局", move || {
                let reset = default_code_layout();
                d_reset.set_layout(reset.clone());
                workspaces.update(|state| *state = state.keep_layout(reset));
                toast("已恢复默认代码工作台布局");
            })
            .group("历史与工作区")
            .icon(icons::rotate_ccw)
            .keywords("reset chongzhi"),
        );

        list
    });
}

fn build_top_bar(
    dock: Dock,
    workspaces: Signal<Workspaces<()>>,
    style: Signal<WorkbenchStyle>,
    push_log: impl Fn(String) + Copy + 'static,
) -> Element {
    let d_undo = dock.clone();
    let d_redo = dock.clone();
    let d_undo_dis = dock.clone();
    let d_redo_dis = dock.clone();
    let d_display = dock.clone();
    let d_json = dock.clone();
    let d_reset = dock.clone();
    let d_ws = dock.clone();
    let d_ws_new = dock.clone();
    let d_line = dock.clone();

    // 工作区紧凑下拉胶囊（点按打开工作区切换与保存菜单）
    let ws_pill = row()
        .height(26)
        .padding_x(8)
        .gap(6)
        .radius(6)
        .align(Align::Center)
        .cursor(Cursor::Pointer)
        .on_pointer_down(|e: &PointerEvent| e.prevent_builtin(Builtin::DRAG))
        .style(
            &Style::new()
                .hovered(|s| s.background(pick_color(Color::rgba(15, 23, 42, 0.06), dark_tint(0.038))))
                .pressed(|s| s.background(pick_color(Color::rgba(15, 23, 42, 0.10), dark_tint(0.062)))),
        )
        .child(rect().size(6, 6).radius(3).background(tone(|p| p.accent)))
        .child(
            text(move || workspaces.with(|w| w.current().name.clone()))
                .font_size(12.5)
                .font_weight(500.0)
                .color(tone(|p| p.text)),
        )
        .child(icons::chevron_down().size(12, 12).color(tone(|p| p.muted)))
        .menu_dynamic(move || {
            let current_ws = workspaces.get_untracked();
            let mut m = menu().header("工作区");
            for ws in &current_ws.items {
                let id = ws.id.clone();
                let name = ws.name.clone();
                let active = ws.id == current_ws.current;
                let d = d_ws.clone();
                m = m
                    .item(name, move || {
                        workspaces.update(|state| *state = state.switch(&id));
                        let next_layout = workspaces
                            .with_untracked(|state| state.current().layout.clone())
                            .unwrap_or_else(default_code_layout);
                        d.set_layout_silent(next_layout);
                        push_log(format!("[工作区] 切换至 {id}"));
                    })
                    .checked(active);
            }
            let d_new = d_ws_new.clone();
            let d_reset_c = d_reset.clone();
            m.separator()
                .item("另存为新工作区…", move || {
                    let d_save = d_new.clone();
                    prompt("另存为工作区")
                        .placeholder("例如：调试视图")
                        .confirm("保存")
                        .on_confirm(move |name| {
                            let name = name.trim().to_owned();
                            if !name.is_empty() {
                                workspaces.update(|state| *state = state.keep_layout(d_save.layout_untracked()).save_as(name.clone()));
                                toast(format!("已创建工作区：{name}"));
                            }
                        })
                        .show();
                })
                .icon(icons::plus)
                .item("恢复默认代码布局", move || {
                    let reset = default_code_layout();
                    d_reset_c.set_layout(reset.clone());
                    workspaces.update(|state| *state = state.keep_layout(reset));
                    toast("已重置为默认代码工作台布局");
                })
                .icon(icons::rotate_ccw)
        });

    // 中央低调 ⌘K 命令面板触发胶囊（外高 26px，内右侧微徽标高 18px，上/下/右严格等距 4px）
    let shortcut_hint = if cfg!(target_os = "macos") { "⌘K" } else { "Ctrl+K" };
    let command_pill = row()
        .height(26)
        .min_width(220)
        .max_width(280)
        .padding_left(10)
        .padding_right(4)
        .gap(7)
        .radius(7)
        .align(Align::Center)
        .cursor(Cursor::Pointer)
        .on_pointer_down(|e: &PointerEvent| e.prevent_builtin(Builtin::DRAG))
        .style(
            &Style::new()
                .background(pick_color(Color::rgba(255, 255, 255, 0.72), dark_tint(0.032)))
                .border(1.0, pick_color(Color::rgba(15, 23, 42, 0.08), dark_tint(0.052)))
                .hovered(|s| {
                    s.background(pick_color(Color::rgba(255, 255, 255, 0.92), dark_tint(0.048)))
                        .border_color(pick_color(Color::rgba(15, 23, 42, 0.13), dark_tint(0.08)))
                }),
        )
        .on_click(open_commands)
        .child(icons::search().size(12, 12).color(tone(|p| p.muted)))
        .child(
            text("搜索面板、命令或切换风格…")
                .font_size(12.0)
                .color(pick_color(Color::hex(0x88909a), Color::hex(0x9ca3af)))
                .grow(1)
                .max_lines(1),
        )
        .child(
            row()
                .height(18)
                .padding_x(5)
                .radius(4)
                .align(Align::Center)
                .justify(Justify::Center)
                .background(pick_color(Color::rgba(15, 23, 42, 0.055), dark_tint(0.045)))
                .child(text(shortcut_hint).font_size(10.5).color(pick_color(Color::hex(0x6b7280), Color::hex(0xa8b0bd)))),
        );

    // 右侧：外观与显示菜单按钮（把四套风格预设、标签形态、位置、浮窗描边、按钮策略、动画全部优雅收口）
    let display_btn = top_icon_btn(icons::sliders_horizontal().size(14, 14), "外观与工作台选项").menu_dynamic(move || {
        let opts = d_display.options();
        let cur_style = style.get_untracked();
        let mut m = menu().header("工作台风格预设");
        for preset in WorkbenchStyle::ALL {
            let d = d_display.clone();
            m = m
                .item(preset.name(), move || {
                    apply_workbench_style(&d, style, preset);
                    push_log(format!("[外观] 切换为「{}」", preset.name()));
                })
                .checked(cur_style == preset);
        }

        let d_pill = d_display.clone();
        let d_under = d_display.clone();
        let d_att = d_display.clone();
        let d_curved = d_display.clone();
        let d_pos_top = d_display.clone();
        let d_pos_bot = d_display.clone();
        let d_pos_left = d_display.clone();
        let d_pos_right = d_display.clone();
        let d_lock = d_display.clone();
        let d_fb_off = d_display.clone();
        let d_fb_on = d_display.clone();
        let d_act_auto = d_display.clone();
        let d_act_hover = d_display.clone();
        let d_act_always = d_display.clone();
        let d_act_hidden = d_display.clone();
        let d_anim_on = d_display.clone();
        let d_anim_off = d_display.clone();

        m.separator()
            .header("标签形态")
            .item("胶囊浮片（默认）", move || d_pill.update_options(|o| o.tab_style = TabStyle::Pill))
            .checked(opts.tab_style == TabStyle::Pill)
            .item("极简下划线", move || d_under.update_options(|o| o.tab_style = TabStyle::Underline))
            .checked(opts.tab_style == TabStyle::Underline)
            .item("传统连接式", move || d_att.update_options(|o| o.tab_style = TabStyle::Attached))
            .checked(opts.tab_style == TabStyle::Attached)
            .item("弧角曲面式", move || d_curved.update_options(|o| o.tab_style = TabStyle::Curved))
            .checked(opts.tab_style == TabStyle::Curved)
            .separator()
            .header("标签栏位置")
            .item("标签置顶", move || d_pos_top.update_options(|o| o.tab_position = TabPosition::Top))
            .checked(opts.tab_position == TabPosition::Top)
            .item("标签置底", move || d_pos_bot.update_options(|o| o.tab_position = TabPosition::Bottom))
            .checked(opts.tab_position == TabPosition::Bottom)
            .item("标签置左", move || d_pos_left.update_options(|o| o.tab_position = TabPosition::Left))
            .checked(opts.tab_position == TabPosition::Left)
            .item("标签置右", move || d_pos_right.update_options(|o| o.tab_position = TabPosition::Right))
            .checked(opts.tab_position == TabPosition::Right)
            .separator()
            .header("布局权限")
            .item("锁定工作台布局", move || d_lock.set_locked(!opts.locked))
            .checked(opts.locked)
            .separator()
            .header("面板右上角按钮")
            .item("自动（活动 / 悬停）", move || d_act_auto.update_options(|o| o.group_actions_visibility = GroupActionsVisibility::Auto))
            .checked(opts.group_actions_visibility == GroupActionsVisibility::Auto)
            .item("仅悬停显示", move || d_act_hover.update_options(|o| o.group_actions_visibility = GroupActionsVisibility::OnHover))
            .checked(opts.group_actions_visibility == GroupActionsVisibility::OnHover)
            .item("始终显示", move || d_act_always.update_options(|o| o.group_actions_visibility = GroupActionsVisibility::Always))
            .checked(opts.group_actions_visibility == GroupActionsVisibility::Always)
            .item("隐藏", move || d_act_hidden.update_options(|o| o.group_actions_visibility = GroupActionsVisibility::Hidden))
            .checked(opts.group_actions_visibility == GroupActionsVisibility::Hidden)
            .separator()
            .header("浮动窗口外框")
            .item("无边框柔和阴影（默认）", move || d_fb_off.update_options(|o| o.floating.bordered = false))
            .checked(!opts.floating.bordered)
            .item("细线外边框", move || d_fb_on.update_options(|o| o.floating.bordered = true))
            .checked(opts.floating.bordered)
            .separator()
            .header("拖放预览动画")
            .item("开启平滑动画（120ms）", move || d_anim_on.update_options(|o| o.drag.motion = aureole::ms(120)))
            .checked(!opts.drag.motion.is_zero())
            .item("关闭过渡动画", move || d_anim_off.update_options(|o| o.drag.motion = std::time::Duration::ZERO))
            .checked(opts.drag.motion.is_zero())
    });

    // 深浅切换图标按钮
    let dark_mode = signal(appearance_mode() == AppearanceMode::Dark);
    let theme_toggle = row()
        .size(26, 26)
        .radius(6)
        .align(Align::Center)
        .justify(Justify::Center)
        .cursor(Cursor::Pointer)
        .tooltip("切换浅色 / 深色外观")
        .on_pointer_down(|e: &PointerEvent| e.prevent_builtin(Builtin::DRAG))
        .style(
            &Style::new()
                .color(tone(|p| p.muted))
                .hovered(|s| s.background(pick_color(Color::rgba(15, 23, 42, 0.06), dark_tint(0.038))).color(tone(|p| p.text)))
                .pressed(|s| s.background(pick_color(Color::rgba(15, 23, 42, 0.11), dark_tint(0.065))).color(tone(|p| p.text))),
        )
        .on_click(move || {
            let next_dark = !dark_mode.get_untracked();
            dark_mode.set(next_dark);
            set_appearance_mode(if next_dark { AppearanceMode::Dark } else { AppearanceMode::Light });
            set_theme(style.get_untracked().look());
        })
        .child_keyed(
            move || appearance() == Appearance::Dark,
            |is_dark| if is_dark { icons::sun().size(14, 14) } else { icons::moon().size(14, 14) },
        );

    // 布局 JSON 导出/导入图标按钮
    let json_btn = top_icon_btn(icons::braces().size(14, 14), "布局 JSON 持久化与热恢复").on_click(move || {
        let d_export = d_json.clone();
        let d_import = d_json.clone();
        let snapshot = d_export.to_json_pretty();
        dialog("布局持久化 JSON")
            .note("整棵工作台分割树、浮动窗口、独立窗口与自定义参数均可无损导出与恢复")
            .width(620.0)
            .content(move |handle| {
                let d_apply = d_import.clone();
                let editable = signal(snapshot.clone());
                sheet()
                    .child(code_block("json", snapshot.clone()).max_height(220.0))
                    .child(caption("也可以直接修改下面的 JSON 并点击「应用布局」测试热恢复："))
                    .child(text_area(editable).min_height(120.0).max_height(160.0))
                    .actions(
                        actions()
                            .cancel("关闭", move || handle.close())
                            .confirm("应用布局", move || match codec::layout_from_json(&editable.get_untracked()) {
                                Ok(parsed) => {
                                    d_apply.set_layout(parsed);
                                    toast("已从 JSON 恢复工作台布局");
                                    handle.close();
                                }
                                Err(err) => toast(format!("JSON 无效：{err}")),
                            }),
                    )
            })
            .show();
    });

    // 非 macOS 无系统窗口按钮平台在右上角复用 kit::window_controls；左右外边距与按钮上下留白严格等距
    let lead_pad = move || match title_bar_info().controls {
        Some(c) => c.x + c.width + 12.0,
        None => TOP_BAR_INSET,
    };
    let right_pad = move || if needs_window_controls() { 0.0 } else { TOP_BAR_INSET };

    column()
        .width(pct(100))
        .shrink(0)
        .child(
            row()
                .height(TOP_BAR)
                .padding_left(lead_pad)
                .padding_right(right_pad)
                .gap(4)
                .align(Align::Center)
                .window_drag_area(move || title_bar_info().height > 0.0)
                .child(ws_pill)
                .child(
                    rect()
                        .width(1)
                        .height(14)
                        .margin_x(2)
                        .background(pick_color(Color::rgba(15, 23, 42, 0.10), dark_tint(0.04))),
                )
                .child(
                    top_icon_btn(icons::undo().size(14, 14), "撤销布局改动")
                        .opacity(move || if d_undo_dis.can_undo() { 1.0 } else { 0.35 })
                        .on_click(move || {
                            if d_undo.can_undo() {
                                d_undo.undo();
                            }
                        }),
                )
                .child(
                    top_icon_btn(icons::redo().size(14, 14), "重做布局改动")
                        .opacity(move || if d_redo_dis.can_redo() { 1.0 } else { 0.35 })
                        .on_click(move || {
                            if d_redo.can_redo() {
                                d_redo.redo();
                            }
                        }),
                )
                .child(rect().grow(1))
                .child(command_pill)
                .child(rect().grow(1))
                .child(display_btn)
                .child(theme_toggle)
                .child(json_btn)
                .child(window_controls().auto_hide(true).height(pct(100))),
        )
        .child(
            rect()
                .width(pct(100))
                .height(move || px(if d_line.options().is_separate_cards() { 0.0 } else { 1.0 }))
                .background(tone(|p| p.line)),
        )
}

fn top_icon_btn(icon: impl View, tip: &'static str) -> Element {
    row()
        .size(TOP_BUTTON, TOP_BUTTON)
        .radius(6)
        .align(Align::Center)
        .justify(Justify::Center)
        .cursor(Cursor::Pointer)
        .tooltip(tip)
        .on_pointer_down(|e: &PointerEvent| e.prevent_builtin(Builtin::DRAG))
        .style(
            &Style::new()
                .color(tone(|p| p.muted))
                .hovered(|s| s.background(pick_color(Color::rgba(15, 23, 42, 0.06), dark_tint(0.038))).color(tone(|p| p.text)))
                .pressed(|s| s.background(pick_color(Color::rgba(15, 23, 42, 0.11), dark_tint(0.065))).color(tone(|p| p.text))),
        )
        .child(icon)
}

type RailTool = (&'static str, &'static str, &'static str, fn() -> Element);

/// 顶栏的高与顶栏按钮大小：按钮距顶栏上、下、右边界严格等距（(34 - 26) / 2 = 4）
const TOP_BAR: f32 = 34.0;
const TOP_BUTTON: f32 = 26.0;
const TOP_BAR_INSET: f32 = (TOP_BAR - TOP_BUTTON) / 2.0;
/// macOS 红绿灯的直径
const LIGHTS: f32 = 14.0;
/// 红绿灯离窗口左边、上边的距离：在顶栏里上下居中
const LIGHTS_INSET: f32 = (TOP_BAR - LIGHTS) / 2.0;
/// 左侧工具条的宽、里面按钮的大小：按钮四周的留白一样，都是两者之差的一半
const RAIL: f32 = 38.0;
const RAIL_BUTTON: f32 = 28.0;

/// 窄的左侧透明图标工具条：宽 38，按钮 28 居中，按钮离工具条的上、左、右边一样远。
fn build_external_drag_rail(dock: Dock, seq: Rc<Cell<u32>>) -> Element {
    let tools: [RailTool; 4] = [
        ("explorer", "explorer", "资源管理器", || icons::folder().size(15, 15)),
        ("inspector", "inspector", "检查器", || icons::sliders_horizontal().size(15, 15)),
        ("terminal", "terminal", "输出与事件日志", || icons::terminal().size(15, 15)),
        ("file:readme", "preview", "使用说明", || icons::file_code().size(15, 15)),
    ];

    let d_island = dock.clone();
    // 面板组是分开的卡片（浮岛）时右边不画分隔线
    let is_island = move || d_island.options().is_separate_cards();

    let mut rail = column()
        .width(RAIL)
        .shrink(0)
        .padding((RAIL - RAIL_BUTTON) / 2.0)
        .gap(3)
        .align(Align::Center);

    for (id, comp, title, icon_fn) in tools {
        let d_click = dock.clone();
        let d_drag = dock.clone();
        let d_active = dock.clone();
        let active = memo(move || d_active.active_panel().as_deref() == Some(id));
        let states = States::new().selected(move || active.get());

        let item = row()
            .size(RAIL_BUTTON, RAIL_BUTTON)
            .radius(7)
            .align(Align::Center)
            .justify(Justify::Center)
            .cursor(Cursor::Pointer)
            .tooltip(format!("点击聚焦或拖入工作台：{title}"))
            .style_with(
                &Style::new()
                    .color(tone(|p| p.muted))
                    .hovered(|s| s.background(pick_color(Color::rgba(15, 23, 42, 0.06), dark_tint(0.038))).color(tone(|p| p.text)))
                    .selected(|s| {
                        s.background(pick_color(Color::rgba(255, 255, 255, 0.85), dark_tint(0.048)))
                            .color(tone(|p| p.accent))
                            .shadow(Shadow::new(0.0, 1.0, 2.0, Color::rgba(15, 23, 42, 0.06)))
                    }),
                &states,
            )
            .on_click(move || {
                if d_click.has_panel(id) {
                    d_click.set_active_panel(id);
                } else {
                    d_click.add_panel(PanelState::new(id, comp, title), None);
                }
            })
            .dock_draggable(d_drag, move || Some(PanelState::new(id, comp, title)))
            .child(icon_fn());
        rail = rail.child(item);
    }

    let d_new_click = dock.clone();
    let d_new_drag = dock;
    let seq_click = seq.clone();
    let seq_drag = seq;

    let add_btn = row()
        .size(RAIL_BUTTON, RAIL_BUTTON)
        .radius(7)
        .align(Align::Center)
        .justify(Justify::Center)
        .cursor(Cursor::Pointer)
        .tooltip("拖入或点击新建空白便签")
        .style(
            &Style::new()
                .color(tone(|p| p.muted))
                .hovered(|s| s.background(pick_color(Color::rgba(15, 23, 42, 0.06), dark_tint(0.038))).color(tone(|p| p.text)))
                .pressed(|s| s.background(pick_color(Color::rgba(15, 23, 42, 0.10), dark_tint(0.062))).color(tone(|p| p.text))),
        )
        .on_click(move || {
            let n = seq_click.get();
            seq_click.set(n + 1);
            d_new_click.add_panel(PanelState::new(format!("scratch:{n}"), "editor", format!("便签 {n}.md")).param("dirty", false), None);
        })
        .dock_draggable(d_new_drag, move || {
            let n = seq_drag.get();
            seq_drag.set(n + 1);
            Some(PanelState::new(format!("scratch:{n}"), "editor", format!("便签 {n}.md")).param("dirty", false))
        })
        .child(icons::plus().size(15, 15));

    row()
        .shrink(0)
        .height(pct(100))
        .child(rail.child(rect().grow(1)).child(add_btn))
        .child(
            rect()
                .width(move || px(if is_island() { 0.0 } else { 1.0 }))
                .height(pct(100))
                .background(tone(|p| p.line)),
        )
}

fn render_custom_tab(panel: PanelHandle) -> Element {
    let p_icon = panel.clone();
    let p_title = panel.clone();
    let p_dirty = panel;
    let icon = match p_icon.component().as_str() {
        "explorer" => icons::folder().size(13, 13),
        "inspector" => icons::sliders_horizontal().size(13, 13),
        "terminal" => icons::terminal().size(13, 13),
        "preview" => icons::sparkles().size(13, 13),
        _ => icons::file_code().size(13, 13),
    };
    row()
        .gap(5)
        .align(Align::Center)
        .shrink(0)
        .child(icon.color(tone(|p| p.muted)))
        .child(text(move || p_title.title()).max_lines(1))
        .child_when(
            move || p_dirty.state().is_some_and(|s| s.param_bool("dirty") == Some(true)),
            || rect().size(6, 6).radius(3).background(tone(|p| p.accent)),
        )
}

fn render_panel_body(panel: PanelHandle, logs: Signal<Vec<String>>) -> Element {
    match panel.component().as_str() {
        "explorer" => render_explorer_panel(panel),
        "inspector" => render_inspector_panel(panel),
        "terminal" => render_terminal_panel(panel, logs),
        "preview" => render_preview_panel(panel),
        _ => render_editor_panel(panel),
    }
}

fn render_explorer_panel(panel: PanelHandle) -> Element {
    let dock = panel.dock();
    let mut list_col = column().padding(6).gap(2);

    list_col = list_col.child(
        row()
            .padding_x(8)
            .padding_y(4)
            .align(Align::Center)
            .child(text("项目文件").font_size(11.0).font_weight(600.0).color(tone(|p| p.muted)))
            .child(rect().grow(1))
            .child(text("可拖拽").font_size(10.5).color(tone(|p| p.placeholder))),
    );

    for &(id, name, _) in SAMPLE_FILES {
        let comp = if name.ends_with(".md") { "preview" } else { "editor" };
        let path_str = if name.ends_with(".rs") { format!("packages/dock/src/{name}") } else { name.to_owned() };
        let d_click = dock.clone();
        let d_drag = dock.clone();
        let d_open = dock.clone();
        let d_active = dock.clone();
        let path_click = path_str.clone();
        let path_drag = path_str;
        let is_active = memo(move || d_active.active_panel().as_deref() == Some(id));
        let states = States::new().selected(move || is_active.get());

        let file_icon = if name.ends_with(".md") {
            icons::sparkles().size(14, 14)
        } else {
            icons::file_code().size(14, 14)
        };

        let row_item = row()
            .height(28)
            .padding_x(8)
            .gap(7)
            .radius(6)
            .align(Align::Center)
            .cursor(Cursor::Pointer)
            .style_with(
                &Style::new()
                    .color(tone(|p| p.text))
                    .hovered(|s| s.background(pick_color(Color::rgba(15, 23, 42, 0.045), dark_tint(0.022))))
                    .selected(|s| s.background(tone(|p| p.accent_soft)).color(tone(|p| p.accent))),
                &states,
            )
            .on_click(move || {
                if d_click.has_panel(id) {
                    d_click.set_active_panel(id);
                } else {
                    d_click.add_panel(PanelState::new(id, comp, name).param("path", path_click.clone()), None);
                }
            })
            .dock_draggable(d_drag, move || Some(PanelState::new(id, comp, name).param("path", path_drag.clone())))
            .child(file_icon.color(move || if is_active.get() { aureole::theme::palette().accent } else { aureole::theme::palette().muted }))
            .child(text(name).font_size(12.5).max_lines(1).grow(1))
            .child_when(
                move || d_open.has_panel(id),
                || rect().size(5, 5).radius(2.5).background(tone(|p| p.accent.with_alpha(0.65))),
            );
        list_col = list_col.child(row_item);
    }

    scroll_y(list_col).grow(1).full_size(true)
}

fn render_editor_panel(panel: PanelHandle) -> Element {
    let initial = SAMPLE_FILES
        .iter()
        .find(|&&(id, _, _)| id == panel.id())
        .map(|&(_, _, body)| body.to_owned())
        .unwrap_or_else(|| format!("// {} — 在这里输入内容后拖动标签到任意组或浮出，内容与光标全程保留\n", panel.title()));

    let content = signal(initial);
    let dirty = signal(false);

    // 登记面板级关闭前守卫：有未保存修改时弹确认框，用户确认后调用 force_close
    {
        let p_guard = panel.clone();
        let _ = panel.on_before_close(move || {
            if !dirty.get_untracked() {
                return true;
            }
            let p_force = p_guard.clone();
            confirm(format!("「{}」有未保存的修改，仍要关闭吗？", p_guard.title()))
                .note("演示 on_before_close 关闭守卫：点击确定将放弃更改并关闭该面板。")
                .danger("放弃并关闭")
                .on_confirm(move || p_force.force_close())
                .show();
            false
        });
    }

    let p_change = panel.clone();
    let p_save = panel.clone();
    let p_title = panel.clone();

    column()
        .full_size(true)
        .min_height(0)
        .child(
            row()
                .height(28)
                .padding_x(12)
                .gap(8)
                .align(Align::Center)
                .child(
                    text(move || {
                        let raw = p_title
                            .state()
                            .and_then(|s| s.param_str("path").map(str::to_owned))
                            .unwrap_or_else(|| p_title.title());
                        raw.replace('/', " › ")
                    })
                    .font_size(11.5)
                    .color(tone(|p| p.muted))
                    .max_lines(1),
                )
                .child(rect().grow(1))
                .child_when(
                    move || !dirty.get(),
                    || {
                        row()
                            .gap(4)
                            .align(Align::Center)
                            .child(icons::check().size(11, 11).color(tone(|p| p.placeholder)))
                            .child(text("已保存").font_size(11.0).color(tone(|p| p.placeholder)))
                    },
                )
                .child_when(move || dirty.get(), move || {
                    let p_save = p_save.clone();
                    row()
                        .height(20)
                        .padding_x(8)
                        .gap(4)
                        .radius(5)
                        .align(Align::Center)
                        .cursor(Cursor::Pointer)
                        .style(
                            &Style::new()
                                .background(tone(|p| p.accent))
                                .color(tone(|p| p.on_accent))
                                .hovered(|s| s.background(tone(|p| p.accent_hover))),
                        )
                        .on_click(move || {
                            dirty.set(false);
                            p_save.set_param("dirty", false);
                            toast(format!("已保存 {}", p_save.title()));
                        })
                        .child(text("保存更改").font_size(11.0).font_weight(500.0))
                }),
        )
        .child(
            rect()
                .height(1)
                .width(pct(100))
                .background(pick_color(Color::rgba(15, 23, 42, 0.055), Color::hex(0x2b2b2b))),
        )
        .child(
            text_area(content)
                .grow(1)
                .full_size(true)
                .border_width(0)
                .radius(0)
                .padding(12)
                .font_family("SF Mono, Menlo, Consolas, DejaVu Sans Mono")
                .font_size(12.5)
                .line_height(1.55)
                .background(Color::TRANSPARENT)
                .on_change(move |_: &ChangeEvent<String>| {
                    if !dirty.get_untracked() {
                        dirty.set(true);
                        p_change.set_param("dirty", true);
                    }
                }),
        )
}

fn render_preview_panel(panel: PanelHandle) -> Element {
    let source = SAMPLE_FILES
        .iter()
        .find(|&&(id, _, _)| id == panel.id())
        .map(|&(_, _, body)| body)
        .unwrap_or("# 文档预览");
    scroll_y(column().padding(16).child(markdown(source))).grow(1).full_size(true)
}

fn render_inspector_panel(panel: PanelHandle) -> Element {
    let dock = panel.dock();
    let d1 = dock.clone();
    let d2 = dock.clone();
    let d3 = dock.clone();
    let d4 = dock.clone();
    let d5 = dock.clone();
    let d_float = dock.clone();
    let d_pop = dock.clone();
    let d_split = dock.clone();

    let kv_row = |label: &'static str, value: Element| {
        row()
            .height(26)
            .align(Align::Center)
            .child(text(label).font_size(12.0).color(tone(|p| p.muted)).grow(1))
            .child(value)
    };

    let quick_btn = |icon: Element, label: &'static str, on_click: Box<dyn Fn()>| {
        column()
            .grow(1)
            .padding_y(8)
            .gap(4)
            .radius(7)
            .align(Align::Center)
            .justify(Justify::Center)
            .cursor(Cursor::Pointer)
            .style(
                &Style::new()
                    .background(pick_color(Color::hex(0xf4f6fa), Color::hex(0x262626)))
                    .border(1.0, pick_color(Color::rgba(15, 23, 42, 0.06), Color::hex(0x323232)))
                    .color(tone(|p| p.text))
                    .hovered(|s| {
                        s.background(tone(|p| p.accent_soft))
                            .border_color(tone(|p| p.accent.with_alpha(0.32)))
                            .color(tone(|p| p.accent))
                    }),
            )
            .on_click(on_click)
            .child(icon)
            .child(text(label).font_size(11.0).font_weight(500.0))
    };

    scroll_y(
        column()
            .padding(12)
            .gap(12)
            .child(
                column()
                    .gap(2)
                    .child(text("活动面板").font_size(11.0).font_weight(600.0).color(tone(|p| p.muted)).padding_bottom(4))
                    .child(kv_row(
                        "标识",
                        text(move || d1.active_panel().unwrap_or_else(|| "无".into()))
                            .font_size(12.0)
                            .font_weight(500.0)
                            .color(tone(|p| p.text)),
                    ))
                    .child(kv_row(
                        "所属组",
                        text(move || d2.active_group().unwrap_or_else(|| "无".into()))
                            .font_size(12.0)
                            .color(tone(|p| p.text)),
                    ))
                    .child(kv_row(
                        "位置",
                        row()
                            .height(20)
                            .padding_x(7)
                            .radius(5)
                            .align(Align::Center)
                            .background(tone(|p| p.accent_soft))
                            .child(
                                text(move || {
                                    d3.active_panel()
                                        .and_then(|id| d3.panel(&id))
                                        .and_then(|p| p.location())
                                        .map(|loc| match loc {
                                            GroupLocation::Grid => "主网格",
                                            GroupLocation::Floating => "浮动窗",
                                            GroupLocation::Popout => "独立窗",
                                        })
                                        .unwrap_or("-")
                                })
                                .font_size(11.0)
                                .font_weight(500.0)
                                .color(tone(|p| p.accent)),
                            ),
                    ))
                    .child(kv_row(
                        "内容尺寸",
                        text(move || {
                            let s = d4.active_panel().map(|id| d4.panel_size(&id)).unwrap_or(DockSize::ZERO);
                            format!("{:.0} × {:.0}", s.width, s.height)
                        })
                        .font_size(12.0)
                        .color(tone(|p| p.text)),
                    ))
                    .child(kv_row(
                        "面板总数",
                        text(move || format!("{}", d5.panel_ids().len()))
                            .font_size(12.0)
                            .color(tone(|p| p.text)),
                    )),
            )
            .child(
                rect()
                    .height(1)
                    .width(pct(100))
                    .background(pick_color(Color::rgba(15, 23, 42, 0.06), Color::hex(0x2b2b2b))),
            )
            .child(
                column()
                    .gap(8)
                    .child(text("快捷布局").font_size(11.0).font_weight(600.0).color(tone(|p| p.muted)))
                    .child(
                        row()
                            .gap(6)
                            .child(quick_btn(
                                icons::picture_in_picture_2().size(15, 15),
                                "浮出",
                                Box::new(move || {
                                    if let Some(id) = d_float.active_panel() {
                                        d_float.float_panel(&id, None);
                                    }
                                }),
                            ))
                            .child(quick_btn(
                                icons::external_link().size(15, 15),
                                "独立窗",
                                Box::new(move || {
                                    if let Some(id) = d_pop.active_panel() {
                                        d_pop.popout_panel(&id, None);
                                    }
                                }),
                            ))
                            .child(quick_btn(
                                icons::columns_2().size(15, 15),
                                "拆分",
                                Box::new(move || {
                                    if let Some(id) = d_split.active_panel()
                                        && let Some(p) = d_split.panel(&id)
                                    {
                                        p.split_right();
                                    }
                                }),
                            )),
                    ),
            ),
    )
    .grow(1)
    .full_size(true)
}

fn render_terminal_panel(_panel: PanelHandle, logs: Signal<Vec<String>>) -> Element {
    scroll_y(
        column().padding(10).gap(4).each(
            move || logs.get().into_iter().enumerate().collect::<Vec<_>>(),
            |(i, _)| *i,
            |(_, line)| render_log_line(line),
        ),
    )
    .grow(1)
    .full_size(true)
}

fn render_log_line(line: String) -> Element {
    if let Some(rest) = line.strip_prefix('[')
        && let Some((badge, body)) = rest.split_once(']')
    {
        let (bg, fg) = match badge {
            "启动" | "外观" => (Color::rgba(47, 111, 237, 0.12), Color::hex(0x2f6fed)),
            "新增" => (Color::rgba(22, 163, 74, 0.12), Color::hex(0x16a34a)),
            "关闭" => (Color::rgba(217, 119, 6, 0.13), Color::hex(0xd97706)),
            "移动" => (Color::rgba(124, 58, 237, 0.12), Color::hex(0x7c3aed)),
            "工作区" => (Color::rgba(19, 138, 132, 0.12), Color::hex(0x138a84)),
            _ => (Color::rgba(100, 116, 139, 0.12), Color::hex(0x64748b)),
        };
        return row()
            .gap(7)
            .align(Align::Center)
            .child(
                row()
                    .height(18)
                    .padding_x(5)
                    .radius(4)
                    .shrink(0)
                    .align(Align::Center)
                    .background(bg)
                    .child(text(badge.to_owned()).font_size(10.5).font_weight(500.0).color(fg)),
            )
            .child(text(body.trim_start().to_owned()).font_size(12.0).color(tone(|p| p.muted)));
    }
    text(line).font_size(12.0).color(tone(|p| p.muted))
}
