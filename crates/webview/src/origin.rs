//! 地址的来源（`协议://主机[:端口]`）：页面和应用说话时按它认哪些页面算数（桌面和手机共用）。

/// 地址的来源：`协议://主机[:端口]`，默认端口（http 的 80、https 的 443）不写；没有主机的地址（`file:`、`data:`、
/// `about:`、`blob:` 以外解析不了的）是 `null`。`blob:` 地址的来源是它包着的那个地址的
pub fn origin_of(url: &str) -> String {
    let url = url.trim();
    let url = url.strip_prefix("blob:").unwrap_or(url);
    let Some((scheme, rest)) = url.split_once("://") else { return "null".into() };
    let scheme = scheme.to_ascii_lowercase();
    if scheme == "file" || scheme.is_empty() || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return "null".into();
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // 去掉用户名、密码
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, host)| host).to_ascii_lowercase();
    if host_port.is_empty() {
        return "null".into();
    }
    let default_port = match scheme.as_str() {
        "http" | "ws" => Some("80"),
        "https" | "wss" => Some("443"),
        _ => None,
    };
    let host_port = match (host_port.rsplit_once(':'), default_port) {
        // `[::1]:80` 这种：冒号在方括号外面才是端口
        (Some((host, port)), Some(default)) if port == default && !host.ends_with(':') && !port.contains(']') => host.to_owned(),
        _ => host_port,
    };
    format!("{scheme}://{host_port}")
}
