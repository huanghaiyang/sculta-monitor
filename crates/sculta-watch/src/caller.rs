//! 调用者身份推导：根据父进程/祖父进程的命令行，给出稳定的 caller_id、可读 label 与类别。

use crate::analyze::{ext_of, file_name_of};
use crate::store::sha256_hex;

#[derive(Clone, Debug, Default)]
pub struct ProcBrief {
    pub name: String,
    pub exe: String,
    pub cmdline: Vec<String>,
}

const SCRIPT_EXTS: &[&str] = &["py", "js", "mjs", "cjs", "ts", "ps1", "rs", "bat", "cmd", "sh"];

/// 返回 (caller_id, label, kind)
/// kind: plugin | node | cli | mcp | gateway | fs | unknown
pub fn derive_caller(parent: Option<&ProcBrief>, gp: Option<&ProcBrief>, role: &str) -> (String, String, String) {
    let Some(p) = parent else {
        return if role == "mcp-server" {
            ("mcp:unknown".into(), "sculta-mcp（未知宿主）".into(), "mcp".into())
        } else {
            ("unknown".into(), "未知调用者".into(), "unknown".into())
        };
    };
    let pname = if !p.exe.is_empty() {
        file_name_of(&p.exe)
    } else if !p.name.is_empty() {
        p.name.clone()
    } else {
        "unknown".to_string()
    };
    let pname_l = pname.to_lowercase();
    let joined = p.cmdline.join(" ").to_lowercase();
    let gpname = gp
        .map(|g| {
            if !g.exe.is_empty() {
                file_name_of(&g.exe)
            } else {
                g.name.clone()
            }
        })
        .unwrap_or_default();

    let mut hint = String::new();
    if joined.contains("sculta-plugin") {
        hint = "sculta-plugin".into();
    } else if p.cmdline.len() > 1 {
        for a in p.cmdline.iter().skip(1) {
            let al = a.to_lowercase();
            if al.starts_with('-') {
                continue;
            }
            let ext = ext_of(a);
            if SCRIPT_EXTS.contains(&ext.as_str()) {
                hint = file_name_of(a);
                break;
            }
            if hint.is_empty() && !a.trim().is_empty() {
                let f = file_name_of(a);
                hint = f.chars().take(28).collect();
            }
        }
    }
    let short = &sha256_hex(joined.as_bytes())[..6];
    let id = format!("{pname_l}:{short}");
    let label = if hint == "sculta-plugin" {
        format!("sculta-plugin ({pname})")
    } else if !hint.is_empty() {
        format!("{pname} · {hint}")
    } else if !gpname.is_empty() {
        format!("{pname} ← {gpname}")
    } else {
        pname.clone()
    };
    let kind = if hint == "sculta-plugin" {
        "plugin"
    } else if pname_l.starts_with("node") {
        "node"
    } else {
        "cli"
    };
    if role == "mcp-server" {
        (
            format!("mcp:{short}"),
            format!("sculta-mcp ⇐ {label}"),
            "mcp".into(),
        )
    } else {
        (id, label, kind.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brief(exe: &str, cmd: &[&str]) -> ProcBrief {
        ProcBrief {
            name: file_name_of(exe),
            exe: exe.to_string(),
            cmdline: cmd.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn identifies_plugin_caller() {
        let p = brief(
            r"C:\Program Files\nodejs\node.exe",
            &["node", r"D:\sgames\sculta-plugin\server\server.mjs"],
        );
        let (id, label, kind) = derive_caller(Some(&p), None, "cli");
        assert!(id.starts_with("node.exe:"));
        assert_eq!(kind, "plugin");
        assert!(label.contains("sculta-plugin"));
    }

    #[test]
    fn identifies_python_script_caller() {
        let p = brief(r"C:\Python311\python.exe", &["python", "demo.py"]);
        let (_, label, kind) = derive_caller(Some(&p), None, "cli");
        assert_eq!(kind, "cli");
        assert!(label.contains("demo.py"));
    }
}