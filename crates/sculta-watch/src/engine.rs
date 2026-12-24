//! Engine：编排进程监控、文件监控、MCP journal、网关记录、模型版本链与状态快照。

use crate::analyze::{self, path_key, OutSpec};
use crate::config::Config;
use crate::fsmon;
use crate::glb;
use crate::mcpjournal;
use crate::model::*;
use crate::procmon;
use crate::store::{sha256_hex, CallUpdate, Store};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// 一次新调用的输入（由 procmon / gateway / mcp 侧构造）
#[derive(Clone, Debug, Default)]
pub struct NewCall {
    /// process | gateway | mcp
    pub source: String,
    pub proc: Option<ProcessInfo>,
    pub caller_id: String,
    pub caller_label: String,
    pub caller_kind: String,
    pub subcommand: String,
    pub role: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<OutSpec>,
    pub cwd: Option<String>,
    pub stdout_tail: Option<String>,
    pub stderr_tail: Option<String>,
    pub stdin_text: Option<String>,
    pub captured: bool,
}

/// 某个输出路径的预期归属（调用开始时登记，文件落盘时消费）
#[derive(Clone, Debug, Default)]
pub struct PendingOutput {
    pub call_id: Option<String>,
    pub caller_id: String,
    pub caller_label: String,
    pub tool: String,
    /// cli | gateway | mcp
    pub source: String,
    pub script: Option<ScriptRef>,
    pub metrics: Option<EvalMetrics>,
    pub expire_ms: i64,
    pub role_hint: String,
    pub consumed: bool,
}

/// pending 队列中的一个槽位（同一输出路径可能同时被多个调用者登记，按登记先后 FIFO 消费）
#[derive(Clone, Debug)]
struct PendingSlot {
    uid: u64,
    p: PendingOutput,
}

/// 被动发现的 sculta-mcp 进程的 journal 归属提示（journal 路径 → 调用者）
#[derive(Clone, Debug, Default)]
pub struct JournalHint {
    pub caller_id: String,
    pub caller_label: String,
    pub cwd: Option<String>,
}

pub struct Engine {
    pub cfg: Arc<Config>,
    pub store: Arc<Store>,
    pub started_ms: i64,
    pub paused: AtomicBool,
    pub ws_clients: AtomicUsize,
    pub port: AtomicU16,
    pending: Mutex<HashMap<String, Vec<PendingSlot>>>,
    pending_seq: AtomicU64,
    watch_tx: Mutex<Option<std::sync::mpsc::Sender<PathBuf>>>,
    watched_dirs: Mutex<HashSet<String>>,
    gw_started: Mutex<HashMap<String, String>>,
    extra_journal_dirs: Mutex<HashSet<PathBuf>>,
    journal_hints: Mutex<HashMap<String, JournalHint>>,
    script_shas: Mutex<HashMap<String, String>>,
    pub shutdown: AtomicBool,
}

pub fn is_model_ext(ext: &str) -> bool {
    analyze::classify_ext(ext) == "model"
}

pub fn is_preview_ext(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "bmp")
}

pub fn is_script_file_ext(ext: &str) -> bool {
    matches!(ext, "sculta" | "pipe" | "scultapipe")
}

pub fn tail_chars(s: &str, n: usize) -> String {
    let count = s.chars().count();
    if count <= n {
        s.to_string()
    } else {
        s.chars().skip(count - n).collect()
    }
}

impl Engine {
    pub fn new(cfg: Config) -> Arc<Engine> {
        let cfg = Arc::new(cfg);
        let store = Store::open(cfg.clone());
        let started = now_ms();
        let eng = Arc::new(Engine {
            cfg,
            store,
            started_ms: started,
            paused: AtomicBool::new(false),
            ws_clients: AtomicUsize::new(0),
            port: AtomicU16::new(0),
            pending: Mutex::new(HashMap::new()),
            pending_seq: AtomicU64::new(0),
            watch_tx: Mutex::new(None),
            watched_dirs: Mutex::new(HashSet::new()),
            gw_started: Mutex::new(HashMap::new()),
            extra_journal_dirs: Mutex::new(HashSet::new()),
            journal_hints: Mutex::new(HashMap::new()),
            script_shas: Mutex::new(HashMap::new()),
            shutdown: AtomicBool::new(false),
        });
        for r in &eng.cfg.watch_roots {
            eng.watched_dirs.lock().insert(path_key(&r.to_string_lossy()));
        }
        eng
    }

    /// 启动所有采集线程（进程 / 文件 / MCP journal / 网关 pending）
    pub fn start(self: &Arc<Self>) {
        procmon::spawn(self.clone());
        if let Err(e) = fsmon::spawn(self.clone()) {
            self.log_own(&format!("文件监控启动失败: {e}"));
        }
        mcpjournal::spawn(self.clone());
        crate::gateway::spawn_pending_tail(self.clone());
        self.store.record(
            kind::MONITOR_STARTED,
            None,
            None,
            format!("监控启动 · 引擎目录 {} · 轮询 {}ms", self.cfg.sculta_dir.display(), self.cfg.poll_interval_ms),
            json!({
                "version": VERSION,
                "sculta_dir": self.cfg.sculta_dir,
                "watch_roots": self.cfg.watch_roots,
                "poll_interval_ms": self.cfg.poll_interval_ms,
                "data_dir": self.cfg.data_dir,
                "host": self.cfg.host,
            }),
        );
    }

    pub fn log_own(&self, msg: &str) {
        let line = format!("[{}] {msg}\n", fmt_ts(now_ms()));
        let p = self.cfg.data_dir.join("monitor.log");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            use std::io::Write;
            let _ = f.write_all(line.as_bytes());
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn set_paused(&self, p: bool) {
        self.paused.store(p, Ordering::Relaxed);
        self.store.record(
            if p { kind::MONITOR_STOPPED } else { kind::MONITOR_STARTED },
            None,
            None,
            if p { "监控已暂停".into() } else { "监控已恢复".into() },
            json!({"paused": p}),
        );
    }

    // ────────────────────────── 调用生命周期 ──────────────────────────

    pub fn begin(&self, nc: NewCall) -> CallRecord {
        self.store.ensure_caller(
            &nc.caller_id,
            &nc.caller_label,
            &nc.caller_kind,
            nc.proc.as_ref().map(|p| p.exe.clone()),
            nc.proc.as_ref().map(|p| p.pid),
        );
        let outs: Vec<String> = nc.outputs.iter().map(|o| o.path.clone()).collect();
        let call = CallRecord {
            source: nc.source.clone(),
            proc: nc.proc.clone(),
            caller_id: nc.caller_id.clone(),
            caller_label: nc.caller_label.clone(),
            subcommand: nc.subcommand.clone(),
            role: if nc.role.is_empty() { "cli".into() } else { nc.role.clone() },
            inputs: nc.inputs.clone(),
            outputs: outs,
            cwd: nc.cwd.clone(),
            status: "running".into(),
            captured: nc.captured,
            stdout_tail: nc.stdout_tail.clone(),
            stderr_tail: nc.stderr_tail.clone(),
            stdin_text: nc.stdin_text.clone(),
            ..Default::default()
        };
        let call = self.store.begin_call(call);
        let now = now_ms();
        {
            let mut pend = self.pending.lock();
            for o in &nc.outputs {
                if o.kind == "other" {
                    continue;
                }
                let uid = self.pending_seq.fetch_add(1, Ordering::Relaxed) + 1;
                pend.entry(path_key(&o.path)).or_default().push(PendingSlot {
                    uid,
                    p: PendingOutput {
                        call_id: Some(call.id.clone()),
                        caller_id: nc.caller_id.clone(),
                        caller_label: nc.caller_label.clone(),
                        tool: if nc.subcommand.is_empty() { "file".into() } else { nc.subcommand.clone() },
                        source: nc.source.clone(),
                        script: None,
                        metrics: None,
                        expire_ms: now + 240_000,
                        role_hint: o.kind.clone(),
                        consumed: false,
                    },
                });
                self.ensure_dir_watched_for(&o.path);
            }
        }
        for i in &nc.inputs {
            self.ensure_dir_watched_for(i);
            let ext = analyze::ext_of(i);
            if analyze::is_script_ext(&ext) {
                if let Ok(text) = std::fs::read_to_string(i) {
                    if text.len() <= 512 * 1024 {
                        self.store.record_script(&call.caller_id, Some(&call.id), Some(i.clone()), &text);
                    }
                }
            }
        }
        if let Some(t) = &nc.stdin_text {
            if !t.trim().is_empty() {
                self.store.record_script(&call.caller_id, Some(&call.id), None, t);
            }
        }
        call
    }

    pub fn finish(&self, call_id: &str, upd: CallUpdate) -> Option<CallRecord> {
        self.store.finish_call(call_id, upd)
    }

    // ────────────────────────── 网关（sculta-monitor run） ──────────────────────────

    pub fn ingest_gateway(&self, p: GatewayPayload) {
        match p.phase.as_str() {
            "start" => {
                let call = self.gw_begin(&p);
                self.gw_started.lock().insert(p.gw_id.clone(), call.id);
            }
            "finish" => self.gw_finish(p),
            "mcp_instance" => self.on_mcp_instance(p),
            _ => {}
        }
    }

    fn gw_begin(&self, p: &GatewayPayload) -> CallRecord {
        let caller_kind = if p.caller_kind.is_empty() { "gateway".into() } else { p.caller_kind.clone() };
        let caller_id = p
            .caller_id
            .clone()
            .unwrap_or_else(|| format!("gw:{}", &sha256_hex(p.caller_label.as_bytes())[..6]));
        let outs: Vec<OutSpec> = p
            .outputs
            .iter()
            .map(|o| {
                let ext = analyze::ext_of(o);
                OutSpec { path: o.clone(), kind: analyze::classify_ext(&ext).to_string() }
            })
            .collect();
        let proc = Some(ProcessInfo {
            pid: p.pid,
            ppid: p.ppid,
            name: analyze::file_name_of(&p.exe),
            exe: p.exe.clone(),
            cmdline: p.cmdline.clone(),
            cwd: p.cwd.clone(),
        });
        self.begin(NewCall {
            source: "gateway".into(),
            proc,
            caller_id,
            caller_label: p.caller_label.clone(),
            caller_kind,
            subcommand: p.subcommand.clone(),
            role: "cli".into(),
            inputs: p.inputs.clone(),
            outputs: outs,
            cwd: p.cwd.clone(),
            stdout_tail: None,
            stderr_tail: None,
            stdin_text: p.stdin_text.clone(),
            captured: true,
        })
    }

    fn gw_finish(&self, p: GatewayPayload) {
        let call = match self.gw_started.lock().remove(&p.gw_id).and_then(|id| self.store.call_get(&id)) {
            Some(c) => c,
            None => {
                // 监控器重启过 / start 记录丢失：补记一条完整调用
                let c = self.gw_begin(&p);
                c
            }
        };
        let stdout = p.stdout.clone().unwrap_or_default();
        let stderr = p.stderr.clone().unwrap_or_default();
        let ok = p.exit_code.map(|c| c == 0);
        let metrics = analyze::parse_eval_json(&stdout).or_else(|| {
            if stdout.trim().is_empty() {
                analyze::parse_eval_json(&stderr)
            } else {
                None
            }
        });
        let error = if ok == Some(false) {
            let first = stdout
                .lines()
                .chain(stderr.lines())
                .find(|l| !l.trim().is_empty())
                .map(|l| l.chars().take(400).collect::<String>());
            first.or_else(|| Some(format!("exit code {:?}", p.exit_code)))
        } else {
            None
        };
        let upd = CallUpdate {
            exit_code: p.exit_code,
            ok,
            duration_ms: p.duration_ms,
            captured: true,
            stdout_tail: Some(tail_chars(&stdout, 4000)),
            stderr_tail: if stderr.is_empty() { None } else { Some(tail_chars(&stderr, 2400)) },
            stdin_text: p.stdin_text.clone().map(|t| t.chars().take(12000).collect()),
            metrics: metrics.clone(),
            error,
        };
        self.store.finish_call(&call.id, upd);
        // 给该调用的所有输出登记 metrics / script
        let script = self.store.latest_script_for(&call.caller_id);
        {
            let mut pend = self.pending.lock();
            for o in &call.outputs {
                if let Some(list) = pend.get_mut(&path_key(o)) {
                    for slot in list.iter_mut() {
                        if !slot.p.consumed && slot.p.call_id.as_deref() == Some(call.id.as_str()) {
                            slot.p.metrics = metrics.clone();
                            slot.p.script = script.clone();
                            slot.p.expire_ms = now_ms() + 240_000;
                        }
                    }
                }
            }
        }
        for o in &call.outputs {
            let op = Path::new(o);
            if op.is_file() {
                self.handle_output_file(op);
            }
        }
        for i in &call.inputs {
            let ext = analyze::ext_of(i);
            if is_script_file_ext(&ext) {
                let ip = Path::new(i);
                if ip.is_file() {
                    self.record_script_from_file(ip, Some(&call));
                }
            }
        }
    }

    fn on_mcp_instance(&self, p: GatewayPayload) {
        let instance = p.instance.clone().unwrap_or_default();
        if instance.is_empty() {
            return;
        }
        // 网关代理在设置了 SCULTA_MONITOR_CALLER 时上报的是显式调用者 id（env:xxx），
        // 需与 mcpjournal 读 meta 得到的 caller_id 保持一致，否则同一会话会拆成两个调用者（一个 0 模型）
        let caller_id = match p.caller_id.as_deref().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            Some(cid) => cid.to_string(),
            None => format!("mcp:{instance}"),
        };
        let label = match p.client_name.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(c) => format!("sculta-mcp · {c}"),
            None if caller_id.starts_with("env:") && !p.caller_label.trim().is_empty() => p.caller_label.clone(),
            None => format!(
                "sculta-mcp · {}",
                if p.caller_label.is_empty() || p.caller_label == "sculta-mcp 会话" {
                    "stdio 会话"
                } else {
                    p.caller_label.as_str()
                }
            ),
        };
        self.store.ensure_caller(&caller_id, &label, "mcp", Some(p.exe.clone()), Some(p.pid));
        if let Some(j) = &p.journal {
            if let Some(dir) = Path::new(j).parent() {
                self.add_journal_dir(dir.to_path_buf());
            }
        }
        self.store.record(
            kind::MCP_INSTANCE,
            Some(&caller_id),
            None,
            format!("MCP 实例 {instance} · {label}"),
            json!({"instance": instance, "label": label, "journal": p.journal, "pid": p.pid, "cwd": p.cwd, "client_name": p.client_name}),
        );
    }

    /// 登记一个 journal 文件的归属提示（并把它所在目录加入 tail 列表）
    pub fn register_journal_hint(&self, journal_path: &str, caller_id: &str, caller_label: &str, cwd: Option<&str>) {
        let p = Path::new(journal_path);
        if let Some(dir) = p.parent() {
            if !dir.as_os_str().is_empty() && dir.is_dir() {
                self.add_journal_dir(dir.to_path_buf());
            }
        }
        self.journal_hints.lock().insert(
            path_key(journal_path),
            JournalHint {
                caller_id: caller_id.to_string(),
                caller_label: caller_label.to_string(),
                cwd: cwd.map(|s| s.to_string()),
            },
        );
    }

    pub fn journal_hint_for(&self, journal_path: &Path) -> Option<JournalHint> {
        self.journal_hints.lock().get(&path_key(&journal_path.to_string_lossy())).cloned()
    }

    /// 为某个即将落盘的输出路径登记归属（MCP journal 用）
    pub fn expect_output(&self, path: &str, pend: PendingOutput) {
        if path.trim().is_empty() {
            return;
        }
        self.ensure_dir_watched_for(path);
        let uid = self.pending_seq.fetch_add(1, Ordering::Relaxed) + 1;
        self.pending.lock().entry(path_key(path)).or_default().push(PendingSlot { uid, p: pend });
    }

    pub fn add_journal_dir(&self, dir: PathBuf) {
        self.extra_journal_dirs.lock().insert(dir);
    }

    pub fn journal_dirs(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = self.cfg.mcp_journal_dirs.clone();
        for d in self.extra_journal_dirs.lock().iter() {
            if !v.contains(d) {
                v.push(d.clone());
            }
        }
        v
    }

    // ────────────────────────── 文件 → 模型 / 产物 / 脚本 ──────────────────────────

    /// 取该路径最早一个未消费、未过期的 pending 归属（FIFO，适配多调用者并发写同一路径）
    fn lookup_pending(&self, pk: &str, now: i64) -> Option<(u64, PendingOutput)> {
        let pend = self.pending.lock();
        let list = pend.get(pk)?;
        list.iter()
            .find(|s| !s.p.consumed && s.p.expire_ms >= now)
            .map(|s| (s.uid, s.p.clone()))
    }

    fn consume_pending(&self, pk: &str, uid: Option<u64>) {
        let Some(uid) = uid else { return };
        if let Some(list) = self.pending.lock().get_mut(pk) {
            for s in list.iter_mut() {
                if s.uid == uid {
                    s.p.consumed = true;
                    break;
                }
            }
        }
    }

    /// 该路径当前是否已有登记（未消费、未过期）的 pending 产出归属
    pub fn has_pending_output(&self, path: &Path) -> bool {
        let pk = path_key(&path.to_string_lossy());
        self.lookup_pending(&pk, now_ms()).is_some()
    }

    /// 该文件是否是"模型 / 预览图 / 蓝图"这类需要归属到某次调用的产出（可等待 pending 登记）
    pub fn wants_pending_output(&self, path: &Path) -> bool {
        let ext = analyze::ext_of(&path.to_string_lossy());
        is_model_ext(&ext) || is_preview_ext(&ext) || ext == "svg"
    }

    pub fn expire_pending(&self) {
        let now = now_ms();
        let mut pend = self.pending.lock();
        pend.retain(|_, list| {
            list.retain(|s| s.p.expire_ms >= now && !s.p.consumed);
            !list.is_empty()
        });
    }

    fn ensure_dir_watched_for(&self, file_path: &str) {
        if !self.cfg.auto_watch_output_dirs {
            return;
        }
        let p = Path::new(file_path);
        let dir = if p.is_dir() {
            p.to_path_buf()
        } else {
            match p.parent() {
                Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
                _ => return,
            }
        };
        if !dir.is_dir() {
            return;
        }
        let key = path_key(&dir.to_string_lossy());
        let data_key = path_key(&self.cfg.data_dir.to_string_lossy());
        if key == data_key || key.starts_with(&format!("{data_key}\\")) {
            return;
        }
        if !self.watched_dirs.lock().insert(key) {
            return;
        }
        if let Some(tx) = self.watch_tx.lock().as_ref() {
            let _ = tx.send(dir);
        }
    }

    pub fn set_watch_sender(&self, tx: std::sync::mpsc::Sender<PathBuf>) {
        *self.watch_tx.lock() = Some(tx);
    }

    /// 文件监控回调：对稳定落盘的文件做归类处理
    pub fn handle_fs_event(&self, path: &Path, op: &str) {
        let pstr = path.to_string_lossy().to_string();
        let pk = path_key(&pstr);
        let sculta_key = path_key(&self.cfg.sculta_dir.to_string_lossy());
        if pk.starts_with(&format!("{sculta_key}\\")) || pk == sculta_key {
            if op != "remove" {
                if let Ok(m) = std::fs::metadata(path) {
                    if m.is_file() {
                        self.store.record(
                            kind::ENGINE_FILE,
                            None,
                            None,
                            format!("引擎目录文件 {} · {} 字节", analyze::file_name_of(&pstr), m.len()),
                            json!({"path": pstr, "op": op, "bytes": m.len()}),
                        );
                    }
                }
            }
            return;
        }
        let ext = analyze::ext_of(&pstr);
        let relevant = is_model_ext(&ext) || is_preview_ext(&ext) || ext == "svg" || is_script_file_ext(&ext);
        if !relevant {
            return;
        }
        if op == "remove" {
            self.store.record(
                kind::FILE_CHANGED,
                None,
                None,
                format!("文件移除 {}", analyze::file_name_of(&pstr)),
                json!({"path": pstr, "op": op}),
            );
            return;
        }
        if self.is_paused() {
            return;
        }
        self.handle_output_file(path);
    }

    pub fn handle_output_file(&self, path: &Path) {
        let pstr = path.to_string_lossy().to_string();
        let ext = analyze::ext_of(&pstr);
        if is_model_ext(&ext) {
            self.record_model_from_file(path, &ext, &pstr);
        } else if is_preview_ext(&ext) {
            self.record_preview_from_file(path, &ext, &pstr, "preview");
        } else if ext == "svg" {
            self.record_preview_from_file(path, &ext, &pstr, "blueprint");
        } else if is_script_file_ext(&ext) {
            self.record_script_from_file(path, None);
        }
    }

    fn record_model_from_file(&self, path: &Path, ext: &str, pstr: &str) {
        let Ok(meta) = std::fs::metadata(path) else { return };
        if !meta.is_file() || meta.len() == 0 || meta.len() > self.cfg.max_artifact_bytes {
            return;
        }
        let Ok(bytes) = std::fs::read(path) else { return };
        let sha = sha256_hex(&bytes);
        let pk = path_key(pstr);
        let now = now_ms();
        if let Some((last_sha, ts)) = self.store.output_sig(&pk) {
            if last_sha == sha && now - ts < 8000 {
                return;
            }
        }
        let pend_hit = self.lookup_pending(&pk, now);
        let pend = pend_hit.as_ref().map(|(_, p)| p);
        let (caller_id, caller_label, call_id, source, tool, metrics) = match pend {
            Some(p) => (
                p.caller_id.clone(),
                p.caller_label.clone(),
                p.call_id.clone(),
                p.source.clone(),
                p.tool.clone(),
                p.metrics.clone(),
            ),
            None => {
                let dir_key = path
                    .parent()
                    .map(|d| path_key(&d.to_string_lossy()))
                    .unwrap_or_default();
                if let Some(c) = self.store.recent_call_for_dir(&dir_key, 30_000) {
                    (
                        c.caller_id.clone(),
                        c.caller_label.clone(),
                        Some(c.id.clone()),
                        c.source.clone(),
                        if c.subcommand.is_empty() { "file".into() } else { c.subcommand.clone() },
                        c.metrics.clone(),
                    )
                } else {
                    (
                        "fs".to_string(),
                        "文件系统（未归属调用）".to_string(),
                        None,
                        "fs".to_string(),
                        "file".to_string(),
                        None,
                    )
                }
            }
        };
        if caller_id == "fs" {
            self.store.ensure_caller("fs", "文件系统（未归属调用）", "fs", None, None);
        }
        let stats = if ext == "glb" { glb::parse_glb(&bytes).unwrap_or_default() } else { GlbStats::default() };
        let art = self.store.save_artifact(&bytes, ext, "model", &analyze::file_name_of(pstr));
        let script = pend
            .and_then(|p| p.script.clone())
            .or_else(|| self.store.latest_script_for(&caller_id));
        let mv = ModelVersion {
            caller_id,
            caller_label,
            call_id,
            source,
            tool,
            path: pstr.to_string(),
            artifact: art.id.clone(),
            sha256: sha.clone(),
            bytes: bytes.len() as u64,
            format: ext.to_string(),
            stats,
            metrics,
            script,
            ..Default::default()
        };
        let mv = self.store.add_model(mv);
        self.store.note_output(&pk, &sha, now);
        self.consume_pending(&pk, pend_hit.map(|(uid, _)| uid));
        self.log_own(&format!("模型版本 {} ← {} ({} bytes)", mv.id, pstr, mv.bytes));
    }

    fn record_preview_from_file(&self, path: &Path, ext: &str, pstr: &str, role: &str) {
        let Ok(meta) = std::fs::metadata(path) else { return };
        if !meta.is_file() || meta.len() == 0 || meta.len() > self.cfg.max_artifact_bytes {
            return;
        }
        let Ok(bytes) = std::fs::read(path) else { return };
        let pk = path_key(pstr);
        let now = now_ms();
        let sha = sha256_hex(&bytes);
        // 同一文件内容短时间内重复触发（如网关结束时强制回扫）不重复挂载
        if let Some((last_sha, ts)) = self.store.output_sig(&pk) {
            if last_sha == sha && now - ts < 8000 {
                return;
            }
        }
        let pend_hit = self.lookup_pending(&pk, now);
        let pend = pend_hit.as_ref().map(|(_, p)| p);
        // 预览图可能先于 GLB 落盘：先把同一调用的模型文件处理掉，保证能挂上
        if let Some(p) = pend {
            if let Some(cid) = &p.call_id {
                if let Some(call) = self.store.call_get(cid) {
                    if call.models.is_empty() {
                        for o in &call.outputs {
                            let eo = analyze::ext_of(o);
                            if is_model_ext(&eo) {
                                let op = Path::new(o);
                                if op.is_file() {
                                    self.record_model_from_file(op, &eo, o);
                                }
                            }
                        }
                    }
                }
            }
        }
        let kind_str = if role == "preview" { "png" } else { "svg" };
        let art = self.store.save_artifact(&bytes, ext, kind_str, &analyze::file_name_of(pstr));
        let (caller_id, call_id, attach) = match pend {
            Some(p) => {
                let attach = p
                    .call_id
                    .as_deref()
                    .and_then(|cid| self.store.call_get(cid))
                    .and_then(|c| c.models.last().cloned())
                    .or_else(|| self.store.latest_model_for_caller(&p.caller_id).map(|m| m.id));
                (Some(p.caller_id.clone()), p.call_id.clone(), attach)
            }
            None => match self.store.latest_model_within(20_000) {
                Some(m) => (Some(m.caller_id.clone()), m.call_id.clone(), Some(m.id)),
                None => (None, None, None),
            },
        };
        self.store.record_artifact_event(caller_id.as_deref(), call_id.as_deref(), &art, role, attach.as_deref());
        self.store.note_output(&pk, &sha, now);
        self.consume_pending(&pk, pend_hit.map(|(uid, _)| uid));
    }

    pub fn record_script_from_file(&self, path: &Path, hint_call: Option<&CallRecord>) {
        let Ok(text) = std::fs::read_to_string(path) else { return };
        if text.len() > 512 * 1024 {
            return;
        }
        let pstr = path.to_string_lossy().to_string();
        let pk = path_key(&pstr);
        let sha = sha256_hex(text.as_bytes());
        {
            let mut sc = self.script_shas.lock();
            if sc.get(&pk) == Some(&sha) {
                return;
            }
            sc.insert(pk, sha);
        }
        let (caller_id, call_id) = if let Some(c) = hint_call {
            (c.caller_id.clone(), Some(c.id.clone()))
        } else {
            let dir_key = path
                .parent()
                .map(|d| path_key(&d.to_string_lossy()))
                .unwrap_or_default();
            match self.store.recent_call_for_dir(&dir_key, 60_000) {
                Some(c) => (c.caller_id, Some(c.id)),
                None => ("fs".to_string(), None),
            }
        };
        if caller_id == "fs" {
            self.store.ensure_caller("fs", "文件系统（未归属调用）", "fs", None, None);
        }
        self.store.record_script(&caller_id, call_id.as_deref(), Some(pstr), &text);
    }

    // ────────────────────────── 快照 ──────────────────────────

    pub fn state_json(&self) -> Value {
        let counters = self.store.counters();
        let calls: Vec<Value> = self
            .store
            .clone_calls()
            .iter()
            .rev()
            .take(200)
            .map(call_summary)
            .collect();
        json!({
            "monitor": {
                "version": VERSION,
                "started_ms": self.started_ms,
                "now_ms": now_ms(),
                "paused": self.is_paused(),
                "port": self.port.load(Ordering::Relaxed),
                "host": self.cfg.host,
                "ws_clients": self.ws_clients.load(Ordering::Relaxed),
                "data_dir": self.cfg.data_dir,
                "log_file": self.store.log_file_path(),
                "sculta_dir": self.cfg.sculta_dir,
                "sculta_exe": self.cfg.sculta_exe,
                "watch_roots": self.cfg.watch_roots,
                "poll_interval_ms": self.cfg.poll_interval_ms,
                "session_gap_ms": self.cfg.session_gap_ms,
            },
            "counters": counters,
            "callers": self.store.clone_callers(),
            "active_calls": self.store.active_calls().iter().map(call_summary).collect::<Vec<_>>(),
            "calls": calls,
            "models": self.store.clone_models(),
            "sessions": self.store.clone_sessions(),
            "recent_events": self.store.recent_events(200),
        })
    }
}

pub fn call_summary(c: &CallRecord) -> Value {
    let mut v = serde_json::to_value(c).unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.remove("stdout_tail");
        o.remove("stderr_tail");
        o.remove("stdin_text");
    }
    v
}