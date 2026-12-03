//! 开发工具窗口。用 `cargo devtools`（或者在框架仓库里 `cargo run -p aureole-devtools-app`）打开，
//! 自己会找到装了 `DevtoolsPlugin` 的应用并连上

fn main() {
    aureole_devtools_app::run();
}
