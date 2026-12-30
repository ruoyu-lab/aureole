# aureole-webview

Aureole 的网页视图（**试验性**）：内嵌 CEF 内核，网页离屏画进一张 GPU 纹理，框架把它当成普通元素合成。
圆角裁剪、透明度、变换、动画对它都有效，框架的菜单、弹窗能盖在网页上面，底色可以是透明的（透出下面框架画的界面）。

```rust,no_run
use aureole::prelude::*;
use aureole_webview::{WebController, web_view};

fn main() {
    App::new(|| {
        let page = WebController::new("https://example.com");
        column().child(web_view(&page).width(pct(100)).grow(1))
    })
    .title("网页")
    .size(1024, 768)
    .run();
}
```

不用的时候不加载：第一个网页视图挂载时才加载内核、启动 CEF（几百毫秒），没用到网页视图的运行不占内存、不多开进程。

## 平台

同一份应用代码在三个桌面平台上用法一样，API 没有只在某个平台才有的部分；
唯一的例外是 Windows 上开沙箱用的入口（`bootstrap_entry!`、`run_bootstrapped`），见下面"沙箱"。
手机上（iOS、Android）用系统的网页组件盖在元素的位置上，接口同名、先有常用的一部分（加载、前进后退、执行脚本、
页面和应用说话、自定义协议、透明的底色），见指南第 27 章的"手机上"。

| 平台 | 状态 |
|---|---|
| macOS | 能用，能打包（`.app`），沙箱默认开着 |
| Windows | 能用，能打包（安装程序），沙箱要应用编成动态库 |
| Linux | 能用（Wayland、X11），能打包（`.deb`、AppImage），有能用的沙箱时开着 |
| iOS、Android | 系统的网页组件（WebKit、系统 WebView）盖在元素的位置上，常用的一部分接口；不进框架的合成（圆角、透明度、变换对它无效） |

Linux 上在 Ubuntu 24.04（arm64，GNOME 46 的 Wayland 和 Xwayland）上跑过全部检查；内核按会话接 Wayland 或 X11
（`AUREOLE_WEBVIEW_OZONE=wayland|x11|headless` 可以指定）。Windows 上在 x64 的真机（独立显卡，GPU 共享纹理那条路）
和 ARM64 的 Windows 11 虚拟机（没有硬件的 D3D12：框架用软件渲染，内核给 CPU 的像素）上都跑过全部检查，
打成安装程序装上、运行、卸载过。

## 编译要准备的

- 第一次编译时自动下载 CEF 内核（约 500 MB）。设了环境变量 `CEF_PATH` 时下载到那里，换个目录、`cargo clean` 以后不用重新下；
  建议设成一个固定的目录。
- CEF 的 C++ 包装层要 cmake 和 Ninja；Windows 上还要 Visual Studio 的"使用 C++ 的桌面开发"；Linux 上还要 C++ 编译器
  （`build-essential`），运行时要内核用的系统库（`libnss3`、`libatk-bridge2.0`、`libgbm1`、`libasound2` 这些，桌面系统一般都有）。
- ARM64 的 Windows 上还要 clang（Visual Studio 安装程序里的"适用于 Windows 的 C++ Clang 编译器"）：下载内核用到的加密库
  （`ring`）在这个平台上只能用 clang 编。
- 这个 crate 不在框架的工作区里（编译它要下载内核），自己的应用直接依赖它就行：

```toml
[dependencies]
aureole = "=0.0.1-beta.9"
aureole-webview = "=0.0.1-beta.9"
```

## 开发时运行

CEF 的子进程跑的是另一个程序 `aureole-webview-helper`，要放在应用旁边；macOS 上内核还必须在应用包里。

- **Windows**：先编一次子进程程序，CEF 的运行文件编译时已经拷到目标目录里，之后 `cargo run` 照常用：

  ```bash
  cargo build -p aureole-webview --bin aureole-webview-helper
  cargo run
  ```

- **Linux**：同 Windows，运行文件也在目标目录里。应用的程序要能找到旁边的 `libcef.so`：在应用的 `.cargo/config.toml` 里
  给它加上 rpath（打包时 `cargo bundle` 自己加，不用这一步）：

  ```toml
  [target.'cfg(target_os = "linux")']
  rustflags = ["-C", "link-arg=-Wl,-rpath,$ORIGIN"]
  ```

- **macOS**：用 `cargo bundle`（运行 `cargo install aureole-bundle --version 0.0.1-beta.9 --locked`）打成 `.app` 再打开，内核框架和 5 个辅助程序会装进 `Contents/Frameworks`：

  ```bash
  cargo bundle --release
  open target/release/bundle/<应用名>.app
  ```

仓库里的例子可以用脚本运行：macOS 上 `crates/webview/run-example.sh browser`，Windows 上 `.\crates\webview\run-example.ps1 browser`，
Linux 上 `crates/webview/run-example.sh browser`（例子带着 rpath，直接在目标目录里运行）。

## 页面和应用之间

`page.bridge()`（`Bridge`）管页面和应用互相说话，值都是 JSON（应用这边用 `serde` 转）：

```rust,no_run
# use aureole_webview::{BridgePolicy, WebController};
# let page = WebController::new("app://local/");
let bridge = page.bridge();
// 页面里：await aureole.invoke('add', [2, 3]) 得到 5；出错时 Promise 被拒绝
bridge.handle("add", |(a, b): (i32, i32), _frame| Ok::<_, String>(a + b));
// 要等的（读文件、请求网络）：在主线程上执行，完成时答复页面
bridge.handle_async("load", |name: String, _frame| async move { Ok::<_, String>(format!("{name} 的内容")) });
// 页面里：aureole.postMessage({ kind: 'hello' })
bridge.on_message(|message| println!("{} 发来 {:?}", message.origin(), message.data()));
// 页面里：aureole.onmessage = (e) => e.data；aureole.addEventListener('progress', (e) => e.data)
let _ = bridge.post(&serde_json::json!({ "ready": true }));
let _ = bridge.emit("progress", &0.5);
// 只有应用自己的页面算数（默认只有主框架、什么来源都算）
bridge.set_policy(BridgePolicy::origins(["app://local"]));
```

- 页面发来的都带着是哪个框架发的（`WebFrame`：地址、来源、是不是主框架），这些是浏览器进程按内核的框架读的，页面改不了；
  `BridgePolicy` 不算数的消息丢掉、调用被拒绝，应用发的也只交给算数的框架（页面刚跳到别的网站时不会收到）。
- 执行脚本、等它的结果：`page.evaluate("document.title")` 得到最后一个表达式的值，是 Promise 的等它兑现；
  抛了异常是 `WebError::Script`（带着出错的行和列）。页面的内容安全策略不许 `eval` 时照样能用。
  `page.frames()` 列出页面里的框架，`evaluate_in`、`run_script_in`、`post_to`、`emit_to` 指定在哪个框架里。

## 请求和响应

- **自定义协议**：`register_scheme("app", |request, reply| reply.send(WebResponse::new(...)))`。`app` 总是登记着，
  应用还能登记自己的名字（第一个网页视图挂载之前）。答复可以晚点给、在别的线程上给；`WebResponse::file` 边读边给，
  请求带着范围时（视频拖进度条）按范围给。`serve_directory("app", 目录)` 把整个目录当成应用自带的页面。
- **请求发出去之前**（`WebProfile::set_interceptor`）：看地址、方法、请求头、内容（`body`），拦掉、改地址、改请求头，
  或者应用直接答复（`respond`，不发出去）。
- **响应回来以后**（`WebProfile::set_response_hook`）：看状态码、类型、响应头，`transform_body` 换掉内容。
- **现成的页面内容**：`page.load_html(html, "https://example.com/")` 就像它是从那个地址加载的（相对地址、来源、Cookie 都按它）。

## 截图、PDF、DevTools、外观

- `page.capture(&CaptureOptions { full_page: true, .. })`：PNG、JPEG、WebP，看到的、整页、一块；
- `page.print_to_pdf(path, &PdfOptions { landscape: true, .. })`：纸张、边距、页码范围、页眉页脚、目录；
- `page.devtools()`（`Devtools`）：`call("Network.getCookies", ..)` 发 DevTools 协议的命令、等结果，`on_event` 收事件，
  `show`、`inspect`、`close` 开关开发者工具的窗口；
- `page.set_background(Color::TRANSPARENT)`：页面没画背景的地方透出网页视图下面的东西。

等结果的操作都返回 `Reply`：在主线程上 `.await` 得到 `Result<T, WebError>`；等的时候网页关了、换了文档、渲染进程退出了是
`WebError::Closed`，不会一直等。

## 页面要应用出面的事

页面要应用出面的事（脚本的对话框、选文件、下载、权限申请、要去哪个地址、开新窗口、右键菜单、认证、证书错误）
都是 `WebController` 上的钩子，不接时有默认的行为。页面的状态（标题、地址、图标、加载进度、出错、崩溃、历史记录……）是信号，
能直接绑到界面上。页面用哪一套数据（Cookie、缓存、语言、代理、请求和响应、用户脚本）由 `WebProfile` 定。
网页全屏、缩放、页内查找、打印；读屏软件能读到页面的内容；页面里拖的东西拖出网页视图时交给系统（macOS、Windows）。

查找框、下载列表、全屏时的样子这些都由应用自己画，这里只给原语。

## 打包

应用直接依赖这个 crate 时，`cargo bundle` 自动编子进程程序、带上 CEF：Windows 上运行文件装在应用旁边，macOS 上装进 `.app`，
Linux 上装在 `/usr/lib/<程序名>/`（程序在 `/usr/bin`，编的时候 rpath 指过去；发布版的 `libcef.so` 去掉调试信息）。
在应用的 `Cargo.toml` 里可以只带几种语言包（CEF 自己的界面文字），和开不开沙箱（Windows）：

```toml
[package.metadata.bundle.webview]
locales = ["zh-CN"]   # 只带这几种语言包，英文的总带上
sandbox = true        # Windows
```

## 沙箱

- macOS 上默认开着，应用不用改结构（`AUREOLE_WEBVIEW_NO_SANDBOX=1` 关掉）。
- Linux 上有能用的就开：用户命名空间（Ubuntu 24.04 起默认只给有 AppArmor 配置的程序），或者属于 root、带 setuid 位的
  `chrome-sandbox`（`.deb` 装好时 `cargo bundle` 加的安装脚本设上）。都用不了时（AppImage 在 Ubuntu 上、开发时）不开，
  记一条警告。`AUREOLE_WEBVIEW_NO_SANDBOX=1` 关掉。
- Windows 上默认不开。要开时应用编成动态库（`[lib] crate-type = ["cdylib", "rlib"]`），主逻辑放进库里的一个函数，
  库里写 `aureole_webview::bootstrap_entry!(那个函数);`，`main.rs` 调同一个函数（开发时照常跑，不开沙箱），
  再在上面的表里写 `sandbox = true`，`cargo bundle` 会用 CEF 带的 `bootstrap.exe` 拼出程序。

只显示应用自带的页面时不开问题不大；要打开任意网站就该开。

## Cookie 的加密

macOS、Linux 上内核默认不碰系统的钥匙串、钥匙环，存在磁盘上的 Cookie 用固定的密钥加密：没签名的程序每次编译签名都变，
macOS 每次运行都弹框要密码；Linux 上钥匙环锁着或者起不来时，内核取到密钥之前要读 Cookie 的请求全都等着（打不开网站、
下载不开始）。签好名、发布出去的应用要用系统的时设 `AUREOLE_WEBVIEW_KEYCHAIN=1`。Windows 上用系统的数据保护接口，不弹框。

## 出帧

macOS 上内核按窗口所在屏幕的刷新率自己出帧（120 Hz 的屏幕上是 120 帧），低电量模式下最多 60 帧，
框架出帧比屏幕慢时跟着框架的帧率，窗口被挡住、最小化时降到每秒 10 帧；Windows、Linux 上跟着框架的帧时钟出帧。
环境变量 `AUREOLE_WEBVIEW_FRAMES=kernel` 或 `signal` 可以换一种（对比、排查用）。画好的帧交给框架的渲染线程复制，
和框架的一帧一起提交（拖窗口边改大小时不丢帧）。

## 许可

Apache-2.0。CEF 是 BSD 许可，Chromium 自带的许可清单由 `cargo bundle` 装进安装包（`LICENSES.chromium.htm`）。
