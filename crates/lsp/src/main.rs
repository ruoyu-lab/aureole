//! `aureole-lsp` 可执行入口：通过标准输入输出运行 LSP 3.17 语言服务器。

use std::io;
use std::process::ExitCode;

use aureole_lsp::Server;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    if let Some(arg) = args.next() {
        match arg.as_str() {
            "-V" | "--version" => {
                println!("aureole-lsp {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "-h" | "--help" => {
                println!(
                    "aureole-lsp {} — Aureole .aur / .aurs 语言服务器\n\n用法：\n  aureole-lsp [--stdio]   通过标准输入输出启动 LSP 服务\n  aureole-lsp --version   打印版本号",
                    env!("CARGO_PKG_VERSION")
                );
                return ExitCode::SUCCESS;
            }
            "--stdio" => {}
            other => {
                eprintln!("未知参数：{other}（使用 --help 查看用法）");
                return ExitCode::from(2);
            }
        }
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut server = Server::new();
    match server.run_io(stdin.lock(), stdout.lock()) {
        Ok(0) => ExitCode::SUCCESS,
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("aureole-lsp 传输错误：{err}");
            ExitCode::FAILURE
        }
    }
}
