//! Store：追加式 JSONL 事件日志 + 内存索引。日志即状态：启动时重放所有 events-*.jsonl 重建索引。
//! 所有状态变更都在同一把锁内完成（多调用者并发安全），再写入日志并广播给所有订阅者。

use crate::analyze::{file_name_of, path_key};
use crate::config::Config;
use crate::model::*;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::broadcast;

pub struct Store {
    pub cfg: Arc<Config>,
    inner: Mutex<Inner>,
}

pub struct Inner {
    pub events: VecDeque<Event>,
    pub next_seq: u64,
    pub callers: BTreeMap<String, CallerInfo>,
    pub calls: BTreeMap<String, CallRecord>,
    pub call_order: Vec<String>,
    pub pid_to_call: HashMap<u32, String>,
    pub models: Vec<ModelVersion>,
    pub model_index: HashMap<String, usize>,
    pub sessions: BTreeMap<String, SessionInfo>,
    pub session_order: Vec<String>,
    pub last_session: HashMap<String, String>,
    pub artifacts: BTreeMap<String, ArtifactMeta>,
    pub counters: Counters,
    pub tx: broadcast::Sender<Event>,
    log_file: File,
    log_path: PathBuf,
    next_call_no: u64,
    next_model_no: u64,
    next_session_no: u64,
    /// path_key → (sha256, ts_ms)：短时间去重，避免网关+文件监控重复记同一产物
    recent_out: HashMap<String, (String, i64)>,
    /// caller_id → 最近一次脚本快照
    latest_script: HashMap<String, ScriptRef>,
}

#[derive(Clone, Debug, Default)]
pub struct CallUpdate {
    pub exit_code: Option<i32>,
    pub ok: Option<bool>,
    pub duration_ms: Option<i64>,
    pub captured: bool,
    pub stdout_tail: Option<String>,
    pub stderr_tail: Option<String>,
    pub stdin_text: Option<String>,
    pub metrics: Option<EvalMetrics>,
    pub error: Option<String>,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let d = h.finalize();
    let mut s = String::with_capacity(64);
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn record_inner(
    inner: &mut Inner,
    max_mem: usize,
    kind: &str,
    caller_id: Option<&str>,
    call_id: Option<&str>,
    summary: String,
    data: serde_json::Value,
) -> Event {
    let ts_ms = now_ms();
    let ev = Event {
        seq: inner.next_seq,
        ts_ms,
        ts: fmt_ts(ts_ms),
        kind: kind.to_string(),
        caller_id: caller_id.map(|s| s.to_string()),
        call_id: call_id.map(|s| s.to_string()),
        summary,
        data,
    };
    inner.next_seq += 1;
    apply(inner, &ev);
    inner.counters.events += 1;
    inner.events.push_back(ev.clone());
    while inner.events.len() > max_mem {
        inner.events.pop_front();
    }
    if let Ok(line) = serde_json::to_string(&ev) {
        let _ = inner.log_file.write_all(line.as_bytes());
        let _ = inner.log_file.write_all(b"\n");
        let _ = inner.log_file.flush();
    }
    let _ = inner.tx.send(ev.clone());
    ev
}

fn session_for(inner: &mut Inner, caller_id: &str, label: &str, ts_ms: i64, gap_ms: i64) -> String {
    if let Some(sid) = inner.last_session.get(caller_id) {
        if let Some(s) = inner.sessions.get(sid) {
            if ts_ms - s.last_ms <= gap_ms {
                return sid.clone();
            }
        }
    }
    let sid = format!("s_{:04}", inner.next_session_no);
    inner.next_session_no += 1;
    inner.sessions.insert(
        sid.clone(),
        SessionInfo {
            id: sid.clone(),
            caller_id: caller_id.to_string(),
            caller_label: label.to_string(),
            started_ms: ts_ms,
            last_ms: ts_ms,
            active: true,
            ..Default::default()
        },
    );
    inner.session_order.push(sid.clone());
    inner.last_session.insert(caller_id.to_string(), sid.clone());
    sid
}

/// 把事件应用到内存索引（录制时与启动重放时共用，保证幂等）
fn apply(inner: &mut Inner, ev: &Event) {
    match ev.kind.as_str() {
        kind::CALLER_SEEN => {
            if let Ok(c) = serde_json::from_value::<CallerInfo>(ev.data.clone()) {
                if c.id.is_empty() {
                    return;
                }
                let entry = inner.callers.entry(c.id.clone()).or_insert_with(|| {
                    inner.counters.callers += 1;
                    c.clone()
                });
                entry.label = c.label;
                entry.kind = c.kind;
                entry.last_seen_ms = entry.last_seen_ms.max(c.last_seen_ms);
                entry.exe = c.exe.or(entry.exe.clone());
                entry.last_pid = c.last_pid.or(entry.last_pid);
            }
        }
        kind::CALL_STARTED => {
            if let Ok(call) = serde_json::from_value::<CallRecord>(
                ev.data.get("call").cloned().unwrap_or(serde_json::Value::Null),
            ) {
                if call.id.is_empty() || inner.calls.contains_key(&call.id) {
                    return;
                }
                inner.counters.calls_started += 1;
                inner.call_order.push(call.id.clone());
                if let Some(p) = &call.proc {
                    inner.pid_to_call.insert(p.pid, call.id.clone());
                }
                if let Some(c) = inner.callers.get_mut(&call.caller_id) {
                    c.calls += 1;
                    c.last_seen_ms = c.last_seen_ms.max(call.ts_ms);
                    if let Some(p) = &call.proc {
                        c.last_pid = Some(p.pid);
                    }
                }
                inner.calls.insert(call.id.clone(), call);
            }
        }
        kind::CALL_FINISHED => {
            if let Ok(call) = serde_json::from_value::<CallRecord>(
                ev.data.get("call").cloned().unwrap_or(serde_json::Value::Null),
            ) {
                if call.id.is_empty() {
                    return;
                }
                let prev_status = inner.calls.get(&call.id).map(|c| c.status.clone());
                if prev_status.as_deref() == Some("finished") || prev_status.as_deref() == Some("failed") {
                    return; // 已结束，重放幂等
                }
                inner.counters.calls_finished += 1;
                let failed = call.ok == Some(false) || call.status == "failed";
                if failed {
                    inner.counters.calls_failed += 1;
                    if let Some(c) = inner.callers.get_mut(&call.caller_id) {
                        c.errors += 1;
                        c.last_seen_ms = c.last_seen_ms.max(call.ts_ms);
                    }
                }
                if let Some(p) = &call.proc {
                    if inner.pid_to_call.get(&p.pid).map(|x| x == &call.id).unwrap_or(false) {
                        inner.pid_to_call.remove(&p.pid);
                    }
                }
                inner.calls.insert(call.id.clone(), call);
            }
        }
        kind::MODEL_VERSION => {
            if let Ok(mv) = serde_json::from_value::<ModelVersion>(ev.data.clone()) {
                if mv.id.is_empty() || inner.model_index.contains_key(&mv.id) {
                    return;
                }
                inner.counters.models += 1;
                inner.model_index.insert(mv.id.clone(), inner.models.len());
                if let Some(c) = inner.callers.get_mut(&mv.caller_id) {
                    c.models += 1;
                    c.last_seen_ms = c.last_seen_ms.max(mv.ts_ms);
                }
                if let Some(sid) = &mv.session_id {
                    if let Some(s) = inner.sessions.get_mut(sid) {
                        s.models.push(mv.id.clone());
                        s.last_ms = s.last_ms.max(mv.ts_ms);
                    }
                }
                if let Some(cid) = &mv.call_id {
                    if let Some(c) = inner.calls.get_mut(cid) {
                        if !c.models.contains(&mv.id) {
                            c.models.push(mv.id.clone());
                        }
                    }
                }
                inner.models.push(mv);
            }
        }
        kind::SCRIPT_SNAPSHOT => {
            inner.counters.scripts += 1;
            if let Ok(sr) = serde_json::from_value::<ScriptRef>(
                ev.data.get("script").cloned().unwrap_or(serde_json::Value::Null),
            ) {
                if let Some(cid) = &ev.caller_id {
                    inner.latest_script.insert(cid.clone(), sr);
                }
            }
        }
        kind::ARTIFACT => {
            let a = ev.data.get("artifact");
            let role = ev.data.get("role").and_then(|x| x.as_str()).unwrap_or("other");
            if let Ok(meta) = serde_json::from_value::<ArtifactMeta>(a.cloned().unwrap_or(serde_json::Value::Null)) {
                if !inner.artifacts.contains_key(&meta.id) {
                    inner.artifacts.insert(meta.id.clone(), meta.clone());
                    inner.counters.artifacts += 1;
                }
                if let Some(cid) = &ev.call_id {
                    if let Some(c) = inner.calls.get_mut(cid) {
                        if !c.artifacts.contains(&meta.id) {
                            c.artifacts.push(meta.id.clone());
                        }
                    }
                }
                if let Some(mid) = ev.data.get("attach_model").and_then(|x| x.as_str()) {
                    if let Some(&i) = inner.model_index.get(mid) {
                        match role {
                            "preview" => {
                                if inner.models[i].preview.is_none() {
                                    inner.models[i].preview = Some(meta.id.clone());
                                }
                            }
                            "blueprint" => {
                                if inner.models[i].blueprint.is_none() {
                                    inner.models[i].blueprint = Some(meta.id.clone());
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        kind::MCP_CALL => {
            if let Ok(rec) = serde_json::from_value::<McpCallRecord>(ev.data.clone()) {
                inner.counters.mcp_calls += 1;
                if let Some(c) = inner.callers.get_mut(&rec.caller_id) {
                    c.last_seen_ms = c.last_seen_ms.max(ev.ts_ms);
                    if !rec.ok {
                        c.errors += 1;
                    }
                }
                if let Some(sid) = inner.last_session.get(&rec.caller_id).cloned() {
                    if let Some(s) = inner.sessions.get_mut(&sid) {
                        s.mcp_calls += 1;
                        s.last_ms = s.last_ms.max(ev.ts_ms);
                    }
                }
            }
        }
        kind::FILE_CHANGED | kind::ENGINE_FILE => {
            inner.counters.files += 1;
        }
        _ => {}
    }
}

/// 重放日志后依据调用 / 模型 / MCP 事件重建会话分组（按调用者 + 时间间隔，与会话 id 的分配无关）
fn rebuild_sessions(inner: &mut Inner, gap_ms: i64) {
    if !inner.sessions.is_empty() {
        return;
    }
    let mut calls: Vec<(i64, String, String, String)> = inner
        .calls
        .values()
        .map(|c| (c.ts_ms, c.id.clone(), c.caller_id.clone(), c.caller_label.clone()))
        .collect();
    calls.sort();
    let mut call_sid: HashMap<String, String> = HashMap::new();
    for (ts, cid, caller_id, label) in &calls {
        let sid = session_for(inner, caller_id, label, *ts, gap_ms);
        call_sid.insert(cid.clone(), sid);
    }
    let mut models: Vec<(i64, String, String, String, Option<String>)> = inner
        .models
        .iter()
        .map(|m| (m.ts_ms, m.id.clone(), m.caller_id.clone(), m.caller_label.clone(), m.call_id.clone()))
        .collect();
    models.sort();
    for (ts, mid, caller_id, label, call_id) in &models {
        let sid = call_id
            .as_ref()
            .and_then(|c| call_sid.get(c).cloned())
            .unwrap_or_else(|| session_for(inner, caller_id, label, *ts, gap_ms));
        if let Some(s) = inner.sessions.get_mut(&sid) {
            if !s.models.contains(mid) {
                s.models.push(mid.clone());
            }
            s.last_ms = s.last_ms.max(*ts);
        }
        if let Some(m) = inner.models.iter_mut().find(|m| &m.id == mid) {
            m.session_id = Some(sid);
        }
    }
    // MCP 调用：按事件时间归入该调用者当时的会话
    let mcp_evs: Vec<(i64, String)> = inner
        .events
        .iter()
        .filter(|e| e.kind == kind::MCP_CALL)
        .filter_map(|e| e.caller_id.clone().map(|c| (e.ts_ms, c)))
        .collect();
    for (ts, caller_id) in mcp_evs {
        let label = inner
            .callers
            .get(&caller_id)
            .map(|c| c.label.clone())
            .unwrap_or_else(|| caller_id.clone());
        let sid = session_for(inner, &caller_id, &label, ts, gap_ms);
        if let Some(s) = inner.sessions.get_mut(&sid) {
            s.mcp_calls += 1;
            s.last_ms = s.last_ms.max(ts);
        }
    }
    // 会话按开始时间排序；重放出来的会话一律视为已结束
    let mut ids: Vec<(i64, String)> = inner.sessions.iter().map(|(k, s)| (s.started_ms, k.clone())).collect();
    ids.sort();
    inner.session_order = ids.into_iter().map(|(_, k)| k).collect();
    for s in inner.sessions.values_mut() {
        s.last_ms = s.last_ms.max(s.started_ms);
        s.active = false;
    }
}

impl Inner {
    fn new(tx: broadcast::Sender<Event>, log_file: File, log_path: PathBuf) -> Inner {
        Inner {
            events: VecDeque::new(),
            next_seq: 1,
            callers: BTreeMap::new(),
            calls: BTreeMap::new(),
            call_order: Vec::new(),
            pid_to_call: HashMap::new(),
            models: Vec::new(),
            model_index: HashMap::new(),
            sessions: BTreeMap::new(),
            session_order: Vec::new(),
            last_session: HashMap::new(),
            artifacts: BTreeMap::new(),
            counters: Counters::default(),
            tx,
            log_file,
            log_path,
            next_call_no: 1,
            next_model_no: 1,
            next_session_no: 1,
            recent_out: HashMap::new(),
            latest_script: HashMap::new(),
        }
    }
}

impl Store {
    pub fn open(cfg: Arc<Config>) -> Arc<Store> {
        let _ = std::fs::create_dir_all(&cfg.data_dir);
        let _ = std::fs::create_dir_all(cfg.artifacts_dir());
        let _ = std::fs::create_dir_all(cfg.mcp_dir());
        let (tx, _) = broadcast::channel(8192);
        let today = chrono::Local::now().format("%Y%m%d").to_string();
        let log_path = cfg.events_file_for(&today);
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .unwrap_or_else(|e| panic!("无法打开日志文件 {}: {e}", log_path.display()));
        let mut inner = Inner::new(tx, log_file, log_path);

        // 重放历史日志
        let mut files: Vec<PathBuf> = std::fs::read_dir(&cfg.data_dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .map(|n| n.starts_with("events-") && n.ends_with(".jsonl"))
                            .unwrap_or(false)
                    })
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        for f in &files {
            let Ok(file) = File::open(f) else { continue };
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                if let Ok(ev) = serde_json::from_str::<Event>(t) {
                    inner.next_seq = inner.next_seq.max(ev.seq + 1);
                    inner.counters.events += 1;
                    apply(&mut inner, &ev);
                    inner.events.push_back(ev);
                    while inner.events.len() > cfg.max_events_memory {
                        inner.events.pop_front();
                    }
                }
            }
        }
        // 重放后重建会话（调用 / 模型版本 / MCP 调用按调用者 + 时间间隔归组）
        rebuild_sessions(&mut inner, cfg.session_gap_ms);
        // 派生序号（防止日志里没出现过的增量）
        inner.next_call_no = inner
            .calls
            .keys()
            .filter_map(|k| k.strip_prefix("call_").and_then(|n| n.parse::<u64>().ok()))
            .max()
            .unwrap_or(0)
            + 1;
        inner.next_model_no = inner
            .models
            .iter()
            .filter_map(|m| m.id.strip_prefix("mv_").and_then(|n| n.parse::<u64>().ok()))
            .max()
            .unwrap_or(0)
            + 1;
        inner.next_session_no = inner
            .sessions
            .keys()
            .filter_map(|k| k.strip_prefix("s_").and_then(|n| n.parse::<u64>().ok()))
            .max()
            .unwrap_or(0)
            + 1;

        Arc::new(Store {
            cfg,
            inner: Mutex::new(inner),
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.lock().tx.subscribe()
    }

    /// 录制一个新事件：应用状态 → 追加日志 → 广播
    pub fn record(
        &self,
        kind: &str,
        caller_id: Option<&str>,
        call_id: Option<&str>,
        summary: String,
        data: serde_json::Value,
    ) -> Event {
        let mut inner = self.inner.lock();
        record_inner(&mut inner, self.cfg.max_events_memory, kind, caller_id, call_id, summary, data)
    }

    /// 确保调用者存在（不存在则发 caller_seen 事件），返回最终 CallerInfo
    pub fn ensure_caller(
        &self,
        id: &str,
        label: &str,
        kind_: &str,
        exe: Option<String>,
        pid: Option<u32>,
    ) -> CallerInfo {
        let mut inner = self.inner.lock();
        let ts = now_ms();
        let mut info = match inner.callers.get(id) {
            Some(existing) => {
                let mut c = existing.clone();
                c.label = label.to_string();
                c.last_seen_ms = ts;
                c.exe = exe.or(c.exe);
                c.last_pid = pid.or(c.last_pid);
                c
            }
            None => CallerInfo {
                id: id.to_string(),
                label: label.to_string(),
                kind: kind_.to_string(),
                first_seen_ms: ts,
                last_seen_ms: ts,
                calls: 0,
                errors: 0,
                models: 0,
                exe,
                last_pid: pid,
            },
        };
        info.label = label.to_string();
        // 重放时以事件为准；这里在锁内直接更新，再 record_inner 里的 apply 是幂等的
        let data = serde_json::to_value(&info).unwrap_or(serde_json::Value::Null);
        record_inner(
            &mut inner,
            self.cfg.max_events_memory,
            kind::CALLER_SEEN,
            Some(id),
            None,
            format!("调用者 {} · {}", info.label, info.kind),
            data,
        );
        inner.callers.get(id).cloned().unwrap_or(info)
    }

    pub fn begin_call(&self, mut call: CallRecord) -> CallRecord {
        let mut inner = self.inner.lock();
        let ts = now_ms();
        call.id = format!("call_{:04}", inner.next_call_no);
        inner.next_call_no += 1;
        call.ts_ms = ts;
        call.ts = fmt_ts(ts);
        call.started_ms = ts;
        if call.status.is_empty() {
            call.status = "running".into();
        }
        call.start_seq = Some(inner.next_seq);
        // 会话
        let gap = self.cfg.session_gap_ms;
        let sid = session_for(&mut inner, &call.caller_id, &call.caller_label, ts, gap);
        if let Some(s) = inner.sessions.get_mut(&sid) {
            s.calls.push(call.id.clone());
            s.last_ms = ts;
            s.active = true;
        }
        let data = serde_json::json!({ "call": call, "session_id": sid });
        let summary = format!(
            "[{}] {} {}",
            call.caller_label,
            if call.subcommand.is_empty() { "sculta" } else { call.subcommand.as_str() },
            call.inputs.first().map(|p| file_name_of(p)).unwrap_or_default()
        );
        record_inner(
            &mut inner,
            self.cfg.max_events_memory,
            kind::CALL_STARTED,
            Some(&call.caller_id),
            Some(&call.id),
            summary,
            data,
        );
        call
    }

    pub fn finish_call(&self, call_id: &str, upd: CallUpdate) -> Option<CallRecord> {
        let mut inner = self.inner.lock();
        let mut call = inner.calls.get(call_id)?.clone();
        let ts = now_ms();
        call.finished_ms = Some(ts);
        call.duration_ms = upd.duration_ms.or(Some((ts - call.started_ms).max(0)));
        call.exit_code = upd.exit_code;
        call.ok = upd.ok;
        call.captured = call.captured || upd.captured;
        if upd.stdout_tail.is_some() {
            call.stdout_tail = upd.stdout_tail;
        }
        if upd.stderr_tail.is_some() {
            call.stderr_tail = upd.stderr_tail;
        }
        if upd.stdin_text.is_some() {
            call.stdin_text = upd.stdin_text;
        }
        if upd.metrics.is_some() {
            call.metrics = upd.metrics;
        }
        call.error = upd.error;
        call.status = if call.ok == Some(false) || call.exit_code.map(|c| c != 0).unwrap_or(false) {
            "failed".into()
        } else {
            "finished".into()
        };
        call.finish_seq = Some(inner.next_seq);
        let summary = format!(
            "{} · {} · {}",
            call.id,
            call.status,
            call.duration_ms.map(|d| format!("{d}ms")).unwrap_or_default()
        );
        let data = serde_json::json!({ "call": call });
        record_inner(
            &mut inner,
            self.cfg.max_events_memory,
            kind::CALL_FINISHED,
            Some(&call.caller_id),
            Some(&call.id),
            summary,
            data,
        );
        inner.calls.get(call_id).cloned()
    }

    /// 记录一次脚本快照（调用者最近脚本）；返回 ScriptRef 并写 artifact
    pub fn record_script(&self, caller_id: &str, call_id: Option<&str>, path: Option<String>, text: &str) -> ScriptRef {
        let mut inner = self.inner.lock();
        let meta = self.save_artifact_inner(
            &mut inner,
            text.as_bytes(),
            "txt",
            "script",
            &path.as_deref().map(file_name_of).unwrap_or_else(|| "stdin.sculta".to_string()),
        );
        let preview: String = text.chars().take(800).collect();
        let sr = ScriptRef {
            path: path.clone(),
            artifact: meta.id.clone(),
            sha256: meta.sha256.clone(),
            lines: text.lines().count(),
            bytes: meta.bytes,
            preview,
        };
        inner.latest_script.insert(caller_id.to_string(), sr.clone());
        let summary = format!(
            "脚本快照 {} · {} 行 · {} 字节",
            path.as_deref().map(file_name_of).unwrap_or_else(|| "<stdin>".into()),
            sr.lines, sr.bytes
        );
        let data = serde_json::json!({ "script": sr });
        record_inner(
            &mut inner,
            self.cfg.max_events_memory,
            kind::SCRIPT_SNAPSHOT,
            Some(caller_id),
            call_id,
            summary,
            data,
        );
        sr
    }

    pub fn latest_script_for(&self, caller_id: &str) -> Option<ScriptRef> {
        self.inner.lock().latest_script.get(caller_id).cloned()
    }

    fn save_artifact_inner(&self, inner: &mut Inner, bytes: &[u8], ext: &str, kind_: &str, name: &str) -> ArtifactMeta {
        let sha = sha256_hex(bytes);
        let ext = ext.trim_start_matches('.').to_lowercase();
        let ext = if ext.is_empty() { "bin".to_string() } else { ext };
        let id = format!("{}.{}", &sha[..16], ext);
        let path = self.cfg.artifacts_dir().join(&id);
        if !path.exists() {
            let tmp = path.with_extension(format!("{ext}.tmp{}", std::process::id()));
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
        let mime = if kind_ == "script" || kind_ == "text" {
            "text/plain; charset=utf-8".to_string()
        } else {
            mime_guess::from_ext(&ext).first_or_octet_stream().to_string()
        };
        let meta = ArtifactMeta {
            id: id.clone(),
            kind: kind_.to_string(),
            bytes: bytes.len() as u64,
            sha256: sha,
            created_ms: now_ms(),
            name: name.to_string(),
            mime,
        };
        if !inner.artifacts.contains_key(&id) {
            inner.artifacts.insert(id.clone(), meta.clone());
            inner.counters.artifacts += 1;
        }
        meta
    }

    /// 保存产物文件到 artifacts 目录并登记（不产生事件）
    pub fn save_artifact(&self, bytes: &[u8], ext: &str, kind_: &str, name: &str) -> ArtifactMeta {
        let mut inner = self.inner.lock();
        self.save_artifact_inner(&mut inner, bytes, ext, kind_, name)
    }

    /// 发出 artifact 事件（可关联调用 / 挂到某个模型版本上作为预览/蓝图）
    pub fn record_artifact_event(
        &self,
        caller_id: Option<&str>,
        call_id: Option<&str>,
        meta: &ArtifactMeta,
        role: &str,
        attach_model: Option<&str>,
    ) -> Event {
        let data = serde_json::json!({ "artifact": meta, "role": role, "attach_model": attach_model });
        let summary = format!("产物 {} · {} · {} 字节", role, meta.name, meta.bytes);
        self.record(kind::ARTIFACT, caller_id, call_id, summary, data)
    }

    /// 新增模型版本：分配 id、找同调用者的上一个版本、算 delta、入会话、记事件
    pub fn add_model(&self, mut mv: ModelVersion) -> ModelVersion {
        let mut inner = self.inner.lock();
        let ts = now_ms();
        mv.id = format!("mv_{:04}", inner.next_model_no);
        inner.next_model_no += 1;
        mv.ts_ms = ts;
        mv.ts = fmt_ts(ts);
        mv.seq = inner.next_seq;
        let gap = self.cfg.session_gap_ms;

        // 同一调用者、上一版本（建模链）
        let prev = inner.models.iter().rev().find(|m| m.caller_id == mv.caller_id).cloned();
        if let Some(p) = &prev {
            mv.prev_id = Some(p.id.clone());
            mv.step = p.step + 1;
            let wt_cur = watertight_of(&mv);
            let wt_prev = watertight_of(p);
            let vol_cur = volume_of(&mv);
            let vol_prev = volume_of(p);
            mv.delta = Some(ModelDelta {
                vertices: mv.stats.vertices as i64 - p.stats.vertices as i64,
                triangles: mv.stats.triangles as i64 - p.stats.triangles as i64,
                volume: match (vol_cur, vol_prev) {
                    (Some(a), Some(b)) => Some(a - b),
                    _ => None,
                },
                size: match (mv.stats.size, p.stats.size) {
                    (Some(a), Some(b)) => Some([a[0] - b[0], a[1] - b[1], a[2] - b[2]]),
                    _ => None,
                },
                watertight_changed: wt_cur.is_some() && wt_prev.is_some() && wt_cur != wt_prev,
            });
        } else {
            mv.step = 1;
        }
        if mv.session_id.is_none() {
            let sid = session_for(&mut inner, &mv.caller_id, &mv.caller_label, ts, gap);
            if let Some(s) = inner.sessions.get_mut(&sid) {
                s.last_ms = ts;
            }
            mv.session_id = Some(sid);
        } else if let Some(sid) = &mv.session_id {
            if let Some(s) = inner.sessions.get_mut(sid) {
                s.last_ms = s.last_ms.max(ts);
            }
        }

        let fname = file_name_of(&mv.path);
        let summary = format!(
            "模型 v{} · {} · {} tris / {} verts · {}",
            mv.step,
            fname,
            mv.stats.triangles,
            mv.stats.vertices,
            mv.caller_label
        );
        let data = serde_json::to_value(&mv).unwrap_or(serde_json::Value::Null);
        record_inner(
            &mut inner,
            self.cfg.max_events_memory,
            kind::MODEL_VERSION,
            Some(&mv.caller_id),
            mv.call_id.as_deref(),
            summary,
            data,
        );
        mv
    }

    /// 记录一次 MCP 工具调用（来自 sculta-mcp journal）；返回事件
    pub fn record_mcp_call(&self, mut rec: McpCallRecord) -> Event {
        // 确保调用者存在（可能在锁外做，因为 ensure_caller 自己也加锁）
        {
            let known = self.inner.lock().callers.contains_key(&rec.caller_id);
            if !known {
                self.ensure_caller(&rec.caller_id, &rec.caller_label, "mcp", None, None);
            }
        }
        let mut inner = self.inner.lock();
        let ts = now_ms();
        let gap = self.cfg.session_gap_ms;
        let sid = session_for(&mut inner, &rec.caller_id, &rec.caller_label, ts, gap);
        if let Some(s) = inner.sessions.get_mut(&sid) {
            s.active = true;
        }
        let tool = rec.tool.clone();
        let ok = rec.ok;
        let ms = rec.ms;
        let first_line = rec.summary.lines().next().unwrap_or("").chars().take(160).collect::<String>();
        let summary = format!(
            "MCP {} · {} · {}ms · {}",
            tool,
            if ok { "OK" } else { "ERR" },
            ms as i64,
            first_line
        );
        if rec.text_tail.chars().count() > 2400 {
            rec.text_tail = rec.text_tail.chars().take(2400).collect();
        }
        if rec.summary.chars().count() > 1200 {
            rec.summary = rec.summary.chars().take(1200).collect();
        }
        let data = serde_json::to_value(&rec).unwrap_or(serde_json::Value::Null);
        record_inner(
            &mut inner,
            self.cfg.max_events_memory,
            kind::MCP_CALL,
            Some(&rec.caller_id),
            None,
            summary,
            data,
        )
    }

    /// 最近一次输出指纹（去重）
    pub fn output_sig(&self, pk: &str) -> Option<(String, i64)> {
        self.inner.lock().recent_out.get(pk).cloned()
    }

    pub fn note_output(&self, pk: &str, sha: &str, ts: i64) {
        let mut inner = self.inner.lock();
        inner.recent_out.insert(pk.to_string(), (sha.to_string(), ts));
        if inner.recent_out.len() > 4096 {
            // 清理 10 分钟前的
            let cutoff = ts - 600_000;
            inner.recent_out.retain(|_, (_, t)| *t >= cutoff);
        }
    }

    /// 按目录找最近的调用（用于文件归因兜底）
    pub fn recent_call_for_dir(&self, dir_key: &str, within_ms: i64) -> Option<CallRecord> {
        let inner = self.inner.lock();
        let now = now_ms();
        let mut best: Option<&CallRecord> = None;
        for id in inner.call_order.iter().rev().take(64) {
            let Some(c) = inner.calls.get(id) else { continue };
            if now - c.started_ms > within_ms {
                break;
            }
            let cwd_key = c.cwd.as_deref().map(path_key).unwrap_or_default();
            if !cwd_key.is_empty() && cwd_key == dir_key {
                best = Some(c);
                break;
            }
        }
        best.cloned()
    }

    pub fn events_since(&self, after_seq: u64, limit: usize, kinds: &[String], caller: Option<&str>) -> Vec<Event> {
        let inner = self.inner.lock();
        let mut out = Vec::new();
        for ev in inner.events.iter() {
            if ev.seq <= after_seq {
                continue;
            }
            if !kinds.is_empty() && !kinds.iter().any(|k| k == &ev.kind) {
                continue;
            }
            if let Some(c) = caller {
                if ev.caller_id.as_deref() != Some(c) {
                    continue;
                }
            }
            out.push(ev.clone());
            if out.len() >= limit {
                break;
            }
        }
        out
    }

    pub fn recent_events(&self, n: usize) -> Vec<Event> {
        let inner = self.inner.lock();
        let len = inner.events.len();
        inner.events.iter().skip(len.saturating_sub(n)).cloned().collect()
    }

    pub fn clone_callers(&self) -> Vec<CallerInfo> {
        self.inner.lock().callers.values().cloned().collect()
    }

    pub fn caller_ids(&self) -> Vec<String> {
        self.inner.lock().callers.keys().cloned().collect()
    }

    pub fn clone_calls(&self) -> Vec<CallRecord> {
        let inner = self.inner.lock();
        inner.call_order.iter().filter_map(|id| inner.calls.get(id).cloned()).collect()
    }

    pub fn call_get(&self, id: &str) -> Option<CallRecord> {
        self.inner.lock().calls.get(id).cloned()
    }

    pub fn active_calls(&self) -> Vec<CallRecord> {
        let inner = self.inner.lock();
        inner.calls.values().filter(|c| c.status == "running").cloned().collect()
    }

    pub fn call_id_for_pid(&self, pid: u32) -> Option<String> {
        self.inner.lock().pid_to_call.get(&pid).cloned()
    }

    pub fn clone_models(&self) -> Vec<ModelVersion> {
        self.inner.lock().models.clone()
    }

    pub fn model_get(&self, id: &str) -> Option<ModelVersion> {
        let inner = self.inner.lock();
        inner.model_index.get(id).and_then(|&i| inner.models.get(i).cloned())
    }

    pub fn latest_model_for_caller(&self, caller_id: &str) -> Option<ModelVersion> {
        let inner = self.inner.lock();
        inner.models.iter().rev().find(|m| m.caller_id == caller_id).cloned()
    }

    pub fn latest_model_within(&self, within_ms: i64) -> Option<ModelVersion> {
        let inner = self.inner.lock();
        let now = now_ms();
        inner.models.iter().rev().find(|m| now - m.ts_ms <= within_ms).cloned()
    }

    pub fn clone_sessions(&self) -> Vec<SessionInfo> {
        let inner = self.inner.lock();
        let mut v: Vec<SessionInfo> = inner
            .session_order
            .iter()
            .filter_map(|id| inner.sessions.get(id).cloned())
            .collect();
        let now = now_ms();
        let gap = self.cfg.session_gap_ms;
        for s in &mut v {
            s.active = now - s.last_ms <= gap;
        }
        v
    }

    pub fn session_get(&self, id: &str) -> Option<SessionInfo> {
        let inner = self.inner.lock();
        let mut s = inner.sessions.get(id)?.clone();
        s.active = now_ms() - s.last_ms <= self.cfg.session_gap_ms;
        Some(s)
    }

    pub fn counters(&self) -> Counters {
        self.inner.lock().counters.clone()
    }

    pub fn artifact_meta(&self, id: &str) -> Option<ArtifactMeta> {
        self.inner.lock().artifacts.get(id).cloned()
    }

    /// 安全解析 artifact 文件路径：只允许 `<16位hex>.<ext>` 形式
    pub fn artifact_path(&self, id: &str) -> Option<PathBuf> {
        let ok = {
            let Some((hex, ext)) = id.split_once('.') else { return None };
            hex.len() == 16
                && hex.chars().all(|c| c.is_ascii_hexdigit())
                && !ext.is_empty()
                && ext.len() <= 8
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
        };
        if !ok {
            return None;
        }
        let p = self.cfg.artifacts_dir().join(id);
        if p.is_file() {
            Some(p)
        } else {
            None
        }
    }

    pub fn log_file_path(&self) -> PathBuf {
        self.inner.lock().log_path.clone()
    }

    /// 数据目录下可浏览的日志文件列表
    pub fn log_files(&self) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.cfg.data_dir) {
            let mut items: Vec<_> = rd
                .filter_map(|e| e.ok())
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    n.starts_with("events-") && n.ends_with(".jsonl") || n == "monitor.log" || n == "pending-gateway.jsonl"
                })
                .collect();
            items.sort_by_key(|e| e.file_name());
            for e in items {
                let meta = e.metadata().ok();
                out.push(serde_json::json!({
                    "name": e.file_name().to_string_lossy(),
                    "bytes": meta.as_ref().map(|m| m.len()).unwrap_or(0),
                    "modified_ms": meta.and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0),
                }));
            }
        }
        out
    }

    pub fn read_log_tail(&self, name: &str, max_lines: usize) -> Result<String, String> {
        let valid = (name.starts_with("events-") && name.ends_with(".jsonl")) || name == "monitor.log" || name == "pending-gateway.jsonl";
        if !valid || name.contains('/') || name.contains('\\') || name.contains("..") {
            return Err("非法的日志文件名".into());
        }
        let p = self.cfg.data_dir.join(name);
        let file = File::open(&p).map_err(|e| format!("打开失败: {e}"))?;
        let lines: Vec<String> = BufReader::new(file).lines().map_while(Result::ok).collect();
        let start = lines.len().saturating_sub(max_lines);
        Ok(lines[start..].join("\n"))
    }
}

/// 从模型版本的 metrics.parts 汇总体积（各部件 volume 之和）
pub fn volume_of(m: &ModelVersion) -> Option<f64> {
    let parts = m.metrics.as_ref()?.parts.values();
    let mut sum = 0.0;
    let mut any = false;
    for p in parts {
        if let Some(v) = p.volume {
            sum += v;
            any = true;
        }
    }
    if any { Some(sum) } else { None }
}

/// 全部部件水密则为 true；有任一 false 则 false；未知则 None
pub fn watertight_of(m: &ModelVersion) -> Option<bool> {
    let parts = m.metrics.as_ref()?.parts.values();
    let mut any = false;
    for p in parts {
        if let Some(w) = p.watertight {
            any = true;
            if !w {
                return Some(false);
            }
        }
    }
    if any { Some(true) } else { None }
}