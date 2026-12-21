# aureole-web

把 Aureole 的视图挂到浏览器里的 Canvas 上。示例优先用 Dedicated Worker 和 OffscreenCanvas 运行 WASM、布局、动画与绘制。优先使用 WebGPU，CPU 后端默认按帧选择局部重绘、滚动复用、本地整帧或多核分块。也能在主线程运行。试验阶段。

从仓库根目录运行 `sh crates/web/build.sh`，再用 `node crates/web/smoke.mjs` 验证。打开 `target/Aureole-Profiler.html` 逐帧分析交互、定位慢帧并导出记录。用 `target/Aureole-Benchmark.html` 比较两种后端在不同线程与页面负载下的表现。工具安装、接入和限制见教程。

示例使用 Fira Sans 字体，来自 freetype-rs 0.36.0 的示例资源。字体许可见 SIL OFL 1.1。
