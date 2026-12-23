use zed_extension_api as zed;

struct Aureole;

impl zed::Extension for Aureole {
    fn new() -> Self { Self }

    fn language_server_command(&mut self, _: &zed::LanguageServerId, worktree: &zed::Worktree) -> zed::Result<zed::Command> {
        let command = worktree.which("aureole-lsp").ok_or_else(|| "请先运行 cargo install aureole-lsp --version 0.0.1-beta.8 --locked".to_owned())?;
        Ok(zed::Command { command, args: vec!["--stdio".to_owned()], env: vec![] })
    }
}

zed::register_extension!(Aureole);
