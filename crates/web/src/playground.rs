//! 组件目录和编辑器使用同一个内存预览。只加载明确提供的文件，不执行用户脚本。
use super::*;
use markup::{Binding, HotSession, ViewBindings};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::rc::Rc;

type Files = BTreeMap<String, String>;
type Location = Rc<RefCell<Option<(String, usize, usize)>>>;

pub(super) struct Preview {
    session: HotSession,
    bindings: ViewBindings,
    location: Location,
    entry: String,
    files: Files,
}

fn document(entry: &str, files: &Files) -> Result<HotSession, String> {
    if files.len() > 64 || files.values().map(String::len).sum::<usize>() > 512 * 1024 {
        return Err("预览最多读取 64 个文件，共 512 KiB".into());
    }
    let main = files.get(entry).ok_or_else(|| format!("缺少入口文件 {entry}"))?;
    let mut deps = Vec::new();
    for (name, source) in files {
        if name.starts_with('/') || name.contains(['\\', ':']) || name.split('/').any(|part| matches!(part, "" | "." | ".."))
            || !name.ends_with(".aur") && !name.ends_with(".aurs")
        {
            return Err(format!("无效预览文件名 {name}"));
        }
        if name != entry { deps.push((name.as_str(), source.as_str())); }
    }
    HotSession::new(entry, main, &deps)
}

fn bindings(state: &str, location: Location) -> Result<ViewBindings, String> {
    let fields: BTreeMap<String, Value> = serde_json::from_str(state).map_err(|e| format!("预览数据 {e}"))?;
    let mut bindings = ViewBindings::new().on_source(move |path, start, end| {
        *location.borrow_mut() = Some((path.to_owned(), start, end));
    });
    for (key, value) in &fields {
        bindings = match value {
            Value::Bool(value) => bindings.bind(key, signal(*value)),
            Value::String(value) => bindings.bind(key, signal(value.clone())),
            Value::Number(n) if n.as_f64().is_some_and(|v| (v as f32).is_finite()) => bindings.bind(key, signal(n.as_f64().unwrap_or_default() as f32)),
            Value::Object(v) if v.len() == 1 => {
                let bad = || format!("预览字段 {key} 的初始值无效");
                if let Some(n) = v.get("number") {
                    bindings.bind(key, signal(n.as_f64().ok_or_else(bad)?))
                } else if let Some(c) = v.get("color") {
                    bindings.bind(key, signal(c.as_str().and_then(Color::parse_hex).ok_or_else(bad)?))
                } else if let Some(d) = v.get("date") {
                    let [y, m, d] = parts::<3>(d, '-').ok_or_else(bad)?;
                    let (m, d) = (u8::try_from(m).map_err(|_| bad())?, u8::try_from(d).map_err(|_| bad())?);
                    if !(1..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) { return Err(bad()); }
                    bindings.bind(key, signal(Date::checked(y, m, d).ok_or_else(bad)?))
                } else if let Some(t) = v.get("time") {
                    let [h, m] = parts::<2>(t, ':').ok_or_else(bad)?;
                    if !(0..24).contains(&h) || !(0..60).contains(&m) { return Err(bad()); }
                    bindings.bind(key, signal(Time::new(h as u8, m as u8)))
                } else if let Some(rows) = v.get("table") {
                    let count = rows.as_u64().and_then(|n| usize::try_from(n).ok()).filter(|&n| (1..=MAX_DEMO_TABLE_ROWS).contains(&n)).ok_or_else(bad)?;
                    bindings.bind_slot(key, move || demo_table(count))
                } else { continue; }
            }
            _ => return Err(format!("预览字段 {key} 请使用字符串、数值、布尔值或具名操作")),
        };
    }
    for (key, value) in &fields {
        if bindings.get(key).is_some() { continue; }
        let (op, target) = value.as_object().and_then(|m| m.iter().next()).ok_or("缺少动作")?;
        let target = target.as_str().ok_or_else(|| format!("{key} 的目标需要是字段名"))?;
        bindings = match (op.as_str(), bindings.get(target)) {
            ("toggle", Some(Binding::BoolSignal(v))) => bindings.bind_action(key, move || v.update(|b| *b = !*b)),
            ("increment", Some(Binding::F32Signal(v))) => bindings.bind_action(key, move || v.update(|n| *n += 1.0)),
            ("decrement", Some(Binding::F32Signal(v))) => bindings.bind_action(key, move || v.update(|n| *n -= 1.0)),
            ("reset", Some(Binding::F32Signal(v))) => bindings.bind_action(key, move || v.set(0.)),
            ("clear", Some(Binding::StringSignal(v))) => bindings.bind_action(key, move || v.set(String::new())),
            _ => return Err(format!("预览动作 {key} 无法对 {target} 执行 {op}")),
        };
    }
    Ok(bindings)
}

const MAX_DEMO_TABLE_ROWS: usize = 10_000;

#[derive(Clone, PartialEq)]
struct DemoStockRow {
    id: u32,
    name: String,
    qty: u32,
}

/// 预览目录中的虚拟可编辑数据表格插槽：支持万行虚拟滚动、冻结行列、列拖动重排与双击校验编辑。
fn demo_table(count: usize) -> Element {
    use controls::{TableColumn, TableError, table};

    const CATALOG: [&str; 8] = [
        "Metal Renderer",
        "Layout Engine",
        "Text Shaper",
        "Virtual Grid",
        "Dock Workbench",
        "Theme Engine",
        "Scene Graph",
        "Signal Core",
    ];
    let initial: Vec<DemoStockRow> = (1..=count)
        .map(|i| DemoStockRow {
            id: i as u32,
            name: format!("{} #{:02}", CATALOG[(i - 1) % CATALOG.len()], ((i - 1) / CATALOG.len()) % 99 + 1),
            qty: ((i * 37) % 240 + 4) as u32,
        })
        .collect();
    let rows = signal(initial);
    let selected = signal(None);
    let order = signal(vec![0, 1, 2, 3]);
    let status = signal(String::new());
    let edited = signal(0u32);

    let grid = table(rows, |item: &DemoStockRow| item.id)
        .column(TableColumn::new("SKU", |s: &DemoStockRow| format!("A-{:05}", s.id)).width(92))
        .column(
            TableColumn::new("Product", |s: &DemoStockRow| s.name.clone()).min_width(156).editor(|s, value| {
                if value.trim().is_empty() {
                    return Err("Product name cannot be empty".into());
                }
                s.name = value.trim().into();
                Ok(())
            }),
        )
        .column(
            TableColumn::new("Qty", |s: &DemoStockRow| s.qty.to_string()).width(84).align(TextAlign::End).editor(|s, value| {
                s.qty = value.trim().parse().ok().filter(|v| *v <= 999_999).ok_or("Enter an integer from 0 to 999999")?;
                Ok(())
            }),
        )
        .column(TableColumn::new("Zone", |s: &DemoStockRow| format!("B{}", s.id % 8 + 1)).width(70))
        .on_edit_error(move |error| {
            status.set(match error {
                TableError::InvalidValue { message, .. } => message,
                TableError::Clipboard => "Clipboard unavailable".into(),
                TableError::OutOfBounds => "Paste range exceeds table bounds".into(),
                TableError::InvalidText => "Invalid clipboard table format".into(),
                TableError::ReadOnly => "Read-only column".into(),
                _ => "Selection cannot be edited".into(),
            });
        })
        .on_edit(move |changed| {
            let n = changed.len() as u32;
            rows.update(|all| {
                for item in changed {
                    if let Some(slot) = all.get_mut(item.id.saturating_sub(1) as usize) {
                        *slot = item;
                    }
                }
            });
            edited.update(|c| *c += n);
            status.set(String::new());
        })
        .frozen_rows(1)
        .frozen_columns(1)
        .cell_selection(selected)
        .column_order(order)
        .grow(1)
        .min_height(0.);

    column()
        .grow(1)
        .min_height(0.)
        .gap(8)
        .child(grid)
        .child(
            row().justify(Justify::SpaceBetween).align(Align::Center).child(
                text(move || {
                    let msg = status.get();
                    if msg.is_empty() {
                        format!("{count} rows · Double-click Product/Qty to edit · Drag headers to reorder")
                    } else {
                        msg
                    }
                })
                .font_size(12)
                .color(move || if status.with(String::is_empty) { theme::palette().muted } else { theme::palette().danger }),
            )
            .child(
                text(move || {
                    let n = edited.get();
                    if n == 0 { "Ready".into() } else { format!("{n} edited") }
                })
                .font_size(12)
                .color(|| theme::palette().muted),
            ),
        )
}

fn parts<const N: usize>(value: &Value, separator: char) -> Option<[i32; N]> {
    value.as_str()?.split(separator).map(|s| s.parse().ok()).collect::<Option<Vec<_>>>()?.try_into().ok()
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen)]
impl WebWindow {
    /// 打开声明式预览。文件映射和初始绑定均为 JSON 对象。
    pub fn preview(entry: &str, files: &str, state: &str, family: &str, dark: bool) -> Result<WebWindow, String> {
        if files.len() > 1024 * 1024 || state.len() > 65536 { return Err("预览输入过大".into()); }
        let files: Files = serde_json::from_str(files).map_err(|e| e.to_string())?;
        let mut preview = Err("预览未挂载".to_owned());
        let mut window = Self::mount(480., 320., 1., || {
            preview = (|| {
                let session = document(entry, &files)?;
                let location = Location::default();
                let bindings = bindings(state, location.clone())?;
                session.validate(&bindings)?;
                Ok(Preview { session, bindings, location, entry: entry.to_owned(), files })
            })();
            let Ok(p) = &preview else { return rect() };
            column().font_family(family.to_owned()).child(p.session.clone().into_element(p.bindings.clone()).grow(1).min_height(0.))
        })?;
        window.preview = Some(preview?);
        window.preview_theme(dark);
        Ok(window)
    }

    /// 修改一个内存文件。临时作用域验证通过后才热更新，出错时保留原画面。
    pub fn preview_change(&mut self, path: &str, source: &str) -> Result<(), String> {
        let p = self.preview.as_mut().ok_or("窗口不在预览模式")?;
        if !p.files.contains_key(path) { return Err(format!("未加载 {path}")); }
        let mut next = p.files.clone();
        next.insert(path.to_owned(), source.to_owned());
        let check = Scope::new();
        let result = check.run(|| document(&p.entry, &next)?.validate(&p.bindings));
        check.dispose();
        result?;
        self.scope.run(|| p.session.reload(path, source))?;
        p.files = next;
        p.location.borrow_mut().take();
        Ok(())
    }

    /// 在当前预览中切换系统外观。
    pub fn preview_theme(&self, dark: bool) {
        set_appearance_mode(if dark { AppearanceMode::Dark } else { AppearanceMode::Light });
    }

    /// 最近一次指针按下的源码范围，以编辑器使用的 UTF-16 码元计。
    pub fn preview_location(&self) -> Option<String> {
        let p = self.preview.as_ref()?;
        let (file, start, end) = p.location.borrow_mut().take()?;
        let source = p.files.get(&file)?;
        let offset = |n| source.get(..n).map(|s| s.encode_utf16().count());
        Some(json!({"file":file, "start":offset(start)?, "end":offset(end)?}).to_string())
    }
}

/// 将字体登记到当前预览模块。每个字体只需加载一次。
#[cfg_attr(target_arch = "wasm32", wasm_bindgen)]
pub fn preview_font(bytes: Vec<u8>) -> Result<String, String> {
    font::load(bytes).map_err(|e| e.to_string())?.into_iter().next().ok_or("字体没有可用字体族".into())
}
