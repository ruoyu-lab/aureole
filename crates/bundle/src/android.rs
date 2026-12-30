//! Android 应用打包：`--target android` 打出能装的 `.apk`，`--run` 装进连着的设备或开着的模拟器并启动。
//!
//! 应用照常是一个可执行文件（`fn main`）。Android 只能由活动加载共享库，所以按共享库链接它（`-shared`）：
//! 应用的 `main` 和运行时里的 JNI 入口都在这个库里，框架自带的 Java 活动（`AureoleActivity.java`，编进每个包）
//! 加载它，再由运行时在自己的主线程上调 `main`。
//!
//! 要的工具都来自 Android SDK（找 `ANDROID_HOME`、`ANDROID_SDK_ROOT`，再找各系统上 Android Studio 的默认位置）：
//! NDK 的 clang 当链接器、`llvm-strip`；构建工具里的 `d8`、`aapt2`、`zipalign`、`apksigner`；平台的 `android.jar`。
//! Java 编译器和 `jar` 用 `JAVA_HOME`，没有时用 Android Studio 自带的。签名默认用调试密钥（`~/.android/debug.keystore`，
//! 没有时和 Android 的工具一样生成一个），发布用自己的密钥库（`ANDROID_KEYSTORE` 等环境变量）。

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::icon;
use crate::options::BundleOptions;

/// 现在只出 64 位 ARM（真机和 Apple 芯片上的模拟器都是）
pub const TRIPLE: &str = "aarch64-linux-android";
const ABI: &str = "arm64-v8a";
/// 最低的系统版本（Android 8.0）
pub const MIN_SDK: u32 = 26;
const ACTIVITY_SOURCE: &str = include_str!("android/AureoleActivity.java");

/// `--target` 是不是 Android：短名 `android` 或者完整的三元组
pub fn resolve(target: &str) -> Option<&'static str> {
    matches!(target, "android" | "aarch64-linux-android").then_some(TRIPLE)
}

/// 找到的 Android SDK 和工具
pub struct Sdk {
    ndk_bin: PathBuf,
    build_tools: PathBuf,
    android_jar: PathBuf,
    /// 构建工具里带的 lambda 桩：Java 的 lambda 编译时要 `LambdaMetafactory`，`android.jar` 里没有
    lambda_stubs: PathBuf,
    java_bin: PathBuf,
    platform_tools: PathBuf,
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)
}

/// 目录里按版本号排最大的子目录（`27.2.12479018`、`36.0.0`、`android-36`）
fn newest_child(dir: &Path, accept: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut children: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|p| p.is_dir() && accept(p)).collect();
    let key = |p: &PathBuf| -> Vec<u64> {
        p.file_name().and_then(|n| n.to_str()).unwrap_or_default().split(|c: char| !c.is_ascii_digit()).filter_map(|s| s.parse().ok()).collect()
    };
    children.sort_by_key(key);
    children.pop()
}

fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() }
}

/// Windows 上构建工具里的 d8、apksigner 是 `.bat`
fn script(name: &str) -> String {
    if cfg!(windows) { format!("{name}.bat") } else { name.to_owned() }
}

impl Sdk {
    pub fn find() -> Result<Self, String> {
        let sdk = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
            .iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .chain(home().into_iter().flat_map(|h| [h.join("Library/Android/sdk"), h.join("Android/Sdk"), h.join("AppData/Local/Android/Sdk")]))
            .find(|p| p.join("platforms").is_dir())
            .ok_or("找不到 Android SDK：装 Android Studio（它带 SDK），或者把 ANDROID_HOME 设成 SDK 的目录")?;
        let ndk = std::env::var_os("ANDROID_NDK_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .or_else(|| newest_child(&sdk.join("ndk"), |p| p.join("toolchains").is_dir()))
            .ok_or("找不到 Android NDK：在 Android Studio 的 SDK Manager 里装上 NDK，或者设 ANDROID_NDK_HOME")?;
        let host = if cfg!(target_os = "macos") {
            "darwin-x86_64"
        } else if cfg!(windows) {
            "windows-x86_64"
        } else {
            "linux-x86_64"
        };
        let ndk_bin = ndk.join("toolchains/llvm/prebuilt").join(host).join("bin");
        let build_tools = newest_child(&sdk.join("build-tools"), |p| p.join(exe("aapt2")).is_file())
            .ok_or("找不到 Android 构建工具（build-tools）：在 SDK Manager 里装上")?;
        let platform = newest_child(&sdk.join("platforms"), |p| p.join("android.jar").is_file()).ok_or("找不到 Android 平台（platforms/android-*）：在 SDK Manager 里装上")?;
        let java_home = std::env::var_os("JAVA_HOME").map(PathBuf::from).filter(|p| p.join("bin").join(exe("javac")).is_file()).or_else(|| {
            [
                PathBuf::from("/Applications/Android Studio.app/Contents/jbr/Contents/Home"),
                PathBuf::from(r"C:\Program Files\Android\Android Studio\jbr"),
                PathBuf::from("/opt/android-studio/jbr"),
            ]
            .into_iter()
            .chain(home().map(|h| h.join("android-studio/jbr")))
            .find(|p| p.join("bin").join(exe("javac")).is_file())
        });
        let java_bin = java_home.map(|h| h.join("bin")).ok_or("找不到 Java 编译器：设 JAVA_HOME，或者装 Android Studio（它带一份）")?;
        Ok(Self {
            ndk_bin,
            lambda_stubs: build_tools.join("core-lambda-stubs.jar"),
            build_tools,
            android_jar: platform.join("android.jar"),
            java_bin,
            platform_tools: sdk.join("platform-tools"),
        })
    }

    /// NDK 里给这个最低系统版本的 clang（Windows 上是 `.cmd`）
    fn clang(&self, cxx: bool) -> PathBuf {
        let suffix = if cxx { "clang++" } else { "clang" };
        let name = format!("{TRIPLE}{MIN_SDK}-{suffix}");
        self.ndk_bin.join(if cfg!(windows) { format!("{name}.cmd") } else { name })
    }

    /// 编译用的环境：NDK 的 clang 当链接器和 C 编译器（依赖里有 C 代码时用）。应用自己设了的不动
    pub fn configure_build(&self, command: &mut Command) {
        let env = [
            ("CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER", self.clang(false)),
            ("CC_aarch64_linux_android", self.clang(false)),
            ("CXX_aarch64_linux_android", self.clang(true)),
            ("AR_aarch64_linux_android", self.ndk_bin.join(exe("llvm-ar"))),
        ];
        for (key, value) in env {
            if std::env::var_os(key).is_none() {
                command.env(key, value);
            }
        }
    }

    fn tool(&self, name: &str) -> PathBuf {
        self.build_tools.join(name)
    }

    fn adb(&self) -> PathBuf {
        self.platform_tools.join(exe("adb"))
    }
}

/// 按共享库链接的参数：`soname` 是 Java 那边 `System.loadLibrary` 要的名字。
/// 编译器还会给可执行文件带上 `-pie`，按共享库链接时用不上，不让 clang 为它报警告
pub fn link_args(lib: &str) -> Vec<String> {
    vec!["-shared".into(), format!("-Wl,-soname,lib{lib}.so"), "-Wno-unused-command-line-argument".into()]
}

/// 库名：可执行文件名里的 `-` 换成 `_`（`System.loadLibrary` 的名字）
pub fn library_name(bin: &str) -> String {
    bin.replace('-', "_")
}

/// 构建时绑定动态库，冷启动无需向系统查询清单。
fn activity_source(lib: &str) -> Result<String, String> {
    if lib.is_empty() || !lib.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return Err(format!("无效的 Android 动态库名 {lib:?}"));
    }
    Ok(ACTIVITY_SOURCE.replace("__AUREOLE_LIBRARY__", lib))
}

/// 版本号换成 `versionCode`（每次发布要变大）：`主*1000000 + 次*1000 + 补丁`，至少 1
pub fn version_code(version: &str) -> u32 {
    let mut parts = version.split(['.', '-', '+']).map(|p| p.parse::<u32>().unwrap_or(0));
    let (major, minor, patch) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    (major.saturating_mul(1_000_000)).saturating_add(minor.min(999) * 1000).saturating_add(patch.min(999)).max(1)
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// 清单：包名是包标识符，活动是框架的 `AureoleActivity`，库名写在元数据里
pub fn manifest(options: &BundleOptions, with_icon: bool) -> String {
    let icon = if with_icon { "\n        android:icon=\"@mipmap/ic_launcher\"" } else { "" };
    let url_schemes: String = options
        .url_schemes
        .iter()
        .map(|scheme| {
            format!(
                "\n            <intent-filter>\n                <action android:name=\"android.intent.action.VIEW\"/>\n                <category android:name=\"android.intent.category.DEFAULT\"/>\n                <category android:name=\"android.intent.category.BROWSABLE\"/>\n                <data android:scheme=\"{}\"/>\n            </intent-filter>",
                xml_escape(scheme)
            )
        })
        .collect();
    // 框架自己要的；应用另外要的（定位、相机……）按打包设置加上，重复的不再写
    let builtin = ["android.permission.INTERNET", "android.permission.POST_NOTIFICATIONS", "android.permission.USE_BIOMETRIC"];
    let permissions: String = builtin
        .iter()
        .map(|name| name.to_string())
        .chain(options.android_permissions.iter().filter(|name| !builtin.contains(&name.as_str())).cloned())
        .map(|name| format!("\n    <uses-permission android:name=\"{}\"/>", xml_escape(&name)))
        .collect();
    // 别的应用分享过来的：一样的类型只写一次；多个文件（SEND_MULTIPLE）只给图片、文件
    let mut mimes: Vec<&str> = Vec::new();
    for kind in &options.share_target {
        if !mimes.contains(&kind.mime()) {
            mimes.push(kind.mime());
        }
    }
    let data = |list: &[&str]| -> String { list.iter().map(|mime| format!("\n                <data android:mimeType=\"{mime}\"/>")).collect() };
    let mut share = String::new();
    if !mimes.is_empty() {
        share.push_str(&format!(
            "\n            <intent-filter>\n                <action android:name=\"android.intent.action.SEND\"/>\n                <category android:name=\"android.intent.category.DEFAULT\"/>{}\n            </intent-filter>",
            data(&mimes)
        ));
        let multiple: Vec<&str> = mimes.iter().copied().filter(|mime| *mime != "text/plain").collect();
        if !multiple.is_empty() {
            share.push_str(&format!(
                "\n            <intent-filter>\n                <action android:name=\"android.intent.action.SEND_MULTIPLE\"/>\n                <category android:name=\"android.intent.category.DEFAULT\"/>{}\n            </intent-filter>",
                data(&multiple)
            ));
        }
    }
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="{package}"
    android:versionCode="{code}"
    android:versionName="{version}">
    <uses-feature android:name="android.hardware.vulkan.version" android:required="false"/>{permissions}
    <application
        android:label="{label}"{icon}
        android:hasCode="true"
        android:theme="@android:style/Theme.DeviceDefault.NoActionBar">
        <activity
            android:name="org.aureole.AureoleActivity"
            android:exported="true"
            android:launchMode="singleTask"
            android:configChanges="orientation|screenSize|screenLayout|smallestScreenSize|keyboard|keyboardHidden|navigation|uiMode|density|fontScale|layoutDirection|locale"
            android:windowSoftInputMode="adjustNothing">
            <intent-filter>
                <action android:name="android.intent.action.MAIN"/>
                <category android:name="android.intent.category.LAUNCHER"/>
            </intent-filter>{url_schemes}{share}
        </activity>
        <provider
            android:name="org.aureole.AureoleActivity$Files"
            android:authorities="{package}.aureole.files"
            android:exported="false"
            android:grantUriPermissions="true"/>
    </application>
</manifest>
"#,
        package = xml_escape(&options.identifier),
        code = version_code(&options.version),
        version = xml_escape(&options.full_version),
        label = xml_escape(&options.name),
    )
}

/// 启动器图标的几种密度（像素）
/// `resources` 在 APK 里的位置（`assets/` 下面）。活动第一次启动、每次更新以后把它解压到应用的私有目录，
/// 应用用 `aureole::resource_dir()` 找到那里，和别的平台一样按普通文件读
pub const RESOURCE_ASSETS: &str = "aureole-resources";

/// 把 `resources` 拷进 `assets/aureole-resources/<名字>`（先清空 `assets`）。没有资源时返回 `false`，不用交给 aapt2
fn stage_assets(resources: &[PathBuf], assets: &Path) -> Result<bool, String> {
    if assets.exists() {
        std::fs::remove_dir_all(assets).map_err(|e| format!("清掉 {} 失败：{e}", assets.display()))?;
    }
    for resource in resources {
        let name = resource.file_name().ok_or_else(|| format!("资源路径 {} 没有文件名", resource.display()))?;
        crate::copy_recursive(resource, &assets.join(RESOURCE_ASSETS).join(name))?;
    }
    Ok(!resources.is_empty())
}

const ICON_DENSITIES: [(&str, u32); 5] = [("mdpi", 48), ("hdpi", 72), ("xhdpi", 96), ("xxhdpi", 144), ("xxxhdpi", 192)];

fn run(command: &mut Command, what: &str) -> Result<(), String> {
    let output = command.output().map_err(|e| format!("{what}：启动失败：{e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        Err(format!("{what}失败：{}", if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() }))
    }
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建 {} 失败：{e}", parent.display()))?;
    }
    std::fs::write(path, bytes).map_err(|e| format!("写入 {} 失败：{e}", path.display()))
}

/// 签名用的密钥库：环境变量 `ANDROID_KEYSTORE`（加 `ANDROID_KEYSTORE_PASSWORD`、`ANDROID_KEY_ALIAS`、`ANDROID_KEY_PASSWORD`）；
/// 没设时用调试密钥，没有时生成一个（和 Android 的工具一样：口令 `android`、别名 `androiddebugkey`）
fn keystore(sdk: &Sdk) -> Result<(PathBuf, String, String, String, bool), String> {
    if let Some(path) = std::env::var_os("ANDROID_KEYSTORE") {
        let password = std::env::var("ANDROID_KEYSTORE_PASSWORD").map_err(|_| "设了 ANDROID_KEYSTORE，还要设 ANDROID_KEYSTORE_PASSWORD")?;
        let alias = std::env::var("ANDROID_KEY_ALIAS").map_err(|_| "设了 ANDROID_KEYSTORE，还要设 ANDROID_KEY_ALIAS")?;
        let key_password = std::env::var("ANDROID_KEY_PASSWORD").unwrap_or_else(|_| password.clone());
        return Ok((PathBuf::from(path), password, alias, key_password, false));
    }
    let path = home().ok_or("找不到主目录，放不了调试密钥")?.join(".android/debug.keystore");
    if !path.is_file() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建 {} 失败：{e}", parent.display()))?;
        }
        run(
            Command::new(sdk.java_bin.join(exe("keytool"))).args(["-genkeypair", "-keystore"]).arg(&path).args([
                "-storepass",
                "android",
                "-alias",
                "androiddebugkey",
                "-keypass",
                "android",
                "-keyalg",
                "RSA",
                "-keysize",
                "2048",
                "-validity",
                "10000",
                "-dname",
                "CN=Android Debug,O=Android,C=US",
            ]),
            "生成调试密钥",
        )?;
    }
    Ok((path, "android".into(), "androiddebugkey".into(), "android".into(), true))
}

/// 打包：编 Java 活动、转成 dex，生成清单和图标，aapt2 链接，加上 dex 和库，对齐、签名。返回 `.apk` 的路径
pub fn assemble(options: &BundleOptions, library: &Path, lib: &str, out_dir: &Path, strip: bool, sdk: &Sdk) -> Result<PathBuf, String> {
    let work = out_dir.join("android");
    let _ = std::fs::remove_dir_all(&work);
    let java = work.join("src/org/aureole/AureoleActivity.java");
    write(&java, activity_source(lib)?)?;

    // Java 活动编成 class，再转成 dex
    let classes = work.join("classes");
    std::fs::create_dir_all(&classes).map_err(|e| format!("创建 {} 失败：{e}", classes.display()))?;
    let separator = if cfg!(windows) { ";" } else { ":" };
    let boot = format!("{}{separator}{}", sdk.android_jar.display(), sdk.lambda_stubs.display());
    run(
        Command::new(sdk.java_bin.join(exe("javac")))
            .args(["-source", "8", "-target", "8", "-nowarn", "-Xlint:-options", "-encoding", "UTF-8", "-bootclasspath", &boot, "-classpath"])
            .arg(&sdk.android_jar)
            .arg("-d")
            .arg(&classes)
            .arg(&java),
        "编译 Java 活动",
    )?;
    let class_files: Vec<PathBuf> = std::fs::read_dir(classes.join("org/aureole")).map_err(|e| format!("读 class 目录失败：{e}"))?.flatten().map(|e| e.path()).collect();
    let dex_dir = work.join("dex");
    std::fs::create_dir_all(&dex_dir).map_err(|e| format!("创建 {} 失败：{e}", dex_dir.display()))?;
    run(
        Command::new(sdk.tool(&script("d8")))
            .args(["--release", "--min-api", &MIN_SDK.to_string(), "--lib"])
            .arg(&sdk.android_jar)
            .arg("--output")
            .arg(&dex_dir)
            .args(&class_files),
        "转成 dex",
    )?;

    // 图标：各密度一张，aapt2 先编成中间文件
    let res = work.join("res");
    if res.exists() {
        std::fs::remove_dir_all(&res).map_err(|e| format!("清掉 {} 失败：{e}", res.display()))?;
    }
    let mut compiled = Vec::new();
    let with_icon = match ICON_DENSITIES.iter().try_for_each(|(density, size)| write(&res.join(format!("mipmap-{density}/ic_launcher.png")), icon::png_at(&options.icon, *size)?)) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("提示：图标没画出来（{error}），包里用系统默认的");
            false
        }
    };
    // 通知栏的小图标：透明底上的白色图形（系统只看不透明度），各密度 24dp 一张；图片做的图标画不出来，用应用的图标
    for (density, size) in ICON_DENSITIES {
        if let Some(png) = icon::glyph_png(&options.icon, size / 2) {
            write(&res.join(format!("drawable-{density}/ic_aureole_notification.png")), png?)?;
        }
    }
    if res.exists() {
        let flat = work.join("res.zip");
        run(Command::new(sdk.tool(&exe("aapt2"))).arg("compile").arg("--dir").arg(&res).arg("-o").arg(&flat), "编译资源")?;
        compiled.push(flat);
    }

    let manifest_path = work.join("AndroidManifest.xml");
    write(&manifest_path, manifest(options, with_icon))?;
    let unaligned = work.join("unaligned.apk");
    let mut link = Command::new(sdk.tool(&exe("aapt2")));
    link.arg("link")
        .arg("-o")
        .arg(&unaligned)
        .arg("--manifest")
        .arg(&manifest_path)
        .arg("-I")
        .arg(&sdk.android_jar)
        .args(["--min-sdk-version", &MIN_SDK.to_string(), "--target-sdk-version", "36"]);
    for flat in &compiled {
        link.arg(flat);
    }
    let assets = work.join("assets");
    if stage_assets(&options.resources, &assets)? {
        link.arg("-A").arg(&assets);
    }
    run(&mut link, "生成 APK")?;

    // dex 和库放进包里（JDK 的 jar 更新压缩包，不加它自己的清单）
    let staging = work.join("apk");
    write(&staging.join("classes.dex"), std::fs::read(dex_dir.join("classes.dex")).map_err(|e| format!("读 dex 失败：{e}"))?)?;
    let library_in_apk = staging.join(format!("lib/{ABI}/lib{lib}.so"));
    if let Some(parent) = library_in_apk.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建 {} 失败：{e}", parent.display()))?;
    }
    if strip {
        run(Command::new(sdk.ndk_bin.join(exe("llvm-strip"))).arg("--strip-debug").arg("-o").arg(&library_in_apk).arg(library), "去掉调试信息")?;
    } else {
        std::fs::copy(library, &library_in_apk).map_err(|e| format!("拷贝库失败：{e}"))?;
    }
    run(
        Command::new(sdk.java_bin.join(exe("jar")))
            .args(["-u", "-M", "-f"])
            .arg(&unaligned)
            .arg("-C")
            .arg(&staging)
            .arg("classes.dex")
            .arg("-C")
            .arg(&staging)
            .arg(format!("lib/{ABI}/lib{lib}.so")),
        "把 dex 和库放进 APK",
    )?;

    let aligned = work.join("aligned.apk");
    run(Command::new(sdk.tool(&exe("zipalign"))).args(["-f", "-p", "4"]).arg(&unaligned).arg(&aligned), "对齐 APK")?;
    let (store, password, alias, key_password, debug) = keystore(sdk)?;
    let apk = out_dir.join(format!("{}.apk", options.bin));
    run(
        Command::new(sdk.tool(&script("apksigner")))
            .args(["sign", "--ks"])
            .arg(&store)
            .args(["--ks-pass", &format!("pass:{password}"), "--ks-key-alias", &alias, "--key-pass", &format!("pass:{key_password}"), "--out"])
            .arg(&apk)
            .arg(&aligned),
        "签名 APK",
    )?;
    if debug {
        eprintln!("提示：用调试密钥签的名，只能自己装着试；上架要用自己的密钥库（设 ANDROID_KEYSTORE 等环境变量）");
    }
    Ok(apk)
}

/// 装进连着的设备或开着的模拟器（`adb install -r`），启动活动
pub fn install_and_run(apk: &Path, identifier: &str, sdk: &Sdk) -> Result<(), String> {
    run(Command::new(sdk.adb()).args(["install", "-r"]).arg(apk), "安装到设备（要有连着的设备或开着的模拟器）")?;
    run(Command::new(sdk.adb()).args(["shell", "am", "start", "-n", &format!("{identifier}/org.aureole.AureoleActivity")]), "启动应用")?;
    println!("已在设备上启动 {identifier}（日志：adb logcat -s aureole）");
    Ok(())
}
