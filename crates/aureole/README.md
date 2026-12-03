# Aureole

用纯 Rust 写桌面应用的框架。窗口和事件循环、跟着显示器刷新的帧调度、输入法、渲染、响应式状态、布局、文字、动画都由框架负责，应用只写状态和界面。

重点是**性能和动画**：画面不变时不做工作；变换、透明度、滚动在渲染线程上推进，主线程忙的时候也不掉帧；所有视觉属性都能做可打断的过渡。

**现在是测试版（`0.0.1-beta.4`）**，API 还会改，欢迎试用和反馈。

## 安装

需要 Rust 1.92 或更新的版本。

```toml
[dependencies]
aureole = "0.0.1-beta.4"
```

## 例子

```rust
use aureole::prelude::*;

fn main() {
    App::new(|| {
        let count = signal(0);
        let odd = move || count.get() % 2 == 1;
        column()
            .padding(40)
            .gap(20)
            .align(Align::Center)
            .child(text(move || format!("点了 {} 次", count.get())).font_size(20))
            .child(button("点我").on_click(move || count.update(|n| *n += 1)))
            .child(
                rect()
                    .size(64, 64)
                    .radius(16)
                    .background(move || if odd() { Color::hex(0x2563eb) } else { Color::hex(0x94a3b8) })
                    .transition(Property::Background, Tween::new(ms(200)).ease_out())
                    .scale(move || if odd() { 1.4 } else { 1.0 })
                    .transition(Property::Scale, Spring::bouncy()),
            )
    })
    .title("你好")
    .size(480, 360)
    .run();
}
```

运行：`cargo run -p aureole --example hello`。从新建项目讲起见[教程](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/README.md)。

## 平台支持

| 平台 | 状态 |
|---|---|
| macOS | 主要支持，在 Apple Silicon 上开发和验证 |
| Windows | 主要支持，Windows 10、11：在真机上（4K 150% 加 1080p 100% 两块显示器）验证过改窗口大小、拖动、自己画的标题栏、跟着显示器刷新的帧时钟、菜单栏、托盘、文件对话框、拖进拖出；通知、输入法、触控板还没逐项看过 |
| Linux | **实验性**：功能都写了，还没在真实桌面上验证过，可能有问题（X11、Wayland） |

## 官方库：一行样式都不写也能搭应用

框架只带基础控件。再加三个官方库，设置、工具、笔记这类应用的界面就不用写样式：

- `aureole-kit`：组件包，侧栏外壳、页面、设置分组、列表、多选、树、对话框、抽屉、表单、命令面板……
- `aureole-theme`：外观包，三种现成的样子，侧栏、内容区、分组、控件、圆角、强调色各自能换。
- `aureole-icons`：两千多个线条图标，写名字就能用，颜色跟着文字。

```toml
[dependencies]
aureole = "0.0.1-beta.4"
aureole-kit = "0.0.1-beta.4"
aureole-theme = "0.0.1-beta.4"
aureole-icons = "0.0.1-beta.4"
```

它们只用框架公开的接口写成。示例应用（七页，没写一行样式）和运行方法见[说明](https://github.com/ruoyu-lab/aureole/blob/master/packages/README.md)。

## CEF 视图（试验性）

`aureole-webview` 内嵌 CEF 内核，把它画的画面当成普通元素合成：圆角、透明度、变换、动画对它都有效，框架的菜单、弹窗能盖在上面，
底色可以是透明的。页面和应用互相调用（参数、返回值按类型转）、应用自带的页面、请求和响应的拦截、截图、PDF、DevTools 协议都有。
macOS、Windows、Linux（Wayland、X11）上能用、能用 `cargo bundle` 打包（Linux 是 .deb、AppImage），同一份代码三边一样用。
编译时要下载内核（约 500 MB）、要 cmake 和 Ninja，所以它不在框架的工作区里，用到时单独依赖，见[它的说明](https://github.com/ruoyu-lab/aureole/blob/master/crates/webview/README.md)。

```toml
[dependencies]
aureole = "0.0.1-beta.4"
aureole-webview = "0.0.1-beta.4"
```

## 文档

- [教程](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/README.md)：从第一个窗口讲到测试、性能和打包，还有自定义元素和插件
- [API 稳定性约定](https://github.com/ruoyu-lab/aureole/blob/master/docs/stability.md)：现在和正式版之后什么会变、什么不会变
- [更新记录](https://github.com/ruoyu-lab/aureole/blob/master/CHANGELOG.md)

## 打包

装上打包工具，就能把应用打包成 macOS 的 .app 和 .dmg、Windows 的安装程序、Linux 的 .deb 和 AppImage，设置写在应用的 `Cargo.toml` 里，见教程的[打包与发布](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/23-打包与发布.md)。

```bash
cargo install aureole-bundle --version 0.0.1-beta.4
cargo bundle --release
```

## 开发工具

应用装上 `DevtoolsPlugin`（`devtools` 特性）后，运行独立工具窗口即可现场查看和修改元素、信号、动画、时间线、控制台与性能：

```bash
cargo install aureole-devtools-app --version 0.0.1-beta.4
cargo devtools
```

## 许可证

Apache-2.0，全文见 [LICENSE](https://github.com/ruoyu-lab/aureole/blob/master/LICENSE)。
