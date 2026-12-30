use zed_extension_api as zed;

struct Aureole;

impl zed::Extension for Aureole {
    fn new() -> Self { Self }

    fn language_server_command(&mut self, _: &zed::LanguageServerId, worktree: &zed::Worktree) -> zed::Result<zed::Command> {
        let command = worktree.which("aureole-lsp").ok_or_else(|| format!("请安装与扩展同版本的语言服务。可运行 cargo install aureole-lsp --version {} --locked", env!("CARGO_PKG_VERSION")))?;
        Ok(zed::Command { command, args: vec!["--stdio".to_owned()], env: vec![] })
    }
}

zed::register_extension!(Aureole);
