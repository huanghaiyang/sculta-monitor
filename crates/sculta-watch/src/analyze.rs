//! 命令行解析与 `sculta --json` 输出解析。

use crate::model::{EvalMetrics, PartStat};
use serde_json::Value;
use std::collections::BTreeMap;

const SUBCOMMANDS: &[&str] = &[
    "eval", "lint", "render", "draw", "inspect", "spec", "version", "help", "export",
];

/// 取值型 flag（下一个参数是它的值，不当作位置参数）
const VALUE_FLAGS: &[&str] = &[
    "--dialect", "-d", "--unit", "-u", "--fs-root", "--allow-import-dir", "--profile",
    "--contact-tolerance", "--smooth", "--out", "-o", "--render", "--draw", "--size", "--view",
    "--camera", "--pivot", "--topic", "-t",
];

#[allow(dead_code)]
const MODEL_EXTS: &[&str] = &[
    "glb", "gltf", "stl", "obj", "3mf", "ply", "off", "usda", "usdz", "dae", "amf", "x3d", "wrl",
    "vox", "step", "stp", "blend",
];

#[derive(Clone, Debug, Default)]
pub struct OutSpec {
    pub path: String,
    /// model | preview | blueprint | other
    pub kind: String,
}

#[derive(Clone, Debug, Default)]
pub struct CmdInfo {
    /// cli | mcp-server
    pub role: String,
    pub subcommand: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<OutSpec>,
    /// 脚本从 stdin 传入（无位置参数，或位置参数是 `-`）
    pub stdin_script: bool,
    pub json_flag: bool,
}

pub fn ext_of(p: &str) -> String {
    std::path::Path::new(p)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

pub fn classify_ext(ext: &str) -> &'static str {
    match ext {
        "glb" | "gltf" | "stl" | "obj" | "3mf" | "ply" | "off" | "usda" | "usdz" | "dae" | "amf"
        | "x3d" | "wrl" | "vox" | "step" | "stp" | "blend" => "model",
        "png" | "jpg" | "jpeg" | "webp" | "bmp" => "preview",
        "svg" => "blueprint",
        _ => "other",
    }
}

pub fn is_script_ext(ext: &str) -> bool {
    matches!(ext, "sculta" | "pipe" | "scultapipe" | "txt")
}

/// 相对路径按 cwd 解析为绝对路径（纯字符串处理，不要求文件存在）
pub fn resolve_path(p: &str, cwd: Option<&str>) -> String {
    let p = p.trim();
    if p.is_empty() {
        return String::new();
    }
    let bytes = p.as_bytes();
    let abs = p.starts_with('/')
        || p.starts_with("\\\\")
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':');
    if abs {
        return p.replace('/', "\\");
    }
    match cwd {
        Some(c) if !c.is_empty() => {
            let mut base = c.replace('/', "\\");
            while base.ends_with('\\') {
                base.pop();
            }
            format!("{}\\{}", base, p.replace('/', "\\"))
        }
        _ => p.to_string(),
    }
}

pub fn path_key(p: &str) -> String {
    p.replace('/', "\\").to_lowercase()
}

pub fn file_name_of(p: &str) -> String {
    let q = p.replace('/', "\\");
    q.rsplit('\\').next().unwrap_or(q.as_str()).to_string()
}

/// 解析 sculta.exe / sculta-mcp.exe 的完整命令行
pub fn parse_cmdline(cmdline: &[String], cwd: Option<&str>) -> CmdInfo {
    let mut info = CmdInfo::default();
    if cmdline.is_empty() {
        info.role = "cli".into();
        return info;
    }
    let exe_name = file_name_of(&cmdline[0]).to_lowercase();
    info.role = if exe_name.contains("sculta-mcp") {
        "mcp-server".into()
    } else {
        "cli".into()
    };
    let args = &cmdline[1..];
    let mut positional: Vec<String> = Vec::new();
    let mut out_raw: Vec<(String, String)> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if a == "-" {
            positional.push("-".into());
            i += 1;
            continue;
        }
        if a.starts_with('-') && a.len() > 1 {
            let (flag, inline) = match a.split_once('=') {
                Some((f, v)) => (f.to_string(), Some(v.to_string())),
                None => (a.clone(), None),
            };
            if flag == "--json" {
                info.json_flag = true;
                i += 1;
                continue;
            }
            if VALUE_FLAGS.iter().any(|f| *f == flag) {
                let val = if let Some(v) = inline {
                    i += 1;
                    v
                } else if i + 1 < args.len() {
                    let v = args[i + 1].clone();
                    i += 2;
                    v
                } else {
                    i += 1;
                    String::new()
                };
                if matches!(flag.as_str(), "--out" | "-o" | "--render" | "--draw") {
                    out_raw.push((flag, val));
                }
                continue;
            }
            i += 1;
            continue;
        }
        if info.subcommand.is_empty() && SUBCOMMANDS.contains(&a.to_lowercase().as_str()) {
            info.subcommand = a.to_lowercase();
            i += 1;
            continue;
        }
        positional.push(a.clone());
        i += 1;
    }

    if info.subcommand.is_empty() {
        if args.iter().any(|a| a == "--version" || a == "-V" || a == "-v") {
            info.subcommand = "version".into();
        } else if args.iter().any(|a| a == "--help" || a == "-h") {
            info.subcommand = "help".into();
        }
    }

    let mut stdin_marker = false;
    for p in &positional {
        if p == "-" {
            stdin_marker = true;
            continue;
        }
        info.inputs.push(resolve_path(p, cwd));
    }
    info.stdin_script = stdin_marker
        || (info.inputs.is_empty()
            && matches!(info.subcommand.as_str(), "eval" | "lint" | "render" | "draw"));

    for (flag, val) in out_raw {
        // --out 支持逗号分隔多个路径
        let parts: Vec<&str> = if matches!(flag.as_str(), "--out" | "-o") {
            val.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect()
        } else {
            vec![val.trim()]
        };
        for p in parts {
            if p.is_empty() {
                continue;
            }
            let resolved = resolve_path(p, cwd);
            let ext = ext_of(&resolved);
            let mut kind = classify_ext(&ext).to_string();
            // draw 的 --out 是 SVG 蓝图；render 的输出是预览图
            if info.subcommand == "draw" && flag != "--render" {
                kind = "blueprint".into();
            } else if info.subcommand == "render" && flag != "--draw" {
                kind = "preview".into();
            }
            info.outputs.push(OutSpec { path: resolved, kind });
        }
    }
    info
}

/// 解析 `sculta eval --json` / `sculta inspect --json` 的 stdout
pub fn parse_eval_json(text: &str) -> Option<EvalMetrics> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let v: Value = match serde_json::from_str(t) {
        Ok(v) => v,
        Err(_) => {
            let line = t.lines().find(|l| l.trim_start().starts_with('{'))?;
            serde_json::from_str(line).ok()?
        }
    };
    if !v.is_object() {
        return None;
    }
    if v.get("ok").and_then(|x| x.as_bool()) == Some(false) {
        return Some(EvalMetrics {
            ok: Some(false),
            error: v
                .get("error")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string()),
            text: v
                .get("text")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string()),
            ..Default::default()
        });
    }
    let mut parts = BTreeMap::new();
    if let Some(obj) = v.get("parts").and_then(|p| p.as_object()) {
        for (k, pv) in obj {
            if let Ok(ps) = serde_json::from_value::<PartStat>(pv.clone()) {
                parts.insert(k.clone(), ps);
            }
        }
    }
    let mut m = EvalMetrics {
        ok: v.get("ok").and_then(|x| x.as_bool()).or(Some(true)),
        elapsed_ms: v.get("elapsed_ms").and_then(|x| x.as_f64()),
        parts,
        diff: v.get("diff").and_then(|x| x.as_str()).map(|s| s.to_string()),
        warnings: v
            .get("warnings")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default(),
        text: v.get("text").and_then(|x| x.as_str()).map(|s| s.to_string()),
        error: None,
    };
    // inspect --json：没有 parts/text，但有 features/elapsed_ms
    if m.parts.is_empty() && m.text.is_none() && v.get("features").is_some() {
        m.text = Some(format!("inspect ok ({}ms)", m.elapsed_ms.unwrap_or(0.0)));
    }
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sv(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_eval_cmdline() {
        let cmd = sv(&[
            r"D:\Sculta\sculta.exe",
            "eval",
            "--scene",
            "--out",
            r"D:\out\scene.glb",
            "--render",
            "preview.png",
            "--json",
            "model.sculta",
        ]);
        let info = parse_cmdline(&cmd, Some(r"D:\work"));
        assert_eq!(info.subcommand, "eval");
        assert_eq!(info.inputs, vec![r"D:\work\model.sculta".to_string()]);
        assert_eq!(info.outputs.len(), 2);
        assert_eq!(info.outputs[0].kind, "model");
        assert_eq!(info.outputs[1].kind, "preview");
        assert_eq!(info.outputs[1].path, r"D:\work\preview.png");
        assert!(info.json_flag);
        assert!(!info.stdin_script);
    }

    #[test]
    fn detects_stdin_script() {
        let cmd = sv(&[r"D:\Sculta\sculta.exe", "eval", "--out", "a.glb,b.stl", "-"]);
        let info = parse_cmdline(&cmd, Some(r"D:\work"));
        assert!(info.stdin_script);
        assert_eq!(info.outputs.len(), 2);
        assert_eq!(info.outputs[1].path, r"D:\work\b.stl");
    }

    #[test]
    fn parses_eval_json() {
        let j = r#"{"ok":true,"elapsed_ms":3.08,"parts":{"part":{"verts":88,"tris":176,"watertight":true,"volume":1.11,"size":[2.0,1.0,0.6]}},"diff":"+part","warnings":[],"text":"OK"}"#;
        let m = parse_eval_json(j).unwrap();
        assert_eq!(m.ok, Some(true));
        let p = m.parts.get("part").unwrap();
        assert_eq!(p.verts, Some(88));
        assert_eq!(p.watertight, Some(true));
    }
}