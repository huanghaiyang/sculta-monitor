//! 进程监控：高频轮询系统进程表，发现 sculta.exe / sculta-mcp.exe 的启动与退出。
//! Windows 下用 Toolhelp32 快照做轻量扫描（只取 pid + exe 名，每次不到 1ms，默认每 40ms 一轮），
//! 只有发现新的候选进程时才用 sysinfo 拉取命令行 / 工作目录 / 环境变量等详情，
//! 因此能以很低的开销捕获存活期很短的 sculta.exe；被动发现不依赖管理员权限。

use crate::analyze::{self, parse_cmdline};
use crate::caller::{derive_caller, ProcBrief};
use crate::engine::{Engine, NewCall};
use crate::model::ProcessInfo;
use crate::store::CallUpdate;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use sysinfo::{ProcessesToUpdate, ProcessRefreshKind, System, UpdateKind};

struct Known {
    start_time: u64,
    call_id: String,
}

pub fn spawn(engine: Arc<Engine>) {
    let _ = std::thread::Builder::new()
        .name("sculta-procmon".into())
        .spawn(move || run(engine));
}

fn brief_of(sys: &System, pid: sysinfo::Pid) -> Option<ProcBrief> {
    let p = sys.process(pid)?;
    Some(ProcBrief {
        name: p.name().to_string_lossy().to_string(),
        exe: p.exe().map(|e| e.to_string_lossy().to_string()).unwrap_or_default(),
        cmdline: p.cmd().iter().map(|c| c.to_string_lossy().to_string()).collect(),
    })
}

#[cfg(windows)]
mod th32 {
    use std::ffi::c_void;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> *mut c_void;
        fn Process32FirstW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    /// 轻量进程快照：返回 (pid, exe 文件名小写) 列表。只枚举名字，不打开进程句柄。
    pub fn snapshot() -> Vec<(u32, String)> {
        let mut out: Vec<(u32, String)> = Vec::with_capacity(512);
        unsafe {
            let snap = CreateToolhelp32Snapshot(0x0000_0002, 0); // TH32CS_SNAPPROCESS
            if snap.is_null() || snap as isize == -1 {
                return out;
            }
            let mut pe: ProcessEntry32W = std::mem::zeroed();
            pe.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
            if Process32FirstW(snap, &mut pe) != 0 {
                loop {
                    let len = pe.sz_exe_file.iter().position(|&c| c == 0).unwrap_or(pe.sz_exe_file.len());
                    if len > 0 {
                        out.push((pe.th32_process_id, String::from_utf16_lossy(&pe.sz_exe_file[..len]).to_ascii_lowercase()));
                    }
                    if Process32NextW(snap, &mut pe) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
        }
        out
    }
}

#[cfg(windows)]
fn scan_candidates(names_lower: &[String]) -> Vec<u32> {
    th32::snapshot()
        .into_iter()
        .filter(|(_, n)| names_lower.iter().any(|x| x == n))
        .map(|(pid, _)| pid)
        .collect()
}

/// 非 Windows 平台退化为 sysinfo 全量刷新
#[cfg(not(windows))]
fn scan_candidates(engine: &Engine, sys: &mut System) -> Vec<u32> {
    let base_kind = ProcessRefreshKind::new().with_exe(UpdateKind::OnlyIfNotSet);
    sys.refresh_processes_specifics(ProcessesToUpdate::All, base_kind);
    let sculta_key = analyze::path_key(&engine.cfg.sculta_dir.to_string_lossy());
    let sculta_prefix = format!("{sculta_key}\\");
    let mut out = Vec::new();
    for (pid, p) in sys.processes() {
        let exe = p.exe().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
        let name = p.name().to_string_lossy().to_string();
        let exe_key = analyze::path_key(&exe);
        let is_sculta = (!exe_key.is_empty() && (exe_key == sculta_key || exe_key.starts_with(&sculta_prefix)))
            || engine.cfg.exe_names.iter().any(|n| n.eq_ignore_ascii_case(&name));
        if is_sculta {
            out.push(pid.as_u32());
        }
    }
    out
}

fn run(engine: Arc<Engine>) {
    let mut sys = System::new();
    let mut known: HashMap<u32, Known> = HashMap::new();
    // 由本监控器自己的网关（run）/ MCP 代理（mcp）拉起的子进程：已有完整记录，跳过不做被动重复发现
    let mut ignored: HashSet<u32> = HashSet::new();
    let poll = Duration::from_millis(engine.cfg.poll_interval_ms.clamp(20, 5000));
    let detail_kind = ProcessRefreshKind::new()
        .with_exe(UpdateKind::Always)
        .with_cmd(UpdateKind::Always)
        .with_cwd(UpdateKind::Always)
        .with_environ(UpdateKind::Always);
    let parent_kind = ProcessRefreshKind::new().with_exe(UpdateKind::Always).with_cmd(UpdateKind::Always);
    let sculta_key = analyze::path_key(&engine.cfg.sculta_dir.to_string_lossy());
    let sculta_prefix = format!("{sculta_key}\\");
    let names_lower: Vec<String> = engine.cfg.exe_names.iter().map(|n| n.to_ascii_lowercase()).collect();
    #[cfg(windows)]
    engine.log_own(&format!(
        "procmon 启动 · poll={}ms · exe_names={:?} · 扫描=Toolhelp32 快照",
        poll.as_millis(),
        engine.cfg.exe_names
    ));
    #[cfg(not(windows))]
    engine.log_own(&format!("procmon 启动 · poll={}ms · exe_names={:?} · 扫描=sysinfo", poll.as_millis(), engine.cfg.exe_names));

    loop {
        if engine.shutdown.load(Ordering::Relaxed) {
            break;
        }
        if engine.is_paused() {
            std::thread::sleep(Duration::from_millis(120));
            continue;
        }

        // 1) 轻量快照：只筛出候选 pid（Windows：Toolhelp32 枚举名字，亚毫秒~毫秒级）
        #[cfg(windows)]
        let candidates = scan_candidates(&names_lower);
        #[cfg(not(windows))]
        let candidates = scan_candidates(&engine, &mut sys);
        let seen: HashSet<u32> = candidates.iter().copied().collect();

        // 2) 新出现的候选进程：才拉详情（命令行 / cwd / 环境变量）→ 确认 → 建立调用记录
        let new_pids: Vec<u32> = candidates
            .iter()
            .copied()
            .filter(|pid| !known.contains_key(pid) && !ignored.contains(pid))
            .collect();
        if !new_pids.is_empty() {
            let sp: Vec<sysinfo::Pid> = new_pids.iter().map(|p| sysinfo::Pid::from_u32(*p)).collect();
            sys.refresh_processes_specifics(ProcessesToUpdate::Some(&sp), detail_kind);
            // 父/祖父进程详情（用于调用者识别）
            let mut rel: Vec<sysinfo::Pid> = Vec::new();
            for pid in &sp {
                if let Some(p) = sys.process(*pid) {
                    if let Some(pp) = p.parent() {
                        rel.push(pp);
                        if let Some(gp) = sys.process(pp).and_then(|x| x.parent()) {
                            rel.push(gp);
                        }
                    }
                }
            }
            rel.sort_by_key(|p| p.as_u32());
            rel.dedup();
            if !rel.is_empty() {
                sys.refresh_processes_specifics(ProcessesToUpdate::Some(&rel), parent_kind);
            }
            for pid in sp {
                let Some(p) = sys.process(pid) else { continue };
                let start = p.start_time();
                // 同一 pid 已在跟踪且启动时间一致 → 已处理过；若 pid 被复用（start 变了）则走下面的替换逻辑
                if let Some(k) = known.get(&pid.as_u32()) {
                    if k.start_time == start {
                        continue;
                    }
                }
                let ppid = p.parent();
                let name = p.name().to_string_lossy().to_string();
                let exe = p.exe().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
                let exe_key = analyze::path_key(&exe);
                let is_sculta = (!exe_key.is_empty() && (exe_key == sculta_key || exe_key.starts_with(&sculta_prefix)))
                    || engine.cfg.exe_names.iter().any(|n| n.eq_ignore_ascii_case(&name));
                if !is_sculta {
                    continue;
                }
                let cmdline: Vec<String> = p.cmd().iter().map(|c| c.to_string_lossy().to_string()).collect();
                let cwd = p.cwd().map(|c| c.to_string_lossy().to_string());
                let mut journal_hints: Vec<String> = Vec::new();
                if name.to_lowercase().contains("sculta-mcp") {
                    for e in p.environ() {
                        let s = e.to_string_lossy();
                        if let Some(v) = s.strip_prefix("SCULTA_MCP_LOG=") {
                            journal_hints.push(v.trim_matches('"').to_string());
                        }
                    }
                }

                let parent_brief = ppid.and_then(|pp| brief_of(&sys, pp));
                // 父进程是本监控器自身的网关 / MCP 代理 → 跳过（网关已完整记录该次调用）
                let parent_brief = match parent_brief {
                    Some(pb) => {
                        let exe_tail = pb.exe.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
                        let name_l = pb.name.to_ascii_lowercase();
                        let is_self = exe_tail == "sculta-monitor.exe" || name_l == "sculta-monitor.exe" || name_l == "sculta-monitor";
                        let is_proxy_role = pb.cmdline.iter().any(|a| a == "run" || a == "mcp");
                        if is_self && is_proxy_role {
                            ignored.insert(pid.as_u32());
                            continue;
                        }
                        Some(pb)
                    }
                    None => None,
                };
                let gp_brief = ppid
                    .and_then(|pp| sys.process(pp))
                    .and_then(|x| x.parent())
                    .and_then(|gp| brief_of(&sys, gp));
                let info = parse_cmdline(&cmdline, cwd.as_deref());
                let (caller_id, label, kind) = derive_caller(parent_brief.as_ref(), gp_brief.as_ref(), &info.role);
                let caller_exe = parent_brief.as_ref().and_then(|b| if b.exe.is_empty() { None } else { Some(b.exe.clone()) });
                let caller = engine.store.ensure_caller(&caller_id, &label, &kind, caller_exe, None);

                // 旧 pid 复用：先结束旧调用
                if let Some(old) = known.remove(&pid.as_u32()) {
                    engine.finish(&old.call_id, CallUpdate::default());
                }

                // 记录 journal 归属提示（被动发现的 sculta-mcp 带 SCULTA_MCP_LOG 时）
                for j in &journal_hints {
                    engine.register_journal_hint(j, &caller.id, &caller.label, cwd.as_deref());
                }

                let proc_info = ProcessInfo {
                    pid: pid.as_u32(),
                    ppid: ppid.map(|x| x.as_u32()),
                    name: name.clone(),
                    exe: exe.clone(),
                    cmdline: cmdline.clone(),
                    cwd: cwd.clone(),
                };
                let call = engine.begin(NewCall {
                    source: "process".into(),
                    proc: Some(proc_info),
                    caller_id: caller.id.clone(),
                    caller_label: caller.label.clone(),
                    caller_kind: caller.kind.clone(),
                    subcommand: info.subcommand.clone(),
                    role: info.role.clone(),
                    inputs: info.inputs.clone(),
                    outputs: info.outputs.clone(),
                    cwd: cwd.clone(),
                    stdout_tail: None,
                    stderr_tail: None,
                    stdin_text: None,
                    captured: false,
                });
                known.insert(pid.as_u32(), Known { start_time: start, call_id: call.id });
            }
        }

        // 3) 已消失的进程：结束调用
        let gone: Vec<(u32, Known)> = known
            .iter()
            .filter(|(pid, _)| !seen.contains(pid))
            .map(|(pid, k)| (*pid, Known { start_time: k.start_time, call_id: k.call_id.clone() }))
            .collect();
        for (pid, k) in gone {
            known.remove(&pid);
            engine.finish(&k.call_id, CallUpdate::default());
        }
        ignored.retain(|pid| seen.contains(pid));

        std::thread::sleep(poll);
    }
}