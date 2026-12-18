//! 页面和框架的界面混在一个窗口里的小应用：左边是框架画的侧栏（便签的条数、新建按钮），右边是应用自带的页面
//! （`app://notes/`，圆角、透明的底色，透出后面框架画的渐变）。页面经 `aureole.invoke` 向应用要便签、加便签，
//! 应用这边新建了便签时发事件给页面，页面重画列表。只有应用自己的页面算数（`BridgePolicy`）。
//!
//! ```bash
//! CEF_PATH=…/target/cef crates/webview/run-example.sh hybrid
//! ```

use std::cell::RefCell;
use std::rc::Rc;

use aureole::prelude::*;
use aureole_webview::{BridgePolicy, WebController, WebResponse, register_scheme, web_view};

/// 应用自带的页面：列表、输入框；数据都向应用要
const PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>便签</title>
<style>
  body { margin: 0; padding: 24px; font: 15px system-ui, sans-serif; color: #102a2a; background: transparent; }
  h1 { margin: 0 0 16px; font-size: 20px; }
  li { margin: 6px 0; padding: 10px 12px; border-radius: 10px; background: rgba(255, 255, 255, 0.72); list-style: none; }
  ul { padding: 0; }
  input { width: 60%; padding: 8px 10px; border-radius: 8px; border: 1px solid #9cc; }
</style>
<h1>便签</h1>
<form id=add><input id=text placeholder="写点什么"> <button>加上</button></form>
<ul id=list></ul>
<script>
  const render = async () => {
    const notes = await aureole.invoke('notes.list');
    list.replaceChildren(...notes.map((note) => Object.assign(document.createElement('li'), { textContent: note })));
  };
  add.onsubmit = async (event) => {
    event.preventDefault();
    if (text.value) await aureole.invoke('notes.add', text.value);
    text.value = '';
    render();
  };
  // 应用那边改了：重画
  aureole.addEventListener('notes.changed', render);
  render();
</script>"#;

fn main() {
    // 应用自带的页面：app://notes/ 的请求交给应用答复，不走网络
    register_scheme("app", |_request, reply| reply.send(WebResponse::new(PAGE, "text/html"))).expect("app 协议总能登记");

    App::new(|| {
        let notes: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(vec!["买牛奶".into(), "回邮件".into()]));
        let count = signal(notes.borrow().len());

        let page = WebController::new("app://notes/");
        page.set_background(Color::TRANSPARENT);
        let bridge = page.bridge();
        // 只有应用自己的页面能调下面这些函数
        bridge.set_policy(BridgePolicy::origins(["app://notes"]));
        {
            let notes = notes.clone();
            bridge.handle("notes.list", move |(): (), _frame| Ok::<_, String>(notes.borrow().clone()));
        }
        {
            let notes = notes.clone();
            bridge.handle("notes.add", move |text: String, _frame| {
                let text = text.trim().to_owned();
                if text.is_empty() {
                    return Err("便签是空的".to_owned());
                }
                notes.borrow_mut().push(text);
                count.set(notes.borrow().len());
                Ok(())
            });
        }

        let add_from_app = {
            let (notes, bridge) = (notes.clone(), bridge.clone());
            move || {
                let mut list = notes.borrow_mut();
                let next = format!("第 {} 条", list.len() + 1);
                list.push(next);
                count.set(list.len());
                // 告诉页面重画；页面还没打开时没关系，它打开时自己会要
                let _ = bridge.emit("notes.changed", &());
            }
        };
        let sidebar = column()
            .width(180)
            .padding(20)
            .gap(12)
            .child(text("我的便签").font_size(18).font_weight(600))
            .child(text(move || format!("一共 {} 条", count.get())))
            .child(button("新建一条").on_click(add_from_app));

        // 页面是普通的元素：圆角、外边距、透明的底色透出后面的渐变
        let content = web_view(&page).grow(1).margin(16).radius(16);
        // 渐变总是浅的：字色定成和页面一样的深色，不跟着系统的深色模式变白
        row()
            .size(pct(100), pct(100))
            .color(Color::hex(0x102a2a))
            .background(Gradient::linear(deg(135.0), [(0.0, Color::hex(0xd6f0ec)), (1.0, Color::hex(0x8fc7c4))]))
            .child(sidebar)
            .child(content)
    })
    .title("便签")
    .size(820, 520)
    .run();
}
