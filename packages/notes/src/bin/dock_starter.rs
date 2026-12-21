//! 停靠布局零样式起手示例：使用系统原生标题栏，**一行自定义视觉样式都没写**，
//! 直接展示 `aureole-dock` 裸默认与搭配 `aureole-theme`（`Look`）的开箱即用效果。
//!
//! ```bash
//! cd packages && cargo run --release -p aureole-notes --bin dock_starter
//! ```

use std::cell::Cell;
use std::rc::Rc;

use aureole::prelude::*;
use aureole_dock::prelude::*;
use aureole_kit::prelude::*;
use aureole_theme::{Corners, Look, Size};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ThemeMode {
    Raw,
    Floating,
    Clear,
    Tinted,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DockPreset {
    Islands,
    Hairline,
    Attached,
}

impl DockPreset {
    fn options(self) -> DockOptions {
        match self {
            Self::Islands => DockOptions::new(),
            Self::Hairline => DockOptions::hairline(),
            Self::Attached => DockOptions::attached(),
        }
    }
}

const INTRO_MD: &str = "\
# `aureole-dock` 零样式开箱体验

本窗口使用**系统原生标题栏**，没有自定义顶栏、没有手写左侧活动栏、没有手写背景色/边框/圆角/投影，也没有传自定义 `.tab_view(..)`。

你看到的每一块面板卡片、标签栏、拖放预览、分隔条、浮窗与独立弹出窗，全部是开发者直接写 `dock_view(dock, render_panel)` 得到的开箱即用状态。

## 可以直接动手试

- **拖放重组**：拖动任意标签页到边缘、面板中心或拖出窗口外变成浮窗/独立窗；
- **右侧「开箱控制」**：一键对比 **裸默认（不套 `Look`）** 与 **`Look::floating / clear / tinted`**，以及三套停靠预设、四种标签形态（胶囊/下划线/连接/弧角）、四向标签栏、圆角弧度与浅深色；
- **底部状态栏**：显示当前活动面板、面板数量与锁定状态。
";

fn initial_layout() -> LayoutState {
    let mut layout = LayoutState::empty();
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("nav", "nav", "项目导航").min_width(170.0).max_width(320.0).keeps_size(true).closable(false),
        None,
    );
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("intro", "intro", "开箱说明"),
        Some(DockPlacement::beside_panel("nav", Side::Right).share(0.78)),
    );
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("draft", "draft", "草稿笔记"),
        Some(DockPlacement::within_panel("intro")),
    );
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("readme", "readme", "README.md"),
        Some(DockPlacement::within_panel("intro")),
    );
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("controls", "controls", "开箱控制").min_width(250.0).keeps_size(true),
        Some(DockPlacement::beside_panel("intro", Side::Right).share(0.32)),
    );
    layout = aureole_dock::ops::add_panel(
        &layout,
        PanelState::new("log", "log", "事件日志").min_height(110.0).max_height(280.0).keeps_size(true),
        Some(DockPlacement::beside_panel("intro", Side::Bottom).share(0.28)),
    );
    layout = aureole_dock::ops::set_active_panel(&layout, "intro");
    layout
}

fn apply_theme_choice(mode: ThemeMode, corners: Corners, size: Size) {
    match mode {
        ThemeMode::Raw => {
            let control_height = match size {
                Size::Small => 26.0,
                Size::Large => 34.0,
                _ => 30.0,
            };
            let font_size = match size {
                Size::Small => 13.0,
                Size::Large => 15.0,
                _ => 14.0,
            };
            let [radius, panel_radius] = match corners {
                Corners::None => [0.0, 0.0],
                Corners::Small => [4.0, 8.0],
                Corners::Large => [8.0, 12.0],
                Corners::Pill => [control_height / 2.0, 16.0],
                _ => [6.0, 10.0],
            };
            aureole::theme::set_theme(Theme::new().metrics(|m| {
                m.control_height = control_height;
                m.font_size = font_size;
                m.small_font_size = font_size - 2.0;
                m.radius = radius;
                m.panel_radius = panel_radius;
            }));
        }
        ThemeMode::Floating => aureole::theme::set_theme(Look::floating().corners(corners).size(size)),
        ThemeMode::Clear => aureole::theme::set_theme(Look::clear().corners(corners).size(size)),
        ThemeMode::Tinted => aureole::theme::set_theme(Look::tinted().corners(corners).size(size)),
    }
}

fn main() {
    App::new(build_app)
        .title("Aureole 停靠布局 · 原生开箱示例")
        .theme(Look::floating())
        .size(1160, 720)
        .run();
}

fn build_app() -> Element {
    let theme_mode = signal(ThemeMode::Floating);
    let corners = signal(Corners::Large);
    let size = signal(Size::Medium);
    let appearance_mode = signal("system");
    let preset = signal(DockPreset::Islands);
    let tab_style = signal(TabStyle::Pill);
    let tab_pos = signal(TabPosition::Top);
    let locked = signal(false);
    let draft = signal(String::from("在这里随意输入内容，或者把本标签拖到右侧/下方拆分成双栏，状态都会原样保留。"));
    let seq = Rc::new(Cell::new(1u32));
    let logs = signal(vec![String::from("[启动] 原生标题栏 + 零自定义样式停靠工作台已就绪")]);

    let push_log = move |msg: String| {
        logs.update(|list| {
            list.push(msg);
            if list.len() > 60 {
                let drop = list.len() - 60;
                list.drain(0..drop);
            }
        });
    };

    let dock = Dock::with_layout(initial_layout(), DockOptions::new());
    let _ = dock.on_add(move |p| push_log(format!("[新增] {} ({})", p.title, p.id)));
    let _ = dock.on_remove(move |p| push_log(format!("[关闭] {} ({})", p.title, p.id)));
    let _ = dock.on_move(move |m| push_log(format!("[移动] {} -> {:?}", m.panel, m.to_location)));
    let _ = dock.on_activate(move |id| {
        if let Some(id) = id {
            push_log(format!("[切换] 活动面板：{id}"));
        }
    });

    let dock_view_ref = dock.clone();
    let dock_footer_active = dock.clone();
    let dock_footer_count = dock.clone();
    let dock_footer_lock = dock.clone();

    let render_panel = move |panel: PanelHandle| match panel.component().as_str() {
        "nav" => {
            let items = [("intro", "开箱说明"), ("draft", "草稿笔记"), ("readme", "README.md"), ("controls", "开箱控制"), ("log", "事件日志")];
            let d = panel.dock();
            page("项目导航")
                .note("点击聚焦对应面板")
                .child(list(
                    move || items.to_vec(),
                    |(id, _)| *id,
                    move |(id, title)| {
                        let d = d.clone();
                        list_row(title).leading(icons::file_text()).on_click(move || {
                            if let Some(p) = d.panel(id) {
                                p.activate();
                            } else {
                                toast("该面板已关闭，可在右侧点击重置布局恢复");
                            }
                        })
                    },
                ))
                .build()
        }
        "intro" => page("开箱说明").child(markdown(INTRO_MD)).build(),
        "draft" => page("草稿笔记")
            .note("拖拽、拆栏或浮出本标签页时，输入内容不会丢失")
            .child(field("正文", draft).control(text_area))
            .build(),
        "readme" => page("README.md")
            .note("三标签同组便于体验弧角标签形态与相邻非活动标签之间的细竖线")
            .child(body("点击上方三个标签切换焦点，或将「标签形态」切到「弧角」，观察外翻凹弧角与智能竖线分隔效果。"))
            .build(),
        "controls" => {
            let d_preset = panel.dock();
            let d_style = panel.dock();
            let d_pos = panel.dock();
            let d_lock = panel.dock();
            let d_add = panel.dock();
            let d_float = panel.dock();
            let d_undo = panel.dock();
            let d_redo = panel.dock();
            let d_reset = panel.dock();
            let seq_add = Rc::clone(&seq);

            page("开箱控制")
                .note("实时切换主题与停靠选项")
                .child(
                    group("外观包对比")
                        .row(
                            field("主题", theme_mode)
                                .note("「裸默认」完全不装 aureole-theme")
                                .control(
                                    |v| select(
                                        v,
                                        [
                                            (ThemeMode::Raw, "裸默认（Theme::new）"),
                                            (ThemeMode::Floating, "Look::floating（浮起）"),
                                            (ThemeMode::Clear, "Look::clear（通透）"),
                                            (ThemeMode::Tinted, "Look::tinted（淡彩）"),
                                        ],
                                    )
                                    .on_change(move |m: ThemeMode| apply_theme_choice(m, corners.get_untracked(), size.get_untracked())),
                                ),
                        )
                        .row(
                            field("浅深色", appearance_mode).control(
                                |v| segmented(v, [("system", "自动"), ("light", "浅色"), ("dark", "深色")]).on_change(|m: &str| {
                                    aureole::set_appearance_mode(match m {
                                        "light" => AppearanceMode::Light,
                                        "dark" => AppearanceMode::Dark,
                                        _ => AppearanceMode::System,
                                    });
                                }),
                            ),
                        )
                        .row(
                            field("圆角", corners).control(
                                |v| segmented(
                                    v,
                                    [
                                        (Corners::None, "关闭"),
                                        (Corners::Small, "小"),
                                        (Corners::Medium, "中"),
                                        (Corners::Large, "大"),
                                        (Corners::Pill, "胶囊"),
                                    ],
                                )
                                .on_change(move |c: Corners| {
                                    apply_theme_choice(theme_mode.get_untracked(), c, size.get_untracked());
                                }),
                            ),
                        )
                        .row(
                            field("大小", size).control(
                                |v| segmented(v, [(Size::Small, "小"), (Size::Medium, "适中"), (Size::Large, "大")]).on_change(move |s: Size| {
                                    apply_theme_choice(theme_mode.get_untracked(), corners.get_untracked(), s);
                                }),
                            ),
                        ),
                )
                .child(
                    group("停靠预设与标签")
                        .row(
                            field("停靠预设", preset).control(
                                |v| select(
                                    v,
                                    [
                                        (DockPreset::Islands, "Islands（浮岛）"),
                                        (DockPreset::Hairline, "Hairline（细线）"),
                                        (DockPreset::Attached, "Attached（连接）"),
                                    ],
                                )
                                .on_change(move |p: DockPreset| {
                                    let next = p.options();
                                    tab_style.set(next.tab_style);
                                    d_preset.update_options(|o| {
                                        o.limits = next.limits;
                                        o.group_radius = next.group_radius;
                                        o.group_border_width = next.group_border_width;
                                        o.tab_style = next.tab_style;
                                    });
                                }),
                            ),
                        )
                        .row(
                            field("标签形态", tab_style).control(
                                |v| segmented(
                                    v,
                                    [
                                        (TabStyle::Pill, "胶囊"),
                                        (TabStyle::Underline, "下划线"),
                                        (TabStyle::Attached, "连接"),
                                        (TabStyle::Curved, "弧角"),
                                    ],
                                )
                                .on_change(move |ts: TabStyle| {
                                    d_style.update_options(|o| o.tab_style = ts);
                                }),
                            ),
                        )
                        .row(
                            field("标签栏位置", tab_pos).control(
                                |v| segmented(v, [(TabPosition::Top, "上"), (TabPosition::Bottom, "下"), (TabPosition::Left, "左"), (TabPosition::Right, "右")]).on_change(
                                    move |tp: TabPosition| {
                                        d_pos.update_options(|o| o.tab_position = tp);
                                    },
                                ),
                            ),
                        )
                        .row(
                            setting("锁定布局").note("禁用拖拽、拆分与关闭，保留切标签和内容操作").control(
                                switch(locked).on_change(move |on: bool| {
                                    d_lock.set_locked(on);
                                }),
                            ),
                        ),
                )
                .child(
                    group("快捷操作").row(
                        row()
                            .wrap(true)
                            .gap(8)
                            .child(button("新增面板").primary().on_click(move || {
                                let n = seq_add.get();
                                seq_add.set(n + 1);
                                let id = format!("extra-{n}");
                                d_add.add_panel(PanelState::new(id, "extra", format!("新面板 #{n}")), None);
                            }))
                            .child(button("浮出当前").on_click(move || {
                                if let Some(id) = d_float.active_panel() {
                                    d_float.float_panel(&id, None);
                                }
                            }))
                            .child(button("撤销").on_click(move || {
                                d_undo.undo();
                            }))
                            .child(button("重做").on_click(move || {
                                d_redo.redo();
                            }))
                            .child(button("重置布局").on_click(move || {
                                d_reset.set_layout(initial_layout());
                                toast("已恢复默认布局");
                            })),
                    ),
                )
                .build()
        }
        "log" => page("事件日志")
            .action(button("清空").on_click(move || logs.set(Vec::new())))
            .child(list(move || logs.get().into_iter().enumerate().collect::<Vec<_>>(), |(i, _)| *i, |(_, line)| list_row(line)))
            .build(),
        _ => page(panel.title()).note("通过「新增面板」动态创建的面板").child(body("可以随意拖动本标签与其他面板合并、拆分，或者拖出变成独立浮窗。")).build(),
    };

    let dock_footer_lock_dot = dock_footer_lock.clone();
    let footer = status_bar()
        .leading(status_item(move || {
            dock_footer_active.active_panel().and_then(|id| dock_footer_active.panel(&id).map(|p| p.title())).unwrap_or_else(|| "无活动面板".to_owned())
        }))
        .leading_separator()
        .leading(status_item(move || if dock_footer_lock.is_locked() { "已锁定" } else { "可调整" }).dot(move || if dock_footer_lock_dot.is_locked() { Tone::Warning } else { Tone::Success }))
        .trailing(status_item(move || format!("{} 个面板", dock_footer_count.panel_ids().len())));

    host(
        column()
            .grow(1)
            .min_width(0)
            .min_height(0)
            .child(column().grow(1).min_width(0).min_height(0).child_keyed(move || (theme_mode.get(), corners.get(), size.get()), move |_| {
                dock_view(dock_view_ref.clone(), render_panel.clone())
            }))
            .child(footer),
    )
}
