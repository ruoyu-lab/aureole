//! 按逻辑顺序贪心断行。行内按双向层级重排片段，再分配对齐、字间伸展与盒子位置。
use super::*;

impl Layout {
    // 普通左起单行在宽度仍能容纳整行时，仅行尾可用空间变化。行内元素、悬挂
    // 空格和方向相关的定位仍需走完整断行。调用方保证没有绕排或字距回退。
    pub(crate) fn can_resize_plain_line(&self, width: f32) -> bool {
        let [line] = self.rows.as_slice() else {
            return false;
        };
        let m = &line.metrics;
        if !width.is_finite()
            || width < self.full.ceil()
            || self.align != Alignment::Start
            || !self.boxes.is_empty()
            || line.rtl
            || self.shaped.mixed
            || line.reason != BreakReason::None
            || m.inline_min_coord != 0.
            || m.hanging_advance != 0.
            || m.offset != 0.
        {
            return false;
        }
        true
    }

    pub(crate) fn resize_plain_line(&mut self, width: f32) {
        debug_assert!(self.can_resize_plain_line(width));
        self.rows[0].metrics.inline_max_coord = width;
    }

    pub fn break_all_lines(&mut self, width: Option<f32>) {
        self.reflow(0, 0., 0., width, |_, _, _| {
            Ok((0., width.unwrap_or(f32::MAX)))
        });
    }
    pub fn break_window(&mut self, skip: usize, y: f64, height: f64, width: f32) {
        self.reflow(skip, y, height, Some(width), |_, _, _| Ok((0., width)));
    }
    pub fn wrap_with(
        &mut self,
        width: f32,
        band: impl FnMut(f32, Option<f32>, usize) -> Result<(f32, f32), f32>,
    ) {
        self.reflow(0, 0., 0., Some(width), band);
    }
    fn reflow(
        &mut self,
        skip: usize,
        mut y: f64,
        head_height: f64,
        width: Option<f32>,
        mut band: impl FnMut(f32, Option<f32>, usize) -> Result<(f32, f32), f32>,
    ) {
        self.rows.clear();
        self.parts.clear();
        if self.rows.capacity() == 0 {
            self.rows.reserve_exact(1);
            self.parts.reserve_exact(self.shaped.segments.len());
        }
        self.width = 0.;
        self.full = 0.;
        let n = self.shaped.units.len();
        let mut start = self.unit_at(skip);
        if skip > 0 {
            self.place(
                0,
                start,
                BreakReason::Regular,
                0.,
                f32::MAX,
                y - head_height,
            );
        }
        loop {
            let mut actual = None;
            let (end, reason, h) = loop {
                let (x, room) = match band(y as f32, actual, self.rows.len()) {
                    Err(next) if next.is_finite() && next > y as f32 => {
                        y = next as f64;
                        actual = None;
                        continue;
                    }
                    Err(_) => (0., width.unwrap_or(f32::MAX)),
                    Ok(pair) => pair,
                };
                let (end, reason) = self.fit(start, room);
                let old_width = self.width;
                let old_full = self.full;
                let old_parts = self.parts.len();
                let height = self.place(start, end, reason, x, room, y);
                if actual.is_none()
                    && band(y as f32, Some(height), self.rows.len() - 1) != Ok((x, room))
                {
                    self.parts.truncate(old_parts);
                    self.rows.pop();
                    self.width = old_width;
                    self.full = old_full;
                    actual = Some(height);
                    continue;
                }
                break (end, reason, height);
            };
            y += h as f64;
            if end == n && reason != BreakReason::Explicit {
                break;
            }
            start = end;
        }
        self.height = y as f32;
        // 不限宽时先断出所有硬换行，按最宽行对齐。
        if width.is_none() {
            for row in &mut self.rows {
                let m = &mut row.metrics;
                m.inline_max_coord = self.full;
                let spare = (self.full - m.advance + m.hanging_advance).max(0.);
                let offset = alignment(self.align, row.rtl, spare);
                for p in &mut self.parts[row.parts.start as usize..row.parts.end as usize] {
                    p.x += offset - m.offset;
                }
                m.offset = offset;
            }
        }
    }

    fn fit(&self, start: usize, room: f32) -> (usize, BreakReason) {
        let units = &self.shaped.units;
        let mut pen = 0.;
        let mut last = start;
        for i in start..units.len() {
            let u = units[i];
            if u.has(HARD) {
                return (i + 1, BreakReason::Explicit);
            }
            if i > start && !u.has(JOINED) {
                let prev = units[i - 1];
                let kept = u.has(KEEP) && prev.has(KEEP) && prev.run == u.run;
                if (!kept && u.has(SOFT)) || u.has(OBJECT) || prev.has(OBJECT) {
                    last = i;
                }
            }
            pen += self.raw_advance(i);
            if pen > room && !u.has(TRIM) && i > start {
                if last > start {
                    return (last, BreakReason::Regular);
                }
                if u.has(KEEP) && !u.has(JOINED) {
                    return (i, BreakReason::Regular);
                }
            }
        }
        (units.len(), BreakReason::None)
    }

    fn place(
        &mut self,
        start: usize,
        end: usize,
        reason: BreakReason,
        left: f32,
        room: f32,
        y: f64,
    ) -> f32 {
        let p = &self.shaped;
        let units = &p.units;
        let rtl = units.get(start).is_some_and(|u| u.has(BASE_RTL));
        let mut strut = p.base;
        let mut before = strut.above;
        let mut after = strut.below;
        let mut min_height = 0f32;
        let mut stretch_until = end;
        while stretch_until > start && units[stretch_until - 1].has(TRIM | HARD) {
            stretch_until -= 1;
        }
        let mut width = 0.;
        let mut advance = 0.;
        let mut spaces = 0;
        let first = self.parts.len();
        let mut max_level = 0;
        let mut min_odd = u8::MAX;
        let mut i = start;
        while i < end {
            let u = units[i];
            let seg = &p.segments[u.run as usize];
            let level = if p.mixed && i >= stretch_until {
                u8::from(rtl)
            } else {
                seg.level
            };
            max_level = max_level.max(level);
            if level % 2 == 1 {
                min_odd = min_odd.min(level);
            }
            let from = i;
            let mut part_width = 0.;
            if u.has(OBJECT) {
                let b = self.boxes[u.glyph as usize];
                match b.vertical_align {
                    VerticalAlign::Top | VerticalAlign::Bottom => {
                        min_height = min_height.max(b.height)
                    }
                    _ => {
                        let up = above(b, p.base);
                        before = before.max(up);
                        after = after.max(b.height - up);
                    }
                }
            } else {
                before = before.max(seg.strut.above);
                after = after.max(seg.strut.below);
                strut.ascent = strut.ascent.max(seg.strut.ascent);
                strut.descent = strut.descent.max(seg.strut.descent);
            }
            loop {
                let adv = self.raw_advance(i);
                advance += adv;
                part_width += adv;
                if i < stretch_until {
                    width = advance;
                    spaces += usize::from(units[i].has(SPACE));
                }
                i += 1;
                if i == end || units[i].run != u.run || p.mixed && i == stretch_until {
                    break;
                }
            }
            self.parts.push(Part {
                units: from as u32..i as u32,
                x: 0.,
                advance: part_width,
                y: 0.,
                rtl: level % 2 == 1,
            });
        }
        // 自动折行时行尾空格全部悬挂。段末和硬换行之前仅悬挂超出可用宽度的部分。
        if reason != BreakReason::Regular {
            width = width.max(advance.min(room));
        }
        let parts = &mut self.parts[first..];
        // UAX #9 L2，每次反转至少该层级的连续片段。行尾空白按段落方向处理。
        for level in (min_odd..=max_level).rev() {
            let mut a = 0;
            for j in 0..=parts.len() {
                let lv = if j == parts.len() {
                    0
                } else {
                    let at = parts[j].units.start as usize;
                    if at >= stretch_until {
                        u8::from(rtl)
                    } else {
                        p.segments[units[at].run as usize].level
                    }
                };
                if lv < level {
                    parts[a..j].reverse();
                    a = j + 1;
                }
            }
        }
        let height = (before + after).max(min_height);
        let mut baseline = y as f32 + before;
        let mut top = y as f32;
        let mut bottom = (y + height as f64) as f32;
        if p.round {
            baseline = baseline.round();
            top = top.round();
            bottom = bottom.round();
        }
        let available = if room == f32::MAX { width } else { room };
        let spare = (available - width).max(0.);
        let justify =
            if self.align == Alignment::Justify && reason == BreakReason::Regular && spaces > 0 {
                spare / spaces as f32
            } else {
                0.
            };
        let offset = if justify > 0. {
            0.
        } else {
            alignment(self.align, rtl, spare)
        };
        let mut x = left + offset;
        for part in parts.iter_mut() {
            part.x = x;
            let at = part.units.start as usize;
            let u = units[at];
            if u.has(OBJECT) {
                let b = self.boxes[u.glyph as usize];
                part.y = match b.vertical_align {
                    VerticalAlign::Top => top,
                    VerticalAlign::Bottom => bottom - b.height,
                    _ => baseline - above(b, p.base),
                };
            }
            if justify > 0. && at < stretch_until {
                let count = units[at..(part.units.end as usize).min(stretch_until)]
                    .iter()
                    .filter(|u| u.has(SPACE))
                    .count();
                part.advance += justify * count as f32;
            }
            x += part.advance;
        }
        self.width = self.width.max(width);
        self.full = self.full.max(advance);
        let metrics = LineMetrics {
            line_height: height,
            baseline,
            offset,
            advance,
            hanging_advance: advance - width,
            inline_min_coord: left,
            inline_max_coord: left + available,
            block_min_coord: top,
            block_max_coord: bottom,
            content_block_min_coord: baseline
                - if p.round {
                    strut.ascent.round()
                } else {
                    strut.ascent
                },
            content_block_max_coord: baseline
                + if p.round {
                    strut.descent.round()
                } else {
                    strut.descent
                },
        };
        self.rows.push(Row {
            units: start as u32..end as u32,
            parts: first as u32..self.parts.len() as u32,
            metrics,
            reason,
            rtl,
            justify,
            stretch_until: stretch_until as u32,
        });
        height
    }
}
fn above(b: InlineBox, s: Strut) -> f32 {
    match b.vertical_align {
        VerticalAlign::Baseline => b.baseline.unwrap_or(b.height),
        VerticalAlign::Center => (b.height + s.x_height) * 0.5,
        VerticalAlign::TextTop => s.ascent,
        VerticalAlign::TextBottom => b.height - s.descent,
        VerticalAlign::Top | VerticalAlign::Bottom => 0.,
    }
}
fn alignment(align: Alignment, rtl: bool, spare: f32) -> f32 {
    match align {
        Alignment::Center => spare * 0.5,
        Alignment::End if !rtl => spare,
        Alignment::Start | Alignment::Justify if rtl => spare,
        _ => 0.,
    }
}
