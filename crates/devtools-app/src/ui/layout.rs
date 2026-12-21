//! 选中节点的实时布局图。所有坐标均来自应用端布局，缩放仅用于画图。
use super::{element, theme};
use crate::model::{Model, display_kind};
use aureole::prelude::*;
use devtools::protocol::LayoutMap;

type Box2 = [f32; 4];

fn dims([w, h]: [f32; 2]) -> String {
    format!("{} × {}", number(w), number(h))
}

fn number(n: f32) -> f32 {
    (n * 100.).round() / 100.
}

fn outside([x, y, w, h]: Box2, [width, height]: [f32; 2]) -> bool {
    x < -0.01 || y < -0.01 || x + w > width + 0.01 || y + h > height + 0.01
}

// 正数是间距，负数是重叠长度（包括一方完全包含另一方的情况）。
fn separation(a: Box2, b: Box2) -> [f32; 2] {
    std::array::from_fn(|i| a[i].max(b[i]) - (a[i] + a[2 + i]).min(b[i] + b[2 + i]))
}

fn axis(label: &str, space: f32) -> String {
    let space = number(space);
    if space < 0. {
        format!("{label}重叠 {}", -space)
    } else if space > 0. {
        format!("{label}间距 {space}")
    } else {
        format!("{label}相接")
    }
}

#[derive(Clone, Copy)]
struct Diagram {
    model: Model,
    owner: u64,
    measure: Signal<bool>,
    pair: Signal<[Option<u64>; 2]>,
}

impl Diagram {
    fn read<T: Default>(self, f: impl FnOnce(&LayoutMap) -> T) -> T {
        self.model.detail.with(|detail| {
            detail.as_ref().filter(|d| d.id == self.owner).and_then(|d| d.layout.as_ref()).map(f).unwrap_or_default()
        })
    }

    fn label(self, id: u64) -> String {
        self.model.nodes.with(|nodes| {
            nodes
                .iter()
                .find(|n| n.id == id)
                .map_or_else(|| format!("#{id}"), |n| n.name.as_ref().map_or_else(|| display_kind(n), |name| format!("#{name}")))
        })
    }

    fn activate(self, id: u64) {
        if !self.measure.get_untracked() {
            self.model.point_at(None);
            self.model.select_element(id);
            return;
        }
        let previous = self.pair.get_untracked()[0];
        let live = self.read(|m| m.children.iter().any(|(key, _)| Some(*key) == previous));
        self.pair.update(|pair| {
            *pair = match *pair {
                [Some(a), None] if live && a != id => [Some(a), Some(id)],
                _ => [Some(id), None],
            };
        });
    }

    fn pair_for(self, map: &LayoutMap) -> Option<(Box2, Box2)> {
        let [first, second] = self.pair.get();
        let find = |key| map.children.iter().find(|(id, _)| *id == key).map(|(_, r)| *r);
        let a = first?;
        let b = second.filter(|&id| find(id).is_some()).or_else(|| self.model.hover.get())?;
        (a != b).then_some((find(a)?, find(b)?))
    }

    fn reading(self) -> String {
        self.read(|map| {
            if self.measure.get() {
                if let Some((a, b)) = self.pair_for(map) {
                    let [x, y] = separation(a, b);
                    return format!("{}   ·   {}   px", axis("横向", x), axis("纵向", y));
                }
                let first = self.pair.get()[0];
                return if map.children.iter().any(|(id, _)| first == Some(*id)) {
                    "指向第二项预览，点击固定结果".to_owned()
                } else {
                    "在图中或下方列表中选择两项".to_owned()
                };
            }
            if let Some((i, (_, [x, y, w, h]))) =
                map.children.iter().enumerate().find(|(_, (id, _))| self.model.hover.get() == Some(*id))
            {
                return format!("{}    X {}    Y {}    {} px", i + map.start + 1, number(*x), number(*y), dims([*w, *h]));
            }
            let count = map.children.iter().filter(|(_, r)| outside(*r, map.size)).count();
            if count > 0 {
                format!("本页有 {count} 项超出外框，红色标出")
            } else if map.total == 0 {
                "该元素没有直接子项".into()
            } else {
                "悬停联动应用高亮，点击查看子项".into()
            }
        })
    }

    fn plot(self) -> Element {
        let hits = CanvasHits::new();
        let bounds = signal(Rect::default());
        // 命中编号必须对应实际画出的那一帧，不能按下一份快照的数组下标选中别的元素。
        let drawn = signal(Vec::<u64>::new());
        let hit = move |p| hits.at_untracked(p).and_then(|i| drawn.with_untracked(|ids| ids.get(i).copied()));
        canvas(move |cx| {
            let Some(detail) = self.model.detail.get().filter(|d| d.id == self.owner) else { return };
            let Some(map) = &detail.layout else { return };
            let [width, height] = cx.size();
            const PAD: f32 = 16.;
            if width <= 2. * PAD || height <= 2. * PAD {
                return;
            }
            let [w, h] = map.size;
            let (mut x0, mut y0, mut x1, mut y1) = (0_f32, 0_f32, w, h);
            for (_, [x, y, cw, ch]) in &map.children {
                x0 = x0.min(*x);
                y0 = y0.min(*y);
                x1 = x1.max(x + cw);
                y1 = y1.max(y + ch);
            }
            let scale = ((width - 2. * PAD) / (x1 - x0).max(1.)).min((height - 2. * PAD) / (y1 - y0).max(1.));
            let ox = (width - (x1 + x0) * scale) / 2.;
            let oy = (height - (y1 + y0) * scale) / 2.;
            let project = |[x, y, w, h]: Box2| [ox + x * scale, oy + y * scale, w * scale, h * scale];
            let [top, right, bottom, left] = detail.padding;
            cx.fill_rect(ox, oy, w * scale, h * scale, theme::padding_band());
            let [x, y, cw, ch] = project([left, top, (w - left - right).max(0.), (h - top - bottom).max(0.)]);
            cx.fill_rect(x, y, cw, ch, theme::pane());
            cx.stroke_rect(ox, oy, w * scale, h * scale, 1., theme::ink3());
            let hover = self.model.hover.get();
            let pins = self.pair.get();
            let mut ids = Vec::with_capacity(map.children.len());
            for (i, &(id, bounds)) in map.children.iter().enumerate() {
                let [x, y, w, h] = project(bounds);
                if w <= 0. || h <= 0. {
                    continue;
                }
                let on = Some(id) == hover || pins.contains(&Some(id));
                let overflow = outside(bounds, map.size);
                let color = if overflow { theme::warn() } else { theme::mark() };
                cx.fill_rect(x, y, w, h, color.with_alpha(if on { 0.28 } else { 0.09 }));
                cx.stroke_rect(x, y, w, h, if on { 2. } else { 1. }, color.with_alpha(if on || overflow { 1. } else { 0.56 }));
                let label = self.label(id);
                let index = map.start + i + 1;
                if w >= 26. && h >= 18. {
                    let style = CanvasTextStyle::new(11.5)
                        .font_weight(600.)
                        .color(if on || overflow { theme::ink() } else { theme::ink2() })
                        .align(Align::Center, Align::Center)
                        .tabular_numbers(true);
                    let title = format!("{index}  {label}");
                    let title = if w >= 78. && cx.text_metrics(&title, &style).is_some_and(|m| m.width + 16. <= w) {
                        title
                    } else {
                        index.to_string()
                    };
                    let size = dims([bounds[2], bounds[3]]);
                    let show_size = h >= 48. && cx.text_metrics(&size, &style).is_some_and(|m| m.width + 16. <= w);
                    cx.text(x + w * 0.5, y + h * 0.5 - if show_size { 9. } else { 0. }, title, &style);
                    if show_size {
                        cx.text(x + w * 0.5, y + h * 0.5 + 9., size, &style.font_weight(400.).color(theme::ink()));
                    }
                }
                cx.hit_rect(ids.len(), x, y, w, h);
                cx.hit_accessibility_name(ids.len(), label);
                ids.push(id);
            }
            drawn.set_if_changed(ids);
            if let Some((a, b)) = self.pair_for(map) {
                let (a, b) = (project(a), project(b));
                let ends = |i: usize| {
                    let start = a[i].max(b[i]);
                    let end = (a[i] + a[2 + i]).min(b[i] + b[2 + i]);
                    if end >= start {
                        [(start + end) / 2.; 2]
                    } else if a[i] < b[i] {
                        [end, start]
                    } else {
                        [start, end]
                    }
                };
                let [l, r] = ends(0);
                let [t, bottom] = ends(1);
                if l == r && t == bottom {
                    let [dx, dy] = separation(a, b);
                    cx.fill_rect(l + dx / 2., t + dy / 2., -dx, -dy, theme::mark().with_alpha(0.35));
                } else {
                    cx.polyline(&[[l, t], [r, t], [r, bottom]], Stroke::new(1.5), theme::ink());
                    for (x, y) in [(l, t), (r, bottom)] {
                        cx.fill_round_rect(x - 2., y - 2., 4., 4., 2., theme::ink());
                    }
                }
            }
        })
        .name("layout-map")
        .canvas_hits(hits)
        .report_bounds(bounds)
        .height(move || {
            self.read(|m| {
                let available = (bounds.get().width - 32.).max(1.);
                (available * m.size[1] / m.size[0].max(1.) + 32.).clamp(104., 208.)
            })
        })
        .background(theme::chrome)
        .radius(8)
        .clip(true)
        .cursor(move || if self.measure.get() { Cursor::Crosshair } else { Cursor::Pointer })
        .on_pointer_move(move |e: &PointerEvent| self.model.point_at(hit(e.position)))
        .on_hover(move |inside| {
            if !inside {
                self.model.point_at(None);
            }
        })
        .on_click(move |e: &ClickEvent| {
            if let Some(id) = hit(e.position) {
                self.activate(id);
            }
        })
    }

    fn item(self, id: u64) -> Element {
        let info = memo(move || {
            self.read(|m| {
                m.children
                    .iter()
                    .enumerate()
                    .find(|(_, (key, _))| *key == id)
                    .map(|(i, (_, r))| (m.start + i + 1, *r, outside(*r, m.size)))
            })
        });
        let selected = move || self.pair.get().contains(&Some(id));
        row()
            .name(format!("layout-item-{id}"))
            .height(28)
            .padding_x(6)
            .gap(8)
            .align(Align::Center)
            .radius(5)
            .font_size(12.)
            .focusable(true)
            .accessibility_role(Role::Button)
            .accessibility_name(move || self.label(id))
            .background(move || {
                if selected() {
                    theme::mark_soft()
                } else if self.model.hover.get() == Some(id) {
                    theme::hover()
                } else {
                    Color::TRANSPARENT
                }
            })
            .cursor(Cursor::Pointer)
            .on_hover(move |inside| {
                if inside {
                    self.model.point_at(Some(id));
                } else if self.model.hover.get_untracked() == Some(id) {
                    self.model.point_at(None);
                }
            })
            .on_click(move || self.activate(id))
            .child(
                text(move || info.get().map_or_else(String::new, |(i, ..)| i.to_string()))
                    .width(24)
                    .font_family(theme::mono)
                    .color(move || if info.get().is_some_and(|t| t.2) { theme::warn() } else { theme::mark() }),
            )
            .child(text(move || self.label(id)).grow(1).min_width(0).max_lines(1).color(theme::ink))
            .child(
                text(move || info.get().map_or_else(String::new, |(_, [x, y, _, _], _)| format!("{}, {}", number(x), number(y))))
                    .font_family(theme::mono)
                    .font_size(11.5)
                    .color(theme::ink2)
                    .shrink(0),
            )
            .child(
                text(move || info.get().map_or_else(String::new, |(_, [_, _, w, h], _)| dims([w, h])))
                    .font_family(theme::mono)
                    .font_size(11.5)
                    .color(theme::ink2)
                    .shrink(0),
            )
    }

    fn page(self) -> Element {
        let inspector = self.model;
        let head = row()
            .align(Align::Center)
            .gap(8)
            .child(
                text(move || self.read(|m| m.mode.clone()))
                    .font_family(theme::mono)
                    .font_size(13)
                    .font_weight(600)
                    .color(theme::mark),
            )
            .child(
                text(move || self.read(|m| format!("{} px", dims(m.size))))
                    .color(theme::ink)
                    .font_size(13)
                    .max_lines(1)
                    .grow(1)
                    .min_width(0),
            )
            .child(
                theme::button(
                    "layout-measure",
                    "测距",
                    move || self.measure.get(),
                    move || {
                        self.pair.set([None; 2]);
                        self.measure.update(|v| *v = !*v);
                    },
                )
                .height(26)
                .padding_x(10)
                .font_size(12.5),
            );
        let chart = column()
            .padding_x(20)
            .padding_y(14)
            .gap(8)
            .child(head)
            .child_when(move || self.read(|m| m.simplified), || {
                text("该容器使用了简化布局。请检查尺寸参照、跨格和对齐约束。")
                    .name("layout-fallback").color(theme::warn).font_size(12)
            })
            .child(self.plot())
            .child(
                text(move || self.reading())
                    .name("layout-reading")
                    .color(move || {
                        if self.measure.get() {
                            theme::ink()
                        } else if self.read(|m| m.children.iter().any(|(_, r)| outside(*r, m.size))) {
                            theme::warn()
                        } else {
                            theme::ink2()
                        }
                    })
                    .font_size(12)
                    .max_lines(1),
            )
            .child(
                text(move || {
                    self.read(|m| {
                        format!(
                            "窗口 {}   ·   {}×   ·   {}",
                            dims(m.viewport),
                            number(m.scale),
                            if m.viewport[0] > m.viewport[1] {
                                "横向"
                            } else if m.viewport[0] < m.viewport[1] {
                                "纵向"
                            } else {
                                "正方形"
                            }
                        )
                    })
                })
                .name("layout-viewport")
                .font_size(11.5)
                .color(theme::ink2),
            )
            .child_when(
                move || self.read(|m| m.container.is_some()),
                move || {
                    text(move || self.read(|m| format!("当前容器   {}", m.container.as_deref().unwrap_or_default())))
                        .font_size(12)
                        .color(theme::ink2)
                },
            )
            .child_when(
                move || self.read(|m| m.ancestor.is_some()),
                move || {
                    theme::link(
                        "layout-ancestor",
                        move || {
                            self.read(|m| {
                                m.ancestor
                                    .as_ref()
                                    .map_or_else(String::new, |(_, name, size)| format!("上级容器   {name}   ·   {}", dims(*size)))
                            })
                        },
                        move || {
                            if let Some(id) = self.read(|m| m.ancestor.as_ref().map(|a| a.0)) {
                                inspector.select_element(id);
                            }
                        },
                    )
                    .font_size(12)
                },
            );
        let mut page = column().child(chart).child(theme::hline());
        page = page.child_when(
            move || self.read(|m| m.total > 0),
            move || {
                let pager = row()
                    .gap(8)
                    .align(Align::Center)
                    .child_when(
                        move || self.read(|m| m.start > 0),
                        move || {
                            theme::small_button("layout-prev", "上一页", move || {
                                inspector.layout_page(self.owner, self.read(|m| m.start.saturating_sub(1)));
                            })
                        },
                    )
                    .child_when(
                        move || self.read(|m| m.start + m.children.len() < m.total),
                        move || {
                            theme::small_button("layout-next", "下一页", move || {
                                inspector.layout_page(self.owner, self.read(|m| m.start + m.children.len()));
                            })
                        },
                    );
                let rows = column().gap(2).each(
                    move || self.read(|m| m.children.iter().map(|(id, _)| *id).collect::<Vec<_>>()),
                    |id| *id,
                    move |id| self.item(id),
                );
                theme::section("直接子项", move || self.read(|m| format!("{} 项    ·    位置 / 尺寸", m.total)), rows.child(pager))
            },
        );
        let keys = move || {
            inspector.detail.with(|d| {
                d.iter()
                    .flat_map(|d| d.props.iter())
                    .filter(|p| {
                        matches!(
                            p.name.as_str(),
                            "width"
                                | "height"
                                | "gap_x"
                                | "gap_y"
                                | "direction"
                                | "align"
                                | "justify"
                                | "wrap"
                                | "columns"
                                | "rows"
                                | "grid_flow"
                                | "grid_areas"
                                | "grid_column"
                                | "margin_left" | "margin_top" | "margin_right" | "margin_bottom"
                                | "padding_top" | "padding_bottom" | "padding_left" | "padding_right"
                                | "inset_left" | "inset_top" | "inset_right" | "inset_bottom"
                                | "translation_x" | "translation_y" | "sticky_left" | "sticky_top" | "sticky_right" | "sticky_bottom"
                                | "grid_row"
                        ) && (p.in_code || p.source != devtools::protocol::Source::Default)
                    })
                    .map(|p| p.name.clone())
                    .collect::<Vec<_>>()
            })
        };
        page.child_when(
            move || !keys().is_empty(),
            move || {
                theme::section(
                    "布局属性",
                    "拖动属性名或点击数值",
                    column().font_family(theme::mono).font_size(12.5).each(
                        keys,
                        |k| k.clone(),
                        move |k| element::prop_line(inspector, k, 0.),
                    ),
                )
            },
        )
    }
}

pub(super) fn view(model: Model, id: u64) -> Element {
    column().child_keyed(
        move || model.detail.with(|d| d.as_ref().and_then(|d| d.layout.as_ref().map(|m| m.start))),
        move |start| {
            if start.is_none() {
                return theme::empty("读取布局…").margin(16);
            }
            Diagram { owner: id, model, measure: signal(false), pair: signal([None; 2]) }.page()
        },
    )
}
