//! 事件、帧、动画与信号写入的时间线。

use super::*;

/// 在选中帧及其之前的慢帧里反复出现的原因，耗时指整帧，并非该元素独占时间。
#[derive(Debug, PartialEq)]
pub struct SlowCause {
    /// 能定位到的元素。
    pub node: Option<u64>,
    /// 元素名称、阶段与属性。
    pub label: String,
    /// 出现过该原因的超预算帧数。
    pub frames: usize,
    /// 最慢一帧的编号。
    pub worst: u64,
    /// 最慢一帧的主线程或渲染线程总耗时（毫秒）。
    pub ms: f32,
}

fn offset(all: &VecDeque<(u64, FrameSample)>, n: u64) -> Option<usize> {
    let i = usize::try_from(n.checked_sub(all.front()?.0)?).ok()?;
    (all.get(i)?.0 == n).then_some(i)
}

impl Model {
    // ---- 时间线 ----

    pub(super) fn add_events(&self, events: Vec<EventRecord>) {
        if events.is_empty() {
            return;
        }
        self.events.update(|all| {
            let all = Rc::make_mut(all);
            for event in events {
                // 合并的事件（一串移动）同一个编号再来一次：换成新的
                match all.back_mut() {
                    Some(last) if last.seq == event.seq => *last = event,
                    _ => all.push_back(event),
                }
            }
            while all.len() > MAX_EVENTS {
                all.pop_front();
            }
        });
    }

    pub(super) fn add_frames(&self, frames: Vec<FrameSample>) {
        if frames.is_empty() {
            return;
        }
        let mut next = self.next_frame.get_untracked();
        self.frames.update(|all| {
            let all = Rc::make_mut(all);
            for frame in frames {
                all.push_back((next, frame));
                next += 1;
            }
            while all.len() > MAX_FRAMES {
                all.pop_front();
            }
        });
        self.next_frame.set(next);
    }

    pub(super) fn merge_animations(&self, latest: Vec<AnimationInfo>) {
        let changed = self.animations.with_untracked(|all| latest.iter().any(|a| !all.iter().any(|b| b == a)));
        if !changed {
            return;
        }
        self.animations.update(|all| {
            let all = Rc::make_mut(all);
            for a in latest {
                match all.iter_mut().rev().find(|b| b.seq == a.seq) {
                    Some(b) => *b = a,
                    None => all.push(a),
                }
            }
            all.sort_by_key(|a| a.seq);
            if all.len() > MAX_ANIMATIONS {
                let excess = all.len() - MAX_ANIMATIONS;
                all.drain(..excess);
            }
        });
    }

    pub(super) fn add_writes(&self, writes: Vec<SignalWrite>) {
        if writes.is_empty() {
            return;
        }
        self.last_writes.update(|last| {
            let last = Rc::make_mut(last);
            for write in &writes {
                last.insert(write.signal, write.time);
            }
        });
        self.signal_slots.with(|slots| {
            for write in &writes {
                if let Some(slot) = slots.get(&write.signal) {
                    slot.write_pulse.update(|n| *n = n.wrapping_add(1));
                }
            }
        });
        self.writes.update(|all| {
            let all = Rc::make_mut(all);
            all.extend(writes);
            while all.len() > MAX_WRITES {
                all.pop_front();
            }
        });
    }

    /// 元素 `node` 的那一行颜色（`line` 是那一行的名目，见 [`color_line`]）显示成什么写法
    pub fn color_format(&self, node: u64, line: &str) -> ColorFormat {
        self.color_formats.with(|f| f.get(&color_line(node, line)).copied().unwrap_or_default())
    }

    /// 换一行颜色的写法：只换这一行，选中的元素的详细信息按新的写法改写
    pub fn set_color_format(&self, node: u64, line: &str, format: ColorFormat) {
        let key = color_line(node, line);
        if self.color_formats.with_untracked(|f| f.get(&key).copied().unwrap_or_default()) == format {
            return;
        }
        self.color_formats.update(|f| {
            f.insert(key, format);
        });
        if self.detail.with_untracked(|d| d.as_ref().is_some_and(|d| d.id == node))
            && let Some(raw) = self.detail_raw.get()
        {
            self.detail.set(Some(self.colors_written(&raw)));
        }
    }

    /// 在一行颜色里打了一个颜色：按打的写法记下这一行的写法（`rgb(…)`、`rgba(…)`、`#…`）
    pub fn note_typed_color(&self, node: u64, line: &str, text: &str) {
        let t = text.trim();
        if color::Rgba::parse(t).is_none() {
            return;
        }
        let format = if t.starts_with('#') {
            ColorFormat::Hex
        } else if t.to_ascii_lowercase().starts_with("rgba") {
            ColorFormat::Rgba
        } else {
            ColorFormat::Rgb
        };
        self.set_color_format(node, line, format);
    }

    /// 详细信息里的颜色按每一行记的写法改写：属性的值、删掉前的值、继承来的值（跟着元素上那一行）、
    /// 样式对象各状态下的值、元素状态那一节里的值、最近的变化（跟着元素上那一行）
    pub(super) fn colors_written(&self, detail: &ElementDetail) -> Rc<ElementDetail> {
        let mut d = detail.clone();
        let node = d.id;
        let formats = self.color_formats.get_untracked();
        let format = |line: &str| formats.get(&color_line(node, line)).copied().unwrap_or_default();
        let fix = |v: &mut String, line: &str| {
            let f = format(line);
            if f != ColorFormat::Hex {
                *v = color::shown(v, f);
            }
        };
        for p in &mut d.props {
            let line = format!("元素 {}", p.name);
            fix(&mut p.value, &line);
            if let Some(v) = p.removed.as_mut() {
                fix(v, &line);
            }
            if let Some(i) = p.inherited.as_mut() {
                fix(&mut i.value, &line);
            }
        }
        for (index, s) in d.styles.iter_mut().enumerate() {
            for decl in &mut s.declarations {
                let line = format!("样式 {index} {} {}", decl.state, decl.name);
                if let Some(v) = decl.value.as_mut() {
                    fix(v, &line);
                }
                if let Some(v) = decl.edited.as_mut() {
                    fix(v, &line);
                }
            }
        }
        for e in &mut d.state_edits {
            let line = format!("状态 {} {}", e.state, e.name);
            fix(&mut e.value, &line);
        }
        for c in &mut d.changes {
            let line = format!("元素 {}", c.property);
            fix(&mut c.from, &line);
            fix(&mut c.to, &line);
        }
        Rc::new(d)
    }

    /// 元素 `node` 的那一行嵌套的值展开着
    pub fn nested_is_open(&self, node: u64, line: &str) -> bool {
        self.nested_open.with(|o| o.contains(&color_line(node, line)))
    }

    /// 展开、收起一行嵌套的值
    pub fn toggle_nested(&self, node: u64, line: &str) {
        let key = color_line(node, line);
        self.nested_open.update(|o| {
            let o = Rc::make_mut(o);
            if !o.remove(&key) {
                o.insert(key);
            }
        });
    }

    /// 打开、关上一行的颜色选择器（`key` 认是哪一行）；打开时要一份应用里用到的颜色
    pub fn toggle_color(&self, key: &str) {
        let open = self.color_editing.with_untracked(|k| k.as_deref() == Some(key));
        if open {
            self.color_editing.set(None);
            return;
        }
        batch(|| {
            self.editing.set(None);
            self.color_editing.set(Some(key.to_owned()));
        });
        self.send(&Request::UsedColors);
    }

    /// 选中的元素的一个属性最近的变化，最新的在前面
    pub fn changes_of(&self, name: &str) -> Vec<ChangeInfo> {
        self.detail.with(|d| d.as_ref().map(|d| d.changes.iter().filter(|c| c.property == name).cloned().collect()).unwrap_or_default())
    }

    /// 写信号的那一次是处理哪个事件时写的：事件记着它写的范围；只发给元素自己的事件不知道范围，
    /// 按时刻找写之前最近的一个（50 毫秒以内）
    pub fn event_of_write(&self, seq: u64, time: f64) -> Option<EventRecord> {
        self.events.with(|events| {
            events.iter().find(|e| e.writes[0] < seq && seq <= e.writes[1]).cloned().or_else(|| {
                events.iter().rev().find(|e| e.writes[0] == e.writes[1] && e.time <= time + 0.001 && time - e.time < 0.05 && e.kind != "pointer_move").cloned()
            })
        })
    }

    /// 应用此刻的宿主时间（按最近一批的读数往后推）
    pub fn app_now(&self) -> Option<f64> {
        self.app_clock.get().map(|c| c.now + c.elapsed())
    }

    /// 时间线的右边：暂停时停在暂停的那一刻，平时是此刻
    pub fn timeline_end(&self) -> Option<f64> {
        self.frozen.get().or_else(|| self.app_now())
    }

    /// 暂停、继续应用的动画；暂停时时间线停在这一刻
    pub fn toggle_pause(&self) {
        if self.connected.with_untracked(Option::is_none) {
            return;
        }
        if self.frozen.get_untracked().is_some() {
            batch(|| {
                self.frozen.set(None);
                self.scrub.set(None);
                self.clock.update(|c| c.paused = false);
            });
            self.send(&Request::Clock { op: ClockOp::Resume });
        } else {
            let now = untracked(|| self.app_now());
            batch(|| {
                self.frozen.set(now);
                self.scrub.set(None);
                self.clock.update(|c| c.paused = true);
            });
            self.send(&Request::Clock { op: ClockOp::Pause });
        }
    }

    /// 暂停着时拖到时间线上的一刻：应用的动画拨回那时的样子
    pub fn scrub_to(&self, time: f64) {
        let Some(end) = self.frozen.get_untracked() else { return };
        let span = self.span.get_untracked();
        let time = time.clamp(end - span, end);
        self.scrub.set(Some(time));
        self.send(&Request::Clock { op: ClockOp::SeekHost { time } });
    }

    /// 倍速
    pub fn set_speed(&self, speed: f64) {
        self.clock.update(|c| c.speed = speed);
        self.send(&Request::Clock { op: ClockOp::Speed { speed } });
    }

    /// 从头再放；`curve` 给了时先改曲线
    pub fn replay(&self, seq: u64, curve: Option<CurveEdit>) {
        if self.frozen.get_untracked().is_some() {
            self.toggle_pause();
        }
        self.send(&Request::ReplayAnimation { seq, curve });
    }

    /// 一帧的预算（毫秒）：按窗口所在显示器的刷新率，不知道时按 60Hz
    pub fn budget(&self) -> f32 {
        let window = self.window.get();
        let hz = self.windows.with(|w| w.iter().find(|w| Some(w.id) == window).and_then(|w| w.refresh_hz)).unwrap_or(60.0);
        1000.0 / hz.max(1.0)
    }

    /// 选中的事件
    pub fn event(&self, seq: u64) -> Option<EventRecord> {
        self.events.with(|all| all.iter().rev().find(|e| e.seq == seq).cloned())
    }

    /// 开关当前窗口内单个节点的布局跟踪。
    pub fn watch_layout(&self, node: Option<u64>) {
        if node.is_some() {
            self.timeline_shown.set(true);
            self.layout_base.set(None);
        }
        self.layout_watch.set(node);
        self.send(&Request::WatchLayout { node });
    }

    /// 选中的帧
    pub fn frame(&self, n: u64) -> Option<FrameSample> {
        self.frames.with(|all| Some(all.get(offset(all, n)?)?.1.clone()))
    }

    /// 统计到选中帧为止最近 120 帧的慢帧原因。跳过检查器画框，按帧去重。
    pub fn slow_causes(&self, n: u64) -> Vec<SlowCause> {
        let budget = self.budget();
        self.frames.with(|all| {
            let Some(end) = offset(all, n) else { return Vec::new() };
            let mut counts = HashMap::<_, SlowCause>::new();
            for (number, frame) in all.range(end.saturating_sub(119)..=end) {
                let total = frame_total(frame);
                if total <= budget || frame.paint.as_ref().is_some_and(|p| p.is_inspector_only()) { continue; }
                let mut seen = HashSet::new();
                let mut record = |node, label: &str, stage: &str, reason: &str| {
                    let key = (node, stage.to_owned(), reason.to_owned());
                    if !seen.insert(key.clone()) { return; }
                    let cause = counts.entry(key).or_insert_with(|| SlowCause {
                        node, label: format!("{stage} · {label} {reason}"), frames: 0, worst: *number, ms: total,
                    });
                    cause.frames += 1;
                    if total > cause.ms { cause.ms = total; cause.worst = *number; }
                };
                if let Some(layout) = &frame.layout {
                    for c in &layout.causes { record(c.node, &c.label, "布局", &c.why); }
                }
                if let Some(paint) = &frame.paint {
                    for c in &paint.causes {
                        if !c.inspector && !(paint.rebuilt && c.patch) {
                            record(c.node, &c.label, "重画", c.property.as_deref().unwrap_or(&c.why));
                        }
                    }
                }
            }
            let mut rows: Vec<_> = counts.into_values().collect();
            rows.sort_by(|a,b| b.frames.cmp(&a.frames).then(b.ms.total_cmp(&a.ms)).then(a.label.cmp(&b.label)).then(a.node.cmp(&b.node)));
            rows.truncate(6);
            rows
        })
    }

    /// 一段动画
    pub fn animation(&self, seq: u64) -> Option<AnimationInfo> {
        self.animations.with(|all| all.iter().rev().find(|a| a.seq == seq).cloned())
    }

    /// 上一个、下一个超出预算的帧（从选中的那帧算起）
    pub fn step_over_budget(&self, forward: bool) {
        let budget = untracked(|| self.budget());
        let current = match self.selection.get_untracked() {
            Selection::Frame(n) => Some(n),
            _ => None,
        };
        let found = self.frames.with_untracked(|all| {
            let over = |(_, f): &&(u64, FrameSample)| frame_total(f) > budget;
            match (current, forward) {
                (Some(c), true) => {
                    let first = all.front()?.0;
                    let start = c.saturating_add(1).saturating_sub(first).min(all.len() as u64) as usize;
                    all.range(start..).find(over)
                }
                (Some(c), false) => {
                    let end = c.saturating_sub(all.front()?.0).min(all.len() as u64) as usize;
                    all.range(..end).rev().find(over)
                }
                (None, _) => all.iter().rev().find(over),
            }.map(|(n, _)| *n)
        });
        if let Some(n) = found {
            self.select(Selection::Frame(n));
        }
    }
}
