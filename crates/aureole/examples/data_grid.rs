//! 盘点表。双击名称或数量编辑，Shift 选择区域，拖动表头调整顺序。
//! `cargo run -p aureole --example data_grid --features i18n`
use aureole::accessibility::Live;
use aureole::i18n::Localizer;
use aureole::prelude::*;

const MESSAGES: &[(&str, &str)] = &[
    ("en", "title = Stock count\nname = Product\ncount = Quantity\ncode = SKU\nzone = Zone\ninvalid = Enter a whole number from 0 to 999999.\nempty = Enter a name.\nreadonly = Check the range and read-only columns.\nhint = Double-click a name or quantity to edit. Shift extends the selection."),
    ("zh", "title = 库存盘点\nname = 品名\ncount = 数量\ncode = 货号\nzone = 库区\ninvalid = 请填写 0 到 999999 之间的整数。\nempty = 请填写品名。\nreadonly = 请检查选区范围和只读列。\nhint = 双击品名或数量编辑，按住 Shift 扩展选区。"),
    ("ar", "title = جرد المخزون\nname = المنتج\ncount = الكمية\ncode = الرمز\nzone = المنطقة\ninvalid = أدخل عددًا صحيحًا من 0 إلى 999999.\nempty = أدخل اسم المنتج.\nreadonly = تحقق من النطاق والأعمدة للقراءة فقط.\nhint = انقر مرتين لتعديل الاسم أو الكمية. استخدم Shift لتوسيع التحديد."),
];

#[derive(Clone, PartialEq)]
struct Stock {
    code: u32,
    name: String,
    count: u32,
}

fn main() {
    App::new(|| {
        let ui = Localizer::new("en", MESSAGES).expect("检查示例文案");
        let _ = ui.use_system_locale();
        let rows = signal((1..=10_000).map(|code| Stock { code, name: format!("A-{code:05}"), count: code % 240 }).collect::<Vec<_>>());
        let selected = signal(None);
        let order = signal(vec![0, 1, 2, 3]);
        let issue = signal(None::<&'static str>);
        let languages = row().gap(6).children([("en", "English"), ("zh", "中文"), ("ar", "العربية")].map(|(tag, label)| {
            button(label).on_click(move || { let _ = ui.set_locale(tag); })
        }));
        let grid = table(rows, |item: &Stock| item.code)
            .column(TableColumn::new(move || ui.text("code"), |s: &Stock| s.code.to_string()).width(106))
            .column(TableColumn::new(move || ui.text("name"), |s: &Stock| s.name.clone()).min_width(200)
                .editor(move |s, name| {
                    if name.trim().is_empty() { return Err(ui.text("empty")); }
                    s.name = name.into();
                    Ok(())
                }))
            .column(TableColumn::new(move || ui.text("count"), |s: &Stock| s.count.to_string()).width(144).align(TextAlign::End)
                .editor(move |s, count| {
                    s.count = count.parse().ok().filter(|v| *v <= 999_999).ok_or_else(|| ui.text("invalid"))?;
                    Ok(())
                }))
            .column(TableColumn::new(move || ui.text("zone"), |s: &Stock| format!("B{}", s.code % 8 + 1)).width(122))
            .on_edit_error(move |error| {
                issue.set(Some(match error {
                    TableError::InvalidValue { column: 1, .. } => "empty",
                    TableError::InvalidValue { .. } => "invalid",
                    _ => "readonly",
                }));
            })
            .on_edit(move |changed| {
                rows.update(|all| {
                    for item in changed {
                        let index = item.code as usize - 1;
                        all[index] = item;
                    }
                });
                issue.set(None);
            })
            .frozen_rows(1).frozen_columns(1).cell_selection(selected).column_order(order)
            .reading_direction(move || ui.direction()).accessibility_name(move || ui.text("title")).grow(1).min_height(0.);
        column().padding(20).gap(12).reading_direction(move || ui.direction())
            .child(row().align(Align::Center).justify(Justify::SpaceBetween).child(text(move || ui.text("title")).font_size(20)).child(languages))
            .child(grid)
            .child(text(move || ui.text(issue.get().unwrap_or("hint"))).accessibility_live(Live::Polite))
    }).title("Aureole · Stock").size(740, 480).run();
}
