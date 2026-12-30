# 官方库

建在框架公开接口上的库。和框架同一个仓库，单独一个工作区：
框架的构建、测试不编它们；它们只依赖门面 `aureole`，和第三方的包站在同一个位置。

| 包 | 做什么 |
|---|---|
| `aureole-kit` | 组件包：应用外壳（侧栏可收放和拖动改宽、独立或一体标题栏、可复用窗口三键、底部状态栏）、面包屑、可拖动分栏、Markdown 视图（流式增量分块）与独立代码块、步骤条、页面、设置分组、虚拟列表/多选列表/懒加载树、拖动排序、标签页、可搜索组合框与多选下拉、标签输入、贴底虚拟消息流与自适应多行输入栏、确认/输入/自定义对话框、气泡面板、富轻提示、按钮变体、文字角色、工具栏、搜索框、快捷键胶囊与录入框、头像/徽标/标签、折叠面板、分页、加载中、多级带图标菜单、提示横幅、表单、侧边抽屉与命令面板；全部组件支持三层定制（`Part` / 实例 `*_style` 与插槽 / 无头 `*State` + `.view`） |
| `aureole-dock` | 工作台停靠布局包：面板任意拆分与标签合并、上下左右四向标签栏、面板最小/最大宽高约束与 `keeps_size` 保持、全局布局锁定、标签栏内滑行重排与撕出停靠、外部元素拖入、分隔线缩放、浮动窗口移动与八向缩放、拖出成独立窗口、跨组移动不重建面板、撤销重做、命名多工作区、JSON 持久化与公开无头交互层 `interaction` |
| `aureole-charts` | 数据图表包：折线/面积（不冲过数据点的平滑、阶梯、断点、堆叠/百分比堆叠、双 Y 轴）、柱状/横向条形、散点/气泡、金融 K 线 + 均线、统计箱线图、饼/环形图、雷达图、热力图（Oklab 感知均匀色阶与交互式色阶条）、仪表盘、转化漏斗图、矩形树图（可下钻）、旭日图（可下钻）、桑基图（双向路径高亮）、瀑布图、南丁格尔玫瑰图与迷你趋势图；数据层和悬停层分开画（悬停时数据不重画）、LTTB 降采样、框选缩放、多图联动、动效、导出 SVG、三层定制 |
| `aureole-highlight` | 语法高亮：按行做、带跨行状态，Rust、TS、JS、JSON、TOML、Python、SQL、Markdown、YAML、Shell、XML、样式表、差异和通用的类 C 语言；配色跟着外观。代码编辑器和 Markdown 代码块共用，同一段代码颜色一样 |
| `aureole-3d` | 三维场景包（用门面的 `gpu` 特性）：基于物理的材质、环境光、级联阴影、泛光、环境光遮蔽、响应式场景图、轨道和自由飞行相机、射线和按像素 ID 的拾取、框选、3D 变换 Gizmo、世界锚定 2D 浮层、多视口共享场景与 GPU 实例化三维粒子系统 |
| `aureole-theme` | 外观包：`Look` 有三种现成预设（通透、浮起、淡彩），侧栏、内容区、分组、控件、工作台、图表、圆角、大小、强调色各自能换；对 `aureole-dock`、`aureole-charts` 的依赖都是可选特性，默认只开 `dock`，图表用到时打开 `charts` |
| `aureole-icons` | 图标包：两千多个线条图标，一个图标一个函数，颜色跟着文字，只有用到的进应用 |
| `aureole-notes` | 示例应用（含 `starter` 最小模板、`workbench` 工作台演示与图标目录），不发布 |


## 使用

```toml
[dependencies]
aureole = "=0.0.1-beta.9"
aureole-kit = "=0.0.1-beta.9"
aureole-dock = "=0.0.1-beta.9" # 搭多面板可停靠工作台时加上
aureole-charts = "=0.0.1-beta.9"      # 搭数据可视化看板与统计图表时加上
aureole-3d = "=0.0.1-beta.9"          # 搭 3D 视口、建模/预览工具与实时互动场景时加上
aureole-theme = "=0.0.1-beta.9"
aureole-icons = "=0.0.1-beta.9"
```


## 运行示例

官方组件与三层定制速查见《官方组件与外观速查》，停靠工作台速查见《工作台停靠布局》，数据图表速查见《数据图表》，三维场景与零拷贝 GPU 视口见《三维场景与 GPU 视口》。

仓库里自带可直接运行的示例程序。

- **资料编辑器**用具名插槽组合一张表单，演示校验、还原和异步提交。保存只模拟本地延迟。在 `packages` 目录运行以下命令，另开终端启动 `cargo devtools` 可以检查字段状态和布局。

  ```bash
  cargo run -p aureole-kit --example profile --features devtools
  ```

- **四季体素浮空小岛（3D 官方参考示例）**（14.5 万个体素、顶点环境光遮蔽、折射的池塘和瀑布、四季和晴天/傍晚/星夜切换、变换手柄、框选拾取、贴在三维位置上的地标、两个视口共用一个场景、上万个粒子）：

```bash
cd packages && cargo run --release -p aureole-3d --example floating_island
```

- **完整示例**（七页笔记应用：外观设置、笔记列表与 Markdown 阅读编辑、文件夹、待办、成员、账户与同步、关于，没写一行样式；在"外观"页最上面现场换样子，按 ⌘K 打开命令面板）：

```bash
cd packages && cargo run --release -p aureole-notes
```

- **工作台停靠布局演示**（多面板拆分/合并、外部拖拽入工作台、未保存关闭守卫、浮动与独立系统窗口、撤销重做、命名工作区与布局 JSON 热恢复）：

```bash
cd packages && cargo run --release -p aureole-notes --bin workbench
```

- **数据图表示例**（8 页覆盖全部 16 类图型、矩形树图/旭日图下钻、桑基图双向路径追溯、瀑布/玫瑰图、K 线框选缩放 + SVG 导出、10 万点 LTTB 降采样与多图联动）：

```bash
cd packages && cargo run --release -p aureole-charts --example charts_demo
```


- **最小起手模板**（教程第 28 章的 3 页完整可运行示例）：

```bash
cd packages && cargo run --release -p aureole-notes --bin starter
```

- **图标目录**（按英文词搜两千多个图标，点一下复制写法）：

```bash
cd packages && cargo run --release -p aureole-notes --bin icons
```

