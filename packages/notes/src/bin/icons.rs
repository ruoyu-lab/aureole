//! 图标目录：按英文词搜图标包里的图标，点一下复制写法（`icons::bell()`）。
//!
//! ```bash
//! cd packages && cargo run --release -p aureole-notes --bin icons
//! ```

use aureole::prelude::*;
use aureole::window_size;
use aureole_kit::prelude::*;
use aureole_theme::Look;
use icons::Icon;

/// 一格的宽高，逻辑像素
const CELL: [f32; 2] = [116.0, 92.0];

/// 一格：图标和函数名，点它复制
fn cell(icon: Icon) -> Element {
    let code = format!("icons::{}()", icon.function());
    column()
        .width(CELL[0])
        .height(CELL[1] - 8.0)
        .gap(10)
        .padding(8)
        .radius(10)
        .align(Align::Center)
        .justify(Justify::Center)
        .style(&Style::new().hovered(|s| s.background(aureole::theme::tone(|p| p.fill))))
        .accessibility_role(Role::Button)
        .accessibility_name(icon.name())
        .tooltip(icon.name())
        .on_click(move || {
            aureole::clipboard::write_text(&code);
            toast(format!("已复制 {code}"));
        })
        .child(icon.into_element().size(24, 24).stroke(Stroke::new(1.75).round()))
        .child(caption(icon.name()).max_lines(1).max_width(pct(100)))
}

fn main() {
    let query = signal(String::new());
    let found = memo(move || query.with(|q| Icon::search(q)));
    // 一行放得下几个
    let columns = memo(move || ((window_size()[0] - 48.0) / CELL[0]).floor().max(1.0) as usize);
    let rows = move || found.with(|f| f.chunks(columns.get()).map(<[Icon]>::to_vec).collect::<Vec<_>>());
    App::new(move || {
        host(
            column()
                .grow(1)
                .background(aureole::theme::tone(|p| p.background))
                .padding_x(24)
                .padding_top(20)
                .gap(14)
                .child(toolbar().child(search_field(query).placeholder("英文搜索，比如 file、arrow left")).spacer().child(muted(move || format!("{} 个", found.with(Vec::len)))))
                .child(virtual_list(rows, |r: &Vec<Icon>| r.clone(), CELL[1], |r: Vec<Icon>| row().children(r.into_iter().map(cell))).grow(1).min_height(0))
                .child_when(move || found.with(Vec::is_empty), || empty("没有找到图标").icon(icons::search_x()).note("图标的名字和相关的词是英文的，换个英文词试试")),
        )
    })
    .title("图标")
    .size(1000, 720)
    .theme(Look::clear())
    .run();
}
