//! 构建为 cdylib 后交给 wasm-bindgen 生成浏览器模块。
#![cfg(target_arch = "wasm32")]
use aureole_web::prelude::*;
use wasm_bindgen::prelude::*;

/// 字体由浏览器加载，用同一棵 Aureole 元素树处理输入与动画。
#[wasm_bindgen]
pub fn start(font: Vec<u8>, width: f32, height: f32, scale: f32) -> Result<WebWindow, String> {
    let family = font::load(font).map_err(|e| e.to_string())?.remove(0);
    WebWindow::mount(width, height, scale, move || {
        const GOAL: u32 = 8;
        const PADDING: f32 = 24.;
        const BAR: f32 = 10.;
        let card_width = || (window_size()[0] - 24.).clamp(224., 300.);
        let done = signal(0u32);
        let teal = Color::hex(0x007962);
        column()
            .font_family(family)
            .align(Align::Center)
            .justify(Justify::Center)
            .background(Color::hex(0xf5f6f4))
            .child(
                column()
                    .width(card_width)
                    .padding(PADDING)
                    .gap(16)
                    .background(Color::WHITE)
                    .radius(20)
                    .border(1, Color::hex(0xd8dedb))
                    .child(
                        text("Reading goal")
                            .font_size(24)
                            .color(Color::hex(0x132e29)),
                    )
                    .child(
                        text(move || format!("{} of {GOAL} books", done.get()))
                            .font_size(16)
                            .color(teal),
                    )
                    .child(
                        row()
                            .height(BAR)
                            .radius(BAR * 0.5)
                            .background(Color::hex(0xe1ede8))
                            .child(
                                rect()
                                    .height(BAR)
                                    .radius(BAR * 0.5)
                                    .background(teal)
                                    .width(move || {
                                        done.get() as f32 / GOAL as f32
                                            * (card_width() - 2. * PADDING)
                                    })
                                    .transition(Property::Width, Tween::new(ms(200)).ease_out()),
                            ),
                    )
                    .child(
                        row()
                            .gap(8)
                            .child(
                                button("Add book")
                                    .grow(1)
                                    .disabled(move || done.get() == GOAL)
                                    .on_click(move || done.update(|n| *n = (*n + 1).min(GOAL))),
                            )
                            .child(button("Reset").on_click(move || done.set(0))),
                    ),
            )
    })
}

/// 性能对照场景。每次点击切换整幅热力图，让两条路径处理相同的 600 个图元。
#[wasm_bindgen]
pub fn tiles(width: f32, height: f32, scale: f32) -> Result<WebWindow, String> {
    WebWindow::mount(width, height, scale, || {
        let phase = signal(0u32);
        let mut root = column()
            .background(Color::hex(0xf5f6f4))
            .on_click(move || phase.update(|v| *v = (*v + 1) % 64));
        for y in 0..20 {
            let mut line = row().grow(1).height(0);
            for x in 0..30 {
                let offset = (x * 3 + y * 2) as f32 * 0.18;
                line = line.child(
                    rect()
                        .width(0)
                        .grow(1)
                        .radius(6)
                        .border(1, Color::hex(0xf5f6f4))
                        .background(move || {
                            let angle = offset + phase.get() as f32 * std::f32::consts::TAU / 64.;
                            let v = angle.sin() * 0.4 + 0.5;
                            Color::rgb(
                                (20. + 125. * v) as u8,
                                (68. + 145. * v) as u8,
                                (94. + 87. * v) as u8,
                            )
                        }),
                );
            }
            root = root.child(line);
        }
        root
    })
}

/// 图文列表。正常滚轮和固定步长的点击共用同一个滚动容器。
#[wasm_bindgen]
pub fn journal(font: Vec<u8>, width: f32, height: f32, scale: f32) -> Result<WebWindow, String> {
    journal_view(font, width, height, scale, None, false)
}

/// 全屏合成测试。每次点击推进一档，避免用不同机器的墙钟决定采样的内容。
#[wasm_bindgen]
pub fn journal_motion(
    font: Vec<u8>,
    width: f32,
    height: f32,
    scale: f32,
    repaint: bool,
) -> Result<WebWindow, String> {
    journal_view(font, width, height, scale, Some(repaint), false)
}

/// 固定步长重复局部更新、全屏换色、滚动和再次局部更新。没有计时器驱动的负载切换。
#[wasm_bindgen]
pub fn journal_mixed(
    font: Vec<u8>,
    width: f32,
    height: f32,
    scale: f32,
) -> Result<WebWindow, String> {
    journal_view(font, width, height, scale, None, true)
}

fn journal_view(
    font: Vec<u8>,
    width: f32,
    height: f32,
    scale: f32,
    motion: Option<bool>,
    mixed: bool,
) -> Result<WebWindow, String> {
    let family = font::load(font).map_err(|e| e.to_string())?.remove(0);
    WebWindow::mount(width, height, scale, move || {
        let scroll = ScrollHandle::new();
        let phase = signal(0u32);
        let step = signal(0u32);
        let indicator = signal(false);
        let ink = Color::hex(0x193534);
        let muted = Color::hex(0x486866);
        let images: Vec<_> = (0..6).map(cover).collect();
        let places = [
            "Saltwater inlet",
            "Blue hour",
            "Ridgeline",
            "Quiet forest",
            "Dune trail",
            "Last light",
        ];
        let shadows = Shadows::new([
            Shadow::new(0., 2., 4., ink.with_alpha(0.12)),
            Shadow::new(0., 8., 20., ink.with_alpha(0.13)).spread(-4.),
        ]);
        let cols = if width >= 920. { 2 } else { 1 };
        let mut body = column().padding(20).gap(16);
        for j in 0..10 {
            let mut line = row().gap(16);
            for i in 0..cols {
                let n = (j * cols + i) % images.len();
                let wash = move || {
                    let tint = if mixed || motion == Some(true) {
                        (phase.get() * 4) as u8
                    } else {
                        0
                    };
                    Gradient::linear(
                        deg(90.),
                        [
                            (0., Color::WHITE),
                            (0.55, Color::hex(0xfafdfb)),
                            (1., Color::rgb(230 - tint, 241, 237 - tint / 2)),
                        ],
                    )
                };
                let thumb = rect()
                    .size(144, 96)
                    .shrink(0)
                    .radius(10)
                    .clip(true)
                    .child(image(images[n].clone()).size(144, 96));
                let copy = column()
                    .grow(1)
                    .min_width(0)
                    .gap(5)
                    .child(
                        text(format!("FIELD NOTE   /   {:02}", j * cols + i + 1))
                            .font_size(12)
                            .color(muted),
                    )
                    .child(text(places[n]).font_size(22).color(ink))
                    .child(
                        text(format!("{} km      {} min read", 4 + n * 2, 3 + n))
                            .font_size(14)
                            .color(muted),
                    );
                line = line.child(
                    row()
                        .width(0)
                        .grow(1)
                        .radius(26)
                        .clip(true)
                        .padding(16)
                        .align(Align::Center)
                        .gap(18)
                        .shadow(shadows.clone())
                        .background(wash)
                        .child(thumb)
                        .child(copy),
                );
            }
            body = body.child(line);
        }
        let page = column()
            .font_family(family)
            .background(Color::hex(0xedf3f1))
            .padding(20)
            .gap(12)
            .child(
                row()
                    .align(Align::Center)
                    .justify(Justify::SpaceBetween)
                    .child(text("Field notes").font_size(26).color(move || {
                        if mixed && indicator.get() {
                            Color::hex(0x007962)
                        } else {
                            ink
                        }
                    }))
                    .child(
                        text("Scroll or click to explore")
                            .font_size(14)
                            .color(muted),
                    ),
            )
            .child(
                scroll_y(body)
                    .radius(22)
                    .clip(true)
                    .background(Color::hex(0xdfeae6))
                    .scroll_handle(scroll)
                    .grow(1)
                    .on_click(move || {
                        if mixed {
                            let i = step.get_untracked();
                            step.set((i + 1) % 24);
                            match i {
                                6..=11 => {
                                    phase.update(|n| *n = (*n + 4) % 32);
                                    return;
                                }
                                12..=17 => {}
                                _ => {
                                    indicator.update(|on| *on = !*on);
                                    return;
                                }
                            }
                        }
                        if motion.is_some() {
                            phase.update(|v| *v = (*v + 1) % 32);
                            return;
                        }
                        let next = scroll.offset_y() + 16.;
                        scroll.jump_to(
                            0.,
                            if next > scroll.max_offset()[1] {
                                0.
                            } else {
                                next
                            },
                        );
                    }),
            );
        if motion.is_some() {
            page.group_cache(true)
                .opacity(move || 1.0 - phase.get() as f32 / 64.)
        } else {
            page
        }
    })
}

// 在挂载时生成确定性的缩略图，计时期间和普通图片一样经纹理图集采样。
fn cover(index: usize) -> ImageSource {
    let mut data = Vec::with_capacity(144 * 96 * 4);
    let colors = [0x529eaa, 0x486695, 0xc78156, 0x488b76, 0xdba165, 0x9e697d];
    let [r, g, b, _] = Color::hex(colors[index]).0;
    for y in 0..96 {
        for x in 0..144 {
            let phase = x as f32 / 23. + index as f32;
            let shade = if y as f32 > 72. + phase.sin() * 11. {
                0.42
            } else if y as f32 > 50. + (phase * 1.7).sin() * 9. {
                0.76
            } else if (x - 98_i32).pow(2) + (y - 27_i32).pow(2) < 14 * 14 {
                0.
            } else {
                1. + y as f32 / 130.
            };
            let rgb = if shade == 0. {
                [255, 239, 201]
            } else {
                [r, g, b].map(|v| (v as f32 * shade) as u8)
            };
            data.extend_from_slice(&rgb);
            data.push(255);
        }
    }
    ImageSource::rgba(144, 96, data)
}

/// 输入、剪贴板、无障碍和密码保护的交互验证窗口。
#[wasm_bindgen]
pub fn editing(font: Vec<u8>, width: f32, height: f32, scale: f32) -> Result<WebWindow, String> {
    let family = font::load(font).map_err(|e| e.to_string())?.remove(0);
    WebWindow::mount(width, height, scale, move || {
        let draft = signal(String::new());
        let secret = signal(String::new());
        let checked = signal(false);
        column().font_family(family).padding(20).gap(12).align(Align::Start)
            .background(Color::WHITE)
            .child(text_field(draft).accessibility_name("Title").width(260).height(36))
            .child(text_field(secret).password(true).accessibility_name("Password").width(260).height(36))
            .child(checkbox(checked).label("Remember"))
            .child(button("Clear").on_click(move || draft.set(String::new())))
            .child(text(move || format!("Value: {}",draft.get())))
    })
}

/// 虚拟表格。用于核对文档端的逻辑行列位置、排序和活动单元格。
#[wasm_bindgen]
pub fn stock_grid(font: Vec<u8>, width: f32, height: f32, scale: f32) -> Result<WebWindow, String> {
    let family = font::load(font).map_err(|e| e.to_string())?.remove(0);
    WebWindow::mount(width, height, scale, move || {
        let sort = signal(None::<TableSort>);
        let rows = memo(move || {
            let mut values = (1..=10_000u32).collect::<Vec<_>>();
            if sort.get().is_some_and(|s| s.order == SortOrder::Descending) { values.reverse(); }
            values
        });
        column().font_family(family).background(Color::WHITE).padding(12)
            .child(table(rows, |v: &u32| *v)
                .column(TableColumn::new("SKU", |v: &u32| format!("A-{v:05}")).sort_key("code"))
                .column(TableColumn::new("Zone", |v: &u32| format!("B{}", v % 8 + 1)))
                .cell_selection(signal(None)).frozen_rows(1).sort(sort).accessibility_name("Stock").grow(1).min_height(0.))
    })
}
