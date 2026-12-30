//! 从当前时间线取最近 30 秒的数值型诊断信息。协议中的任意字符串、标签、路径、键入内容都不直接写出。
use crate::model::{Model, frame_total};
use devtools::protocol::{EventRecord, FrameSample, SignalWrite};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

fn action(event: &EventRecord) -> Option<Value> {
    let field = |key: &str| {
        event
            .fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    if field("修饰键").is_some() {
        return None;
    }
    if event.kind == "key_down" {
        let v = field("按键")?.strip_prefix("Named(")?.strip_suffix(')')?;
        if matches!(
            v,
            "Tab"
                | "Enter"
                | "Escape"
                | "ArrowLeft"
                | "ArrowRight"
                | "ArrowUp"
                | "ArrowDown"
                | "Home"
                | "End"
        ) {
            return Some(json!({"op":"key","key":v}));
        }
        return None;
    }
    let op = match event.kind.as_str() {
        "click" if field("来源") == Some("Pointer") => "click_at",
        "pointer_move" => "move",
        _ => return None,
    };
    let (x, y) = field("窗口里的位置")?.split_once(',')?;
    let (x, y) = (x.trim().parse::<f32>().ok()?, y.trim().parse::<f32>().ok()?);
    (x.is_finite() && y.is_finite()).then(|| json!({"op":op,"x":x,"y":y}))
}

// 连续三次采样中只有中间帧偏离超过一个逻辑像素，提示人工核对。
fn reversal(a: [f32; 4], b: [f32; 4], c: [f32; 4]) -> bool {
    (0..4).any(|i| {
        (a[i] - c[i]).abs() <= 0.5 && (a[i] - b[i]).abs() >= 1. && (c[i] - b[i]).abs() >= 1.
    })
}

fn packet(
    events: &VecDeque<EventRecord>,
    frames: &VecDeque<(u64, FrameSample)>,
    writes: &VecDeque<SignalWrite>,
    budget: f32,
) -> Value {
    let end = events
        .iter()
        .map(|e| e.time)
        .chain(frames.iter().map(|(_, f)| f.time))
        .chain(writes.iter().map(|w| w.time))
        .fold(0., f64::max);
    let start = (end - 30.).max(0.);
    let mut previous = None;
    let mut actions = Vec::new();
    let mut input = Vec::new();
    let mut skipped = 0;
    let mut ticks = 0;
    for e in events.iter().filter(|e| e.time >= start) {
        let Some(op) = action(e) else {
            skipped += 1;
            continue;
        };
        let frame = ((e.time - start) * 120.).round() as u32;
        let gap = previous.map_or(0, |last| frame.saturating_sub(last));
        if ticks + gap + 1 > 7200 {
            skipped += 1;
            continue;
        }
        if gap > 0 {
            actions.push(json!({"op":"wait","frames":gap}));
        }
        input.push(json!({"step":actions.len(),"time":e.time,"seq":e.seq,"node":e.path.first().map(|p|p.id),"writes":e.writes}));
        actions.push(op);
        previous = Some(frame + 1);
        ticks += gap + 1;
    }
    let mut last = BTreeMap::<u64, [f32; 4]>::new();
    let mut prior = BTreeMap::new();
    let mut middle = None;
    let mut suspected = Vec::new();
    let mut layouts = BTreeMap::<u64, usize>::new();
    let samples: Vec<_> = frames
        .iter()
        .filter(|(_, f)| f.time >= start)
        .map(|(id, f)| {
            let total = frame_total(f);
            let causes: Vec<_> = f
                .layout
                .iter()
                .flat_map(|l| &l.causes)
                .filter_map(|c| c.node)
                .collect();
            for &n in &causes {
                *layouts.entry(n).or_default() += 1;
            }
            let mut boxes = Vec::new();
            let mut next = BTreeMap::new();
            if let Some(g) = &f.geometry {
                for b in &g.boxes {
                    let jump = last.get(&b.id).map(|p| {
                        p.iter()
                            .zip(b.rect)
                            .map(|(a, b)| (a - b).abs())
                            .fold(0., f32::max)
                    });
                    boxes.push(json!({"node":b.id,"rect":b.rect,"change":jump}));
                    if let (Some(a), Some(between)) = (prior.get(&b.id), last.get(&b.id))
                        && reversal(*a, *between, b.rect)
                    {
                        suspected.push(json!({"frame":middle,"node":b.id}));
                    }
                    next.insert(b.id, b.rect);
                }
            }
            if f.geometry.is_some() || f.main.is_some() {
                prior = std::mem::replace(&mut last, next);
                middle = Some(*id);
            }
            json!({"frame":id,"time":f.time,"ms":total,"slow":total>budget,"layout":causes,
            "paint":f.repainted,"animations":f.animations,"geometry":boxes})
        })
        .collect();
    let changes: Vec<_> = writes
        .iter()
        .filter(|w| w.time >= start)
        .map(|w| json!({"seq":w.seq,"signal":w.signal,"time":w.time}))
        .collect();
    json!({"format":"aureole-diagnostic","budget_ms":budget,"input":input,"omitted":skipped,"suspected_jitter":suspected,"start":start,
        "frames":samples,"writes":changes,"layout_counts":layouts,"actions":actions})
}

pub(crate) fn export(model: Model) {
    let frames = model.frames.get_untracked();
    let events = model.events.get_untracked();
    let writes = model.writes.get_untracked();
    if frames.is_empty() && events.is_empty() {
        model
            .notice
            .set(Some("请先连接应用并在时间线记录操作".into()));
        return;
    }
    // 先取快照，避免选择文件期间滚动缓冲区覆盖现场。
    let mut data = packet(&events, &frames, &writes, model.budget());
    let start = data["start"].as_f64().unwrap_or_default();
    let mut effects = BTreeMap::new();
    let detail = model.detail.get_untracked();
    let selected = model.write_effects.get_untracked();
    for change in detail
        .iter()
        .flat_map(|d| d.changes.iter())
        .chain(selected.iter().flat_map(|(_, list)| list.iter()))
    {
        if change.time < start {
            continue;
        }
        if let Some(w) = &change.write {
            let path: Vec<_> = change.links.iter().map(|link| link.id).collect();
            effects.insert(
                change.seq,
                json!({"time":change.time,"write":w.seq,"node":change.node,"links":path}),
            );
        }
    }
    data["effects"] = json!(effects.into_values().collect::<Vec<_>>());
    aureole::spawn_local(async move {
        let Some(path) = aureole::FileDialog::new()
            .file_name("aureole-diagnostic.json")
            .save_file()
            .await
        else {
            return;
        };
        let status = aureole::spawn_blocking(move || std::fs::write(path, data.to_string())).await;
        model.notice.set(Some(
            if matches!(status, Ok(Ok(()))) {
                "诊断记录已导出，已排除输入文字与信号值"
            } else {
                "无法保存诊断记录"
            }
            .into(),
        ));
    });
}
