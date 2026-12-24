//! GPUI 桌面主界面：左侧原生事件/调用面板（实时刷新），右侧内嵌 WebView2 显示 Three.js 建模控制台。

use crate::embed::{self, WebEmbed};
use gpui::prelude::*;
use gpui::{
    canvas, div, px, rgb, uniform_list, AnyElement, ClickEvent, Context, FontWeight, SharedString, Task, Window,
};
use sculta_watch::analyze::file_name_of;
use sculta_watch::{fmt_hms, kind, CallRecord, Counters, Engine, Event, ModelVersion};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

// ── 配色 ──
const C_BG: u32 = 0x0b0f14;
const C_PANEL: u32 = 0x0e141b;
const C_TOPBAR: u32 = 0x101821;
const C_LINE: u32 = 0x1c2733;
const C_ROW_A: u32 = 0x0d141b;
const C_ROW_B: u32 = 0x0e161f;
const C_SEL: u32 = 0x10222f;
const C_TEXT: u32 = 0xd7e0ea;
const C_MUTED: u32 = 0x7c8b9c;
const C_ACCENT: u32 = 0x6fd3ff;
const C_GOOD: u32 = 0x3ddc97;
const C_WARN: u32 = 0xffb454;
const C_BAD: u32 = 0xff6b6b;
const C_GOLD: u32 = 0xffd166;
const C_VIOLET: u32 = 0xb388ff;

#[derive(Clone)]
enum DetailItem {
    Event(Event),
    Call(CallRecord),
}

fn detail_key(d: &DetailItem) -> String {
    match d {
        DetailItem::Event(e) => format!("e{}", e.seq),
        DetailItem::Call(c) => format!("c{}", c.id),
    }
}

#[derive(Clone)]
struct RowView {
    time: SharedString,
    badge: SharedString,
    badge_color: u32,
    title: SharedString,
    subtitle: SharedString,
    stripe: bool,
    detail: DetailItem,
}

fn kind_color(k: &str, ok: Option<bool>) -> u32 {
    match k {
        kind::CALL_STARTED => 0x4cc9f0,
        kind::CALL_FINISHED => {
            if ok == Some(false) {
                C_BAD
            } else {
                C_GOOD
            }
        }
        kind::MODEL_VERSION => C_GOLD,
        kind::ARTIFACT => C_VIOLET,
        kind::SCRIPT_SNAPSHOT => 0x7bd389,
        kind::MCP_CALL => 0x64b5f6,
        kind::MCP_INSTANCE => 0x90caf9,
        kind::MONITOR_STARTED | kind::MONITOR_STOPPED => 0xe9c46a,
        kind::FILE_CHANGED | kind::ENGINE_FILE => 0x6c7a89,
        _ => 0x9fb2c6,
    }
}

fn clip(s: &str, n: usize) -> String {
    let mut out: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        out.push('…');
    }
    out.replace('\r', "").replace('\n', " ⏎ ")
}

fn tail_lines(s: &str, n: usize, max_chars: usize) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    lines[start..]
        .iter()
        .map(|l| clip(l.trim_end(), max_chars))
        .collect::<Vec<_>>()
        .join("\n")
}

fn fmt_bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.2} MB", n as f64 / 1024.0 / 1024.0)
    }
}

fn fmt_size(sz: &Option<[f64; 3]>) -> String {
    match sz {
        Some(s) => format!("{} × {} × {}", fmt_num(s[0]), fmt_num(s[1]), fmt_num(s[2])),
        None => "—".into(),
    }
}

fn fmt_num(v: f64) -> String {
    if v.abs() >= 1000.0 {
        format!("{v:.0}")
    } else {
        let s = format!("{v:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// 汇总各部件指标：(总体积, 是否全水密, 非流形边总数, 每部件摘要行)
fn agg_metrics(m: &ModelVersion) -> (Option<f64>, Option<bool>, Option<usize>, Vec<String>) {
    let mut volume: Option<f64> = None;
    let mut any_wt = false;
    let mut all_wt = true;
    let mut nonman = 0usize;
    let mut parts: Vec<String> = Vec::new();
    if let Some(mm) = &m.metrics {
        for (name, p) in &mm.parts {
            let wt = match p.watertight {
                Some(true) => " 水密✓",
                Some(false) => " 非水密✗",
                None => "",
            };
            parts.push(format!(
                "{}: V{} F{} 体积 {}{}",
                name,
                p.verts.map(|x| x.to_string()).unwrap_or_else(|| "-".into()),
                p.faces.map(|x| x.to_string()).unwrap_or_else(|| "-".into()),
                p.volume.map(|x| format!("{x:.3}")).unwrap_or_else(|| "-".into()),
                wt
            ));
            if let Some(v) = p.volume {
                volume = Some(volume.unwrap_or(0.0) + v);
            }
            if let Some(w) = p.watertight {
                any_wt = true;
                if !w {
                    all_wt = false;
                }
            }
            if let Some(n) = p.non_manifold_edges {
                nonman += n as usize;
            }
        }
    }
    (
        volume,
        if any_wt { Some(all_wt) } else { None },
        if nonman > 0 { Some(nonman) } else { None },
        parts,
    )
}

// ── 文本小块 ──

fn t_xs(s: impl Into<SharedString>, color: u32) -> AnyElement {
    div().text_xs().text_color(rgb(color)).child(s.into()).into_any_element()
}

fn mono_xs(s: impl Into<SharedString>, color: u32) -> AnyElement {
    div().font_family("Consolas").text_xs().text_color(rgb(color)).child(s.into()).into_any_element()
}

fn btn(id: &'static str, label: impl Into<SharedString>, on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(0x2a3b4d))
        .bg(rgb(0x16212d))
        .text_xs()
        .text_color(rgb(C_TEXT))
        .child(label.into())
        .on_click(on_click)
        .into_any_element()
}

pub struct MonitorView {
    engine: Arc<Engine>,
    url: String,
    rows: Vec<RowView>,
    counters: Counters,
    active_count: usize,
    caller_count: usize,
    ws_clients: usize,
    paused: bool,
    port: u16,
    selected: Option<DetailItem>,
    web: Rc<RefCell<WebEmbed>>,
    _task: Option<Task<()>>,
}

impl MonitorView {
    pub fn new(engine: Arc<Engine>, url: String, cx: &mut Context<Self>) -> Self {
        let mut view = MonitorView {
            engine,
            url,
            rows: Vec::new(),
            counters: Counters::default(),
            active_count: 0,
            caller_count: 0,
            ws_clients: 0,
            paused: false,
            port: 0,
            selected: None,
            web: Rc::new(RefCell::new(WebEmbed::new())),
            _task: None,
        };
        view.refresh();
        let task = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let ok = this.update(cx, |this, cx| {
                this.refresh();
                cx.notify();
            });
            if ok.is_err() {
                break;
            }
        });
        view._task = Some(task);
        view
    }

    fn caller_label(&self, id: &str) -> String {
        self.engine
            .store
            .clone_callers()
            .into_iter()
            .find(|c| c.id == id)
            .map(|c| c.label)
            .unwrap_or_else(|| id.to_string())
    }

    fn refresh(&mut self) {
        let store = &self.engine.store;
        self.counters = store.counters();
        self.paused = self.engine.is_paused();
        self.ws_clients = self.engine.ws_clients.load(Ordering::Relaxed);
        self.port = self.engine.port.load(Ordering::Relaxed);
        self.caller_count = store.clone_callers().len();
        let callers = store.clone_callers();
        let label_of = |id: &str| -> String {
            callers
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.label.clone())
                .unwrap_or_else(|| id.to_string())
        };

        let mut rows: Vec<RowView> = Vec::new();
        let active = store.active_calls();
        self.active_count = active.len();
        for c in active.iter().rev() {
            let outs: Vec<String> = c.outputs.iter().map(|p| file_name_of(p)).collect();
            let sub = if outs.is_empty() {
                clip(&c.proc.as_ref().map(|p| p.cmdline.join(" ")).unwrap_or_default(), 90)
            } else {
                format!("→ {}", outs.join(", "))
            };
            rows.push(RowView {
                time: fmt_hms(c.ts_ms).into(),
                badge: "运行中".into(),
                badge_color: C_GOOD,
                title: format!(
                    "{} · {}",
                    if c.subcommand.is_empty() { "sculta" } else { c.subcommand.as_str() },
                    c.caller_label
                )
                .into(),
                subtitle: sub.into(),
                stripe: false,
                detail: DetailItem::Call(c.clone()),
            });
        }

        for ev in store.recent_events(160).iter().rev() {
            let mut ok: Option<bool> = None;
            let sub: String = match ev.kind.as_str() {
                kind::CALL_STARTED | kind::CALL_FINISHED => {
                    let call = ev
                        .data
                        .get("call")
                        .and_then(|c| serde_json::from_value::<CallRecord>(c.clone()).ok());
                    match call {
                        Some(c) => {
                            ok = c.ok;
                            let outs: Vec<String> = c.outputs.iter().map(|p| file_name_of(p)).collect();
                            if outs.is_empty() {
                                format!(
                                    "{} · {}",
                                    c.caller_label,
                                    clip(&c.proc.as_ref().map(|p| p.cmdline.join(" ")).unwrap_or_default(), 80)
                                )
                            } else {
                                format!("{} → {}", c.caller_label, outs.join(", "))
                            }
                        }
                        None => ev.caller_id.as_deref().map(label_of).unwrap_or_default(),
                    }
                }
                kind::MODEL_VERSION => {
                    let mv = ev
                        .data
                        .get("model")
                        .and_then(|m| serde_json::from_value::<ModelVersion>(m.clone()).ok());
                    match mv {
                        Some(m) => format!(
                            "#{} {} · {} · {} · V {} · T {}",
                            m.step,
                            file_name_of(&m.path),
                            m.caller_label,
                            m.format,
                            m.stats.vertices,
                            m.stats.triangles
                        ),
                        None => ev.caller_id.as_deref().map(label_of).unwrap_or_default(),
                    }
                }
                _ => ev.caller_id.as_deref().map(label_of).unwrap_or_default(),
            };
            let stripe = rows.len() % 2 == 1;
            rows.push(RowView {
                time: fmt_hms(ev.ts_ms).into(),
                badge: ev.kind.clone().into(),
                badge_color: kind_color(&ev.kind, ok),
                title: ev.summary.clone().into(),
                subtitle: sub.into(),
                stripe,
                detail: DetailItem::Event(ev.clone()),
            });
        }
        self.rows = rows;
    }

    fn detail_panel(&self) -> AnyElement {
        let mut lines: Vec<AnyElement> = Vec::new();
        match &self.selected {
            None => {
                lines.push(t_xs(
                    "点击左侧事件查看详情：模型版本指标 / 调用命令行与输出 / MCP 调用 / 脚本快照",
                    C_MUTED,
                ));
                lines.push(t_xs(
                    format!(
                        "累计：调用 {}（进行中 {}）· 失败 {} · 模型版本 {} · 调用者 {} · 事件 {}",
                        self.counters.calls_started,
                        self.active_count,
                        self.counters.calls_failed,
                        self.counters.models,
                        self.caller_count,
                        self.counters.events
                    ),
                    C_MUTED,
                ));
            }
            Some(DetailItem::Call(c)) => {
                let call = self.engine.store.call_get(&c.id).unwrap_or_else(|| c.clone());
                lines.push(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(C_TEXT))
                        .child(clip(
                            &format!(
                                "调用 {} · {}",
                                call.id,
                                if call.subcommand.is_empty() { "sculta" } else { call.subcommand.as_str() }
                            ),
                            120,
                        ))
                        .into_any_element(),
                );
                lines.push(t_xs(
                    format!(
                        "调用者 {} · 来源 {} · 状态 {} · 耗时 {} · 退出码 {}",
                        call.caller_label,
                        call.source,
                        call.status,
                        call.duration_ms.map(|d| format!("{d}ms")).unwrap_or_else(|| "—".into()),
                        call.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "—".into()),
                    ),
                    C_MUTED,
                ));
                if let Some(p) = &call.proc {
                    lines.push(mono_xs(format!("$ {}", clip(&p.cmdline.join(" "), 220)), C_ACCENT));
                }
                if let Some(cwd) = &call.cwd {
                    lines.push(mono_xs(format!("cwd {}", cwd), C_MUTED));
                }
                if !call.inputs.is_empty() {
                    lines.push(mono_xs(format!("IN  {}", clip(&call.inputs.join(", "), 200)), C_MUTED));
                }
                if !call.outputs.is_empty() {
                    lines.push(mono_xs(format!("OUT {}", clip(&call.outputs.join(", "), 200)), C_TEXT));
                }
                if let Some(m) = &call.metrics {
                    if let Some(d) = &m.diff {
                        lines.push(mono_xs(format!("eval {d}"), C_GOOD));
                    }
                }
                if let Some(err) = &call.error {
                    lines.push(t_xs(format!("错误: {}", clip(err, 260)), C_BAD));
                }
                if let Some(s) = &call.stdout_tail {
                    if !s.trim().is_empty() {
                        lines.push(t_xs("stdout:", C_MUTED));
                        lines.push(mono_xs(tail_lines(s, 4, 200), C_TEXT));
                    }
                }
                if let Some(s) = &call.stderr_tail {
                    if !s.trim().is_empty() {
                        lines.push(t_xs("stderr:", C_MUTED));
                        lines.push(mono_xs(tail_lines(s, 3, 200), C_BAD));
                    }
                }
                if !call.captured && call.status != "running" {
                    lines.push(t_xs(
                        "被动进程发现：未捕获 stdout/stderr（用 sculta-monitor run -- … 可全量捕获）",
                        C_MUTED,
                    ));
                }
            }
            Some(DetailItem::Event(ev)) => {
                lines.push(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(C_TEXT))
                        .child(clip(&format!("[{}] {}", ev.kind, ev.summary), 130))
                        .into_any_element(),
                );
                let who = ev.caller_id.as_deref().map(|id| self.caller_label(id)).unwrap_or_default();
                lines.push(t_xs(
                    format!(
                        "{} · seq {} · 调用者 {} · call {}",
                        ev.ts,
                        ev.seq,
                        if who.is_empty() { "—" } else { who.as_str() },
                        ev.call_id.as_deref().unwrap_or("—")
                    ),
                    C_MUTED,
                ));
                match ev.kind.as_str() {
                    kind::MODEL_VERSION => {
                        if let Some(m) = ev
                            .data
                            .get("model")
                            .and_then(|v| serde_json::from_value::<ModelVersion>(v.clone()).ok())
                        {
                            let (vol, wt, nonman, parts) = agg_metrics(&m);
                            lines.push(div().text_xs().text_color(rgb(C_GOLD)).child(clip(
                                &format!(
                                    "#{} {} · {} · {} · {} · V {} · T {} · 尺寸 {} · 体积 {} · 水密 {} · 三角面/网格 {}/{} · 材质 {}",
                                    m.step,
                                    file_name_of(&m.path),
                                    m.format,
                                    m.id,
                                    fmt_bytes(m.bytes),
                                    m.stats.vertices,
                                    m.stats.triangles,
                                    fmt_size(&m.stats.size),
                                    vol.map(|v| format!("{v:.4}")).unwrap_or_else(|| "—".into()),
                                    match wt { Some(true) => "✓", Some(false) => "✗", None => "—" },
                                    m.stats.triangles,
                                    m.stats.meshes,
                                    m.stats.materials
                                ),
                                240,
                            )).into_any_element());
                            if let Some(n) = nonman {
                                lines.push(t_xs(format!("非流形边 {n}"), C_BAD));
                            }
                            if let Some(d) = &m.delta {
                                lines.push(mono_xs(
                                    format!(
                                        "Δ顶点 {:+} · Δ三角面 {:+} · Δ体积 {} · Δ尺寸 {}{}",
                                        d.vertices,
                                        d.triangles,
                                        d.volume.map(|v| format!("{v:+.4}")).unwrap_or_else(|| "—".into()),
                                        fmt_size(&d.size),
                                        if d.watertight_changed { " · 水密性变化" } else { "" }
                                    ),
                                    C_ACCENT,
                                ));
                            }
                            for p in parts.into_iter().take(3) {
                                lines.push(mono_xs(clip(&p, 140), C_TEXT));
                            }
                            if let Some(sc) = &m.script {
                                let preview = sc.preview.lines().take(3).map(|l| clip(l, 110)).collect::<Vec<_>>().join("\n");
                                lines.push(mono_xs(
                                    format!("脚本 {} ({} 行):\n{}", sc.path.as_deref().map(file_name_of).unwrap_or_else(|| "<stdin>".into()), sc.lines, preview),
                                    C_MUTED,
                                ));
                            }
                        }
                    }
                    kind::MCP_CALL => {
                        let tool = ev.data.get("tool").and_then(|t| t.as_str()).unwrap_or("");
                        let ok = ev.data.get("ok").and_then(|t| t.as_bool()).unwrap_or(false);
                        let args = ev.data.get("args").map(|a| clip(&a.to_string(), 180)).unwrap_or_default();
                        lines.push(t_xs(format!("MCP 工具 {tool} · {}", if ok { "OK" } else { "ERR" }), if ok { C_GOOD } else { C_BAD }));
                        if !args.is_empty() {
                            lines.push(mono_xs(format!("args {args}"), C_TEXT));
                        }
                        let code = ev.data.pointer("/args/code").and_then(|c| c.as_str()).unwrap_or("");
                        if !code.trim().is_empty() {
                            lines.push(mono_xs(clip(&code.lines().take(4).collect::<Vec<_>>().join(" ⏎ "), 260), C_MUTED));
                        }
                    }
                    kind::SCRIPT_SNAPSHOT => {
                        if let Some(p) = ev.data.pointer("/script/preview").and_then(|c| c.as_str()) {
                            lines.push(mono_xs(clip(&p.lines().take(5).collect::<Vec<_>>().join(" ⏎ "), 320), C_TEXT));
                        }
                    }
                    kind::CALL_STARTED | kind::CALL_FINISHED => {
                        if let Some(c) = ev
                            .data
                            .get("call")
                            .and_then(|c| serde_json::from_value::<CallRecord>(c.clone()).ok())
                        {
                            if let Some(p) = &c.proc {
                                lines.push(mono_xs(format!("$ {}", clip(&p.cmdline.join(" "), 220)), C_ACCENT));
                            }
                            if !c.outputs.is_empty() {
                                lines.push(mono_xs(format!("OUT {}", clip(&c.outputs.join(", "), 200)), C_TEXT));
                            }
                            if let Some(err) = &c.error {
                                lines.push(t_xs(format!("错误: {}", clip(err, 220)), C_BAD));
                            }
                            if let Some(s) = &c.stdout_tail {
                                if !s.trim().is_empty() {
                                    lines.push(mono_xs(tail_lines(s, 3, 180), C_MUTED));
                                }
                            }
                        }
                    }
                    _ => {
                        let dump = clip(&ev.data.to_string(), 300);
                        if dump != "null" && !dump.is_empty() {
                            lines.push(mono_xs(dump, C_MUTED));
                        }
                    }
                }
            }
        }
        div()
            .flex()
            .flex_col()
            .gap_1()
            .h(px(236.))
            .flex_none()
            .px_3()
            .py_2()
            .bg(rgb(0x0c1218))
            .border_t_1()
            .border_color(rgb(C_LINE))
            .overflow_hidden()
            .children(lines)
            .into_any_element()
    }
}

impl Render for MonitorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.set_window_title("Sculta Monitor — 实时建模监控");
        let _ = (C_PANEL, C_ROW_A, C_ROW_B);

        // ── 顶部栏（左栏 500px 宽，只放标题 / 状态 / 三个按钮；计数在右侧 Web 控制台顶部展示） ──
        let paused = self.paused;
        let ws = self.ws_clients;
        let port = self.port;
        let topbar = div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(42.))
            .flex_none()
            .px_3()
            .bg(rgb(C_TOPBAR))
            .border_b_1()
            .border_color(rgb(C_LINE))
            .child(
                div()
                    .font_family("Consolas")
                    .text_base()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0x9bdcff))
                    .flex_none()
                    .child("SCULTA MONITOR"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(if paused { C_WARN } else { C_GOOD }))
                    .flex_none()
                    .child(if paused { "已暂停" } else { "监控中" }),
            )
            .child(div().text_xs().text_color(rgb(C_MUTED)).flex_none().child(format!(":{port} · 监控端 {ws}")))
            .child(div().flex_1())
            .child(btn(
                "pause-btn",
                if paused { "恢复" } else { "暂停" },
                cx.listener(|this, _: &ClickEvent, _window, cx| {
                    this.engine.set_paused(!this.engine.is_paused());
                    this.refresh();
                    cx.notify();
                }),
            ))
            .child(btn(
                "report-btn",
                "导出报告",
                cx.listener(|this, _: &ClickEvent, _window, _cx| {
                    let md = sculta_watch::report::render_markdown(&this.engine.store);
                    let p = this.engine.cfg.data_dir.join(format!("report-{}.md", chrono::Local::now().format("%Y%m%d-%H%M%S")));
                    let _ = std::fs::create_dir_all(&this.engine.cfg.data_dir);
                    let _ = std::fs::write(&p, md);
                    this.engine.log_own(&format!("报告已导出: {}", p.display()));
                }),
            ))
            .child(btn(
                "open-btn",
                "浏览器打开",
                cx.listener(|this, _: &ClickEvent, _window, _cx| {
                    crate::open_in_browser(&this.url);
                }),
            ));

        // ── 事件/调用列表 ──
        let selected_key = self.selected.as_ref().map(detail_key);
        let list = uniform_list("rows", self.rows.len(), cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
            let mut items = Vec::with_capacity(range.len());
            for ix in range {
                let Some(row) = this.rows.get(ix) else { continue };
                let detail = row.detail.clone();
                let is_sel = selected_key.as_deref() == Some(detail_key(&detail).as_str());
                let bg = if is_sel {
                    C_SEL
                } else if row.stripe {
                    C_ROW_B
                } else {
                    C_ROW_A
                };
                items.push(
                    div()
                        .id(ix)
                        .w_full()
                        .px_2()
                        .py_1()
                        .border_b_1()
                        .border_color(rgb(0x141e28))
                        .bg(rgb(bg))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                            this.selected = Some(detail.clone());
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(div().text_xs().text_color(rgb(C_MUTED)).flex_none().child(row.time.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(rgb(0x14202c))
                                        .text_color(rgb(row.badge_color))
                                        .flex_none()
                                        .child(row.badge.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(C_TEXT))
                                        .flex_1()
                                        .min_w(px(0.))
                                        .truncate()
                                        .child(row.title.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(C_MUTED))
                                .pl(px(66.))
                                .truncate()
                                .child(row.subtitle.clone()),
                        ),
                );
            }
            items
        }))
        .h_full()
        .w_full();

        // ── 左侧栏 ──
        let left = div()
            .flex()
            .flex_col()
            .w(px(500.))
            .h_full()
            .flex_none()
            .bg(rgb(C_PANEL))
            .border_r_1()
            .border_color(rgb(C_LINE))
            .child(topbar)
            .child(div().flex_1().min_h(px(0.)).w_full().child(list))
            .child(self.detail_panel());

        // ── 右侧内嵌 WebView2（Three.js 控制台） ──
        let web_state = self.web.clone();
        let url = self.url.clone();
        let debug = std::env::var("SCULTA_MONITOR_DEVTOOLS").is_ok();
        let failed = {
            let w = self.web.borrow();
            if w.is_failed() {
                Some(w.error.clone().unwrap_or_default())
            } else {
                None
            }
        };
        let web = div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .relative()
            .bg(rgb(C_BG))
            .child(
                canvas(
                    move |bounds, window, _cx| {
                        embed::sync(&web_state, bounds, window, &url, debug);
                    },
                    |_bounds, _state, _window, _cx| {},
                )
                .size_full(),
            );
        let web = match failed {
            Some(err) => web.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .p_6()
                    .bg(rgb(C_BG))
                    .child(div().text_lg().text_color(rgb(C_TEXT)).child("内嵌 3D 控制台不可用"))
                    .child(div().text_sm().text_color(rgb(C_MUTED)).child(clip(&err, 300)))
                    .child(div().text_sm().text_color(rgb(C_ACCENT)).child(self.url.clone()))
                    .child(btn(
                        "open-btn-2",
                        "在浏览器中打开控制台",
                        cx.listener(|this, _: &ClickEvent, _window, _cx| {
                            crate::open_in_browser(&this.url);
                        }),
                    )),
            ),
            None => web,
        };

        div()
            .flex()
            .size_full()
            .font_family("Microsoft YaHei UI")
            .bg(rgb(C_BG))
            .text_color(rgb(C_TEXT))
            .child(left)
            .child(web)
    }
}