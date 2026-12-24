//! sculta-monitor：Sculta 软件调用与建模过程监控器
//! Rust + CPUI 桌面面板 + Three.js（Vite）实时 3D 控制台，支持多调用者 / 多监控端并发。

mod embed;
mod ui;

use clap::{Parser, Subcommand};
use cpui::{Appearance, BaseColor, Color, Options, Theme};
use sculta_watch::{gateway, report, server, Config, Engine};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "sculta-monitor",
    version,
    about = "Sculta 软件调用与建模过程监控器（Rust + CPUI + Three.js + Vite）",
    long_about = "监控 D:\\Sculta（sculta.exe / sculta-mcp.exe）的调用与建模过程：\n  · 被动发现进程调用 + 文件系统监控 + sculta-mcp journal 追踪（无需管理员权限）\n  · 网关 `run --` / MCP 代理 `mcp --` 可完整捕获 stdout/stderr/stdin/退出码\n  · 结构化日志 logs/events-YYYYMMDD.jsonl + GLB/PNG/SVG/脚本快照归档\n  · 实时 Three.js 3D 控制台（HTTP + WebSocket），支持多个监控端 / 多个调用者同时监控\n  · 桌面窗口用 CPUI（CPU 渲染的原生即时模式 UI，无 GPU 依赖）绘制监控面板"
)]
struct Cli {
    /// 配置文件路径（默认 <项目根>/config.json）
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// 启动桌面窗口（默认）：CPUI 原生面板 + 内嵌 WebView2 的 Three.js 控制台
    Ui,
    /// 无界面运行：仅采集与 HTTP/WS 服务（Ctrl+C 退出，适合后台常驻）
    Daemon {
        /// 启动后用默认浏览器打开控制台
        #[arg(long)]
        open: bool,
    },
    /// 网关：经监控器启动 sculta.exe，完整捕获 stdout/stderr/stdin/退出码并透传输出
    Run {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// MCP 代理：把 stdio 原样转发给 sculta-mcp.exe，同时开启 journal 记录
    Mcp {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// 导出监控报告（Markdown，或 --json）
    Export {
        /// 输出文件路径（默认打印到 stdout）
        #[arg(long)]
        out: Option<PathBuf>,
        /// 导出 JSON（完整状态快照）而不是 Markdown
        #[arg(long)]
        json: bool,
    },
    /// 查询正在运行的监控器状态
    Status,
    /// 用默认浏览器打开控制台
    Open,
}

pub fn open_in_browser(url: &str) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

/// 找到正在运行（响应 /api/health）的端口
fn find_running_port(cfg: &Config) -> Option<u16> {
    for off in 0..20u16 {
        let p = cfg.port.saturating_add(off);
        if gateway::probe_http_health(&cfg.host, p) {
            return Some(p);
        }
    }
    None
}

fn run_daemon(cfg: Config, open: bool) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async move {
        let engine = Engine::new(cfg.clone());
        engine.start();
        match server::serve(engine.clone()).await {
            Ok((port, _h)) => {
                let url = format!("http://{}:{}/", cfg.host, port);
                println!("Sculta Monitor 守护进程运行中: {url}");
                println!("日志目录: {}", cfg.data_dir.display());
                println!("事件日志: {}", engine.store.log_file_path().display());
                engine.log_own(&format!("守护进程启动: {url}"));
                if open {
                    open_in_browser(&url);
                }
                let _ = tokio::signal::ctrl_c().await;
                engine.shutdown.store(true, Ordering::Relaxed);
                engine.log_own("守护进程退出");
            }
            Err(e) => {
                eprintln!("HTTP 服务启动失败: {e}");
                std::process::exit(1);
            }
        }
    });
}

fn run_ui(cfg: Config) {
    let engine = Engine::new(cfg.clone());
    let engine_bg = engine.clone();
    // 后台线程：tokio runtime 运行采集线程 + HTTP/WS 服务
    std::thread::Builder::new()
        .name("sculta-runtime".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(async move {
                engine_bg.start();
                match server::serve(engine_bg.clone()).await {
                    Ok((port, _h)) => {
                        engine_bg.log_own(&format!("HTTP/WS 服务已启动: http://{}:{}/", engine_bg.cfg.host, port));
                        loop {
                            tokio::time::sleep(Duration::from_millis(300)).await;
                            if engine_bg.shutdown.load(Ordering::Relaxed) {
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("HTTP 服务启动失败: {e}");
                        engine_bg.log_own(&format!("HTTP 服务启动失败: {e}"));
                        engine_bg.shutdown.store(true, Ordering::Relaxed);
                    }
                }
            });
        })
        .expect("spawn runtime thread");

    // 等待 HTTP 就绪（拿到实际端口）
    let mut waited = 0u64;
    while engine.port.load(Ordering::Relaxed) == 0 && waited < 8000 {
        std::thread::sleep(Duration::from_millis(40));
        waited += 40;
    }
    let bound = engine.port.load(Ordering::Relaxed);
    let port = if bound == 0 { cfg.port } else { bound };
    let url = format!("http://{}:{}/", cfg.host, port);

    // CPUI：CPU 渲染的深色主题（无 GPU 上下文），窗口 1600×940 居中；
    // 左侧 580px 原生面板 + 右侧 1020px 内嵌 Three.js 控制台
    let dark = Theme::dark()
        .with_base_color(BaseColor::Slate)
        .with_accent(Color::hex(0x6fd3ff))
        .with_font_size(13.0)
        .with_radius(6.0);
    let options = Options::new("Sculta Monitor — 实时建模监控")
        .size(1600, 940)
        .min_size(1100, 620)
        .appearance(Appearance::Dark)
        .theme(dark)
        .centered();
    // 窗口标题栏 / 任务栏图标：与 exe 内嵌图标同一份 assets\icon.png（CPUI Options::icon → winit window_icon）
    let options = match cpui::Bitmap::from_png(include_bytes!("../../../assets/icon.png")) {
        Ok(icon) => options.icon(icon),
        Err(e) => {
            eprintln!("sculta-monitor: 应用图标解码失败（忽略）: {e}");
            options
        }
    };
    let app = ui::MonitorApp::new(engine.clone(), url);
    if let Err(e) = cpui::run(options, app) {
        eprintln!("CPUI 窗口启动失败: {e}");
        engine.log_own(&format!("CPUI 窗口启动失败: {e}"));
    }
    engine.shutdown.store(true, Ordering::Relaxed);
    engine.log_own("界面关闭，监控器退出");
}

fn main() {
    let cli = Cli::parse();
    let cfg = Config::load(cli.config.as_deref());
    match cli.cmd.unwrap_or(Cmd::Ui) {
        Cmd::Run { args } => {
            let code = gateway::run_gateway(&cfg, &cfg.sculta_exe, &args);
            std::process::exit(code);
        }
        Cmd::Mcp { args } => {
            let code = gateway::run_mcp_proxy(&cfg, &cfg.sculta_mcp_exe, &args);
            std::process::exit(code);
        }
        Cmd::Export { out, json } => {
            let engine = Engine::new(cfg);
            let content = if json {
                serde_json::to_string_pretty(&engine.state_json()).unwrap_or_default()
            } else {
                report::render_markdown(&engine.store)
            };
            match out {
                Some(p) => {
                    if let Some(d) = p.parent() {
                        if !d.as_os_str().is_empty() {
                            let _ = std::fs::create_dir_all(d);
                        }
                    }
                    match std::fs::write(&p, &content) {
                        Ok(()) => println!("已导出到 {}", p.display()),
                        Err(e) => {
                            eprintln!("写入失败: {e}");
                            std::process::exit(1);
                        }
                    }
                }
                None => print!("{content}"),
            }
        }
        Cmd::Status => match find_running_port(&cfg) {
            Some(port) => {
                println!("监控器运行中: http://{}:{}/", cfg.host, port);
                if let Some(body) = gateway::http_get_text(&cfg.host, port, "/api/health") {
                    println!("{body}");
                }
            }
            None => {
                println!(
                    "未发现运行中的监控器（已检查 {}..{}）",
                    cfg.port,
                    cfg.port.saturating_add(19)
                );
                std::process::exit(1);
            }
        },
        Cmd::Open => match find_running_port(&cfg) {
            Some(port) => {
                let url = format!("http://{}:{}/", cfg.host, port);
                println!("打开 {url}");
                open_in_browser(&url);
            }
            None => {
                eprintln!("监控器未运行：先执行 sculta-monitor（桌面界面）或 sculta-monitor daemon");
                std::process::exit(1);
            }
        },
        Cmd::Daemon { open } => run_daemon(cfg, open),
        Cmd::Ui => run_ui(cfg),
    }
}