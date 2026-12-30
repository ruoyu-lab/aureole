# Aureole

打开受信任的本地项目，在 `.aur` 或同名 `.aurs` 上点标题栏的预览图标。支持直接编辑、切换外观和 Alt 点击返回声明位置。实时预览只读取所在工作区的视图、样式和同名 `.preview.json`，不执行项目 Rust 代码。自定义原生组件请显式运行项目。

可在仓库外运行 `cargo install aureole-cli aureole-lsp --version 0.0.1-beta.9 --locked`。

在框架仓库根目录执行 `cargo install --locked --path crates/lsp` 安装语言服务器。用 `aureole.serverPath` 指定其他位置。开发和检查命令需要另行安装 `aureole-cli`。通过 `aureole.previewFont` 可以选择本地字体。

预览数据示例

```json
{"count": 0, "add": {"increment":"count"}, "reset":{"reset":"count"}}
```

预览使用 Fira Sans 和 [Noto Sans SC](https://github.com/google/fonts/tree/main/ofl/notosanssc) 常规字重子集 Aureole Preview SC。字体许可随扩展分发。

在命令面板执行“Aureole · 检查开发环境”，可查看 Cargo、CLI 和语言服务器的版本。使用“Aureole · 安装匹配的开发工具”会将精确版本装进扩展自己的版本目录，保留全局工具。显式设置的 `aureole.cliPath` 和 `aureole.serverPath` 优先。

“Aureole · 新建项目”让你选择父目录和项目名，通过 `cargo-aureole new --registry` 生成项目并在新窗口打开。命令仅在受信任的本地工作区可用。语言服务器增量更新 UTF-16 行索引，文件改动或关闭时只重新诊断实际访问过该文件的打开文档。
