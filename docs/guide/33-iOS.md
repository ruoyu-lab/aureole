# 33. iOS 开发

> **试验性支持**：iOS 宿主、打包流程，以及安全区、软键盘、应用生命周期与触感反馈这些移动端接口目前处于试验性阶段，在 1.0 之前可能调整。

本章介绍如何把 Aureole 应用编到 iOS（iOS 17.0 及以上），涵盖工具链安装、`cargo bundle` 打包与真机签名、安全区与软键盘适配、中文输入与外接键盘、前后台生命周期、触感反馈、系统集成，以及移动平台上不提供的桌面能力。

本章的导入：

```rust
use aureole::prelude::*;
use aureole::{FileDialog, Haptic, ImePurpose, LifecycleEvent, Notification, haptic};
```

## 安装编译目标

在 macOS 上安装 Xcode（含 iOS SDK 与模拟器运行时）后，添加模拟器和真机的 Rust 目标：

```bash
rustup target add aarch64-apple-ios-sim aarch64-apple-ios
```

确认已安装模拟器运行时并且至少有一台模拟器可用：

```bash
xcrun simctl list devices
```

## 打包并在模拟器里运行

使用框架自带的 `cargo bundle` 工具可以直接为 iOS 模拟器构建、组装 `.app`、生成图标、临时签名并装进当前已启动的模拟器运行：

```bash
cargo bundle --target ios-sim --run
# 或指定工作区内的包、示例或发布构建
cargo bundle -p aureole --example hello --target ios-sim --release --run
```

`--target ios-sim` 等价于 `--target aarch64-apple-ios-sim`，`--target ios` 等价于 `--target aarch64-apple-ios`。

在应用的 `Cargo.toml` 里用 `[package.metadata.bundle]` 配置包信息：

```toml
[package.metadata.bundle]
name = "我的应用"
identifier = "com.example.myapp"
minimum-ios-version = "17.0"
icon = "assets/icon.png"

# 可按需补充或覆盖 Info.plist 键值（如权限说明、自定义 URL Scheme）
[package.metadata.bundle.info-plist]
ITSAppUsesNonExemptEncryption = false
```

`cargo bundle` 会生成扁平的 `.app` 包结构，包含可执行文件、`Info.plist`（配置场景代理类 `AureoleSceneDelegate`、单场景、`UILaunchScreen`、支持方向、`CADisableMinimumFrameDurationOnPhone`、`LSRequiresIPhoneOS`、`MinimumOSVersion`、`UIRequiredDeviceCapabilities`）以及按 iPhone / iPad 尺寸自动缩放的不透明 PNG 图标（`CFBundleIcons`）。

模拟器包默认使用临时签名（`codesign -s -`），钥匙串要的权限（应用标识和同名的钥匙串分组）在链接时写进可执行文件，应用自己给了 `entitlements` 时用它的。带 `--run` 时会调用 `xcrun simctl install booted` 和 `xcrun simctl launch booted <identifier>`；如果当前没有已启动的模拟器，命令会给出打开模拟器的提示并停止。

## 真机签名

打真机包时必须同时提供签名证书名（`--sign`）与描述文件路径（`--profile`）：

```bash
cargo bundle --target ios --release \
  --sign "Apple Development: Your Name (TEAMID)" \
  --profile path/to/MyApp.mobileprovision
```

打包工具会把描述文件拷入 `.app/embedded.mobileprovision`，从描述文件里提取权限字典生成临时 entitlements 文件，再执行 `codesign --entitlements` 签名并验证。如果缺少 `--sign` 或 `--profile`，命令会直接报错并提示所需参数。

声明了 `share-target`（收别的应用分享过来的）时，应用里多一个分享扩展，它的包标识符是 `<包标识符>.share`，也要一个描述文件，用 `--share-profile` 给。两个描述文件都要开同一个应用组 `group.<包标识符>`（在苹果开发者后台给两个标识符都勾上应用组）。打包工具先用扩展的描述文件签扩展，再签应用。模拟器包不用描述文件：两边的应用组权限在链接时写进各自的可执行文件。

## 一个全屏窗口

桌面应用可以同时打开多个窗口并自由设定尺寸；iOS 上应用始终只有一个占满整个屏幕的窗口（由场景代理 `AureoleSceneDelegate` 托管，`UIApplicationSupportsMultipleScenes` 为 `false`）：

- `App::size(w, h)` 在 iOS 上会被忽略，尺寸始终跟随屏幕（竖屏、横屏或 iPad 分屏大小）；
- 界面里读取 `window_size()` 可以随时拿到当前窗口的逻辑像素尺寸，屏幕旋转或分屏变化时自动刷新；
- `WindowHandle::open_window` 在 iOS 上不会新建第二个窗口，而是返回不支持的错误并记录一次调试日志。

## 安全区与软键盘

手机屏幕顶部有状态栏、刘海或灵动岛，底部有主屏幕横条；弹出软键盘时，屏幕下方还会被键盘盖住一大块。框架提供两个响应式查询，在桌面上恒为 `0`，在 iOS 上随旋转、安全区变化和键盘升降实时更新：

- `safe_area() -> Insets`：返回四边的安全区内缩（`top`、`right`、`bottom`、`left`，单位逻辑像素）；
- `keyboard_inset() -> f32`：返回软键盘当前挡住窗口底部的逻辑像素高度。

```rust
pub fn safe_area_page() -> Element {
    let note = signal(String::new());
    let body = column()
        .width(pct(100))
        .gap(16)
        .padding_top(move || safe_area().top + 16.0)
        .padding_left(move || safe_area().left + 16.0)
        .padding_right(move || safe_area().right + 16.0)
        .child(text("今日随笔").font_size(22))
        .child(
            text_area(note)
                .width(pct(100))
                .min_height(160)
                .placeholder("写点什么…"),
        )
        // 底部留白取底部安全区与软键盘高度的较大值，并配合 250ms 缓出过渡
        .child(
            rect()
                .height(move || safe_area().bottom.max(keyboard_inset()) + 16.0)
                .shrink(0)
                .transition(Property::Height, Tween::new(ms(250)).ease_out()),
        );
    scroll_y(body).width(pct(100)).height(pct(100))
}
```

输入框获得焦点时，如果软键盘遮住了正在编辑的区域，外层的 `scroll_y` 滚动容器会自动把它滚到键盘上方可见的位置；把焦点移开或点空白处时键盘自动收起。

如果应用使用了官方组件包与外观包（`aureole-kit`、`aureole-theme`），以下移动端适配已经内置，桌面上的表现保持不变：

- `shell`、`top_bar`、`status_bar`、`actions`、`drawer`、`dialog`、`popover`、`toast` 自动让开 `safe_area()` 与 `keyboard_inset()`（约 0.25 秒缓出过渡，开启减少动态效果时立即到位）；在没有桌面窗口外框的触摸设备上，`Look::floating()` 的内容区自动贴边铺满全屏，背景铺到刘海与底部横条后方；
- 横向 `split` 在触摸设备上默认小于 640 逻辑像素时收成单栏，配合 `.showing(Signal<SplitPane>)` 与 `split_back_button(showing)` 可实现列表推入详情、顶栏返回与左边缘右滑跟手返回；
- 窄屏（宽于 640 逻辑像素以下）上 `confirm`、`prompt`、`dialog`、`drawer` 改为从屏幕底部弹出，顶部圆角、底边贴齐屏幕，并支持跟手下拉关闭（轻拉弹回、大幅下拉或快速下滑关闭）；
- 在触摸设备上，按钮、图标按钮、侧栏导航项、列表行与树节点的可点热区自动保底到 44×44 逻辑像素（视觉尺寸可以保持紧凑）；
- `aureole-theme` 的 `Look::clear()`、`Look::floating()`、`Look::tinted()` 在触摸设备上默认选用 `Size::Large`（应用显式调用 `.size(..)` 时以应用为准）。

## 文字输入

快照的正文持续维护 UTF-16 码元数。范围从较近的一端定位，落在表情代理对中间的光标向左对齐，非空选区则包住完整字符。预编辑和普通退格均按字素处理，组合重音及多人表情不会在本地快照里短暂拆开。

核心基础控件 `text_field` 和 `text_area` 在 iOS 上直连系统的 `UITextInput` 与键盘事件，支持：

- **中文拼音、日韩文等输入法组字**：候选未提交期间实时显示预编辑下划线，选词后提交到信号；
- **键盘类型**：用 `.purpose(ImePurpose::...)` 切换数字键盘（`Number`）、邮箱键盘（`Email`）、网址键盘（`Url`）、电话键盘（`Phone`）、搜索键（`Search`）等；`.password(true)` 启用系统安全输入并关闭联想与纠错；
- **外接硬件键盘**：连接蓝牙或妙控键盘时，方向键、退格、回车、⌘C / ⌘V / ⌘X / ⌘A / ⌘Z 等快捷键照常工作。

```rust
pub fn mobile_form() -> Element {
    let name = signal(String::new());
    let password = signal(String::new());
    let amount = signal(String::new());
    let email = signal(String::new());
    let keyword = signal(String::new());

    column()
        .width(pct(100))
        .gap(12)
        .child(text_field(name).height(44).placeholder("姓名（支持中文拼音组字）"))
        .child(text_field(password).height(44).password(true).placeholder("密码"))
        .child(text_field(amount).height(44).purpose(ImePurpose::Number).placeholder("0.00"))
        .child(text_field(email).height(44).purpose(ImePurpose::Email).placeholder("name@example.com"))
        .child(text_field(keyword).height(44).purpose(ImePurpose::Search).placeholder("搜索内容"))
}
```

## 生命周期与打开来源

移动系统随时可能把应用切到后台、发出内存紧张警告，或在后台回收进程。用 `App::on_lifecycle` 订阅 `LifecycleEvent`：

- `LifecycleEvent::Background`：进入后台。框架已先暂停帧时钟并交还 GPU 表面，应用应在此保存草稿、停止定时轮询，且不要再提交 GPU 工作；
- `LifecycleEvent::Foreground`：回到前台。框架已重建 GPU 表面并准备恢复绘制；
- `LifecycleEvent::MemoryWarning`：系统内存吃紧。框架已清理可重建的内部缓存，应用可顺手释放大图或派生缓存。

如果应用通过自定义 URL Scheme、系统通知被唤起，或者别的应用分享过来了东西（切回应用时），系统会把打开请求送到 `App::on_open`。

```rust
pub fn lifecycle_main() {
    App::new(safe_area_page)
        .title("随笔")
        .size(393, 852) // 仅桌面生效；iOS 始终为全屏单窗口
        .on_lifecycle(|event| match event {
            LifecycleEvent::Background => {
                // 落盘草稿、暂停网络轮询；此时帧时钟已停、GPU 表面已交还
            }
            LifecycleEvent::Foreground => {
                // 恢复前台数据刷新
            }
            LifecycleEvent::MemoryWarning => {
                // 释放应用自己缓存的大图或中间结果
            }
            _ => {}
        })
        .on_open(|request| {
            // 接收自定义 URL Scheme 唤起，或用户点击系统通知带来的附加数据
            println!("打开请求：{:?}", request.urls);
        })
        .run();
}
```

前后台事件和表面可用性分别记录。进入后台时撤销活跃触摸，停止出帧，归还 GPU 表面并清空不再使用的解码图片。回前台时如果系统图层尚未准备好，分别等待 32、100、250、500、1,000 毫秒再试。到了上限就等下一次系统表面或前台事件。后台收到内存警告仍可通知应用。

同一进程中，系统可以断开场景而保留应用。宿主释放显示表面并解除窗口和旧场景的关联。下次连接时沿用已有窗口、控制器和元素树，更新缩放与安全区，重新进入前台后才绘制。旧场景的失活、断开或焦点事件不会关掉新场景。应用的根构建函数只调用一次。进程被系统回收后仍需应用自行恢复持久化数据。

浮动键盘没有覆盖视图底边时，底部键盘避让量为零。仍需由应用把正在编辑的内容滚动到可见区域。

## 触感反馈

用 `aureole::haptic(Haptic)` 触发系统触感反馈，按语义分成轻/中/重敲击（`Light`、`Medium`、`Heavy`）、选项切换（`Selection`）与结果提示（`Success`、`Warning`、`Error`）。`Haptic` 标了 `#[non_exhaustive]`。

- iOS 上调用系统的 `UIImpactFeedbackGenerator`、`UISelectionFeedbackGenerator`、`UINotificationFeedbackGenerator`；
- 桌面上什么都不做（调用始终安全，无需写平台条件编译）；可以用 `aureole::capabilities().supports_haptic` 查询当前平台是否支持。

```rust
pub fn haptic_buttons() -> Element {
    row()
        .gap(10)
        .child(button("轻触").height(44).on_click(|| haptic(Haptic::Light)))
        .child(button("切换选项").height(44).on_click(|| haptic(Haptic::Selection)))
        .child(button("提交成功").height(44).on_click(|| haptic(Haptic::Success)))
        .child(button("警告").height(44).on_click(|| haptic(Haptic::Warning)))
}
```

## 系统集成

常用系统能力沿用与桌面完全相同的接口：

```rust
pub fn system_actions() -> Element {
    let status = signal(String::from("就绪"));
    column()
        .gap(10)
        .align(Align::Start)
        .child(button("打开官网").height(44).on_click(|| {
            let _ = aureole::open_url("https://www.rust-lang.org");
        }))
        .child(button("复制文字").height(44).on_click(move || {
            aureole::clipboard::write_text("来自 Aureole iOS");
            haptic(Haptic::Selection);
            status.set("已写入剪贴板".into());
        }))
        .child(button("选择文件").height(44).on_click(move || {
            aureole::spawn_local(async move {
                if let Some(path) = FileDialog::new().file_filter("文档", &["txt", "md"]).pick_file().await {
                    let Ok(bytes) = aureole::spawn_blocking(move || std::fs::read(&path).map(|v| v.len()).unwrap_or(0)).await else { return };
                    status.set(format!("已读取 {bytes} 字节"));
                }
            });
        }))
        .child(button("发本地通知").height(44).on_click(|| {
            let _ = Notification::new("提醒").body("该休息一下了").data("aureole://remind").show();
        }))
        .child(text(move || {
            let caps = aureole::capabilities();
            format!("状态：{}（触摸优先：{}，支持触感：{}）", status.get(), caps.touch_primary, caps.supports_haptic)
        }))
}
```

各能力在 iOS 上的具体行为：

- **剪贴板（`aureole::clipboard`）**：通过系统剪贴板读写纯文本与 PNG 图片。
- **打开网址（`aureole::open_url`）**：交给系统默认应用打开对应链接。
- **外观与辅助功能**：深浅色跟随窗口的 `userInterfaceStyle`，切换系统外观时实时刷新；强调色读取窗口 `tintColor`；减少动态效果跟随系统辅助功能开关并实时响应变化；偏好语言、包名与低电量模式分别来自 `NSLocale`、`NSBundle` 与 `NSProcessInfo`。
- **文件选择与导出（`FileDialog`）**：由当前最顶层的视图控制器弹出系统文档选择器（`UIDocumentPickerViewController`）。
  - **选文件（`pick_file` / `pick_files`）**：框架在获取系统安全作用域权限后，会把选中的文件**复制到应用的临时目录**再把新路径交给异步结果，并立即释放安全作用域；因此收到路径后即使跨多次异步任务也能稳定读取，应用用完后可自行删除临时副本。
  - **选目录（`pick_directory`）**：仅在回调执行期间持有系统安全作用域访问权限；如果需要长期留存内容，请在回调内读取或复制。
  - **存文件（`save_file`）**：返回应用临时目录下的可写路径，写入完成后系统导出面板会把文件导出到用户挑选的位置。
- **收别的应用分享过来的**：打包设置写 `share-target`，打包工具放进一个分享扩展（`PlugIns/AureoleShare.appex`），分享的东西放进和应用共用的应用组 `group.<包标识符>`，切回应用时交给 `App::on_open`（`OpenSource::Share`），见[第 17 章](17-系统集成.md#收别的应用分享过来的)。真机签名还要扩展的描述文件（`--share-profile`，见上面的真机签名）。
- **扫码和相机画面**：`aureole-camera`（`camera` 特性），相机画面用 AVFoundation，要写 `NSCameraUsageDescription`，见[第 36 章](36-扫码和相机.md)。
- **定位**：`CoreLocation`，要在 `info-plist` 里写 `NSLocationWhenInUseUsageDescription`，见[第 17 章](17-系统集成.md#定位)。
- **生物识别**：面容 ID、触控 ID（`LocalAuthentication`），用面容 ID 要在 `info-plist` 里写 `NSFaceIDUsageDescription`，见[第 17 章](17-系统集成.md#生物识别)。
- **屏幕常亮、方向、图标上的数字、安全存储**：关掉空闲计时器、锁定方向（应用声明支持的方向里）、主屏幕的数字（第一次问通知的权限）、钥匙串，见[第 17 章](17-系统集成.md#屏幕常亮方向应用图标上的数字安全存储)。
- **页面视图（`aureole-webview`）**：WebKit 的页面组件盖在元素的位置上，见[第 27 章的手机上](27-CEF视图.md#手机上)。
- **分享、照片、拍照（`Share`、`PhotoPicker`、`take_photo`）**：系统的分享面板（iPad 上从窗口中间弹出）、系统的照片选择器（选好的经系统拷进临时目录，不用读相册的权限）、系统的相机（拍好的存成 JPEG 放进临时目录）。拍照要在 `info-plist` 里写 `NSCameraUsageDescription`，见[第 17 章](17-系统集成.md#分享照片和拍照)。
- **系统通知（`Notification`）**：与 macOS 共用 `UNUserNotificationCenter`，支持首次请求通知权限、发送本地通知，以及点击通知后携带 `.data(..)` 回到 `App::on_open`。自定义通知按钮动作与后台远程推送尚未实现。
- **系统字体**：自动使用 iOS 系统字体（中文、符号回退与彩色表情均可直接显示，彩色表情由系统 CoreText 光栅化）。

## 不提供的功能

以下桌面专属能力在 iOS 上不提供；应用仍可正常编译，运行时调用会返回“不支持”的错误或什么都不做，并记录一次 `tracing::debug!` 日志：

| 能力 | iOS 上的表现 |
|---|---|
| 多窗口（`open_window`） | 返回不支持错误，保持单窗口 |
| 菜单栏、系统托盘（`menus`） | 编译通过，运行时忽略并记调试日志 |
| 窗口桌面透底外观（磨砂/亚克力等） | 运行时忽略并记调试日志 |
| 系统打印（`print`） | 返回不支持错误 |
| 单实例锁（`single_instance`） | `capabilities().supports_single_instance` 为 `false`，申请返回不支持 |
| 跨应用外部拖放（`external_drag`） | 不接收或发起跨应用拖放 |

## 已知限制

- **试验性**：iOS 支持与安全区、键盘、生命周期、触感等移动端接口在 1.0 之前均可能按真实使用反馈调整。
- **验证范围**：目前已在 iOS 模拟器完成编译、打包、渲染、中文与彩色表情显示、深浅色切换、安全区、软键盘、输入法与组件包适配验证；真机签名流程已由单元测试验证包结构、描述文件权限提取与签名命令构造，但尚未在实体 iPhone 上实际部署。
- **未覆盖的原生能力**：iPad 多场景、定位等需要权限的原生能力、以及通知上的自定义快捷动作暂未内置。
