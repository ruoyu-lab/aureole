//! 用具名插槽组合一个可验证、可还原的资料编辑器。保存只模拟本地延迟。
use aureole::prelude::*;
use aureole_kit::prelude::*;

fn profile() -> Element {
    let editor = form();
    let name = signal("林青".to_owned());
    let email = signal("lin@example.com".to_owned());
    let busy = memo(move || editor.is_submitting());
    let display_name = move || {
        editor
            .field("显示名称", name)
            .required()
            .note("用于团队成员列表")
            .trigger(ValidationTrigger::Blur)
            .validate(|v| (v.chars().count() > 24).then_some("名称最多 24 个字符"))
            .control(|v| text_field(v).name("name").disabled(busy))
    };
    let contact = move || {
        editor
            .field("联系邮箱", email)
            .required()
            .note("用于接收工作区通知")
            .validate(|v| {
                let valid = v
                    .trim()
                    .split_once('@')
                    .is_some_and(|(user, domain)| !user.is_empty() && domain.contains('.') && !domain.contains('@'));
                (!valid).then_some("请检查邮箱地址")
            })
            .control(|v| text_field(v).name("email").disabled(busy))
    };
    let invalid = memo(move || !editor.shown_errors().is_empty());
    let status = memo(move || {
        if busy.get() {
            "正在保存"
        } else if invalid.get() {
            "请检查填写内容"
        } else if editor.is_dirty() {
            "有未保存的更改"
        } else {
            "已保存"
        }
        .to_owned()
    });
    let save_title = memo(move || if busy.get() { "保存中" } else { "保存" }.to_owned());
    let save = move || {
        editor.submit_async(move || async move {
            aureole::sleep(ms(450)).await;
            editor.commit();
            Ok(())
        })
    };
    let reset = move || editor.reset();
    aureole::aur!("./profile/page.aur", { display_name, contact, status, invalid, busy, save_title, save, reset })
}

fn main() {
    let app = App::new(profile).title("资料编辑器").size(560, 430);
    #[cfg(feature = "devtools")]
    let app = app.plugin(aureole::devtools::DevtoolsPlugin);
    app.run();
}
