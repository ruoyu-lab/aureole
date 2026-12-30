//! 一个应用只编译一次。不同外观和脚本用独立进程，避免上个场景的焦点和信号泄漏。
use super::{Result, build};
use serde_json::{Value, json};
use std::{ffi::OsString, fs, path::PathBuf, process::Command};

#[derive(Debug)]
struct Case {
    id: String,
    theme: String,
    scale: f64,
    size: Option<String>,
    actions: Value,
    tolerance: u8,
    scenario: String,
}

fn matrix(spec: &Value) -> Result<Vec<Case>> {
    let object = spec.as_object().ok_or("aureole.ui.json 需要对象")?;
    for key in object.keys() {
        if !matches!(key.as_str(), "cases" | "scales" | "themes" | "tolerance") {
            return Err(format!("未知的矩阵参数 {key}"));
        }
    }
    let tolerance = match spec.get("tolerance") {
        Some(v) => v
            .as_u64()
            .and_then(|x| u8::try_from(x).ok())
            .filter(|x| *x < 255)
            .ok_or("tolerance 应为 0 到 254")?,
        None => 0,
    };
    let mut cases = Vec::new();
    let defaults =
        json!({"cases":[{"name":"main"}],"themes":["light","dark"],"scales":[1,1.25,1.5,2]});
    let list = |k: &str| {
        spec.get(k)
            .unwrap_or(&defaults[k])
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| format!("{k} 需要非空数组"))
    };
    let mut unique = std::collections::BTreeSet::new();
    for c in list("cases")? {
        for key in c.as_object().ok_or("场景需要对象")?.keys() {
            if !matches!(key.as_str(), "name" | "size" | "actions") {
                return Err(format!("未知的场景参数 {key}"));
            }
        }
        let name = c["name"]
            .as_str()
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 80
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
            .ok_or("场景名仅允许 1 至 80 位小写字母、数字和连字符")?;
        let size = c
            .get("size")
            .map(|s| s.as_str().map(String::from).ok_or("尺寸应是字符串"))
            .transpose()?;
        let actions = c.get("actions").cloned().unwrap_or(json!([]));
        if !actions.is_array() {
            return Err("actions 应为动作数组".into());
        }
        for theme in list("themes")? {
            let theme = theme
                .as_str()
                .filter(|s| matches!(*s, "light" | "dark"))
                .ok_or("无效的主题")?;
            for scale in list("scales")? {
                let scale = scale
                    .as_f64()
                    .filter(|v| (0.1..=8.).contains(v))
                    .ok_or("无效的缩放")?;
                let id = format!("{name}-{theme}-{scale}x");
                if !unique.insert(id.clone()) {
                    return Err(format!("重复场景 {id}"));
                }
                if cases.len() >= 512 {
                    return Err("一次最多 512 张图".into());
                }
                cases.push(Case {
                    id,
                    theme: theme.to_owned(),
                    scale,
                    size: size.clone(),
                    actions: actions.clone(),
                    tolerance,
                    scenario: name.into(),
                });
            }
        }
    }
    Ok(cases)
}

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let mut dir = None;
    let mut bin = None;
    let mut flags = build::Flags::default();
    let mut update = false;
    let mut recording = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some(s) if flags.take(s) => {}
            Some("--update") if !update => update = true,
            Some("--recording") if recording.is_none() => {
                recording = Some(args.next().ok_or("缺少诊断文件")?)
            }
            Some("--bin") if bin.is_none() => {
                bin = Some(
                    args.next()
                        .ok_or("缺少二进制名称")?
                        .into_string()
                        .map_err(|_| "无效名称")?,
                )
            }
            Some(s) if !s.starts_with('-') && dir.is_none() => dir = Some(PathBuf::from(arg)),
            _ => return Err(super::HELP.into()),
        }
    }
    let root = dir
        .unwrap_or_else(|| PathBuf::from("."))
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let spec = if let Some(file) = recording {
        let record: Value = serde_json::from_slice(&fs::read(file).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        if record["format"] != "aureole-diagnostic"
            || !record["actions"].as_array().is_some_and(|a| {
                !a.is_empty()
                    && a.iter().all(|v| {
                        matches!(v["op"].as_str(), Some("click_at" | "move" | "wait" | "key"))
                    })
            })
        {
            return Err("记录无可回放操作或格式错误".into());
        }
        json!({"cases":[{"name":"recording","actions":record["actions"]}],"themes":["light"],"scales":[1]})
    } else {
        match fs::read(root.join("aureole.ui.json")) {
            Ok(data) => serde_json::from_slice(&data).map_err(|e| e.to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
            Err(e) => return Err(e.to_string()),
        }
    };
    let cases = matrix(&spec)?;
    let app = build::build(&root, bin.as_deref(), "aureole/agent", flags)?.ok_or("编译离屏应用失败")?;
    let out = root.join("target/aureole-ui");
    let base = root.join(".aureole/ui");
    fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let mut results = Vec::new();
    let mut errors = 0;
    for case in &cases {
        let id = &case.id;
        let file = format!("{id}.png");
        let current = out.join(&file);
        let mask = out.join(format!("{id}.diff.png"));
        for path in [&current, &mask] {
            if let Err(e) = fs::remove_file(path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(e.to_string());
            }
        }
        let mut cmd = Command::new(&app.binary);
        cmd.current_dir(&root)
            .env("AUREOLE_UI_CASE", &case.scenario)
            .args(["--aureole-agent", "snap"])
            .arg(&current)
            .args([
                "--cpu",
                "--theme",
                &case.theme,
                "--scale",
                &case.scale.to_string(),
            ]);
        if let Some(size) = &case.size {
            cmd.arg("--size").arg(size);
        }
        if case.actions.as_array().is_some_and(|v| !v.is_empty()) {
            let script = out.join(format!("{id}.json"));
            fs::write(&script, case.actions.to_string()).map_err(|e| e.to_string())?;
            cmd.arg("--script").arg(script);
        }
        if !update {
            cmd.arg("--baseline")
                .arg(base.join(&file))
                .arg("--diff")
                .arg(&mask)
                .arg("--tolerance")
                .arg(case.tolerance.to_string());
        }
        let output = cmd.output().map_err(|e| e.to_string())?;
        let report = String::from_utf8_lossy(&output.stdout)
            .lines()
            .last()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let success = output.status.success()
            && current.is_file()
            && report.as_ref().is_some_and(|v| {
                if update {
                    v["width"].is_number()
                } else {
                    v["passed"] == true
                }
            });
        if !success {
            errors += 1;
            eprintln!(
                "{id}  {}  {}",
                report.as_ref().unwrap_or(&Value::Null),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        results.push(json!({"case":id,"passed":success,"report":report}));
    }
    let summary = out.join("report.json");
    fs::write(
        &summary,
        json!({"update":update,"errors":errors,"cases":results}).to_string(),
    )
    .map_err(|e| e.to_string())?;
    println!(
        "{} 个场景，{} 个失败，{}",
        cases.len(),
        errors,
        summary.display()
    );
    if errors > 0 {
        return Err("请先核对基准图与差异。首次创建基准要显式传 --update".into());
    }
    if update {
        fs::create_dir_all(&base).map_err(|e| e.to_string())?;
        for case in cases {
            let file = format!("{}.png", case.id);
            fs::copy(out.join(&file), base.join(&file)).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
