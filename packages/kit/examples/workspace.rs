//! 工作日志。流式接收后台进度，跨屏复制日志，把输入的备注作为一个可撤销事务。
//! cargo run --manifest-path packages/Cargo.toml -p aureole-kit --example workspace

use aureole::prelude::*;
use aureole::{Action, Document, KeyBinding, Keymap, Store, TextEdit, action_button, spawn_stream, virtual_text_list};
use aureole_kit::{Command, commands, host};

#[derive(Default)]
struct Status {
    received: usize,
    done: bool,
}

enum Update {
    Count(usize),
    Finished,
}

fn workspace() -> Element {
    let log = signal(Vec::<usize>::new());
    let stats = Store::new(Status::default(), |status, event| match event {
        Update::Count(n) => status.received += n,
        Update::Finished => status.done = true,
    });
    let title = stats.select(|s| format!("{} · {} 条", if s.done { "已完成" } else { "接收中" }, s.received));
    spawn_stream(
        128,
        |out| async move {
            for i in 1..=2000 {
                if out.send(i).await.is_err() {
                    return;
                }
                if i % 20 == 0 {
                    aureole::sleep(ms(50)).await;
                }
            }
        },
        move |batch: Vec<usize>| {
            stats.dispatch(Update::Count(batch.len()));
            if batch.last() == Some(&2000) {
                stats.dispatch(Update::Finished);
            }
            log.extend(batch);
        },
    );

    let notes = Document::<String, TextEdit>::new(String::new(), 100);
    let draft = signal(String::new());
    let field = FocusHandle::new();
    let add = Action::when(
        "notes.add",
        "添加备注",
        move || draft.with(|s| !s.trim().is_empty()),
        move || {
            let value = draft.get_untracked();
            notes.transaction("添加备注", |tx| {
                let end = tx.value().len();
                tx.apply(TextEdit::new(end..end, format!("{}\n", value.trim())));
            });
            draft.set(String::new());
        },
    );
    let undo = Action::when("notes.undo", "撤销", move || notes.can_undo(), move || notes.undo());
    let redo = Action::when("notes.redo", "重做", move || notes.can_redo(), move || notes.redo());
    let actions = [add.clone(), undo.clone(), redo.clone()];
    let map = Keymap::new(actions.clone()).unwrap();
    map.context("draft", move || field.is_focused());
    map.set_bindings([
        KeyBinding::new("notes.add", "F6").in_context("draft"),
        KeyBinding::new("notes.undo", "CmdOrCtrl+J F8"),
        KeyBinding::new("notes.redo", "CmdOrCtrl+J F9"),
    ])
    .unwrap();
    commands(move || actions.iter().map(Command::from_action).collect());

    let submit = add.clone();
    host(
        column()
            .padding(18)
            .gap(12)
            .child(text(move || title.get()).font_weight(600))
            .child(virtual_text_list(log, |&id| id, 26., |id| format!("任务 {id:04}    处理完成")).grow(1).min_height(0))
            .child(text(move || notes.with(Clone::clone)).name("notes").max_lines(4))
            .child(
                row()
                    .gap(8)
                    .align(Align::Center)
                    .child(
                        text_field(draft)
                            .name("draft")
                            .on_submit(move |_| {
                                submit.run();
                            })
                            .placeholder("输入备注")
                            .focus_handle(field)
                            .grow(1)
                            .min_width(0),
                    )
                    .child(action_button(&add))
                    .child(action_button(&undo))
                    .child(action_button(&redo)),
            ),
    )
}

fn main() {
    App::new(workspace).title("工作日志").size(720, 520).run();
}
