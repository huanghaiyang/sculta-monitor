//! 网关与 MCP 代理：
//! - `sculta-monitor run -- <sculta 参数…>`：完整捕获 stdout/stderr/stdin/退出码/耗时，透传给调用方
//! - `sculta-monitor mcp -- <sculta-mcp 参数…>`：stdin/stdout 原样转发，设置 SCULTA_MCP_LOG，写会话 meta
//! - 服务不可达时写入 logs/pending-gateway.jsonl，由监控器后台补齐

use crate::analyze::parse_cmdline;
use crate::caller::{derive_caller, ProcBrief};
use crate::engine::Engine;
use crate::model::{now_ms, GatewayPayload};
use serde_json::{json, Value};
use std::io::{IsTerminal, Read, Write};
use std::net::ToSocketAddrs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ───────────────────────────── HTTP 小客户端 ─────────────────────────────

pub fn http_post_json(host: &str, port: u16, path: &str, body: &[u8]) -> bool {
    let Ok(addrs) = (host, port).to_socket_addrs() else { return false };
    let Some(sa) = addrs.into_iter().next() else { return false };
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&sa, Duration::from_millis(500)) else {
        return false;
    };
    let _ = s.set_write_timeout(Some(Duration::from_millis(3000)));
    let _ = s.set_read_timeout(Some(Duration::from_millis(5000)));
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    if s.write_all(head.as_bytes()).is_err() {
        return false;
    }
    if s.write_all(body).is_err() {
        return false;
    }
    let mut buf = [0u8; 32];
    let n = s.read(&mut buf).unwrap_or(0);
    let resp = String::from_utf8_lossy(&buf[..n]);
    resp.starts_with("HTTP/1.1 200") || resp.starts_with("HTTP/1.0 200")
}

fn queue_pending(cfg: &crate::config::Config, p: &GatewayPayload) {
    let path = cfg.pending_gateway_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        if let Ok(line) = serde_json::to_string(p) {
            let _ = f.write_all(line.as_bytes());
            let _ = f.write_all(b"\n");
        }
    }
}

fn deliver(cfg: &crate::config::Config, p: &GatewayPayload) -> bool {
    let ok = serde_json::to_vec(p)
        .map(|b| http_post_json(&cfg.host, cfg.port, "/api/gateway", &b))
        .unwrap_or(false);
    if !ok {
        queue_pending(cfg, p);
    }
    ok
}

/// 后台补齐 pending-gateway.jsonl（网关在监控器没开时写下的记录）
pub fn spawn_pending_tail(engine: Arc<Engine>) {
    let _ = std::thread::Builder::new()
        .name("sculta-gw-pending".into())
        .spawn(move || loop {
            if engine.shutdown.load(Ordering::Relaxed) {
                break;
            }
            let p = engine.cfg.pending_gateway_file();
            if let Ok(md) = std::fs::metadata(&p) {
                if md.is_file() && md.len() > 0 {
                    let tmp = p.with_extension("ingesting");
                    if std::fs::rename(&p, &tmp).is_ok() {
                        if let Ok(text) = std::fs::read_to_string(&tmp) {
                            for line in text.lines() {
                                let t = line.trim();
                                if t.is_empty() {
                                    continue;
                                }
                                if let Ok(payload) = serde_json::from_str::<GatewayPayload>(t) {
                                    engine.log_own(&format!("补齐网关记录 {} ({})", payload.gw_id, payload.phase));
                                    engine.ingest_gateway(payload);
                                }
                            }
                        }
                        let _ = std::fs::remove_file(&tmp);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(350));
        });
}

// ───────────────────────────── 调用者身份 ─────────────────────────────

fn parent_chain() -> (Option<ProcBrief>, Option<ProcBrief>) {
    use sysinfo::{ProcessesToUpdate, ProcessRefreshKind, System, UpdateKind};
    let mut sys = System::new();
    let Ok(me) = sysinfo::get_current_pid() else { return (None, None) };
    let kind = ProcessRefreshKind::new()
        .with_exe(UpdateKind::Always)
        .with_cmd(UpdateKind::Always);
    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[me]), kind);
    let Some(pp) = sys.process(me).and_then(|p| p.parent()) else {
        return (None, None);
    };
    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[pp]), kind);
    let gp_pid = sys.process(pp).and_then(|p| p.parent());
    if let Some(g) = gp_pid {
        sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[g]), kind);
    }
    let brief = |pid: sysinfo::Pid| -> Option<ProcBrief> {
        let p = sys.process(pid)?;
        Some(ProcBrief {
            name: p.name().to_string_lossy().to_string(),
            exe: p.exe().map(|e| e.to_string_lossy().to_string()).unwrap_or_default(),
            cmdline: p.cmd().iter().map(|c| c.to_string_lossy().to_string()).collect(),
        })
    };
    (brief(pp), gp_pid.and_then(brief))
}

fn gateway_identity() -> (Option<String>, String, String) {
    if let Ok(name) = std::env::var("SCULTA_MONITOR_CALLER") {
        let name = name.trim().to_string();
        if !name.is_empty() {
            let h = &crate::store::sha256_hex(name.as_bytes())[..6];
            return (Some(format!("env:{h}")), name, "cli".into());
        }
    }
    let (parent, gp) = parent_chain();
    let (id, label, kind) = derive_caller(parent.as_ref(), gp.as_ref(), "cli");
    (Some(id), label, kind)
}

// ───────────────────────────── run 网关 ─────────────────────────────

fn capture_pipe<R: Read>(pipe: Option<R>, to_stdout: bool) -> Vec<u8> {
    let mut all: Vec<u8> = Vec::new();
    let Some(mut p) = pipe else { return all };
    let mut buf = [0u8; 8192];
    loop {
        match p.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if to_stdout {
                    let _ = std::io::stdout().write_all(&buf[..n]);
                    let _ = std::io::stdout().flush();
                } else {
                    let _ = std::io::stderr().write_all(&buf[..n]);
                    let _ = std::io::stderr().flush();
                }
                all.extend_from_slice(&buf[..n]);
                if all.len() > 512 * 1024 {
                    let cut = all.len() - 256 * 1024;
                    all.drain(..cut);
                }
            }
            Err(_) => break,
        }
    }
    all
}

pub fn run_gateway(cfg: &crate::config::Config, sculta_exe: &Path, args: &[String]) -> i32 {
    let cwd = std::env::current_dir().ok().map(|p| p.to_string_lossy().to_string());
    let exe_str = sculta_exe.to_string_lossy().to_string();
    let mut cmdline = vec![exe_str.clone()];
    cmdline.extend(args.iter().cloned());
    let info = parse_cmdline(&cmdline, cwd.as_deref());
    let (caller_id, caller_label, caller_kind) = gateway_identity();
    let gw_id = format!("gw-{}-{}", std::process::id(), now_ms());

    let stdin_is_tty = std::io::stdin().is_terminal();
    let mut stdin_bytes: Vec<u8> = Vec::new();
    if !stdin_is_tty {
        // 异步读 stdin：首个数据块最多等 1.2s（管道对端从不写入时按空 stdin 处理，避免网关卡死），
        // 之后块间空闲超过 1.5s 或 EOF 即结束收集
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin();
            let mut total = 0usize;
            loop {
                let mut buf = [0u8; 8192];
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => {
                        total += k;
                        if tx.send(buf[..k].to_vec()).is_err() {
                            break;
                        }
                        if total >= 8 * 1024 * 1024 {
                            break;
                        }
                    }
                }
            }
        });
        if let Ok(first) = rx.recv_timeout(std::time::Duration::from_millis(1200)) {
            stdin_bytes.extend_from_slice(&first);
            while let Ok(c) = rx.recv_timeout(std::time::Duration::from_millis(1500)) {
                stdin_bytes.extend_from_slice(&c);
            }
        }
    }
    let stdin_text: Option<String> = if stdin_is_tty || stdin_bytes.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&stdin_bytes).to_string())
    };

    let t0 = Instant::now();
    let mut cmd = Command::new(sculta_exe);
    cmd.args(args);
    if let Some(c) = &cwd {
        cmd.current_dir(c);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_is_tty {
        cmd.stdin(Stdio::inherit());
    } else {
        cmd.stdin(Stdio::piped());
    }
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("sculta-monitor: 无法启动 {}: {e}", sculta_exe.display());
            return 1;
        }
    };
    let pid = child.id();

    let start = GatewayPayload {
        gw_id: gw_id.clone(),
        phase: "start".into(),
        ts_ms: now_ms(),
        caller_id: caller_id.clone(),
        caller_label: caller_label.clone(),
        caller_kind: caller_kind.clone(),
        exe: exe_str.clone(),
        pid,
        ppid: Some(std::process::id()),
        cmdline: cmdline.clone(),
        cwd: cwd.clone(),
        subcommand: info.subcommand.clone(),
        inputs: info.inputs.clone(),
        outputs: info.outputs.iter().map(|o| o.path.clone()).collect(),
        stdin_text: stdin_text.as_ref().map(|t| t.chars().take(12000).collect()),
        ..Default::default()
    };
    deliver(cfg, &start);

    if let Some(mut ci) = child.stdin.take() {
        let data = stdin_bytes.clone();
        std::thread::spawn(move || {
            let _ = ci.write_all(&data);
            let _ = ci.flush();
        });
    }
    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();
    let h_out = std::thread::spawn(move || capture_pipe(out_pipe, true));
    let h_err = std::thread::spawn(move || capture_pipe(err_pipe, false));
    let status = child.wait();
    let out_buf = h_out.join().unwrap_or_default();
    let err_buf = h_err.join().unwrap_or_default();
    let code = status.map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
    let duration = t0.elapsed().as_millis() as i64;

    let mut finish = start.clone();
    finish.phase = "finish".into();
    finish.ts_ms = now_ms();
    finish.stdout = Some(String::from_utf8_lossy(&out_buf).to_string());
    finish.stderr = Some(String::from_utf8_lossy(&err_buf).to_string());
    finish.exit_code = Some(code);
    finish.duration_ms = Some(duration);
    deliver(cfg, &finish);
    code
}

// ───────────────────────────── mcp 代理 ─────────────────────────────

fn extract_client_name(line: &str) -> Option<String> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v.get("method").and_then(|m| m.as_str()) == Some("initialize") {
        return v
            .pointer("/params/clientInfo/name")
            .and_then(|n| n.as_str())
            .map(|s| s.to_string());
    }
    None
}

pub fn run_mcp_proxy(cfg: &crate::config::Config, mcp_exe: &Path, args: &[String]) -> i32 {
    let cwd = std::env::current_dir().ok().map(|p| p.to_string_lossy().to_string());
    let started = now_ms();
    let instance = format!("mcp-{}-{}", std::process::id(), started);
    let mcp_dir = cfg.mcp_dir();
    let _ = std::fs::create_dir_all(&mcp_dir);
    let journal = mcp_dir.join(format!("{instance}.jsonl"));
    let meta_path = mcp_dir.join(format!("{instance}.meta.json"));
    let exe_str = mcp_exe.to_string_lossy().to_string();
    // SCULTA_MONITOR_CALLER 显式指定调用者身份（与 run 网关一致）；未设置时每个会话自身就是一个调用者
    let mut caller_id = format!("mcp:{instance}");
    let mut caller_label = "sculta-mcp 会话".to_string();
    let mut caller_kind = "mcp".to_string();
    if let Ok(name) = std::env::var("SCULTA_MONITOR_CALLER") {
        let name = name.trim().to_string();
        if !name.is_empty() {
            let h = &crate::store::sha256_hex(name.as_bytes())[..6];
            caller_id = format!("env:{h}");
            caller_label = name;
            caller_kind = "mcp".into();
        }
    }

    let mut cmd = Command::new(mcp_exe);
    cmd.args(args);
    if let Some(c) = &cwd {
        cmd.current_dir(c);
        cmd.env("SCULTA_MCP_ROOT", c);
    }
    cmd.env("SCULTA_MCP_LOG", journal.to_string_lossy().to_string());
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("sculta-monitor mcp: 无法启动 {}: {e}", mcp_exe.display());
            return 1;
        }
    };
    let child_pid = child.id();

    let mut meta = json!({
        "instance": instance,
        "pid": child_pid,
        "started_ms": started,
        "cwd": cwd,
        "caller_id": caller_id,
        "caller_label": caller_label,
        "client_name": null,
        "journal": journal.to_string_lossy(),
    });
    let _ = std::fs::write(&meta_path, serde_json::to_string_pretty(&meta).unwrap_or_default());

    let payload = GatewayPayload {
        phase: "mcp_instance".into(),
        ts_ms: started,
        caller_id: Some(caller_id.clone()),
        caller_label: caller_label.clone(),
        caller_kind: caller_kind.clone(),
        exe: exe_str.clone(),
        pid: child_pid,
        cwd: cwd.clone(),
        client_name: None,
        journal: Some(journal.to_string_lossy().to_string()),
        instance: Some(instance.clone()),
        ..Default::default()
    };
    deliver(cfg, &payload);

    // stdin → 子进程（顺带抓 clientInfo.name）
    let child_stdin = child.stdin.take();
    if let Some(mut ci) = child_stdin {
        let cfg2 = cfg.clone();
        let meta_path2 = meta_path.clone();
        let mut meta2 = meta.clone();
        let mut payload2 = payload.clone();
        std::thread::spawn(move || {
            let mut reader = std::io::stdin();
            let mut buf = [0u8; 8192];
            let mut acc: Vec<u8> = Vec::new();
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        if ci.write_all(chunk).is_err() {
                            break;
                        }
                        let _ = ci.flush();
                        acc.extend_from_slice(chunk);
                        while let Some(pos) = acc.iter().position(|b| *b == b'\n') {
                            let line: Vec<u8> = acc.drain(..=pos).collect();
                            let s = String::from_utf8_lossy(&line);
                            if let Some(name) = extract_client_name(s.trim()) {
                                meta2["client_name"] = json!(name);
                                let _ = std::fs::write(&meta_path2, serde_json::to_string_pretty(&meta2).unwrap_or_default());
                                payload2.phase = "mcp_instance".into();
                                payload2.client_name = Some(name);
                                deliver(&cfg2, &payload2);
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = ci.flush();
        });
    }
    // 子进程 stdout → 我们的 stdout（原样转发）
    let child_stdout = child.stdout.take();
    if let Some(mut co) = child_stdout {
        std::thread::spawn(move || {
            let mut so = std::io::stdout();
            let mut buf = [0u8; 16384];
            loop {
                match co.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let _ = so.write_all(&buf[..n]);
                        let _ = so.flush();
                    }
                    Err(_) => break,
                }
            }
        });
    }
    let status = child.wait();
    let code = status.map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
    meta["finished_ms"] = json!(now_ms());
    meta["exit_code"] = json!(code);
    let _ = std::fs::write(&meta_path, serde_json::to_string_pretty(&meta).unwrap_or_default());
    // 给一点时间让 stdout 线程收尾
    std::thread::sleep(Duration::from_millis(30));
    code
}

/// 供 CLI 展示：读取当前 monitor 运行状态（不依赖 HTTP）
pub fn probe_http_health(host: &str, port: u16) -> bool {
    http_get_text(host, port, "/api/health").is_some()
}

/// 极简 HTTP GET：返回响应体（仅 200 时返回 Some）
pub fn http_get_text(host: &str, port: u16, path: &str) -> Option<String> {
    let addrs = (host, port).to_socket_addrs().ok()?;
    let sa = addrs.into_iter().next()?;
    let mut s = std::net::TcpStream::connect_timeout(&sa, Duration::from_millis(300)).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(2000)));
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).ok()?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    if !text.starts_with("HTTP/1.1 200") && !text.starts_with("HTTP/1.0 200") {
        return None;
    }
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    Some(body)
}