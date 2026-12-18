# 35. Android 开发

> **试验性支持**：Android 宿主和打包流程目前处于试验性阶段，在 1.0 之前可能调整。在 Android 16 的模拟器和一台三星手机（Android 17）上验证过。

本章介绍如何把 Aureole 应用编到 Android（Android 8.0 及以上，64 位 ARM）：装工具、`cargo bundle` 打包和运行、资源文件、安全区与软键盘、中文输入、返回键、生命周期、系统集成和读屏，以及暂时还没有的能力。安全区、软键盘、生命周期、触感这些移动端接口和 iOS 是同一套，用法见[第 33 章](33-iOS.md)。

应用代码不用为 Android 改：照常写 `fn main() { App::new(..).run() }`。打包工具把应用的可执行文件按共享库链接，由框架自带的 Java 活动加载，再在框架自己的主线程上调 `main`。

## 安装工具

1. 装 Android Studio，在它的 SDK Manager 里装上 **NDK**、一个 **Android SDK Platform** 和 **Build-Tools**（Android Studio 默认就装了后两样）。打包工具会在 `ANDROID_HOME`、`ANDROID_SDK_ROOT` 和 Android Studio 的默认位置找 SDK，NDK 取最新的一版（也可以用 `ANDROID_NDK_HOME` 指定）。
2. Java 编译器用 `JAVA_HOME`，没设时用 Android Studio 自带的那份。
3. 添加 Rust 的编译目标：

```bash
rustup target add aarch64-linux-android
```

## 打包并运行

先开一台模拟器（Android Studio 的设备管理器），或者用数据线连上打开了 USB 调试的手机，然后：

```bash
cargo bundle --target android --release --run
```

工作区里有几个能打包的包时加 `-p <包>`。`--target android` 等价于 `aarch64-linux-android`。打包工具会：

1. 编译应用（链接器用 NDK 的 clang，按共享库链接），去掉调试信息（`--keep-symbols` 时保留）；
2. 编译框架的 Java 活动、生成清单（包名是 `--id` 或 `[package.metadata.bundle]` 里的 `identifier`，版本号换成 `versionCode`）和各密度的启动器图标；
3. 打成 `.apk`、对齐、签名，放在 `target/aarch64-linux-android/<配置>/bundle/<应用>.apk`；
4. 加了 `--run` 时用 `adb` 装进设备并启动。

默认用调试密钥签名（`~/.android/debug.keystore`，没有时自动生成），这样的包只能自己装着试。上架要用自己的密钥库，打包前设好这几个环境变量：

```bash
export ANDROID_KEYSTORE=/path/to/release.jks
export ANDROID_KEYSTORE_PASSWORD=...
export ANDROID_KEY_ALIAS=release
export ANDROID_KEY_PASSWORD=...   # 不设时和密钥库口令相同
```

框架的警告、错误和 panic 的消息写进系统日志，用 `adb logcat -s aureole` 看。

## 资源文件和应用的目录

`[package.metadata.bundle]` 里 `resources` 列的文件、文件夹打进 APK；应用第一次启动（和每次更新以后）把它们解压到应用的私有目录，之后照普通文件读，代码和别的平台一样：`std::fs::read(aureole::resource!("assets/logo.png"))`。`resource!` 打包后在 `aureole::resource_dir()` 里找，`cargo run` 时是包目录里的那个（见[第 23 章](23-打包与发布.md#设置)）。资源很大时第一次启动要多等一会儿（解压），之后不再解压。

框架在启动时把 `HOME`、`XDG_DATA_HOME`、`XDG_CONFIG_HOME` 指到应用的私有文件目录，`TMPDIR`、`XDG_CACHE_HOME` 指到缓存目录（应用自己设了的不动）：`std::env::temp_dir()`、按这些变量找数据和缓存目录的库在 Android 上都能直接用。缓存目录里的东西系统空间不够时可能被清掉。

## 一个全屏窗口

和 iOS 一样，Android 上应用只有一个铺满屏幕的窗口：`App::size` 被忽略，`window_size()` 跟着旋转、分屏变；再开窗口时不开、记一条警告。窗口铺到状态栏和导航栏后面，让开它们由应用按安全区做（下一节）。

旋转、改字体大小、切深浅色时活动不重建，框架收到新的尺寸和配置，界面原样保留。

## 安全区与软键盘

`safe_area()` 是状态栏、导航栏（或手势横条）、刘海让出来的边，`keyboard_inset()` 是软键盘挡住窗口底部的高度，键盘弹出、收起的动画里每一帧都更新。用法和 iOS 完全一样，见[第 33 章的安全区与软键盘](33-iOS.md#安全区与软键盘)；官方组件包的外壳、底部面板、对话框也会自己让开。

## 文字输入

`text_field`、`text_area` 在 Android 上接系统的输入法：

- **组字**：拼音、日文、韩文输入法的候选文字在输入框里显示，选定后提交；英文输入法边打边联想、自动纠错也走这条路。
- **光标前后的文字和选区**交给输入法，联想、纠错、删词、在一个词里改都靠它。
- **键盘种类**跟着 `ImePurpose` 换：数字、电话、邮箱、网址（回车键是"前往"）、搜索（回车键是"搜索"）、密码。
- **外接键盘**的按键（包括 Ctrl 组合键）照常是按键事件。

## 返回键

系统的返回（返回手势或返回键）交给应用一个 `Escape` 按键：打开的对话框、抽屉、菜单、气泡面板会关掉，软键盘开着时系统先收起键盘。没有东西处理这个 `Escape` 时，应用退到后台（和别的 Android 应用一样，进程还在，回来时界面原样）。要在自己的页面里处理返回（比如回到上一页），在根上监听 `Escape`。

## 生命周期

`App::on_lifecycle` 在 Android 上收到：

- `LifecycleEvent::Background`：活动不可见了（按了主屏幕键、切到别的应用）；
- `LifecycleEvent::Foreground`：又可见了；
- `LifecycleEvent::MemoryWarning`：系统内存紧张，框架先清掉图片缓存和渲染缓存，应用也该放掉能重建的东西。

进后台时系统会收回画面的表面，框架停止出帧、放下 GPU 表面；回来时建一个新表面、马上补画一帧。

## 系统集成

| 能力 | Android 上 |
|---|---|
| 剪贴板 | 文字、图片、文件能读写，一次能放几种（文字和图片一起）：图片存成 PNG、文件经框架的内容提供者（`content://<包名>.aureole.files/`）交给别的应用，读到的图片、文件拷进缓存目录；带格式的文字只放它的纯文字，应用自己定的格式放不了 |
| 打开网址（`open_url`） | 交给系统里能打开它的应用 |
| 深浅色、减少动态效果 | 跟着系统设置（"移除动画"开着时算减少动态效果）；状态栏和导航栏的图标跟着应用的外观换深浅 |
| 触感反馈（`haptic`） | 用系统的触感反馈 |
| 语言、省电模式 | 跟着系统 |
| 自定义协议（`url_schemes`） | 写进清单，点这种链接时打开应用 |
| 选文件（`FileDialog::pick_file`、`pick_files`） | 系统的文件选择（文件管理、网盘这些提供方都在里面）；选中的文件拷进应用的缓存目录（`aureole-picked/`）再交出路径，之后照普通文件读，用完可以删 |
| 存文件（`FileDialog::save_file`） | 系统的"另存为"选好位置后，交出缓存目录里的一个空文件；应用写完、关上它时，内容拷到选的位置（之后再写、再关也会拷） |
| 系统通知（`Notification`） | 弹出横幅（重要程度高的渠道）；Android 13 以上第一次发时请求通知权限（不答应时这条不发）；点通知、点按钮回到应用，交给发通知时的处理器；点的是以前的运行发的，交给 `App::on_open`（`OpenSource::Notification`）。通知栏的小图标是矢量图标的图形（图片做的图标用应用的图标） |
| 分享（`Share`） | 系统的分享选择：文字和网址放进同一段文字，文件经内容提供者交出去（别的应用只拿到读它的权限） |
| 照片（`PhotoPicker`） | 系统的照片选择（Android 13 起，不用读相册的权限；更早的系统是选文件里的图片），选好的拷进缓存目录 |
| 拍照（`take_photo`） | 系统的相机，照片经内容提供者直接写进缓存目录（不用相机的权限） |
| 收别的应用分享过来的 | 打包设置写 `share-target`，清单里加上意图过滤器（`SEND`、图片和文件还有 `SEND_MULTIPLE`）；分享的文字原样、文件拷进缓存目录（`aureole-shared/`），交给 `App::on_open`（`OpenSource::Share`），见[第 17 章](17-系统集成.md#收别的应用分享过来的) |
| 扫码和相机画面 | `aureole-camera`（`camera` 特性），相机画面用 Camera2，`android-permissions` 里写 `CAMERA`，见[第 36 章](36-扫码和相机.md) |
| 定位 | 系统自带的 `LocationManager`（不依赖谷歌服务），打包设置的 `android-permissions` 里写 `ACCESS_FINE_LOCATION` 或 `ACCESS_COARSE_LOCATION`，见[第 17 章](17-系统集成.md#定位) |
| 生物识别 | 系统的 `BiometricPrompt`（Android 9 起），清单里声明了 `USE_BIOMETRIC`，见[第 17 章](17-系统集成.md#生物识别) |
| 屏幕常亮、方向、安全存储 | 窗口的常亮标志、活动要的方向、Keystore 里的密钥加密以后存在私有设置里；图标上的数字没有统一的接口，`set_badge` 返回 `false`，见[第 17 章](17-系统集成.md#屏幕常亮方向应用图标上的数字安全存储) |
| 页面视图（`aureole-webview`） | 系统的 WebView 盖在元素的位置上，见[第 27 章的手机上](27-CEF视图.md#手机上) |
| 读屏（TalkBack） | 核心的无障碍树装到画面所在的视图上：读屏开着时才建树，摸到念出、双击激活、滑动换焦点、调值、滚动都走它 |
| 系统字体 | 用系统自带的字体，中文和表情直接显示 |

## 暂时还没有的

应用照样编得过，用到时不做事或返回"不支持"：

| 能力 | Android 上 |
|---|---|
| 多窗口、菜单栏、托盘、窗口材质、打印、单实例、拖进拖出 | 和 iOS 一样不提供 |
| 选文件夹（`FileDialog::pick_directory`） | 系统给的是一个内容地址，不是路径，回调收到 `None` |

## 已知限制

- **试验性**：Android 宿主、打包流程在 1.0 之前都可能按真实使用调整。
- **验证范围**：在 Android 16（arm64）的模拟器和三星 Galaxy S25+（Android 17、120 Hz 屏、微信输入法）上跑过待办演示、官方组件包的笔记应用和三维示例：渲染和中文、点按、滚动、拼音组字和选候选、安全区、退到后台再回来、返回键、横屏、深浅色；三维示例在真机上拖动镜头时稳定 120 帧。真机上还试过资源文件、选文件和存文件、通知（按钮、进程没了以后再点）、TalkBack（念出、双击激活、滑动换焦点）、静止时不出帧。别的厂商的手机和输入法还没试过。
- **只出 64 位 ARM**：32 位 ARM 和 x86 的设备装不上。
- **画面延迟**：帧时钟跟着系统的显示同步（Choreographer），动着时满刷新率、静止时不出帧也不占 CPU。从交出一帧到它上屏在三星 S25+ 上约 14 毫秒（系统设置应用是 22 毫秒）；偶尔系统的缓冲队列里多压一帧时是 22 毫秒，框架发现一次刷新里呈现了两帧时会空过一次刷新把它排掉，别的原因压的那一帧还排不掉。
