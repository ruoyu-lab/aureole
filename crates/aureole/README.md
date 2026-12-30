# Aureole

用纯 Rust 写桌面应用的框架。窗口和事件循环、跟着显示器刷新的帧调度、输入法、渲染、响应式状态、布局、文字、动画都由框架负责，应用只写状态和界面。

重点是**性能和动画**：画面不变时不做工作；变换、透明度、滚动在渲染线程上推进，主线程忙的时候也不掉帧；所有视觉属性都能做可打断的过渡。

**当前发布候选版为 `0.1.0-rc.1`。** 升级前请查看[从 beta.9 升级的说明](https://github.com/ruoyu-lab/aureole/blob/master/CHANGELOG.md)。

## 安装

需要 Rust 1.92 或更新版本。在应用的 `Cargo.toml` 中精确指定候选版。

```toml
[dependencies]
aureole = "=0.1.0-rc.1"
```

在框架仓库外安装配套工具，创建使用 crates.io 依赖的项目。

```bash
cargo install aureole-cli aureole-lsp --version 0.1.0-rc.1 --locked
cargo aureole new hello --registry
cargo aureole dev hello
```

在框架仓库根目录执行以下命令，生成的项目直接使用这一份源码。

```bash
cargo aureole new hello
cargo aureole dev hello
```

编辑 `hello/src/main.aur` 或 `main.aurs`，保存后查看变化。用 `cargo aureole check hello` 检查静态和开发配置，`cargo aureole preview hello --output hello.png` 生成离屏预览。详见[快速开始](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/01-快速开始.md)。

组件可以在同一窗口中使用独立主题。参考[设计变量与局部主题](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/13-样式对象.md#设计变量与局部主题)和[逻辑选择器组](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/31-声明式视图与样式表.md#逻辑选择器组)。

## 应用验收与会话恢复（开发版）

用 `cargo aureole doctor` 检查环境，用 `cargo aureole test-ui` 比较截图和控件几何。需要分块加载或恢复文档时按需开启 `large-table` 和 `session`。参见实际示例和命令。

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

## 声明式视图与样式表（`markup` 特性）

除链式 Rust 写法外，开启 `markup` 特性后可使用与链式写法并列的声明式视图（`.aur`）与样式表（`.aurs`）：

- `.aur` 提供**花括号块**与**尖括号标签**两种表面语法（单文件不混用、跨文件可并存，编译为同一中间表示），通过 `#[aureole::view]` + `#[aureole::view_methods]`（支持同目录同名自动发现与 `#[derive(aureole::ViewData)]`）或局部宏 `aureole::aur!` 与 Rust 逻辑绑定；
- `.aurs` 支持选择器、嵌套、开放 `::part` 部位定制、36 个动态主题色板令牌与 6 个尺寸令牌、混合单位 `calc(...)`、`@import` 拆分、`@media` 响应式与 `scoped` 作用域隔离；
- 自定义组件、官方包的组件直接写成标签；`slot(...)` 能放进任何 Rust 写的视图。发布构建由宏展开成等价的链式代码；调试时打开 `devtools` 特性，改 `.aurs` 原地换样式、元素不重建，改 `.aur` 界面重建、信号的值都留着。`markup` 特性 1.0 之前算试验性的。详见教程[第 31 章](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/31-声明式视图与样式表.md)。

## 平台支持

| 平台 | 状态 |
|---|---|
| macOS | 主要支持。在 Apple Silicon 上验证了无边框与固定尺寸窗口、最大化与手动还原、图形设备丢失恢复、静止暂停和本地签名应用安装。 |
| Windows | 主要支持 Windows 10 和 11。Windows 11 x64 真机已在 150% 缩放下用 Intel 核显、RTX 4090 和 WARP 复测了输入、渲染线程故障、设备丢失、双故障、表面超时和计时器。已在真机验证多屏窗口、帧时钟、菜单、托盘、文件对话框和拖放。Windows 11 还验证了微软拼音、韩语组字提交、通知中心按钮回调和冷启动。已在 4K 150% 160 Hz 和原生 1080p 100% 165 Hz 双屏上核对文字、跨屏刷新率和色域切换，另验证了 HDR 和节能模式。系统合成的双指滚动、惯性和捏合已通过，实体精密触控板仍待验证。 |
| Linux | **试验性**。在 Ubuntu 24.04 ARM64 虚拟机的 GNOME 桌面上通过 Wayland 和 XWayland 验证窗口、输入、AT-SPI 表格操作与空闲暂停，在隔离会话验证纯 Wayland 文字剪贴板、节能状态和通知动作。使用 llvmpipe 软件渲染，另在 Debian 12 ARM64 容器中用 Xvfb 和无头 Weston 验证两套窗口的脚本输入、回调和静止零唤醒。未测实体机、硬件显卡和独立 Xorg 桌面。 |
| iOS | **试验性**：iOS 17 及以上，框架自己的 UIKit 宿主，`cargo bundle` 能打模拟器包和真机签名包。在模拟器上验证过渲染、中文输入、软键盘、安全区和官方库，并在 iPhone 15 与 17 Pro 模拟器上自动验证了场景重连和状态保留。未在实体 iPhone 上部署，见[第 33 章](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/33-iOS.md) |
| Android | **试验性**：Android 8.0 及以上、64 位 ARM，框架自己的 Java 活动加 JNI，`cargo bundle --target android` 打 .apk。在模拟器和一台三星手机（Android 17）上验证过渲染、触摸、拼音输入法、软键盘、安全区、前后台和返回键，见[第 35 章](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/35-Android.md) |
| WebAssembly | **试验性**，独立宿主，优先使用 WebGPU，保留 CPU 软件渲染与 Canvas 2D 回退。单窗口示例在 Chrome、Edge、Firefox 和 Playwright WebKit 验证，见[第 37 章](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/37-WebAssembly.md) |

## 工作日志示例（开发版）

工作日志用后台消息流持续更新可跨屏复制的虚拟文字列表，按字段订阅应用状态，正文备注支持分组撤销和重做。按钮、命令面板和上下文快捷键共享动作。运行方式和按键见[组件教程](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/28-用官方库搭应用.md#工作日志示例开发版)。

```bash
cargo run --manifest-path packages/Cargo.toml -p aureole-kit --example workspace
```

## 可编辑数据表格（开发版）

库存盘点示例包含一万行数据，支持冻结行列、拖动表头、双击编辑、矩形选区和批量粘贴。可在中文、英文和阿拉伯语之间切换。见[基础控件](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/14-基础控件.md#可编辑表格)。

```bash
cargo run -p aureole --example data_grid --features i18n
```

## 官方库：一行样式都不写也能搭应用

基础控件、Kit 和视觉扩展共用三种样式模式。默认使用 Basic。需要自行设计控件外观时，在创建应用时传入 `.theme(Theme::unstyled())`。两种模式都不用依赖外观包。使用自己的主题或按需引入 `aureole-theme` 可以进入 Themed 模式。[模式选择与自定义](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/13-样式对象.md#选择样式模式)介绍了覆盖优先级和状态保留。

在开发仓库根目录运行 `cargo run --locked --manifest-path packages/Cargo.toml -p aureole-theme --example style_modes`，可以在同一份表单上切换三种模式。

- `aureole-kit`：组件包，侧栏外壳、顶栏与窗口三键、状态栏、面包屑、可拖动分栏、Markdown 视图与独立代码块、步骤条、自定义对话框、富轻提示、气泡面板、多级带图标菜单、快捷键录入、可搜索组合框与多选下拉、标签输入、贴底虚拟消息流与自适应多行输入栏、页面、设置分组、虚拟列表/多选/树、抽屉、表单、命令面板……全部支持三层定制与无头状态。
- `aureole-dock`：工作台停靠布局包，多面板拖拽拆分与合并、四向标签栏、面板最大/最小尺寸约束、全局锁定、标签滑行重排、外部拖入、浮动和拖出成独立窗口、跨组移动不重建面板、撤销重做、命名多工作区、JSON 持久化与公开无头交互层。
- `aureole-charts`：数据图表包，折线、柱状、散点、K 线、箱线、饼和环形、雷达、热力、仪表盘、漏斗、矩形树、旭日、桑基、瀑布、玫瑰、迷你趋势图，框选缩放、多图联动、导出 SVG，详见[第 30 章](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/30-数据图表.md)。
- `aureole-highlight`：语法高亮包，按行增量词法与深浅色主题配色，Markdown 代码块共用。
- `aureole-3d`：三维场景包（不依赖第三方库），用门面的 `gpu` 特性（`aureole::gpu`）画：基于物理的材质、玻璃折射、环境光、级联阴影、泛光、环境光遮蔽、glTF 2.0 和骨骼动画、轨道和自由飞行相机、拾取和框选、变换手柄、粒子、贴在三维位置上的界面标注，详见[第 32 章](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/32-三维场景与GPU视口.md)。
- 图表、语法高亮、三维场景是第一版，1.0 之前每个版本都可能改。
- `aureole-theme`：外观包，三种现成预设，侧栏、内容区、分组、控件、工作台（可选 `dock` 特性）、圆角、大小、强调色各自能换。
- `aureole-icons`：两千多个线条图标，写名字就能用，颜色跟着文字。

```toml
[dependencies]
aureole = "=0.1.0-rc.1"
aureole-kit = "=0.1.0-rc.1"
aureole-dock = "=0.1.0-rc.1"
aureole-3d = "=0.1.0-rc.1"   # 需要 3D 视口与实时三维渲染时加上（需开启 aureole 的 gpu 特性）
aureole-theme = "=0.1.0-rc.1"
aureole-icons = "=0.1.0-rc.1"
```

它们只用框架公开的接口写成。示例应用（七页，没写一行样式）和运行方法见[说明](https://github.com/ruoyu-lab/aureole/blob/master/packages/README.md)。

## 音视频播放（`media` 特性，试验性）

`aureole-media` 是框架自己写的播放引擎：解封装、媒体时钟、音画同步、画面上屏、声音输出都在框架里，只有解码交给系统，
不带第三方的音视频库。能放 MP4、MOV、Matroska、WebM 和常见的音频文件，画面有 H.264、HEVC，新芯片上还有 AV1、VP9；
字幕、多条声音轨、章节、系统的"正在播放"和媒体键都有，打开 `media-network` 还能放 HTTP、HLS 和 DASH。
macOS、iOS、Windows 上能放视频，Linux 上暂时只能放框架自己解的声音，见[第 34 章](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/34-音视频播放.md)。

```toml
[dependencies]
aureole = { version = "=0.1.0-rc.1", features = ["media"] }
```

## 扫码和相机（`camera` 特性，试验性）

`aureole-camera` 从图片里认二维码和常见的条码（所有平台都有），手机上放一个相机画面边看边认、开手电筒、拍照，
见[第 36 章](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/36-扫码和相机.md)。

```toml
[dependencies]
aureole = { version = "=0.1.0-rc.1", features = ["camera"] }
```

## CEF 视图（试验性）

`aureole-webview` 内嵌 CEF 内核，把它画的画面当成普通元素合成：圆角、透明度、变换、动画对它都有效，框架的菜单、弹窗能盖在上面，
底色可以是透明的。页面和应用互相调用（参数、返回值按类型转）、应用自带的页面、请求和响应的拦截、截图、PDF、DevTools 协议都有。
macOS、Windows、Linux（Wayland、X11）上能用、能用 `cargo bundle` 打包（Linux 是 .deb、AppImage），同一份代码三边一样用。
编译时要下载内核（约 500 MB）、要 cmake 和 Ninja，所以它不在框架的工作区里，用到时单独依赖，见[它的说明](https://github.com/ruoyu-lab/aureole/blob/master/crates/webview/README.md)。

```toml
[dependencies]
aureole = "=0.1.0-rc.1"
aureole-webview = "=0.1.0-rc.1"
```

## 文档

- [教程](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/README.md)：从第一个窗口讲到测试、性能和打包，还有自定义元素和插件
- [API 稳定性约定](https://github.com/ruoyu-lab/aureole/blob/master/docs/stability.md)：现在和正式版之后什么会变、什么不会变
- [更新记录](https://github.com/ruoyu-lab/aureole/blob/master/CHANGELOG.md)

## 打包

装上打包工具，就能把应用打包成 macOS 的 .app 和 .dmg、Windows 的安装程序、Linux 的 .deb 和 AppImage，设置写在应用的 `Cargo.toml` 里，见教程的[打包与发布](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/23-打包与发布.md)。

```bash
cargo install aureole-bundle --version 0.1.0-rc.1 --locked
cargo bundle --release
```

## 开发工具

想先试一下控件，可以打开 [组件目录与 Playground](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/37-WebAssembly.md#组件目录与-playground)。23 个示例都能直接交互和修改。使用 VS Code 或 Zed 时，先按[编辑器安装说明](https://github.com/ruoyu-lab/aureole/blob/master/docs/guide/31-声明式视图与样式表.md#编辑器扩展与交互预览)配置语言服务器和扩展。

应用装上 `DevtoolsPlugin`（`devtools` 特性）后，运行独立工具窗口即可现场查看和修改元素、信号、动画、时间线、控制台与性能：

```bash
cargo install aureole-devtools-app --version 0.1.0-rc.1 --locked
cargo devtools
```

## 许可证

Apache-2.0，全文见 [LICENSE](https://github.com/ruoyu-lab/aureole/blob/master/LICENSE)。
