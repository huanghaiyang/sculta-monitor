//! 把当前 Store 导出成 Markdown 报告（会话 / 调用 / 模型版本链）。

use crate::analyze::file_name_of;
use crate::model::*;
use crate::store::{volume_of, watertight_of, Store};
use std::fmt::Write;

fn fmt_f64_opt(v: Option<f64>, digits: usize) -> String {
    match v {
        Some(x) => format!("{:.*}", digits, x),
        None => "—".to_string(),
    }
}

fn fmt_size(sz: Option<Vec<f64>>) -> String {
    match sz {
        Some(v) if v.len() >= 3 => format!("{:.2}×{:.2}×{:.2}", v[0], v[1], v[2]),
        _ => "—".to_string(),
    }
}

fn short_cmd(cmdline: &[String]) -> String {
    let mut out = String::new();
    for (i, a) in cmdline.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if a.chars().count() > 72 {
            out.push_str(&a.chars().take(72).collect::<String>());
            out.push('…');
        } else {
            out.push_str(a);
        }
        if out.chars().count() > 220 {
            out.push('…');
            break;
        }
    }
    out
}

pub fn render_markdown(store: &Store) -> String {
    let mut s = String::new();
    let now = now_ms();
    let c = store.counters();
    let _ = writeln!(s, "# Sculta 建模监控报告");
    let _ = writeln!(s);
    let _ = writeln!(s, "- 生成时间：{}", fmt_ts(now));
    let _ = writeln!(s, "- 引擎：`{}`（目录 `{}`）", store.cfg.sculta_exe.display(), store.cfg.sculta_dir.display());
    let _ = writeln!(
        s,
        "- 事件 {} · 调用 {}（失败 {}）· 模型版本 {} · MCP 调用 {} · 脚本快照 {} · 产物 {}",
        c.events, c.calls_started, c.calls_failed, c.models, c.mcp_calls, c.scripts, c.artifacts
    );
    let _ = writeln!(s, "- 事件日志：`{}`", store.log_file_path().display());
    let _ = writeln!(s, "- 产物目录：`{}`", store.cfg.artifacts_dir().display());

    // ── 调用者 ──
    let callers = store.clone_callers();
    let _ = writeln!(s, "\n## 调用者\n");
    let _ = writeln!(s, "| 调用者 | 类别 | 调用 | 失败 | 模型版本 | 最近活动 |");
    let _ = writeln!(s, "|---|---|---:|---:|---:|---|");
    for cl in &callers {
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} | {} | {} |",
            cl.label.replace('|', "\\|"),
            cl.kind,
            cl.calls,
            cl.errors,
            cl.models,
            fmt_ts(cl.last_seen_ms)
        );
    }

    // ── 会话与建模过程 ──
    let sessions = store.clone_sessions();
    for sess in sessions.iter().rev() {
        let _ = writeln!(
            s,
            "\n## 会话 {} — {}（{} → {}）{}",
            sess.id,
            sess.caller_label.replace('|', "\\|"),
            fmt_ts(sess.started_ms),
            fmt_ts(sess.last_ms),
            if sess.active { " · 进行中" } else { "" }
        );
        if !sess.calls.is_empty() {
            let _ = writeln!(s, "\n### 调用\n");
            let _ = writeln!(s, "| 调用 | 开始 | 命令 | 耗时 | 结果 | 输出 |");
            let _ = writeln!(s, "|---|---|---|---:|---|---|");
            for cid in &sess.calls {
                let Some(call) = store.call_get(cid) else { continue };
                let cmd = call.proc.as_ref().map(|p| short_cmd(&p.cmdline)).unwrap_or_default();
                let res = match (call.status.as_str(), call.exit_code) {
                    ("running", _) => "进行中".to_string(),
                    (_, Some(code)) => format!("exit {code}"),
                    _ => call.status.clone(),
                };
                let outs: Vec<String> = call.outputs.iter().map(|o| file_name_of(o)).collect();
                let _ = writeln!(
                    s,
                    "| {} | {} | `{}` | {} | {} | {} |",
                    call.id,
                    fmt_hms(call.ts_ms),
                    cmd.replace('|', "\\|"),
                    call.duration_ms.map(|d| format!("{d}ms")).unwrap_or_default(),
                    res,
                    outs.join(", ")
                );
            }
        }
        let models: Vec<ModelVersion> = sess.models.iter().filter_map(|mid| store.model_get(mid)).collect();
        if !models.is_empty() {
            let _ = writeln!(s, "\n### 模型版本链\n");
            let _ = writeln!(s, "| 步骤 | 版本 | 时间 | 文件 | 顶点 | 三角面 | 体积 | 尺寸 | 水密 | 变化 |");
            let _ = writeln!(s, "|---:|---|---|---|---:|---:|---:|---|---|---|");
            for m in &models {
                let delta = match &m.delta {
                    Some(d) => format!(
                        "ΔV {:+} · ΔT {:+}{}",
                        d.vertices,
                        d.triangles,
                        d.volume.map(|v| format!(" · Δ体积 {:+.4}", v)).unwrap_or_default()
                    ),
                    None => "首版".to_string(),
                };
                let wt = match watertight_of(m) {
                    Some(true) => "✓",
                    Some(false) => "✗",
                    None => "—",
                };
                let _ = writeln!(
                    s,
                    "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                    m.step,
                    m.id,
                    fmt_hms(m.ts_ms),
                    file_name_of(&m.path),
                    m.stats.vertices,
                    m.stats.triangles,
                    fmt_f64_opt(volume_of(m), 4),
                    fmt_size(m.stats.size.map(|x| x.to_vec())),
                    wt,
                    delta
                );
            }
            // 最后一次脚本
            if let Some(sc) = models.iter().rev().find_map(|m| m.script.as_ref()) {
                let _ = writeln!(s, "\n#### 最近脚本（{}，{} 行）\n", sc.path.as_deref().map(file_name_of).unwrap_or_else(|| "<stdin>".into()), sc.lines);
                let _ = writeln!(s, "```\n{}\n```", sc.preview.trim_end());
            }
        }
    }
    s
}