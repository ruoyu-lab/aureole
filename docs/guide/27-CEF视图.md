# 27. CEF 视图

要在应用里显示现成的页面（帮助文档、登录页、用页面写的一块界面）时，用单独的 crate `aureole-webview`：它内嵌 CEF 内核，
页面画进一张 GPU 纹理，框架把它当成普通元素合成。所以圆角、透明度、变换、动画对它都有效，框架的菜单、弹窗能盖在页面上面，
页面的底色可以是透明的、透出后面框架画的东西。它是试验性的，每个版本都可能改。

```toml
[dependencies]
aureole = "=0.0.1-beta.9"
aureole-webview = "=0.0.1-beta.9"
```

第一次编译时自动下载内核（约 500 MB，设 `CEF_PATH` 换个固定的地方放），还要 cmake 和 Ninja。各平台怎么运行、怎么打包、
沙箱怎么开，见 crate 的[说明](../../crates/webview/README.md)。

这一章的例子是一个小便签应用（`crates/webview/examples/hybrid.rs`）：左边是框架画的侧栏，右边是应用自带的页面。

## 放进界面

`WebController` 管着一个页面（地址、标题、前进后退、加载状态都是信号），挂到视图上才打开。视图和别的元素一样排版、加样式：

```rust
// 页面是普通的元素：圆角、外边距、透明的底色透出后面的渐变
let content = web_view(&page).grow(1).margin(16).radius(16);
// 渐变总是浅的：字色定成和页面一样的深色，不跟着系统的深色模式变白
row()
    .size(pct(100), pct(100))
    .color(Color::hex(0x102a2a))
    .background(Gradient::linear(deg(135.0), [(0.0, Color::hex(0xd6f0ec)), (1.0, Color::hex(0x8fc7c4))]))
    .child(sidebar)
    .child(content)
```

第一个视图挂上时才启动内核（几百毫秒），没用到的运行不占内存、不多开进程。视图卸载以后页面转到后台，不关；
控制器和视图都放掉以后才关。

## 切换、收起和关闭标签

会话与标签示例把 `WebController` 放在标签自己的作用域里，视图重挂时复用控制器。用页面中的输入框写一段草稿，切到终端再回来，草稿应当还在。关闭页面标签后重新打开，示例页的草稿应为空。这里使用内置页面，不请求外部网站。

终端使用真实 PTY 和固定的行编号程序。它不启动交互式 shell，不执行用户输入的命令，也不保存输入历史。切换标签后可用 PID 和行编号检查进程是否延续。源码预览用内置源码和异步延迟演示取消，不依赖网络。

从仓库根目录运行，macOS 和 Linux 使用下面的脚本。第二条命令自动验证页面后台切换、草稿、新页面和 PTY 退出，然后关闭窗口。Windows 的打包脚本见 [WebView 说明](../../crates/webview/README.md)。

```sh
crates/webview/run-example.sh session_tabs
crates/webview/run-example.sh session_tabs -- --check
CEF_PATH="$PWD/target/cef" cargo test --locked --manifest-path crates/webview/Cargo.toml --example session_tabs
```

更多关于父子作用域与清理的说明见[第 16 章](16-异步任务与数据资源.md)。

## 应用自带的页面

`app://` 的请求交给应用答复，不走网络。答复可以晚点给、在别的线程上给；文件边读边给，视频拖进度条时按范围给。
应用还能登记自己起名的协议：

```rust
// 应用自带的页面：app://notes/ 的请求交给应用答复，不走网络
register_scheme("app", |_request, reply| reply.send(WebResponse::new(PAGE, "text/html"))).expect("app 协议总能登记");
```

整个目录当成应用自带的页面时用 `serve_directory("app", 目录)`。

## 页面和应用说话

`page.bridge()` 登记页面能调的函数。参数和返回值是 JSON，应用这边按类型转；函数返回错误时页面那边的 Promise 被拒绝：

```rust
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
```

页面里用 `window.aureole`（例子里页面的脚本）：

```js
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
```

反过来，应用用 `emit` 发事件、`post` 发消息给页面（页面里 `aureole.onmessage`），框架画的按钮就能让页面跟着变：

```rust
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
```

页面发来的消息、调用都带着是哪个框架发的（地址、来源、是不是主框架），这些是应用这边按内核读的，页面改不了。
`BridgePolicy` 定哪些算数：默认只有主框架、什么来源都算；打开别人的网站时，收紧到自己的来源。

不用登记函数也能问页面：`page.evaluate("document.title")` 等脚本最后一个表达式的值（是 Promise 的等它兑现），
抛了异常时是带着行和列的错误。等结果的操作都返回 `Reply`，在 `spawn_local` 里 `.await` 得到 `Result`；
页面关了、换了文档时是 `WebError::Closed`，不会一直等。

## 别的

- **请求和响应**：配置（`WebProfile`）上的拦截器能拦掉、改、直接答复请求，读请求的内容；看响应、换掉响应的内容。
- **截图、PDF**：`capture` 截成 PNG、JPEG、WebP（看到的、整页、一块），`print_to_pdf` 按纸张、边距、页码范围、页眉页脚存。
- **DevTools 协议**：`page.devtools().call(..)` 发命令、等结果，`on_event` 收事件；`show` 打开开发者工具的窗口。
- **页面要应用出面的事**：脚本的对话框、选文件、下载、权限申请、新窗口、右键菜单、认证、证书错误都是控制器上的钩子，
  界面由应用自己画。

完整的清单见 crate 的[说明](../../crates/webview/README.md)。

## 手机上

iOS、Android 上同一个 `aureole-webview` 用系统的页面组件（iOS 的 WebKit、Android 的系统 WebView），不带 CEF。`web_view`、`WebController`、`Bridge`、`register_scheme` 名字和用法一样，先有常用的一部分：加载、前进后退、地址标题和加载中、执行脚本、页面和应用互相说话（`invoke`、`postMessage`、事件、来源的规矩）、应用自带的页面（自定义协议）、透明的底色；页面里的 `window.aureole` 和桌面完全一样。这一章前面的例子 `hybrid` 不用改就能在手机上跑。

和桌面不一样的地方：

- 系统的页面组件是一块**盖在画面上面**的原生视图，放在元素的位置上、跟着布局和滚动挪：圆角、透明度、变换、动画对它无效，框架的菜单、弹窗压不到它上面，滚出容器的部分被切掉。
- 页面没写视口时按手机的宽度排（页面的一个像素就是一个逻辑像素，和桌面一样）。
- 只在桌面上有的（DevTools、Cookie、下载、打印、截图、配置、弹出窗口……）在手机上编不过：这些代码按平台分开写（`#[cfg(not(any(target_os = "ios", target_os = "android")))]`）。
- Android 上 `http(s)` 页面的 `window.aureole` 在开始加载时注入，页面最开头就同步用它的脚本可能还拿不到；应用自带的页面（自定义协议）一开始就有。

---

[目录](README.md) · 上一章：[插件和扩展点](26-插件和扩展点.md) · 下一章：[官方组件与外观速查](28-用官方库搭应用.md)
