# aureole-charts

Aureole 的官方数据图表包：折线/面积/柱状/散点/K 线/箱线、饼/环形、雷达、热力、仪表盘、漏斗与迷你趋势图，双层零重绘交互、降采样、SVG 矢量导出与三层主题定制

[Aureole](https://github.com/ruoyu-lab/aureole) 框架的官方库，用法见[文档](https://docs.rs/aureole-charts)和[示例应用](https://github.com/ruoyu-lab/aureole/tree/master/packages/notes)。

## 官方参考示例：数据图表

```bash
cd packages && cargo run --release -p aureole-charts --example charts_demo
# 含三维图型
cd packages && cargo run --release -p aureole-charts --features 3d --example charts_demo
```
