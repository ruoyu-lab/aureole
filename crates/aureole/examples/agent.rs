//! 运行 `cargo agent tree`，或不带参数启动正常桌面应用。
use aureole::prelude::*;

fn main() {
    App::new(|| {
        let count = signal(0);
        let note = signal(String::new());
        column()
            .padding(24)
            .gap(16)
            .align(Align::Start)
            .child(
                text(move || format!("已完成 {} 项", count.get()))
                    .name("status")
                    .font_size(20),
            )
            .child(text_field(note).name("note").placeholder("备注").width(240))
            .child(
                button("完成一项")
                    .name("add")
                    .on_click(move || count.update(|n| *n += 1)),
            )
            .child(
                rect()
                    .name("progress")
                    .size(28, 8)
                    .radius(4)
                    .background(Color::hex(0x067d70))
                    .translation_x(move || (count.get() % 8) as f32 * 28.)
                    .transition(Property::TranslationX, Tween::new(ms(200)).ease_out()),
            )
    })
    .title("进度")
    .size(320, 220)
    .run();
}
