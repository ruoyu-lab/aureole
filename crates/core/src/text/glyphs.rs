//! 遍历已排版的字形，复用图集条目和绘制缓存。

use super::*;

impl TextSystem {
    /// 为一段已排版的文字生成字形图元。`origin` 是内容区左上角（布局坐标），
    /// `world` 是元素的累积变换。`spans` 是富文本各段的颜色（按刷子查，普通文字是空的）
    pub fn push_glyphs(
        &mut self,
        layout: &Layout,
        origin: [f32; 2],
        world: &Affine,
        ink: Ink,
        spans: &[SpanInk],
        quads: &mut Vec<Quad>,
    ) {
        self.walk_glyphs(layout, 0..usize::MAX, origin, world, ink, spans, quads, None, None);
    }

    /// 这里是整个 crate 唯一遍历排版字形的地方：它的字形迭代器只有一处调用时才内联进这个循环，多一处
    /// （哪怕是很少走的路）绘制文字就慢两到五成（实测，`绕排`、`改全部富文本里绑定的颜色` 那几个场景）。所以要一个个字形的
    /// 别的地方（字符网格整形）也从这里拿：给 `visit` 时不生成图元，每段字形收到一次 [`GlyphEvent`]。
    /// 交给 `visit` 的都是拷贝的值，不是 `run` 的引用：`run` 的地址一旦传出去，编译器就不能把它拆进寄存器，绘制文字慢 3% 到 6%（实测）。
    /// `lines` 是走哪几行（输入框的长段分块排版时，一份排版里有几行不归它画）
    pub(super) fn walk_glyphs(
        &mut self,
        layout: &Layout,
        lines: Range<usize>,
        origin: [f32; 2],
        world: &Affine,
        ink: Ink,
        spans: &[SpanInk],
        quads: &mut Vec<Quad>,
        mut pens: Option<&mut Vec<commands::Pen>>,
        mut visit: Option<GlyphVisitor<'_>>,
    ) {
        let opacity = ink.opacity;
        let scale = self.scale;
        // 给了 `visit` 时当成不对齐来走：判断放在不对齐的那个分支里，绘制对齐的文字时循环里一条指令也不多
        let snap = world.is_translation() && visit.is_none();
        // 有放大变换时按 0.25 倍档位量化提高字形栅格化分辨率，避免节点画布等缩放场景字形拉伸发糊；
        // 纯平移路径保持 `raster_scale == scale`，零额外开销。
        let raster_scale = if snap || visit.is_some() {
            scale
        } else {
            let [a, b, c, d] = world.linear;
            let t_scale = a.hypot(b).max(c.hypot(d));
            if t_scale > 1.01 {
                let boost = ((t_scale * 4.0).ceil() * 0.25).clamp(1.0, 4.0);
                scale * boost
            } else {
                scale
            }
        };
        for line in layout.lines().take(lines.end).skip(lines.start) {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(run) = item else { continue };
                // 富文本里自己有颜色的段用纯色（不铺整段的渐变），悬停的链接加下划线
                let (color, gradient, hover_line, dy) = match spans.get((run.style().brush as usize).wrapping_sub(1)) {
                    Some(&SpanInk { color: Some(color), underline, dy }) => (color, 0, underline, dy),
                    Some(&SpanInk { color: None, underline, dy }) => (ink.color, ink.gradient, underline, dy),
                    None => (ink.color, ink.gradient, false, 0.0),
                };
                let font = run.run().font();
                let logical_size = run.run().font_size();
                let effective_scale = if raster_scale > scale && logical_size > 0.0 {
                    let max_px = 256.0_f32.max(logical_size * scale);
                    raster_scale.min(max_px / logical_size)
                } else {
                    scale
                };
                let size = logical_size * effective_scale;
                let synthesis = run.run().synthesis();
                let embolden = synthesis.embolden();
                // 字体没有斜体时合成：栅格化时按这个角度倾斜轮廓
                let skew = synthesis.skew().map_or(0, |degrees| degrees.round() as i8);

                if visit.is_some() {
                    visit_event(&mut visit, GlyphEvent::Run { source: *run.run(), offset: run.offset(), baseline: run.baseline() });
                }
                for glyph in run.positioned_glyphs() {
                    let pen = [origin[0] + glyph.x, origin[1] + glyph.y + dy];
                    // 对齐到物理像素：x 保留亚像素档位，y 取整
                    let (physical, subpixel) = if snap {
                        let [x, y] = world.apply(pen);
                        let (x, y) = (x * scale, y * scale);
                        let (whole, bin) = commands::snap_x(x);
                        ([whole, y.round()], bin)
                    } else {
                        if visit.is_some() {
                            visit_event(&mut visit, GlyphEvent::Glyph(glyph));
                            continue;
                        }
                        ([0.0, 0.0], 0)
                    };
                    #[cfg(feature = "glyph-probe")]
                    if snap {
                        crate::testing::glyph_probe::record(
                            font, glyph.id, size, physical, subpixel as f32 / SUBPIXEL_BINS,
                        );
                    }
                    let key = GlyphKey {
                        font: font.id,
                        index: font.index,
                        glyph: glyph.id,
                        size: size.to_bits(),
                        subpixel,
                        coords: font.coords_hash,
                        embolden,
                        skew,
                    };
                    let entry = self.entry(key, font, size, subpixel as f32 / SUBPIXEL_BINS);
                    if let Some(pens) = &mut pens {
                        pens.push(commands::Pen {
                            x: glyph.x, y: glyph.y,
                            left: entry.map_or(0, |e| e.left), top: entry.map_or(0, |e| e.top),
                            bin: subpixel, visible: entry.is_some(),
                        });
                    }
                    let Some(entry) = entry else { continue };

                    let (w, h) = (entry.width as f32 / effective_scale, entry.height as f32 / effective_scale);
                    let colored = entry.kind == AtlasKind::Color;
                    let mut quad = if snap {
                        let x = (physical[0] + entry.left as f32) / scale;
                        let y = (physical[1] - entry.top as f32) / scale;
                        Quad::glyph(x, y, w, h, entry.uv, color, colored)
                    } else {
                        // 有缩放旋转：在布局坐标里放好，再整体变换（中心变换，矩阵绕中心）
                        let x = pen[0] + entry.left as f32 / effective_scale;
                        let y = pen[1] - entry.top as f32 / effective_scale;
                        let [cx, cy] = world.apply([x + w * 0.5, y + h * 0.5]);
                        let mut quad = Quad::glyph(cx - w * 0.5, cy - h * 0.5, w, h, entry.uv, color, colored);
                        quad.transform = world.linear;
                        quad
                    };
                    quad.opacity = opacity;
                    if !colored {
                        quad.gradient = gradient;
                    }
                    quads.push(quad);
                }

                if visit.is_some() {
                    continue;
                }

                // 下划线：位置和粗细取字体自带的度量。删除线按字号定：中心在基线上方 0.35 倍字号（汉字字身、大写字母的正中），
                // 粗细是字号的 6%、至少 1 逻辑像素。字体自带的位置按拉丁小写字母定，回退的中文字体里偏低、只有半个像素粗，
                // 穿在汉字下部的横画里看不出来；按字号定，中英混排时各段（不同的字体）也是同一条直线
                let style = run.style();
                let metrics = run.run().font_metrics();
                let font_size = logical_size;
                let strike = (font_size * 0.06).max(1.0);
                let underline = match &style.underline {
                    Some(d) => Some((d.offset.unwrap_or(metrics.underline_offset), d.size.unwrap_or(metrics.underline_size))),
                    None => hover_line.then_some((metrics.underline_offset, metrics.underline_size)),
                };
                let strikethrough = style.strikethrough.as_ref().map(|d| {
                    (d.offset.unwrap_or(font_size * 0.35 + strike * 0.5), d.size.unwrap_or(strike))
                });
                for (offset, size) in [underline, strikethrough].into_iter().flatten() {
                    let size = size.max(1.0 / scale);
                    let mut rect = [origin[0] + run.offset(), origin[1] + run.baseline() - offset, run.advance(), size];
                    if snap {
                        // 对齐物理像素，线条才清晰
                        let [x, y] = world.apply([rect[0], rect[1]]);
                        let height = (size * scale).round().max(1.0) / scale;
                        rect = [x, (y * scale).round() / scale, rect[2], height];
                    } else {
                        let [cx, cy] = world.apply([rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5]);
                        rect = [cx - rect[2] * 0.5, cy - rect[3] * 0.5, rect[2], rect[3]];
                    }
                    let mut quad = Quad::new(rect[0], rect[1], rect[2], rect[3]).fill(color).opacity(opacity);
                    quad.gradient = gradient;
                    if !snap {
                        quad.transform = world.linear;
                    }
                    quads.push(quad);
                }
            }
        }
    }

    /// 和 [`Self::push_glyphs`] 一样，但先看 `cache`：排版没变（变了时持有的一方已经清掉）、生成的条件也一样时
    /// 直接拷贝上次的图元。`shift` 是拷贝时整体往下挪的距离：输入框的段按段顶为 0 生成，拷贝时挪到段顶，
    /// 前面的段长高、变矮时后面的段不用重新生成（只在只有平移、对齐物理像素时用，见 `editor/document.rs`）。
    /// `place` 是拷贝出去的图元的层号和裁剪（画在自己的内容层里的多行输入框）；`[0, 0]` 时由绘制遍历设。
    /// `lines` 是生成排版的哪几行（整个排版时是 `0..usize::MAX`）
    pub fn push_glyphs_cached(
        &mut self,
        cache: &mut GlyphQuads,
        layout: &Layout,
        lines: Range<usize>,
        origin: [f32; 2],
        world: &Affine,
        ink: Ink,
        spans: &[SpanInk],
        shift: f32,
        place: [u32; 2],
        quads: &mut Vec<Quad>,
    ) {
        let stamp = GlyphStamp { origin, world: *world, ink, scale: self.scale, atlas: self.atlas_generation, forgotten: self.forgotten };
        if cache.stamp != Some(stamp) || cache.spans != spans {
            cache.quads.clear();
            self.walk_glyphs(layout, lines, origin, world, ink, spans, &mut cache.quads, None, None);
            self.generated += cache.quads.len();
            cache.spans.clear();
            cache.spans.extend_from_slice(spans);
            // 图集这一帧放不下了：生成的不完整（扩大图集后整帧重画），不留
            cache.stamp = self.full.is_none().then_some(stamp);
        }
        // 整块拷贝，再一遍改纵坐标、层号和裁剪（逐个构造图元再放进去慢得多）
        let start = quads.len();
        quads.extend_from_slice(&cache.quads);
        if shift != 0.0 || place != [0, 0] {
            for q in &mut quads[start..] {
                q.rect[1] += shift;
                q.layer = place[0];
                q.clip = place[1];
            }
        }
    }

    /// 查缓存，没有就栅格化并放进图集。查缓存是绘制文字最热的一步，一定内联进调用的地方
    /// （文字和字符网格两处调用时编译器不再自己内联，绘制一万字慢一倍）
    #[inline(always)]
    pub(super) fn entry(&mut self, key: GlyphKey, font: &FontData, size: f32, offset: f32) -> Option<GlyphEntry> {
        match self.glyphs.get(&key) {
            Some(entry) => *entry,
            None => self.rasterize(key, font, size, offset),
        }
    }

    /// 栅格化一个字形放进图集（缓存里没有时）
    #[cold]
    #[inline(never)]
    fn rasterize(&mut self, key: GlyphKey, font: &FontData, size: f32, offset: f32) -> Option<GlyphEntry> {
        if self.full.is_some() {
            return None;
        }
        let request = GlyphRequest {
            glyph: key.glyph,
            size,
            offset,
            embolden: key.embolden,
            #[cfg(target_os = "macos")]
            smooth: !self.custom_fonts.contains(&key.font),
            skew: key.skew,
        };
        let entry = match self.rasterizer.render(&font.parsed, &request) {
            Some(image) => {
                let kind = if image.color { AtlasKind::Color } else { AtlasKind::Mask };
                let Some(uv) = self.atlas.insert(kind, image.width, image.height, image.data) else {
                    self.full = Some(kind);
                    return None;
                };
                Some(GlyphEntry { kind, uv, left: image.left, top: image.top, width: image.width, height: image.height })
            }
            None => None,
        };
        self.glyphs.insert(key, entry);
        entry
    }
}

/// 遍历字形时交给观察者的（[`TextSystem::walk_glyphs`]）：一段字形开始（用的字体，笔的起点和基线），和放好位置的每个字形。
/// 现在只有字符网格看这些字段
#[cfg_attr(not(feature = "char-grid"), allow(dead_code))]
pub(super) enum GlyphEvent<'a> {
    Run { source: crate::typeset::Run<'a>, offset: f32, baseline: f32 },
    Glyph(crate::typeset::Glyph),
}

/// 遍历字形的观察者
pub(super) type GlyphVisitor<'a> = &'a mut dyn for<'b> FnMut(GlyphEvent<'b>);

/// 交给观察者。放在循环外面：绘制文字时这条路不走，别占循环里的地方
#[cold]
#[inline(never)]
fn visit_event(visit: &mut Option<GlyphVisitor<'_>>, event: GlyphEvent<'_>) {
    if let Some(visit) = visit {
        visit(event);
    }
}
