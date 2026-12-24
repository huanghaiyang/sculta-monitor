//! 监控器配置：默认值 + 可选 `config.json` 覆盖。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub fn project_root() -> PathBuf {
    if let Ok(p) = std::env::var("SCULTA_MONITOR_HOME") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        for _ in 0..4 {
            if dir.join("web").exists() || dir.join("config.json").exists() || dir.join("Cargo.toml").exists() {
                return dir;
            }
            match dir.parent() {
                Some(p) => dir = p.to_path_buf(),
                None => break,
            }
        }
        if let Some(p) = exe.parent() {
            return p.to_path_buf();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Sculta 引擎所在目录（监控它下面的 exe）
    pub sculta_dir: PathBuf,
    pub sculta_exe: PathBuf,
    pub sculta_mcp_exe: PathBuf,
    /// 文件监控根目录（递归）
    pub watch_roots: Vec<PathBuf>,
    /// 进程轮询间隔
    pub poll_interval_ms: u64,
    /// 同一调用者超过该空闲间隔则切新会话
    pub session_gap_ms: i64,
    pub host: String,
    pub port: u16,
    /// 日志/产物目录
    pub data_dir: PathBuf,
    /// Vite 构建产物目录（Three.js 控制台）
    pub web_dir: PathBuf,
    /// 额外要 tail 的 sculta-mcp journal 目录（*.jsonl）
    pub mcp_journal_dirs: Vec<PathBuf>,
    pub max_artifact_bytes: u64,
    pub max_events_memory: usize,
    /// 按进程名兜底识别的 Sculta 可执行文件名（小写）
    pub exe_names: Vec<String>,
    /// 自动 watch 命令行中输出/输入文件所在目录
    pub auto_watch_output_dirs: bool,
    /// 文件写入后需要静默多久才认为稳定（毫秒）
    pub file_stable_ms: u64,
}

impl Default for Config {
    fn default() -> Self {
        let root = project_root();
        let data_dir = root.join("logs");
        let sculta_dir = PathBuf::from(r"D:\Sculta");
        Config {
            sculta_exe: sculta_dir.join("sculta.exe"),
            sculta_mcp_exe: sculta_dir.join("sculta-mcp.exe"),
            sculta_dir,
            watch_roots: vec![
                PathBuf::from(r"D:\sgames\sculta-plugin\workspace"),
                root.join("workspace"),
            ],
            poll_interval_ms: 40,
            session_gap_ms: 120_000,
            host: "127.0.0.1".to_string(),
            port: 47810,
            mcp_journal_dirs: vec![data_dir.join("mcp")],
            data_dir,
            web_dir: root.join("web").join("dist"),
            max_artifact_bytes: 64 * 1024 * 1024,
            max_events_memory: 30_000,
            exe_names: vec!["sculta.exe".to_string(), "sculta-mcp.exe".to_string()],
            auto_watch_output_dirs: true,
            file_stable_ms: 120,
        }
    }
}

impl Config {
    /// 依次尝试显式路径、`<root>/config.json`；不存在则用默认值。
    pub fn load(explicit: Option<&Path>) -> Config {
        let root = project_root();
        let path = explicit.map(|p| p.to_path_buf()).unwrap_or_else(|| root.join("config.json"));
        let mut cfg = if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(text) => match serde_json::from_str::<Config>(&text) {
                    Ok(mut c) => {
                        // 相对路径按 config.json 所在目录解析
                        let base = path.parent().unwrap_or(&root).to_path_buf();
                        let fix = |p: &mut PathBuf| {
                            if p.is_relative() {
                                *p = base.join(&*p);
                            }
                        };
                        fix(&mut c.sculta_dir);
                        fix(&mut c.sculta_exe);
                        fix(&mut c.sculta_mcp_exe);
                        fix(&mut c.data_dir);
                        fix(&mut c.web_dir);
                        for p in &mut c.watch_roots {
                            fix(p);
                        }
                        for p in &mut c.mcp_journal_dirs {
                            fix(p);
                        }
                        c
                    }
                    Err(e) => {
                        eprintln!("[sculta-monitor] config.json 解析失败，使用默认配置: {e}");
                        Config::default()
                    }
                },
                Err(e) => {
                    eprintln!("[sculta-monitor] 读取 config.json 失败，使用默认配置: {e}");
                    Config::default()
                }
            }
        } else {
            Config::default()
        };
        if cfg.sculta_exe.as_os_str().is_empty() {
            cfg.sculta_exe = cfg.sculta_dir.join("sculta.exe");
        }
        if cfg.sculta_mcp_exe.as_os_str().is_empty() {
            cfg.sculta_mcp_exe = cfg.sculta_dir.join("sculta-mcp.exe");
        }
        cfg
    }

    pub fn pending_gateway_file(&self) -> PathBuf {
        self.data_dir.join("pending-gateway.jsonl")
    }

    pub fn mcp_dir(&self) -> PathBuf {
        self.data_dir.join("mcp")
    }

    pub fn artifacts_dir(&self) -> PathBuf {
        self.data_dir.join("artifacts")
    }

    pub fn events_file_for(&self, date: &str) -> PathBuf {
        self.data_dir.join(format!("events-{date}.jsonl"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_sane() {
        let c = Config::default();
        assert_eq!(c.port, 47810);
        assert!(c.sculta_exe.ends_with("sculta.exe"));
        assert_eq!(c.host, "127.0.0.1");
    }
}