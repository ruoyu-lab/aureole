# Aureole

打开受信任的本地项目，在 `.aur` 或同名 `.aurs` 上点标题栏的预览图标。支持直接编辑、切换外观和 Alt 点击返回声明位置。实时预览只读取所在工作区的视图、样式和同名 `.preview.json`，不执行项目 Rust 代码。自定义原生组件请显式运行项目。

在框架仓库根目录执行 `cargo install --locked --path crates/lsp` 安装语言服务器。用 `aureole.serverPath` 指定其他位置。开发和检查命令需要另行安装 `aureole-cli`。通过 `aureole.previewFont` 可以选择本地字体。

预览数据示例

```json
{"count": 0, "add": {"increment":"count"}, "reset":{"reset":"count"}}
```

预览使用 Fira Sans 和 [Noto Sans SC](https://github.com/google/fonts/tree/main/ofl/notosanssc) 常规字重子集 Aureole Preview SC。字体许可随扩展分发。
