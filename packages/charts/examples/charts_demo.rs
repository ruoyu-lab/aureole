//! 官方数据图表包（`aureole-charts`）2D 与 3D 示例。
//!
//! 纯 2D 模式（不开启三维与 GPU 视口特性）：
//! ```bash
//! cd packages && cargo run --release -p aureole-charts --example charts_demo
//! ```
//!
//! 2D + 3D 全量合并模式（同屏混排 + 全部 8 种 3D 图型）：
//! ```bash
//! cd packages && cargo run --release -p aureole-charts --features 3d --example charts_demo
//! ```

use std::cell::Cell;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::{set_theme, tone};
use aureole::{Appearance, AppearanceMode, every, ms, set_appearance_mode, signal};
use aureole_charts::format_precise_number;
use aureole_charts::prelude::*;
use aureole_kit::icons;
use aureole_kit::prelude::*;
use aureole_theme::{Corners, Look, Size};

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageId {
    Overview,
    Lines,
    Bars,
    ScatterPie,
    FinanceStats,
    Advanced,
    HierarchyFlow,
    BigDataSync,
    #[cfg(feature = "3d")]
    ThreeDCore,
    #[cfg(feature = "3d")]
    ThreeDShowcase,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LookPreset {
    Floating,
    Clear,
    Tinted,
    Raw,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccentChoice {
    Blue,
    Teal,
    Violet,
    Ink,
}

impl AccentChoice {
    fn color(self) -> Color {
        match self {
            Self::Blue => Look::BLUE,
            Self::Teal => Look::TEAL,
            Self::Violet => Look::VIOLET,
            Self::Ink => Look::INK,
        }
    }
}

fn apply_look(preset: LookPreset, accent: AccentChoice, corners: Corners, size: Size) {
    match preset {
        LookPreset::Raw => {
            let h = match size {
                Size::Small => 26.0,
                Size::Large => 34.0,
                _ => 30.0,
            };
            let f = match size {
                Size::Small => 13.0,
                Size::Large => 15.0,
                _ => 14.0,
            };
            let [r, pr] = match corners {
                Corners::Small => [4.0, 8.0],
                Corners::Large => [8.0, 12.0],
                Corners::Pill => [h * 0.5, 16.0],
                _ => [6.0, 10.0],
            };
            set_theme(Theme::new().accent(accent.color()).metrics(|m| {
                m.control_height = h;
                m.font_size = f;
                m.small_font_size = f - 2.0;
                m.radius = r;
                m.panel_radius = pr;
            }));
        }
        LookPreset::Floating => set_theme(Look::floating().accent(accent.color()).corners(corners).size(size)),
        LookPreset::Clear => set_theme(Look::clear().accent(accent.color()).corners(corners).size(size)),
        LookPreset::Tinted => set_theme(Look::tinted().accent(accent.color()).corners(corners).size(size)),
    }
}

fn chart_card(content: impl View) -> Element {
    let m = aureole::theme::metrics();
    let r = if m.panel_radius > 0.0 { m.panel_radius.min(12.0) } else { 0.0 };
    column()
        .padding(16)
        .radius(r)
        .background(tone(|p| p.surface))
        .grow(1)
        .min_width(0)
        .child(content)
}

fn kpi_spark_card(title: &'static str, base_value: &'static str, delta: &'static str, kind: SparklineKind, data: Vec<f64>, positive: bool) -> Element {
    let hovered = signal(None::<(usize, f64)>);
    let m = aureole::theme::metrics();
    let r = if m.panel_radius > 0.0 { m.panel_radius.min(12.0) } else { 0.0 };
    let delta_col = if positive { tone(|p| p.success) } else { tone(|p| p.danger) };

    column()
        .padding(14)
        .gap(8)
        .radius(r)
        .background(tone(|p| p.surface))
        .grow(1)
        .min_width(170)
        .child(
            row()
                .width(pct(100))
                .justify(Justify::SpaceBetween)
                .align(Align::Center)
                .child(text(title).font_size(12.0).color(tone(|p| p.muted)))
                .child(text(delta).font_size(11.0).font_weight(600.0).color(delta_col)),
        )
        .child(
            row()
                .width(pct(100))
                .justify(Justify::SpaceBetween)
                .align(Align::End)
                .gap(8)
                .child(
                    text(move || match hovered.get() {
                        Some((_, v)) => format_precise_number(v),
                        None => base_value.to_owned(),
                    })
                    .font_size(20.0)
                    .font_weight(700.0)
                    .color(tone(|p| p.text))
                    .max_lines(1),
                )
                .child(
                    sparkline(data)
                        .kind(kind)
                        .size(104, 34)
                        .on_hover(move |h| hovered.set(h)),
                ),
        )
}

fn generate_big_series(count: usize, base_ts: f64, phase: f64, scale: f64, offset: f64) -> Vec<DataPoint> {
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let t = i as f64;
        let wave = (t * 0.0018 + phase).sin() * 24.0
            + (t * 0.0095 + phase * 1.7).cos() * 11.0
            + (t * 0.047).sin() * 4.5
            + ((i % 7919) as f64 / 7919.0 - 0.5) * 3.0;
        // 制造少量明显尖峰，验证 LTTB 降采样保峰效果
        let spike = if i % 13_500 == 4200 { 28.0 } else if i % 19_000 == 8100 { -22.0 } else { 0.0 };
        out.push(DataPoint::new(base_ts + t * 5.0, offset + (wave + spike) * scale));
    }
    out
}

fn generate_kline_data(count: usize) -> (Vec<String>, Vec<OhlcPoint>, Vec<DataPoint>) {
    let mut labels = Vec::with_capacity(count);
    let mut ohlc = Vec::with_capacity(count);
    let mut volume = Vec::with_capacity(count);
    let mut price = 148.0_f64;
    for i in 0..count {
        let t = i as f64;
        let month = 9 + (i / 22);
        let day = 1 + (i % 22);
        labels.push(format!("{month:02}-{day:02}"));
        let open = price;
        let drift = (t * 0.27).sin() * 4.2 + (t * 0.63).cos() * 2.6 + (if i > 26 { 0.85 } else { -0.25 });
        let close = (open + drift).max(96.0);
        let spread = 1.6 + ((t * 1.13).sin().abs()) * 3.8;
        let high = open.max(close) + spread * 0.85;
        let low = (open.min(close) - spread * 0.72).max(90.0);
        let vol = 280.0 + drift.abs() * 58.0 + ((t * 0.85).cos().abs()) * 190.0;
        ohlc.push(OhlcPoint::new(t, open, high, low, close));
        volume.push(DataPoint::new(t, vol));
        price = close;
    }
    (labels, ohlc, volume)
}

fn main() {
    App::new(build_app)
        .title("Aureole 图表示例")
        .theme(Look::floating())
        .window(shell_window)
        .size(1240, 800)
        .run();
}

fn build_app() -> Element {
    let nav = signal(PageId::Overview);
    let preset = signal(LookPreset::Floating);
    let accent = signal(AccentChoice::Blue);
    let corners = signal(Corners::Large);
    let size = signal(Size::Medium);
    let dark_mode = signal(appearance() == Appearance::Dark);

    // 实时流式数据状态（折线页可开关；预填充 60 个样本让开启推送后直接以 120Hz 平滑左移滚动）
    let streaming = signal(false);
    let stream_tick = Rc::new(Cell::new(60u64));
    let stream_data = signal((0..60).map(|i| {
        let t = i as f64;
        DataPoint::new(1_733_500_000.0 + t * 2.0, 54.0 + (t * 0.42).sin() * 20.0 + (t * 0.19).cos() * 8.0)
    }).collect::<Vec<_>>());
    let stream_data_2 = signal((0..60).map(|i| {
        let t = i as f64;
        DataPoint::new(1_733_500_000.0 + t * 2.0, 34.0 + (t * 0.33 + 1.1).cos() * 13.0 + (t * 0.11).sin() * 5.0)
    }).collect::<Vec<_>>());

    let tick_ref = Rc::clone(&stream_tick);
    let _stream_guard = every(ms(160), move || {
        if !streaming.get_untracked() {
            return;
        }
        let n = tick_ref.get();
        tick_ref.set(n + 1);
        let t = n as f64;
        let ts = 1_733_500_000.0 + t * 2.0;
        let v1 = 54.0 + (t * 0.42).sin() * 20.0 + (t * 0.19).cos() * 8.0;
        let v2 = 34.0 + (t * 0.33 + 1.1).cos() * 13.0 + (t * 0.11).sin() * 5.0;
        stream_data.update(|list| {
            list.push(DataPoint::new(ts, v1));
            if list.len() > 60 {
                list.remove(0);
            }
        });
        stream_data_2.update(|list| {
            list.push(DataPoint::new(ts, v2));
            if list.len() > 60 {
                list.remove(0);
            }
        });
    })
    .guard();

    // 预先生成 100,000 点大数据时序，供大数据与多图联动页直接使用
    let big_cpu = Rc::new(generate_big_series(100_000, 1_733_000_000.0, 0.2, 1.0, 54.0));
    let big_mem = Rc::new(generate_big_series(100_000, 1_733_000_000.0, 1.9, 0.75, 42.0));
    let big_latency = Rc::new(generate_big_series(100_000, 1_733_000_000.0, 0.8, 0.9, 28.0));

    let theme_panel = move |_: PopoverHandle| {
        column()
            .padding(12)
            .gap(10)
            .width(280)
            .child(
                field("外观预设", preset).control(
                    |v| segmented(
                        v,
                        [(LookPreset::Floating, "浮起"), (LookPreset::Clear, "通透"), (LookPreset::Tinted, "淡彩"), (LookPreset::Raw, "裸默认")],
                    )
                    .on_change(move |p: LookPreset| apply_look(p, accent.get_untracked(), corners.get_untracked(), size.get_untracked())),
                ),
            )
            .child(
                field("强调色（联动主系列色）", accent).control(
                    |v| segmented(
                        v,
                        [(AccentChoice::Blue, "蓝"), (AccentChoice::Teal, "青碧"), (AccentChoice::Violet, "紫"), (AccentChoice::Ink, "墨")],
                    )
                    .on_change(move |a: AccentChoice| apply_look(preset.get_untracked(), a, corners.get_untracked(), size.get_untracked())),
                ),
            )
            .child(
                field("圆角（联动柱头/浮卡）", corners).control(
                    |v| segmented(
                        v,
                        [(Corners::Small, "小"), (Corners::Medium, "中"), (Corners::Large, "大"), (Corners::Pill, "胶囊")],
                    )
                    .on_change(move |c: Corners| apply_look(preset.get_untracked(), accent.get_untracked(), c, size.get_untracked())),
                ),
            )
            .child(
                field("疏密大小", size).control(
                    |v| segmented(v, [(Size::Small, "小"), (Size::Medium, "适中"), (Size::Large, "大")]).on_change(move |s: Size| {
                        apply_look(preset.get_untracked(), accent.get_untracked(), corners.get_untracked(), s);
                    }),
                ),
            )
    };

    let build_page = move |id: PageId| {
        let big_cpu = Rc::clone(&big_cpu);
        let big_mem = Rc::clone(&big_mem);
        let big_latency = Rc::clone(&big_latency);

        match id {
            PageId::Overview => {
                let p = page("图表总览")
                    .note("迷你趋势图、双 Y 轴柱线组合图、环形分布图与 2D/3D 同屏混排，实时响应外观包的强调色、浅深色与圆角")
                    .child(
                        row()
                            .width(pct(100))
                            .gap(12)
                            .wrap(true)
                            .child(kpi_spark_card("日活跃用户", "48,920", "+12.4%", SparklineKind::Area, vec![31200.0, 34100.0, 33600.0, 38900.0, 41200.0, 44500.0, 43900.0, 46800.0, 48920.0], true))
                            .child(kpi_spark_card("平均帧耗时", "6.2 ms", "-18.1%", SparklineKind::Line, vec![9.8, 9.1, 8.6, 8.2, 7.9, 7.1, 6.8, 6.5, 6.2], true))
                            .child(kpi_spark_card("接口请求量", "1.42M", "+8.7%", SparklineKind::Bar, vec![920.0, 1080.0, 1010.0, 1190.0, 1280.0, 1240.0, 1360.0, 1390.0, 1420.0], true))
                            .child(kpi_spark_card("异常告警率", "0.38%", "+0.06%", SparklineKind::Area, vec![0.24, 0.28, 0.25, 0.31, 0.29, 0.35, 0.33, 0.36, 0.38], false)),
                    )
                    .child(
                        row()
                            .width(pct(100))
                            .gap(12)
                            .wrap(true)
                            .child(
                                chart_card(
                                    chart([
                                        Series::bar("月度营收", [320.0, 410.0, 388.0, 495.0, 560.0, 620.0, 590.0, 680.0]).unit(" 万"),
                                        Series::bar("运营成本", [190.0, 225.0, 218.0, 260.0, 290.0, 315.0, 302.0, 335.0]).unit(" 万"),
                                        Series::line_values("毛利率", [40.6, 45.1, 43.8, 47.5, 48.2, 49.2, 48.8, 50.7])
                                            .curve(CurveStyle::Smooth)
                                            .show_points(true)
                                            .y_axis(YAxisSlot::Right)
                                            .unit("%"),
                                    ])
                                    .title("营收与毛利率双轴组合图")
                                    .subtitle("柱状（左轴）+ 平滑折线（右轴）+ 目标警戒线与区间")
                                    .x_axis(AxisOptions::category(["1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月"]))
                                    .y_axis(AxisOptions::number().title("金额（万）").include_zero(true))
                                    .y_axis_right(AxisOptions::number().title("毛利率").range(20.0, 65.0).formatter(|v| format!("{v:.0}%")))
                                    .mark_line(MarkLine::horizontal(500.0).label("营收目标 500万"))
                                    .mark_area(MarkArea::horizontal(46.0, 54.0).right_axis().label("理想毛利区"))
                                    .height(320),
                                )
                                .min_width(460),
                            )
                            .child(
                                chart_card(
                                    donut_chart([
                                        PieSlice::new("桌面客户端", 4420.0).unit(" 人"),
                                        PieSlice::new("命令行工具", 2680.0).unit(" 人"),
                                        PieSlice::new("工作台插件", 1940.0).unit(" 人"),
                                        PieSlice::new("自动化脚本", 1210.0).unit(" 人"),
                                        PieSlice::new("其他入口", 640.0).unit(" 人"),
                                    ])
                                    .title("用户渠道分布")
                                    .subtitle("圆角扇区 + 防撞引导线 + 中心交互指标")
                                    .center_label("总活跃人数")
                                    .height(320),
                                )
                                .min_width(340),
                            ),
                    );
                #[cfg(feature = "3d")]
                let p = p.child(build_overview_hybrid_row());
                p.build()
            }

            PageId::Lines => {
                let area_stack_mode = signal(0usize);
                page("折线与面积图")
                    .note("单调三次样条严格无过冲、阶梯线、缺失值断点、堆叠/百分比堆叠面积与实时流式推送")
                    .child(chart_card(
                        column()
                            .gap(10)
                            .child(
                                row()
                                    .width(pct(100))
                                    .justify(Justify::SpaceBetween)
                                    .align(Align::Center)
                                    .child(text("实时监控流式曲线（每 160ms 推送新样本）").font_size(13.0).font_weight(600.0))
                                    .child(setting("开启实时推送").control(switch(streaming))),
                            )
                            .child(
                                chart(move || {
                                    vec![
                                        Series::area("吞吐率", stream_data.get()).curve(CurveStyle::Smooth).unit(" req/s"),
                                        Series::line("队列深度", stream_data_2.get()).curve(CurveStyle::Smooth).dashed(5.0, 3.0).unit(" 条"),
                                    ]
                                })
                                .x_axis(AxisOptions::time())
                                .y_axis(AxisOptions::number().range(0.0, 100.0))
                                .height(240),
                            ),
                    ))
                    .child(
                        row()
                            .width(pct(100))
                            .gap(12)
                            .wrap(true)
                            .child(
                                chart_card(
                                    chart([
                                        Series::line(
                                            "单调平滑（无过冲）",
                                            [
                                                DataPoint::new(0.0, 10.0),
                                                DataPoint::new(1.0, 10.0),
                                                DataPoint::new(2.0, 82.0),
                                                DataPoint::new(3.0, 82.0),
                                                DataPoint::gap(4.0),
                                                DataPoint::new(5.0, 26.0),
                                                DataPoint::new(6.0, 64.0),
                                                DataPoint::new(7.0, 64.0),
                                            ],
                                        )
                                        .curve(CurveStyle::Smooth)
                                        .show_points(true),
                                        Series::line_values("阶梯线（StepAfter）", [20.0, 35.0, 35.0, 58.0, 44.0, 44.0, 72.0, 50.0])
                                            .curve(CurveStyle::StepAfter),
                                    ])
                                    .title("曲线形态与缺失断点")
                                    .subtitle("周五大盘缺失值自动断开，平顶阶跃不出现过冲")
                                    .x_axis(AxisOptions::category(["周一", "周二", "周三", "周四", "周五", "周六", "周日", "次周一"]))
                                    .height(260),
                                )
                                .min_width(380),
                            )
                            .child(
                                chart_card(
                                    column()
                                        .gap(8)
                                        .child(
                                            row()
                                                .width(pct(100))
                                                .justify(Justify::SpaceBetween)
                                                .align(Align::Center)
                                                .child(text("堆叠面积图").font_size(14.0).font_weight(600.0))
                                                .child(segmented(area_stack_mode, [(0usize, "数值堆叠"), (1usize, "100% 占比")])),
                                        )
                                        .child(
                                            chart(move || {
                                                let pct_mode = area_stack_mode.get() == 1;
                                                let wrap = |s: Series| if pct_mode { s.stack_percent("traffic") } else { s.stack("traffic") };
                                                vec![
                                                    wrap(Series::area_values("华东区", [120.0, 145.0, 160.0, 178.0, 210.0, 230.0]).curve(CurveStyle::Smooth)),
                                                    wrap(Series::area_values("华北区", [95.0, 110.0, 108.0, 132.0, 148.0, 165.0]).curve(CurveStyle::Smooth)),
                                                    wrap(Series::area_values("华南区", [75.0, 88.0, 96.0, 112.0, 125.0, 138.0]).curve(CurveStyle::Smooth)),
                                                ]
                                            })
                                            .x_axis(AxisOptions::category(["Q1", "Q2", "Q3", "Q4", "Q5", "Q6"]))
                                            .height(232),
                                        ),
                                )
                                .min_width(380),
                            ),
                    )
                    .build()
            }

            PageId::Bars => page("柱状与条形图")
                .note("分组多系列、正负双向（仅外端圆角贴零轴）、堆叠柱图与横向条形排名")
                .child(
                    row()
                        .width(pct(100))
                        .gap(12)
                        .wrap(true)
                        .child(
                            chart_card(
                                chart([
                                    Series::bar("去年同期", [145.0, 182.0, 168.0, 210.0, 236.0, 258.0]).unit(" 单"),
                                    Series::bar("今年实际", [176.0, 214.0, 205.0, 268.0, 294.0, 326.0]).unit(" 单"),
                                    Series::bar("目标预估", [160.0, 200.0, 195.0, 240.0, 275.0, 310.0]).unit(" 单"),
                                ])
                                .title("多系列分组柱状图")
                                .subtitle("悬停图例突出单一对比系列，点击图例动态显隐并重算纵轴")
                                .x_axis(AxisOptions::category(["北京", "上海", "深圳", "杭州", "成都", "武汉"]))
                                .height(270),
                            )
                            .min_width(380),
                        )
                        .child(
                            chart_card(
                                chart([
                                    Series::bar("净现金流", [84.0, -42.0, 118.0, 62.0, -76.0, -28.0, 146.0, 95.0]).unit(" 万"),
                                ])
                                .title("正负双向柱状图")
                                .subtitle("正值柱圆顶贴零轴、负值柱圆底贴零轴")
                                .x_axis(AxisOptions::category(["1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月"]))
                                .mark_line(MarkLine::horizontal(0.0).dashed(false))
                                .legend(LegendPosition::None)
                                .height(270),
                            )
                            .min_width(380),
                        ),
                )
                .child(
                    row()
                        .width(pct(100))
                        .gap(12)
                        .wrap(true)
                        .child(
                            chart_card(
                                chart([
                                    Series::bar("基础研发", [88.0, 92.0, 96.0, 102.0, 108.0]).stack("cost").unit(" 万"),
                                    Series::bar("算力设施", [54.0, 68.0, 75.0, 82.0, 94.0]).stack("cost").unit(" 万"),
                                    Series::bar("市场推广", [42.0, 48.0, 56.0, 61.0, 65.0]).stack("cost").unit(" 万"),
                                ])
                                .title("堆叠柱状图")
                                .subtitle("仅最顶层柱段绘制圆角，中间柱段平直紧密衔接")
                                .x_axis(AxisOptions::category(["2022", "2023", "2024", "2025", "2026"]))
                                .height(260),
                            )
                            .min_width(380),
                        )
                        .child(
                            chart_card(
                                chart([
                                    Series::bar("吞吐评分", [96.0, 89.0, 82.0, 74.0, 68.0, 59.0]).bar_track(true).unit(" 分"),
                                ])
                                .title("横向条形排名图")
                                .subtitle("类目在左、数值在下，内置极淡背景底轨")
                                .x_axis(AxisOptions::category(["Rust 渲染核心", "布局求解器", "文字排版引擎", "响应式信号", "停靠布局", "图表引擎"]))
                                .horizontal(true)
                                .legend(LegendPosition::None)
                                .height(260),
                            )
                            .min_width(380),
                        ),
                )
                .build(),

            PageId::ScatterPie => page("散点、气泡与饼环图")
                .note("散点采用二维欧氏距离精确命中，饼图与环形图支持点击选中外移与引导线防撞避让")
                .child(
                    row()
                        .width(pct(100))
                        .gap(12)
                        .wrap(true)
                        .child(
                            chart_card(
                                chart([
                                    Series::scatter(
                                        "核心集群 A",
                                        [
                                            DataPoint::new(14.0, 32.0).size(7.0).label("节点 A1"),
                                            DataPoint::new(22.0, 48.0).size(11.0).label("节点 A2"),
                                            DataPoint::new(31.0, 42.0).size(9.0).label("节点 A3"),
                                            DataPoint::new(38.0, 64.0).size(14.0).label("节点 A4"),
                                            DataPoint::new(45.0, 58.0).size(8.0).label("节点 A5"),
                                            DataPoint::new(56.0, 78.0).size(16.0).label("节点 A6"),
                                        ],
                                    )
                                    .unit(" ms"),
                                    Series::scatter(
                                        "边缘集群 B",
                                        [
                                            DataPoint::new(18.0, 66.0).size(10.0).label("节点 B1"),
                                            DataPoint::new(29.0, 72.0).size(13.0).label("节点 B2"),
                                            DataPoint::new(42.0, 85.0).size(9.0).label("节点 B3"),
                                            DataPoint::new(62.0, 45.0).size(12.0).label("节点 B4"),
                                            DataPoint::new(74.0, 54.0).size(15.0).label("节点 B5"),
                                            DataPoint::new(82.0, 68.0).size(8.0).label("节点 B6"),
                                        ],
                                    )
                                    .unit(" ms"),
                                ])
                                .title("节点负载 × 延迟气泡分布图")
                                .subtitle("气泡半径映射并发连接数，悬停自动吸附最近气泡")
                                .x_axis(AxisOptions::number().title("CPU 负载（%）").range(0.0, 100.0).show_grid(true))
                                .y_axis(AxisOptions::number().title("P99 延迟（ms）").range(0.0, 100.0))
                                .height(320),
                            )
                            .min_width(420),
                        )
                        .child(
                            chart_card(
                                pie_chart([
                                    PieSlice::new("渲染与合成", 34.5).unit("%"),
                                    PieSlice::new("文字与图集", 22.8).unit("%"),
                                    PieSlice::new("布局计算", 16.2).unit("%"),
                                    PieSlice::new("事件与焦点", 11.4).unit("%"),
                                    PieSlice::new("无障碍同步", 6.8).unit("%"),
                                    PieSlice::new("其他开销", 4.6).unit("%"),
                                    PieSlice::new("空闲余量", 3.7).unit("%"),
                                ])
                                .title("帧预算耗时占比（实心饼图）")
                                .subtitle("含多个小扇区，验证左右双列引导线碰撞避让")
                                .height(320),
                            )
                            .min_width(360),
                        ),
                )
                .build(),

            PageId::FinanceStats => {
                let sync = ChartSync::new();
                let kline_state = ChartState::with_sync(sync);
                let svg_info = signal("点击导出当前 K 线矢量 SVG".to_owned());
                let (k_labels, ohlc, vols) = generate_kline_data(54);
                let ma5 = moving_average(&ohlc, 5);
                let ma20 = moving_average(&ohlc, 20);
                let k_labels_top = k_labels.clone();

                let box_v1 = vec![
                    BoxPlotPoint::from_samples(0.0, &[4.1, 4.4, 4.8, 5.0, 5.2, 5.5, 5.7, 6.1, 8.9]).unwrap(),
                    BoxPlotPoint::from_samples(1.0, &[1.8, 2.0, 2.2, 2.5, 2.6, 2.8, 3.0, 3.3, 5.4]).unwrap(),
                    BoxPlotPoint::from_samples(2.0, &[2.9, 3.1, 3.4, 3.6, 3.9, 4.1, 4.5, 4.9, 7.6]).unwrap(),
                    BoxPlotPoint::from_samples(3.0, &[0.7, 0.9, 1.0, 1.2, 1.3, 1.5, 1.6, 1.9, 3.1]).unwrap(),
                ];
                let box_v2 = vec![
                    BoxPlotPoint::from_samples(0.0, &[3.0, 3.2, 3.5, 3.7, 3.9, 4.1, 4.4, 4.6, 6.5]).unwrap(),
                    BoxPlotPoint::from_samples(1.0, &[1.2, 1.4, 1.5, 1.7, 1.8, 2.0, 2.1, 2.3]).unwrap(),
                    BoxPlotPoint::from_samples(2.0, &[2.1, 2.3, 2.5, 2.6, 2.8, 3.0, 3.2, 3.5, 5.2]).unwrap(),
                    BoxPlotPoint::from_samples(3.0, &[0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0, 1.2]).unwrap(),
                ];

                page("金融 K 线与统计箱线")
                    .note("K 线支持左键直接框选放大、MA5/MA20 均线叠绘、成交量同步联动与一键导出纯矢量 SVG；箱线图自动计算四分位与 Tukey 离群点")
                    .child(
                        row()
                            .width(pct(100))
                            .gap(10)
                            .align(Align::Center)
                            .wrap(true)
                            .child(button("复位缩放").on_click(move || sync.reset_zoom()))
                            .child(button("导出矢量 SVG").on_click(move || {
                                if let Some(svg) = kline_state.export_svg() {
                                    let lines = svg.lines().count();
                                    svg_info.set(format!("已生成 SVG：{:.1} KB（{lines} 行矢量图元）", (svg.len() as f64) / 1024.0));
                                }
                            }))
                            .child(badge(move || svg_info.get()))
                            .child(
                                text("提示：在 K 线画布按住左键横向框选即可局部放大，双击画布复位")
                                    .font_size(12.0)
                                    .color(tone(|p| p.muted)),
                            ),
                    )
                    .child(chart_card(
                        chart([
                            Series::candlestick("日 K 线", ohlc).unit(" 元"),
                            Series::line("MA5", ma5).curve(CurveStyle::Smooth).line_width(1.6).unit(" 元"),
                            Series::line("MA20", ma20).curve(CurveStyle::Smooth).line_width(1.6).unit(" 元"),
                        ])
                        .title("模拟标的日 K 线 + 均线系统")
                        .subtitle("左键拖拽框选放大 · 滚轮缩放 · 下方成交量实时联动")
                        .x_axis(AxisOptions::category(k_labels_top))
                        .y_axis(AxisOptions::number().title("价格"))
                        .state(kline_state)
                        .brush_zoom(true)
                        .zoom_slider(true)
                        .height(275),
                    ))
                    .child(chart_card(
                        chart([Series::bar_points("成交量", vols).unit(" 万手")])
                            .title("联动成交量")
                            .x_axis(AxisOptions::category(k_labels))
                            .y_axis(AxisOptions::number().title("万手").include_zero(true))
                            .sync(sync)
                            .legend(LegendPosition::None)
                            .height(155),
                    ))
                    .child(chart_card(
                        chart([
                            Series::boxplot("上个版本", box_v1).unit(" ms"),
                            Series::boxplot("当前版本", box_v2).unit(" ms"),
                        ])
                        .title("核心子系统单帧耗时分布（箱线图）")
                        .subtitle("由原始样本自动求解最小值 / Q1 / 中位数 / Q3 / 最大值与 1.5×IQR 异常离群点")
                        .x_axis(AxisOptions::category(["渲染管线", "布局求解", "文字排版", "信号更新"]))
                        .y_axis(AxisOptions::number().title("耗时（ms）").include_zero(true))
                        .height(270),
                    ))
                    .build()
            }

            PageId::Advanced => {
                let radar_shape = signal(0usize);
                let gauge_val = signal(74.0_f32);
                let gauge_pointer = signal(0usize);
                let hm_palette = signal(0usize);

                let heat_matrix: Vec<Vec<f64>> = vec![
                    vec![12.0, 18.0, 26.0, 42.0, 68.0, 84.0, 79.0, 66.0, 58.0, 49.0, 31.0, 19.0],
                    vec![14.0, 22.0, 35.0, 58.0, 82.0, 94.0, 91.0, 78.0, 64.0, 52.0, 36.0, 21.0],
                    vec![11.0, 19.0, 32.0, 54.0, 77.0, 88.0, 85.0, 73.0, 61.0, 47.0, 29.0, 16.0],
                    vec![16.0, 25.0, 41.0, 64.0, 89.0, 98.0, 92.0, 81.0, 69.0, 55.0, 38.0, 24.0],
                    vec![15.0, 24.0, 38.0, 61.0, 86.0, 95.0, 84.0, 70.0, 56.0, 43.0, 28.0, 18.0],
                    vec![9.0, 12.0, 18.0, 27.0, 39.0, 48.0, 52.0, 45.0, 38.0, 31.0, 22.0, 14.0],
                    vec![8.0, 10.0, 15.0, 22.0, 33.0, 41.0, 46.0, 40.0, 34.0, 26.0, 18.0, 11.0],
                ];

                page("雷达、热力、仪表与漏斗")
                    .note("全部四类新图型均内置 120Hz 动效、无边框滑行浮卡、三层定制接口与矢量 SVG 导出")
                    .child(
                        row()
                            .width(pct(100))
                            .gap(12)
                            .wrap(true)
                            .child(
                                chart_card(
                                    column()
                                        .gap(8)
                                        .child(
                                            row()
                                                .width(pct(100))
                                                .justify(Justify::SpaceBetween)
                                                .align(Align::Center)
                                                .child(text("多维性能雷达图").font_size(14.0).font_weight(600.0))
                                                .child(segmented(radar_shape, [(0usize, "多边形"), (1usize, "同心圆")])),
                                        )
                                        .child_keyed(
                                            move || radar_shape.get(),
                                            move |mode| {
                                                radar_chart(
                                                    [
                                                        RadarIndicator::new("启动速度", 100.0).unit(" 分"),
                                                        RadarIndicator::new("帧率稳定", 100.0).unit(" 分"),
                                                        RadarIndicator::new("内存占用", 100.0).unit(" 分"),
                                                        RadarIndicator::new("排版精度", 100.0).unit(" 分"),
                                                        RadarIndicator::new("无障碍", 100.0).unit(" 分"),
                                                        RadarIndicator::new("主题定制", 100.0).unit(" 分"),
                                                    ],
                                                    [
                                                        RadarSeries::new("Beta 4 当前", [94.0, 96.0, 91.0, 95.0, 88.0, 93.0]),
                                                        RadarSeries::new("Beta 3 基线", [78.0, 84.0, 72.0, 86.0, 76.0, 74.0]),
                                                    ],
                                                )
                                                .shape(if mode == 1 { RadarShape::Circle } else { RadarShape::Polygon })
                                                .subtitle("悬停维度轴对比系列读数，点击图例双向绽放/收回")
                                                .height(290)
                                                .into_element()
                                            },
                                        ),
                                )
                                .min_width(380),
                            )
                            .child(
                                chart_card(
                                    column()
                                        .gap(10)
                                        .child(
                                            row()
                                                .width(pct(100))
                                                .justify(Justify::SpaceBetween)
                                                .align(Align::Center)
                                                .child(text("实时驾驶舱仪表盘").font_size(14.0).font_weight(600.0))
                                                .child(segmented(gauge_pointer, [(0usize, "指针"), (1usize, "圆点")])),
                                        )
                                        .child_keyed(
                                            move || gauge_pointer.get(),
                                            move |ptr_mode| {
                                                let style = if ptr_mode == 1 {
                                                    GaugePointer::Dot
                                                } else {
                                                    GaugePointer::Needle
                                                };
                                                gauge_chart(gauge_val)
                                                    .range(0.0, 100.0)
                                                    .unit("%")
                                                    .center_label("引擎吞吐负载")
                                                    .color_scale(ColorScale::diverging(
                                                        Color::hex(0x10b981),
                                                        Color::hex(0xf59e0b),
                                                        Color::hex(0xef4444),
                                                    ))
                                                    .pointer(style)
                                                    .height(242)
                                                    .into_element()
                                            },
                                        )
                                        .child(
                                            row()
                                                .width(pct(100))
                                                .gap(12)
                                                .align(Align::Center)
                                                .child(text("实时模拟负载").font_size(12.0).color(tone(|p| p.muted)))
                                                .child(slider(gauge_val).range(0.0, 100.0).step(1.0).grow(1))
                                                .child(
                                                    text(move || format!("{:.0}%", gauge_val.get()))
                                                        .font_size(12.0)
                                                        .font_weight(600.0)
                                                        .min_width(36),
                                                ),
                                        ),
                                )
                                .min_width(340),
                            ),
                    )
                    .child(
                        row()
                            .width(pct(100))
                            .gap(12)
                            .wrap(true)
                            .child(
                                chart_card(
                                    column()
                                        .gap(8)
                                        .child(
                                            row()
                                                .width(pct(100))
                                                .justify(Justify::SpaceBetween)
                                                .align(Align::Center)
                                                .child(text("一周时段负载热力图").font_size(14.0).font_weight(600.0))
                                                .child(segmented(hm_palette, [(0usize, "主题"), (1usize, "翠绿"), (2usize, "热力")])),
                                        )
                                        .child_keyed(
                                            move || hm_palette.get(),
                                            move |mode| {
                                                let mut hm = HeatmapChart::from_matrix(heat_matrix.clone())
                                                    .subtitle("悬停底部色阶条可按数值区间高亮对应矩阵单元")
                                                    .x_labels(["00", "02", "04", "06", "08", "10", "12", "14", "16", "18", "20", "22"])
                                                    .y_labels(["周一", "周二", "周三", "周四", "周五", "周六", "周日"])
                                                    .unit("%")
                                                    .show_values(true)
                                                    .height(290);
                                                if mode == 1 {
                                                    hm = hm.color_scale(ColorScale::emerald());
                                                } else if mode == 2 {
                                                    hm = hm.color_scale(ColorScale::thermal());
                                                }
                                                hm.into_element()
                                            },
                                        ),
                                )
                                .min_width(440),
                            )
                            .child(
                                chart_card(
                                    funnel_chart([
                                        FunnelStage::new("官网访问", 12800.0).unit(" 人"),
                                        FunnelStage::new("下载体验", 6420.0).unit(" 人"),
                                        FunnelStage::new("创建项目", 3850.0).unit(" 人"),
                                        FunnelStage::new("完成打包", 2140.0).unit(" 人"),
                                        FunnelStage::new("正式上线", 1290.0).unit(" 人"),
                                    ])
                                    .title("开发者转化漏斗")
                                    .subtitle("自动标注环比与累计转化率，点击图例可动态排除阶段重算")
                                    .height(312),
                                )
                                .min_width(360),
                            ),
                    )
                    .build()
            }

            PageId::HierarchyFlow => {
                let rose_mode = signal(0usize);
                let tree_data = vec![
                    HierarchyNode::group(
                        "核心引擎",
                        [
                            HierarchyNode::group(
                                "渲染管线",
                                [
                                    HierarchyNode::new("场景图与合成", 420.0).unit(" 万"),
                                    HierarchyNode::new("矢量光栅器", 285.0).unit(" 万"),
                                    HierarchyNode::new("字形图集", 195.0).unit(" 万"),
                                ],
                            )
                            .unit(" 万"),
                            HierarchyNode::new("布局求解器", 310.0).unit(" 万"),
                            HierarchyNode::new("响应式内核", 240.0).unit(" 万"),
                        ],
                    )
                    .unit(" 万"),
                    HierarchyNode::group(
                        "组件与视觉",
                        [
                            HierarchyNode::new("图表引擎", 380.0).unit(" 万"),
                            HierarchyNode::new("停靠布局", 220.0).unit(" 万"),
                            HierarchyNode::new("基础控件包", 290.0).unit(" 万"),
                            HierarchyNode::new("外观主题系统", 165.0).unit(" 万"),
                        ],
                    )
                    .unit(" 万"),
                    HierarchyNode::group(
                        "算力与测试",
                        [
                            HierarchyNode::new("离屏视觉回归", 210.0).unit(" 万"),
                            HierarchyNode::new("跨平台构建", 175.0).unit(" 万"),
                            HierarchyNode::new("性能剖析台", 135.0).unit(" 万"),
                        ],
                    )
                    .unit(" 万"),
                    HierarchyNode::group(
                        "开发者生态",
                        [
                            HierarchyNode::new("文档与示例", 148.0).unit(" 万"),
                            HierarchyNode::new("打包工具链", 122.0).unit(" 万"),
                        ],
                    )
                    .unit(" 万"),
                ];
                let sunburst_data = tree_data.clone();

                let sankey_nodes = vec![
                    SankeyNode::new("官网自然流量"),
                    SankeyNode::new("技术社区"),
                    SankeyNode::new("开源仓库"),
                    SankeyNode::new("文档阅读"),
                    SankeyNode::new("体验台试玩"),
                    SankeyNode::new("新建项目"),
                    SankeyNode::new("企业评估"),
                    SankeyNode::new("正式上线"),
                ];
                let sankey_links = vec![
                    SankeyLink::new(0, 3, 520.0),
                    SankeyLink::new(0, 4, 340.0),
                    SankeyLink::new(1, 3, 280.0),
                    SankeyLink::new(1, 4, 210.0),
                    SankeyLink::new(2, 4, 410.0),
                    SankeyLink::new(2, 5, 190.0),
                    SankeyLink::new(3, 5, 480.0),
                    SankeyLink::new(3, 6, 170.0),
                    SankeyLink::new(4, 5, 590.0),
                    SankeyLink::new(4, 6, 260.0),
                    SankeyLink::new(5, 7, 890.0),
                    SankeyLink::new(6, 7, 360.0),
                ];

                let wf_items = vec![
                    WaterfallItem::start("期初营收", 520.0),
                    WaterfallItem::delta("订阅新增", 240.0),
                    WaterfallItem::delta("企业签约", 185.0),
                    WaterfallItem::delta("算力支出", -138.0),
                    WaterfallItem::delta("研发投入", -162.0),
                    WaterfallItem::subtotal("营业利润"),
                    WaterfallItem::delta("生态补贴", 46.0),
                    WaterfallItem::delta("税费调整", -84.0),
                    WaterfallItem::total("净利润"),
                ];

                let rose_slices = vec![
                    PieSlice::new("华东区", 96.0).unit(" 万"),
                    PieSlice::new("华南区", 82.0).unit(" 万"),
                    PieSlice::new("华北区", 74.0).unit(" 万"),
                    PieSlice::new("西南区", 58.0).unit(" 万"),
                    PieSlice::new("华中区", 51.0).unit(" 万"),
                    PieSlice::new("西北区", 38.0).unit(" 万"),
                    PieSlice::new("东北区", 33.0).unit(" 万"),
                    PieSlice::new("海外区", 67.0).unit(" 万"),
                ];

                page("层级、流向与财务拆解")
                    .note("矩形树图与旭日图共享统一树形数据模型并支持点击下钻；桑基图悬停追溯完整上下游通路；瀑布图自动求解阶梯连接桥；玫瑰图支持面积/半径双映射")
                    .child(
                        row()
                            .width(pct(100))
                            .gap(12)
                            .wrap(true)
                            .child(
                                chart_card(
                                    treemap_chart(tree_data)
                                        .title("研发与算力投入分布（矩形树图）")
                                        .subtitle("点击任意分组下钻聚焦，点击顶部面包屑一键返回上层")
                                        .root_label("全部预算")
                                        .height(310),
                                )
                                .min_width(440),
                            )
                            .child(
                                chart_card(
                                    sunburst_chart(sunburst_data)
                                        .title("多层级投入结构（旭日图）")
                                        .subtitle("点击内环扇区下钻，点击中心圆盘返回上一级")
                                        .root_label("总预算")
                                        .height(310),
                                )
                                .min_width(360),
                            ),
                    )
                    .child(chart_card(
                        sankey_chart(sankey_nodes, sankey_links)
                            .title("开发者转化全链路流向（桑基图）")
                            .subtitle("悬停任意节点或流向丝带，双向追溯高亮完整上下游通路")
                            .unit(" 人")
                            .height(280),
                    ))
                    .child(
                        row()
                            .width(pct(100))
                            .gap(12)
                            .wrap(true)
                            .child(
                                chart_card(
                                    waterfall_chart(wf_items)
                                        .title("季度利润拆解桥（瀑布图）")
                                        .subtitle("正增/负减自动套用涨跌语义色，自动绘制阶梯虚线连接桥")
                                        .unit(" 万")
                                        .height(295),
                                )
                                .min_width(440),
                            )
                            .child(
                                chart_card(
                                    column()
                                        .gap(8)
                                        .child(
                                            row()
                                                .width(pct(100))
                                                .justify(Justify::SpaceBetween)
                                                .align(Align::Center)
                                                .child(text("大区业绩南丁格尔玫瑰图").font_size(14.0).font_weight(600.0))
                                                .child(segmented(rose_mode, [(0usize, "面积映射"), (1usize, "半径映射")])),
                                        )
                                        .child_keyed(
                                            move || rose_mode.get(),
                                            move |m| {
                                                rose_chart(rose_slices.clone())
                                                    .mode(if m == 1 { RoseMode::Radius } else { RoseMode::Area })
                                                    .subtitle("悬停或点击花瓣平滑外移，双列防碰撞引导线自动避让")
                                                    .height(265)
                                                    .into_element()
                                            },
                                        ),
                                )
                                .min_width(360),
                            ),
                    )
                    .build()
            }

            PageId::BigDataSync => {
                let sync = ChartSync::new();
                let data_paints_top = signal(0u32);
                let data_paints_bot = signal(0u32);
                let cpu_pts = Rc::clone(&big_cpu);
                let mem_pts = Rc::clone(&big_mem);
                let lat_pts = Rc::clone(&big_latency);

                page("10 万点 LTTB 降采样与多图联动")
                    .note("上下两张图各含 100,000 个时序样本，共享 ChartSync：滚轮缩放、拖拽平移、拖动底部滑块或移动十字准星均实时同步")
                    .child(
                        row()
                            .width(pct(100))
                            .gap(12)
                            .align(Align::Center)
                            .child(
                                badge(move || format!("上图数据层重绘：{} 次", data_paints_top.get())),
                            )
                            .child(
                                badge(move || format!("下图数据层重绘：{} 次", data_paints_bot.get())),
                            )
                            .child(
                                text("提示：移动鼠标扫过图表查看十字准星时，上方重绘计数应保持不变（底层 0 重绘）")
                                    .font_size(12.0)
                                    .color(tone(|p| p.muted)),
                            )
                            .child(button("复位缩放").on_click(move || sync.reset_zoom())),
                    )
                    .child(chart_card(
                        chart(move || {
                            vec![
                                Series::area("CPU 使用率", (*cpu_pts).clone()).unit("%"),
                                Series::line("内存占用率", (*mem_pts).clone()).unit("%"),
                            ]
                        })
                        .title("集群 CPU / 内存（100,000 点）")
                        .subtitle("滚轮以光标为中心缩放 · 放大后拖拽平移 · 双击复位 · 拖动下方滑块")
                        .x_axis(AxisOptions::time())
                        .y_axis(AxisOptions::number().title("%"))
                        .sync(sync)
                        .zoom_slider(true)
                        .animated(false)
                        .on_data_paint(move || data_paints_top.update(|c| *c += 1))
                        .height(270),
                    ))
                    .child(chart_card(
                        chart(move || vec![Series::line("P99 响应延迟", (*lat_pts).clone()).unit(" ms")])
                            .title("P99 响应延迟（100,000 点，与上图实时联动）")
                            .x_axis(AxisOptions::time())
                            .y_axis(AxisOptions::number().title("ms"))
                            .sync(sync)
                            .zoomable(true)
                            .animated(false)
                            .mark_line(MarkLine::horizontal(55.0).label("SLA 上限 55ms"))
                            .on_data_paint(move || data_paints_bot.update(|c| *c += 1))
                            .height(220),
                    ))
                    .build()
            }

            #[cfg(feature = "3d")]
            PageId::ThreeDCore => build_3d_core_page(),

            #[cfg(feature = "3d")]
            PageId::ThreeDShowcase => build_3d_showcase_page(),
        }
    };

    host(
        column()
            .grow(1)
            .min_width(0)
            .min_height(0)
            .child_keyed(move || (preset.get(), accent.get(), corners.get(), size.get()), move |_| {
                let look_btn = icon_button(icons::palette(), "外观与主题联动").popover(theme_panel);
                let theme_toggle = icon_button(icons::contrast(), "切换浅色 / 深色").on_click(move || {
                    let next_dark = !dark_mode.get_untracked();
                    dark_mode.set(next_dark);
                    set_appearance_mode(if next_dark { AppearanceMode::Dark } else { AppearanceMode::Light });
                });
                let s = shell(nav)
                    .top_bar(
                        top_bar("Aureole 图表示例")
                            .integrated(true)
                            .trailing(look_btn)
                            .trailing(theme_toggle),
                    )
                    .item(PageId::Overview, "总览仪表盘", icons::layout_dashboard())
                    .item(PageId::Lines, "折线与面积", icons::chart_line())
                    .item(PageId::Bars, "柱状与条形", icons::chart_column())
                    .item(PageId::ScatterPie, "散点与饼环", icons::chart_pie())
                    .item(PageId::FinanceStats, "K 线与箱线", icons::chart_candlestick())
                    .item(PageId::Advanced, "雷达热力仪表", icons::chart_radar())
                    .item(PageId::HierarchyFlow, "层级与流向", icons::layers())
                    .item(PageId::BigDataSync, "10万点与联动", icons::activity());
                #[cfg(feature = "3d")]
                let s = s
                    .item(PageId::ThreeDCore, "3D 核心图型", icons::box_())
                    .item(PageId::ThreeDShowcase, "3D 进阶展示", icons::globe());
                s.content(build_page.clone())
            }),
    )
}

#[cfg(feature = "3d")]
fn build_overview_hybrid_row() -> Element {
    row()
        .width(pct(100))
        .gap(12)
        .wrap(true)
        .child(
            chart_card(
                donut_3d([
                    Pie3DSlice::new("渲染内核", 38.0).unit("%").exploded(true),
                    Pie3DSlice::new("布局与排版", 24.0).unit("%"),
                    Pie3DSlice::new("文本字形", 18.0).unit("%"),
                    Pie3DSlice::new("输入无障碍", 12.0).unit("%"),
                    Pie3DSlice::new("系统集成", 8.0).unit("%"),
                ])
                .title("2D + 3D 同屏混排 · 3D 立体阶梯环形图")
                .subtitle("点击任意扇区平滑弹出 · 拖拽轨道旋转 · 与右侧 2D 卡片共享浅深色与圆角主题")
                .variable_height(true)
                .height(340.0),
            )
            .min_width(440),
        )
        .child(
            chart_card(
                chart([
                    Series::area_values("GPU 帧时间", [3.8, 4.1, 3.6, 3.9, 3.5, 3.4, 3.7, 3.3]).curve(CurveStyle::Smooth).unit(" ms"),
                    Series::line_values("CPU 帧时间", [2.1, 2.3, 1.9, 2.0, 1.8, 1.7, 1.9, 1.6]).curve(CurveStyle::Smooth).unit(" ms"),
                ])
                .title("同窗口 2D 性能趋势图")
                .subtitle("2D 矢量画布与左侧 3D PBR 视口零拷贝同帧合成")
                .x_axis(AxisOptions::category(["T1", "T2", "T3", "T4", "T5", "T6", "T7", "T8"]))
                .y_axis(AxisOptions::number().title("毫秒").include_zero(true))
                .height(340),
            )
            .min_width(360),
        )
}

#[cfg(feature = "3d")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Core3DTab {
    Bar,
    Scatter,
    Surface,
    Line,
}

#[cfg(feature = "3d")]
fn build_3d_core_page() -> Element {
    let tab = signal(Core3DTab::Bar);
    let show_wire = signal(true);

    let bar_view = || {
        let hours = ["08:00", "10:00", "12:00", "14:00", "16:00", "18:00", "20:00"];
        let days = ["周一", "周二", "周三", "周四", "周五"];
        let matrix = [
            vec![28.0, 56.0, 74.0, 68.0, 82.0, 61.0, 35.0],
            vec![34.0, 62.0, 88.0, 79.0, 91.0, 66.0, 42.0],
            vec![31.0, 70.0, 95.0, 84.0, 87.0, 72.0, 48.0],
            vec![40.0, 64.0, 81.0, 92.0, 96.0, 78.0, 52.0],
            vec![26.0, 58.0, 76.0, 72.0, 68.0, 54.0, 30.0],
        ];
        bar_3d_matrix(hours, days, matrix)
            .title("3D 柱状矩阵图 · 周内分时段算力负载")
            .subtitle("单次 GPU 实例化微倒角缎面柱体 · Oklab 热力色阶 · 悬停精确拾取单柱读数")
            .x_axis(Axis3DOptions::new().title("时段"))
            .y_axis(Axis3DOptions::new().title("负载 (%)").formatter(|v| format!("{v:.0}%")))
            .z_axis(Axis3DOptions::new().title("星期"))
            .color_scale(ColorScale::thermal())
            .height(500.0)
            .into_element()
    };

    let scatter_view = || {
        let cluster_a: Vec<Scatter3DPoint> = (0..24)
            .map(|i| {
                let t = i as f64 * 0.43;
                Scatter3DPoint::new(
                    22.0 + (t * 1.7).sin() * 9.0 + (i % 5) as f64 * 1.8,
                    62.0 + (t * 1.1).cos() * 11.0 + (i % 4) as f64 * 2.5,
                    25.0 + (t * 2.1).sin() * 8.0 + (i % 3) as f64 * 3.0,
                )
                .size(16.0 + (i % 7) as f64 * 6.0)
                .label(format!("低延迟节点 A-{:02}", i + 1))
            })
            .collect();
        let cluster_b: Vec<Scatter3DPoint> = (0..24)
            .map(|i| {
                let t = i as f64 * 0.51;
                Scatter3DPoint::new(
                    66.0 + (t * 1.3).cos() * 10.0 + (i % 4) as f64 * 2.2,
                    38.0 + (t * 1.9).sin() * 12.0 + (i % 5) as f64 * 2.0,
                    62.0 + (t * 1.5).cos() * 9.0 + (i % 3) as f64 * 2.4,
                )
                .size(12.0 + (i % 6) as f64 * 7.0)
                .label(format!("高吞吐节点 B-{:02}", i + 1))
            })
            .collect();
        let cluster_c: Vec<Scatter3DPoint> = (0..18)
            .map(|i| {
                let t = i as f64 * 0.61;
                Scatter3DPoint::new(
                    45.0 + (t * 1.4).sin() * 12.0,
                    82.0 + (t * 0.9).cos() * 8.0,
                    70.0 + (t * 1.8).sin() * 9.0,
                )
                .size(20.0 + (i % 5) as f64 * 5.0)
                .label(format!("旗舰均衡节点 C-{:02}", i + 1))
            })
            .collect();
        scatter_3d([
            Scatter3DSeries::new("低延迟组", cluster_a),
            Scatter3DSeries::new("高吞吐组", cluster_b),
            Scatter3DSeries::new("均衡旗舰组", cluster_c),
        ])
        .title("3D 散点气泡图 · 多维性能特征聚类")
        .subtitle("5 维编码（X/Y/Z + 半径 + 分组色）· 底面垂线锚点 · 点击图例显隐分组")
        .x_axis(Axis3DOptions::new().title("吞吐 (kRPS)"))
        .y_axis(Axis3DOptions::new().title("命中率 (%)"))
        .z_axis(Axis3DOptions::new().title("显存 (GB)"))
        .height(500.0)
        .into_element()
    };

    let surface_view = |wire: bool| {
        let grid = Surface3DGrid::from_fn((-3.2, 3.2), (-3.2, 3.2), 42, 42, |x, z| {
            let r = (x * x + z * z).sqrt();
            let sinc = if r < 1e-4 { 1.0 } else { (r * 2.2).sin() / (r * 2.2) };
            let ridge = 0.28 * (-(x - 1.35).powi(2) - (z + 1.1).powi(2)).exp();
            (sinc + ridge) * 100.0
        });
        surface_3d(grid)
            .title("3D 光滑曲面图 · 二维波场与势能分布")
            .subtitle("逐顶点 Oklab 色阶平滑插值 + 参数等高网格线 + 曲面连续 BVH 交点反推读数")
            .x_axis(Axis3DOptions::new().title("X 空间"))
            .y_axis(Axis3DOptions::new().title("势能值"))
            .z_axis(Axis3DOptions::new().title("Z 空间"))
            .color_scale(ColorScale::thermal())
            .wireframe(wire)
            .height(500.0)
            .into_element()
    };

    let line_view = || {
        let mut lorenz = Vec::with_capacity(600);
        let (mut x, mut y, mut z) = (0.1_f64, 0.0_f64, 0.0_f64);
        let dt = 0.008;
        for i in 0..2050 {
            let dx = 10.0 * (y - x);
            let dy = x * (28.0 - z) - y;
            let dz = x * y - (8.0 / 3.0) * z;
            x += dx * dt;
            y += dy * dt;
            z += dz * dt;
            if i >= 250 && (i - 250) % 3 == 0 {
                lorenz.push(
                    Line3DPoint::new(x, z, y)
                        .value(z)
                        .label(format!("t = {:.2}s", (i - 250) as f64 * dt)),
                );
            }
        }
        let helix: Vec<Line3DPoint> = (0..48)
            .map(|i| {
                let t = i as f64 * 0.24;
                let r = 9.0 + (t * 0.5).sin() * 2.5;
                Line3DPoint::new(r * t.cos(), 4.0 + i as f64 * 0.82, r * t.sin())
                    .value(4.0 + i as f64 * 0.82)
                    .label(format!("航点 #{:02}", i + 1))
            })
            .collect();
        line_3d([
            Line3DSeries::new("洛伦兹相轨", lorenz).radius(0.036),
            Line3DSeries::new("螺旋参考轨", helix).radius(0.032).show_markers(true),
        ])
        .title("3D 空间折线轨迹图 · 动力系统相空间与螺旋航迹")
        .subtitle("平行输运平滑管线 + Catmull-Rom 空间样条 · 点击图例独立检视单条轨迹")
        .x_axis(Axis3DOptions::new().title("X 分量"))
        .y_axis(Axis3DOptions::new().title("Z 高度"))
        .z_axis(Axis3DOptions::new().title("Y 分量"))
        .color_scale(ColorScale::thermal())
        .height(500.0)
        .into_element()
    };

    page("3D 核心分析图型（第一批）")
        .note("基于 aureole-3d 零拷贝 PBR 管线：左键拖拽轨道旋转、滚轮缩放、右上角切换透视/等轴/俯视，自动避让网格墙与 2D 清晰刻度")
        .child(
            row()
                .width(pct(100))
                .justify(Justify::SpaceBetween)
                .align(Align::Center)
                .gap(12)
                .wrap(true)
                .child(segmented(
                    tab,
                    [
                        (Core3DTab::Bar, "3D 柱状矩阵"),
                        (Core3DTab::Scatter, "3D 散点气泡"),
                        (Core3DTab::Surface, "3D 光滑曲面"),
                        (Core3DTab::Line, "3D 空间折线"),
                    ],
                ))
                .child(row().child_keyed(move || tab.get() == Core3DTab::Surface, move |is_surf| {
                    if is_surf {
                        row()
                            .align(Align::Center)
                            .gap(8)
                            .child(text("等高网格线").font_size(12.0).color(tone(|p| p.muted)))
                            .child(switch(show_wire))
                    } else {
                        row()
                    }
                })),
        )
        .child(chart_card(rect().full_width(true).child_keyed(
            move || (tab.get(), if tab.get() == Core3DTab::Surface { show_wire.get() } else { false }),
            move |(active, wire)| match active {
                Core3DTab::Bar => bar_view(),
                Core3DTab::Scatter => scatter_view(),
                Core3DTab::Surface => surface_view(wire),
                Core3DTab::Line => line_view(),
            },
        )))
        .build()
}

#[cfg(feature = "3d")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Showcase3DTab {
    Globe,
    Pie,
    Ribbon,
    Vector,
}

#[cfg(feature = "3d")]
fn build_3d_showcase_page() -> Element {
    let tab = signal(Showcase3DTab::Globe);
    let globe_spin = signal(true);
    let pie_hollow = signal(true);
    let pie_stepped = signal(true);

    let globe_view = |spin: bool| {
        let hubs = [
            GlobePoint::new(39.9, 116.4, 96.0).label("北京"),
            GlobePoint::new(31.2, 121.5, 92.0).label("上海"),
            GlobePoint::new(35.7, 139.7, 88.0).label("东京"),
            GlobePoint::new(1.3, 103.8, 82.0).label("新加坡"),
            GlobePoint::new(-33.9, 151.2, 64.0).label("悉尼"),
            GlobePoint::new(50.1, 8.7, 85.0).label("法兰克福"),
            GlobePoint::new(51.5, -0.1, 79.0).label("伦敦"),
            GlobePoint::new(40.7, -74.0, 91.0).label("纽约"),
            GlobePoint::new(37.8, -122.4, 86.0).label("旧金山"),
            GlobePoint::new(-23.5, -46.6, 54.0).label("圣保罗"),
        ];
        let routes = [
            GlobeArc::new((31.2, 121.5), (35.7, 139.7), 92.0).label("上海 → 东京"),
            GlobeArc::new((39.9, 116.4), (50.1, 8.7), 88.0).label("北京 → 法兰克福"),
            GlobeArc::new((31.2, 121.5), (1.3, 103.8), 84.0).label("上海 → 新加坡"),
            GlobeArc::new((1.3, 103.8), (-33.9, 151.2), 68.0).label("新加坡 → 悉尼"),
            GlobeArc::new((35.7, 139.7), (37.8, -122.4), 90.0).label("东京 → 旧金山"),
            GlobeArc::new((50.1, 8.7), (51.5, -0.1), 76.0).label("法兰克福 → 伦敦"),
            GlobeArc::new((51.5, -0.1), (40.7, -74.0), 94.0).label("伦敦 → 纽约"),
            GlobeArc::new((37.8, -122.4), (40.7, -74.0), 86.0).label("旧金山 → 纽约"),
            GlobeArc::new((40.7, -74.0), (-23.5, -46.6), 58.0).label("纽约 → 圣保罗"),
            GlobeArc::new((39.9, 116.4), (1.3, 103.8), 78.0).label("北京 → 新加坡"),
        ];
        globe_3d()
            .points(hubs)
            .arcs(routes)
            .title("3D 地球飞线与算力热柱 · 全球骨干节点互联")
            .subtitle("纯 Rust 程序化海陆纹理 + 大气边缘光晕 + 120Hz 流光脉冲 + 背面自动隐藏城市锚标")
            .value_label("骨干带宽", " Gbps")
            .color_scale(ColorScale::thermal())
            .auto_rotate(spin)
            .height(520.0)
            .into_element()
    };

    let pie_view = |hollow: bool, stepped: bool| {
        let slices = [
            Pie3DSlice::new("GPU 渲染管线", 36.0).unit("%").exploded(true),
            Pie3DSlice::new("响应式状态树", 22.0).unit("%"),
            Pie3DSlice::new("排版与文字引擎", 18.0).unit("%"),
            Pie3DSlice::new("平台窗口与输入", 14.0).unit("%"),
            Pie3DSlice::new("官方扩展组件", 10.0).unit("%"),
        ];
        let base = if hollow { donut_3d(slices) } else { pie_3d(slices) };
        base.title("3D 立体饼图 / 环形图 · 框架核心架构权重")
            .subtitle("真实微倒角三维扇环体 · 单击任意扇区平滑径向弹出 · 点击图例显隐扇区")
            .variable_height(stepped)
            .height(500.0)
            .into_element()
    };

    let ribbon_view = || {
        let freqs = ["60Hz", "125Hz", "250Hz", "500Hz", "1kHz", "2kHz", "4kHz", "8kHz", "12kHz", "16kHz"];
        let frames: Vec<Ribbon3DSeries> = (0..7)
            .map(|fi| {
                let phase = fi as f64 * 0.55;
                let vals: Vec<f64> = (0..freqs.len())
                    .map(|k| {
                        let x = k as f64;
                        let peak1 = 58.0 * (-((x - (2.6 + (phase * 0.7).sin() * 1.1)).powi(2)) / 2.6).exp();
                        let peak2 = 44.0 * (-((x - (6.4 + (phase * 0.9).cos() * 1.0)).powi(2)) / 3.2).exp();
                        let floor = 12.0 + ((x * 0.8 + phase).sin().abs()) * 9.0;
                        peak1 + peak2 + floor
                    })
                    .collect();
                Ribbon3DSeries::new(format!("T+{:02}s", fi * 2), vals)
            })
            .collect();
        ribbon_3d(frames)
            .title("3D 频谱瀑布带状图 · 声学 FFT 多帧能量演化")
            .subtitle("闭合实体拉伸山脊带 + 光滑波峰法线高光 + 按幅值 Oklab 渐变着色")
            .x_categories(freqs)
            .x_axis(Axis3DOptions::new().title("频段"))
            .y_axis(Axis3DOptions::new().title("能量 (dB)").formatter(|v| format!("{v:.0} dB")))
            .z_axis(Axis3DOptions::new().title("时间切片"))
            .color_scale(ColorScale::thermal())
            .height(500.0)
            .into_element()
    };

    let vector_view = || {
        VectorField3DChart::from_fn((-2.0, 2.0), (-1.4, 1.4), (-2.0, 2.0), 5, 4, 5, |x, y, z| {
            // 旋转涡流 + 上升螺线复合流场
            let r2 = (x * x + z * z).max(0.22);
            let swirl = 1.6 / (0.65 + r2 * 0.45);
            let vx = -z * swirl - x * 0.16;
            let vz = x * swirl - z * 0.16;
            let vy = 0.85 * (-0.35 * r2).exp() + 0.25 * (y * 0.9).cos();
            (vx, vy, vz)
        })
        .title("3D 向量场 / 流场箭头图 · 螺旋涡流三维速度场")
        .subtitle("单次 GPU 实例化流线锥箭 · 箭向/箭长/色阶同步编码速度矢量 · 悬停读取分量与模长")
        .x_axis(Axis3DOptions::new().title("X 坐标"))
        .y_axis(Axis3DOptions::new().title("Y 高度"))
        .z_axis(Axis3DOptions::new().title("Z 坐标"))
        .magnitude_label("流速 |v|", " m/s")
        .color_scale(ColorScale::thermal())
        .height(500.0)
        .into_element()
    };

    page("3D 进阶展示图型（第二批）")
        .note("覆盖全球飞线地球、真实倒角立体饼/环、多切片频谱瀑布与三维流场向量，全部纯 Rust 零外部资产实现")
        .child(
            row()
                .width(pct(100))
                .justify(Justify::SpaceBetween)
                .align(Align::Center)
                .gap(12)
                .wrap(true)
                .child(segmented(
                    tab,
                    [
                        (Showcase3DTab::Globe, "3D 地球飞线"),
                        (Showcase3DTab::Pie, "3D 立体饼环"),
                        (Showcase3DTab::Ribbon, "3D 频谱瀑布"),
                        (Showcase3DTab::Vector, "3D 向量流场"),
                    ],
                ))
                .child(row().child_keyed(move || tab.get(), move |active| match active {
                    Showcase3DTab::Globe => row()
                        .align(Align::Center)
                        .gap(6)
                        .child(text("缓慢自转").font_size(12.0).color(tone(|p| p.muted)))
                        .child(switch(globe_spin)),
                    Showcase3DTab::Pie => row()
                        .align(Align::Center)
                        .gap(12)
                        .child(
                            row()
                                .align(Align::Center)
                                .gap(6)
                                .child(text("环形中空").font_size(12.0).color(tone(|p| p.muted)))
                                .child(switch(pie_hollow)),
                        )
                        .child(
                            row()
                                .align(Align::Center)
                                .gap(6)
                                .child(text("阶梯高度").font_size(12.0).color(tone(|p| p.muted)))
                                .child(switch(pie_stepped)),
                        ),
                    _ => row(),
                })),
        )
        .child(chart_card(rect().full_width(true).child_keyed(
            move || match tab.get() {
                Showcase3DTab::Globe => (0u8, globe_spin.get(), false),
                Showcase3DTab::Pie => (1u8, pie_hollow.get(), pie_stepped.get()),
                Showcase3DTab::Ribbon => (2u8, false, false),
                Showcase3DTab::Vector => (3u8, false, false),
            },
            move |(which, opt_a, opt_b)| match which {
                0 => globe_view(opt_a),
                1 => pie_view(opt_a, opt_b),
                2 => ribbon_view(),
                _ => vector_view(),
            },
        )))
        .build()
}
