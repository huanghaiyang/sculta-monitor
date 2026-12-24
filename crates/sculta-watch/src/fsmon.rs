//! 文件监控：notify 递归 watch + 防抖稳定判定。支持运行时动态追加 watch 目录（命令行里出现的输出目录）。
//! 自愈：被监控目录若被删除/重建（如清空 out 目录后重新生成），会自动重新挂载并回扫最近修改的文件补齐事件。

use crate::analyze::path_key;
use crate::engine::Engine;
use notify::{RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn should_ignore(engine: &Engine, p: &Path) -> bool {
    let s = p.to_string_lossy();
    let key = path_key(&s);
    let data_key = path_key(&engine.cfg.data_dir.to_string_lossy());
    if key == data_key || key.starts_with(&format!("{data_key}\\")) {
        return true;
    }
    let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if name.is_empty() || name.starts_with('.') || name.starts_with("~$") {
        return true;
    }
    name.ends_with(".tmp") || name.ends_with(".part") || name.ends_with('~') || name.ends_with(".swp")
}

/// 目录（重新）挂载后回扫最近修改过的文件，补救目录重建/断档期间丢失的文件事件。
fn rescan_recent(
    engine: &Engine,
    root: &Path,
    pending: &mut HashMap<PathBuf, (Instant, Instant, String)>,
    max_age: Duration,
) {
    let now = Instant::now();
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    let mut count = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.filter_map(|x| x.ok()) {
            count += 1;
            if count > 5000 {
                return;
            }
            let p = e.path();
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() {
                if depth < 2 && !should_ignore(engine, &p) {
                    stack.push((p, depth + 1));
                }
                continue;
            }
            if !md.is_file() || should_ignore(engine, &p) {
                continue;
            }
            let recent = md
                .modified()
                .ok()
                .and_then(|m| m.elapsed().ok())
                .map(|age| age <= max_age)
                .unwrap_or(false);
            if recent {
                pending.entry(p.clone()).or_insert((now, now, "modify".to_string()));
                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                engine.log_own(&format!("回扫补录 {} · {} 字节", name, md.len()));
            }
        }
    }
}

/// 目录身份戳（卷序列号 + 文件索引）：目录被删除后同路径重建时文件索引会变化，
/// 用来发现「watch 句柄还挂着、但实际已指向旧目录」的失效监控。
#[cfg(windows)]
pub type DirStamp = (u32, u64);

#[cfg(not(windows))]
pub type DirStamp = (u32, u64);

#[cfg(windows)]
fn dir_stamp(path: &Path) -> Option<DirStamp> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    #[repr(C)]
    struct ByHandleFileInformation {
        dw_file_attributes: u32,
        ft_creation_time: [u32; 2],
        ft_last_access_time: [u32; 2],
        ft_last_write_time: [u32; 2],
        dw_volume_serial_number: u32,
        n_file_size_high: u32,
        n_file_size_low: u32,
        n_number_of_links: u32,
        n_file_index_high: u32,
        n_file_index_low: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *mut c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: *mut c_void,
        ) -> *mut c_void;
        fn GetFileInformationByHandle(h_file: *mut c_void, lp_file_information: *mut ByHandleFileInformation) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }
    let mut w: Vec<u16> = path.as_os_str().encode_wide().collect();
    w.push(0);
    unsafe {
        // 不索取读写权限（access=0），共享读/写/删除；FILE_FLAG_BACKUP_SEMANTICS 才能打开目录句柄
        let h = CreateFileW(
            w.as_ptr(),
            0,
            0x7,
            std::ptr::null_mut(),
            3, // OPEN_EXISTING
            0x0200_0000,
            std::ptr::null_mut(),
        );
        if h.is_null() || h as isize == -1 {
            return None;
        }
        let mut info: ByHandleFileInformation = std::mem::zeroed();
        let ok = GetFileInformationByHandle(h, &mut info);
        CloseHandle(h);
        if ok == 0 || info.dw_file_attributes & 0x10 == 0 {
            // 非目录
            return None;
        }
        Some((
            info.dw_volume_serial_number,
            ((info.n_file_index_high as u64) << 32) | info.n_file_index_low as u64,
        ))
    }
}

#[cfg(not(windows))]
fn dir_stamp(path: &Path) -> Option<DirStamp> {
    use std::os::unix::fs::MetadataExt;
    let md = std::fs::metadata(path).ok()?;
    if !md.is_dir() {
        return None;
    }
    Some((0, md.ino()))
}

pub fn spawn(engine: Arc<Engine>) -> Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel::<notify::Result<notify::Event>>();
    let mut watcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    })
    .map_err(|e| format!("创建 watcher 失败: {e}"))?;

    // key → (目录, 目录身份戳)：当前已成功挂载；尚未存在或等待重建的目录放 pending_dirs，每 500ms 重试一次
    let mut watched: HashMap<String, (PathBuf, DirStamp)> = HashMap::new();
    let mut pending_dirs: HashMap<String, PathBuf> = HashMap::new();
    for root in &engine.cfg.watch_roots {
        let key = path_key(&root.to_string_lossy());
        if let Some(stamp) = dir_stamp(root) {
            match watcher.watch(root, RecursiveMode::Recursive) {
                Ok(()) => {
                    watched.insert(key, (root.clone(), stamp));
                    engine.log_own(&format!("watch {}", root.display()));
                }
                Err(e) => {
                    engine.log_own(&format!("watch {} 失败: {e}", root.display()));
                    pending_dirs.insert(key, root.clone());
                }
            }
        } else {
            engine.log_own(&format!("watch root 不存在，等待创建后自动挂载: {}", root.display()));
            pending_dirs.insert(key, root.clone());
        }
    }
    let (add_tx, add_rx) = std::sync::mpsc::channel::<PathBuf>();
    engine.set_watch_sender(add_tx);

    let eng_for_thread = engine.clone();
    std::thread::Builder::new()
        .name("sculta-fsmon".into())
        .spawn(move || {
            let mut keep = watcher; // watcher 必须存活在线程里
            let stable = Duration::from_millis(eng_for_thread.cfg.file_stable_ms.clamp(30, 2000));
            // path → (first_seen, last_seen, op)
            let mut pending: HashMap<PathBuf, (Instant, Instant, String)> = HashMap::new();
            // 已稳定落盘、但尚未出现 pending 归属登记的产出文件（等待 MCP journal 等稍后到达的归属信息）
            let mut deferred: HashMap<PathBuf, (String, Instant)> = HashMap::new();
            let defer_max = Duration::from_millis(1500);
            let mut last_expire = Instant::now();
            let mut last_health = Instant::now();
            loop {
                if eng_for_thread.shutdown.load(Ordering::Relaxed) {
                    break;
                }
                while let Ok(dir) = add_rx.try_recv() {
                    let key = path_key(&dir.to_string_lossy());
                    let Some(stamp) = dir_stamp(&dir) else {
                        pending_dirs.insert(key, dir);
                        continue;
                    };
                    // 已在监控且目录身份未变 → 跳过；身份变了（被删后重建）→ 重挂并回扫
                    if watched.get(&key).map(|(_, s)| *s == stamp).unwrap_or(false) {
                        pending_dirs.remove(&key);
                        continue;
                    }
                    let was = watched.contains_key(&key);
                    let _ = keep.unwatch(&dir);
                    match keep.watch(&dir, RecursiveMode::Recursive) {
                        Ok(()) => {
                            watched.insert(key.clone(), (dir.clone(), stamp));
                            pending_dirs.remove(&key);
                            if was {
                                eng_for_thread.log_own(&format!("目录已重建，重新 watch {} · 回扫最近 20s 文件", dir.display()));
                                rescan_recent(&eng_for_thread, &dir, &mut pending, Duration::from_secs(20));
                            } else {
                                eng_for_thread.log_own(&format!("动态 watch {}", dir.display()));
                            }
                        }
                        Err(e) => {
                            eng_for_thread.log_own(&format!("动态 watch {} 失败，稍后重试: {e}", dir.display()));
                            pending_dirs.insert(key, dir);
                        }
                    }
                }
                match rx.recv_timeout(Duration::from_millis(40)) {
                    Ok(Ok(ev)) => {
                        let op = match ev.kind {
                            notify::EventKind::Remove(_) => "remove",
                            notify::EventKind::Create(_) => "create",
                            _ => "modify",
                        };
                        for p in ev.paths {
                            if should_ignore(&eng_for_thread, &p) {
                                continue;
                            }
                            let now = Instant::now();
                            let e = pending.entry(p).or_insert((now, now, op.to_string()));
                            e.1 = now;
                            e.2 = op.to_string();
                        }
                    }
                    Ok(Err(e)) => eng_for_thread.log_own(&format!("notify 错误: {e}")),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
                let now = Instant::now();
                // 目录健康检查（每 500ms）：已挂载目录消失 → 移出并等重建；等待中的目录出现 → 重新挂载 + 回扫补录
                if last_health.elapsed() >= Duration::from_millis(500) {
                    last_health = now;
                    // 已挂载目录消失或身份戳变化（同路径被删后重建）→ 移出并等重建/重挂
                    let lost: Vec<(String, PathBuf)> = watched
                        .iter()
                        .filter(|(_, (d, stamp))| dir_stamp(d).map(|s| s != *stamp).unwrap_or(true))
                        .map(|(k, (d, _))| (k.clone(), d.clone()))
                        .collect();
                    for (k, d) in lost {
                        watched.remove(&k);
                        let _ = keep.unwatch(&d);
                        eng_for_thread.log_own(&format!("watch 目录失效（被删除或重建），稍后自动重挂: {}", d.display()));
                        pending_dirs.insert(k, d);
                    }
                    let ready: Vec<(String, PathBuf, DirStamp)> = pending_dirs
                        .iter()
                        .filter_map(|(k, d)| dir_stamp(d).map(|s| (k.clone(), d.clone(), s)))
                        .collect();
                    for (k, d, stamp) in ready {
                        pending_dirs.remove(&k);
                        let _ = keep.unwatch(&d);
                        match keep.watch(&d, RecursiveMode::Recursive) {
                            Ok(()) => {
                                watched.insert(k, (d.clone(), stamp));
                                eng_for_thread.log_own(&format!("（重新）挂载 watch {} · 回扫最近 20s 文件", d.display()));
                                rescan_recent(&eng_for_thread, &d, &mut pending, Duration::from_secs(20));
                            }
                            Err(e) => {
                                eng_for_thread.log_own(&format!("（重新）挂载 watch {} 失败，继续重试: {e}", d.display()));
                                pending_dirs.insert(k, d);
                            }
                        }
                    }
                }

                let mut ready: Vec<(PathBuf, String)> = Vec::new();
                pending.retain(|p, (first, last, op)| {
                    let quiet = now.duration_since(*last) >= stable;
                    let too_long = now.duration_since(*first) >= Duration::from_millis(3000);
                    if quiet || too_long {
                        ready.push((p.clone(), op.clone()));
                        false
                    } else {
                        true
                    }
                });
                for (p, op) in ready {
                    if op != "remove" {
                        match std::fs::metadata(&p) {
                            Ok(m) if m.is_dir() => continue,
                            Ok(_) => {}
                            Err(_) => continue,
                        }
                    }
                    // 模型/预览/蓝图：若此刻还没有归属登记，先压 1.5s 等归属（如 MCP journal 的轮询滞后），
                    // 期间一旦出现 pending 就立刻处理；超时后仍按原样处理（回退到目录最近调用）
                    if op != "remove" && eng_for_thread.wants_pending_output(&p) && !eng_for_thread.has_pending_output(&p) {
                        deferred.entry(p).or_insert((op, Instant::now()));
                        continue;
                    }
                    eng_for_thread.handle_fs_event(&p, &op);
                }
                // 复核被暂缓的文件
                let dnow = Instant::now();
                let mut to_handle: Vec<(PathBuf, String)> = Vec::new();
                deferred.retain(|p, (op, since)| {
                    if eng_for_thread.has_pending_output(p) || dnow.duration_since(*since) >= defer_max {
                        to_handle.push((p.clone(), op.clone()));
                        false
                    } else {
                        true
                    }
                });
                for (p, op) in to_handle {
                    eng_for_thread.handle_fs_event(&p, &op);
                }
                if last_expire.elapsed() >= Duration::from_millis(1000) {
                    eng_for_thread.expire_pending();
                    last_expire = Instant::now();
                }
            }
        })
        .map_err(|e| format!("启动 fsmon 线程失败: {e}"))?;
    Ok(())
}