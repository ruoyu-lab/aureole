# API 稳定性约定

用 Aureole 写应用的人能指望什么：升级时什么不会变，变了会怎么告诉你。

当前发布候选版为 `0.1.0-rc.1`。正式版从 `0.1.0` 开始按下列约定维护。候选期间直接修改调用方，不提供旧名称、转发层或旧格式读取分支。

## 版本号

按语义化版本，和 Cargo 的规则一样：

| 版本 | 可以有破坏性改动 | 只能加东西、修问题 |
|---|---|---|
| `0.0.z-beta.n`（测试版） | 每个版本都可以 | 不保证 |
| `0.y.z`（1.0 之前） | `y` 加一 | `z` 加一 |
| `x.y.z`（1.0 之后） | `x` 加一 | `y`、`z` 加一 |

所以写 `aureole = "0.3"` 时，`cargo update` 只会升到 `0.3.x`，不会破坏你的代码。各个 crate 的版本一起走。

预发布版本需要指定完整版本。使用 `aureole = "=0.1.0-rc.1"` 或 `cargo add aureole@=0.1.0-rc.1` 精确锁定。

## 约定管什么

| 内容 | 范围 |
|---|---|
| `aureole` 这个 crate 公开的名字 | 顶层的、`prelude`、`kinds`（自定义元素）、`host`（自己的窗口宿主）、`controls`、`property`、`accessibility`、`font`、`theme`、`parts`、`performance` |
| 打开特性才有的名字 | `testing`、`devtools`、`tokio`、`svg`、`woff2`、`native`、`menus`、`char-grid`、`cjk-words` |
| 特性的名字和默认开哪些 | 默认开的特性变少算破坏性改动 |
| 声明式基础语法 | 默认模板使用的 `markup` 子集和样式表行为，详见下节 |
| 官方包定制 | `aureole-kit`、`aureole-theme`、`aureole-dock`、`aureole-icons` 的部位、`*_style`、内容插槽 |
| 打包 | `[package.metadata.bundle]` 的键、`cargo bundle` 的参数 |
| 录制文件 | 从正式版起，新版能读取以往正式版的录制。测试版只读取当前录制格式 |
| 给用户用的环境变量 | `AUREOLE_GPU`、`AUREOLE_FRAME_CLOCK` |

## 声明式基础语法

保护从 `aureole` 门面使用的 `view`、`view_methods`、`aur!`、`style_sheet!`、`HotSession::new` 与 `reload`。块和标签两种语法都支持基础控件、文本插值、属性和事件绑定、条件、带键列表、组件和插槽。样式支持局部变量、导入、类、状态、部位、结构和逻辑选择器、`calc()` 以及局部主题。计入保护的还有 `class`、`part`、`stylesheet` 和 `StyleSheet`。

同一份合法输入在静态编译和热更新中应保留相同的规则顺序、特异性和几何结果。纯样式更新不改变视图修订号。失败后保留最后一份有效界面，恢复相同源码会清除诊断。错误消息文字、语法树布局、语言服务协议和内部宏展开形式不属于此约定。

## 当前接口验证

开发仓库会在独立应用中分别编译精简核心、仅原生窗口、精简 Kit、官方组件组合、默认桌面、区域文案、开发工具、独立更新器、大型工作表和会话存档。除插件与常用签名，还检查快捷键解析、局部主题、控件部位、停靠面板插槽、图标入口、自定义宿主的文本客户端切换、动画延时和帧率、响应式菜单快捷键、组合框共享选项与预解析查询。精简 Kit 与官方组件组合的依赖图只允许启用框架的 `native` 特性。测试版的接口变更直接迁移。开发工具使用单一协议版本，升级时需同时更新应用端与工具端。

### 直接迁移与正式候选

升级前请对照当前公开更新记录。测试版项目若曾把 `Property` 的整数判别值写入存档，应先在写入数据的旧版本中取得对应属性名，迁移后使用 `Property::name` 与 `Property::from_name` 保存和解析名称。枚举判别值在表中单独分配。用 `Property::id` 获取当前注册表编号。框架不根据数字猜测旧属性。自定义宿主要同步处理文本客户端切换、快捷键更新和窗口准备。组件搜索使用可复用的查询对象。

每次候选审查均以注册表为基准。已写明迁移办法的受保护差异依然会阻止正式导出。试验性接口单独标记，发现新增或消失的条目时重新核对审查范围和升级说明。

## 约定不管什么

- 可选的 `large-table` 和 `session` 仍在试验期。工作表请求与应用会话只支持当前接口和数据格式。
- 安装器的可选 `updater` 特性、签名清单和发布端命令处于试验期。

- 可选的 `i18n` 区域文案模块仍在试验期。

- **试验性的 crate**：`aureole-webview`（CEF 视图）每个版本都可能改，正式版之前也不保证跟着下面的规矩走。
- **试验性的特性**：原始语法树、语言服务和未在上节列出的高级语法，以及 `gpu` 视口。同样作为试验性接口并在 1.0 前可能调整的还有 GPU 能力定制与窗口呈现扩展：`GpuRequirements`、`App::gpu_requirements`、`aureole::gpu::{granted_features, granted_limits, offscreen_gpu_with_requirements}`、`PresentMode`、`Window::present_mode`、`Window::max_frame_latency`、`App::present_mode`、`App::max_frame_latency`、`GpuSurfaceView::uncapped`、`GpuSurfaceHandle::set_uncapped`，以及 `aureole-3d` 里的 `recommended_gpu_requirements`、`RenderStats3D::pass_timings`、`PassTimerHelper`、`CustomPassStage::{AfterDepthPrepass, AfterOpaque, AfterTransparent, BeforeTonemap}`、`CustomPassContext` 的渲染目标视图/计时帮手和自定义顶点着色器 `vertex(input, v)`。
- **试验性的音视频播放**：门面的 `media`、`media-network` 特性和 `aureole-media` 刚做出第一版，1.0 之前每个版本都可能改，改了写进更新记录。
- **试验性的移动平台与移动端接口**：iOS、Android 平台支持与打包流程，以及新加的移动端接口——安全区（`safe_area`、`Insets`）、软键盘（`keyboard_inset`）、应用生命周期（`App::on_lifecycle`、`LifecycleEvent`）与触感反馈（`haptic`、`Haptic`），在 1.0 之前均为试验性，每个版本都可能调整，改了写进更新记录。
- **第一版的官方包**：`aureole-charts`、`aureole-highlight`、`aureole-3d` 1.0 之前每个版本都可能改（不只是换界面的那一层）。
- **官方包换掉整个界面的那一层**：`aureole-kit`、`aureole-dock` 里组件的状态类型（`TabsState` 这类）、`.view(|state| ..)`、停靠库不带界面的交互层（`interaction`），1.0 之前每个小版本都可能调整（方法改名、增删，换成更合适的写法），改了写进更新记录。外观里的部位、组件上按部位改样子的 `*_style` 方法、内容插槽照下面的规矩走。
- **直接依赖子 crate**：`aureole-core`、`aureole-runtime` 这些是实现的一部分，只通过 `aureole` 用才受约定保护。`aureole_core::internal` 和标了 `#[doc(hidden)]` 的随时会改。
- **文字**：日志、错误信息、`Debug` 的输出，不要拿来做判断。
- **像素**：基础控件默认的样子、抗锯齿的结果可能在小版本里调整，写进更新记录。要固定的外观用样式对象自己写。
- **性能数字**：会尽量不退步，但不是接口的一部分。
- **测试用的环境变量**：`AUREOLE_BLESS`、`AUREOLE_RECORD`、`AUREOLE_RESTORE`、`AUREOLE_SIMULATE_*`。
- **平台支持程度**：约定管接口，不代表每个平台都验证过，以 [平台状态](../README.md#平台支持) 为准。

## 什么算破坏性改动

| 算 | 不算 |
|---|---|
| 删除、改名、改签名 | 加新的名字（包括 `prelude` 里；万一和你的名字撞了，显式导入优先） |
| 没标 `#[non_exhaustive]` 的枚举加种类 | 标了 `#[non_exhaustive]` 的枚举加种类 |
| 公开字段的结构体加字段 | 不公开字段的结构体加字段 |
| trait 加没有默认实现的方法 | trait 加有默认实现的方法 |
| 默认开的特性变少、特性改名 | 加新的可选特性 |
| 属性的默认值变了，导致已有的布局变了 | 修问题：文档写的是 A、实际是 B，改成 A |

修问题时如果很多应用依赖了错的行为，按破坏性改动处理。

## 枚举怎么定

枚举默认不标 `#[non_exhaustive]`，符合下面一条才标：

- **列的是外部世界的东西，或者以后可能加种类**：标。比如 `Cursor`、`PointerKind`、`ClipFormat`、`WindowMaterial`、`OpenSource`、`PlatformError`、`GpuError`、`BlendMode`、`Easing`、`Haptic`、`LifecycleEvent`。`match` 时要写 `_` 分支。
- **种类本来就是封闭的，用户通常会完整地 `match`**：不标。比如 `ImageState`（加载中、好了、出错）、`Direction`、`Side`、`Handled`。这时标上只会逼每个用户多写一条永远走不到的分支。

加新的公开枚举时要想这一条：发布之后再标，本身就是破坏性改动。

## 结构体怎么定

字段都公开的结构体加字段算破坏性改动：别人可能用字面量构造它、完整地解构它。所以按用途分两种：

- **开发者自己构造的值、配置、文案与输入**：比如 `Rect`、`Color`、`WideColor`、`Spring`、`Tween`、`Shadow`、`Stroke`、`FocusRing`、`Palette`、`Metrics`、`Conventions`、`ClipboardContent`、`GpuSurfaceOptions`、`KeyInput`、控件的 `*Texts`、官方包的外观与选项类型（如 `Look`、`DockOptions`）。**不标 `#[non_exhaustive]`**，支持直接用字面量或 `..Default::default()` 构造，同时也保留链式构造函数方便按需改写。
- **框架交给你读的**：统计、信息、事件、测试快照、宿主拿到的请求。比如 `FrameStats`、`InputLatencySample`、`ReloadStats`、`DisplayInfo`、`ScrollEvent`、`ElementInfo`、`ImeRequest`、`Capabilities`、`OpenRequest`。标 `#[non_exhaustive]`：读字段不受影响，以后加字段不算破坏。

字段不公开、只有方法的结构体不受这一条管。

## 公开接口里的第三方 crate

下面这些 crate 的类型出现在公开接口里。它们出了不兼容的版本、Aureole 跟着升级时算破坏性改动（`y` 加一）：

| crate | 出现在哪 |
|---|---|
| `accesskit` | `accessibility` 模块（整个重新导出）、`Role`、`Live`、`Toggled`，自定义元素的无障碍（`AccessibilityProvider`、`AccessibilityAction`），宿主的无障碍树 |
| `bitflags` | `Modifiers`、`Buttons` 这些标志类型实现的 trait |
| `bytemuck` | `Color` 实现的 `Pod`、`Zeroable` |
| `tokio` | `tokio` 特性里的 `Handle` |
| `wgpu` | `gpu` 特性里的 `aureole::gpu::wgpu`（整个重新导出）、`GpuFrameContext` 交出来的设备、队列、命令 |

别的依赖（渲染、布局、排版、窗口库）不出现在公开接口里（打开 `gpu` 特性时的 `wgpu` 除外），升级它们不影响你的代码。

## 废弃

1. 先标 `#[deprecated(since = "版本", note = "用 …")]`，新写法同时能用，更新记录的"改变"里写升级方式。
2. 至少留一个版本（`0.y` 时到下一个 `0.y`，1.0 之后到下一个主版本），才能删。

例外：内存安全、安全问题可以直接改，更新记录里说明。

## 最低 Rust 版本

写在 `Cargo.toml` 的 `rust-version`（现在是 1.92），CI 用这个版本编译检查。提高它要加 `y`（`0.y` 和 1.0 之后都是），更新记录里写明，不算破坏性改动。

## 发布检查

首个正式版计划为 `0.1.0`，候选版也按正式标准验收。以已发布的 `0.0.1-beta.9` 为基准，受保护组出现破坏性改动会阻止导出。试验性组的变化需要逐项复核并记录迁移说明。工具失败不算比对通过。

