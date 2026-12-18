//! CEF 的子进程（渲染、GPU、网络……）跑的程序：只调 CEF 的子进程入口，不碰界面。
//! 打包时放在应用旁边（macOS 上做成应用包里的几个辅助程序）

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn main() {
    std::process::exit(aureole_webview::run_helper());
}

/// 手机上用系统的网页组件，没有子进程程序
#[cfg(any(target_os = "ios", target_os = "android"))]
fn main() {}
