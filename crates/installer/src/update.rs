//! 桌面安装包更新。发布端用 [sign_release] 生成带签名的清单，应用固定公钥、标识和通道。
//! [Updater::prepare] 和 [Prepared::install] 都是阻塞操作，应在后台或独立更新助手里执行。
use crate::{CancelToken, InstallOptions, Installer, Package, Progress, Receipt};
use reqwest::{Url, blocking::Client, redirect::Policy};
use ring::{
    digest,
    signature::{self, Ed25519KeyPair},
};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

const LIMIT: u64 = 64 * 1024;
const MAX_PACKAGE: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    app: String,
    version: String,
    target: String,
    channel: String,
    expires: u64,
    file: String,
    size: u64,
    sha256: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    payload: String,
    signature: Vec<u8>,
}

/// 当前系统和架构，例如 `linux-aarch64`。
pub fn target() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn now() -> Result<u64, String> {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|t| t.as_secs()).map_err(|e| e.to_string())
}

fn valid_file(file: &str) -> bool {
    !file.is_empty() && !file.starts_with('.') && file.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn version(s: &str) -> Result<Version, String> {
    Version::parse(s).map_err(|e| e.to_string())
}

fn transfer(
    mut input: impl Read,
    mut output: impl Write,
    size: u64,
    cancel: &CancelToken,
    mut progress: impl FnMut(u64),
) -> Result<[u8; 32], String> {
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buf = [0; 65536];
    let mut received = 0;
    loop {
        if cancel.is_cancelled() {
            return Err("更新已取消".into());
        }
        let n = input.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        received += n as u64;
        if received > size {
            return Err("安装包超过声明长度".into());
        }
        hash.update(&buf[..n]);
        output.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        progress(received);
    }
    if received != size {
        return Err("安装包下载不完整".into());
    }
    Ok(hash.finish().as_ref().try_into().expect("SHA-256 固定 32 字节"))
}

/// 在发布机读取打包工具生成的安装包。返回的 JSON 与安装包放在同一目录。
/// `expires` 是到期的 Unix 秒数。只把公钥放进应用，私钥不得随应用分发。
pub fn sign_release(path: &Path, target: &str, channel: &str, expires: u64, pkcs8: &[u8]) -> Result<Vec<u8>, String> {
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| "无效的 Ed25519 PKCS#8 私钥")?;
    let file = path.file_name().and_then(|s| s.to_str()).filter(|s| valid_file(s)).ok_or("安装包名只能使用字母、数字、点、横线和下划线")?;
    let package = Package::open(path).map_err(|e| e.to_string())?;
    let manifest = package.manifest();
    let input = File::open(path).map_err(|e| e.to_string())?;
    let size = input.metadata().map_err(|e| e.to_string())?.len();
    if expires <= now()? || target.is_empty() || channel.is_empty() || manifest.uninstaller || size > MAX_PACKAGE {
        return Err("请检查安装包、通道、目标和到期时间".into());
    }
    if channel == "stable" && !version(&manifest.version)?.pre.is_empty() {
        return Err("稳定通道不接受预发布版本".into());
    }
    let release = Release {
        app: manifest.identifier.clone(),
        version: version(&manifest.version)?.to_string(),
        target: target.into(),
        channel: channel.into(),
        expires,
        file: file.into(),
        size,
        sha256: transfer(input, std::io::sink(), size, &CancelToken::default(), |_| {})?,
    };
    let payload = serde_json::to_string(&release).map_err(|e| e.to_string())?;
    let signature = pair.sign(payload.as_bytes()).as_ref().to_vec();
    serde_json::to_vec(&Envelope { payload, signature }).map_err(|e| e.to_string())
}

/// 使用固定公钥检查一个应用的一个发行通道。不会自动注册后台服务。
#[derive(Clone)]
pub struct Updater {
    app: String,
    current: Version,
    channel: String,
    key: [u8; 32],
}

impl Updater {
    /// `current` 为当前运行版本，`key` 为发布者的 32 字节 Ed25519 公钥。
    pub fn new(app: &str, current: &str, channel: &str, key: [u8; 32]) -> Result<Self, String> {
        if app.is_empty() || channel.is_empty() {
            return Err("需要应用标识和通道".into());
        }
        Ok(Self { app: app.into(), current: version(current)?, channel: channel.into(), key })
    }

    fn verify(&self, bytes: &[u8]) -> Result<Option<Release>, String> {
        if bytes.len() as u64 > LIMIT {
            return Err("更新清单过大".into());
        }
        let envelope: Envelope = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        signature::UnparsedPublicKey::new(&signature::ED25519, self.key)
            .verify(envelope.payload.as_bytes(), &envelope.signature)
            .map_err(|_| "更新清单签名无效")?;
        let release: Release = serde_json::from_str(&envelope.payload).map_err(|e| e.to_string())?;
        if release.target != target() || release.app != self.app || release.channel != self.channel {
            return Err("更新的应用、系统架构或通道不符".into());
        }
        if now()? >= release.expires || !valid_file(&release.file) || !(1..=MAX_PACKAGE).contains(&release.size) {
            return Err("更新已过期或文件信息无效".into());
        }
        let next = version(&release.version)?;
        if self.channel == "stable" && !next.pre.is_empty() {
            return Err("稳定通道不能安装预发布版本".into());
        }
        Ok(next.cmp_precedence(&self.current).is_gt().then_some(release))
    }

    /// 通过 HTTPS 检查清单并下载同目录的更新。没有新版本时返回 None。
    /// 下载进度参数分别为已收字节数和总字节数。
    pub fn prepare(&self, url: &str, cancel: &CancelToken, progress: impl FnMut(u64, u64)) -> Result<Option<Prepared>, String> {
        let url = Url::parse(url).map_err(|e| e.to_string())?;
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return Err("更新清单需要 HTTPS 地址".into());
        }
        if cancel.is_cancelled() {
            return Err("更新已取消".into());
        }
        let client = Client::builder()
            .https_only(true)
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .build()
            .map_err(|e| e.to_string())?;
        let fetch = |url| {
            let response = client.get(url).send().map_err(|e| e.without_url().to_string())?;
            if !response.status().is_success() {
                return Err(format!("更新服务返回 {}", response.status()));
            }
            Ok(response)
        };
        let mut bytes = Vec::new();
        fetch(url.clone())?.take(LIMIT + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        self.prepare_from(&bytes, |name| fetch(url.join(name).map_err(|e| e.to_string())?), cancel, progress)
    }

    /// 用应用自己的传输层读取更新。只有签名、通道和版本都通过时才向 `open` 请求安装包。
    pub fn prepare_from<R: Read>(
        &self,
        bytes: &[u8],
        open: impl FnOnce(&str) -> Result<R, String>,
        cancel: &CancelToken,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<Option<Prepared>, String> {
        let Some(release) = self.verify(bytes)? else { return Ok(None) };
        if cancel.is_cancelled() {
            return Err("更新已取消".into());
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix("aureole-update-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir().map_err(|e| e.to_string())?;
        let path = dir.path().join("package");
        let output = File::create_new(&path).map_err(|e| e.to_string())?;
        let hash = transfer(open(&release.file)?, &output, release.size, cancel, |n| progress(n, release.size))?;
        if hash != release.sha256 {
            return Err("更新包校验失败".into());
        }
        output.sync_all().map_err(|e| e.to_string())?;
        drop(output);
        let package = Package::open(&path).map_err(|e| e.to_string())?;
        let manifest = package.manifest();
        if manifest.uninstaller || manifest.identifier != release.app || manifest.version != release.version {
            return Err("安装包内容与签名清单不符".into());
        }
        Ok(Some(Prepared { dir, release }))
    }

    /// 在当前应用作用域内启动一次后台检查。返回到主线程后，由应用决定安装时机。
    /// 作用域释放时同时请求停止下载。阻塞的网络读会在返回或超时后观察到取消。
    #[cfg(feature = "ui")]
    pub fn check_in_background(
        &self, url: impl Into<String>, on_ready: impl FnOnce(Result<Option<Prepared>, String>) + 'static,
    ) -> CancelToken {
        let updater = self.clone();
        let url = url.into();
        let cancel = CancelToken::default();
        if aureole::Scope::current().is_some() {
            let token = cancel.clone();
            aureole::on_cleanup(move || token.cancel());
        }
        let token = cancel.clone();
        aureole::spawn_blocking(move || updater.prepare(&url, &token, |_, _| {})).then(on_ready);
        cancel
    }

    /// 供独立更新助手调用。只有当已安装的同一应用存在更新时，才执行安装。
    pub fn update_if_available(
        &self,
        url: &str,
        options: InstallOptions,
        cancel: &CancelToken,
        progress: impl FnMut(Progress),
    ) -> Result<Option<Receipt>, String> {
        self.prepare(url, cancel, |_, _| {})?.map(|staged| staged.install(options, cancel, progress)).transpose()
    }
}

/// 已验证、等待安装的更新。丢弃时清理临时目录。
pub struct Prepared {
    dir: TempDir,
    release: Release,
}

impl Prepared {
    /// 可向用户展示的目标版本。
    pub fn version(&self) -> &str {
        &self.release.version
    }

    /// 目标应用停止后调用。再次验证时限、校验和与安装记录，沿用安装引擎的回滚机制。
    pub fn install(self, options: InstallOptions, cancel: &CancelToken, progress: impl FnMut(Progress)) -> Result<Receipt, String> {
        let previous = Receipt::read(&options.directory).map_err(|e| e.to_string())?;
        if previous.manifest.identifier != self.release.app
            || !version(&self.release.version)?.cmp_precedence(&version(&previous.manifest.version)?).is_gt()
        {
            return Err("安装记录不匹配或版本已更新".into());
        }
        let path = self.dir.path().join("package");
        let file = File::open(&path).map_err(|e| e.to_string())?;
        if transfer(file, std::io::sink(), self.release.size, cancel, |_| {})? != self.release.sha256 || now()? >= self.release.expires {
            return Err("暂存包已变化或更新已过期".into());
        }
        let package = Package::open(&path).map_err(|e| e.to_string())?;
        Installer::new(package, options).run(cancel, progress).map_err(|e| e.to_string())
    }
}
