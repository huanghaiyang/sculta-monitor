//! sculta-mcp journal 追踪：tail `logs/mcp/*.jsonl`（代理会话）以及被动发现的 SCULTA_MCP_LOG 文件。
//! 每条 journal 行 = 一次 MCP 工具调用（eval / inspect / tx / export），实时转成 mcp_call 事件。

use crate::analyze::{self, resolve_path};
use crate::engine::{Engine, PendingOutput};
use crate::model::*;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

#[derive(Deserialize, Default)]
struct JournalLine {
    #[serde(default)]
    args: Value,
    #[serde(default)]
    ms: f64,
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    rec: String,
    #[serde(default)]
    rev: i64,
    #[serde(default)]
    stale_export: bool,
    #[serde(default)]
    stale_render: bool,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    tool: String,
}

#[derive(Deserialize, Default, Clone)]
struct JournalMeta {
    #[serde(default)]
    caller_id: String,
    #[serde(default)]
    caller_label: String,
    #[serde(default)]
    client_name: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
}

struct Tailer {
    offset: u64,
    buf: Vec<u8>,
}

pub fn spawn(engine: Arc<Engine>) {
    let _ = std::thread::Builder::new()
        .name("sculta-mcpjournal".into())
        .spawn(move || run(engine));
}

fn run(engine: Arc<Engine>) {
    let mut tailers: HashMap<PathBuf, Tailer> = HashMap::new();
    // 启动时已存在的 journal 文件从末尾开始（避免重放历史造成重复事件）
    for dir in engine.journal_dirs() {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.filter_map(|x| x.ok()) {
                let p = e.path();
                if p.extension().map(|x| x == "jsonl").unwrap_or(false) {
                    let len = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                    tailers.insert(p, Tailer { offset: len, buf: Vec::new() });
                }
            }
        }
    }
    loop {
        if engine.shutdown.load(Ordering::Relaxed) {
            break;
        }
        if !engine.is_paused() {
            for dir in engine.journal_dirs() {
                let Ok(rd) = std::fs::read_dir(&dir) else { continue };
                let mut paths: Vec<PathBuf> = rd
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().map(|x| x == "jsonl").unwrap_or(false))
                    .collect();
                paths.sort();
                for jp in paths {
                    let meta = load_meta(&jp, &engine);
                    let t = tailers.entry(jp.clone()).or_insert_with(|| Tailer { offset: 0, buf: Vec::new() });
                    poll_tailer(t, &jp, &engine, &meta);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(120));
    }
}

fn load_meta(jp: &Path, engine: &Engine) -> JournalMeta {
    let meta_path = jp.with_extension("meta.json");
    if let Ok(t) = std::fs::read_to_string(&meta_path) {
        if let Ok(m) = serde_json::from_str::<JournalMeta>(&t) {
            let mut m = m;
            if let Some(c) = m.client_name.as_deref().filter(|s| !s.trim().is_empty()) {
                m.caller_label = format!("sculta-mcp · {}", c.trim());
            }
            if !m.caller_id.is_empty() {
                return m;
            }
        }
    }
    if let Some(h) = engine.journal_hint_for(jp) {
        return JournalMeta {
            caller_id: h.caller_id,
            caller_label: h.caller_label,
            client_name: None,
            cwd: h.cwd,
        };
    }
    let stem = jp.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    JournalMeta {
        caller_id: format!("mcp:{stem}"),
        caller_label: format!("sculta-mcp · {stem}"),
        client_name: None,
        cwd: None,
    }
}

fn poll_tailer(t: &mut Tailer, jp: &Path, engine: &Engine, meta: &JournalMeta) {
    let Ok(md) = std::fs::metadata(jp) else { return };
    let len = md.len();
    if len < t.offset {
        t.offset = 0;
        t.buf.clear();
    }
    if len == t.offset {
        return;
    }
    let Ok(mut f) = std::fs::File::open(jp) else { return };
    if f.seek(SeekFrom::Start(t.offset)).is_err() {
        return;
    }
    let mut data = Vec::new();
    if f.take(len - t.offset).read_to_end(&mut data).is_err() {
        return;
    }
    t.offset += data.len() as u64;
    t.buf.extend_from_slice(&data);
    while let Some(pos) = t.buf.iter().position(|b| *b == b'\n') {
        let line: Vec<u8> = t.buf.drain(..=pos).collect();
        let s = String::from_utf8_lossy(&line).trim().to_string();
        if s.is_empty() {
            continue;
        }
        handle_line(&s, jp, engine, meta);
    }
}

fn collect_paths(v: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    match v {
        Some(Value::String(s)) => {
            for part in s.split(',') {
                let p = part.trim();
                if !p.is_empty() {
                    out.push(p.to_string());
                }
            }
        }
        Some(Value::Array(a)) => {
            for x in a {
                if let Some(s) = x.as_str() {
                    let p = s.trim();
                    if !p.is_empty() {
                        out.push(p.to_string());
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn handle_line(line: &str, jp: &Path, engine: &Engine, meta: &JournalMeta) {
    let j: JournalLine = match serde_json::from_str(line) {
        Ok(j) => j,
        Err(e) => {
            engine.log_own(&format!("journal 行解析失败 {}: {e}", jp.display()));
            return;
        }
    };
    if meta.caller_id.is_empty() {
        return;
    }
    // eval 的脚本源码：更新该调用者的"最近脚本"，供随后的模型版本挂载
    if let Some(code) = j.args.get("code").and_then(|c| c.as_str()) {
        if !code.trim().is_empty() {
            let _ = engine.journal_hint_for(jp);
            engine.store.record_script(&meta.caller_id, None, None, code);
        }
    }
    let rec = McpCallRecord {
        instance: jp
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
        caller_id: meta.caller_id.clone(),
        caller_label: meta.caller_label.clone(),
        tool: j.tool.clone(),
        ok: j.ok,
        ms: j.ms,
        rec: j.rec,
        rev: j.rev,
        args: j.args.clone(),
        summary: j.summary.clone(),
        text_tail: crate::engine::tail_chars(&j.text, 2400),
        stale_export: j.stale_export,
        stale_render: j.stale_render,
    };
    let tool = j.tool.clone();
    let ok = j.ok;
    engine.store.record_mcp_call(rec);

    if !ok {
        return;
    }
    // 登记的产出路径 → 文件落盘时归因到这个 MCP 调用者
    let mut outs: Vec<String> = Vec::new();
    match tool.as_str() {
        "eval" => outs.extend(collect_paths(j.args.get("out"))),
        "export" => {
            outs.extend(collect_paths(j.args.get("path")));
            outs.extend(collect_paths(j.args.get("paths")));
        }
        _ => {}
    }
    for o in outs {
        let resolved = resolve_path(&o, meta.cwd.as_deref());
        let ext = analyze::ext_of(&resolved);
        let kind = analyze::classify_ext(&ext);
        if kind == "other" {
            continue;
        }
        engine.expect_output(
            &resolved,
            PendingOutput {
                call_id: None,
                caller_id: meta.caller_id.clone(),
                caller_label: meta.caller_label.clone(),
                tool: format!("mcp.{tool}"),
                source: "mcp".into(),
                script: None,
                metrics: None,
                expire_ms: now_ms() + 240_000,
                role_hint: kind.to_string(),
                consumed: false,
            },
        );
    }
}