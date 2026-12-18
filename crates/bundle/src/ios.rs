//! iOS 应用打包、签名与模拟器运行。
//!
//! - `--target ios-sim` 等价于 `aarch64-apple-ios-sim`，`--target ios` 等价于 `aarch64-apple-ios`；
//! - 生成扁平结构的 iOS `.app` 包：可执行文件、iOS 专用的 `Info.plist`、`PkgInfo`、多尺寸不透明 PNG 图标、
//!   自定义资源文件以及真机用的 `embedded.mobileprovision`；
//! - 模拟器包默认临时签名（`codesign -s -`），并可通过 `--run` 装进已启动的模拟器立即运行；
//! - 真机包要求同时提供 `--sign <证书>` 与 `--profile <描述文件>`，自动从描述文件提取 `Entitlements`
//!   权限清单交给 `codesign --entitlements` 完成签名。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::associations;
use crate::icon;
use crate::options::BundleOptions;
use crate::plist::{Dict, Value};

/// iOS 模拟器默认目标三元组
pub const SIM_TRIPLE: &str = "aarch64-apple-ios-sim";
/// iOS 真机默认目标三元组
pub const DEVICE_TRIPLE: &str = "aarch64-apple-ios";

/// iOS 打包目标类型
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IosTarget {
    /// 模拟器（`ios-sim` / `aarch64-apple-ios-sim` / `x86_64-apple-ios`）
    Simulator,
    /// 真机（`ios` / `aarch64-apple-ios`）
    Device,
}

impl IosTarget {
    /// 把 `--target` 的短名或完整三元组解析成 `(真实三元组, Some(IosTarget))`；非 iOS 目标返回 `(原样, None)`
    pub fn resolve(target: &str) -> (&str, Option<Self>) {
        match target {
            "ios-sim" => (SIM_TRIPLE, Some(Self::Simulator)),
            "ios" => (DEVICE_TRIPLE, Some(Self::Device)),
            "aarch64-apple-ios-sim" | "x86_64-apple-ios" => (target, Some(Self::Simulator)),
            "aarch64-apple-ios" => (target, Some(Self::Device)),
            other => (other, None),
        }
    }

    pub fn is_device(self) -> bool {
        self == Self::Device
    }
}

/// iOS 应用包内生成的图标文件名与像素尺寸（无透明通道 PNG）
pub const ICON_SPECS: [(&str, u32); 5] = [
    ("AppIcon60x60@2x.png", 120),
    ("AppIcon60x60@3x.png", 180),
    ("AppIcon76x76@2x.png", 152),
    ("AppIcon83.5x83.5@2x.png", 167),
    ("AppIcon1024x1024.png", 1024),
];

/// 生成 iOS `.app` 的 `Info.plist` 字典
pub fn info_plist(options: &BundleOptions) -> Dict {
    let mut d = Dict::default();
    d.set("CFBundleDevelopmentRegion", options.development_region.as_str());
    d.set("CFBundleDisplayName", options.name.as_str());
    d.set("CFBundleExecutable", options.bin.as_str());
    d.set("CFBundleIdentifier", options.identifier.as_str());
    d.set("CFBundleInfoDictionaryVersion", "6.0");
    d.set("CFBundleName", options.name.as_str());
    d.set("CFBundlePackageType", "APPL");
    d.set("CFBundleShortVersionString", options.version.as_str());
    d.set("CFBundleVersion", options.build.as_str());
    d.set("CFBundleLocalizations", options.localizations.clone());
    d.set("CFBundleAllowMixedLocalizations", true);
    d.set("LSRequiresIPhoneOS", true);
    d.set("MinimumOSVersion", options.minimum_ios_version.as_str());
    d.set("CADisableMinimumFrameDurationOnPhone", true);
    d.set("UILaunchScreen", Value::Dict(Dict::default()));
    d.set("UIRequiredDeviceCapabilities", vec!["arm64".to_owned()]);
    // 分享扩展交来的东西放在和它共用的应用组里（运行时按这个名字找）
    if !options.share_target.is_empty() {
        d.set("AureoleAppGroup", crate::share_extension::app_group(&options.identifier));
    }
    d.set(
        "UISupportedInterfaceOrientations",
        vec![
            "UIInterfaceOrientationPortrait".to_owned(),
            "UIInterfaceOrientationLandscapeLeft".to_owned(),
            "UIInterfaceOrientationLandscapeRight".to_owned(),
        ],
    );
    d.set(
        "UISupportedInterfaceOrientations~ipad",
        vec![
            "UIInterfaceOrientationPortrait".to_owned(),
            "UIInterfaceOrientationPortraitUpsideDown".to_owned(),
            "UIInterfaceOrientationLandscapeLeft".to_owned(),
            "UIInterfaceOrientationLandscapeRight".to_owned(),
        ],
    );

    // 场景清单：固定绑定 AureoleSceneDelegate，不支持多场景
    let mut scene_item = Dict::default();
    scene_item.set("UISceneConfigurationName", "Default");
    scene_item.set("UISceneDelegateClassName", "AureoleSceneDelegate");
    let mut scene_configs = Dict::default();
    scene_configs.set("UIWindowSceneSessionRoleApplication", Value::Array(vec![Value::Dict(scene_item)]));
    let mut scene_manifest = Dict::default();
    scene_manifest.set("UIApplicationSupportsMultipleScenes", false);
    scene_manifest.set("UISceneConfigurations", Value::Dict(scene_configs));
    d.set("UIApplicationSceneManifest", Value::Dict(scene_manifest));

    // iPhone 与 iPad 图标清单
    let mut primary_iphone = Dict::default();
    primary_iphone.set("CFBundleIconFiles", vec!["AppIcon60x60".to_owned()]);
    primary_iphone.set("CFBundleIconName", "AppIcon");
    let mut icons_iphone = Dict::default();
    icons_iphone.set("CFBundlePrimaryIcon", Value::Dict(primary_iphone));
    d.set("CFBundleIcons", Value::Dict(icons_iphone));

    let mut primary_ipad = Dict::default();
    primary_ipad.set("CFBundleIconFiles", vec!["AppIcon60x60".to_owned(), "AppIcon76x76".to_owned(), "AppIcon83.5x83.5".to_owned()]);
    primary_ipad.set("CFBundleIconName", "AppIcon");
    let mut icons_ipad = Dict::default();
    icons_ipad.set("CFBundlePrimaryIcon", Value::Dict(primary_ipad));
    d.set("CFBundleIcons~ipad", Value::Dict(icons_ipad));

    // 协议与文档类型（应用通过 App::on_open 接收）
    associations::add_to_info_plist(&mut d, &options.identifier, &options.url_schemes, &options.document_types);
    // Cargo.toml 里的 info-plist 额外键最后写入，可覆盖默认值
    for (key, value) in &options.extra.0 {
        d.set(key, value.clone());
    }
    d
}

/// 分享扩展的描述文件（`--share-profile`）：真机签名、声明了 `share-target` 时必须有；别的情况不该给
pub fn validate_share_profile(target: IosTarget, has_extension: bool, signing: bool, profile: Option<&Path>) -> Result<Option<&Path>, String> {
    match (target, has_extension, profile) {
        (IosTarget::Device, true, Some(profile)) if profile.is_file() => Ok(Some(profile)),
        (IosTarget::Device, true, Some(profile)) => Err(format!("找不到分享扩展的描述文件：{}", profile.display())),
        (IosTarget::Device, true, None) if signing => Err(
            "声明了 share-target，真机包还要分享扩展（<包标识符>.share）的描述文件：--share-profile <文件>；它和应用的描述文件都要开应用组 group.<包标识符>".into(),
        ),
        (_, _, None) => Ok(None),
        (_, _, Some(_)) => Err("--share-profile 只用于声明了 share-target 的 iOS 真机打包".into()),
    }
}

/// 模拟器包的权限：应用自己给了权限文件（`entitlements`）时用它，不然是 [`simulator_entitlements_plist`]。
/// 写到 `out_dir` 里，返回路径
pub fn simulator_entitlements(options: &BundleOptions, out_dir: &Path) -> Result<PathBuf, String> {
    if let Some(path) = &options.entitlements {
        return Ok(path.clone());
    }
    let group = (!options.share_target.is_empty()).then(|| crate::share_extension::app_group(&options.identifier));
    let path = out_dir.join("simulator-entitlements.plist");
    std::fs::create_dir_all(out_dir).map_err(|e| format!("创建 {} 失败：{e}", out_dir.display()))?;
    std::fs::write(&path, simulator_entitlements_plist(&options.identifier, group.as_deref()).to_xml()).map_err(|e| format!("写 {} 失败：{e}", path.display()))?;
    Ok(path)
}

/// 模拟器包默认的权限：应用标识和同名的钥匙串分组（钥匙串要它们，不然读写都是"缺少权限"），
/// 有分享扩展时加上和它共用的应用组
pub fn simulator_entitlements_plist(identifier: &str, app_group: Option<&str>) -> Dict {
    let mut d = Dict::default();
    d.set("application-identifier", identifier);
    d.set("keychain-access-groups", vec![identifier.to_owned()]);
    if let Some(group) = app_group {
        d.set("com.apple.security.application-groups", vec![group.to_owned()]);
    }
    d
}

/// 组装 iOS 扁平结构的 `.app` 包
pub fn assemble(options: &BundleOptions, exe: &Path, out_dir: &Path, profile: Option<&Path>) -> Result<PathBuf, String> {
    let app = out_dir.join(format!("{}.app", options.name));
    if app.exists() {
        if !app.join("Info.plist").is_file() {
            return Err(format!("{} 已经存在，而且不像是 iOS 打包生成的，不覆盖", app.display()));
        }
        std::fs::remove_dir_all(&app).map_err(|e| format!("删除旧的 {} 失败：{e}", app.display()))?;
    }
    std::fs::create_dir_all(&app).map_err(|e| format!("创建 {} 失败：{e}", app.display()))?;

    let dst_exe = app.join(&options.bin);
    std::fs::copy(exe, &dst_exe).map_err(|e| format!("拷贝可执行文件 {} 失败：{e}", exe.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dst_exe, std::fs::Permissions::from_mode(0o755));
    }

    for (file, size) in ICON_SPECS {
        let png = icon::png_at_opaque(&options.icon, size)?;
        crate::write(&app.join(file), &png)?;
    }
    for resource in &options.resources {
        let name = resource.file_name().ok_or_else(|| format!("资源路径 {} 没有文件名", resource.display()))?;
        crate::copy_recursive(resource, &app.join(name))?;
    }
    if let Some(profile) = profile {
        if !profile.is_file() {
            return Err(format!("描述文件不存在：{}", profile.display()));
        }
        std::fs::copy(profile, app.join("embedded.mobileprovision"))
            .map_err(|e| format!("拷贝描述文件 {} 失败：{e}", profile.display()))?;
    }

    crate::write(&app.join("Info.plist"), info_plist(options).to_xml().as_bytes())?;
    crate::write(&app.join("PkgInfo"), b"APPL????")?;
    Ok(app)
}

/// 校验真机签名参数：返回需要用于 `codesign` 的 `(签名身份, 描述文件)`
pub fn validate_signing<'a>(
    target: IosTarget,
    sign: Option<&'a str>,
    explicit_sign: bool,
    profile: Option<&'a Path>,
) -> Result<Option<(&'a str, Option<&'a Path>)>, String> {
    let Some(identity) = sign else {
        return Ok(None);
    };
    match target {
        IosTarget::Simulator => Ok(Some((identity, None))),
        IosTarget::Device => {
            if !explicit_sign || identity == "-" || identity.trim().is_empty() {
                return Err(
                    "真机打包（--target ios）必须通过 --sign <证书名> 指定有效的苹果开发者证书（不能用临时签名 \"-\"）；如只需验证包结构可加 --no-sign"
                        .into(),
                );
            }
            let Some(profile) = profile else {
                return Err(
                    "真机打包（--target ios）必须通过 --profile <描述文件路径> 提供 .mobileprovision 描述文件；如只需验证包结构可加 --no-sign"
                        .into(),
                );
            };
            if !profile.is_file() {
                return Err(format!("找不到描述文件：{}", profile.display()));
            }
            Ok(Some((identity, Some(profile))))
        }
    }
}

/// 从 `.mobileprovision`（CMS 签名容器）字节中提取 `Entitlements` 字典并包装为独立 XML plist
pub fn extract_entitlements_from_profile(bytes: &[u8]) -> Result<String, String> {
    // 描述文件为 DER CMS 容器，内嵌完整的明文 UTF-8 XML `<plist ...>...</plist>`
    let start = bytes
        .windows(6)
        .position(|w| w == b"<plist")
        .ok_or_else(|| "描述文件里找不到 <plist> 内容，请确认传入的是有效的 .mobileprovision 文件".to_owned())?;
    let tail = &bytes[start..];
    let end = tail
        .windows(8)
        .position(|w| w == b"</plist>")
        .map(|i| i + 8)
        .ok_or_else(|| "描述文件里的 <plist> 缺少结束标签 </plist>".to_owned())?;
    let plist_xml = std::str::from_utf8(&tail[..end]).map_err(|_| "描述文件里的 plist 不是有效的 UTF-8 文本".to_owned())?;

    let key_marker = "<key>Entitlements</key>";
    let key_pos = plist_xml
        .find(key_marker)
        .ok_or_else(|| "描述文件里缺少 <key>Entitlements</key> 权限声明".to_owned())?;
    let after_key = &plist_xml[key_pos + key_marker.len()..];
    let dict_start_rel = after_key
        .find("<dict")
        .ok_or_else(|| "描述文件的 Entitlements 后面缺少 <dict>".to_owned())?;
    let dict_slice = &after_key[dict_start_rel..];
    let dict_xml = slice_balanced_dict(dict_slice).ok_or_else(|| "描述文件的 Entitlements <dict> 标签不配对".to_owned())?;

    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         {dict_xml}\n\
         </plist>\n"
    ))
}

/// 从 `<dict` 开头切片出与其完整配对的 `<dict>...</dict>`（或自闭合 `<dict/>`）
fn slice_balanced_dict(input: &str) -> Option<&str> {
    if input.starts_with("<dict/>") {
        return Some("<dict/>");
    }
    let mut depth = 0usize;
    let mut idx = 0usize;
    let bytes = input.as_bytes();
    while idx < bytes.len() {
        let rest = &input[idx..];
        if rest.starts_with("<dict/>") {
            if depth == 0 {
                return Some(&input[..idx + 7]);
            }
            idx += 7;
        } else if rest.starts_with("<dict>") || rest.starts_with("<dict ") {
            depth += 1;
            idx += 5;
        } else if rest.starts_with("</dict>") {
            if depth == 0 {
                return None;
            }
            depth -= 1;
            let end = idx + 7;
            if depth == 0 {
                return Some(&input[..end]);
            }
            idx = end;
        } else {
            idx += 1;
        }
    }
    None
}

/// 构造 `codesign` 签名命令参数（纯函数，便于测试覆盖模拟器与真机两种参数形式）
pub fn codesign_args(app: &Path, identity: &str, entitlements: Option<&Path>) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["--force".into(), "--sign".into(), identity.into()];
    if let Some(entitlements) = entitlements {
        args.push("--entitlements".into());
        args.push(entitlements.as_os_str().to_owned());
    }
    args.push(app.as_os_str().to_owned());
    args
}

/// 对 iOS `.app` 执行签名（模拟器 ad-hoc；真机自动从描述文件提取 entitlements 或使用显式配置）。
/// 有分享扩展时先签它（里面的先签），真机上它的权限从它自己的描述文件里取
pub fn sign(
    app: &Path,
    identity: &str,
    profile: Option<&Path>,
    explicit_entitlements: Option<&Path>,
    extension: Option<(&Path, Option<&Path>)>,
    out_dir: &Path,
) -> Result<(), String> {
    if let Some((appex, extension_profile)) = extension {
        let entitlements = extension_profile.map(|profile| profile_entitlements(profile, &out_dir.join("share-extension-entitlements.plist"))).transpose()?;
        let args = codesign_args(appex, identity, entitlements.as_deref());
        crate::run_tool(Command::new("codesign").args(&args), "codesign 签名分享扩展")?;
    }
    let extracted = match (explicit_entitlements, profile) {
        (Some(path), _) => Some(path.to_path_buf()),
        (None, Some(profile)) => Some(profile_entitlements(profile, &out_dir.join("entitlements.plist"))?),
        (None, None) => None,
    };
    let args = codesign_args(app, identity, extracted.as_deref());
    crate::run_tool(Command::new("codesign").args(&args), "codesign 签名")?;
    crate::run_tool(Command::new("codesign").args(["--verify", "--strict", "--deep"]).arg(app), "codesign 检查签名")?;
    println!("已签名（{}），codesign --verify 通过", if identity == "-" { "临时签名" } else { identity });
    Ok(())
}

/// 描述文件里的权限写到 `path`，返回它
fn profile_entitlements(profile: &Path, path: &Path) -> Result<PathBuf, String> {
    let bytes = std::fs::read(profile).map_err(|e| format!("读取描述文件 {} 失败：{e}", profile.display()))?;
    let xml = extract_entitlements_from_profile(&bytes)?;
    crate::write(path, xml.as_bytes())?;
    Ok(path.to_path_buf())
}

/// 把 `.app` 安装到已启动的 iOS 模拟器并启动运行
pub fn run_in_simulator(app: &Path, identifier: &str) -> Result<(), String> {
    let booted = Command::new("xcrun")
        .args(["simctl", "list", "devices", "booted"])
        .output()
        .map_err(|e| format!("调用 xcrun simctl 失败：{e}（需要安装 Xcode 命令行工具）"))?;
    if !booted.status.success() {
        return Err(format!("检查模拟器状态失败：{}", String::from_utf8_lossy(&booted.stderr).trim()));
    }
    let listing = String::from_utf8_lossy(&booted.stdout);
    if !listing.contains("(Booted)") {
        return Err(
            "没有正在运行的 iOS 模拟器。请先打开 Simulator.app，或执行 `xcrun simctl boot <设备名>` 启动一台模拟器后再重试 --run".into(),
        );
    }

    println!("正在安装到模拟器：{}", app.display());
    crate::run_tool(Command::new("xcrun").args(["simctl", "install", "booted"]).arg(app), "simctl 安装应用")?;

    println!("正在启动：{identifier}");
    let status = Command::new("xcrun")
        .args(["simctl", "launch", "booted", identifier])
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("运行 xcrun simctl launch 失败：{e}"))?;
    if !status.success() {
        return Err(format!("模拟器启动 {identifier} 失败"));
    }
    Ok(())
}
