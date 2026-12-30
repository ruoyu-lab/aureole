# Aureole

在仓库根目录依次运行 `cargo install --locked --path crates/lsp` 和 `cargo install --locked --path crates/cli`。也可以在仓库外运行 `cargo install aureole-cli aureole-lsp --version 0.0.1-beta.9 --locked`。从扩展页选择安装开发扩展，打开包含 `extension.toml` 的目录。扩展在工作区环境中查找 `aureole-lsp`，通过标准输入输出处理视图与样式的补全、诊断、跳转和格式化。

把这里的 `tasks.json` 条目合入项目的 `.zed/tasks.json`。选择“运行与热重载”可在原生应用窗口交互，选择“深浅色预览”可在编辑器里打开自动刷新的 `preview.png`。这两个任务会运行应用代码，只在信任的项目中使用。

在框架仓库根目录可以单独验证扩展构建。

```sh
rustup target add wasm32-wasip2
cargo build --locked --manifest-path editors/zed/Cargo.toml --target wasm32-wasip2 --release
```

开发扩展安装流程见 [Zed 文档](https://zed.dev/docs/extensions/developing-extensions)。

任务文件中包含项目工具和语言服务器版本检查。运行这两项任务，核对 CLI、语言服务器和应用使用的框架版本。
