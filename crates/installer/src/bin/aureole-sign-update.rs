//! 在发布端为已有的 Aureole 安装包生成更新清单。私钥从指定文件读取，不写入清单。

use std::{fs, io::Write, path::Path, process::ExitCode};

// 只在发布端显式请求时生成。公钥写入独立文件，私钥不经过标准输出。
fn keygen(secret: &Path, public: &Path) -> Result<(), String> {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let private = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).map_err(|_| "无法生成签名密钥")?;
    let pair = Ed25519KeyPair::from_pkcs8(private.as_ref()).map_err(|_| "无法读取新密钥")?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(secret).map_err(|e| format!("无法新建私钥文件，{e}"))?;
    let mut save = || -> std::io::Result<()> {
        let mut out = fs::File::create_new(public)?;
        file.write_all(private.as_ref())?;
        file.sync_all()?;
        out.write_all(pair.public_key().as_ref())?;
        out.sync_all()
    };
    if let Err(error) = save() {
        drop(file);
        let _ = fs::remove_file(secret);
        return Err(format!("无法保存密钥，{error}"));
    }
    Ok(())
}

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if let [mode, secret, public] = &args[..]
        && mode == "--generate-key"
    {
        return match keygen(Path::new(secret), Path::new(public)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    let [package, target, channel, expires, key, output] = &args[..] else {
        eprintln!("生成密钥：aureole-sign-update --generate-key 私钥.pk8 公钥.bin");
        eprintln!("用法：aureole-sign-update 安装包 系统-架构 通道 到期Unix秒 私钥.pk8 输出.json");
        return ExitCode::from(2);
    };
    let result = (|| -> Result<(), String> {
        let key = fs::read(key).map_err(|e| format!("无法读取私钥文件，{e}"))?;
        let bytes = aureole_installer::update::sign_release(
            Path::new(package),
            target.to_str().ok_or("无效的目标")?,
            channel.to_str().ok_or("无效的通道")?,
            expires.to_str().and_then(|s| s.parse().ok()).ok_or("到期时间应为 Unix 秒")?,
            &key,
        )?;
        let mut file = fs::File::create_new(output).map_err(|e| format!("不能创建清单，{e}"))?;
        file.write_all(&bytes).and_then(|_| file.sync_all()).map_err(|e| format!("写清单失败，{e}"))
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
