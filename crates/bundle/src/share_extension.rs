//! iOS 的分享扩展（打包设置的 `share-target`）：系统的分享面板里选这个应用时运行的小程序。
//!
//! 源码是框架自带的 `ios/ShareExtension.m`，用 Xcode 的 clang 编译，放进 `<应用>.app/PlugIns/AureoleShare.appex`。
//! 它把分享的东西放进和应用共用的应用组 `group.<包标识符>`，应用回到前面时取走（`App::on_open`，来源是分享）。
//! 真机上应用和扩展各要一个开了应用组的描述文件（`--profile`、`--share-profile`）。

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::ios::IosTarget;
use crate::options::{BundleOptions, ShareKind};
use crate::plist::{Dict, Value};

/// 框架自带的扩展源码
const SOURCE: &str = include_str!("ios/ShareExtension.m");
/// 扩展的可执行文件名，也是 `.appex` 的名字
pub const EXECUTABLE: &str = "AureoleShare";

/// 应用和扩展共用的应用组
pub fn app_group(identifier: &str) -> String {
    format!("group.{identifier}")
}

/// 扩展的包标识符：应用的后面加 `.share`（扩展的必须以应用的开头）
pub fn identifier(app_identifier: &str) -> String {
    format!("{app_identifier}.share")
}

/// 分享面板什么时候列出这个应用：按声明的种类
fn activation_rule(kinds: &[ShareKind]) -> Dict {
    let mut rule = Dict::default();
    for kind in kinds {
        match kind {
            ShareKind::Text => rule.set("NSExtensionActivationSupportsText", true),
            ShareKind::Url => rule.set("NSExtensionActivationSupportsWebURLWithMaxCount", Value::Integer(1)),
            ShareKind::Image => rule.set("NSExtensionActivationSupportsImageWithMaxCount", Value::Integer(100)),
            ShareKind::File => rule.set("NSExtensionActivationSupportsFileWithMaxCount", Value::Integer(100)),
        }
    }
    rule
}

/// 扩展的 Info.plist：分享面板里显示应用的名字
pub fn info_plist(options: &BundleOptions) -> Dict {
    let mut d = Dict::default();
    d.set("CFBundleDevelopmentRegion", options.development_region.as_str());
    d.set("CFBundleDisplayName", options.name.as_str());
    d.set("CFBundleExecutable", EXECUTABLE);
    d.set("CFBundleIdentifier", identifier(&options.identifier));
    d.set("CFBundleInfoDictionaryVersion", "6.0");
    d.set("CFBundleName", EXECUTABLE);
    d.set("CFBundlePackageType", "XPC!");
    d.set("CFBundleShortVersionString", options.version.as_str());
    d.set("CFBundleVersion", options.build.as_str());
    d.set("CFBundleSupportedPlatforms", vec!["iPhoneOS".to_owned()]);
    d.set("MinimumOSVersion", options.minimum_ios_version.as_str());
    d.set("AureoleAppGroup", app_group(&options.identifier));
    let mut attributes = Dict::default();
    attributes.set("NSExtensionActivationRule", Value::Dict(activation_rule(&options.share_target)));
    let mut extension = Dict::default();
    extension.set("NSExtensionAttributes", Value::Dict(attributes));
    extension.set("NSExtensionPointIdentifier", "com.apple.share-services");
    extension.set("NSExtensionPrincipalClass", "AureoleShareViewController");
    d.set("NSExtension", Value::Dict(extension));
    d
}

/// 模拟器上扩展的权限：它自己的标识、和应用共用的应用组（链接时写进可执行文件里专门的段）
pub fn simulator_entitlements(options: &BundleOptions) -> Dict {
    let mut d = Dict::default();
    d.set("application-identifier", identifier(&options.identifier));
    d.set("com.apple.security.application-groups", vec![app_group(&options.identifier)]);
    d
}

/// 编译器的参数（纯函数，便于测试）。`rust_triple` 是应用编译的目标，扩展跟它一样的架构
pub fn compile_args(target: IosTarget, rust_triple: &str, minimum_ios: &str, source: &Path, output: &Path, entitlements: Option<&Path>, strip: bool) -> Vec<String> {
    let arch = match rust_triple.split('-').next() {
        Some("x86_64") => "x86_64",
        _ => "arm64",
    };
    let (sdk, triple) = match target {
        IosTarget::Simulator => ("iphonesimulator", format!("{arch}-apple-ios{minimum_ios}-simulator")),
        IosTarget::Device => ("iphoneos", format!("{arch}-apple-ios{minimum_ios}")),
    };
    let mut args: Vec<String> = ["--sdk", sdk, "clang", "-target", &triple, "-fobjc-arc", "-fmodules", "-fapplication-extension", "-Os", "-e", "_NSExtensionMain"]
        .iter()
        .map(|arg| arg.to_string())
        .collect();
    for framework in ["Foundation", "UIKit", "UniformTypeIdentifiers"] {
        args.extend(["-framework".into(), framework.into()]);
    }
    if let Some(entitlements) = entitlements {
        args.push(format!("-Wl,-sectcreate,__TEXT,__entitlements,{}", entitlements.display()));
    }
    if strip {
        args.push("-Wl,-S,-x".into());
    }
    args.extend([source.display().to_string(), "-o".into(), output.display().to_string()]);
    args
}

/// 编译扩展、放进应用的 `PlugIns`，返回 `.appex` 的路径。`work_dir` 放源码和权限这些中间文件
pub fn build(options: &BundleOptions, target: IosTarget, rust_triple: &str, app: &Path, work_dir: &Path, profile: Option<&Path>, strip: bool) -> Result<PathBuf, String> {
    let appex = app.join("PlugIns").join(format!("{EXECUTABLE}.appex"));
    std::fs::create_dir_all(&appex).map_err(|e| format!("创建 {} 失败：{e}", appex.display()))?;
    std::fs::create_dir_all(work_dir).map_err(|e| format!("创建 {} 失败：{e}", work_dir.display()))?;
    let source = work_dir.join("ShareExtension.m");
    crate::write(&source, SOURCE.as_bytes())?;
    let entitlements = match target {
        IosTarget::Simulator => {
            let path = work_dir.join("share-extension-entitlements.plist");
            crate::write(&path, simulator_entitlements(options).to_xml().as_bytes())?;
            Some(path)
        }
        IosTarget::Device => None,
    };
    let args = compile_args(target, rust_triple, &options.minimum_ios_version, &source, &appex.join(EXECUTABLE), entitlements.as_deref(), strip);
    crate::run_tool(Command::new("xcrun").args(&args), "编译分享扩展（要装 Xcode）")?;
    crate::write(&appex.join("Info.plist"), info_plist(options).to_xml().as_bytes())?;
    if let Some(profile) = profile {
        std::fs::copy(profile, appex.join("embedded.mobileprovision")).map_err(|e| format!("拷贝分享扩展的描述文件 {} 失败：{e}", profile.display()))?;
    }
    Ok(appex)
}
