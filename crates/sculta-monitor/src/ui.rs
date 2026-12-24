//! CPUI 桌面主界面（CPU 渲染的原生即时模式 UI，无 GPU 依赖）。
//!
//! 布局：左侧 560px 为原生监控面板（顶部状态栏 + 事件/调用虚拟列表 + 详情面板，4Hz 定时重绘，
//! 选中模型版本事件时详情面板直接显示归档的 PNG 建模预览）；右侧由 CPUI 窗口的原生 HWND 挂载
//! WebView2 子窗口显示 Vite + Three.js 实时 3D 控制台（失败时降级为提示 + 浏览器打开按钮）。

use crate::embed::{self, WebEmbed};
use cpui::{App, Bitmap, Color, CursorIcon, Font, Painter, Rect, Sizing, Ui};
use sculta_watch::analyze::file_name_of;
use sculta_watch::{fmt_hms, kind, CallRecord, Counters, Engine, Event, ModelVersion};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

// ── 布局常量 ──
const LEFT_W: f32 = 580.0;
const TOPBAR_H: f32 = 46.0;
const ROW_H: f32 = 46.0;
const DETAIL_H: f32 = 238.0;
const REFRESH_MS: u64 = 250;

// ── 配色 ──
const C_BG: u32 = 0x0b0f14;
const C_PANEL: u32 = 0x0e141b;
const C_TOPBAR: u32 = 0x101821;
const C_LINE: u32 = 0x1c2733;
const C_ROW_A: u32 = 0x0d141b;
const C_ROW_B: u32 = 0x0e161f;
const C_ROW_HOVER: u32 = 0x122030;
const C_SEL: u32 = 0x10222f;
const C_TEXT: u32 = 0xd7e0ea;
const C_MUTED: u32 = 0x7c8b9c;
const C_ACCENT: u32 = 0x6fd3ff;
const C_GOOD: u32 = 0x3ddc97;
const C_BAD: u32 = 0xff6b6b;
const C_GOLD: u32 = 0xffd166;
const C_VIOLET: u32 = 0xb388ff;

fn c(hex: u32) -> Color {
    Color::hex(hex)
}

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
    key: String,
    time: String,
    badge: String,
    badge_color: u32,
    title: String,
    subtitle: String,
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

// ── 详情面板的行样式 ──

#[derive(Clone, Copy)]
enum LStyle {
    Title,
    Muted,
    Mono,
    MonoAccent,
    MonoGood,
    MonoBad,
    MonoMuted,
    Gold,
    Bad,
    Good,
}

/// 从 `model_version` 事件里取出模型版本：落盘事件与 WS 推送里 `data` 就是扁平的
/// `ModelVersion`；兼容旧格式 `data.model`。
fn model_of(ev: &Event) -> Option<ModelVersion> {
    serde_json::from_value::<ModelVersion>(ev.data.clone())
        .ok()
        .or_else(|| {
            ev.data
                .get("model")
                .and_then(|m| serde_json::from_value::<ModelVersion>(m.clone()).ok())
        })
}

fn push_line(lines: &mut Vec<(LStyle, String)>, style: LStyle, s: impl Into<String>) {
    let s: String = s.into();
    if s.contains('\n') {
        for part in s.split('\n') {
            lines.push((style, part.to_string()));
        }
    } else {
        lines.push((style, s));
    }
}

fn render_detail_lines(ui: &mut Ui<'_>, lines: &[(LStyle, String)]) {
    for (style, text) in lines {
        let el = ui.text(text.as_str()).text_size(12.0);
        match style {
            LStyle::Title => {
                el.font_bold().text_size(12.5).text_color(c(C_TEXT));
            }
            LStyle::Muted => {
                el.text_size(11.5).text_color(c(C_MUTED));
            }
            LStyle::Mono => {
                el.mono().text_size(11.5).text_color(c(C_TEXT));
            }
            LStyle::MonoAccent => {
                el.mono().text_size(11.5).text_color(c(C_ACCENT));
            }
            LStyle::MonoGood => {
                el.mono().text_size(11.5).text_color(c(C_GOOD));
            }
            LStyle::MonoBad => {
                el.mono().text_size(11.5).text_color(c(C_BAD));
            }
            LStyle::MonoMuted => {
                el.mono().text_size(11.5).text_color(c(C_MUTED));
            }
            LStyle::Gold => {
                el.text_size(12.0).text_color(c(C_GOLD));
            }
            LStyle::Bad => {
                el.text_size(12.0).text_color(c(C_BAD));
            }
            LStyle::Good => {
                el.text_size(12.0).text_color(c(C_GOOD));
            }
        }
    }
}

// ── 列表行自绘（Painter 画两行文字，整行可点击） ──

/// 把 `s` 截断到 `max_w` 逻辑像素内（超出部分用省略号），基于 CPUI 字体测量。
fn fit_text(p: &Painter<'_>, font: Font, s: &str, max_w: f32) -> String {
    if s.is_empty() || max_w <= 6.0 {
        return String::new();
    }
    if p.measure(font, s) <= max_w {
        return s.to_string();
    }
    let idxs: Vec<usize> = s
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(s.len()))
        .collect();
    let mut lo = 0usize;
    let mut hi = idxs.len() - 1;
    let mut buf = String::new();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        buf.clear();
        buf.push_str(&s[..idxs[mid]]);
        buf.push('…');
        if p.measure(font, &buf) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out = s[..idxs[lo]].to_string();
    out.push('…');
    out
}

fn draw_row(p: &mut Painter<'_>, row: &RowView, is_sel: bool) {
    let (w, h) = p.size();
    if w <= 1.0 || h <= 1.0 {
        return;
    }
    let hovered = p.response().hovered();
    let bg = if is_sel {
        C_SEL
    } else if hovered {
        C_ROW_HOVER
    } else if row.stripe {
        C_ROW_B
    } else {
        C_ROW_A
    };
    p.rect(Rect::new(0.0, 0.0, w, h), c(bg));
    p.rect(Rect::new(0.0, h - 1.0, w, 1.0), c(0x141e28));

    let f_time = Font::ui(11.0);
    let f_badge = Font::ui(10.5);
    let f_title = Font::ui(12.5);
    let f_sub = Font::ui(11.5);
    let muted = c(C_MUTED);

    let x0 = 10.0;
    let y1 = 7.0;
    // 第一行：时间 · 事件徽标 · 标题
    let time = fit_text(p, f_time, &row.time, 72.0);
    p.text(f_time, (x0, y1 + 0.5), time, muted);

    let bx = x0 + 76.0;
    let badge = fit_text(p, f_badge, &row.badge, 116.0);
    let bw = p.measure(f_badge, &badge) + 10.0;
    let badge_color = c(row.badge_color);
    p.rounded(Rect::new(bx, y1, bw, 17.0), 4.0, badge_color.alpha(0.16));
    p.text(f_badge, (bx + 5.0, y1 + 1.6), badge, badge_color);

    let tx = bx + bw + 8.0;
    let title = fit_text(p, f_title, &row.title, w - tx - 10.0);
    p.text(f_title, (tx, y1 - 0.5), title, c(C_TEXT));

    // 第二行：调用者 / 输出 / 摘要
    let sub = fit_text(p, f_sub, &row.subtitle, w - tx - 10.0);
    p.text(f_sub, (tx, 26.5), sub, muted);
}

// ── 主应用 ──

pub struct MonitorApp {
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
    /// 模型预览 PNG 解码缓存（artifact 名 → Bitmap；解码失败缓存 None 避免反复读盘）
    previews: HashMap<String, Option<Bitmap>>,
    web: WebEmbed,
    last_refresh: Option<Instant>,
}

impl MonitorApp {
    pub fn new(engine: Arc<Engine>, url: String) -> Self {
        let mut app = MonitorApp {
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
            previews: HashMap::new(),
            web: WebEmbed::new(),
            last_refresh: None,
        };
        app.refresh();
        app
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
        self.last_refresh = Some(Instant::now());
        let store = &self.engine.store;
        self.counters = store.counters();
        self.paused = self.engine.is_paused();
        self.ws_clients = self.engine.ws_clients.load(Ordering::Relaxed);
        self.port = self.engine.port.load(Ordering::Relaxed);
        let callers = store.clone_callers();
        self.caller_count = callers.len();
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
                clip(
                    &c.proc
                        .as_ref()
                        .map(|p| p.cmdline.join(" "))
                        .unwrap_or_default(),
                    90,
                )
            } else {
                format!("→ {}", outs.join(", "))
            };
            let detail = DetailItem::Call(c.clone());
            rows.push(RowView {
                key: detail_key(&detail),
                time: fmt_hms(c.ts_ms),
                badge: "运行中".into(),
                badge_color: C_GOOD,
                title: format!(
                    "{} · {}",
                    if c.subcommand.is_empty() { "sculta" } else { c.subcommand.as_str() },
                    c.caller_label
                ),
                subtitle: sub,
                stripe: false,
                detail,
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
                                    clip(
                                        &c.proc
                                            .as_ref()
                                            .map(|p| p.cmdline.join(" "))
                                            .unwrap_or_default(),
                                        80
                                    )
                                )
                            } else {
                                format!("{} → {}", c.caller_label, outs.join(", "))
                            }
                        }
                        None => ev.caller_id.as_deref().map(label_of).unwrap_or_default(),
                    }
                }
                kind::MODEL_VERSION => {
                    let mv = model_of(ev);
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
            let detail = DetailItem::Event(ev.clone());
            rows.push(RowView {
                key: detail_key(&detail),
                time: fmt_hms(ev.ts_ms),
                badge: ev.kind.clone(),
                badge_color: kind_color(&ev.kind, ok),
                title: ev.summary.clone(),
                subtitle: sub,
                stripe,
                detail,
            });
        }
        self.rows = rows;
    }

    // ── 顶部状态栏 ──

    fn topbar_ui(&mut self, ui: &mut Ui<'_>) {
        let paused = self.paused;
        let port = self.port;
        let ws = self.ws_clients;
        let calls = self.counters.calls_started;
        let models = self.counters.models;
        let mut pause_clicked = false;
        let mut report_clicked = false;
        let mut open_clicked = false;

        ui.row()
            .w_fill()
            .h(TOPBAR_H)
            .px(10.0)
            .gap(7.0)
            .items_center()
            .bg(c(C_TOPBAR))
            .children(|ui| {
                ui.text("SCULTA MONITOR")
                    .mono()
                    .font_bold()
                    .text_size(13.5)
                    .text_color(c(0x9bdcff));
                if paused {
                    ui.badge("已暂停").warning();
                } else {
                    ui.badge("监控中").success();
                }
                ui.text(format!(":{port} · 监控端 {ws}"))
                    .text_size(11.0)
                    .muted()
                    .truncate();
                ui.text(format!("调用 {calls} · 模型 {models}"))
                    .text_size(11.0)
                    .muted()
                    .truncate();
                ui.spacer();
                if ui
                    .button(if paused { "恢复" } else { "暂停" })
                    .small()
                    .clicked()
                {
                    pause_clicked = true;
                }
                if ui.button("导出报告").small().clicked() {
                    report_clicked = true;
                }
                if ui.button("浏览器").small().clicked() {
                    open_clicked = true;
                }
            });

        if pause_clicked {
            self.engine.set_paused(!self.engine.is_paused());
            self.refresh();
        }
        if report_clicked {
            let md = sculta_watch::report::render_markdown(&self.engine.store);
            let p = self
                .engine
                .cfg
                .data_dir
                .join(format!("report-{}.md", chrono::Local::now().format("%Y%m%d-%H%M%S")));
            let _ = std::fs::create_dir_all(&self.engine.cfg.data_dir);
            let _ = std::fs::write(&p, md);
            self.engine.log_own(&format!("报告已导出: {}", p.display()));
        }
        if open_clicked {
            crate::open_in_browser(&self.url);
        }
    }

    // ── 事件 / 调用列表 ──

    fn rows_ui(&mut self, ui: &mut Ui<'_>) {
        if self.rows.is_empty() {
            ui.column()
                .fill()
                .p(16.0)
                .gap(6.0)
                .bg(c(C_PANEL))
                .children(|ui| {
                    ui.text("等待 Sculta 调用事件…").text_size(12.5).muted();
                    ui.text("调用 sculta.exe / sculta-mcp.exe，或经 sculta-monitor run -- / mcp -- 网关触发。")
                        .text_size(11.5)
                        .muted();
                });
            return;
        }
        let n = self.rows.len();
        let selected_key = self.selected.as_ref().map(detail_key);
        let rows = &self.rows;
        let mut clicked: Option<usize> = None;
        ui.list(n).row_height(ROW_H).fill().show(|ui, ix| {
            let Some(row) = rows.get(ix) else {
                return;
            };
            let is_sel = selected_key.as_deref() == Some(row.key.as_str());
            let resp = ui.canvas(Sizing::FILL, Sizing::FILL).paint(|p| {
                draw_row(p, row, is_sel);
            });
            if resp.hovered() {
                ui.set_cursor(CursorIcon::Pointer);
            }
            if resp.clicked() {
                clicked = Some(ix);
            }
        });
        if let Some(ix) = clicked {
            let detail = rows.get(ix).map(|r| r.detail.clone());
            if let Some(d) = detail {
                self.selected = Some(d);
            }
        }
    }

    // ── 详情面板 ──

    fn selected_preview_key(&self) -> Option<String> {
        match &self.selected {
            Some(DetailItem::Event(ev)) if ev.kind == kind::MODEL_VERSION => {
                let m = model_of(ev)?;
                // model_version 事件产生时预览 PNG 往往尚未落盘；优先取 store 中按 id 更新后的最新记录
                self.engine
                    .store
                    .model_get(&m.id)
                    .and_then(|cur| cur.preview)
                    .or(m.preview)
            }
            _ => None,
        }
    }

    fn preview_bitmap(&mut self, key: &str) -> Option<Bitmap> {
        if let Some(hit) = self.previews.get(key) {
            return hit.clone();
        }
        let decoded = self
            .engine
            .store
            .artifact_path(key)
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| Bitmap::from_png(&bytes).ok());
        if self.previews.len() >= 64 {
            self.previews.clear();
        }
        self.previews.insert(key.to_string(), decoded.clone());
        decoded
    }

    fn detail_lines(&self) -> Vec<(LStyle, String)> {
        let mut lines: Vec<(LStyle, String)> = Vec::new();
        match &self.selected {
            None => {
                push_line(
                    &mut lines,
                    LStyle::Muted,
                    "点击左侧事件查看详情：模型版本指标 / 调用命令行与输出 / MCP 调用 / 脚本快照",
                );
                push_line(
                    &mut lines,
                    LStyle::Muted,
                    format!(
                        "累计：调用 {}（进行中 {}）· 失败 {} · 模型版本 {} · 调用者 {} · 事件 {}",
                        self.counters.calls_started,
                        self.active_count,
                        self.counters.calls_failed,
                        self.counters.models,
                        self.caller_count,
                        self.counters.events
                    ),
                );
                push_line(
                    &mut lines,
                    LStyle::MonoMuted,
                    format!(
                        "{} · WS 监控端 {} · 日志 {}",
                        self.url,
                        self.ws_clients,
                        self.engine.store.log_file_path().display()
                    ),
                );
            }
            Some(DetailItem::Call(c)) => {
                let call = self.engine.store.call_get(&c.id).unwrap_or_else(|| c.clone());
                push_line(
                    &mut lines,
                    LStyle::Title,
                    clip(
                        &format!(
                            "调用 {} · {}",
                            call.id,
                            if call.subcommand.is_empty() { "sculta" } else { call.subcommand.as_str() }
                        ),
                        120,
                    ),
                );
                push_line(
                    &mut lines,
                    LStyle::Muted,
                    format!(
                        "调用者 {} · 来源 {} · 状态 {} · 耗时 {} · 退出码 {}",
                        call.caller_label,
                        call.source,
                        call.status,
                        call.duration_ms.map(|d| format!("{d}ms")).unwrap_or_else(|| "—".into()),
                        call.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "—".into()),
                    ),
                );
                if let Some(p) = &call.proc {
                    push_line(
                        &mut lines,
                        LStyle::MonoAccent,
                        format!("$ {}", clip(&p.cmdline.join(" "), 220)),
                    );
                }
                if let Some(cwd) = &call.cwd {
                    push_line(&mut lines, LStyle::MonoMuted, format!("cwd {cwd}"));
                }
                if !call.inputs.is_empty() {
                    push_line(
                        &mut lines,
                        LStyle::MonoMuted,
                        format!("IN  {}", clip(&call.inputs.join(", "), 200)),
                    );
                }
                if !call.outputs.is_empty() {
                    push_line(
                        &mut lines,
                        LStyle::Mono,
                        format!("OUT {}", clip(&call.outputs.join(", "), 200)),
                    );
                }
                if let Some(m) = &call.metrics {
                    if let Some(d) = &m.diff {
                        push_line(&mut lines, LStyle::MonoGood, format!("eval {d}"));
                    }
                }
                if let Some(err) = &call.error {
                    push_line(&mut lines, LStyle::Bad, format!("错误: {}", clip(err, 260)));
                }
                if let Some(s) = &call.stdout_tail {
                    if !s.trim().is_empty() {
                        push_line(&mut lines, LStyle::Muted, "stdout:");
                        push_line(&mut lines, LStyle::Mono, tail_lines(s, 4, 200));
                    }
                }
                if let Some(s) = &call.stderr_tail {
                    if !s.trim().is_empty() {
                        push_line(&mut lines, LStyle::Muted, "stderr:");
                        push_line(&mut lines, LStyle::MonoBad, tail_lines(s, 3, 200));
                    }
                }
                if !call.captured && call.status != "running" {
                    push_line(
                        &mut lines,
                        LStyle::Muted,
                        "被动进程发现：未捕获 stdout/stderr（用 sculta-monitor run -- … 可全量捕获）",
                    );
                }
            }
            Some(DetailItem::Event(ev)) => {
                push_line(
                    &mut lines,
                    LStyle::Title,
                    clip(&format!("[{}] {}", ev.kind, ev.summary), 130),
                );
                let who = ev.caller_id.as_deref().map(|id| self.caller_label(id)).unwrap_or_default();
                push_line(
                    &mut lines,
                    LStyle::Muted,
                    format!(
                        "{} · seq {} · 调用者 {} · call {}",
                        ev.ts,
                        ev.seq,
                        if who.is_empty() { "—" } else { who.as_str() },
                        ev.call_id.as_deref().unwrap_or("—")
                    ),
                );
                match ev.kind.as_str() {
                    kind::MODEL_VERSION => {
                        if let Some(m) = model_of(ev) {
                            let (vol, wt, nonman, parts) = agg_metrics(&m);
                            push_line(
                                &mut lines,
                                LStyle::Gold,
                                clip(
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
                                ),
                            );
                            if let Some(n) = nonman {
                                push_line(&mut lines, LStyle::Bad, format!("非流形边 {n}"));
                            }
                            if let Some(d) = &m.delta {
                                push_line(
                                    &mut lines,
                                    LStyle::MonoAccent,
                                    format!(
                                        "Δ顶点 {:+} · Δ三角面 {:+} · Δ体积 {} · Δ尺寸 {}{}",
                                        d.vertices,
                                        d.triangles,
                                        d.volume.map(|v| format!("{v:+.4}")).unwrap_or_else(|| "—".into()),
                                        fmt_size(&d.size),
                                        if d.watertight_changed { " · 水密性变化" } else { "" }
                                    ),
                                );
                            }
                            for p in parts.into_iter().take(3) {
                                push_line(&mut lines, LStyle::Mono, clip(&p, 140));
                            }
                            if let Some(sc) = &m.script {
                                let preview = sc
                                    .preview
                                    .lines()
                                    .take(3)
                                    .map(|l| clip(l, 110))
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                push_line(
                                    &mut lines,
                                    LStyle::MonoMuted,
                                    format!(
                                        "脚本 {} ({} 行):\n{}",
                                        sc.path.as_deref().map(file_name_of).unwrap_or_else(|| "<stdin>".into()),
                                        sc.lines,
                                        preview
                                    ),
                                );
                            }
                        }
                    }
                    kind::MCP_CALL => {
                        let tool = ev.data.get("tool").and_then(|t| t.as_str()).unwrap_or("");
                        let ok = ev.data.get("ok").and_then(|t| t.as_bool()).unwrap_or(false);
                        let args = ev.data.get("args").map(|a| clip(&a.to_string(), 180)).unwrap_or_default();
                        push_line(
                            &mut lines,
                            if ok { LStyle::Good } else { LStyle::Bad },
                            format!("MCP 工具 {tool} · {}", if ok { "OK" } else { "ERR" }),
                        );
                        if !args.is_empty() {
                            push_line(&mut lines, LStyle::Mono, format!("args {args}"));
                        }
                        let code = ev.data.pointer("/args/code").and_then(|c| c.as_str()).unwrap_or("");
                        if !code.trim().is_empty() {
                            push_line(
                                &mut lines,
                                LStyle::MonoMuted,
                                clip(&code.lines().take(4).collect::<Vec<_>>().join(" ⏎ "), 260),
                            );
                        }
                    }
                    kind::SCRIPT_SNAPSHOT => {
                        if let Some(p) = ev.data.pointer("/script/preview").and_then(|c| c.as_str()) {
                            push_line(
                                &mut lines,
                                LStyle::Mono,
                                clip(&p.lines().take(5).collect::<Vec<_>>().join(" ⏎ "), 320),
                            );
                        }
                    }
                    kind::CALL_STARTED | kind::CALL_FINISHED => {
                        if let Some(c) = ev
                            .data
                            .get("call")
                            .and_then(|c| serde_json::from_value::<CallRecord>(c.clone()).ok())
                        {
                            if let Some(p) = &c.proc {
                                push_line(
                                    &mut lines,
                                    LStyle::MonoAccent,
                                    format!("$ {}", clip(&p.cmdline.join(" "), 220)),
                                );
                            }
                            if !c.outputs.is_empty() {
                                push_line(
                                    &mut lines,
                                    LStyle::Mono,
                                    format!("OUT {}", clip(&c.outputs.join(", "), 200)),
                                );
                            }
                            if let Some(err) = &c.error {
                                push_line(&mut lines, LStyle::Bad, format!("错误: {}", clip(err, 220)));
                            }
                            if let Some(s) = &c.stdout_tail {
                                if !s.trim().is_empty() {
                                    push_line(&mut lines, LStyle::MonoMuted, tail_lines(s, 3, 180));
                                }
                            }
                        }
                    }
                    _ => {
                        let dump = clip(&ev.data.to_string(), 300);
                        if dump != "null" && !dump.is_empty() {
                            push_line(&mut lines, LStyle::MonoMuted, dump);
                        }
                    }
                }
            }
        }
        lines
    }

    fn detail_ui(&mut self, ui: &mut Ui<'_>) {
        let lines = self.detail_lines();
        let preview_key = self.selected_preview_key();
        let preview = preview_key.as_deref().and_then(|k| self.preview_bitmap(k));
        let key_caption = preview_key.as_deref().map(|k| clip(k, 26));

        ui.column()
            .w_fill()
            .h(DETAIL_H)
            .bg(c(0x0c1218))
            .children(|ui| {
                if let Some(bmp) = preview {
                    ui.row()
                        .fill()
                        .px(12.0)
                        .py(8.0)
                        .gap(10.0)
                        .children(|ui| {
                            ui.scroll().fill().children(|ui| {
                                ui.column()
                                    .w_fill()
                                    .gap(4.0)
                                    .children(|ui| render_detail_lines(ui, &lines));
                            });
                            ui.column()
                                .w(186.0)
                                .h_fill()
                                .gap(4.0)
                                .items_center()
                                .justify_center()
                                .children(|ui| {
                                    let (bw, bh) = bmp.size();
                                    let (bw, bh) = (bw.max(1) as f32, bh.max(1) as f32);
                                    let scale = (178.0 / bw).min(148.0 / bh).min(1.0);
                                    let (w, h) = ((bw * scale).max(24.0), (bh * scale).max(24.0));
                                    ui.image(&bmp).size(w, h);
                                    ui.text("建模预览 · 归档版本").text_size(11.0).muted();
                                    if let Some(k) = key_caption.as_deref() {
                                        ui.text(k).mono().text_size(10.5).muted();
                                    }
                                });
                        });
                } else {
                    ui.scroll().fill().px(12.0).py(8.0).children(|ui| {
                        ui.column()
                            .w_fill()
                            .gap(4.0)
                            .children(|ui| render_detail_lines(ui, &lines));
                    });
                }
            });
    }
}

impl App for MonitorApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        // 后台 HTTP 服务失败等退出信号：关闭窗口，让 cpui::run 返回后统一收尾
        if self.engine.shutdown.load(Ordering::Relaxed) {
            ui.quit();
            return;
        }
        // 节流刷新快照（交互/按钮可随时提前刷新）；重绘由末尾的 request_repaint_after 驱动
        let due = self
            .last_refresh
            .map_or(true, |t| t.elapsed() >= Duration::from_millis(REFRESH_MS));
        if due {
            self.refresh();
        }

        // 右侧 WebView2 子窗口：用 CPUI 窗口的原生 HWND 做父窗口，按窗口内容区逻辑坐标定位
        let (win_w, win_h) = ui.window_size();
        let x = LEFT_W.round() as i32;
        let w = ((win_w - LEFT_W).round() as i32).max(1);
        let h = (win_h.round() as i32).max(1);
        let debug = std::env::var("SCULTA_MONITOR_DEVTOOLS").is_ok();
        embed::sync(&mut self.web, &*ui, x, 0, w, h, &self.url, debug);

        let web_failed = self.web.is_failed();
        let web_err = self.web.error.clone().unwrap_or_default();
        let mut open_browser_clicked = false;

        ui.row().fill().bg(c(C_BG)).children(|ui| {
            // 左侧原生监控面板
            ui.column()
                .w(LEFT_W)
                .h_fill()
                .bg(c(C_PANEL))
                .children(|ui| {
                    self.topbar_ui(ui);
                    ui.canvas(Sizing::FILL, 1.0).paint(|p| {
                        let (w, h) = p.size();
                        p.rect(Rect::new(0.0, 0.0, w, h), c(C_LINE));
                    });
                    self.rows_ui(ui);
                    ui.canvas(Sizing::FILL, 1.0).paint(|p| {
                        let (w, h) = p.size();
                        p.rect(Rect::new(0.0, 0.0, w, h), c(C_LINE));
                    });
                    self.detail_ui(ui);
                });

            // 右侧：WebView2 可用时由子窗口覆盖；失败时在 CPUI 内绘制降级提示
            if web_failed {
                ui.column()
                    .fill()
                    .bg(c(C_BG))
                    .items_center()
                    .justify_center()
                    .gap(10.0)
                    .px(24.0)
                    .children(|ui| {
                        ui.heading("内嵌 3D 控制台不可用").text_color(c(C_TEXT));
                        ui.text(clip(&web_err, 300)).text_size(12.0).muted();
                        ui.text(self.url.as_str()).text_size(12.0).text_color(c(C_ACCENT));
                        if ui.button("在浏览器中打开控制台").primary().clicked() {
                            open_browser_clicked = true;
                        }
                    });
            } else {
                // 占位背景：被 WebView2 子窗口覆盖
                ui.column().fill().bg(c(C_BG)).children(|_| {});
            }
        });

        if open_browser_clicked {
            crate::open_in_browser(&self.url);
        }

        // 4 Hz 定时重绘：实时刷新事件/调用/模型计数/监控端数量
        ui.request_repaint_after(Duration::from_millis(REFRESH_MS));
    }
}