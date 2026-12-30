# 更新记录

## 0.1.0-rc.1

### 从 beta.9 升级

- 默认模板的声明式基础语法纳入维护范围。静态与实时样式编译共用简单类选择器的判定，保持分组顺序。重复保存相同的自包含视图时跳过重建。外部解析器仍会重新检查依赖。
- 统一升级应用、官方组件、CLI 和语言服务。保留应用源码，在隔离项目中整体替换依赖，再执行 `cargo aureole check` 和 `cargo aureole test-ui`。不要直接用候选快照覆盖已有基准。
- `cargo aureole doctor` 提示精确锁定的框架依赖与工具版本偏差。遇到旧语言服务时，请从同一份源码重新安装工具。
- 修正脚本在首帧几何可用前分发点击的问题。改善大型下拉列表搜索，减少样式表构建时的中间分配。
- 减少 Kit 页面、按钮和窗口在应用端重复生成的代码，缩短编辑后的重新编译时间。
- 虚拟文字列表可复用同一选区的复制缓冲。数据或行文字依赖变化后按需重算，每个视口最多保留 256 KiB。Windows 按段处理换行，保留已有的 CRLF。
- Windows 安装和卸载前会短暂等待被占用的文件释放。持续占用时返回错误并保留原有安装。
- 仍支持 macOS 和 Windows。Linux、移动端、WebAssembly、三维、高级视图扩展和自动更新器暂属试验性。

## 0.0.1-beta.9

- 新增 `Chord::parse` 与 `Chord::resolve`，统一录入、显示和分发所用的按键语法，支持 F1 至 F35。快捷键录入框会拒绝无法登记的键，保留转大写会展开成多个字符的原键。
- 复用内置图形，按需创建图集，等尺寸图片重挂时可以回收旧位置。离屏读回缓冲只在所需容量变化时重建。
- 修复缩放后指针定位、失焦时残留输入、暂停后的过期帧和无边框窗口的重复尺寸通知。
- 项目命令支持列出模板、指定预览程序及离线锁定检查。使用 `cargo aureole new` 的 `--name` 为中文目录指定包名，使用 `cargo aureole check` 的 `--bin` 在多个程序中选择目标。新项目自带操作说明和可直接运行的界面检查场景。

- 新建项目可选最小窗口或 Kit 设置页。环境检查新增脱敏报告。布局循环、响应式更新循环和样式声明错误提供更具体的位置或修复提示。
- 关闭图片所在窗口时更早回收待派发的像素。批量取消任务时清理失效的唤醒编号，外部纹理释放回调可以再次访问注册表。
- 静态样式表的分组选择器复用声明，长样式块拆开生成。组件依赖按需启用框架特性。

- 会话自动保存合并连续请求，最后一份待写快照提交后再通知应用。

- `cargo aureole doctor` 检查开发环境，`cargo aureole test-ui` 检查多种缩放与主题下的截图、动作和几何。开发工具时间线可导出脱敏诊断记录。
- 新增可选的 `large-table` 与 `session` 特性。前者支持双向虚拟化、异步分块、分组和批量编辑，后者支持窗口和文档快照、异常写入后的恢复。默认均关闭。

- 本地任务按带代数的槽位查找，复用编号仍遵守创建顺序。停靠工作台重复激活时跳过多余布局复制，保存布局直接读取当前数据。
- 开发时按路径合并文件通知。新项目保留应用行号与增量构建，依赖单独控制缓存。紧凑配置偏向更小的交付文件。
- 移动端重新进入前台时丢弃旧表面的重试计时。Android 的按码点删除与输入会话绑定，Java 活动与原生库必须一起打包。绘制表面暂时不可用时，普通输入事件遵守重试间隔。
- WebAssembly Worker 运行中断连后通知应用并提供可重新挂载的画布。业务数据由应用自行恢复。
- 快捷键统一字符大小写处理，修复带重音的字母在登记与匹配时结果不一致的问题，减少重复解析和分配。
- 组合框和多选下拉共享选项，方向键跳过禁用项。输入法组字期间不再误选、提交草稿或删除标签。命令面板保留分组顺序，标签条支持 Home 与 End。
- `StreamSender::try_send_batch` 整批发送，容量不足时返回原数据。开发命令合并持续保存通知，预览在编译前报告无效尺寸。
- Android 的原生窗口按创建编号释放，活动与原生库需一起重新打包。iOS 在场景重新活跃时检查未恢复的表面。画布丢失鼠标捕获时保留键盘焦点。

### 从 beta.8 迁移

- 将框架、官方库、语言服务和命令行一起升级到 `0.0.1-beta.9`，然后重新编译应用。
- 组件目录和编辑器预览改用 `playground` 特性。静态页面移至 `/playground/`，VS Code 构建脚本使用 `AUREOLE_PLAYGROUND_DIR`。
- 自定义样式编译器从 `CompoundSelectorIr.groups` 读取逻辑选择器组，在每组中处理排除项。

- 替换调色板时使用 `theme::provide_theme(theme::theme().palettes(light, dark))`，局部主题使用 `Element::child_theme`。旧的调色板入口已删除。
- 使用 Kit 等组件时，在应用中显式开启所需的菜单、字符网格或中文分词特性。组件依赖仅开启其自身所需的能力。

- 自定义画布宿主通过可变引用调用 `WebWindow::focus`。多窗口下框架会协调表面配置与其他窗口呈现的 GPU 提交。
- 定时器、本地任务、快捷键与按键监听句柄留在创建它们的界面线程上。后台工作通过主线程发送端回到界面线程操作。
- 动画属性的判别值已与表下标分离。用 `Property::name` 和 `Property::from_name` 保存和恢复属性名，使用 `id()` 取得当前表中的编号。已有数字存档应在原应用中先导出名称。构造动画时用 `Spring::new` 与 `Tween::new`，直接写结构体时补上延迟，补间动画还需指定帧率上限。
- 菜单快捷键支持响应式属性，调用 `MenuItem::shortcut` 时让编译器从输入推导类型。自建菜单后端需处理 `MenuItemUpdate.shortcut`。
- 直接使用标记语法库的应用通过 `CurveSpec.kind` 匹配 `CurveKind`，从 `delay` 读取延迟。
- 组合框的 `options()` 返回共享切片 `Rc<[SelectOption<K>]>`。需要独立修改时调用 `.to_vec()`。搜索改用 `search::Query::new(text)`，在循环内用 `.hit(label, hints)` 获取高亮，或用 `.score(label, hints)` 只排序。原来的 `search::matches` 调用改为复用同一个可变查询对象。
- 自定义宿主实现 `HostWindow::set_text_input_state` 时接收新增的 `client_changed` 参数。自建窗口渲染器将 `Renderer::set_precompile` 调用改为 `renderer.prepare_window(&device)`。
- 最小构建关闭默认特性。需要原生窗口时打开 `native`。开发工具和应用应从同一版本构建。

## 0.0.1-beta.8

### 新增与修正

- 用 `cargo aureole new` 建项目，用 `dev` 热重载，用 `preview --watch` 并排检查不同尺寸和外观。修改样式或未关联的节点时，保留正在输入的内容、焦点和滚动位置。修正 Windows 上嵌套依赖的相对文件标识。
- 网格支持命名线、区域、双轴子网格和自动排布。支持容器查询、吸附、状态关键帧、具名插槽与表单联动校验。
- 开发工具增加逐帧耗时、布局测距、源码差异预览、冲突检查和撤销。无头工具能检查控件几何并按帧验证动画。
- 框架自行处理布局、文字排版和矢量光栅化。字体解析、整形、字体发现与矢量图片解析使用上游库。软件渲染支持局部重绘、滚动复用和多核分块。WebAssembly 宿主支持 WebGPU、Worker 和 OffscreenCanvas，仍属试验性。

### 从 beta.7 升级

将框架、官方库和开发工具一起升级，重新编译应用。调试协议升至第 17 版。测试版直接移除旧接口。

| 涉及的代码 | 迁移方式 |
|---|---|
| 网格和布局 | `grid_dense(true)` 改为 `grid_flow(GridFlow::RowDense)`，关闭时用 `GridFlow::Row`。独立的 `auto_fit`、`auto_fill` 移至 `Tracks`。`Place` 不再实现 `Copy`。同一优先级的简写和单边设置按声明顺序生效，先写整体再写特例。 |
| 控件 | `Slider`、`Split` 和 `Stepper` 用 `.direction(Direction::Column)` 设置纵向。列表虚拟化单独写 `.virtualized(true)`。`ColorPanel` 的 `alpha`、`value_field` 改为 `alpha_enabled`、`show_value_field`。显示开关用 `show_today_button`、`show_now_button`、`show_seconds`、`show_copy_button`。无参查询用 `is_clearable`。 |
| 字段和表单 | 改用 `field(label, value).required().validate(validator).control(text_field)`。表单内用 `f.field(label, value)`。组件包特性 `example-devtools` 改名为 `devtools`。 |
| 视图和样式 | 块语法用 `class.busy: saving`，标签用 `class:busy={saving}`。`@import` 放在变量和规则前。用 `aureole::style_sheet!` 替换 `live_style_sheet!`。事件处理器接收事件引用，忽略参数时显式写 `handler()`。 |
| 预览和语法工具 | 会话按文件标识调用 `reload(path, source)`，重新读取依赖用 `refresh()`。类名统一读取 `ElementIr::classes`。样式解析用 `parse_aurs_in` 和 `StyleScope`。文件监听回调接收本批通知耗时。 |
| 输入、宿主和性能 | 录制只读第 3 版，旧样本重新录制，旋转量用弧度。按键文本用 `aureole::KeyText`。宿主用 `uses_system_caret()`，窗口服务用 `is_handling_wheel_event()`、`is_in_modal_loop()`。`MeasureContext` 留在当前线程使用。读取输入延迟和热更新统计时，结构体模式带上 `..`。 |
| 停靠布局 | 先在旧版本导出第 2 版布局。移除 `LayoutState::version` 和读取时的迁移回调。`layout_from_value` 借用 `&ParamValue`。`DockOptions::islands()` 改为 `DockOptions::new()`。 |
| 试验性官方库 | 图表使用 `HierarchyNode`、`.curve(CurveStyle::Smooth)` 与 `.x_axis(AxisOptions::category(labels))`。高亮样式的 `bold`、`italic` 传布尔值。三维使用 `SimulationOptions`，动画和粒子统一用 `driver` 或 `with_driver`。 |

## 0.0.1-beta.7

第七个测试版：试验性的 Android 支持（自己的 Java 活动加 JNI 的宿主，`cargo bundle --target android` 打 `.apk`）；
系统能力大幅补齐：分享面板、照片选择、拍照，收别的应用分享过来的，屏幕常亮、方向、应用图标上的数字、安全存储，
全局快捷键、开机自启，生物识别，定位；新的 `aureole-camera` 从图片里认码、手机上的相机画面边看边认；
CEF 视图在 iOS、Android 上换成系统的页面组件；资源文件有了统一的取法（`resource!`、`resource_dir()`）。

### 新增

- **Android（试验性，Android 8.0+、64 位 ARM）**：不经过窗口库，框架自己的 Java 活动加 JNI 接进窗口宿主，应用代码不用改
  （打包工具把可执行文件按共享库链接，`main` 跑在框架的主线程上）。触摸、外接键盘、系统输入法（组字、联想、按用途换键盘）、
  安全区和软键盘高度、深浅色、前后台、返回键（交给应用一个 `Escape`，没人处理时退到后台）、剪贴板、打开网址、触感、
  自定义协议的链接、选文件和存文件（系统的文件选择）、系统通知、读屏（TalkBack）；帧时钟用系统的显示同步，交出到上屏约 14 毫秒。
  `cargo bundle --target android` 打签好名的 `.apk`（调试密钥或自己的密钥库），`--run` 用 adb 装进设备或模拟器并启动。
  在一台三星手机（Android 17）和模拟器上验证过。见教程第 35 章
- **分享、照片、拍照**：`Share::new().text(..).url(..).file(..).show()` 弹出系统的分享面板；`PhotoPicker::new().limit(9).pick().await`
  用系统的照片选择（不用读相册的权限，桌面上是按图片过滤的文件对话框）；`take_photo().await` 用系统的相机拍一张。iOS、Android 都有，
  `capabilities()` 加了 `supports_share`、`supports_photo_picker`、`supports_camera`。见教程第 17 章
- **收别的应用分享过来的**：打包设置写 `share-target = ["text", "url", "image", "file"]` 里的几样，应用出现在手机系统的分享面板里；
  分享过来的交给 `App::on_open`，来源是新的 `OpenSource::Share`，`OpenRequest` 加了 `text`（整段是网址时也在 `urls`），
  文件已经拷进应用的临时目录。Android 写进清单的意图过滤器；iOS 由打包工具放进一个分享扩展，经应用组交给应用（切回应用时收到），
  真机签名多一个 `--share-profile`。见教程第 17 章
- **扫码和相机画面**：新的 crate `aureole-camera`（门面的 `camera` 特性）。`scan_codes(&图片)` 从图片里认二维码、Data Matrix、Aztec、
  PDF417 和常见的条码（所有平台）；手机上 `camera_view(&CameraController)` 放一个相机画面，边看边认码（`on_code`）、换前后相机、手电筒、
  拍照，`status()` 报没允许、没有相机。iOS 写 `NSCameraUsageDescription`，Android 在 `android-permissions` 里写 `CAMERA`。见教程第 36 章
- **定位**：`Location::new().approximate().current().await` 拿此刻的位置，`.watch(..)` 位置变了就告诉（句柄丢掉就停）；五个平台都有
  （macOS、iOS 的定位服务，Windows 的定位，Linux 的 GeoClue，Android 系统自带的定位来源，不依赖谷歌服务）。iOS 要写
  `NSLocationWhenInUseUsageDescription`，Android 在新的打包设置 `android-permissions` 里写定位权限。测试工具的 `push_location` 模拟位置。见教程第 17 章
- **生物识别**：`Biometrics::new("解锁你的账户").allow_passcode(true).authenticate().await` 用面容、指纹确认是机主（macOS、iOS 的触控 ID
  和面容 ID，Windows Hello，Android 9 起的系统确认），`Biometrics::available()` 读设备上能用的那种；取消、没录入、锁住、用不了分开报。
  iOS 用面容 ID 要写 `NSFaceIDUsageDescription`。测试工具的 `set_biometrics`、`set_biometric_answer` 模拟设备和结果。见教程第 17 章
- **全局快捷键、开机自启**：`global_shortcut("CmdOrCtrl+Shift+Space", ..)` 在应用在后台时也能收到按键（macOS、Windows、Linux X11；
  Wayland 上走门户，系统弹窗确认；被别的程序占了时报错），句柄 `cancel()` 取消；`set_launch_at_login(true)`、`launches_at_login()`
  开机自启（macOS 的登录项、Windows 的启动项、Linux 的自动启动），读的是系统此刻的状态。`capabilities()` 加了 `supports_global_shortcuts`、
  `supports_launch_at_login`；测试工具的 `Harness::press_global_shortcut` 模拟在别处按下。见教程第 17 章
- **屏幕常亮、屏幕方向、应用图标上的数字、安全存储**：`keep_awake()` 返回的守卫留着屏幕就一直亮着；`set_orientation(Orientation::Landscape)`
  在手机上锁定方向；`set_badge(n)` 把数字放在程序坞、任务栏按钮、Linux 的程序坞和 iOS 主屏幕的应用图标上；`Secrets::set("token", ..).await`、
  `Secrets::get(..).await` 用系统的安全存储（钥匙串、凭据管理器、密钥环、Android 的 Keystore）。`capabilities()` 加了 `supports_keep_awake`、
  `supports_orientation`、`supports_badge`、`supports_secrets`；测试工具读回设了什么，安全存储放在内存里。见教程第 17 章
- **Android 剪贴板放得下图片和文件**：读写图片、文件，文字和图片能一起放，经框架的内容提供者交给别的应用。
- **手机上的 CEF 视图**：`aureole-webview` 在 iOS、Android 上用系统的页面组件盖在元素的位置上，放进界面的函数、`WebController`、`Bridge`、
  `register_scheme` 同名同用法（加载、前进后退、执行脚本、页面和应用说话、自定义协议、透明底色），页面里的 `window.aureole` 和桌面一样。
  它盖在画面上面：圆角、透明度、变换对它无效，框架的浮层压不到它上面。见教程第 27 章的"手机上"
- **资源文件的统一取法**：`aureole::resource!("assets/logo.png")` 打包后在 `aureole::resource_dir()` 里找（.app 的 `Contents/Resources`、
  .deb 和 AppImage 的 `usr/lib/<程序名>`、Android 解压出来的私有目录、别的系统是程序旁边），`cargo run` 时是包目录里的那个。
- **元素知道自己在窗口里的位置**：元素种类声明 `KindHooks::PLACEMENT` 后，每帧画完、位置变了时经 `ElementKind::placed` 收到外接矩形和
  按祖先裁剪以后看得见的部分，给盖在画面上的原生视图用。
- **外部纹理**：`ExternalTexture::set_encoded_premultiplied`，给先编码再预乘的像素（CEF 内核给的就是这种）。
- **官方组件包**：新部位 `banner::CONTROL`（提示横幅右边的按钮和叉）、`status_bar::CONTENT`（状态栏放不下时整条横着滑）。

### 改变

- 开发工具的协议不再迁就旧版工具省掉的字段：用开发工具窗口时，`aureole-devtools-app` 请和框架一起升到这个版本（beta.6 的还能连）。

### 修正

- CEF 视图透明底色时半透明的地方偏暗、圆角边缘一圈暗边。
- 手机竖屏上提示横幅的按钮被挤成两行、底部状态栏右边被截掉。
- Matroska 换声音轨时中间静音约半秒（Windows 的硬件解码器攒帧多时）：现在从换的那一刻接上。
- 待办示例在深色系统下标题几乎看不见、卡片是白底。
- 测试用的临时目录离开作用域时删掉，不再在系统临时目录里越积越多。

## 0.0.1-beta.6

第六个测试版：试验性的 iOS 支持（自己的 UIKit 宿主，官方组件适配手机）和音视频播放（新的 crate `aureole-media`，门面 `media` 特性）；
三维包补齐路径追踪、建模编辑、文件格式、大场景和实时仿真；画布能画图片和图集；GPU 设备丢失可以多次恢复。

### 新增

- **iOS（试验性，iOS 17+）**：不经过窗口库，用公开的窗口宿主接口写的 UIKit 宿主——场景生命周期、Metal 渲染、多指触摸和手势、系统软键盘与中文组字（`UITextInput`、外接键盘）、
  安全区 `safe_area()` 和软键盘遮挡高度 `keyboard_inset()`、前后台切换；系统集成有剪贴板、`open_url`、深浅色与强调色、触感反馈、选文件、通知、彩色表情。
  多窗口、菜单栏、托盘、打印这些桌面能力照样能编译，运行时返回不支持。`cargo bundle --target ios-sim|ios` 打包（`--run` 装进模拟器启动，`--sign --profile` 签真机包）。
  `aureole-kit`、`aureole-theme` 适配手机：外壳铺满、让开安全区和软键盘、窄屏下对话框和抽屉变成底部面板、分栏收成单栏加返回、触摸设备默认大号疏密。
  只在模拟器上验证过。见教程第 33 章
- **音视频播放（新的 crate `aureole-media`，门面 `media` 特性，试验性）**：播放引擎自己写，只有解码交给系统。
  - 格式：MP4 / MOV / M4A、Matroska / WebM、WAV、FLAC（自己解）、独立的 MP3、ADTS AAC、Ogg Opus；HTTP 渐进播放、HLS、DASH（自适应码率、直播回看）。
  - `Player`（状态、位置、时长、错误都是信号）和画面元素 `video(&player)`：系统解出的帧直接当纹理上屏，HDR 原生输出和色彩管理，精确跳转、逐帧、变速不变调、循环和播放区间、播放队列。
    自带控件条（进度条、音量、倍速、字幕、音轨、章节、全屏），部位在 `media::parts`，`aureole-theme` 的 `media` 特性让它跟着外观。
  - 字幕（SRT、WebVTT、ASS / SSA，Matroska 和 MP4 内嵌的文字字幕）、多条声音轨、章节、画中画、外屏投放、换声音设备、系统的"正在播放"和媒体键、播放时防休眠。
  - 平台：macOS、iOS 用系统硬件解码；Windows 用 Media Foundation，显卡解出的纹理不经过内存直接采样（4K 60 帧 CPU 从 1.7 个核降到 0.05 个核）；Linux 先能放声音（ALSA、MPRIS），画面的系统解码在后面。
  - 扩展：`MediaSource` 自己交出画面和声音，`register_video_decoder` / `register_audio_decoder` 按编码登记自己的解码器。见教程第 34 章
- **三维（`aureole-3d`，试验性）**：
  - 路径追踪（`raytracing` 特性，默认开；门面 `gpu-ray-tracing`）：`RenderMode::PathTraced`，有硬件光线查询走硬件、没有走软件求交；景深、运动模糊、体积、次表面、多光源，按残余噪点降噪和自适应采样。
    Windows x64 上静态链接 DXC，DX12 开箱走硬件。
  - 编辑器补齐：剖切面和剖切盒（带实心盖）、选中和悬停轮廓、批量变换 `set_transforms`；`editing` 特性的可编辑网格 `EditMesh`（挤出、倒角、环切、细分、桥接……）、撤销重做、点边面选择和编辑笼子、吸附、测量；
    非破坏性细分 `Subdivision`（视口和导出各自的级数，拖动先出预览再后台求精）；视口适配触控板（双指转视角、`Shift` 平移、捏合缩放）。
  - 文件格式（`formats` 特性）：glTF 2.0 导出，OBJ/MTL、STL、PLY 导入导出，KTX2 预压缩纹理；`Scene3D::import`、`export`、`import_async`。
  - 渲染：时间抗锯齿、光追阴影和反射、次序无关透明和按像素的相交透明（`TransparencyMode::PerPixel`）、多层折射、离屏读回线性高光（`render_hdr`、`write_exr`）；图集和像素画贴图（`with_tile_grid`、`with_pixelated`）、不打光的材质 `Material3D::unlit`。
  - 大场景：实例批次、GPU 视锥和层级深度遮挡剔除、多重间接绘制、流式加载和显存预算；离线分簇的分层网格按屏幕误差加载细节页，GPU 骨架求解和剪辑混合。
  - 实时仿真（`simulation` 模块）：多个视口共用一条固定步时间线，播放场景和编辑历史分开；同一场景开多个独立剖切、着色、精度的视图。
  - 不挡游戏引擎：`App::gpu_requirements` 让应用决定显卡特性和限额，`PresentMode::{Vsync, LowLatency, Immediate}`，GPU 分通道计时，自定义通道和顶点阶段。见教程第 32 章
- **画布能画图片**：`cx.image(..)` 画整张图，`.region(..)` 画图集里的一块，像素画硬边、图块无缝、翻转、染色，同一张纹理的图块并成一次绘制。见教程第 15 章
- **HDR 表面**：视频和三维视口共用 `GpuSurfaceOptions::hdr_output(峰值)`，每张表面自己的峰值。
- **输入到呈现计时**：`performance::InputLatency` 分出主线程、排队、取纹理、渲染、呈现各花了多久。
- **`WheelEvent::touch`**：区分触控板上的手指和鼠标滚轮（平滑滚动的鼠标也算鼠标）。
- **颜色**：`Color::srgba(r, g, b, a)` 四个分量都收 0..=1 的小数，`Color::from_linear([r, g, b, a])` 从线性值转回。
- **开发工具**：检查画布内部的对象，展开监视的值、跳到信号。

### 改变

- **GPU 设备丢失可以多次恢复**：以前整个进程只重建一次设备，第二次驱动复位、休眠唤醒就退出。现在重建出来的设备用过 30 秒以后再丢失照常再建，刚建好就又丢失才退出。
- **`Drawing` 不再是 `Send`、`Sync`**：它占着画布里画的图片。在别的线程上准备数据，回到主线程再记。
- **HDR 表面的写法**：`.format(SurfaceFormat::Hdr16).hdr_peak(峰值)` 改成 `.hdr_output(峰值)`。
- **`GpuFrameContext::time` 是 `Duration`**：要浮点秒用 `cx.time.as_secs_f32()`，`dt` 照旧是浮点秒。
- **三维接口**：节点的局部实例改用 `set_node_instances`，`set_instances` 只给独立批次；`set_instance` 返回 `Result<bool, InstanceError>`；`edit_mesh` 返回 `Result<R, EditError>`；
  `InstanceData` 多了 `tile`（直接写结构体的补上 `tile: 0`）；深度格式改成带模板的 `Depth32FloatStencil8`；几何归档改成 `AURMESH2`，旧归档要重新烘焙；直接实现 `FrameDriver` 的改用 `FrameTime`。
  `Material3D`、`Environment3D`、`Node3D` 多了字段，直接写结构体的用 `..Default::default()` 补上；`TextureData` 只能用 `TextureData::new(..)` 建；`color_to_linear_rgba` 改用 `Color::to_linear()`。
  框架交给你读的 `RenderStats3D`、`GpuUsage3D`、`PickHit`、`PickItem`、`CustomPassContext` 标了 `#[non_exhaustive]`，以后加字段不再算破坏性改动。
- **`aureole-kit` 的 `KitTexts` 多了 `back`**：手机上分栏的返回键。
- **单行输入框没有焦点时从开头显示**：放不下的文字以前停在末尾，现在拿到焦点才跟着插入点。

### 修正

- Linux 的 GNOME（Wayland）上系统标题栏里的中文是方块：合成器不画装饰时，标题栏改由框架自己画。
- Linux 软件渲染（lavapipe）上三维路径追踪直接段错误：CPU 上跑的软件适配器不再开可选的硬件光线查询，自动走软件求交。
- 拖动接管或按下取消时连击计数归零；窗口失焦、指针取消后触控板剩下的滑动和惯性不再当成鼠标滚轮。
- 窗口缩放倍率变了以后画布按新的尺寸重新记录；Apple 平台扫完系统字体及时释放临时对象。
- 三维建模交互一批修正：吸附、点选、框选不再碰到背后看不见的点和边；手柄正对或侧对相机时不再乱飞，拖到一半按 Esc 或撤销都能干净地结束；相机拉远参考网格不再整片消失；
  高面数网格拖动快了约 7 倍；建模样例空闲时不再一直重画。

## 0.0.1-beta.5

第五个测试版：新增停靠布局 `aureole-dock`、数据图表 `aureole-charts`、语法高亮 `aureole-highlight`、三维场景 `aureole-3d` 四个官方包，`aureole-kit` 补齐一批高频桌面组件；门面新增试验性的 GPU 视口（`gpu` 特性）和标记写法与样式表（`markup` 特性，配套语言服务器 `aureole-lsp`）；样式改成五级优先级，官方包统一三层定制；发布前统一了配置类型、根样式和布尔查询的命名。

### 新增

- **官方包**（版本跟着框架走，只用门面公开接口，都支持三层定制：部位、实例样式与插槽、无头状态 `*State` 与交互层）：
  - `aureole-dock`（试验性）：工作台停靠布局——多面板拖拽拆分与合并、上下左右四向标签栏、面板 `min/max_width/height` 与 `keeps_size` 约束、布局锁定 `locked`、标签滑行重排、外部拖入、浮动窗八向缩放、拖出即成独立系统窗口并能停回、面板挪动时不重建、撤销重做、命名多工作区、JSON 存取，以及无头交互层 `aureole_dock::interaction`。
  - `aureole-charts`（试验性）：数据图表——折线/面积、柱状/条形、散点/气泡、K 线、箱线、饼/环形、雷达、热力、仪表盘、漏斗、矩形树、旭日、桑基、瀑布、玫瑰、迷你趋势图，可选 `3d` 特性下的三维图型；数据层与悬停层分开画、LTTB 降采样、框选缩放、多图联动、导出 SVG。
  - `aureole-highlight`（试验性）：语法高亮——按行增量、带跨行状态，支持 Rust、TypeScript、JavaScript、JSON、TOML、Python、SQL、Markdown、YAML、Shell、XML、样式表、差异和通用类 C 语言，配色跟着深浅色外观；`aureole-kit` 的 Markdown 代码块也用它。
  - `aureole-3d`（试验性，基于 `gpu` 特性）：三维场景——基于物理的材质、环境光、级联阴影、泛光、环境光遮蔽、色调映射、轨道和自由相机、射线与按像素拾取和框选、线和点（`LineSet` / `PointSet`）、双精度原点的大坐标、自定义表面着色器和每顶点自定义数据、离屏出图（`OffscreenRenderer3D`）、贴在三维表面上能点能打字的界面（`UiTexture`）、会被遮挡和互相避让的标注；动画、粒子、glTF 2.0 加载、变换手柄、碰撞漫游、屏幕空间反射是可选特性（`animation`、`particles`、`gltf`、`gizmo`、`collision`、`reflections`，默认全开）。
- **`aureole-kit` 新组件**：窗口三键 `window_controls`、底部状态栏 `status_bar`、面包屑 `breadcrumb`、可拖动分栏 `split`、Markdown 视图 `markdown`（流式增量）与代码块 `code_block`、步骤条 `stepper`、可搜索组合框 `combobox`、多选下拉 `multi_select`、标签输入 `tag_input`、贴底虚拟消息流 `message_feed`、自适应多行输入栏 `composer`、居中模态框 `dialog`、气泡面板 `popover`、富轻提示 `Toast`（语义色、图标、动作、时长、句柄）、多级菜单 `MenuItem`（图标、子菜单、勾选、禁用、分组标题）、快捷键胶囊 `kbd` 与快捷键录入 `shortcut_field`、文案覆写 `KitTexts`；`top_bar` 加一体模式 `.integrated()`；`list` / `check_list` / `tree` 改为虚拟滚动。
- **`aureole-theme`**：疏密大小 `Size::{Small, Medium, Large}`；工作台（`dock` 特性，默认开）和图表（`charts` 特性）跟着外观换样子。
- **GPU 视口（`gpu` 特性，试验性）**：`aureole::gpu` 提供 `gpu_surface`、`GpuSurfaceOptions`、`GpuSurfaceHandle`、`GpuFrameContext`、`GpuSurfaceRenderer`、`SurfaceFormat::{Srgb8, Hdr16}`，自己的 `wgpu` 通道和界面编进同一个 `CommandEncoder`、同一次提交，照样受圆角裁剪、透明度、浮层、停靠拆分管；另有离屏渲染 `OffscreenSurface` / `offscreen_gpu`、GPU 表面接文字输入的 `SurfaceTextInput`，窗口加了指针锁定 `WindowHandle::set_cursor_locked` 和原始鼠标位移 `on_raw_mouse_delta`。
- **标记写法与样式表（`markup` 特性，试验性）**：`.aur`（花括号、尖括号两种写法）写界面、`.aurs` 写样式；门面导出 `#[aureole::view]`、`#[aureole::view_methods]`、`#[derive(aureole::ViewData)]`、`aur!`、`style_sheet!`、`live_style_sheet!`。发布构建由宏展开成链式代码，调试构建开 `devtools` 时改文件原地热重载；写错时编译期报 `.aur` / `.aurs` 的行列。核心加了混合单位 `calc()` 和 `vw`、`vh`、`em`、`rem`，样式表引擎 `StyleSheet`，`Element` 的 `class`、`class_when`、`part`、`stylesheet`。语言服务器 `aureole-lsp`（`aureole-lsp --stdio`）：诊断、快速修复、补全、悬停、跳转定义、大纲、取色、格式化、语义高亮、折叠。
- **样式与颜色**：`ElementMethods` 补齐 `.style(&样式)`、`.style_with(&样式, 状态)`、`.style_when(条件, &样式)`，基础控件、官方包组件和 `Element` 一致；`HitTest` 命中测试控制；`Color::mix`（在 OKLab 里混色）、`Color::is_dark`（按感知亮度判断深浅）。
- **窗口和响应式**：`Window::active(false)` 打开时不抢焦点；`WindowHandle::content_position()`、`WindowHandle::pointer_position()`；`tagged_writes(f)` 和 `is_tagged_update()`。

### 改变

- **`#[non_exhaustive]` 按用途区分**：框架交给你读的信息、统计、事件、快照照旧标；开发者自己构造的配置、文案、样式与输入结构体（如 `KeyInput`、`Tween`、`Shadow`、`Stroke`、`FocusRing`、`*Texts`、`Look`）不再标，可以写字面量或 `..Default::default()`。
- **五级样式优先级**：部位默认 < 外观改部位 < 样式表规则 < 实例的 `*_style` / `.style(&Style)` < 元素直接设的属性。
- **`aureole-theme` 的特性**：默认只开 `dock`；图表跟着外观换样子要打开 `charts`（`aureole-theme = { version = "0.0.1-beta.5", features = ["charts"] }`）。
- 新加的官方包和 GPU 视口的配置类型统一用 `*Options` 后缀，组件根样式统一用 `.style(&Style)`，布尔查询统一带 `is_`。

### 修正

- 外部纹理的复制只由画它的窗口做：以前多窗口里有 CEF 视图时，画这块内容的窗口可能读到上一帧。
- 拿着拖动、捏合、旋转的元素被移走时（`each` 去掉、`child_keyed` 换内容、浮层关闭、虚拟列表滚出去）先收到 `Cancel`，手势正常收尾。
- `without_animation`：在副作用里调用也不做动画；隔着派生值时不再让下一次无关的修改也直接跳。
- 拖动时每帧跳到指针下的元素不再一顿一顿（收到新轨道的那一帧一定重画）。
- 多行输入框在测量阶段按 `max_height` 截断，嵌套的弹性容器底部不再多出空白。

## 0.0.1-beta.4

第四个测试版：官方库 `aureole-kit`、`aureole-theme`、`aureole-icons` 和独立开发工具窗口 `aureole-devtools-app`（`cargo devtools`）一起发布；外观体系拆成调色板、尺寸、部位三层；模糊与滤镜的过渡交给渲染线程，Apple 芯片上共用内存优化和系统光标大幅降低动画与输入静置的内存占用；补齐 CEF 视图的完整能力与 Linux 支持，新增 Windows 通知激活、`style_when`、`child_keyed`、`segmented` 等能力并完成发布前接口审查。

### 新增

- **官方库**（单独的工作区，版本跟着框架走，只用门面公开接口）：
  - `aureole-kit`：组件包——应用外壳 `shell`（侧栏能藏起来、窄窗口盖在内容上面，顶上可单独设 `top_bar`）、页面 `page`、设置分组 `group` / `setting`、底部动作 `actions`、按钮变体 `.primary()` / `.danger()` / `.danger_primary()`、列表 `list` / `list_row` / `empty`、标签页 `tabs`、对话框 `confirm` / `prompt`、轻提示 `toast`、文字角色、工具栏 `toolbar`、`icon_button`、`search_field`、头像/徽标/标签、折叠面板 `collapsible`、分页 `pagination`、加载中、菜单与右键菜单（`MenuExt`）、提示横幅 `banner`、表单 `form` / `field`、侧边抽屉 `drawer`、多选列表 `check_list` 与批量动作 `selection_bar`、拖动排序 `sortable`、懒加载树 `tree`、命令面板 `commands`（⌘K）。
  - `aureole-theme`：外观包——`Look` 提供 `clear`（通透）、`floating`（浮起）、`tinted`（淡彩）三种现成样式，侧栏、内容区、分组、控件、圆角、强调色可自由组合；应用外壳可用 `shell_window` 去掉系统标题栏并透出系统材质。
  - `aureole-icons`：两千多个线条图标（`icons::bell()` 等），颜色跟着文字，按需链接。
- **外观体系**（`aureole::theme`、`aureole::parts`）：`Theme` 分调色板（`Palette`，含危险色、成功/警告色、`accent_text`、`on_accent`）、尺寸（`Metrics`）、部位（`Part`）三层；运行中换外观颜色立即跟随，`defaults::tone` / `theme::tone` 可绑定调色板颜色。
- **独立开发工具窗口**（`aureole-devtools-app`，`cargo install aureole-devtools-app --version 0.0.1-beta.4` 后运行 `cargo devtools`）：应用装上 `DevtoolsPlugin`（`devtools` 特性）后即可连上，查看和现场修改元素树、源码位置、样式来源与覆盖层、过渡曲线、信号读写关系、帧/输入/动画/写信号时间线、重画闪烁与重画原因、合成层分布；内置控制台（接管标准输出/错误、`tracing`、panic 与 `aureole::console` 的 `log!` / `trace!` / `watch` / `stopwatch`）和性能页（帧率、分线程 CPU、内存、GPU、显存与慢机模拟）。
- **CEF 视图补齐与 Linux 支持**（`aureole-webview`，试验性）：新增 `page.bridge()` 双向类型化通信（`handle` / `handle_async` / `post` / `emit` / `BridgePolicy`）、`evaluate` / `evaluate_in` / `run_script`、`register_scheme` 与 `serve_directory`、请求拦截与响应钩子（`set_interceptor` / `set_response_hook`）、截图 `capture`、PDF 导出 `print_to_pdf`、DevTools 协议访问和透明底色；支持 Linux（Wayland / X11）运行与 `cargo bundle` 打 `.deb` / AppImage 包。
- **按条件开关样式对象**：`.style_when(条件, &样式)`，按信号、派生值或闭包切换整组样式而不重建元素，支持过渡动画。
- **按 key 换内容与分段控件**：`child_keyed(key, 视图)` 先退场再挂载新内容；`segmented` / `Segmented` 支持滑动底块过渡。
- **Windows 通知中心激活**：登记 COM 激活器后，用户从通知中心点击历史通知可唤醒应用并经 `App::on_open` 收到 `OpenSource::Notification { data, action }`。
- **单行输入框与无障碍增强**：单行输入框支持 `width(auto())` 随输入及输入法组字自适应宽度和 `.select_on_focus(true)`；新增 `accessibility_control_name` 为容器内的无名控件统一命名；`Harness::simulate_platform` 支持在测试中模拟不同平台的能力和惯例；`ExternalTexture::copy_from` 与 `UpdateContext::begin_drag_out` 等扩展接口。

### 改变

- **发布前接口审查**：16 个公开枚举（`Property`、`PropertyValue`、`State`、`NamedKey`、`Ime`、`SubmitKey`、`ColorFormat`、`ColorSpace`、`ColorOutput` 等）和 55 个公开结构体标 `#[non_exhaustive]`，配置/输入类型提供链式构造函数（如 `KeyInput::new`、`OpenRequest::new`、`ExternalDropData::new`）。
- **外观接口整理**：`aureole::defaults` 改名为 `aureole::theme`，尺寸常量收归 `theme::metrics()`，调色板读取改为 `palette()` 按值返回，控件部位公开在 `aureole::parts`。
- **内边距与间距收长度**：`padding*`、`gap*` 支持 `Length` 与百分比。
- **样式覆盖规则调整**：只改平时的底色时，悬停和按下色按新底色自动推导，不再失去反馈。
- **CEF 视图接口整理**：`eval` 改名 `run_script`，消息收发迁至 `page.bridge()`，DevTools 操作迁至 `page.dev_tools()`，请求协议改用 `register_scheme` / `serve_directory`，操作结果统一返回 `Reply<T>`。
- **依赖升级与最低 Rust 版本**：最低 Rust 版本提到 **1.92**；升级 CEF 至 158、parley 至 0.13、taffy 至 0.16、usvg 至 0.50；字形栅格化改用 skrifa + zeno（去除重复字体库，最小发布二进制缩小约 1.4 MB）；`GpuInfo.backend` 改用框架自己的 `GpuBackend`。

### 修正与优化

- **渲染线程推进模糊与滤镜过渡**：`.transition(Property::Blur / Filter, ..)` 由渲染线程独立推进，主线程不再每帧重建显示列表。
- **Apple 芯片统一内存与系统光标优化**：共用内存设备上显示列表、图集、图片、动图、背景拷贝及 CEF 纹理直接写并通过渲染通道绘制，避免拷贝命令导致的驱动额外常驻占用（持续动画少占 ~80–96 MB）；macOS 上聚焦输入框静置时光标闪烁交给系统图层，不再每 0.53 秒出帧（单输入框静置内存从约 152 MB 降至 32 MB）；后台扫描系统字体并在窗口显示后立即提交合成，缩短首帧时间。
- **Windows 稳定性与显存优化**：后台预热 D3D12 设备加快启动；缩小 DX12 描述符堆与 wgpu 显存块上限降低显存和内存占用；修复设备销毁与后台释放适配器互锁卡死、开发工具套接字超时断连以及标题栏缺少窗口按钮的问题。
- **绘制、窗口与编辑修正**：窗口被完全遮挡时限制每秒最多一帧并及时提交上传避免内存持续增长；离屏分组对齐偶数像素消除直角边界差异；修复模糊过渡因内容签名遗漏模糊半径而不动的 bug；自算选区矩形修复两端对齐选区与万段全选卡顿；修复输入法组字期间信号改写丢失与换行未规整写回问题；修复滚动视口内元素挂载即聚焦及半透明元素滚动裁剪错误。

## 0.0.1-beta.3

第三个测试版：多了试验性的 CEF 视图（新的 crate `aureole-webview`），框架这边补上了外部纹理、打印、表格、跨窗口拖放、
自定义的剪贴板和拖放格式；macOS 的低电量模式下只出 60 帧，修了 Windows 上改窗口大小、安装程序和字符网格的问题。

### 新增

- **CEF 视图**（新的 crate `aureole-webview`，试验性）：内嵌 CEF 内核，画面离屏画进外部纹理，当成普通元素合成，圆角、透明度、变换、动画对它都有效。
  第一个视图挂载时才加载内核。页面要应用出面的事（对话框、选文件、下载、权限、新窗口、右键菜单、认证、证书错误）是控制器上的钩子，
  页面的状态是信号，配置（`WebProfile`）管 Cookie、缓存、代理、请求拦截、用户脚本，`window.aureole` 互发消息，`app://` 放应用自带的页面。
  macOS、Windows 上能用、能用 `cargo bundle` 打包（macOS 默认开沙箱，Windows 可以开）；Linux 上能编译，没在真机上跑过。
  编译时下载内核、要 cmake 和 Ninja，不在框架的工作区里，单独依赖，见[它的说明](https://github.com/ruoyu-lab/aureole/blob/master/crates/webview/README.md)。
- `is_low_power_mode()`：系统开没开低电量模式（macOS）、节电模式（Windows）。
- `WindowHandle::refresh_rate()`：窗口所在显示器的刷新率（每次调用问一次系统）。
- **外部纹理**：框架以外的代码往 GPU 纹理里画、交给渲染器合成。`ExternalTexture::new()` 拿编号，`set(gpu, 纹理)`、`changed()`；元素种类用 `PaintContext::external_texture(编号)` 铺满内容区，圆角、透明度、变换、裁剪和图片一样；主线程用 `shared_gpu()` 拿窗口共用的设备。
- **运行中挂退出钩子**：`at_exit(闭包)`，排在 `App::on_exit` 挂的后面。
- **打印**：`PrintJob::new(|page: &PageSetup| 每一页的元素).title(..).print().await` 弹出系统的打印对话框，用户选好打印机和纸张以后按能印到的范围排版，每页画成位图（按浅色外观，最多 300 点每英寸）交给打印机，结果是 `PrintOutcome`。macOS、Windows 有（`Capabilities::supports_print`）。
- **元素之间的拖放跨窗口**：拖着元素到了同一个应用的另一个窗口时交给系统的拖放，数据留在进程里，那个窗口的元素照常进入、经过、离开、`on_drop`；结果回到源元素的 `on_drag_out_end`。窗口宿主多了 `HostWindow::app_window_at`、`WindowTree::element_drag_over` / `element_drag_leave` / `element_drop`，测试工具有 `set_app_windows`、`take_drag_out_request`。macOS、Windows 有。
- **拖进来读带格式的文字和应用自己定的格式**：`ExternalDropEvent::rich_text`、`ExternalDropEvent::custom(格式名)`，自己定的格式要先 `aureole::accept_drop_format(格式名)` 登记（在 `App::run` 之前）；`ExternalDataKinds` 多了 `RICH_TEXT`、`CUSTOM`。macOS、Windows 有。
- **拖到应用外面带更多格式**：`DragOut::image`、`DragOut::rich_text`、`DragOut::custom`，`with_text`、`with_image`、`with_rich_text`、`with_custom`、`with_files` 一起拖几种，和剪贴板一样接收的程序挑自己认的；只拖图片时拖动的图像是这张图。macOS、Windows 有。
- **剪贴板放应用自己定的格式**：`ClipboardContent::custom(格式名, 字节)`、`clipboard::read_custom(格式名)`，字节原样放、原样读，可以和标准格式一起放；能力是 `supports_clipboard_custom`（macOS、Windows 有，Linux 没有）。
- **把元素滚进视口**：`ElementHandle`（`.element_handle(h)` 挂到任何元素上），`scroll_into_view()` 平滑、`jump_into_view()` 立即，由内到外每一层视口都滚到正好露出它。请求在下一次布局之后执行，刚加进来的元素同一刻就能要求滚过去。
- **表格**：`table(数据, key)` 加 `TableColumn`，十万行也只挂载看得见的部分。固定表头、横向滚动、单选和多选（`Signal<Option<K>>`、`Signal<Vec<K>>`）、键盘（方向键、翻页、Home、End，Shift 选一段，主修饰键 + A 全选）、拖动调列宽、点表头改排序状态（数据由应用排）、单元格自己搭、`.row_element` 给行加东西，每个部位都收样式对象，读屏软件能读出行和列头；能选中时每一格带着这一行的选中状态，Windows 的读屏软件也知道哪些行选中了。
- 无障碍：`accessibility_active` 标出有焦点的容器里的当前项，读屏软件的焦点跟着它走。
- `ListSource::reader`、`ListReader`：在虚拟列表外面按引用读同一份数据。
- `font_family` 可以写逗号隔开的几个字体：`.font_family("Monaco, Menlo")`，前面的优先。以前整串被当成一个名字，找不到时用系统的比例字体，字符网格的排版会错乱。

### 改变

- **点击按画出来的形状判断**：圆角外面、路径没画到的地方（填充按填充规则，描边看离线条够不够近）不再算点中，点击落到下面的元素上；以前按布局矩形，圆角按钮的角外面、图标笔画之间的空隙也算。角上有子元素时：元素没裁剪子元素照样点得到，`clip(true)` 的连子元素一起点不到。直接把点击挂在路径图标上的，点空隙不再触发：把点击放到外面的容器上。

### 修正

- **macOS 开着低电量模式时框架白画一半的帧**：系统只显示每秒 60 帧，显示链接照样按 120Hz 走。现在帧时钟降到每秒 60 帧，开了、关了时跟着换。
- **卸载程序没卸完时安装目录里的 `uninstall.exe` 也被删掉**（Windows）：卸载窗口直接关掉、点取消、卸到一半取消或失败（已经撤销）、静默卸载失败，退出时都会删掉原来的卸载程序，之后"应用和功能"里再卸载报找不到文件。现在只有卸载完成了才删原来的 `uninstall.exe` 和空了的安装目录，别的情况只删拷到临时目录的那份。
- **默认的安装向导在深色外观下字看不清**：页面写死白底，标题、复选框的文字跟着外观变浅。现在底色、文字、说明、错误的颜色都跟着外观。
- **默认向导左边一栏是名字的第一个字**：没给图片时显示应用图标（安装时从安装包里取，卸载时读安装目录里的那份；.ico 里取最大的一张），没有图标才用第一个字。
- **预发布的版本号在安装程序里被截掉后缀**：`0.2.1-beta` 在向导、"应用和功能"的显示版本、安装程序的文件名里照原样；只在系统只认数字的地方（应用包的版本、文件版本）写成 `0.2.1`。
- Windows 上 125%、150%、175% 缩放时，下拉选择弹出的列表、右键菜单、对话框这些浮层里的字发虚：浮层只取整到逻辑像素，150% 下逻辑坐标是奇数时整层落在半个物理像素上，合成时按半个像素采样。现在按窗口的缩放对齐到物理像素（100%、200% 不受影响，所以 Mac 的视网膜屏上看不出来）。
- 字体里没有的符号（⏺ ⎿ ⟳，Monaco、Courier New 里的 ❯ ✻ ✔）显示成缺字符号：系统的回退按文字种类找，问不到这些字。现在每个平台有一份符号字体接在回退的最后，只有原来缺字的字才用到它们，普通文字和字符网格都一样。Windows、Linux 的列表还没在真实桌面上验证过。
- 字符网格：四分之一方块（▖ ▗ ▙ ▛ 等）、粗线、双线、圆角、虚线、斜线的制表符用的是字体里的字，行高大于 1 时接不上。现在 U+2500 ~ U+259F 全部由框架自己画，铺满格子，和字体无关。
- 字符网格：回退来的字比格子宽很多时盖到旁边的格子上，现在缩小到放得下。
- Windows 上拖动窗口边缘改大小时画面几乎不动，松手后要过将近一秒才跟上，新扩出来的地方先是黑的：鼠标拖动每秒几百次改大小，渲染线程每一次都重建交换链（一次十几毫秒），一帧都画不出来。现在积压的几次改大小只按最后一次重建。RTX 4090 上实测：拖动中从 0 帧到每秒约 40 帧，松手后画出最终大小从 832 毫秒到 12 毫秒。
- Windows、Linux 上一个小窗口也占两三百 MB：wgpu 的显存分配器（Vulkan、DX12）按"性能优先"一开始就向驱动要 128MB、64MB 起的整块，核显上这些都算进进程的内存。改成按小块要，同一个窗口在核显上 283MB → 104MB，在 RTX 4090 上独占显存 254MB → 74MB；框架自己的图集、纹理、缓冲没变。macOS 不受影响。

## 0.0.1-beta.2

第二个测试版：框架自带的样子有了深色，默认跟着系统；补上了写应用时常用到的几项能力，修了 macOS 上窗口位置和缩放的问题。有破坏性改动，见"改变"。

### 新增

- **深色**：应用的外观 `AppearanceMode`（`System` 跟着系统，默认；`Light`；`Dark`），`App::appearance_mode(..)`、`set_appearance_mode(..)`、`appearance_mode()`，生效的外观 `appearance()`（响应式）。框架自带的样子有浅色、深色两套调色板（`defaults::Palette::LIGHT`、`Palette::DARK`），`defaults::palette()` 按生效的外观取，自己的颜色要跟着深浅变时在闭包里读它。
- 拖放时跟着指针走的样子能限制位移（见教程第 11 章）：`drag_preview_axis(Direction::Row)` 只横着走、`Direction::Column` 只竖着走，`drag_preview_contained(true)` 碰到父元素的边就停住。横着的标签条、看板的列排序时不再上下飘，也不会被裁剪的父元素切掉一半。影子和抬起都生效，找放置目标照样看指针。
- 单边的内边距：`padding_left`、`padding_right`、`padding_top`、`padding_bottom`，不管调用的先后都盖过 `padding` 和 `padding_x` / `padding_y`。定时器 `after`、`every` 进了前导模块。
- 画布量文字：`Canvas::text_metrics(内容, &样式)` 返回 `CanvasTextMetrics`（宽、高、基线），和 `Canvas::text` 排得一样；自己的元素种类在 `update` 里用新的 `Drawing::record_in(cx, ..)` 画也量得出。
- 显示器列表 `aureole::displays()`（`DisplayInfo`：名字、位置、大小、缩放比例、是不是主显示器，`contains` 判断点在不在上面），和 `WindowHandle::position()` 是同一套坐标；测试工具 `Harness::set_displays`。
- 系统提示音 `aureole::beep()`：macOS、Windows 放用户在系统设置里选的那一个，Linux 返回 `false`；测试工具 `Harness::beep_count()`。平台层 `NotificationService::beep`（有默认实现）。
- 存值 `stored_value(..)` / `StoredValue<T>`：不需要响应的值（`Rc` 包着的服务、配置）换一个 `Copy` 的句柄，和信号一样归作用域，闭包直接捕获，不用先克隆；读写不订阅也不通知（见教程第 3 章）。
- 读已释放的信号、派生值时，panic 的位置是读的那一行，调试构建里信息还写着它是在哪一行创建的。`Signal::try_get`、`try_with`、`Memo::try_get`、`try_with` 在释放后返回 `None`。
- 平台层：`WindowService::run_outside_event_callback`，等这次系统事件处理完、在窗口库的事件回调外面执行（有默认实现：直接执行）。

### 改变

- **框架自带的样子默认跟着系统的深浅色**：窗口底色、没设颜色的文字、选区、滚动条、基础控件、输入框、提示、窗口的标题栏和材质在深色系统上换成深色那套（只换中性色，强调色不变）；以前一直是浅色。自己写死了浅色背景、又没设文字颜色的地方会变成浅底浅字：颜色写成读 `palette()` 的闭包，或者 `App::appearance_mode(AppearanceMode::Light)` 固定成浅色。`aureole::defaults` 的颜色常量（`BACKGROUND`、`SURFACE`、`TEXT`、`ACCENT`……）换成了调色板的字段：`Palette::LIGHT.text`、`palette().text`。
- 样式对象合起来时，后写的状态连同上面的悬停、焦点、按下一起盖过前面的：只改了"勾选"的颜色，勾上以后悬停、按下不再变回默认的；只改了平时的底色，悬停、按下时也是它（默认配着默认底色的悬停色一起让掉）。勾选、选中、展开、禁用这些别的样子照旧留着。以前靠默认悬停效果的，现在要在样式对象里自己写悬停。
- 调试构建默认显示框架的警告：应用没装 `tracing` 的订阅者时，`App::run` 装一个最小的，把框架自己的警告和错误（滚动视口高度是 0、属性设错了元素、快捷键写错、GPU 出错……）打到标准错误。自己装了订阅者的、发布构建不受影响；要自己装的话放在 `App::run` 之前。

### 修正

- Windows 上应用是深色时，窗口材质（Mica）仍然按浅色画：现在在窗口上写深色标记（设材质之前），深浅变了再设一次材质类型。Windows 是实验性的，这一条还没在真机上确认过。
- macOS 上 `Window::position(x, y)` 放的是内容区的左上角，`WindowHandle::position()` 读的却是整个窗口的，差一个标题栏的高度：存下位置、下次启动再放回去时，窗口每次往上漂一截。现在三者都是整个窗口连同标题栏的左上角。
- macOS 上双击拖动区域、`WindowHandle::set_maximized` 缩放窗口时，动画的约 0.35 秒里内容停着不动，结束后才一下跳到新的大小。现在缩放动画的每一步都按新的大小出一帧，`is_maximized` 在缩放中保持设的值。

## 0.0.1-beta.1

第一个公开的测试版。API 还会改，第一个正式版之前任何版本都可能有破坏性改动。

有这些：

- 窗口和事件循环、跟着显示器刷新的帧调度、输入法、渲染（wgpu）
- 细粒度信号、链式 API、样式对象
- 布局、文字和富文本、图片和矢量图标、画布、虚拟列表、滚动
- 动画：过渡、弹簧、关键帧、时间线、共享元素，合成层的动画在渲染线程上推进
- 基础控件：按钮、输入框、复选框、开关、单选组、下拉选择、滑块、进度条、数字输入、日期、时间、颜色、文件选择
- 拖放、快捷键、菜单栏、托盘、通知、无障碍
- 不开窗口的测试工具（`testing` 特性）、文件热加载和重新编译后原地重启（`devtools` 特性）
- 打包工具 `cargo bundle` 和用 Aureole 写的安装程序

平台：主要支持 macOS；Windows、Linux 是实验性的，还没在真实桌面上验证过。
