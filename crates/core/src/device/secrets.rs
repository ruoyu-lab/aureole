//! 安全存储：钥匙串、凭据管理器、Secret Service、Keystore。

use crate::oneshot::Done;
use crate::system::with_backend;

/// 安全存储出错（[`Secrets`]）
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SecretError {
    /// 这个平台、这个环境没有（比如 Linux 没有密钥环服务）
    Unsupported(String),
    /// 用户没有允许（取消了解锁钥匙串、密钥环的窗口），或者设备锁着
    Denied(String),
    /// 系统调用失败、键不对（空的、太长）、内容太大
    Failed(String),
    /// 存的不是文字（[`Secrets::get`] 读到的不是 UTF-8）：用 [`Secrets::get_bytes`] 读
    NotText,
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(reason) | Self::Denied(reason) | Self::Failed(reason) => f.write_str(reason),
            Self::NotText => f.write_str("存的不是文字"),
        }
    }
}

impl std::error::Error for SecretError {}

/// 安全存储的一次读、写、删（系统那一侧收到的）
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SecretRequest {
    /// 读一条
    Read(String),
    /// 写一条（有了就换掉）
    Write(String, Vec<u8>),
    /// 删一条
    Delete(String),
}

/// 安全存储做完时的回调：读到的内容（写、删和没有这一条时是 `None`）
pub type SecretDone = Done<Result<Option<Vec<u8>>, SecretError>>;

/// 系统的安全存储：放登录凭证、令牌、密钥这类不该明文存在文件里的东西。macOS、iOS 是钥匙串，Windows 是凭据管理器
/// （一条最多 2560 字节），Linux 是密钥环（Secret Service），Android 用 Keystore 里的密钥加密。
/// 按应用分开（打包时的包标识符，没有时是可执行文件名），键是应用自己起的名字。
///
/// 读写会等系统（解锁钥匙串、密钥环可能弹出窗口），所以都是异步的，在后台线程上做。
///
/// ```no_run
/// # async fn demo() -> Result<(), aureole::SecretError> {
/// use aureole::Secrets;
///
/// Secrets::set("token", "abc123").await?;
/// let token = Secrets::get("token").await?; // Some("abc123")
/// Secrets::remove("token").await?;
/// # Ok(()) }
/// ```
#[derive(Debug)]
pub struct Secrets;

impl Secrets {
    /// 读一条文字，没有时是 `None`
    pub async fn get(key: &str) -> Result<Option<String>, SecretError> {
        match Self::get_bytes(key).await? {
            Some(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| SecretError::NotText),
            None => Ok(None),
        }
    }

    /// 读一条，没有时是 `None`
    pub async fn get_bytes(key: &str) -> Result<Option<Vec<u8>>, SecretError> {
        request(SecretRequest::Read(key.to_owned())).await
    }

    /// 写一条文字，有了就换掉
    pub async fn set(key: &str, value: &str) -> Result<(), SecretError> {
        Self::set_bytes(key, value.as_bytes()).await
    }

    /// 写一条，有了就换掉
    pub async fn set_bytes(key: &str, value: &[u8]) -> Result<(), SecretError> {
        request(SecretRequest::Write(key.to_owned(), value.to_vec())).await.map(|_| ())
    }

    /// 删一条，本来没有也算成功
    pub async fn remove(key: &str) -> Result<(), SecretError> {
        request(SecretRequest::Delete(key.to_owned())).await.map(|_| ())
    }
}

/// 交给系统那一侧，等它做完（它可以在别的线程上回调）
async fn request(request: SecretRequest) -> Result<Option<Vec<u8>>, SecretError> {
    crate::oneshot::wait(|done: SecretDone| {
        let mut done = Some(done);
        let _ = with_backend(|backend| {
            if let Some(done) = done.take() {
                backend.secret(request, done);
            }
        });
        if let Some(done) = done {
            done(Err(SecretError::Unsupported("没有装上系统那一侧的实现".into())));
        }
    })
    .await
}
